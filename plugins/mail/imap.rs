//! 轻量级 IMAP over TLS 客户端（基于 native-tls，零额外 IMAP crate 依赖）。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use native_tls::{TlsConnector, TlsStream};

#[derive(Debug, Clone)]
pub struct FetchedMessage {
    #[allow(dead_code)]
    pub uid: u32,
    pub raw_headers: String,
    pub raw_body: String,
}

#[derive(Debug, Clone)]
pub struct MailboxPollResult {
    pub uid_validity: u32,
    pub latest_uid: u32,
    pub messages: Vec<FetchedMessage>,
}

pub struct ImapClient {
    reader: BufReader<TlsStream<TcpStream>>,
    tag_seq: u32,
}

impl ImapClient {
    pub fn connect(host: &str, port: u16, timeout: Duration) -> Result<Self, String> {
        let addr_str = format!("{host}:{port}");
        let addr = addr_str
            .to_socket_addrs()
            .map_err(|e| format!("DNS 解析失败({addr_str}): {e}"))?
            .next()
            .ok_or_else(|| format!("未解析到地址: {addr_str}"))?;

        let tcp = TcpStream::connect_timeout(&addr, timeout)
            .map_err(|e| format!("TCP 连接失败({addr_str}): {e}"))?;
        let _ = tcp.set_read_timeout(Some(timeout));
        let _ = tcp.set_write_timeout(Some(timeout));

        let connector = TlsConnector::new().map_err(|e| format!("TLS 初始化失败: {e}"))?;
        let tls = connector
            .connect(host, tcp)
            .map_err(|e| format!("TLS 握手失败({host}): {e}"))?;

        let mut client = Self {
            reader: BufReader::new(tls),
            tag_seq: 0,
        };
        let greeting = client.read_line_crlf()?;
        if !greeting.starts_with("* OK") && !greeting.starts_with("* PREAUTH") {
            return Err(format!("IMAP 握手异常: {greeting}"));
        }
        Ok(client)
    }

    pub fn login(&mut self, user: &str, pass: &str) -> Result<(), String> {
        let cmd = format!(
            "LOGIN \"{}\" \"{}\"",
            escape_imap_str(user),
            escape_imap_str(pass)
        );
        self.run_cmd(&cmd).map(|_| ())
    }

    pub fn select(&mut self, mailbox: &str) -> Result<(u32, u32), String> {
        let cmd = format!("SELECT \"{}\"", escape_imap_str(mailbox));
        let lines = self.run_cmd(&cmd)?;
        let mut uid_validity = 0u32;
        let mut uid_next = 0u32;
        for line in &lines {
            if let Some(v) = parse_bracket_u32(line, "UIDVALIDITY") {
                uid_validity = v;
            }
            if let Some(v) = parse_bracket_u32(line, "UIDNEXT") {
                uid_next = v;
            }
        }
        Ok((uid_validity, uid_next))
    }

    /// 搜索 UID；若 `since_uid > 0`，则仅查 `UID <since_uid+1>:*`；否则查全部 UID。
    pub fn uid_search(&mut self, since_uid: u32) -> Result<Vec<u32>, String> {
        let cmd = if since_uid > 0 {
            format!("UID SEARCH UID {}:*", since_uid + 1)
        } else {
            "UID SEARCH ALL".to_string()
        };
        let lines = self.run_cmd(&cmd)?;
        let mut uids = Vec::new();
        for line in &lines {
            if let Some(rest) = line.strip_prefix("* SEARCH") {
                for tok in rest.split_whitespace() {
                    if let Ok(u) = tok.parse::<u32>() {
                        if u > since_uid {
                            uids.push(u);
                        }
                    }
                }
            }
        }
        uids.sort_unstable();
        uids.dedup();
        Ok(uids)
    }

    pub fn uid_fetch(&mut self, uid: u32) -> Result<FetchedMessage, String> {
        let cmd = format!(
            "UID FETCH {uid} (BODY.PEEK[HEADER.FIELDS (FROM SUBJECT DATE CONTENT-TYPE CONTENT-TRANSFER-ENCODING)] BODY.PEEK[TEXT])"
        );
        let tag = self.next_tag();
        self.write_cmd(&tag, &cmd)?;

        let mut raw_headers = String::new();
        let mut raw_body = String::new();

        loop {
            let line = self.read_line_crlf()?;
            if line.starts_with(&tag) {
                let status = line[tag.len()..].trim();
                if status.starts_with("OK") {
                    break;
                }
                return Err(format!("IMAP FETCH 失败: {line}"));
            }
            // 检查是否包含 literal {N}
            if let Some(lit_len) = parse_literal_len(&line) {
                let data = self.read_exact_bytes(lit_len)?;
                let text = String::from_utf8_lossy(&data).into_owned();
                let upper = line.to_ascii_uppercase();
                if upper.contains("HEADER.FIELDS") {
                    raw_headers = text;
                } else if upper.contains("BODY[TEXT]") {
                    raw_body = text;
                }
                // literal 后可能紧跟同一 FETCH 响应的后续部分（甚至另一个 literal）
                // 继续循环读取剩余片段
            }
        }

        Ok(FetchedMessage {
            uid,
            raw_headers,
            raw_body,
        })
    }

    pub fn logout(mut self) {
        let _ = self.run_cmd("LOGOUT");
    }

    fn next_tag(&mut self) -> String {
        self.tag_seq += 1;
        format!("A{:04}", self.tag_seq)
    }

    fn write_cmd(&mut self, tag: &str, cmd: &str) -> Result<(), String> {
        let line = format!("{tag} {cmd}\r\n");
        let stream = self.reader.get_mut();
        stream
            .write_all(line.as_bytes())
            .and_then(|_| stream.flush())
            .map_err(|e| format!("IMAP 发送失败: {e}"))
    }

    fn run_cmd(&mut self, cmd: &str) -> Result<Vec<String>, String> {
        let tag = self.next_tag();
        self.write_cmd(&tag, cmd)?;
        let mut lines = Vec::new();
        loop {
            let line = self.read_line_crlf()?;
            if let Some(lit_len) = parse_literal_len(&line) {
                let _ = self.read_exact_bytes(lit_len)?;
            }
            if line.starts_with(&tag) {
                let status = line[tag.len()..].trim();
                if status.starts_with("OK") {
                    return Ok(lines);
                }
                return Err(format!("IMAP 命令失败({}): {}", cmd_name(cmd), status));
            }
            lines.push(line);
        }
    }

    fn read_line_crlf(&mut self) -> Result<String, String> {
        let mut buf = Vec::with_capacity(256);
        let n = self
            .reader
            .read_until(b'\n', &mut buf)
            .map_err(|e| format!("IMAP 读取失败: {e}"))?;
        if n == 0 {
            return Err("IMAP 连接已断开".into());
        }
        while buf.ends_with(b"\n") || buf.ends_with(b"\r") {
            buf.pop();
        }
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    fn read_exact_bytes(&mut self, len: usize) -> Result<Vec<u8>, String> {
        let mut buf = vec![0u8; len];
        self.reader
            .read_exact(&mut buf)
            .map_err(|e| format!("IMAP 读取数据块({len}B)失败: {e}"))?;
        Ok(buf)
    }
}

/// 校验邮箱连接、登录与邮箱目录是否可用。
pub fn verify_mailbox(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    mailbox: &str,
) -> Result<(u32, u32), String> {
    let mut client = ImapClient::connect(host, port, Duration::from_secs(10))?;
    client.login(username, password)?;
    let info = client.select(mailbox)?;
    client.logout();
    Ok(info)
}

/// 轮询指定邮箱的最新未读/新增邮件（最多拉取最新 `max_fetch` 封）。
pub fn poll_mailbox(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    mailbox: &str,
    known_uid_validity: u32,
    known_last_uid: u32,
    max_fetch: usize,
) -> Result<MailboxPollResult, String> {
    let mut client = ImapClient::connect(host, port, Duration::from_secs(12))?;
    client.login(username, password)?;
    let (uid_validity, _uid_next) = client.select(mailbox)?;

    let effective_last = if known_uid_validity != 0 && known_uid_validity == uid_validity {
        known_last_uid
    } else {
        0
    };

    let uids = client.uid_search(effective_last)?;
    let latest_uid = uids.last().copied().unwrap_or(effective_last);

    let to_fetch: Vec<u32> = if uids.len() > max_fetch {
        uids[uids.len() - max_fetch..].to_vec()
    } else {
        uids
    };

    let mut messages = Vec::with_capacity(to_fetch.len());
    for uid in to_fetch.into_iter().rev() {
        if let Ok(msg) = client.uid_fetch(uid) {
            messages.push(msg);
        }
    }
    client.logout();

    Ok(MailboxPollResult {
        uid_validity,
        latest_uid,
        messages,
    })
}

fn escape_imap_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn cmd_name(cmd: &str) -> &str {
    cmd.split_whitespace().next().unwrap_or(cmd)
}

fn parse_bracket_u32(line: &str, key: &str) -> Option<u32> {
    let upper = line.to_ascii_uppercase();
    let idx = upper.find(key)?;
    let rest = line[idx + key.len()..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().ok()
}

fn parse_literal_len(line: &str) -> Option<usize> {
    let trimmed = line.trim_end();
    if !trimmed.ends_with('}') {
        return None;
    }
    let open = trimmed.rfind('{')?;
    let num = &trimmed[open + 1..trimmed.len() - 1];
    num.parse::<usize>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_imap_helpers() {
        assert_eq!(
            parse_bracket_u32("* OK [UIDVALIDITY 170000123] UIDs valid", "UIDVALIDITY"),
            Some(170000123)
        );
        assert_eq!(
            parse_literal_len("* 12 FETCH (UID 45 BODY[HEADER.FIELDS (FROM)] {128}"),
            Some(128)
        );
        assert_eq!(escape_imap_str(r#"a"b\c"#), r#"a\"b\\c"#);
    }
}
