#![allow(dead_code)]
//! 内置输入规则引擎：IP/端口识别（Ping/SSH/RDP/TCP）、端口反查（:8080）、快捷计算器、CIDR、时间戳、Base64、二维码、翻译与网页搜索。

use std::net::Ipv4Addr;

use super::config::InputConfig;

#[derive(Debug, Clone)]
pub struct ParsedNet {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    pub is_ip: bool,
}

#[derive(Debug, Clone)]
pub enum ActionKind {
    Ping { host: String },
    Ssh { user: Option<String>, host: String, port: Option<u16> },
    Rdp { host: String, port: Option<u16> },
    TcpProbe { host: String, port: u16 },
    PortLookup { port: u16 },
    Exec { command: String },
    Url { url: String },
    Copy { text: String },
    CopyFile { path: String },
    ShowQr { text: String },
    OpenFile { path: String },
    RevealFile { path: String },
    RebuildIndex,
    OpenConfig,
}

#[derive(Debug, Clone)]
pub struct FileMeta {
    pub path: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub mtime: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ResultItem {
    pub title: String,
    pub subtitle: String,
    pub badge: String,
    #[allow(dead_code)]
    pub is_file: bool,
    pub action: ActionKind,
    /// 文件或次级动作（Ctrl+Enter 触发，如资源管理器定位）
    pub alt_action: Option<ActionKind>,
    /// 文件搜索条目的元数据（仅文件/文件夹结果填充）
    pub file_meta: Option<FileMeta>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputMode {
    Auto,
    File,
    Translate,
    Web,
    Calc,
    Base64,
    Qr,
    Ping,
    Ssh,
    Rdp,
    Tcp,
    Color,
    Url,
}

#[derive(Debug, Clone)]
pub struct ModeOption {
    pub mode: InputMode,
    #[allow(dead_code)]
    pub label: String,
    pub title: String,
    #[allow(dead_code)]
    pub subtitle: String,
    pub badge: String,
}

impl InputMode {
    pub const ALL: [InputMode; 13] = [
        InputMode::Auto,
        InputMode::File,
        InputMode::Translate,
        InputMode::Web,
        InputMode::Calc,
        InputMode::Base64,
        InputMode::Qr,
        InputMode::Ping,
        InputMode::Ssh,
        InputMode::Rdp,
        InputMode::Tcp,
        InputMode::Color,
        InputMode::Url,
    ];

    pub fn shortcut_key(&self) -> &'static str {
        match self {
            InputMode::Auto => "auto",
            InputMode::File => "file",
            InputMode::Translate => "translate",
            InputMode::Web => "web",
            InputMode::Calc => "calc",
            InputMode::Base64 => "base64",
            InputMode::Qr => "qr",
            InputMode::Ping => "ping",
            InputMode::Ssh => "ssh",
            InputMode::Rdp => "rdp",
            InputMode::Tcp => "tcp",
            InputMode::Color => "color",
            InputMode::Url => "url",
        }
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            InputMode::Auto => "自动",
            InputMode::File => "文件",
            InputMode::Translate => "翻译",
            InputMode::Web => "网页",
            InputMode::Calc => "计算",
            InputMode::Base64 => "B64",
            InputMode::Qr => "二维码",
            InputMode::Ping => "Ping",
            InputMode::Ssh => "SSH",
            InputMode::Rdp => "RDP",
            InputMode::Tcp => "TCP",
            InputMode::Color => "颜色",
            InputMode::Url => "URL",
        }
    }

    pub fn placeholder(&self) -> &'static str {
        match self {
            InputMode::Auto => "输入搜索 / 1 文件 / 2 网页 / 3 翻译 / 4 B64 / 5 二维码...",
            InputMode::File => "搜索本地文件（支持 r: 正则）...",
            InputMode::Translate => "输入中/英文，回车并发翻译...",
            InputMode::Web => "输入网页搜索关键词...",
            InputMode::Calc => "如 12*34+5...",
            InputMode::Base64 => "输入待编/解码文本...",
            InputMode::Qr => "输入文本生成二维码弹窗...",
            InputMode::Ping => "输入 IP 或域名...",
            InputMode::Ssh => "user@ip:port...",
            InputMode::Rdp => "ip 或 ip:port...",
            InputMode::Tcp => "ip:port 探测...",
            InputMode::Color => "输入 #hex / rgb(...) / rgba(...) 预览颜色...",
            InputMode::Url => "输入待 URL 编/解码文本...",
        }
    }
}

pub struct RuleEngine;

impl RuleEngine {
    pub fn load() -> Self {
        Self
    }

    pub fn apply_mode_shortcuts(
        opts: &mut [ModeOption],
        shortcuts: &std::collections::HashMap<String, String>,
    ) {
        for opt in opts {
            let key = opt.mode.shortcut_key();
            if let Some(raw) = shortcuts.get(key) {
                if let Some(ch) = raw.trim().chars().next() {
                    opt.title = format!("{ch}:{}", opt.title);
                }
            }
        }
    }

    /// 供顶部工具箱按钮使用的模式选项列表（顺序与标签严格按约定）。
    pub fn mode_options(&self) -> Vec<ModeOption> {
        vec![
            ModeOption {
                mode: InputMode::Auto,
                label: "自动".to_string(),
                title: "自动识别".to_string(),
                subtitle: "按输入智能识别 IP / 命令 / 文件".to_string(),
                badge: "AUTO".to_string(),
            },
            ModeOption {
                mode: InputMode::File,
                label: "文件".to_string(),
                title: "文件搜索".to_string(),
                subtitle: "毫秒级检索 Arke / 自建 index.bin".to_string(),
                badge: "FILE".to_string(),
            },
            ModeOption {
                mode: InputMode::Translate,
                label: "翻译".to_string(),
                title: "多平台翻译".to_string(),
                subtitle: "回车并发翻译".to_string(),
                badge: "TR".to_string(),
            },
            ModeOption {
                mode: InputMode::Web,
                label: "网页".to_string(),
                title: "网页搜索".to_string(),
                subtitle: "Bing / 百度 / Google / GitHub".to_string(),
                badge: "WEB".to_string(),
            },
            ModeOption {
                mode: InputMode::Calc,
                label: "计算".to_string(),
                title: "快捷计算器".to_string(),
                subtitle: String::new(),
                badge: "=".to_string(),
            },
            ModeOption {
                mode: InputMode::Base64,
                label: "B64".to_string(),
                title: "Base64 编解码".to_string(),
                subtitle: String::new(),
                badge: "B64".to_string(),
            },
            ModeOption {
                mode: InputMode::Qr,
                label: "二维码".to_string(),
                title: "生成二维码".to_string(),
                subtitle: String::new(),
                badge: "QR".to_string(),
            },
            ModeOption {
                mode: InputMode::Ping,
                label: "Ping".to_string(),
                title: "Ping 连通性".to_string(),
                subtitle: "持续 ping -t 目标主机".to_string(),
                badge: "PING".to_string(),
            },
            ModeOption {
                mode: InputMode::Ssh,
                label: "SSH".to_string(),
                title: "SSH 连接".to_string(),
                subtitle: "支持 user@host:port".to_string(),
                badge: "SSH".to_string(),
            },
            ModeOption {
                mode: InputMode::Rdp,
                label: "RDP".to_string(),
                title: "RDP 远程桌面".to_string(),
                subtitle: "启动 mstsc /v:host[:port]".to_string(),
                badge: "RDP".to_string(),
            },
            ModeOption {
                mode: InputMode::Tcp,
                label: "TCP".to_string(),
                title: "TCP 端口探测".to_string(),
                subtitle: "毫秒级检测 host:port 可达性".to_string(),
                badge: "TCP".to_string(),
            },
            ModeOption {
                mode: InputMode::Color,
                label: "颜色".to_string(),
                title: "颜色预览".to_string(),
                subtitle: "支持 #hex / rgb / rgba".to_string(),
                badge: "CLR".to_string(),
            },
            ModeOption {
                mode: InputMode::Url,
                label: "URL".to_string(),
                title: "URL 编解码".to_string(),
                subtitle: "自动输出编码与解码结果".to_string(),
                badge: "URL".to_string(),
            },
        ]
    }

    /// 按指定模式评估用户输入；Auto 模式走完整智能识别。
    pub fn evaluate_with_mode(
        &self,
        raw_input: &str,
        cfg: &InputConfig,
        mode: &InputMode,
    ) -> (Vec<ResultItem>, Option<ParsedNet>, bool) {
        let input = raw_input.trim();
        if input.is_empty() {
            return (Vec::new(), None, false);
        }

        match mode {
            InputMode::Auto => {
                let q = input;
                let is_regex_file = q.starts_with("r:")
                    || q.starts_with("rg:")
                    || q.starts_with("re:")
                    || q.starts_with("regex:")
                    || (q.len() >= 2 && q.starts_with('/') && q.ends_with('/'));
                if is_regex_file {
                    return (Vec::new(), None, true);
                }

                let (items, net) = self.evaluate(raw_input, cfg);
                let allow_files = !q.starts_with('=')
                    && !q.starts_with(':')
                    && !q.starts_with("> ")
                    && !q.starts_with("g ")
                    && !q.starts_with("b ")
                    && !q.starts_with("bd ")
                    && !q.starts_with("gh ")
                    && !q.starts_with("百度 ")
                    && !q.starts_with("github ")
                    && !q.starts_with("tr ")
                    && !q.starts_with("翻译 ")
                    && !q.starts_with("qr ")
                    && !q.starts_with("二维码 ")
                    && !q.starts_with("b64 ")
                    && !q.starts_with("base64 ")
                    && !q.starts_with("url ")
                    && !is_known_cli_command(q);

                // 自动模式兜底偏好：当偏好为 Web 且无特定规则命中时，优先走网页搜索而非文件搜索
                if allow_files
                    && items.is_empty()
                    && cfg.default_mode == super::config::DefaultMode::Web
                {
                    return self.evaluate_with_mode(raw_input, cfg, &InputMode::Web);
                }
                (items, net, allow_files)
            }
            InputMode::File => (Vec::new(), None, true),
            InputMode::Ping => {
                let net = parse_net_target(input);
                let host = net.as_ref().map(|n| n.host.clone()).unwrap_or_else(|| input.to_string());
                let items = vec![ResultItem {
                    title: format!("Ping {host}"),
                    subtitle: format!("持续 ping -t {host}"),
                    badge: "PING".to_string(),
                    is_file: false,
                    action: ActionKind::Ping { host },
                    alt_action: None, file_meta: None,
                }];
                (items, net, false)
            }
            InputMode::Ssh => {
                let net = parse_net_target(input);
                let host = net.as_ref().map(|n| n.host.clone()).unwrap_or_else(|| input.to_string());
                let port = net.as_ref().and_then(|n| n.port);
                let user = net.as_ref().and_then(|n| n.user.clone()).or_else(|| {
                    let u = cfg.default_ssh_user.trim();
                    if u.is_empty() { None } else { Some(u.to_string()) }
                });
                let desc = match (&user, port) {
                    (Some(u), Some(p)) => format!("ssh {u}@{host} -p {p}"),
                    (Some(u), None) => format!("ssh {u}@{host}"),
                    (None, Some(p)) => format!("ssh {host} -p {p}"),
                    (None, None) => format!("ssh {host}"),
                };
                let items = vec![ResultItem {
                    title: format!("SSH 连接 {host}"),
                    subtitle: desc,
                    badge: "SSH".to_string(),
                    is_file: false,
                    action: ActionKind::Ssh { user, host, port },
                    alt_action: None, file_meta: None,
                }];
                (items, net, false)
            }
            InputMode::Rdp => {
                let net = parse_net_target(input);
                let host = net.as_ref().map(|n| n.host.clone()).unwrap_or_else(|| input.to_string());
                let port = net.as_ref().and_then(|n| n.port);
                let items = vec![ResultItem {
                    title: format!("RDP 远程桌面 {host}"),
                    subtitle: match port {
                        Some(p) => format!("mstsc /v:{host}:{p}"),
                        None => format!("mstsc /v:{host}"),
                    },
                    badge: "RDP".to_string(),
                    is_file: false,
                    action: ActionKind::Rdp { host, port },
                    alt_action: None, file_meta: None,
                }];
                (items, net, false)
            }
            InputMode::Tcp => {
                let net = parse_net_target(input);
                if let Some(ref target) = net {
                    let port = target.port.unwrap_or(22);
                    let items = vec![ResultItem {
                        title: format!("TCP 探测 {}:{}", target.host, port),
                        subtitle: "毫秒级检测端口可达性".to_string(),
                        badge: "TCP".to_string(),
                        is_file: false,
                        action: ActionKind::TcpProbe {
                            host: target.host.clone(),
                            port,
                        },
                        alt_action: None, file_meta: None,
                    }];
                    (items, Some(ParsedNet { port: Some(port), ..target.clone() }), false)
                } else {
                    (Vec::new(), None, false)
                }
            }
            InputMode::Calc => {
                let expr = input.strip_prefix('=').unwrap_or(input).trim();
                let mut items = Vec::new();
                if let Some(val) = eval_expr(expr) {
                    let formatted = format_number(val);
                    items.push(ResultItem {
                        title: formatted.clone(),
                        subtitle: String::new(),
                        badge: "=".to_string(),
                        is_file: false,
                        action: ActionKind::Copy { text: formatted },
                        alt_action: None, file_meta: None,
                    });
                }
                (items, None, false)
            }
            InputMode::Base64 => (base64_items(input), None, false),
            InputMode::Color => (color_items(input), None, false),
            InputMode::Url => (url_items(input), None, false),
            InputMode::Qr => {
                let items = vec![ResultItem {
                    title: format!("生成二维码: {input}"),
                    subtitle: String::new(),
                    badge: "QR".to_string(),
                    is_file: false,
                    action: ActionKind::ShowQr {
                        text: input.to_string(),
                    },
                    alt_action: None, file_meta: None,
                }];
                (items, None, false)
            }
            InputMode::Translate => (Vec::new(), None, false),
            InputMode::Web => {
                let mut items = vec![
                    ResultItem {
                        title: format!("Bing 搜索 {input}"),
                        subtitle: String::new(),
                        badge: "BING".to_string(),
                        is_file: false,
                        action: ActionKind::Url {
                            url: format!("https://www.bing.com/search?q={input}"),
                        },
                        alt_action: None, file_meta: None,
                    },
                    ResultItem {
                        title: format!("百度搜索 {input}"),
                        subtitle: String::new(),
                        badge: "BD".to_string(),
                        is_file: false,
                        action: ActionKind::Url {
                            url: format!("https://www.baidu.com/s?wd={input}"),
                        },
                        alt_action: None, file_meta: None,
                    },
                    ResultItem {
                        title: format!("Google 搜索 {input}"),
                        subtitle: String::new(),
                        badge: "GOOG".to_string(),
                        is_file: false,
                        action: ActionKind::Url {
                            url: format!("https://www.google.com/search?q={input}"),
                        },
                        alt_action: None, file_meta: None,
                    },
                    ResultItem {
                        title: format!("GitHub 搜索 {input}"),
                        subtitle: String::new(),
                        badge: "GH".to_string(),
                        is_file: false,
                        action: ActionKind::Url {
                            url: format!("https://github.com/search?q={input}"),
                        },
                        alt_action: None, file_meta: None,
                    },
                ];
                if !cfg.last_web_engine.is_empty() {
                    if let Some(pos) = items
                        .iter()
                        .position(|it| it.badge.eq_ignore_ascii_case(&cfg.last_web_engine))
                    {
                        if pos > 0 {
                            let recent = items.remove(pos);
                            items.insert(0, recent);
                        }
                    }
                }
                (items, None, false)
            }
        }
    }

    /// 评估用户输入，返回命中的动作列表（不包含文件搜索结果）。
    pub fn evaluate(&self, raw_input: &str, cfg: &InputConfig) -> (Vec<ResultItem>, Option<ParsedNet>) {
        let input = raw_input.trim();
        let mut items = Vec::new();

        if input.is_empty() {
            items.push(ResultItem {
                title: "重建文件索引".to_string(),
                subtitle: "重新扫描磁盘并应用排除规则".to_string(),
                badge: "IDX".to_string(),
                is_file: false,
                action: ActionKind::RebuildIndex,
                alt_action: None, file_meta: None,
            });
            items.push(ResultItem {
                title: "打开数据目录".to_string(),
                subtitle: "打开 data\\input 索引目录".to_string(),
                badge: "CFG".to_string(),
                is_file: false,
                action: ActionKind::OpenConfig,
                alt_action: None, file_meta: None,
            });
            return (items, None);
        }

        // 1) 快捷计算器：=1+2*3 或直接输入四则表达式如 12*34 / (1+2)*3
        if let Some(expr) = input.strip_prefix('=') {
            if let Some(val) = eval_expr(expr.trim()) {
                let formatted = format_number(val);
                items.push(ResultItem {
                    title: formatted.clone(),
                    subtitle: String::new(),
                    badge: "=".to_string(),
                    is_file: false,
                    action: ActionKind::Copy { text: formatted },
                    alt_action: None, file_meta: None,
                });
            }
        } else if looks_like_math_expr(input) {
            if let Some(val) = eval_expr(input) {
                let formatted = format_number(val);
                items.push(ResultItem {
                    title: formatted.clone(),
                    subtitle: String::new(),
                    badge: "=".to_string(),
                    is_file: false,
                    action: ActionKind::Copy { text: formatted },
                    alt_action: None, file_meta: None,
                });
            }
        }

        // 1.1) 十六进制快速转十进制：0xff
        if let Some(hex) = input.strip_prefix("0x").or_else(|| input.strip_prefix("0X")) {
            if !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                if let Ok(val) = u128::from_str_radix(hex, 16) {
                    let s = val.to_string();
                    items.push(ResultItem {
                        title: s.clone(),
                        subtitle: String::new(),
                        badge: "HEX".to_string(),
                        is_file: false,
                        action: ActionKind::Copy { text: s },
                        alt_action: None, file_meta: None,
                    });
                }
            }
        }

        // 1.2) Unix 时间戳快速转本地时间 (UTC+8)：10 位秒 / 13 位毫秒
        if (input.len() == 10 || input.len() == 13) && input.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(raw) = input.parse::<i64>() {
                let secs = if input.len() == 13 { raw / 1000 } else { raw };
                if let Some(dt) = format_unix_cst(secs) {
                    items.push(ResultItem {
                        title: dt.clone(),
                        subtitle: String::new(),
                        badge: "TIME".to_string(),
                        is_file: false,
                        action: ActionKind::Copy { text: dt },
                        alt_action: None, file_meta: None,
                    });
                }
            }
        }

        // 1.3) CIDR 子网计算（如 192.168.1.0/24）
        if let Some(cidr) = super::tools::parse_cidr(input) {
            for (badge, val) in [
                ("NET", cidr.network),
                ("MASK", cidr.netmask),
                ("BCAST", cidr.broadcast),
                ("RANGE", cidr.range),
                ("HOST", format!("{} 台可用主机", cidr.hosts)),
            ] {
                items.push(ResultItem {
                    title: val.clone(),
                    subtitle: String::new(),
                    badge: badge.to_string(),
                    is_file: false,
                    action: ActionKind::Copy { text: val },
                    alt_action: None, file_meta: None,
                });
            }
        }

        // 1.35) Base64 / URL / 颜色 / QR 快捷识别
        items.extend(color_items(input));
        if let Some(rest) = input
            .strip_prefix("b64 ")
            .or_else(|| input.strip_prefix("base64 "))
        {
            items.extend(base64_items(rest.trim()));
        }
        if let Some(rest) = input.strip_prefix("url ") {
            items.extend(url_items(rest.trim()));
        } else if let Some(dec) = crate::clipboard::url_decode(input) {
            items.push(ResultItem {
                title: dec.clone(),
                subtitle: "URL 解码".to_string(),
                badge: "URL".to_string(),
                is_file: false,
                action: ActionKind::Copy { text: dec },
                alt_action: None,
                file_meta: None,
            });
        }
        if let Some(rest) = input
            .strip_prefix("qr ")
            .or_else(|| input.strip_prefix("二维码 "))
        {
            let rest = rest.trim();
            if !rest.is_empty() {
                items.push(ResultItem {
                    title: format!("生成二维码: {rest}"),
                    subtitle: String::new(),
                    badge: "QR".to_string(),
                    is_file: false,
                    action: ActionKind::ShowQr {
                        text: rest.to_string(),
                    },
                    alt_action: None, file_meta: None,
                });
            }
        }

        // 1.4) 本地路径 / UNC 路径直达（如 C:\Windows、E:\Downloads、\\192.168.1.1\share）
        if is_local_or_unc_path(input) {
            items.push(ResultItem {
                title: format!("打开 {input}"),
                subtitle: String::new(),
                badge: "PATH".to_string(),
                is_file: false,
                action: ActionKind::OpenFile {
                    path: input.to_string(),
                },
                alt_action: Some(ActionKind::RevealFile {
                    path: input.to_string(),
                }),
                file_meta: None,
            });
        }

        // 1.4) 常用系统命令自动识别（无需 > 前缀）：ping / ipconfig / curl / tracert / nslookup / netstat / ssh / git / docker 等
        if is_known_cli_command(input) {
            items.push(ResultItem {
                title: input.to_string(),
                subtitle: String::new(),
                badge: "CMD".to_string(),
                is_file: false,
                action: ActionKind::Exec {
                    command: input.to_string(),
                },
                alt_action: None, file_meta: None,
            });
        } else if is_system_shortcut(input) {
            items.push(ResultItem {
                title: format!("启动 {input}"),
                subtitle: String::new(),
                badge: "SYS".to_string(),
                is_file: false,
                action: ActionKind::Url {
                    url: input.to_string(),
                },
                alt_action: None, file_meta: None,
            });
        }

        // 1.5) 内置中文/缩写快捷搜索（即使旧 rules.toml 未配置也能直接用）
        if let Some(q) = input.strip_prefix("bd ").or_else(|| input.strip_prefix("百度 ")) {
            let q = q.trim();
            if !q.is_empty() {
                items.push(ResultItem {
                    title: format!("百度搜索 {q}"),
                    subtitle: String::new(),
                    badge: "BD".to_string(),
                    is_file: false,
                    action: ActionKind::Url {
                        url: format!("https://www.baidu.com/s?wd={q}"),
                    },
                    alt_action: None, file_meta: None,
                });
            }
        }
        if let Some(q) = input.strip_prefix("gh ").or_else(|| input.strip_prefix("github ")) {
            let q = q.trim();
            if !q.is_empty() {
                items.push(ResultItem {
                    title: format!("GitHub 搜索 {q}"),
                    subtitle: String::new(),
                    badge: "GH".to_string(),
                    is_file: false,
                    action: ActionKind::Url {
                        url: format!("https://github.com/search?q={q}"),
                    },
                    alt_action: None, file_meta: None,
                });
            }
        }

        // 2) 端口占用查询：:8080
        if let Some(port_str) = input.strip_prefix(':') {
            if let Ok(port) = port_str.trim().parse::<u16>() {
                if port > 0 {
                    items.push(ResultItem {
                        title: format!("查询端口 :{port} 占用进程"),
                        subtitle: "查看监听该端口的 PID 与程序名称".to_string(),
                        badge: "PORT".to_string(),
                        is_file: false,
                        action: ActionKind::PortLookup { port },
                        alt_action: None, file_meta: None,
                    });
                }
            }
        }

        // 3) IP / user@host[:port] 识别
        let net = parse_net_target(input);
        if let Some(ref target) = net {
            let host = target.host.clone();
            let user = target.user.clone().or_else(|| {
                let u = cfg.default_ssh_user.trim();
                if u.is_empty() { None } else { Some(u.to_string()) }
            });
            let port = target.port;

            let ssh_desc = match (&user, port) {
                (Some(u), Some(p)) => format!("ssh {u}@{host} -p {p}"),
                (Some(u), None) => format!("ssh {u}@{host}"),
                (None, Some(p)) => format!("ssh {host} -p {p}"),
                (None, None) => format!("ssh {host}"),
            };

            if let Some(p) = port {
                items.push(ResultItem {
                    title: format!("TCP 探测 {host}:{p}"),
                    subtitle: "毫秒级检测端口是否可达".to_string(),
                    badge: "TCP".to_string(),
                    is_file: false,
                    action: ActionKind::TcpProbe {
                        host: host.clone(),
                        port: p,
                    },
                    alt_action: None, file_meta: None,
                });
            }

            items.push(ResultItem {
                title: format!("Ping {host}"),
                subtitle: format!("持续 ping -t {host}"),
                badge: "PING".to_string(),
                is_file: false,
                action: ActionKind::Ping { host: host.clone() },
                alt_action: None, file_meta: None,
            });
            items.push(ResultItem {
                title: format!("SSH 连接 {host}"),
                subtitle: ssh_desc,
                badge: "SSH".to_string(),
                is_file: false,
                action: ActionKind::Ssh {
                    user,
                    host: host.clone(),
                    port,
                },
                alt_action: None, file_meta: None,
            });
            items.push(ResultItem {
                title: format!("RDP 远程桌面 {host}"),
                subtitle: match port {
                    Some(p) => format!("mstsc /v:{host}:{p}"),
                    None => format!("mstsc /v:{host}"),
                },
                badge: "RDP".to_string(),
                is_file: false,
                action: ActionKind::Rdp { host, port },
                alt_action: None, file_meta: None,
            });
        }

        // 4) 内置快捷命令 / URL / 网页搜索前缀（取代原 rules.toml）
        if let Some(cmd) = input.strip_prefix("> ") {
            let cmd = cmd.trim();
            if !cmd.is_empty() {
                items.push(ResultItem {
                    title: format!("运行命令 {cmd}"),
                    subtitle: cmd.to_string(),
                    badge: "CMD".to_string(),
                    is_file: false,
                    action: ActionKind::Exec { command: cmd.to_string() },
                    alt_action: None, file_meta: None,
                });
            }
        }
        if (input.starts_with("http://") || input.starts_with("https://")) && !input.contains(' ') {
            items.push(ResultItem {
                title: format!("打开网页 {input}"),
                subtitle: input.to_string(),
                badge: "URL".to_string(),
                is_file: false,
                action: ActionKind::Url { url: input.to_string() },
                alt_action: None, file_meta: None,
            });
        }
        if let Some(q) = input.strip_prefix("b ") {
            let q = q.trim();
            if !q.is_empty() {
                items.push(ResultItem {
                    title: format!("Bing 搜索 {q}"),
                    subtitle: String::new(),
                    badge: "BING".to_string(),
                    is_file: false,
                    action: ActionKind::Url { url: format!("https://www.bing.com/search?q={q}") },
                    alt_action: None, file_meta: None,
                });
            }
        }
        if let Some(q) = input.strip_prefix("g ") {
            let q = q.trim();
            if !q.is_empty() {
                items.push(ResultItem {
                    title: format!("Google 搜索 {q}"),
                    subtitle: String::new(),
                    badge: "GOOG".to_string(),
                    is_file: false,
                    action: ActionKind::Url { url: format!("https://www.google.com/search?q={q}") },
                    alt_action: None, file_meta: None,
                });
            }
        }

        (items, net)
    }
}

/// 解析 `10.0.0.1`、`10.0.0.1:22`、`root@10.0.0.1:2222`、`example.com:6379` 等目标。
pub fn parse_net_target(input: &str) -> Option<ParsedNet> {
    let s = input.trim();
    if s.is_empty() || s.contains(' ') || s.contains('/') || s.contains('\\') {
        return None;
    }

    let (user, rest) = if let Some((u, r)) = s.split_once('@') {
        if u.is_empty() || r.is_empty() {
            return None;
        }
        (Some(u.to_string()), r)
    } else {
        (None, s)
    };

    let (host, port) = if let Some((h, p)) = rest.rsplit_once(':') {
        let port_num = p.parse::<u16>().ok()?;
        if port_num == 0 || h.is_empty() {
            return None;
        }
        (h, Some(port_num))
    } else {
        (rest, None)
    };

    if host.parse::<Ipv4Addr>().is_ok() {
        return Some(ParsedNet {
            user,
            host: host.to_string(),
            port,
            is_ip: true,
        });
    }

    // 带端口或带 user@ 时也允许域名/主机名
    if (port.is_some() || user.is_some())
        && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && host.contains('.')
    {
        return Some(ParsedNet {
            user,
            host: host.to_string(),
            port,
            is_ip: false,
        });
    }

    None
}

fn base64_items(input: &str) -> Vec<ResultItem> {
    if input.is_empty() {
        return Vec::new();
    }
    let enc = super::tools::base64_encode(input.as_bytes());
    let mut out = vec![ResultItem {
        title: enc.clone(),
        subtitle: String::new(),
        badge: "ENC".to_string(),
        is_file: false,
        action: ActionKind::Copy { text: enc },
        alt_action: None, file_meta: None,
    }];
    if let Some(dec) = super::tools::base64_decode_utf8(input) {
        out.push(ResultItem {
            title: dec.clone(),
            subtitle: String::new(),
            badge: "DEC".to_string(),
            is_file: false,
            action: ActionKind::Copy { text: dec },
            alt_action: None, file_meta: None,
        });
    }
    out
}

fn color_items(input: &str) -> Vec<ResultItem> {
    let Some(cv) = crate::clipboard::parse_color(input) else {
        return Vec::new();
    };
    [("HEX", cv.hex()), ("RGB", cv.rgb_str()), ("RGBA", cv.rgba_str())]
        .into_iter()
        .map(|(badge, val)| ResultItem {
            title: val.clone(),
            subtitle: String::new(),
            badge: badge.to_string(),
            is_file: false,
            action: ActionKind::Copy { text: val },
            alt_action: None,
            file_meta: None,
        })
        .collect()
}

fn url_items(input: &str) -> Vec<ResultItem> {
    if input.is_empty() {
        return Vec::new();
    }
    let enc = crate::clipboard::url_encode(input);
    let mut out = vec![ResultItem {
        title: enc.clone(),
        subtitle: "URL 编码".to_string(),
        badge: "ENC".to_string(),
        is_file: false,
        action: ActionKind::Copy { text: enc },
        alt_action: None,
        file_meta: None,
    }];
    if let Some(dec) = crate::clipboard::url_decode(input) {
        out.push(ResultItem {
            title: dec.clone(),
            subtitle: "URL 解码".to_string(),
            badge: "DEC".to_string(),
            is_file: false,
            action: ActionKind::Copy { text: dec },
            alt_action: None,
            file_meta: None,
        });
    }
    out
}

fn is_known_cli_command(input: &str) -> bool {
    const CMDS: &[&str] = &[
        "ping",
        "tracert",
        "pathping",
        "ipconfig",
        "netstat",
        "nslookup",
        "dig",
        "curl",
        "wget",
        "ssh",
        "scp",
        "sftp",
        "telnet",
        "nc",
        "arp",
        "route",
        "netsh",
        "whoami",
        "hostname",
        "systeminfo",
        "tasklist",
        "taskkill",
        "wmic",
        "powershell",
        "pwsh",
        "cmd",
        "git",
        "docker",
        "kubectl",
        "cargo",
        "rustc",
        "npm",
        "pnpm",
        "yarn",
        "node",
        "python",
        "py",
        "pip",
        "go",
        "reg",
        "sc",
        "choco",
        "winget",
        "wsl",
        "code",
        "mstsc",
    ];
    let first = input
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_lowercase();
    let base = first.strip_suffix(".exe").unwrap_or(&first);
    CMDS.contains(&base)
}

fn is_system_shortcut(input: &str) -> bool {
    const SYS: &[&str] = &[
        "calc",
        "notepad",
        "mspaint",
        "control",
        "taskmgr",
        "regedit",
        "services.msc",
        "devmgmt.msc",
        "diskmgmt.msc",
        "ncpa.cpl",
        "sysdm.cpl",
        "appwiz.cpl",
        "compmgmt.msc",
        "eventvwr.msc",
    ];
    let s = input.trim().to_lowercase();
    SYS.contains(&s.as_str())
}

fn is_local_or_unc_path(input: &str) -> bool {
    let bytes = input.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/'))
        || input.starts_with(r"\\")
}

fn looks_like_math_expr(input: &str) -> bool {
    let has_op = input.bytes().any(|b| matches!(b, b'+' | b'-' | b'*' | b'/'));
    let has_digit = input.bytes().any(|b| b.is_ascii_digit());
    has_op
        && has_digit
        && input
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'*' | b'/' | b'(' | b')' | b'.' | b' '))
}

/// 将 Unix 秒级时间戳格式化为东八区 (UTC+8) `YYYY-MM-DD HH:MM:SS`。
fn format_unix_cst(secs: i64) -> Option<String> {
    if !(0..=4_102_444_800).contains(&secs) {
        return None;
    }
    let cst = secs + 8 * 3600;
    let days = cst.div_euclid(86_400);
    let sod = cst.rem_euclid(86_400);
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let ss = sod % 60;
    // Howard Hinnant 算法转换 civil date
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    Some(format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}"))
}

// ── 轻量安全四则运算解析器（支持 + - * / ( )） ─────────────────────────────

fn eval_expr(expr: &str) -> Option<f64> {
    let mut p = ExprParser {
        bytes: expr.as_bytes(),
        pos: 0,
    };
    let val = p.parse_add()?;
    p.skip_ws();
    if p.pos == p.bytes.len() && val.is_finite() {
        Some(val)
    } else {
        None
    }
}

struct ExprParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> ExprParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn parse_add(&mut self) -> Option<f64> {
        let mut lhs = self.parse_mul()?;
        loop {
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b'+') => {
                    self.pos += 1;
                    lhs += self.parse_mul()?;
                }
                Some(b'-') => {
                    self.pos += 1;
                    lhs -= self.parse_mul()?;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_mul(&mut self) -> Option<f64> {
        let mut lhs = self.parse_unary()?;
        loop {
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b'*') => {
                    self.pos += 1;
                    lhs *= self.parse_unary()?;
                }
                Some(b'/') => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    if rhs == 0.0 {
                        return None;
                    }
                    lhs /= rhs;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<f64> {
        self.skip_ws();
        match self.bytes.get(self.pos) {
            Some(b'-') => {
                self.pos += 1;
                Some(-self.parse_unary()?)
            }
            Some(b'+') => {
                self.pos += 1;
                self.parse_unary()
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Option<f64> {
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'(') {
            self.pos += 1;
            let val = self.parse_add()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b')') {
                return None;
            }
            self.pos += 1;
            return Some(val);
        }
        let start = self.pos;
        while self.pos < self.bytes.len()
            && (self.bytes[self.pos].is_ascii_digit() || self.bytes[self.pos] == b'.')
        {
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()?
            .parse::<f64>()
            .ok()
    }
}

fn format_number(val: f64) -> String {
    if (val.fract()).abs() < 1e-10 && val.abs() < 1e15 {
        format!("{}", val.round() as i64)
    } else {
        let s = format!("{val:.8}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}
