//! 居中万能输入面板（CPUI 原生窗口，支持中文 IME、工具箱换行、快捷键切换与异步检索）。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use cpui::{AppControl, Appearance, Color, IconName, Key, Options, Shortcut, TextScale, Ui, Window};

use super::actions;
use super::arke_index::{FileCategory, FileSizeFilter, FileTimeFilter};
use super::config::{FileSortMode, InputConfig};
use super::indexer::{FileEntry, FileIndex, format_file_size, format_mtime};
use super::rules::{ActionKind, InputMode, ModeOption, ParsedNet, ResultItem, RuleEngine};
use super::shell_icon::{ShellIconCache, ShellIconMsg};
use super::theme::{parse_hex_rgb, palette};
use super::tools::{TranslateHit, translate_concurrent};

pub const PANEL_WINDOW_TITLE: &str = "QuickFile 万能输入";

static PANEL_WIN: std::sync::OnceLock<Window> = std::sync::OnceLock::new();

pub fn panel_window() -> Window {
    *PANEL_WIN.get_or_init(|| Window::named("oneinput_panel"))
}

struct SearchDoneMsg {
    seq: u64,
    query: String,
    items: Vec<ResultItem>,
}

struct ProbeDoneMsg {
    seq: u64,
    target: String,
    result: Result<u128, String>,
}

struct TranslateDoneMsg {
    seq: u64,
    hit: TranslateHit,
}

pub struct InputPanelState {
    pub open: bool,
    pub cfg: InputConfig,
    engine: RuleEngine,
    mode_options: Vec<ModeOption>,
    indexer: FileIndex,
    pub mode: InputMode,
    pub query: String,
    active_idx: usize,
    focus_input_next: bool,
    select_all_next: bool,
    was_focused: bool,
    opened_at: Instant,
    styled: bool,
    anchor_x: i32,
    anchor_y: i32,
    last_win_size: (i32, i32),
    last_pointer: Option<(f32, f32)>,
    // 异步结果
    rule_items: Vec<ResultItem>,
    file_items: Vec<ResultItem>,
    translate_items: Vec<ResultItem>,
    net_target: Option<ParsedNet>,
    allow_files: bool,
    // 文件筛选
    category: FileCategory,
    size_filter: FileSizeFilter,
    time_filter: FileTimeFilter,
    // 防抖与通道
    search_seq: Arc<AtomicU64>,
    searching: Arc<AtomicBool>,
    search_tx: Sender<SearchDoneMsg>,
    search_rx: Receiver<SearchDoneMsg>,
    probe_seq: u64,
    probe_label: Option<(String, Option<u128>, String)>,
    probe_tx: Sender<ProbeDoneMsg>,
    probe_rx: Receiver<ProbeDoneMsg>,
    translate_seq: u64,
    translating: bool,
    last_translated_query: String,
    translate_tx: Sender<TranslateDoneMsg>,
    translate_rx: Receiver<TranslateDoneMsg>,
    icon_cache: ShellIconCache,
    icon_tx: Sender<ShellIconMsg>,
    icon_rx: Receiver<ShellIconMsg>,
    // 提示消息
    toast: Option<(String, Instant)>,
    context_menu_open: bool,
    idle_seq: Arc<AtomicU64>,
    pending_unload: Arc<AtomicBool>,
}

impl Default for InputPanelState {
    fn default() -> Self {
        Self::new()
    }
}

impl InputPanelState {
    pub fn new() -> Self {
        let cfg = InputConfig::load();
        let engine = RuleEngine::load();
        let mode_options = engine.mode_options();
        let indexer = FileIndex::new();
        let (search_tx, search_rx) = channel();
        let (probe_tx, probe_rx) = channel();
        let (translate_tx, translate_rx) = channel();
        let (icon_tx, icon_rx) = channel();
        Self {
            open: false,
            cfg,
            engine,
            mode_options,
            indexer,
            mode: InputMode::Auto,
            query: String::new(),
            active_idx: 0,
            focus_input_next: false,
            select_all_next: false,
            was_focused: false,
            opened_at: Instant::now(),
            styled: false,
            anchor_x: 0,
            anchor_y: 0,
            last_win_size: (0, 0),
            last_pointer: None,
            rule_items: Vec::new(),
            file_items: Vec::new(),
            translate_items: Vec::new(),
            net_target: None,
            allow_files: false,
            category: FileCategory::All,
            size_filter: FileSizeFilter::Any,
            time_filter: FileTimeFilter::Any,
            search_seq: Arc::new(AtomicU64::new(0)),
            searching: Arc::new(AtomicBool::new(false)),
            search_tx,
            search_rx,
            probe_seq: 0,
            probe_label: None,
            probe_tx,
            probe_rx,
            translate_seq: 0,
            translating: false,
            last_translated_query: String::new(),
            translate_tx,
            translate_rx,
            icon_cache: ShellIconCache::default(),
            icon_tx,
            icon_rx,
            toast: None,
            context_menu_open: false,
            idle_seq: Arc::new(AtomicU64::new(0)),
            pending_unload: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn reload_config(&mut self) {
        self.cfg = InputConfig::load();
        self.indexer.ensure_loaded_or_build(self.cfg.clone(), || {
            crate::win::wake_app();
        });
        self.set_toast("已重新加载万能输入配置");
        self.re_evaluate();
    }

    pub fn rebuild_index(&mut self) {
        let cfg = self.cfg.clone();
        self.set_toast("正在重建文件索引...");
        self.indexer.rebuild_async(cfg, || {
            crate::win::wake_app();
        });
    }

    pub fn clear_index(&mut self) {
        self.indexer.clear_and_delete_local();
        self.set_toast("已清空自建索引");
        self.file_items.clear();
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn sorted_mode_indices(&self) -> Vec<usize> {
        let mut indices: Vec<usize> = (0..self.mode_options.len()).collect();
        indices.sort_by_key(|&idx| {
            let opt = &self.mode_options[idx];
            match self.shortcut_for(&opt.mode) {
                Some(c) => (0u8, c.to_ascii_lowercase(), idx),
                None => (1u8, '\0', idx),
            }
        });
        indices
    }

    fn toolbox_rows(&self, width: f32) -> Vec<Vec<usize>> {
        // 第 1 排右侧预留设置图标（~34px）
        let row1_w = (width - 24.0 - 34.0).max(210.0);
        let row2_w = (width - 24.0).max(240.0);
        let gap = 4.0;
        let mut rows: Vec<Vec<usize>> = Vec::new();
        let mut cur: Vec<usize> = Vec::new();
        let mut cur_w = 0.0f32;
        for idx in self.sorted_mode_indices() {
            let opt = &self.mode_options[idx];
            let sc = self.shortcut_for(&opt.mode);
            let label_w = estimate_btn_width(&opt.label, sc.is_some());
            let need = if cur.is_empty() { label_w } else { gap + label_w };
            let limit = if rows.is_empty() { row1_w } else { row2_w };
            if !cur.is_empty() && cur_w + need > limit {
                rows.push(cur);
                cur = vec![idx];
                cur_w = label_w;
            } else {
                cur.push(idx);
                cur_w += need;
            }
        }
        if !cur.is_empty() {
            rows.push(cur);
        }
        if rows.len() > 2 {
            // 按约定最多显示 2 排：超出的并入第 2 排
            let mut tail: Vec<usize> = Vec::new();
            for r in rows.drain(1..) {
                tail.extend(r);
            }
            rows.push(tail);
        }
        rows
    }

    fn shortcut_for(&self, mode: &InputMode) -> Option<char> {
        self.cfg
            .mode_shortcuts
            .get(mode.shortcut_key())
            .and_then(|s| s.trim().chars().next())
    }

    fn match_shortcut_switch(&self, text: &str) -> Option<InputMode> {
        let mut chars = text.chars();
        let ch = chars.next()?;
        let sp = chars.next()?;
        if sp != ' ' || chars.next().is_some() {
            return None;
        }
        for mode in InputMode::ALL {
            if let Some(sc) = self.shortcut_for(&mode) {
                if sc.eq_ignore_ascii_case(&ch) {
                    return Some(mode);
                }
            }
        }
        None
    }

    fn compute_desired_height(&self, width: f32) -> f32 {
        let rows = self.toolbox_rows(width).len().max(1);
        let top_bar_h = rows as f32 * 28.0 + (rows - 1) as f32 * 6.0;
        let input_h = 36.0;
        let pad_v = 20.0; // top 10 + bottom 10
        let gap_bar_input = 8.0;
        let base_h = pad_v + top_bar_h + gap_bar_input + input_h;

        let has_file_toolbar = self.mode == InputMode::File
            || (self.mode == InputMode::Auto
                && self.allow_files
                && !self.file_items.is_empty());
        let items_len = self.visible_item_count();
        let show_results = has_file_toolbar || items_len > 0 || self.translating;

        if !show_results {
            return base_h;
        }

        let mut extra = 8.0; // divider + spacing
        if has_file_toolbar {
            extra += 34.0;
        }
        if items_len > 0 {
            let row_h = if self.is_showing_files() { 44.0 } else { 36.0 };
            let list_h = (items_len as f32 * row_h).min(360.0);
            extra += list_h + 6.0;
        } else if self.translating {
            extra += 36.0;
        }
        extra += 24.0; // footer
        (base_h + extra).round()
    }

    fn visible_item_count(&self) -> usize {
        if !self.translate_items.is_empty() {
            self.translate_items.len()
        } else {
            self.rule_items.len() + self.file_items.len()
        }
    }

    fn is_showing_files(&self) -> bool {
        self.translate_items.is_empty() && self.rule_items.is_empty() && !self.file_items.is_empty()
    }

    pub fn toggle(&mut self, app: &mut AppControl<'_>) {
        if self.open {
            self.hide(app);
        } else {
            self.show(app);
        }
    }

    pub fn show(&mut self, app: &mut AppControl<'_>) {
        self.idle_seq.fetch_add(1, Ordering::Relaxed);
        self.pending_unload.store(false, Ordering::Relaxed);
        self.cfg = InputConfig::load();
        // 仅在文件模式下预热索引，避免翻译/计算/网页等场景白白映射 Arke
        if self.mode == InputMode::File {
            self.indexer.ensure_loaded_or_build(self.cfg.clone(), || {
                crate::win::wake_app();
            });
        }
        // 恢复时保留上次选择的工具、输入值与结果，仅全选并聚焦输入框方便一次退格删除
        self.toast = None;
        self.context_menu_open = false;
        self.was_focused = false;
        self.focus_input_next = true;
        self.select_all_next = !self.query.is_empty();
        self.last_pointer = None;
        self.opened_at = Instant::now();
        self.open = true;

        let width = self.cfg.width.clamp(460.0, 1100.0);
        let idle_h = self.compute_desired_height(width);
        let (x, y) = centered_work_area_pos(width as i32, idle_h as i32);
        self.anchor_x = x;
        self.anchor_y = y;
        self.last_win_size = (width as i32, idle_h as i32);

        let win = panel_window();
        if app.windows().contains(&win) {
            apply_win32_bounds_and_style(x, y, width as i32, idle_h as i32, true);
            app.show_window(win);
            app.focus_window(win);
        } else {
            let dark = self.cfg.resolved_dark();
            let options = Options::new(PANEL_WINDOW_TITLE)
                .size(width.round() as u32, idle_h.round() as u32)
                .position(x as f32, y as f32)
                .decorations(false)
                .resizable(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .appearance(if dark { Appearance::Dark } else { Appearance::Light })
                .app_id("QuickFile")
                .theme(super::theme::make_theme(dark))
                .text_scale(TextScale::Fixed(1.0));
            app.open_window(win, options);
            app.focus_window(win);
            self.styled = false;
        }
    }

    pub fn hide(&mut self, app: &mut AppControl<'_>) {
        if !self.open {
            return;
        }
        self.on_hidden();
        app.hide_window(panel_window());
    }

    /// 面板隐藏时统一收口：立即收缩工作集，并在空闲 15s 后主动唤醒卸载 mmap 与图标缓存。
    pub fn on_hidden(&mut self) {
        self.open = false;
        self.last_pointer = None;
        self.search_seq.fetch_add(1, Ordering::Relaxed);
        self.searching.store(false, Ordering::Relaxed);
        trim_memory();
        let seq = self.idle_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let seq_ref = self.idle_seq.clone();
        let pending_ref = self.pending_unload.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(15));
            if seq_ref.load(Ordering::Relaxed) == seq {
                pending_ref.store(true, Ordering::Relaxed);
                crate::win::wake_app();
            }
        });
    }

    pub fn tick(&mut self, _app: &mut AppControl<'_>) {
        // 接收异步搜索结果
        let cur_seq = self.search_seq.load(Ordering::Relaxed);
        while let Ok(msg) = self.search_rx.try_recv() {
            if msg.seq == cur_seq && msg.query == self.query.trim() {
                self.file_items = msg.items;
                self.active_idx = 0;
            }
        }
        // 接收 TCP 探测结果
        while let Ok(msg) = self.probe_rx.try_recv() {
            if msg.seq == self.probe_seq {
                match msg.result {
                    Ok(ms) => self.probe_label = Some((msg.target, Some(ms), String::new())),
                    Err(e) => self.probe_label = Some((msg.target, None, e)),
                }
            }
        }
        // 接收并发翻译结果
        while let Ok(msg) = self.translate_rx.try_recv() {
            if msg.seq == self.translate_seq {
                let exists = self.translate_items.iter().any(|it| it.badge == msg.hit.provider);
                if !exists {
                    self.translate_items.push(ResultItem {
                        title: msg.hit.text.clone(),
                        subtitle: String::new(),
                        badge: msg.hit.provider,
                        is_file: false,
                        action: ActionKind::Copy { text: msg.hit.text },
                        alt_action: None,
                        file_meta: None,
                    });
                }
                if self.translate_items.len() >= 3 {
                    self.translating = false;
                }
            }
        }
        // 接收异步 Shell 图标
        while let Ok(msg) = self.icon_rx.try_recv() {
            self.icon_cache.apply_loaded(msg);
        }
        // 空闲 15s 后卸载 mmap 与图标缓存，并回收进程工作集
        if !self.open && self.pending_unload.swap(false, Ordering::Relaxed) {
            self.indexer.unload_mmap();
            self.icon_cache.clear();
            trim_memory();
        }
    }

    fn re_evaluate(&mut self) {
        self.translate_items.clear();
        self.translating = false;
        self.last_translated_query.clear();
        self.active_idx = 0;

        let trimmed = self.query.trim();
        if trimmed.is_empty() {
            self.rule_items.clear();
            self.file_items.clear();
            self.net_target = None;
            self.allow_files = false;
            self.probe_label = None;
            self.search_seq.fetch_add(1, Ordering::Relaxed);
            return;
        }

        let (items, net, allow_files) =
            self.engine.evaluate_with_mode(&self.query, &self.cfg, &self.mode);
        self.rule_items = items;
        self.allow_files = allow_files;

        // TCP 探测
        if let Some(ref target) = net {
            let port = target.port.unwrap_or(if self.mode == InputMode::Rdp { 3389 } else { 22 });
            let key = format!("{}:{port}", target.host);
            let same = self.probe_label.as_ref().map(|p| p.0 == key).unwrap_or(false);
            if !same {
                self.probe_seq += 1;
                let seq = self.probe_seq;
                let host = target.host.clone();
                let tx = self.probe_tx.clone();
                self.probe_label = Some((key.clone(), None, "探测中...".into()));
                std::thread::spawn(move || {
                    let res = actions::tcp_probe(&host, port, 1200)
                        .map(|ms| ms as u128)
                        .map_err(|_| "超时".to_string());
                    let _ = tx.send(ProbeDoneMsg { seq, target: key, result: res });
                    crate::win::wake_app();
                });
            }
        } else {
            self.probe_label = None;
        }
        self.net_target = net;

        if allow_files {
            self.spawn_file_search_debounced(180);
        } else {
            self.search_seq.fetch_add(1, Ordering::Relaxed);
            self.file_items.clear();
        }
    }

    fn spawn_file_search(&mut self) {
        self.spawn_file_search_debounced(0);
    }

    fn spawn_file_search_debounced(&mut self, delay_ms: u64) {
        let q = self.query.trim().to_string();
        if q.is_empty() || !self.allow_files {
            self.search_seq.fetch_add(1, Ordering::Relaxed);
            self.searching.store(false, Ordering::Relaxed);
            self.file_items.clear();
            return;
        }
        let seq = self.search_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let seq_ref = self.search_seq.clone();
        let searching_ref = self.searching.clone();
        searching_ref.store(true, Ordering::Relaxed);
        let indexer = self.indexer.clone();
        let cfg = self.cfg.clone();
        let cat = self.category;
        let sz = self.size_filter;
        let tm = self.time_filter;
        let sort = cfg.file_sort;
        let limit = cfg.max_file_results;
        let tx = self.search_tx.clone();
        std::thread::spawn(move || {
            if delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
                if seq_ref.load(Ordering::Relaxed) != seq {
                    return;
                }
            }
            indexer.ensure_loaded_sync(&cfg);
            let entries = indexer.search_filtered(&q, cat, sz, tm, sort, limit);
            if seq_ref.load(Ordering::Relaxed) == seq {
                searching_ref.store(false, Ordering::Relaxed);
            }
            let items: Vec<ResultItem> = entries
                .into_iter()
                .map(|e: FileEntry| {
                    let full = if e.dir.ends_with('\\') || e.dir.ends_with('/') {
                        format!("{}{}", e.dir, e.name)
                    } else {
                        format!("{}\\{}", e.dir, e.name)
                    };
                    let mut parts = Vec::new();
                    parts.push(e.dir.clone());
                    if !e.is_dir {
                        if let Some(s) = e.size {
                            parts.push(format_file_size(s));
                        }
                    }
                    if let Some(mt) = e.mtime {
                        parts.push(format_mtime(mt));
                    }
                    ResultItem {
                        title: e.name.clone(),
                        subtitle: parts.join(" · "),
                        badge: if e.is_dir { "DIR".into() } else { "FILE".into() },
                        is_file: true,
                        action: ActionKind::OpenFile { path: full.clone() },
                        alt_action: Some(ActionKind::RevealFile { path: full.clone() }),
                        file_meta: Some(super::rules::FileMeta {
                            path: full,
                            is_dir: e.is_dir,
                            size: e.size,
                            mtime: e.mtime,
                        }),
                    }
                })
                .collect();
            let _ = tx.send(SearchDoneMsg { seq, query: q, items });
            crate::win::wake_app();
        });
    }

    fn trigger_translate(&mut self) {
        let raw = self.query.trim();
        let text = if self.mode == InputMode::Translate {
            raw
        } else if let Some(r) = raw.strip_prefix("tr ").or_else(|| raw.strip_prefix("翻译 ")) {
            r.trim()
        } else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let max_chars = self.cfg.translate.translate_max_chars.max(20);
        let clipped: String = text.chars().take(max_chars).collect();
        if self.last_translated_query == clipped
            && (self.translating || !self.translate_items.is_empty())
        {
            return;
        }
        self.last_translated_query = clipped.clone();
        self.translate_seq += 1;
        let seq = self.translate_seq;
        self.translate_items.clear();
        self.translating = true;
        let keys = self.cfg.translate.to_keys();
        let tx = self.translate_tx.clone();
        translate_concurrent(clipped, keys, move |hit| {
            let _ = tx.send(TranslateDoneMsg { seq, hit });
            crate::win::wake_app();
        });
    }

    fn all_visible_items(&self) -> Vec<ResultItem> {
        if !self.translate_items.is_empty() {
            return self.translate_items.clone();
        }
        let mut out = Vec::with_capacity(self.rule_items.len() + self.file_items.len());
        out.extend(self.rule_items.iter().cloned());
        out.extend(self.file_items.iter().cloned());
        out
    }

    fn execute_action(&mut self, action: &ActionKind, badge: &str, ui: &mut Ui<'_>) -> bool {
        // 记忆最近使用的网页搜索引擎
        if self.mode == InputMode::Web && !badge.is_empty() {
            self.cfg.last_web_engine = badge.to_string();
            let _ = self.cfg.save_section();
        }
        match action {
            ActionKind::RebuildIndex => {
                self.rebuild_index();
                false
            }
            ActionKind::Copy { text } => {
                actions::copy_to_clipboard(std::ptr::null_mut(), text);
                self.set_toast("已复制到剪贴板");
                false
            }
            ActionKind::CopyFile { path } => {
                if actions::copy_file_to_clipboard(std::ptr::null_mut(), path) {
                    self.set_toast("已复制文件对象");
                } else {
                    self.set_toast("复制文件失败");
                }
                false
            }
            _ => {
                if let Some(msg) = actions::execute_action(action, &self.cfg, std::ptr::null_mut()) {
                    self.set_toast(msg);
                    false
                } else {
                    ui.hide_window();
                    self.on_hidden();
                    true
                }
            }
        }
    }

    pub fn ui(&mut self, ui: &mut Ui<'_>) {
        if !self.open {
            return;
        }
        if !self.styled {
            self.styled = true;
            let width = self.cfg.width.clamp(460.0, 1100.0) as i32;
            let h = self.compute_desired_height(width as f32) as i32;
            apply_win32_bounds_and_style(self.anchor_x, self.anchor_y, width, h, true);
        }

        // 失焦自动隐藏（右键菜单或刚呼出 250ms 内不隐藏）
        if ui.window_focused() {
            self.was_focused = true;
        } else if !self.context_menu_open
            && (self.was_focused || self.opened_at.elapsed() > Duration::from_millis(250))
        {
            ui.hide_window();
            self.on_hidden();
            return;
        }

        // Esc：隐藏面板
        if ui.shortcut_pressed(Shortcut::new(Key::Escape)) {
            ui.hide_window();
            self.on_hidden();
            return;
        }

        // 动态调整高度（顶部锚定在居中位置，结果向下展开）
        let width = self.cfg.width.clamp(460.0, 1100.0);
        let desired_h = self.compute_desired_height(width);
        let target_sz = (width.round() as i32, desired_h.round() as i32);
        if target_sz != self.last_win_size {
            self.last_win_size = target_sz;
            apply_win32_bounds_and_style(self.anchor_x, self.anchor_y, target_sz.0, target_sz.1, false);
        }

        // 仅在鼠标真实移动时才切换悬停选中项，避免静止鼠标覆盖键盘上下键导航。
        let cur_pointer = ui.input().pointer;
        let pointer_moved = matches!(
            (self.last_pointer, cur_pointer),
            (Some(prev), Some(cur)) if (prev.0 - cur.0).abs() > 3.0 || (prev.1 - cur.1).abs() > 3.0
        );
        if cur_pointer.is_some() && (self.last_pointer.is_none() || pointer_moved) {
            self.last_pointer = cur_pointer;
        }

        // 键盘上下循环导航（使用 take_key，确保输入框聚焦时也能移动选中项并自动滚入视图）
        let total = self.visible_item_count();
        let mut scroll_active = false;
        if total > 0 && ui.take_key(Key::Down) {
            self.active_idx = (self.active_idx + 1) % total;
            scroll_active = true;
        }
        if total > 0 && ui.take_key(Key::Up) {
            self.active_idx = if self.active_idx == 0 { total - 1 } else { self.active_idx - 1 };
            scroll_active = true;
        }
        let mut enter_pressed = ui.shortcut_pressed(Shortcut::new(Key::Enter));
        let mut ctrl_enter = enter_pressed && ui.input().command;
        let mut select_all_resp: Option<cpui::Response> = None;

        let dark = self.cfg.resolved_dark();
        let pal = palette(dark);
        let bg = pal.drop_bg.alpha(self.cfg.opacity.clamp(0.4, 1.0));
        let border = parse_hex_rgb(&self.cfg.border_color)
            .map(Color::hex)
            .unwrap_or(pal.drop_border);

        let mut next_mode: Option<InputMode> = None;
        let mut exec_item: Option<(ActionKind, String)> = None;
        let mut do_clear_query = false;
        let mut open_settings = false;

        let toolbox_rows = self.toolbox_rows(width);
        let has_file_toolbar = self.mode == InputMode::File
            || (self.mode == InputMode::Auto
                && self.allow_files
                && !self.file_items.is_empty());
        let visible_items = self.all_visible_items();
        let show_results = has_file_toolbar || !visible_items.is_empty() || self.translating;

        ui.container(
            cpui::Style::column()
                .w_fill()
                .h_fill()
                .bg(bg)
                .border(1.0, border)
                .rounded(10)
                .px(12)
                .py(10)
                .gap(8),
        )
        .children(|ui| {
            // 1) 顶部工具箱（按快捷键 0/1/2/3/4/5 排序，超出自动折为 2 排，第 1 排最右放置设置图标）
            ui.container(cpui::Style::column().w_fill().gap(6)).children(|ui| {
                for (row_idx, row) in toolbox_rows.iter().enumerate() {
                    ui.row().w_fill().gap(4).items_center().children(|ui| {
                        for &idx in row {
                            let opt = &self.mode_options[idx];
                            let selected = self.mode == opt.mode;
                            let sc = self.shortcut_for(&opt.mode);
                            let label = match sc {
                                Some(c) => format!("{c} {}", opt.label),
                                None => opt.label.clone(),
                            };
                            let btn_bg = if selected { pal.accent } else { pal.badge_bg };
                            let btn_fg = if selected { Color::hex(0xFFFFFF) } else { pal.text_primary };
                            let (_, resp) = ui
                                .container(
                                    cpui::Style::row()
                                        .px(6)
                                        .h(26)
                                        .items_center()
                                        .rounded(6)
                                        .bg(btn_bg),
                                )
                                .children_with_response(|ui| {
                                    ui.text(&label).text_size(11.5).text_color(btn_fg);
                                });
                            if !opt.subtitle.is_empty() {
                                ui.tooltip(&resp, &format!("{} — {}", opt.title, opt.subtitle));
                            }
                            if resp.clicked() {
                                next_mode = Some(opt.mode.clone());
                            }
                        }
                        if row_idx == 0 {
                            ui.container(cpui::Style::row().w_fill()).children(|_| {});
                            if ui
                                .button("")
                                .icon(IconName::Settings)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip("插件设置")
                                .clicked()
                            {
                                open_settings = true;
                            }
                        }
                    });
                }
            });

            // 2) 输入框（去掉外层重复边框，仅保留 text_input 自身焦点框）
            ui.container(
                cpui::Style::row()
                    .w_fill()
                    .h(36)
                    .px(2)
                    .gap(8)
                    .items_center(),
            )
            .children(|ui| {
                if ui
                    .button("")
                    .icon(IconName::Search)
                    .icon_only()
                    .ghost()
                    .small()
                    .clicked()
                {
                    enter_pressed = true;
                }
                let mut inp = ui
                    .text_input(&mut self.query)
                    .placeholder(self.mode.placeholder())
                    .w_fill();
                if self.focus_input_next {
                    inp = inp.autofocus();
                    self.focus_input_next = false;
                }
                let resp = inp.response();
                if resp.changed() {
                    if let Some(target_mode) = self.match_shortcut_switch(&self.query) {
                        self.query.clear();
                        next_mode = Some(target_mode);
                    } else {
                        self.re_evaluate();
                    }
                }
                if resp.submitted() {
                    enter_pressed = true;
                    ctrl_enter = ui.input().command;
                }
                if self.select_all_next {
                    select_all_resp = Some(resp);
                }
                // 网络探测延迟徽标
                if let Some((_, ms_opt, ref err)) = self.probe_label {
                    let (badge_txt, badge_col) = match ms_opt {
                        Some(ms) => (format!("{ms}ms"), pal.ok),
                        None if err == "探测中..." => ("...".to_string(), pal.text_muted),
                        None => ("超时".to_string(), pal.err),
                    };
                    ui.container(
                        cpui::Style::row()
                            .px(6)
                            .h(20)
                            .items_center()
                            .rounded(4)
                            .bg(pal.badge_bg),
                    )
                    .children(|ui| {
                        ui.text(&badge_txt).text_size(11.0).text_color(badge_col);
                    });
                }
                if !self.query.is_empty()
                    && ui
                        .button("")
                        .icon(IconName::Close)
                        .icon_only()
                        .small()
                        .tooltip("清空")
                        .clicked()
                    {
                        do_clear_query = true;
                    }
            });

            // 3) 可展开结果区
            if show_results {
                ui.container(cpui::Style::row().w_fill().h(1).bg(pal.divider)).children(|_| {});

                if has_file_toolbar {
                    ui.row().w_fill().h(26).gap(4).items_center().children(|ui| {
                        for cat in FileCategory::ALL {
                            let active = self.category == cat;
                            let (_, r) = ui
                                .container(
                                    cpui::Style::row()
                                        .px(6)
                                        .h(22)
                                        .items_center()
                                        .rounded(4)
                                        .bg(if active { pal.row_active } else { Color::hex(0x000000).alpha(0.0) }),
                                )
                                .children_with_response(|ui| {
                                    ui.text(cat.label())
                                        .text_size(11.5)
                                        .text_color(if active { pal.accent } else { pal.text_secondary });
                                });
                            if r.clicked() {
                                self.category = cat;
                                self.spawn_file_search();
                            }
                        }
                        ui.container(cpui::Style::row().w_fill()).children(|_| {});
                        // 排序下拉框
                        let mut sort_key = self.cfg.file_sort.as_str().to_string();
                        let sort_opts: Vec<(String, &'static str)> = FileSortMode::ALL
                            .iter()
                            .map(|m| (m.as_str().to_string(), m.label()))
                            .collect();
                        if ui.select(&mut sort_key, &sort_opts).small().w(104).changed() {
                            self.cfg.file_sort = FileSortMode::from_str_lossy(&sort_key);
                            let _ = self.cfg.save_section();
                            self.spawn_file_search();
                        }
                    });
                }

                if self.translating && visible_items.is_empty() {
                    ui.row().w_fill().h(32).items_center().px(6).children(|ui| {
                        ui.text("正在并发翻译...").text_size(12.5).text_color(pal.text_muted);
                    });
                }

                if !visible_items.is_empty() {
                    let row_h = if self.is_showing_files() { 44.0 } else { 36.0 };
                    let list_max_h = (visible_items.len() as f32 * row_h
                        + visible_items.len().saturating_sub(1) as f32 * 2.0)
                        .min(360.0);
                    let preview_color = visible_items
                        .iter()
                        .find(|it| matches!(it.badge.as_str(), "HEX" | "RGB" | "RGBA"))
                        .and_then(|it| crate::clipboard::parse_color(&it.title));
                    ui.row().w_fill().gap(10).items_center().children(|ui| {
                        ui.scroll().w_fill().h(list_max_h).gap(2.0).children(|ui| {
                            for (i, item) in visible_items.iter().enumerate() {
                                let selected = i == self.active_idx;
                                let mut row_bmp = None;
                                if let Some(ref fm) = item.file_meta {
                                    row_bmp = self.icon_cache.get(&fm.path, fm.is_dir, &self.icon_tx, 0, 0);
                                }
                                let (_, resp) = ui
                                    .container(
                                        cpui::Style::row()
                                            .w_fill()
                                            .h(row_h)
                                            .px(8)
                                            .gap(8)
                                            .items_center()
                                            .rounded(6)
                                            .bg(if selected { pal.row_active } else { Color::hex(0x000000).alpha(0.0) }),
                                    )
                                    .children_with_response(|ui| {
                                        if let Some(bmp) = row_bmp {
                                            ui.image(&bmp).w(18).h(18);
                                        } else {
                                            ui.container(
                                                cpui::Style::row()
                                                    .px(6)
                                                    .h(20)
                                                    .items_center()
                                                    .rounded(4)
                                                    .bg(pal.badge_bg),
                                            )
                                            .children(|ui| {
                                                ui.text(&item.badge)
                                                    .text_size(10.5)
                                                    .text_color(pal.accent);
                                            });
                                        }
                                    ui.container(cpui::Style::column().w_fill().gap(1)).children(|ui| {
                                        ui.text(&item.title)
                                            .text_size(13.0)
                                            .text_color(pal.text_primary);
                                        if !item.subtitle.is_empty() {
                                            ui.text(&item.subtitle)
                                                .text_size(11.0)
                                                .text_color(pal.text_muted);
                                        }
                                    });
                                    if let Some(ref fm) = item.file_meta {
                                        if !fm.is_dir {
                                            if ui
                                                .button("")
                                                .icon(IconName::Copy)
                                                .icon_only()
                                                .ghost()
                                                .small()
                                                .tooltip("复制文件名")
                                                .clicked()
                                            {
                                                exec_item = Some((
                                                    ActionKind::Copy { text: item.title.clone() },
                                                    String::new(),
                                                ));
                                            }
                                            if ui
                                                .button("")
                                                .icon(IconName::Link)
                                                .icon_only()
                                                .ghost()
                                                .small()
                                                .tooltip("复制完整路径")
                                                .clicked()
                                            {
                                                exec_item = Some((
                                                    ActionKind::Copy { text: fm.path.clone() },
                                                    String::new(),
                                                ));
                                            }
                                        }
                                        if ui
                                            .button("")
                                            .icon(IconName::Folder)
                                            .icon_only()
                                            .ghost()
                                            .small()
                                            .tooltip("打开所在目录")
                                            .clicked()
                                        {
                                            exec_item = Some((
                                                ActionKind::RevealFile { path: fm.path.clone() },
                                                item.badge.clone(),
                                            ));
                                        }
                                    }
                                });
                            if scroll_active && selected {
                                ui.scroll_into_view(&resp);
                            }
                            if pointer_moved && resp.hovered() && self.active_idx != i {
                                self.active_idx = i;
                            }
                            if resp.clicked() && exec_item.is_none() {
                                exec_item = Some((item.action.clone(), item.badge.clone()));
                            }
                        }
                        });
                        if let Some(cv) = preview_color {
                            let sz = (list_max_h - 4.0).clamp(64.0, 108.0);
                            let rgb = ((cv.r as u32) << 16) | ((cv.g as u32) << 8) | cv.b as u32;
                            let col = Color::hex(rgb).alpha(cv.a as f32 / 255.0);
                            ui.container(
                                cpui::Style::row()
                                    .w(sz)
                                    .h(sz)
                                    .rounded(8)
                                    .bg(Color::hex(0xFFFFFF))
                                    .border(1.0, border),
                            )
                            .children(|ui| {
                                ui.container(
                                    cpui::Style::row().w_fill().h_fill().rounded(7).bg(col),
                                );
                            });
                        }
                    });
                }

                // 底部状态栏
                let footer_text = if let Some((ref msg, at)) = self.toast {
                    if at.elapsed() < Duration::from_secs(3) {
                        msg.clone()
                    } else {
                        self.default_footer_text()
                    }
                } else {
                    self.default_footer_text()
                };
                ui.row().w_fill().h(18).px(4).items_center().children(|ui| {
                    ui.text(&footer_text).text_size(11.0).text_color(pal.text_muted);
                });
            }
        });

        if let Some(resp) = select_all_resp {
            self.select_all_next = false;
            ui.select_text(&resp, 0..self.query.len());
        }
        if open_settings {
            ui.hide_window();
            self.on_hidden();
            crate::settings_ui::open_settings_window();
            return;
        }
        if do_clear_query {
            self.query.clear();
            self.focus_input_next = true;
            self.re_evaluate();
        }
        if let Some(m) = next_mode {
            self.mode = m;
            self.focus_input_next = true;
            self.re_evaluate();
        }
        if enter_pressed && exec_item.is_none() {
            let trimmed = self.query.trim();
            let is_tr = self.mode == InputMode::Translate
                || trimmed.starts_with("tr ")
                || trimmed.starts_with("翻译 ");
            if is_tr && self.translate_items.is_empty() {
                self.trigger_translate();
            } else if let Some(it) = visible_items.get(self.active_idx) {
                let act = if ctrl_enter {
                    it.alt_action.clone().unwrap_or_else(|| it.action.clone())
                } else {
                    it.action.clone()
                };
                exec_item = Some((act, it.badge.clone()));
            }
        }
        if let Some((act, badge)) = exec_item {
            self.execute_action(&act, &badge, ui);
        }
    }

    fn default_footer_text(&self) -> String {
        if self.mode == InputMode::File || self.is_showing_files() {
            let stats = self.indexer.stats();
            if stats.indexing {
                "索引构建中...".into()
            } else if stats.total_entries > 0 {
                let count_txt = if self.query.trim().is_empty() {
                    String::new()
                } else if self.searching.load(Ordering::Relaxed) {
                    " · 检索中...".to_string()
                } else {
                    let n = self.file_items.len();
                    if n >= self.cfg.max_file_results {
                        format!(" · 结果 {n}+ 条")
                    } else {
                        format!(" · 结果 {n} 条")
                    }
                };
                format!("索引 {} 条{count_txt} · Enter 打开 · Ctrl+Enter 定位", stats.total_entries)
            } else {
                "未加载索引 · 请在设置中重建或配置 arke_data_dir".into()
            }
        } else if self.mode == InputMode::Translate {
            let n = self.translate_items.len();
            if n > 0 {
                format!("结果 {n} 条 · 点击复制")
            } else {
                "Enter 并发翻译 · 点击结果复制".into()
            }
        } else {
            let n = self.rule_items.len() + self.file_items.len();
            if n > 0 {
                format!("结果 {n} 条 · Esc 隐藏 · ↑↓ 选择 · Enter 执行")
            } else {
                "Esc 隐藏 · ↑↓ 选择 · Enter 执行".into()
            }
        }
    }
}

fn estimate_btn_width(label: &str, has_shortcut: bool) -> f32 {
    let mut w = 12.0; // px(6)*2
    if has_shortcut {
        w += 9.5;
    }
    for c in label.chars() {
        w += if c.is_ascii() { 6.5 } else { 11.5 };
    }
    w
}

#[cfg(windows)]
fn centered_work_area_pos(log_w: i32, log_h: i32) -> (i32, i32) {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let scale = (dpi_x as f32 / 96.0).max(1.0);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..std::mem::zeroed()
        };
        if GetMonitorInfoW(mon, &mut mi) != 0 {
            let rc = mi.rcWork;
            let phys_w = (log_w as f32 * scale).round() as i32;
            let phys_h = (log_h as f32 * scale).round() as i32;
            let x = rc.left + ((rc.right - rc.left) - phys_w) / 2;
            let y = rc.top + ((rc.bottom - rc.top) - phys_h) / 2;
            return (x, y);
        }
    }
    (400, 300)
}

#[cfg(not(windows))]
fn centered_work_area_pos(_win_w: i32, _win_h: i32) -> (i32, i32) {
    (400, 300)
}

#[cfg(windows)]
fn apply_win32_bounds_and_style(x: i32, y: i32, log_w: i32, log_h: i32, activate: bool) {
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GWL_EXSTYLE, GetWindowLongW, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOZORDER,
        SetWindowLongW, SetWindowPos, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };
    let title: Vec<u16> = PANEL_WINDOW_TITLE
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        if hwnd.is_null() {
            return;
        }
        crate::win::dwm_disable_transitions(hwnd);
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let new_ex = (ex & !(WS_EX_APPWINDOW as i32)) | (WS_EX_TOOLWINDOW | WS_EX_TOPMOST) as i32;
        if new_ex != ex {
            SetWindowLongW(hwnd, GWL_EXSTYLE, new_ex);
        }
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
        let w = (log_w as f32 * scale).round() as i32;
        let h = (log_h as f32 * scale).round() as i32;
        let mut flags = SWP_NOZORDER;
        if !activate {
            flags |= SWP_NOACTIVATE;
        }
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, flags);
    }
}

#[cfg(not(windows))]
fn apply_win32_bounds_and_style(_x: i32, _y: i32, _w: i32, _h: i32, _activate: bool) {}

#[cfg(windows)]
fn trim_memory() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

#[cfg(not(windows))]
fn trim_memory() {}
