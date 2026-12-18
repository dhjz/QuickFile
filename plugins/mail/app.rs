//! 邮箱验证码插件 UI 与后台轮询调度。

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cpui::{App, Color, IconName, Style, Ui};

use super::clipboard::copy_text_with_retry;
use super::config::{AccountState, MailAccount, MailConfig, MailState};
use super::imap::{poll_mailbox, verify_mailbox};
use super::mime::parse_email;
use super::otp::{OtpCandidate, extract_otp_candidates};
use crate::log;

const SHADOW_PAD: f32 = 12.0;

#[derive(Debug, Clone)]
pub struct CodeRecord {
    pub code: String,
    pub primary_context: String,
    pub alternatives: Vec<OtpCandidate>,
    pub account_name: String,
    pub account_user: String,
    #[allow(dead_code)]
    pub from: String,
    pub subject: String,
    pub time_str: String,
}

#[derive(Debug, Clone)]
pub enum WorkerCmd {
    CheckNow { account_filter: Option<usize> },
    StartWait { account_filter: Option<usize> },
    StopWait,
    SetAccountFilter(Option<usize>),
    Shutdown,
}

#[derive(Debug, Clone)]
pub enum WorkerEvent {
    NewCode {
        record: CodeRecord,
        auto_copied: bool,
        show_window: bool,
    },
    Status(String),
    Error(String),
    WaitState {
        active: bool,
        remaining_secs: u64,
    },
    Busy(bool),
}

pub struct MailApp {
    cfg: MailConfig,
    cmd_tx: Sender<WorkerCmd>,
    ev_rx: Receiver<WorkerEvent>,
    selected_account: Option<usize>,
    latest_code: Option<CodeRecord>,
    status_text: String,
    error_text: Option<String>,
    wait_active: bool,
    wait_remaining: u64,
    busy: bool,
    copied_until: Option<Instant>,
    copied_code: Option<String>,
    pub drag_requested: bool,
    pub hide_requested: bool,
    pub show_requested: bool,
}

impl MailApp {
    pub fn new(cfg: MailConfig, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (cmd_tx, cmd_rx) = channel::<WorkerCmd>();
        let (ev_tx, ev_rx) = channel::<WorkerEvent>();

        let worker_cfg = cfg.clone();
        let worker_wake = wake.clone();
        thread::spawn(move || {
            run_worker(worker_cfg, cmd_rx, ev_tx, worker_wake);
        });

        let configured_count = cfg.accounts.iter().filter(|a| a.is_configured()).count();
        let status_text = if configured_count == 0 {
            "请在 config-plugins.toml 配置邮箱".to_string()
        } else if cfg.poll_interval_secs > 0 {
            format!("定时轮询每 {}s", cfg.poll_interval_secs)
        } else {
            "待机（点「等码」或「查码」）".to_string()
        };

        Self {
            cfg,
            cmd_tx,
            ev_rx,
            selected_account: None,
            latest_code: None,
            status_text,
            error_text: None,
            wait_active: false,
            wait_remaining: 0,
            busy: false,
            copied_until: None,
            copied_code: None,
            drag_requested: false,
            hide_requested: false,
            show_requested: false,
        }
    }

    pub fn card_size(cfg: &MailConfig) -> (f32, f32) {
        let has_multi = cfg.accounts.iter().filter(|a| a.is_configured()).count() > 1;
        let h = if has_multi { 290.0 } else { 258.0 };
        (cfg.card_width + SHADOW_PAD * 2.0, h + SHADOW_PAD * 2.0)
    }

    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(WorkerCmd::Shutdown);
    }

    pub fn trigger_wait_from_hotkey(&self) {
        if !self.wait_active
            && self.cfg.accounts.iter().any(|a| a.is_configured())
        {
            let _ = self.cmd_tx.send(WorkerCmd::StartWait {
                account_filter: self.selected_account,
            });
        }
    }

    pub fn drain_events(&mut self) {
        while let Ok(ev) = self.ev_rx.try_recv() {
            match ev {
                WorkerEvent::NewCode {
                    record,
                    auto_copied,
                    show_window,
                } => {
                    let primary = record.code.clone();
                    self.latest_code = Some(record);
                    self.error_text = None;
                    if auto_copied {
                        self.copied_until = Some(Instant::now() + Duration::from_secs(3));
                        self.copied_code = Some(primary);
                        self.status_text = "已提取并自动复制".to_string();
                    } else {
                        self.copied_code = None;
                        self.status_text = "已提取新验证码".to_string();
                    }
                    if show_window {
                        self.show_requested = true;
                    }
                }
                WorkerEvent::Status(s) => {
                    self.status_text = s;
                }
                WorkerEvent::Error(e) => {
                    self.error_text = Some(e);
                }
                WorkerEvent::WaitState {
                    active,
                    remaining_secs,
                } => {
                    self.wait_active = active;
                    self.wait_remaining = remaining_secs;
                }
                WorkerEvent::Busy(b) => {
                    self.busy = b;
                }
            }
        }
    }

    fn copy_code(&mut self, code: &str) {
        if copy_text_with_retry(code) {
            self.copied_until = Some(Instant::now() + Duration::from_secs(2));
            self.copied_code = Some(code.to_string());
            self.status_text = format!("已复制 {code} ✓");
            self.error_text = None;
        } else {
            self.error_text = Some("剪贴板被占用，请重试".to_string());
        }
    }

    fn copy_current_code(&mut self) {
        if let Some(code) = self.latest_code.as_ref().map(|r| r.code.clone()) {
            self.copy_code(&code);
        }
    }
}

impl App for MailApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.drain_events();

        let dark = self.cfg.theme.eq_ignore_ascii_case("dark");
        let bg = if dark {
            Color::hex(0x1E222A).alpha(0.96)
        } else {
            Color::hex(0xFFFFFF).alpha(0.96)
        };
        let card_inner = if dark {
            Color::hex(0x282D38)
        } else {
            Color::hex(0xF3F6FA)
        };
        let border = if dark {
            Color::hex(0x3A4150)
        } else {
            Color::hex(0xDCE3EC)
        };
        let fg = if dark {
            Color::hex(0xF1F5F9)
        } else {
            Color::hex(0x1E293B)
        };
        let muted = if dark {
            Color::hex(0x94A3B8)
        } else {
            Color::hex(0x64748B)
        };
        let accent = Color::hex(0x2563EB);
        let ok_color = Color::hex(0x16A34A);
        let err_color = Color::hex(0xDC2626);

        let copied_now = self
            .copied_until
            .is_some_and(|until| Instant::now() < until);

        ui.container(Style::column().w_fill().h_fill().p(SHADOW_PAD))
            .children(|ui| {
                ui.container(
                    Style::column()
                        .w_fill()
                        .h_fill()
                        .bg(bg)
                        .border(1.0, border)
                        .rounded(10)
                        .p(10)
                        .gap(8),
                )
                .children(|ui| {
                    // 顶部标题栏（按住标题栏空白处可拖拽移动浮窗，逻辑由 win.rs 处理）
                    ui.container(Style::row().w_fill().items_center().gap(6))
                        .children(|ui| {
                            ui.text(&self.cfg.title).text_color(fg);
                            if self.wait_active {
                                ui.text(format!("等码 {}s", self.wait_remaining))
                                    .text_sm()
                                    .text_color(accent);
                            } else if self.busy {
                                ui.text("查询中...").text_sm().text_color(accent);
                            }
                            ui.spacer();
                            if ui
                                .button("")
                                .icon(IconName::Close)
                                .icon_only()
                                .small()
                                .clicked()
                            {
                                self.hide_requested = true;
                            }
                        });

                    // 多邮箱切换栏
                    let configured: Vec<(usize, String)> = self
                        .cfg
                        .accounts
                        .iter()
                        .enumerate()
                        .filter(|(_, a)| a.is_configured())
                        .map(|(idx, a)| (idx, a.display_name().to_string()))
                        .collect();

                    if configured.len() > 1 {
                        ui.container(Style::row().w_fill().gap(4)).children(|ui| {
                            let all_label = if self.selected_account.is_none() {
                                "[全部]"
                            } else {
                                "全部"
                            };
                            if ui.button(all_label).small().clicked() {
                                self.selected_account = None;
                                let _ = self.cmd_tx.send(WorkerCmd::SetAccountFilter(None));
                            }
                            for (idx, name) in configured.iter().take(4) {
                                let label = if self.selected_account == Some(*idx) {
                                    format!("[{name}]")
                                } else {
                                    name.clone()
                                };
                                if ui.button(label).small().clicked() {
                                    self.selected_account = Some(*idx);
                                    let _ = self
                                        .cmd_tx
                                        .send(WorkerCmd::SetAccountFilter(Some(*idx)));
                                }
                            }
                        });
                    }

                    // 验证码高亮展示区（点击验证码文本直接复制）
                    ui.container(
                        Style::column()
                            .w_fill()
                            .bg(card_inner)
                            .border(1.0, border)
                            .rounded(8)
                            .p(10)
                            .gap(4),
                    )
                    .children(|ui| {
                        if let Some(rec) = self.latest_code.clone() {
                            let primary_copied = copied_now
                                && self.copied_code.as_deref() == Some(rec.code.as_str());
                            ui.container(Style::row().w_fill().items_center().gap(6))
                                .children(|ui| {
                                    let code_resp = ui
                                        .text(format!(" {} ", rec.code))
                                        .text_color(if primary_copied { ok_color } else { accent });
                                    if code_resp.clicked() {
                                        self.copy_current_code();
                                    }
                                    ui.spacer();
                                    let copy_lbl = if primary_copied { "已复制 ✓" } else { "复制" };
                                    if ui.button(copy_lbl).small().clicked() {
                                        self.copy_current_code();
                                    }
                                    if ui.button("删除").small().clicked() {
                                        self.latest_code = None;
                                        self.copied_code = None;
                                        self.copied_until = None;
                                        self.error_text = None;
                                        self.status_text = "已清除当前验证码".to_string();
                                    }
                                });
                            if !rec.alternatives.is_empty() {
                                if !rec.primary_context.is_empty() {
                                    ui.text(format!("上下文: {}", truncate_chars(&rec.primary_context, 22)))
                                        .text_sm()
                                        .text_color(muted);
                                }
                                for alt in rec.alternatives.iter().take(2) {
                                    ui.container(Style::row().w_fill().items_center().gap(6))
                                        .children(|ui| {
                                            let alt_copied = copied_now
                                                && self.copied_code.as_deref() == Some(alt.code.as_str());
                                            let lbl = if alt_copied {
                                                format!("{} ✓", alt.code)
                                            } else {
                                                alt.code.clone()
                                            };
                                            if ui.button(lbl).small().clicked() {
                                                self.copy_code(&alt.code);
                                            }
                                            ui.text(truncate_chars(&alt.context, 16))
                                                .text_sm()
                                                .text_color(muted);
                                        });
                                }
                            }
                            let account_label = if rec.account_user.is_empty()
                                || rec.account_name == rec.account_user
                            {
                                rec.account_name.clone()
                            } else {
                                format!("{} ({})", rec.account_name, rec.account_user)
                            };
                            let meta = format!(
                                "{} | {}",
                                truncate_chars(&account_label, 24),
                                rec.time_str
                            );
                            ui.text(meta).text_sm().text_color(muted);
                            if !rec.subject.is_empty() {
                                ui.text(truncate_chars(&rec.subject, 28))
                                    .text_sm()
                                    .text_color(muted);
                            }
                        } else {
                            ui.text("暂无验证码").text_color(muted);
                            ui.text("点击下方「等码」或「立即查码」")
                                .text_sm()
                                .text_color(muted);
                        }
                    });

                    // 底部操作栏与状态
                    ui.container(Style::row().w_fill().items_center().gap(6))
                        .children(|ui| {
                            if self.wait_active {
                                if ui.button("停止等码").small().danger().clicked() {
                                    let _ = self.cmd_tx.send(WorkerCmd::StopWait);
                                }
                            } else if ui.button("等码").small().clicked() {
                                let _ = self.cmd_tx.send(WorkerCmd::StartWait {
                                    account_filter: self.selected_account,
                                });
                            }
                            if ui.button("立即查码").small().clicked() {
                                let _ = self.cmd_tx.send(WorkerCmd::CheckNow {
                                    account_filter: self.selected_account,
                                });
                            }
                            ui.spacer();
                            if let Some(err) = &self.error_text {
                                ui.text(truncate_chars(err, 18))
                                    .text_sm()
                                    .text_color(err_color);
                            } else {
                                ui.text(truncate_chars(&self.status_text, 20))
                                    .text_sm()
                                    .text_color(muted);
                            }
                        });
                });
            });
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn run_worker(
    cfg: MailConfig,
    cmd_rx: Receiver<WorkerCmd>,
    ev_tx: Sender<WorkerEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let state = Arc::new(Mutex::new(MailState::load()));
    let mut account_filter: Option<usize> = None;
    let mut wait_deadline: Option<Instant> = None;
    let mut next_wait_poll = Instant::now();
    let mut next_bg_poll = if cfg.poll_interval_secs > 0 {
        Some(Instant::now() + Duration::from_secs(cfg.poll_interval_secs))
    } else {
        None
    };

    verify_accounts_on_startup(&cfg, &cmd_rx, &ev_tx, &wake);

    loop {
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                WorkerCmd::Shutdown => return,
                WorkerCmd::SetAccountFilter(f) => {
                    account_filter = f;
                }
                WorkerCmd::StopWait => {
                    wait_deadline = None;
                    let _ = ev_tx.send(WorkerEvent::WaitState {
                        active: false,
                        remaining_secs: 0,
                    });
                    let _ = ev_tx.send(WorkerEvent::Status("已停止等码".into()));
                    wake();
                }
                WorkerCmd::StartWait { account_filter: f } => {
                    account_filter = f;
                    wait_deadline =
                        Some(Instant::now() + Duration::from_secs(cfg.wait_timeout_secs));
                    next_wait_poll = Instant::now();
                    let _ = ev_tx.send(WorkerEvent::WaitState {
                        active: true,
                        remaining_secs: cfg.wait_timeout_secs,
                    });
                    wake();
                }
                WorkerCmd::CheckNow { account_filter: f } => {
                    account_filter = f;
                    let got_code =
                        poll_once(&cfg, &state, account_filter, true, &ev_tx, &wake);
                    if got_code && wait_deadline.is_some() {
                        wait_deadline = None;
                        let _ = ev_tx.send(WorkerEvent::WaitState {
                            active: false,
                            remaining_secs: 0,
                        });
                    }
                    wake();
                }
            }
        }

        let now = Instant::now();

        // 等码模式高频轮询
        if let Some(deadline) = wait_deadline {
            if now >= deadline {
                wait_deadline = None;
                let _ = ev_tx.send(WorkerEvent::WaitState {
                    active: false,
                    remaining_secs: 0,
                });
                let _ = ev_tx.send(WorkerEvent::Status("等码超时".into()));
                wake();
            } else {
                let rem = deadline.saturating_duration_since(now).as_secs().max(1);
                let _ = ev_tx.send(WorkerEvent::WaitState {
                    active: true,
                    remaining_secs: rem,
                });
                if now >= next_wait_poll {
                    let got_code =
                        poll_once(&cfg, &state, account_filter, true, &ev_tx, &wake);
                    if got_code {
                        wait_deadline = None;
                        let _ = ev_tx.send(WorkerEvent::WaitState {
                            active: false,
                            remaining_secs: 0,
                        });
                    } else {
                        next_wait_poll =
                            Instant::now() + Duration::from_secs(cfg.wait_interval_secs);
                    }
                }
                wake();
            }
        }

        // 后台定时轮询
        if let Some(bg_at) = next_bg_poll {
            if now >= bg_at {
                if wait_deadline.is_none() {
                    let _ = poll_once(&cfg, &state, account_filter, false, &ev_tx, &wake);
                }
                next_bg_poll = Some(Instant::now() + Duration::from_secs(cfg.poll_interval_secs));
                wake();
            }
        }

        thread::sleep(Duration::from_millis(250));
    }
}

fn poll_once(
    cfg: &MailConfig,
    state: &Arc<Mutex<MailState>>,
    account_filter: Option<usize>,
    allow_initial_latest: bool,
    ev_tx: &Sender<WorkerEvent>,
    wake: &Arc<dyn Fn() + Send + Sync>,
) -> bool {
    let targets: Vec<(usize, MailAccount)> = cfg
        .accounts
        .iter()
        .enumerate()
        .filter(|(idx, acc)| {
            acc.is_configured() && account_filter.is_none_or(|f| f == *idx)
        })
        .map(|(i, a)| (i, a.clone()))
        .collect();

    if targets.is_empty() {
        let _ = ev_tx.send(WorkerEvent::Error("无可用邮箱配置".into()));
        return false;
    }

    let _ = ev_tx.send(WorkerEvent::Busy(true));
    wake();

    let mut found_any = false;
    for (_idx, acc) in targets {
        let key = acc.state_key();
        let (known_uv, known_uid) = {
            let guard = state.lock().unwrap();
            guard
                .accounts
                .get(&key)
                .map(|s| (s.uid_validity, s.last_uid))
                .unwrap_or((0, 0))
        };

        let max_fetch = if known_uid == 0 {
            if allow_initial_latest { 2 } else { 1 }
        } else {
            5
        };

        match poll_mailbox(
            &acc.imap_host,
            acc.imap_port,
            &acc.username,
            &acc.password,
            &acc.mailbox,
            known_uv,
            known_uid,
            max_fetch,
        ) {
            Ok(res) => {
                let is_first_sync = known_uid == 0;
                if res.latest_uid > known_uid || res.uid_validity != known_uv {
                    let mut guard = state.lock().unwrap();
                    guard.accounts.insert(
                        key,
                        AccountState {
                            uid_validity: res.uid_validity,
                            last_uid: res.latest_uid,
                        },
                    );
                    guard.save();
                }

                // 后台定时轮询首次同步仅建立基线，不把历史旧邮件当新验证码弹出；
                // 手动「立即查码」或「等码」时则允许读取最新一封以便立即验证。
                if is_first_sync && !allow_initial_latest {
                    continue;
                }

                for msg in res.messages {
                    let parsed = parse_email(&msg.raw_headers, &msg.raw_body);
                    if !matches_filter(&parsed.from, &acc.sender_filter) {
                        continue;
                    }
                    if !matches_filter(&parsed.subject, &acc.subject_filter) {
                        continue;
                    }
                    if let Some(otp) = extract_otp_candidates(
                        &parsed.subject,
                        &parsed.text_body,
                        &acc.custom_patterns,
                        &cfg.custom_patterns,
                    ) {
                        let copied = if cfg.auto_copy {
                            copy_text_with_retry(&otp.primary)
                        } else {
                            false
                        };
                        let record = CodeRecord {
                            code: otp.primary.clone(),
                            primary_context: otp.primary_context,
                            alternatives: otp.alternatives,
                            account_name: acc.display_name().to_string(),
                            account_user: acc.username.clone(),
                            from: parsed.from,
                            subject: parsed.subject,
                            time_str: local_hms(),
                        };
                        log::info(format!(
                            "[mail] 账号 [{} ({})] 提取到验证码：{}（备选={}，自动复制={}）",
                            acc.display_name(),
                            acc.username,
                            otp.primary,
                            record.alternatives.len(),
                            copied
                        ));
                        let _ = ev_tx.send(WorkerEvent::NewCode {
                            record,
                            auto_copied: copied,
                            show_window: cfg.show_on_code,
                        });
                        found_any = true;
                        break;
                    }
                }
            }
            Err(e) => {
                log::warn(format!(
                    "[mail] {} ({}) 轮询失败: {e}",
                    acc.display_name(),
                    acc.username
                ));
                let _ = ev_tx.send(WorkerEvent::Error(format!(
                    "{}: {e}",
                    acc.display_name()
                )));
            }
        }
    }

    let _ = ev_tx.send(WorkerEvent::Busy(false));
    wake();
    found_any
}

fn verify_accounts_on_startup(
    cfg: &MailConfig,
    cmd_rx: &Receiver<WorkerCmd>,
    ev_tx: &Sender<WorkerEvent>,
    wake: &Arc<dyn Fn() + Send + Sync>,
) {
    let configured: Vec<&MailAccount> = cfg.accounts.iter().filter(|a| a.is_configured()).collect();
    if configured.is_empty() {
        log::warn("[mail] 未检测到有效邮箱账号配置，跳过启动连通性校验");
        return;
    }

    let _ = ev_tx.send(WorkerEvent::Status("正在校验邮箱连通性...".into()));
    wake();

    let total = configured.len();
    let mut ok_count = 0usize;
    let mut last_err: Option<String> = None;

    for acc in configured {
        if let Ok(WorkerCmd::Shutdown) = cmd_rx.try_recv() {
            return;
        }
        match verify_mailbox(
            &acc.imap_host,
            acc.imap_port,
            &acc.username,
            &acc.password,
            &acc.mailbox,
        ) {
            Ok((uv, un)) => {
                ok_count += 1;
                log::info(format!(
                    "[mail] 邮箱校验成功：{} ({}) -> {}:{} [{}] UIDVALIDITY={uv} UIDNEXT={un}",
                    acc.display_name(),
                    acc.username,
                    acc.imap_host,
                    acc.imap_port,
                    acc.mailbox
                ));
            }
            Err(e) => {
                log::error(format!(
                    "[mail] 邮箱校验失败：{} ({}) -> {e}",
                    acc.display_name(),
                    acc.username
                ));
                last_err = Some(format!("{}: {e}", acc.display_name()));
            }
        }
    }

    if let Some(err) = last_err {
        let _ = ev_tx.send(WorkerEvent::Error(err));
    }
    let summary = if cfg.poll_interval_secs > 0 {
        format!("已校验({ok_count}/{total}) | 每{}s", cfg.poll_interval_secs)
    } else {
        format!("已校验({ok_count}/{total}) | 待机")
    };
    let _ = ev_tx.send(WorkerEvent::Status(summary));
    wake();
}

fn matches_filter(text: &str, filters: &[String]) -> bool {
    if filters.is_empty() {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    filters
        .iter()
        .any(|f| !f.trim().is_empty() && lower.contains(&f.trim().to_ascii_lowercase()))
}

fn local_hms() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut st) };
    format!("{:02}:{:02}:{:02}", st.wHour, st.wMinute, st.wSecond)
}
