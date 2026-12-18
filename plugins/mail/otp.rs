//! 验证码提取引擎：支持自定义正则（纯 Rust 轻量引擎）、中英文关键词上下文提取与多码消歧。

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtpCandidate {
    pub code: String,
    pub context: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtpResult {
    pub primary: String,
    pub primary_context: String,
    pub alternatives: Vec<OtpCandidate>,
}

/// 从邮件主题与正文中提取主验证码与最多 2 个备选码（含简短上下文）。
/// 优先匹配账号级 custom_patterns，其次全局 custom_patterns，最后使用内置中英文上下文打分规则。
pub fn extract_otp_candidates(
    subject: &str,
    body: &str,
    account_patterns: &[String],
    global_patterns: &[String],
) -> Option<OtpResult> {
    let combined = format!("{subject}\n{body}");

    let mut custom_hit: Option<(String, String)> = None;
    for pat in account_patterns.iter().chain(global_patterns.iter()) {
        if let Some(code) = match_mini_regex(pat, &combined) {
            let trimmed = code.trim();
            if !trimmed.is_empty() {
                let ctx = find_snippet(&combined, trimmed);
                custom_hit = Some((trimmed.to_string(), ctx));
                break;
            }
        }
    }

    let mut scores: BTreeMap<String, (i32, String)> = BTreeMap::new();
    collect_keyword_candidates(subject, 10, &mut scores);
    collect_keyword_candidates(body, 0, &mut scores);

    if let Some((primary, primary_context)) = custom_hit {
        scores.remove(&primary);
        let alternatives = sorted_alternatives(scores, 2);
        return Some(OtpResult {
            primary,
            primary_context,
            alternatives,
        });
    }

    if scores.is_empty() {
        return None;
    }

    let mut ranked: Vec<(String, i32, String)> = scores
        .into_iter()
        .map(|(code, (score, ctx))| (code, score, ctx))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let (primary, _, primary_context) = ranked.remove(0);
    let alternatives = ranked
        .into_iter()
        .take(2)
        .map(|(code, _, context)| OtpCandidate { code, context })
        .collect();
    Some(OtpResult {
        primary,
        primary_context,
        alternatives,
    })
}

fn sorted_alternatives(
    scores: BTreeMap<String, (i32, String)>,
    limit: usize,
) -> Vec<OtpCandidate> {
    let mut ranked: Vec<(String, i32, String)> = scores
        .into_iter()
        .map(|(code, (score, ctx))| (code, score, ctx))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked
        .into_iter()
        .take(limit)
        .map(|(code, _, context)| OtpCandidate { code, context })
        .collect()
}

const KEYWORDS: &[&str] = &[
    "验证码",
    "校验码",
    "动态码",
    "安全码",
    "确认码",
    "登录码",
    "一次性密码",
    "verification code",
    "security code",
    "passcode",
    "one-time password",
    "otp",
    "pin",
    "code",
];

const DISTRACTOR_PREFIXES: &[&str] = &[
    "操作码",
    "参考码",
    "参考号",
    "交易码",
    "交易号",
    "流水号",
    "订单号",
    "运单号",
    "单号",
    "编号",
    "工单号",
    "工单",
    "序列号",
    "请求号",
    "业务号",
    "operation code",
    "op code",
    "reference",
    "order",
    "ticket",
    "request",
    "ref",
    "no.",
    "id",
];

fn collect_keyword_candidates(
    text: &str,
    base_bonus: i32,
    scores: &mut BTreeMap<String, (i32, String)>,
) {
    let lower = text.to_lowercase();

    for &kw in KEYWORDS {
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(kw) {
            let kw_start = search_from + rel;
            let kw_end = kw_start + kw.len();
            search_from = kw_end;

            // 英文关键词要求词边界，避免匹配 decode/encode 等
            if kw.is_ascii() {
                let prev_ok = kw_start == 0
                    || !lower[..kw_start]
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_ascii_alphanumeric());
                let next_ok = kw_end >= lower.len()
                    || !lower[kw_end..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphanumeric());
                if !prev_ok || !next_ok {
                    continue;
                }
            }

            // 1) 关键词后方 80 字符窗口
            let after_slice = take_chars(&text[kw_end..], 80);
            for (pos, tok) in scan_tokens(after_slice) {
                let tok_start = kw_end + pos;
                let tok_end = tok_start + tok.len();
                if !is_whole_token(text, tok_start, tok_end) || !is_plausible_otp(tok) {
                    continue;
                }
                let gap = &after_slice[..pos];
                let preceding = &text[..tok_start];
                let mut score = base_token_score(tok) + keyword_weight(kw) + base_bonus;
                score -= (pos / 8) as i32;

                if is_strong_after_predicate(gap) {
                    score += 55;
                } else if has_distractor_in_gap(gap) {
                    score -= 40;
                }
                if has_distractor_prefix(preceding) {
                    score -= 80;
                }

                let ctx = slice_context(text, tok_start, tok_end);
                merge_score(scores, tok, score, ctx);
            }

            // 2) 关键词前方 32 字符窗口（处理 "123456 is your verification code" 或 "123456 是您的验证码"）
            let before_slice = take_last_chars(&text[..kw_start], 32);
            let before_offset = kw_start - before_slice.len();
            for (pos, tok) in scan_tokens(before_slice) {
                let tok_start = before_offset + pos;
                let tok_end = tok_start + tok.len();
                if !is_whole_token(text, tok_start, tok_end) || !is_plausible_otp(tok) {
                    continue;
                }
                let between = &before_slice[pos + tok.len()..];
                let preceding = &text[..tok_start];
                let dist = before_slice.len().saturating_sub(pos + tok.len());

                let mut score = base_token_score(tok) + keyword_weight(kw) + base_bonus - 18;
                score -= (dist / 8) as i32;

                if is_strong_before_predicate(between) {
                    score += 40;
                } else if between.contains('的') {
                    // 如 "关于操作码135644的验证码为: 546854" 中的前置修饰语，显著降权
                    score -= 35;
                }
                if has_distractor_prefix(preceding) {
                    score -= 80;
                }

                let ctx = slice_context(text, tok_start, tok_end);
                merge_score(scores, tok, score, ctx);
            }
        }
    }
}

fn slice_context(text: &str, tok_start: usize, tok_end: usize) -> String {
    let before = take_last_chars(&text[..tok_start], 7);
    let after = take_chars(&text[tok_end..], 5);
    let tok = &text[tok_start..tok_end];
    format!("{before}{tok}{after}")
        .replace(['\r', '\n', '\t'], " ")
        .trim()
        .to_string()
}

fn find_snippet(text: &str, tok: &str) -> String {
    if let Some(pos) = text.find(tok) {
        slice_context(text, pos, pos + tok.len())
    } else {
        tok.to_string()
    }
}

fn merge_score(scores: &mut BTreeMap<String, (i32, String)>, tok: &str, score: i32, ctx: String) {
    scores
        .entry(tok.to_string())
        .and_modify(|(s, c)| {
            if score > *s {
                *s = score;
                *c = ctx.clone();
            }
        })
        .or_insert((score, ctx));
}

fn keyword_weight(kw: &str) -> i32 {
    match kw {
        "验证码" | "校验码" | "动态码" | "verification code" | "otp" => 35,
        "安全码" | "确认码" | "登录码" | "passcode" | "security code" => 22,
        _ => 10,
    }
}

fn base_token_score(tok: &str) -> i32 {
    let mut score = 50;
    if tok.bytes().all(|b| b.is_ascii_digit()) {
        score += 30;
        if tok.len() == 6 {
            score += 20;
        } else if tok.len() == 4 {
            score += 10;
        }
    } else {
        score += 10;
    }
    score
}

fn is_strong_after_predicate(gap: &str) -> bool {
    let trimmed = gap.trim();
    if trimmed.len() > 16 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let stripped = lower
        .trim_start_matches([':', '：', '=', '-', '#', ' ', '\t'])
        .trim();
    if stripped.is_empty() {
        return true;
    }
    matches!(
        stripped,
        "为" | "是" | "为:" | "为：" | "是:" | "是：" | "is" | "is:" | "are" | "g-"
    ) || matches!(
        stripped.trim_end_matches([':', '：', ' ']),
        "为" | "是" | "is" | "are"
    )
}

fn is_strong_before_predicate(between: &str) -> bool {
    let lower = between.trim().to_ascii_lowercase();
    lower == "is your"
        || lower == "is the"
        || lower == "is"
        || lower == "是您的"
        || lower == "是你的"
        || lower == "为您的"
        || lower == "为你的"
        || lower == "是"
        || lower == "为"
}

fn has_distractor_in_gap(gap: &str) -> bool {
    let lower = gap.to_lowercase();
    DISTRACTOR_PREFIXES.iter().any(|p| lower.contains(p))
}

fn has_distractor_prefix(preceding: &str) -> bool {
    let window = take_last_chars(preceding, 20);
    let cleaned = window
        .trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, ':' | '：' | '=' | '#' | '-' | '为' | '是')
        })
        .to_lowercase();
    DISTRACTOR_PREFIXES.iter().any(|&p| {
        if let Some(rest) = cleaned.strip_suffix(p) {
            if p.is_ascii() {
                rest.is_empty()
                    || !rest
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_ascii_alphanumeric())
            } else {
                true
            }
        } else {
            false
        }
    })
}

fn is_whole_token(text: &str, tok_start: usize, tok_end: usize) -> bool {
    let prev_ok = tok_start == 0
        || !text[..tok_start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric());
    let next_ok = tok_end >= text.len()
        || !text[tok_end..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric());
    if !prev_ok || !next_ok {
        return false;
    }

    // 排除邮箱地址前缀（如 90951484@qq.com）
    if text[tok_end..].starts_with('@') {
        return false;
    }

    // 排除 IP / 版本号 / 小数 / 日期时间片段（如 106.83.197.10、2026/12/18、10:19:44）
    let before = text[..tok_start].as_bytes();
    let after = text[tok_end..].as_bytes();
    for sep in [b'.', b'/', b':'] {
        if before.len() >= 2
            && before[before.len() - 1] == sep
            && before[before.len() - 2].is_ascii_digit()
        {
            return false;
        }
        if after.len() >= 2 && after[0] == sep && after[1].is_ascii_digit() {
            return false;
        }
    }

    true
}

fn scan_tokens(window: &str) -> Vec<(usize, &str)> {
    let mut tokens = Vec::new();
    let bytes = window.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            tokens.push((start, &window[start..i]));
        } else {
            i += 1;
        }
    }
    tokens
}

fn take_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

fn take_last_chars(s: &str, max_chars: usize) -> &str {
    let count = s.chars().count();
    if count <= max_chars {
        return s;
    }
    match s.char_indices().nth(count - max_chars) {
        Some((idx, _)) => &s[idx..],
        None => s,
    }
}

fn is_plausible_otp(tok: &str) -> bool {
    let len = tok.len();
    if !(4..=8).contains(&len) {
        return false;
    }
    let has_digit = tok.bytes().any(|b| b.is_ascii_digit());
    if !has_digit {
        return false;
    }
    // 排除常见年份（如 2024, 2025, 2026）
    if len == 4 && tok.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(y) = tok.parse::<u32>() {
            if (2015..=2035).contains(&y) {
                return false;
            }
        }
    }
    true
}

// ============================================================================
// 轻量正则引擎（支持字面量、\d \w \s .、[...]、(...) 捕获组、? * + {m} {m,n}）
// ============================================================================

#[derive(Debug, Clone)]
enum Atom {
    Literal(char),
    Any,
    Digit,
    Word,
    Space,
    Class { negated: bool, ranges: Vec<(char, char)> },
}

#[derive(Debug, Clone)]
struct Node {
    atom: Atom,
    min: usize,
    max: Option<usize>,
    group: Option<usize>,
}

pub fn match_mini_regex(pattern: &str, text: &str) -> Option<String> {
    let nodes = compile_mini_regex(pattern)?;
    let chars: Vec<char> = text.chars().collect();
    for start in 0..=chars.len() {
        let mut captures: Vec<Option<(usize, usize)>> = vec![None; 4];
        if let Some(end) = match_nodes(&nodes, &chars, start, &mut captures) {
            if let Some(Some((cs, ce))) = captures.get(1) {
                return Some(chars[*cs..*ce].iter().collect());
            }
            return Some(chars[start..end].iter().collect());
        }
    }
    None
}

fn compile_mini_regex(pattern: &str) -> Option<Vec<Node>> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    let mut group_id = 0usize;
    let mut current_group: Option<usize> = None;
    let mut nodes = Vec::new();

    while i < chars.len() {
        match chars[i] {
            '(' => {
                group_id += 1;
                current_group = Some(group_id);
                i += 1;
                continue;
            }
            ')' => {
                current_group = None;
                i += 1;
                continue;
            }
            _ => {}
        }

        let atom = match chars[i] {
            '\\' => {
                i += 1;
                if i >= chars.len() {
                    return None;
                }
                let a = match chars[i] {
                    'd' => Atom::Digit,
                    'w' => Atom::Word,
                    's' => Atom::Space,
                    c => Atom::Literal(c),
                };
                i += 1;
                a
            }
            '.' => {
                i += 1;
                Atom::Any
            }
            '[' => {
                i += 1;
                let negated = if i < chars.len() && chars[i] == '^' {
                    i += 1;
                    true
                } else {
                    false
                };
                let mut ranges = Vec::new();
                while i < chars.len() && chars[i] != ']' {
                    let c1 = chars[i];
                    if i + 2 < chars.len() && chars[i + 1] == '-' && chars[i + 2] != ']' {
                        let c2 = chars[i + 2];
                        ranges.push((c1, c2));
                        i += 3;
                    } else {
                        ranges.push((c1, c1));
                        i += 1;
                    }
                }
                if i >= chars.len() || chars[i] != ']' {
                    return None;
                }
                i += 1;
                Atom::Class { negated, ranges }
            }
            c => {
                i += 1;
                Atom::Literal(c)
            }
        };

        let (min, max) = if i < chars.len() {
            match chars[i] {
                '?' => {
                    i += 1;
                    (0, Some(1))
                }
                '*' => {
                    i += 1;
                    (0, None)
                }
                '+' => {
                    i += 1;
                    (1, None)
                }
                '{' => {
                    let mut j = i + 1;
                    while j < chars.len() && chars[j] != '}' {
                        j += 1;
                    }
                    if j < chars.len() {
                        let spec: String = chars[i + 1..j].iter().collect();
                        i = j + 1;
                        if let Some((a, b)) = spec.split_once(',') {
                            let min_v = a.trim().parse::<usize>().ok()?;
                            let max_v = if b.trim().is_empty() {
                                None
                            } else {
                                Some(b.trim().parse::<usize>().ok()?)
                            };
                            (min_v, max_v)
                        } else {
                            let n = spec.trim().parse::<usize>().ok()?;
                            (n, Some(n))
                        }
                    } else {
                        (1, Some(1))
                    }
                }
                _ => (1, Some(1)),
            }
        } else {
            (1, Some(1))
        };

        nodes.push(Node {
            atom,
            min,
            max,
            group: current_group,
        });
    }

    Some(nodes)
}

fn match_nodes(
    nodes: &[Node],
    chars: &[char],
    pos: usize,
    captures: &mut Vec<Option<(usize, usize)>>,
) -> Option<usize> {
    if nodes.is_empty() {
        return Some(pos);
    }
    let node = &nodes[0];
    let rest = &nodes[1..];

    let max_possible = match node.max {
        Some(m) => m.min(chars.len().saturating_sub(pos)),
        None => chars.len().saturating_sub(pos),
    };

    let mut matched = 0usize;
    while matched < max_possible && atom_matches(&node.atom, chars[pos + matched]) {
        matched += 1;
    }

    if matched < node.min {
        return None;
    }

    // 贪婪回溯
    for count in (node.min..=matched).rev() {
        let prev_cap = node.group.and_then(|g| captures.get(g).cloned()).flatten();
        if let Some(g) = node.group {
            if g < captures.len() {
                let start = prev_cap.map_or(pos, |(s, _)| s);
                captures[g] = Some((start, pos + count));
            }
        }
        if let Some(end) = match_nodes(rest, chars, pos + count, captures) {
            return Some(end);
        }
        if let Some(g) = node.group {
            if g < captures.len() {
                captures[g] = prev_cap;
            }
        }
    }

    None
}

fn atom_matches(atom: &Atom, c: char) -> bool {
    match atom {
        Atom::Literal(t) => c == *t,
        Atom::Any => c != '\n',
        Atom::Digit => c.is_ascii_digit(),
        Atom::Word => c.is_ascii_alphanumeric() || c == '_',
        Atom::Space => c.is_whitespace(),
        Atom::Class { negated, ranges } => {
            let hit = ranges.iter().any(|(a, b)| c >= *a && c <= *b);
            if *negated { !hit } else { hit }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cn_and_en_otps() {
        assert_eq!(
            extract_otp_candidates("登录验证", "您的验证码是：482910，5分钟内有效。", &[], &[])
                .map(|r| r.primary),
            Some("482910".into())
        );
        assert_eq!(
            extract_otp_candidates(
                "GitHub sudo",
                "Please enter verification code G-918273 to continue.",
                &[],
                &[]
            )
            .map(|r| r.primary),
            Some("918273".into())
        );
        assert_eq!(
            extract_otp_candidates(
                "Security Alert",
                "Your one-time passcode is A7B9C2 (valid in 2026).",
                &[],
                &[]
            )
            .map(|r| r.primary),
            Some("A7B9C2".into())
        );
        assert_eq!(
            extract_otp_candidates(
                "Sign in",
                "123987 is your verification code for login.",
                &[],
                &[]
            )
            .map(|r| r.primary),
            Some("123987".into())
        );
    }

    #[test]
    fn test_multi_code_disambiguation() {
        let res = extract_otp_candidates(
            "安全通知",
            "您这次关于操作码135644的验证码为: 546854，请勿转发。",
            &[],
            &[],
        )
        .unwrap();
        assert_eq!(res.primary, "546854");
        assert!(res.primary_context.contains("验证码为"));
        assert_eq!(res.alternatives.len(), 1);
        assert_eq!(res.alternatives[0].code, "135644");
        assert!(res.alternatives[0].context.contains("操作码135644"));

        let en_res = extract_otp_candidates(
            "Request",
            "For reference ID 889900, your security code is: 654321",
            &[],
            &[],
        )
        .unwrap();
        assert_eq!(en_res.primary, "654321");
        assert_eq!(en_res.alternatives.len(), 1);
        assert_eq!(en_res.alternatives[0].code, "889900");
    }

    #[test]
    fn test_custom_mini_regex_with_alternatives() {
        let pats = vec![r"校验码[：:]\s*([A-Z0-9]{6})".to_string()];
        let res = extract_otp_candidates(
            "通知",
            "操作码 112233，本次校验码：K9M2P4，安全码：778899",
            &pats,
            &[],
        )
        .unwrap();
        assert_eq!(res.primary, "K9M2P4");
        assert!(res.alternatives.iter().any(|a| a.code == "778899"));
    }

    #[test]
    fn test_no_window_boundary_number_split() {
        let body = "本次安全验证码 129487 验证码将在 10 分钟后失效，请勿向任何人泄露，当前正在注册 目标账号 909514844@qq.com 887766@qq.com IP 106.83.197.10";
        let res = extract_otp_candidates("安全验证", body, &[], &[]).unwrap();
        assert_eq!(res.primary, "129487");
        assert!(
            res.alternatives.is_empty(),
            "不应把邮箱账号或 IP 识别为备选码: {:?}",
            res.alternatives
        );
    }
}
