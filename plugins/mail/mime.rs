//! 轻量邮件 MIME / 编码 / HTML 解析器（纯 Rust，零额外依赖）。

#[derive(Debug, Clone, Default)]
pub struct ParsedEmail {
    pub from: String,
    pub subject: String,
    #[allow(dead_code)]
    pub date: String,
    pub text_body: String,
}

/// 解析邮件头部与正文（支持 RFC 2047 编码头、multipart/*、Base64、Quoted-Printable、HTML 去标签）。
pub fn parse_email(raw_headers: &str, raw_body: &str) -> ParsedEmail {
    let headers = unfold_headers(raw_headers);
    let from = decode_rfc2047(&header_value(&headers, "from").unwrap_or_default());
    let subject = decode_rfc2047(&header_value(&headers, "subject").unwrap_or_default());
    let date = header_value(&headers, "date").unwrap_or_default();

    let content_type = header_value(&headers, "content-type").unwrap_or_default();
    let transfer_enc = header_value(&headers, "content-transfer-encoding").unwrap_or_default();

    let text_body = extract_body_text(&content_type, &transfer_enc, raw_body);

    ParsedEmail {
        from: from.trim().to_string(),
        subject: subject.trim().to_string(),
        date: date.trim().to_string(),
        text_body,
    }
}

fn unfold_headers(raw: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in raw.replace("\r\n", "\n").lines() {
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some((_, val)) = out.last_mut() {
                val.push(' ');
                val.push_str(line.trim());
            }
        } else if let Some((k, v)) = line.split_once(':') {
            out.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    out
}

fn header_value(headers: &[(String, String)], name: &str) -> Option<String> {
    let target = name.to_ascii_lowercase();
    headers
        .iter()
        .find(|(k, _)| k == &target)
        .map(|(_, v)| v.clone())
}

fn extract_body_text(content_type: &str, transfer_enc: &str, raw_body: &str) -> String {
    let ct_lower = content_type.to_ascii_lowercase();
    if ct_lower.contains("multipart/") {
        if let Some(boundary) = extract_boundary(content_type) {
            return parse_multipart(raw_body, &boundary);
        }
    }

    let decoded = decode_transfer_encoding(transfer_enc, raw_body);
    let text = String::from_utf8_lossy(&decoded).into_owned();
    if ct_lower.contains("text/html") || looks_like_html(&text) {
        strip_html(&text)
    } else {
        normalize_whitespace(&text)
    }
}

fn parse_multipart(body: &str, boundary: &str) -> String {
    let delim = format!("--{boundary}");
    let normalized = body.replace("\r\n", "\n");
    let mut plain_parts = Vec::new();
    let mut html_parts = Vec::new();

    for part in normalized.split(&delim).skip(1) {
        let trimmed = part.trim_start_matches(['\r', '\n']);
        if trimmed.starts_with("--") || trimmed.is_empty() {
            continue;
        }
        let (part_hdr_raw, part_body) = match trimmed.split_once("\n\n") {
            Some(pair) => pair,
            None => continue,
        };
        let hdrs = unfold_headers(part_hdr_raw);
        let ct = header_value(&hdrs, "content-type").unwrap_or_default();
        let cte = header_value(&hdrs, "content-transfer-encoding").unwrap_or_default();
        let ct_lower = ct.to_ascii_lowercase();

        if ct_lower.contains("multipart/") {
            if let Some(sub_b) = extract_boundary(&ct) {
                let sub = parse_multipart(part_body, &sub_b);
                if !sub.is_empty() {
                    plain_parts.push(sub);
                }
            }
            continue;
        }

        if ct_lower.contains("text/plain") || ct_lower.is_empty() {
            let bytes = decode_transfer_encoding(&cte, part_body);
            let txt = normalize_whitespace(&String::from_utf8_lossy(&bytes));
            if !txt.is_empty() {
                plain_parts.push(txt);
            }
        } else if ct_lower.contains("text/html") {
            let bytes = decode_transfer_encoding(&cte, part_body);
            let txt = strip_html(&String::from_utf8_lossy(&bytes));
            if !txt.is_empty() {
                html_parts.push(txt);
            }
        }
    }

    if !plain_parts.is_empty() {
        plain_parts.join("\n")
    } else {
        html_parts.join("\n")
    }
}

fn extract_boundary(content_type: &str) -> Option<String> {
    let lower = content_type.to_ascii_lowercase();
    let idx = lower.find("boundary=")?;
    let rest = content_type[idx + "boundary=".len()..].trim();
    if let Some(stripped) = rest.strip_prefix('"') {
        stripped.split('"').next().map(|s| s.to_string())
    } else {
        rest.split([';', ' ', '\t', '\r', '\n'])
            .next()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
}

fn decode_transfer_encoding(enc: &str, input: &str) -> Vec<u8> {
    let e = enc.trim().to_ascii_lowercase();
    if e == "base64" {
        decode_base64(input)
    } else if e == "quoted-printable" {
        decode_quoted_printable(input)
    } else {
        input.as_bytes().to_vec()
    }
}

/// 解码 RFC 2047 头部（如 `=?UTF-8?B?...?=` 或 `=?UTF-8?Q?...?=`）。
pub fn decode_rfc2047(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("=?") {
        let before = &rest[..start];
        // RFC 2047 相邻编码块之间的纯空白折叠忽略
        if !(out.ends_with(|_| true) && before.trim().is_empty() && start > 0) {
            out.push_str(before);
        }
        let after_start = &rest[start + 2..];
        let Some(q1) = after_start.find('?') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let after_q1 = &after_start[q1 + 1..];
        let Some(q2) = after_q1.find('?') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let encoding = &after_q1[..q2];
        let after_q2 = &after_q1[q2 + 1..];
        let Some(end) = after_q2.find("?=") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let payload = &after_q2[..end];
        let decoded = match encoding.to_ascii_uppercase().as_str() {
            "B" => String::from_utf8_lossy(&decode_base64(payload)).into_owned(),
            "Q" => {
                let qp = payload.replace('_', " ");
                String::from_utf8_lossy(&decode_quoted_printable(&qp)).into_owned()
            }
            _ => payload.to_string(),
        };
        out.push_str(&decoded);
        rest = &after_q2[end + 2..];
    }
    out.push_str(rest);
    out
}

pub fn decode_base64(input: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;

    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\t' | b'\r' | b'\n' => continue,
            _ => continue,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    out
}

pub fn decode_quoted_printable(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' {
            if i + 2 < bytes.len() && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                i += 3;
                continue;
            }
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
                continue;
            }
            if i + 2 < bytes.len() {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn looks_like_html(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("<html") || lower.contains("<body") || lower.contains("<div") || lower.contains("<p>")
}

pub fn strip_html(html: &str) -> String {
    let mut cleaned = remove_tag_block(html, "style");
    cleaned = remove_tag_block(&cleaned, "script");

    let mut out = String::with_capacity(cleaned.len());
    let mut in_tag = false;
    let mut tag_buf = String::new();
    for ch in cleaned.chars() {
        if ch == '<' {
            in_tag = true;
            tag_buf.clear();
        } else if ch == '>' && in_tag {
            in_tag = false;
            let tag_name = tag_buf
                .trim_start_matches('/')
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(
                tag_name.as_str(),
                "br" | "p" | "div" | "li" | "tr" | "td" | "th" | "h1" | "h2" | "h3" | "h4"
                    | "h5" | "h6" | "section" | "blockquote"
            ) {
                out.push(' ');
            }
        } else if in_tag {
            if tag_buf.len() < 24 {
                tag_buf.push(ch);
            }
        } else {
            out.push(ch);
        }
    }
    let decoded = decode_html_entities(&out);
    normalize_whitespace(&decoded)
}

fn remove_tag_block(input: &str, tag: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = String::with_capacity(input.len());
    let mut pos = 0;

    while let Some(rel_start) = lower[pos..].find(&open) {
        let start = pos + rel_start;
        out.push_str(&input[pos..start]);
        if let Some(rel_end) = lower[start..].find(&close) {
            pos = start + rel_end + close.len();
        } else {
            pos = input.len();
            break;
        }
    }
    out.push_str(&input[pos..]);
    out
}

fn decode_html_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        if let Some(semi) = after.find(';') {
            if semi <= 10 {
                let ent = &after[1..semi];
                let ch = match ent {
                    "nbsp" => Some(' '),
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                        u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
                    }
                    _ if ent.starts_with('#') => {
                        ent[1..].parse::<u32>().ok().and_then(char::from_u32)
                    }
                    _ => None,
                };
                if let Some(c) = ch {
                    out.push(c);
                    rest = &after[semi + 1..];
                    continue;
                }
            }
        }
        out.push('&');
        rest = &rest[amp + 1..];
    }
    out.push_str(rest);
    out
}

fn normalize_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if ch == '\r' || ch == '\n' {
            if !out.ends_with('\n') && !out.is_empty() {
                out.push('\n');
            }
            prev_space = false;
        } else if ch.is_whitespace() {
            if !prev_space && !out.ends_with('\n') {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rfc2047_and_multipart() {
        let hdr = "From: =?UTF-8?B?R2l0SHVi?= <noreply@github.com>\r\nSubject: =?UTF-8?Q?=E9=AA=8C=E8=AF=81=E7=A0=81_123456?=\r\nContent-Type: multipart/alternative; boundary=\"b1\"";
        let body = "--b1\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\nPHA+5oKo55qE6aqM6K+B56CB5pivOiA8Yj40ODI5MTA8L2I+PC9wPg==\r\n--b1--";
        let parsed = parse_email(hdr, body);
        assert_eq!(parsed.from, "GitHub <noreply@github.com>");
        assert_eq!(parsed.subject, "验证码 123456");
        assert!(parsed.text_body.contains("482910"));
    }

    #[test]
    fn test_strip_html() {
        let html = "<html><style>.a{color:red}</style><body><p>Your code is&nbsp;<b>998877</b>.</p></body></html>";
        assert_eq!(strip_html(html), "Your code is 998877.");
    }
}
