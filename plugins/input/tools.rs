//! 轻量实用小工具集：
//! - 纯 Rust 零依赖实现：MD5、SHA-256（支持文本 & 大文件流式计算）、Base64 编解码、CIDR 子网计算
//! - 多平台免 Key 并发翻译（Google / MyMemory / 有道），流式回调展示全部结果
//! - 极简二维码弹窗（基于 qrcode 矩阵 + Win32 GDI 绘制，零额外内存常驻，点击/Esc 关闭）

use std::net::Ipv4Addr;
use std::time::Duration;

// ── 1. MD5 (RFC 1321, 纯 Rust 零依赖，支持流式) ──────────────────────────────

pub(crate) fn md5_bytes(data: &[u8]) -> String {
    let mut h = Md5::new();
    h.update(data);
    h.finalize_hex()
}

struct Md5 {
    state: [u32; 4],
    count: u64,
    buf: [u8; 64],
    buf_len: usize,
}

impl Md5 {
    fn new() -> Self {
        Self {
            state: [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476],
            count: 0,
            buf: [0; 64],
            buf_len: 0,
        }
    }

    fn update(&mut self, mut input: &[u8]) {
        self.count += (input.len() as u64) * 8;
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if input.len() < need {
                self.buf[self.buf_len..self.buf_len + input.len()].copy_from_slice(input);
                self.buf_len += input.len();
                return;
            }
            self.buf[self.buf_len..64].copy_from_slice(&input[..need]);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
            input = &input[need..];
        }
        while input.len() >= 64 {
            let block: [u8; 64] = input[..64].try_into().unwrap();
            self.compress(&block);
            input = &input[64..];
        }
        if !input.is_empty() {
            self.buf[..input.len()].copy_from_slice(input);
            self.buf_len = input.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bits = self.count;
        let mut pad = [0u8; 64];
        pad[0] = 0x80;
        let pad_len = if self.buf_len < 56 {
            56 - self.buf_len
        } else {
            120 - self.buf_len
        };
        let mut tail = Vec::with_capacity(pad_len + 8);
        tail.extend_from_slice(&pad[..pad_len]);
        tail.extend_from_slice(&bits.to_le_bytes());
        self.count = 0; // avoid changing bits
        // feed directly without touching count
        let mut rem = tail.as_slice();
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            self.buf[self.buf_len..64].copy_from_slice(&rem[..need]);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
            rem = &rem[need..];
        }
        while rem.len() >= 64 {
            let block: [u8; 64] = rem[..64].try_into().unwrap();
            self.compress(&block);
            rem = &rem[64..];
        }
        let mut out = String::with_capacity(32);
        for w in self.state {
            for b in w.to_le_bytes() {
                out.push_str(&format!("{b:02x}"));
            }
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        const S: [u32; 64] = [
            7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
            5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
            4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
            6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
        ];
        const K: [u32; 64] = [
            0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
            0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
            0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
            0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
            0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
            0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
            0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
            0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
        ];
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (self.state[0], self.state[1], self.state[2], self.state[3]);
        for i in 0..64 {
            let (f, g) = if i < 16 {
                ((b & c) | ((!b) & d), i)
            } else if i < 32 {
                ((d & b) | ((!d) & c), (5 * i + 1) % 16)
            } else if i < 48 {
                (b ^ c ^ d, (3 * i + 5) % 16)
            } else {
                (c ^ (b | (!d)), (7 * i) % 16)
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]).rotate_left(S[i]));
            a = temp;
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
    }
}

// ── 2. SHA-256 (FIPS 180-4, 纯 Rust 零依赖，支持流式) ────────────────────────

pub(crate) fn sha256_bytes(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize_hex()
}

struct Sha256 {
    state: [u32; 8],
    count: u64,
    buf: [u8; 64],
    buf_len: usize,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            count: 0,
            buf: [0; 64],
            buf_len: 0,
        }
    }

    fn update(&mut self, mut input: &[u8]) {
        self.count += (input.len() as u64) * 8;
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if input.len() < need {
                self.buf[self.buf_len..self.buf_len + input.len()].copy_from_slice(input);
                self.buf_len += input.len();
                return;
            }
            self.buf[self.buf_len..64].copy_from_slice(&input[..need]);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
            input = &input[need..];
        }
        while input.len() >= 64 {
            let block: [u8; 64] = input[..64].try_into().unwrap();
            self.compress(&block);
            input = &input[64..];
        }
        if !input.is_empty() {
            self.buf[..input.len()].copy_from_slice(input);
            self.buf_len = input.len();
        }
    }

    fn finalize_bytes(mut self) -> [u8; 32] {
        let bits = self.count;
        let pad_len = if self.buf_len < 56 {
            56 - self.buf_len
        } else {
            120 - self.buf_len
        };
        let mut tail = vec![0u8; pad_len + 8];
        tail[0] = 0x80;
        tail[pad_len..].copy_from_slice(&bits.to_be_bytes());
        let mut rem = tail.as_slice();
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            self.buf[self.buf_len..64].copy_from_slice(&rem[..need]);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
            rem = &rem[need..];
        }
        while rem.len() >= 64 {
            let block: [u8; 64] = rem[..64].try_into().unwrap();
            self.compress(&block);
            rem = &rem[64..];
        }
        let mut out = [0u8; 32];
        for (i, w) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }

    fn finalize_hex(self) -> String {
        hex_lower(&self.finalize_bytes())
    }

    fn compress(&mut self, block: &[u8; 64]) {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
            0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
            0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
            0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
            0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
            0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
            0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
        ];
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        let add = [a, b, c, d, e, f, g, h];
        for i in 0..8 {
            self.state[i] = self.state[i].wrapping_add(add[i]);
        }
    }
}

// ── 3. Base64 编解码（纯 Rust 零依赖） ───────────────────────────────────────

pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        out.push(TABLE[b0 >> 2] as char);
        out.push(TABLE[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((b1 & 0x0f) << 2) | (b2 >> 6)] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[b2 & 0x3f] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn base64_decode_utf8(input: &str) -> Option<String> {
    let s = input.trim();
    if s.len() < 4 || s.len() % 4 != 0 {
        return None;
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks_exact(4) {
        let c0 = val(chunk[0])?;
        let c1 = val(chunk[1])?;
        out.push((c0 << 2) | (c1 >> 4));
        if chunk[2] != b'=' {
            let c2 = val(chunk[2])?;
            out.push((c1 << 4) | (c2 >> 2));
            if chunk[3] != b'=' {
                let c3 = val(chunk[3])?;
                out.push((c2 << 6) | c3);
            }
        } else if chunk[3] != b'=' {
            return None;
        }
    }
    String::from_utf8(out).ok()
}

// ── 4. CIDR 子网计算 ─────────────────────────────────────────────────────────

pub struct CidrInfo {
    pub network: String,
    pub broadcast: String,
    pub netmask: String,
    pub range: String,
    pub hosts: u64,
}

pub fn parse_cidr(input: &str) -> Option<CidrInfo> {
    let (ip_str, prefix_str) = input.trim().split_once('/')?;
    let ip: Ipv4Addr = ip_str.trim().parse().ok()?;
    let prefix: u32 = prefix_str.trim().parse().ok()?;
    if prefix > 32 {
        return None;
    }
    let mask = if prefix == 0 {
        0u32
    } else {
        (!0u32) << (32 - prefix)
    };
    let ip_u = u32::from(ip);
    let net = ip_u & mask;
    let bcast = net | (!mask);
    let total = 1u64 << (32 - prefix);
    let (first, last, hosts) = if prefix >= 31 {
        (net, bcast, total)
    } else {
        (net + 1, bcast - 1, total - 2)
    };
    Some(CidrInfo {
        network: Ipv4Addr::from(net).to_string(),
        broadcast: Ipv4Addr::from(bcast).to_string(),
        netmask: Ipv4Addr::from(mask).to_string(),
        range: format!("{} - {}", Ipv4Addr::from(first), Ipv4Addr::from(last)),
        hosts,
    })
}

// ── 5. 多平台并发翻译（免 Key + 火山 / 百度可选 API Key） ──────────────────

#[derive(Debug, Clone, Default)]
pub struct TranslateKeys {
    pub volc_access_key: String,
    pub volc_secret_key: String,
    pub baidu_app_id: String,
    pub baidu_secret_key: String,
    pub aliyun_access_key_id: String,
    pub aliyun_access_key_secret: String,
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k_pad = [0u8; 64];
    if key.len() > 64 {
        let mut h = Sha256::new();
        h.update(key);
        k_pad[..32].copy_from_slice(&h.finalize_bytes());
    } else {
        k_pad[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_pad[i];
        opad[i] ^= k_pad[i];
    }
    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(msg);
    let inner_hash = inner.finalize_bytes();

    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_hash);
    outer.finalize_bytes()
}

/// 将 Unix UTC 秒数格式化为 `(YYYYMMDDTHHMMSSZ, YYYYMMDD, YYYY-MM-DDTHH:MM:SSZ)`。
fn format_utc_xdate(secs: u64) -> (String, String, String) {
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;

    // Howard Hinnant civil_from_days
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };

    let short = format!("{y:04}{m:02}{d:02}");
    let compact = format!("{short}T{hour:02}{min:02}{sec:02}Z");
    let iso = format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z");
    (compact, short, iso)
}

#[derive(Debug, Clone)]
pub struct TranslateHit {
    pub provider: String,
    pub text: String,
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

fn url_encode_minimal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 创建挂载了系统 Schannel (`native-tls`) 的 HTTPS `ureq::Agent`（ureq 3.x）。
pub fn http_agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
}

pub fn translate_concurrent<F>(query: String, keys: TranslateKeys, on_hit: F)
where
    F: Fn(TranslateHit) + Send + Sync + 'static,
{
    let q = query.trim().to_string();
    if q.is_empty() {
        return;
    }
    let is_zh = has_cjk(&q);
    let (sl, tl) = if is_zh { ("zh-CN", "en") } else { ("en", "zh-CN") };
    let mm_pair = if is_zh { "zh|en" } else { "en|zh" };
    let enc = url_encode_minimal(&q);
    let cb = std::sync::Arc::new(on_hit);

    // 1) Google GTX 免 Key
    {
        let enc = enc.clone();
        let cb = cb.clone();
        let url = format!(
            "https://translate.googleapis.com/translate_a/single?client=gtx&sl={sl}&tl={tl}&dt=t&q={enc}"
        );
        std::thread::spawn(move || {
            let agent = http_agent(Duration::from_secs(5));
            if let Ok(resp) = agent.get(&url).call() {
                if let Ok(json) = resp.into_body().read_to_string().map_err(|e| e.to_string()).and_then(|s| serde_json::from_str::<serde_json::Value>(&s).map_err(|e| e.to_string())) {
                    if let Some(arr) = json.get(0).and_then(|v| v.as_array()) {
                        let mut text = String::new();
                        for part in arr {
                            if let Some(seg) = part.get(0).and_then(|v| v.as_str()) {
                                text.push_str(seg);
                            }
                        }
                        if !text.trim().is_empty() {
                            cb(TranslateHit {
                                provider: "GOOGLE".to_string(),
                                text: text.trim().to_string(),
                            });
                        }
                    }
                }
            }
        });
    }

    // 2) MyMemory 免 Key
    {
        let enc = enc.clone();
        let cb = cb.clone();
        let url = format!("https://api.mymemory.translated.net/get?q={enc}&langpair={mm_pair}");
        std::thread::spawn(move || {
            let agent = http_agent(Duration::from_secs(5));
            if let Ok(resp) = agent.get(&url).call() {
                if let Ok(json) = resp.into_body().read_to_string().map_err(|e| e.to_string()).and_then(|s| serde_json::from_str::<serde_json::Value>(&s).map_err(|e| e.to_string())) {
                    if let Some(t) = json
                        .get("responseData")
                        .and_then(|d| d.get("translatedText"))
                        .and_then(|v| v.as_str())
                    {
                        if !t.trim().is_empty() {
                            cb(TranslateHit {
                                provider: "MYMEM".to_string(),
                                text: t.trim().to_string(),
                            });
                        }
                    }
                }
            }
        });
    }

    // 3) 有道词典免 Key
    {
        let cb = cb.clone();
        let url = format!(
            "https://dict.youdao.com/jsonapi_s?doctype=json&jsonversion=4&q={enc}"
        );
        std::thread::spawn(move || {
            let agent = http_agent(Duration::from_secs(5));
            if let Ok(resp) = agent.get(&url).call() {
                if let Ok(json) = resp.into_body().read_to_string().map_err(|e| e.to_string()).and_then(|s| serde_json::from_str::<serde_json::Value>(&s).map_err(|e| e.to_string())) {
                    let hit = json
                        .get("fanyi")
                        .and_then(|f| f.get("tran"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .or_else(|| {
                            json.get("ec")
                                .and_then(|ec| ec.get("word"))
                                .and_then(|w| w.get(0))
                                .and_then(|w| w.get("trs"))
                                .and_then(|t| t.get(0))
                                .and_then(|t| t.get("tr"))
                                .and_then(|t| t.get(0))
                                .and_then(|t| t.get("l"))
                                .and_then(|l| l.get("i"))
                                .and_then(|i| i.get(0))
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string())
                        });
                    if let Some(text) = hit {
                        if !text.trim().is_empty() {
                            cb(TranslateHit {
                                provider: "有道".to_string(),
                                text: text.trim().to_string(),
                            });
                        }
                    }
                }
            }
        });
    }

    // 4) 火山翻译（Volcengine TranslateText V4 签名，需配置 AK/SK）
    let volc_ak = keys.volc_access_key.trim().to_string();
    let volc_sk = keys.volc_secret_key.trim().to_string();
    if !volc_ak.is_empty() && !volc_sk.is_empty() {
        let q = q.clone();
        let cb = cb.clone();
        let (src, tgt) = if is_zh { ("zh", "en") } else { ("en", "zh") };
        std::thread::spawn(move || {
            let host = "translate.volcengineapi.com";
            let service = "translate";
            let region = "cn-north-1";
            let query_str = "Action=TranslateText&Version=2020-06-01";
            let url = format!("https://{host}/?{query_str}");
            let body = serde_json::json!({
                "SourceLanguage": src,
                "TargetLanguage": tgt,
                "TextList": [q],
            })
            .to_string();
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let (x_date, short_date, _) = format_utc_xdate(now_secs);
            let payload_hash = sha256_bytes(body.as_bytes());
            let canonical_headers = format!(
                "host:{host}\nx-content-sha256:{payload_hash}\nx-date:{x_date}\n"
            );
            let signed_headers = "host;x-content-sha256;x-date";
            let canonical_request = format!(
                "POST\n/\n{query_str}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
            );
            let credential_scope = format!("{short_date}/{region}/{service}/request");
            let string_to_sign = format!(
                "HMAC-SHA256\n{x_date}\n{credential_scope}\n{}",
                sha256_bytes(canonical_request.as_bytes())
            );
            let k_date = hmac_sha256(volc_sk.as_bytes(), short_date.as_bytes());
            let k_region = hmac_sha256(&k_date, region.as_bytes());
            let k_service = hmac_sha256(&k_region, service.as_bytes());
            let k_signing = hmac_sha256(&k_service, b"request");
            let signature = hex_lower(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));
            let authorization = format!(
                "HMAC-SHA256 Credential={volc_ak}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
            );

            let agent = http_agent(Duration::from_secs(5));
            match agent
                .post(&url)
                .header("Host", host)
                .header("Content-Type", "application/json; charset=UTF-8")
                .header("X-Date", &x_date)
                .header("X-Content-Sha256", &payload_hash)
                .header("Authorization", &authorization)
                .send(&body)
            {
                Ok(resp) => match resp.into_body().read_to_string().map_err(|e| e.to_string()).and_then(|s| serde_json::from_str::<serde_json::Value>(&s).map_err(|e| e.to_string())) {
                    Ok(json) => {
                        let hit = json
                            .get("TranslationList")
                            .or_else(|| json.get("Result").and_then(|r| r.get("TranslationList")))
                            .and_then(|l| l.get(0))
                            .and_then(|item| item.get("Translation"))
                            .and_then(|v| v.as_str());
                        if let Some(text) = hit {
                            if !text.trim().is_empty() {
                                cb(TranslateHit {
                                    provider: "火山".to_string(),
                                    text: text.trim().to_string(),
                                });
                            }
                        } else {
                            crate::log::warn(format!("火山翻译返回异常 JSON: {json}"));
                        }
                    }
                    Err(e) => crate::log::warn(format!("火山翻译解析 JSON 失败: {e}")),
                },
                Err(ureq::Error::StatusCode(code)) => {
                    crate::log::warn(format!("翻译 HTTP {code}"));
                }
                Err(e) => crate::log::warn(format!("火山翻译请求失败: {e}")),
            }
        });
    }

    // 5) 百度翻译（通用文本翻译 VIP API，需配置 APP ID / 密钥）
    let baidu_id = keys.baidu_app_id.trim().to_string();
    let baidu_key = keys.baidu_secret_key.trim().to_string();
    if !baidu_id.is_empty() && !baidu_key.is_empty() {
        let q_raw = q.clone();
        let enc = enc.clone();
        let cb = cb.clone();
        let to = if is_zh { "en" } else { "zh" };
        std::thread::spawn(move || {
            let salt = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
                .to_string();
            let sign_src = format!("{baidu_id}{q_raw}{salt}{baidu_key}");
            let sign = md5_bytes(sign_src.as_bytes());
            let form = format!(
                "q={enc}&from=auto&to={to}&appid={}&salt={salt}&sign={sign}",
                url_encode_minimal(&baidu_id)
            );
            let agent = http_agent(Duration::from_secs(5));
            match agent
                .post("https://fanyi-api.baidu.com/api/trans/vip/translate")
                .header("Content-Type", "application/x-www-form-urlencoded")
                .send(&form)
            {
                Ok(resp) => match resp.into_body().read_to_string().map_err(|e| e.to_string()).and_then(|s| serde_json::from_str::<serde_json::Value>(&s).map_err(|e| e.to_string())) {
                    Ok(json) => {
                        if let Some(arr) = json.get("trans_result").and_then(|v| v.as_array()) {
                            let text: String = arr
                                .iter()
                                .filter_map(|item| item.get("dst").and_then(|v| v.as_str()))
                                .collect::<Vec<_>>()
                                .join("\n");
                            if !text.trim().is_empty() {
                                cb(TranslateHit {
                                    provider: "百度".to_string(),
                                    text: text.trim().to_string(),
                                });
                            }
                        } else {
                            crate::log::warn(format!("百度翻译返回异常 JSON: {json}"));
                        }
                    }
                    Err(e) => crate::log::warn(format!("百度翻译解析 JSON 失败: {e}")),
                },
                Err(ureq::Error::StatusCode(code)) => {
                    crate::log::warn(format!("百度翻译 HTTP {code}"));
                }
                Err(e) => crate::log::warn(format!("百度翻译请求失败: {e}")),
            }
        });
    }

    // 6) 阿里云机器翻译（TranslateGeneral，ACS3-HMAC-SHA256 签名，需配置 AccessKey ID / Secret）
    let ali_ak = keys.aliyun_access_key_id.trim().to_string();
    let ali_sk = keys.aliyun_access_key_secret.trim().to_string();
    if !ali_ak.is_empty() && !ali_sk.is_empty() {
        let enc = enc.clone();
        let cb = cb.clone();
        let to = if is_zh { "en" } else { "zh" };
        std::thread::spawn(move || {
            let host = "mt.aliyuncs.com";
            let action = "TranslateGeneral";
            let version = "2018-10-12";
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let (_, _, x_acs_date) = format_utc_xdate(now.as_secs());
            let nonce = format!("{}-{}", now.as_nanos(), std::process::id());
            let body = format!(
                "FormatType=text&Scene=general&SourceLanguage=auto&SourceText={enc}&TargetLanguage={to}"
            );
            let content_sha256 = sha256_bytes(body.as_bytes());
            let canonical_headers = format!(
                "host:{host}\nx-acs-action:{action}\nx-acs-content-sha256:{content_sha256}\nx-acs-date:{x_acs_date}\nx-acs-signature-nonce:{nonce}\nx-acs-version:{version}\n"
            );
            let signed_headers =
                "host;x-acs-action;x-acs-content-sha256;x-acs-date;x-acs-signature-nonce;x-acs-version";
            let canonical_request = format!(
                "POST\n/\n\n{canonical_headers}\n{signed_headers}\n{content_sha256}"
            );
            let string_to_sign = format!(
                "ACS3-HMAC-SHA256\n{}",
                sha256_bytes(canonical_request.as_bytes())
            );
            let signature = hex_lower(&hmac_sha256(ali_sk.as_bytes(), string_to_sign.as_bytes()));
            let authorization = format!(
                "ACS3-HMAC-SHA256 Credential={ali_ak},SignedHeaders={signed_headers},Signature={signature}"
            );

            let agent = http_agent(Duration::from_secs(5));
            match agent
                .post(&format!("https://{host}/"))
                .header("Host", host)
                .header("Content-Type", "application/x-www-form-urlencoded")
                .header("x-acs-action", action)
                .header("x-acs-version", version)
                .header("x-acs-date", &x_acs_date)
                .header("x-acs-signature-nonce", &nonce)
                .header("x-acs-content-sha256", &content_sha256)
                .header("Authorization", &authorization)
                .send(&body)
            {
                Ok(resp) => match resp.into_body().read_to_string().map_err(|e| e.to_string()).and_then(|s| serde_json::from_str::<serde_json::Value>(&s).map_err(|e| e.to_string())) {
                    Ok(json) => {
                        let hit = json
                            .get("Data")
                            .and_then(|d| d.get("Translated"))
                            .and_then(|v| v.as_str())
                            .or_else(|| {
                                json.get("TranslateGeneralResponse")
                                    .and_then(|r| r.get("Data"))
                                    .and_then(|d| d.get("Translated"))
                                    .and_then(|v| v.as_str())
                            });
                        if let Some(text) = hit {
                            if !text.trim().is_empty() {
                                cb(TranslateHit {
                                    provider: "阿里".to_string(),
                                    text: text.trim().to_string(),
                                });
                            }
                        } else {
                            crate::log::warn(format!("阿里云翻译返回异常 JSON: {json}"));
                        }
                    }
                    Err(e) => crate::log::warn(format!("阿里云翻译解析 JSON 失败: {e}")),
                },
                Err(ureq::Error::StatusCode(code)) => {
                    crate::log::warn(format!("阿里云翻译 HTTP {code}"));
                }
                Err(e) => crate::log::warn(format!("阿里云翻译请求失败: {e}")),
            }
        });
    }
}

// ── 6. 极简二维码弹窗（Win32 GDI，零常驻内存，点击/Esc 关闭） ────────────────

pub fn show_qr_popup(text: String) {
    std::thread::spawn(move || {
        use qrcode::{Color as QrColor, QrCode};
        use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
        use windows_sys::Win32::Graphics::Gdi::{
            BeginPaint, CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET,
            DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FW_NORMAL,
            FillRect, FrameRect, PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
        };
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
            GetSystemMetrics, IDC_ARROW, LoadCursorW, PostQuitMessage, RegisterClassW,
            SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, SetCursor, SetForegroundWindow, ShowWindow,
            TranslateMessage, WA_INACTIVE, WM_ACTIVATE, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN,
            WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
            WS_POPUP,
        };

        let Ok(code) = QrCode::new(text.as_bytes()) else {
            return;
        };
        const QR_SIZE: usize = 250;
        const HINT_H: i32 = 30;
        let modules = code.width();
        let quiet = 1usize; // 紧凑留白（1~2 个模块宽度即可稳定扫码）
        let total = modules + quiet * 2;
        let scale = (QR_SIZE / total).max(1);
        let draw_sz = (modules * scale).min(QR_SIZE);
        let pad = (QR_SIZE.saturating_sub(draw_sz)) / 2;
        let win_w = QR_SIZE as i32;
        let win_h = QR_SIZE as i32 + HINT_H;

        thread_local! {
            static QR_DATA: std::cell::RefCell<Option<(usize, usize, usize, usize, Vec<bool>)>> =
                const { std::cell::RefCell::new(None) };
        }
        let bits: Vec<bool> = code
            .to_colors()
            .into_iter()
            .map(|c| c == QrColor::Dark)
            .collect();
        QR_DATA.with(|c| {
            *c.borrow_mut() = Some((modules, scale, pad, QR_SIZE, bits));
        });

        fn crc32(data: &[u8]) -> u32 {
            let mut c = 0xFFFF_FFFFu32;
            for &b in data {
                c ^= u32::from(b);
                for _ in 0..8 {
                    c = if c & 1 != 0 {
                        (c >> 1) ^ 0xEDB8_8320
                    } else {
                        c >> 1
                    };
                }
            }
            !c
        }

        fn adler32(data: &[u8]) -> u32 {
            let (mut s1, mut s2) = (1u32, 0u32);
            for &b in data {
                s1 = (s1 + u32::from(b)) % 65521;
                s2 = (s2 + s1) % 65521;
            }
            (s2 << 16) | s1
        }

        fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], body: &[u8]) {
            out.extend_from_slice(&(body.len() as u32).to_be_bytes());
            let crc_start = out.len();
            out.extend_from_slice(chunk_type);
            out.extend_from_slice(body);
            let crc = crc32(&out[crc_start..]);
            out.extend_from_slice(&crc.to_be_bytes());
        }

        fn save_qr_png(
            modules: usize,
            scale: usize,
            pad: usize,
            img_sz: usize,
            bits: &[bool],
        ) -> Option<std::path::PathBuf> {
            let img_w = img_sz;
            let img_h = img_sz;
            let qr_span = modules * scale;

            // 构造 250×250 灰度扫描行（每行前 1 字节 filter=0），二维码居中留白
            let mut raw = Vec::with_capacity(img_h * (1 + img_w));
            for py in 0..img_h {
                raw.push(0); // filter type None
                let in_y = py >= pad && py < pad + qr_span;
                let my = if in_y { (py - pad) / scale } else { 0 };
                for px in 0..img_w {
                    let in_x = px >= pad && px < pad + qr_span;
                    let dark = in_y && in_x && bits[my * modules + (px - pad) / scale];
                    raw.push(if dark { 0 } else { 255 });
                }
            }

            // zlib 无压缩 stored blocks（零依赖、兼容所有 PNG 解码器）
            let mut zdata = Vec::with_capacity(raw.len() + 64);
            zdata.push(0x78); // CMF
            zdata.push(0x01); // FLG
            let chunks: Vec<&[u8]> = raw.chunks(65535).collect();
            for (i, ch) in chunks.iter().enumerate() {
                let is_last = if i + 1 == chunks.len() { 1u8 } else { 0u8 };
                let len = ch.len() as u16;
                zdata.push(is_last);
                zdata.extend_from_slice(&len.to_le_bytes());
                zdata.extend_from_slice(&(!len).to_le_bytes());
                zdata.extend_from_slice(ch);
            }
            zdata.extend_from_slice(&adler32(&raw).to_be_bytes());

            let mut png = Vec::with_capacity(zdata.len() + 128);
            png.extend_from_slice(b"\x89PNG\r\n\x1a\n");

            let mut ihdr = Vec::with_capacity(13);
            ihdr.extend_from_slice(&(img_w as u32).to_be_bytes());
            ihdr.extend_from_slice(&(img_h as u32).to_be_bytes());
            ihdr.push(8); // bit depth
            ihdr.push(0); // color type: grayscale
            ihdr.push(0); // compression
            ihdr.push(0); // filter
            ihdr.push(0); // interlace
            push_png_chunk(&mut png, b"IHDR", &ihdr);
            push_png_chunk(&mut png, b"IDAT", &zdata);
            push_png_chunk(&mut png, b"IEND", &[]);

            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let dir = std::env::var_os("USERPROFILE")
                .map(|u| std::path::PathBuf::from(u).join("Desktop"))
                .filter(|p| p.exists())
                .unwrap_or_else(crate::config::data_dir);
            let path = dir.join(format!("OneInput_QR_{ts}.png"));
            std::fs::write(&path, &png).ok()?;
            Some(path)
        }

        unsafe extern "system" fn qr_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            match msg {
                WM_SETCURSOR => {
                    unsafe {
                        SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW));
                    }
                    1
                }
                WM_PAINT => {
                    let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
                    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                    let white = unsafe { CreateSolidBrush(0x00FF_FFFF) };
                    let black = unsafe { CreateSolidBrush(0x0000_0000) };
                    let footer_bg = unsafe { CreateSolidBrush(0x00F9_F7F7) }; // #F7F7F9 (BGR)
                    let divider = unsafe { CreateSolidBrush(0x00EC_E8E8) };   // #E8E8EC (BGR)
                    let border = unsafe { CreateSolidBrush(0x00DC_D4D4) };    // #D4D4DC (BGR)

                    unsafe { FillRect(hdc, &ps.rcPaint, white) };
                    QR_DATA.with(|c| {
                        if let Some((modules, scale, pad, img_sz, ref bits)) = *c.borrow() {
                            // 1) 二维码主体（居中于 250×250 白色区域）
                            for y in 0..modules {
                                for x in 0..modules {
                                    if bits[y * modules + x] {
                                        let r = RECT {
                                            left: (pad + x * scale) as i32,
                                            top: (pad + y * scale) as i32,
                                            right: (pad + (x + 1) * scale) as i32,
                                            bottom: (pad + (y + 1) * scale) as i32,
                                        };
                                        unsafe { FillRect(hdc, &r, black) };
                                    }
                                }
                            }

                            // 2) 底部操作提示条
                            let top = img_sz as i32;
                            let w = img_sz as i32;
                            let footer_r = RECT {
                                left: 0,
                                top,
                                right: w,
                                bottom: top + HINT_H,
                            };
                            let div_r = RECT {
                                left: 0,
                                top,
                                right: w,
                                bottom: top + 1,
                            };
                            unsafe {
                                FillRect(hdc, &footer_r, footer_bg);
                                FillRect(hdc, &div_r, divider);

                                let face: Vec<u16> = "Microsoft YaHei UI\0".encode_utf16().collect();
                                let font = CreateFontW(
                                    -12,
                                    0,
                                    0,
                                    0,
                                    FW_NORMAL as i32,
                                    0,
                                    0,
                                    0,
                                    DEFAULT_CHARSET as u32,
                                    0,
                                    0,
                                    CLEARTYPE_QUALITY as u32,
                                    0,
                                    face.as_ptr(),
                                );
                                let old_font = SelectObject(hdc, font as _);
                                SetBkMode(hdc, TRANSPARENT as i32);
                                SetTextColor(hdc, 0x0070_6666); // #666670 (BGR)
                                let mut hint: Vec<u16> =
                                    "左键/Esc 关闭 · 右键/S 保存\0".encode_utf16().collect();
                                let mut text_r = RECT {
                                    left: 4,
                                    top: top + 1,
                                    right: w - 4,
                                    bottom: top + HINT_H,
                                };
                                DrawTextW(
                                    hdc,
                                    hint.as_mut_ptr(),
                                    -1,
                                    &mut text_r,
                                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                                );
                                SelectObject(hdc, old_font);
                                DeleteObject(font as _);

                                let full_r = RECT {
                                    left: 0,
                                    top: 0,
                                    right: w,
                                    bottom: top + HINT_H,
                                };
                                FrameRect(hdc, &full_r, border);
                            }
                        }
                    });
                    unsafe {
                        DeleteObject(white);
                        DeleteObject(black);
                        DeleteObject(footer_bg);
                        DeleteObject(divider);
                        DeleteObject(border);
                        EndPaint(hwnd, &ps);
                    }
                    0
                }
                WM_LBUTTONDOWN => {
                    unsafe { DestroyWindow(hwnd) };
                    0
                }
                WM_RBUTTONUP => {
                    let saved = QR_DATA.with(|c| {
                        c.borrow()
                            .as_ref()
                            .and_then(|(m, s, pad, sz, bits)| save_qr_png(*m, *s, *pad, *sz, bits))
                    });
                    if let Some(path) = saved {
                        let _ = std::process::Command::new("explorer.exe")
                            .arg(format!("/select,{}", path.to_string_lossy()))
                            .spawn();
                    }
                    unsafe { DestroyWindow(hwnd) };
                    0
                }
                WM_KEYDOWN => {
                    let vk = wparam as u16;
                    if vk == VK_ESCAPE {
                        unsafe { DestroyWindow(hwnd) };
                    } else if vk == 0x53 {
                        // S 键保存到桌面并定位
                        let saved = QR_DATA.with(|c| {
                            c.borrow().as_ref().and_then(|(m, s, pad, sz, bits)| {
                                save_qr_png(*m, *s, *pad, *sz, bits)
                            })
                        });
                        if let Some(path) = saved {
                            let _ = std::process::Command::new("explorer.exe")
                                .arg(format!("/select,{}", path.to_string_lossy()))
                                .spawn();
                        }
                        unsafe { DestroyWindow(hwnd) };
                    }
                    0
                }
                WM_ACTIVATE => {
                    if (wparam & 0xFFFF) as u32 == WA_INACTIVE {
                        unsafe { DestroyWindow(hwnd) };
                    }
                    0
                }
                WM_DESTROY => {
                    unsafe { PostQuitMessage(0) };
                    0
                }
                _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
            }
        }

        let cls: Vec<u16> = "OneInputQrPopup\0".encode_utf16().collect();
        let title: Vec<u16> = "OneInput 二维码\0".encode_utf16().collect();
        unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(qr_proc),
                hInstance: hinst,
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                lpszClassName: cls.as_ptr(),
                ..std::mem::zeroed()
            };
            RegisterClassW(&wc);
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let sh = GetSystemMetrics(SM_CYSCREEN);
            let x = (sw - win_w) / 2;
            let y = (sh - win_h) / 2;
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                cls.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                x,
                y,
                win_w,
                win_h,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
            let mut msg = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    });
}
