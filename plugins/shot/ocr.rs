//! 百度 OCR 识别（高精度→标准版自动降级、按月额度缓存）与 CPUI `ui.textarea` 结果弹窗。

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cpui::{Color, IconName, Ui, Window};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use windows::core::PWSTR;
use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_ContainerFormatPng,
    GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
    WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, GetHGlobalFromStream, IPropertyBag2, PROPBAG2,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Variant::VARIANT;

use super::ui::wide;

pub const OCR_WINDOW_TITLE: &str = "OCR 识别结果";

pub fn ocr_window() -> Window {
    Window::named("shot_ocr")
}

const ENDPOINTS: [(&str, &str); 4] = [
    ("accurate", "高精度含位置版"),
    ("general", "标准含位置版"),
    ("accurate_basic", "高精度版"),
    ("general_basic", "标准版"),
];

const MAX_SIDE: u32 = 4096;
const MAX_IMAGE_BYTES: usize = 3 * 1024 * 1024;
const TOKEN_MARGIN_SECS: u64 = 300;
const HTTP_TIMEOUT_SECS: u64 = 30;

static REQ_SEQ: AtomicU64 = AtomicU64::new(1);
static STATE_LOCK: Mutex<()> = Mutex::new(());
static EVENTS: Mutex<Vec<OcrEvent>> = Mutex::new(Vec::new());

pub struct OcrSuccess {
    pub text: String,
    pub label: String,
    pub slug: String,
    pub avg_prob: Option<f64>,
    pub min_prob: Option<f64>,
}

pub enum OcrEvent {
    Started { req_id: u64 },
    Done { req_id: u64, result: Result<OcrSuccess, String> },
}

/// 取出截图插件投递给主程序 CPUI 窗口的 OCR 事件队列。
pub fn take_events() -> Vec<OcrEvent> {
    if let Ok(mut guard) = EVENTS.lock() {
        std::mem::take(&mut *guard)
    } else {
        Vec::new()
    }
}

fn push_event(ev: OcrEvent) {
    if let Ok(mut guard) = EVENTS.lock() {
        guard.push(ev);
    }
    crate::win::wake_app();
}

/// 发起一次 OCR 识别：通知主程序打开/复用 CPUI 弹窗显示「识别中…」，后台线程完成后回填结果。
pub fn start(api_key: String, secret_key: String, pixels: Vec<u8>, w: u32, h: u32) {
    let req_id = REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    push_event(OcrEvent::Started { req_id });

    std::thread::spawn(move || {
        let result = recognize(&api_key, &secret_key, &pixels, w, h);
        push_event(OcrEvent::Done { req_id, result });
    });
}

// ---------- CPUI 弹窗状态与界面渲染 ----------

#[derive(Default)]
pub struct OcrUiState {
    pub open: bool,
    pub req_id: u64,
    pub loading: bool,
    pub text: String,
    pub raw_text: String,
    pub api_label: String,
    pub api_slug: String,
    pub avg_prob: Option<f64>,
    pub min_prob: Option<f64>,
    pub error: Option<String>,
    pub hint: String,
    pub hint_at: Option<Instant>,
}

impl OcrUiState {
    pub fn begin(&mut self, req_id: u64) {
        self.open = true;
        self.req_id = req_id;
        self.loading = true;
        self.text.clear();
        self.raw_text.clear();
        self.api_label.clear();
        self.api_slug.clear();
        self.avg_prob = None;
        self.min_prob = None;
        self.error = None;
        self.hint.clear();
        self.hint_at = None;
    }

    pub fn finish(&mut self, req_id: u64, result: Result<OcrSuccess, String>) {
        if req_id != self.req_id {
            return;
        }
        self.loading = false;
        self.hint.clear();
        self.hint_at = None;
        match result {
            Ok(ok) => {
                self.raw_text = ok.text.clone();
                self.text = ok.text;
                self.api_label = ok.label;
                self.api_slug = ok.slug;
                self.avg_prob = ok.avg_prob;
                self.min_prob = ok.min_prob;
                self.error = None;
            }
            Err(err) => {
                self.raw_text.clear();
                self.api_label.clear();
                self.api_slug.clear();
                self.avg_prob = None;
                self.min_prob = None;
                self.error = Some(err.clone());
                self.text = format!("识别失败：\n{err}");
            }
        }
    }

    fn set_hint(&mut self, msg: &str) {
        self.hint = msg.to_string();
        self.hint_at = Some(Instant::now());
    }

    pub fn render(&mut self, ui: &mut Ui<'_>) {
        if let Some(at) = self.hint_at {
            if at.elapsed() >= Duration::from_secs(2) {
                self.hint.clear();
                self.hint_at = None;
            }
        }

        let t = ui.theme();
        let (_, win_h) = ui.window_size();
        let font_sz = t.font_size.max(11.0);
        // 根据窗口当前高度动态计算 textarea 行数，保证上下栏完整可见
        let line_h = font_sz * 1.48;
        let chrome_h = 152.0;
        let rows = ((win_h - chrome_h) / line_h).floor().clamp(6.0, 80.0) as u32;

        let (total_chars, non_ws_chars) = char_counts(&self.text);

        let mut pending_replace: Option<String> = None;
        let mut do_copy = false;
        let mut do_copy_close = false;
        let mut do_restore = false;

        ui.column().w_fill().h_fill().p(12).gap(10).bg(t.background).children(|ui| {
            // 顶部信息栏：识别接口 + 实时字数统计
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                if self.loading {
                    ui.text("正在调用百度 OCR 接口识别…").text_sm().muted();
                } else if self.error.is_some() {
                    ui.container(
                        cpui::Style::row()
                            .px(8)
                            .py(2)
                            .rounded(5)
                            .bg(Color::hex(0xdc2626).alpha(0.14)),
                    )
                    .children(|ui| {
                        ui.text("识别失败").text_sm().text_color(Color::hex(0xdc2626));
                    });
                } else if !self.api_label.is_empty() {
                    ui.container(
                        cpui::Style::row()
                            .px(8)
                            .py(2)
                            .rounded(5)
                            .gap(6)
                            .items_center()
                            .bg(t.secondary),
                    )
                    .children(|ui| {
                        ui.text(format!("接口：{}", self.api_label)).text_sm();
                        ui.text(format!("({})", self.api_slug)).text_sm().muted();
                    });
                    if let Some(avg) = self.avg_prob {
                        let prob_text = match self.min_prob {
                            Some(min) => format!("准确率：{:.1}%（最低 {:.1}%）", avg * 100.0, min * 100.0),
                            None => format!("准确率：{:.1}%", avg * 100.0),
                        };
                        let t_prob = ui.text(prob_text).text_sm();
                        if avg < 0.90 {
                            t_prob.text_color(Color::hex(0xd97706));
                        } else {
                            t_prob.muted();
                        }
                    }
                } else {
                    ui.text("OCR 识别结果").text_sm().muted();
                }
                ui.spacer();
                ui.text(format!("字符：{total_chars}  ·  非空白：{non_ws_chars}"))
                    .text_sm()
                    .muted();
            });

            // 主编辑区：CPUI 原生多行 textarea（支持中文 IME、选区、右键菜单、撤销重做）
            let input_resp = ui
                .textarea(&mut self.text)
                .multiline(rows)
                .w_fill()
                .autofocus()
                .placeholder(if self.loading { "识别中…" } else { "识别结果将显示在这里…" })
                .response();

            // 预处理按钮行
            let disabled = self.loading;
            ui.flow().w_fill().gap(6).children(|ui| {
                if ui.button("合并行").small().disabled(disabled).clicked() {
                    pending_replace = Some(merge_lines(&self.text));
                }
                if ui.button("合并所有").small().disabled(disabled).clicked() {
                    pending_replace = Some(merge_all(&self.text));
                }
                if ui.button("合并空行").small().disabled(disabled).clicked() {
                    pending_replace = Some(merge_blank_lines(&self.text));
                }
                if ui.button("去空行").small().disabled(disabled).clicked() {
                    pending_replace = Some(remove_blank_lines(&self.text));
                }
                if ui.button("删除列表符").small().disabled(disabled).clicked() {
                    pending_replace = Some(strip_list_markers(&self.text));
                }
                if ui.button("去首尾空格").small().disabled(disabled).clicked() {
                    pending_replace = Some(trim_lines(&self.text));
                }
                if ui.button("标点半角").small().disabled(disabled).clicked() {
                    pending_replace = Some(to_half_width_punct(&self.text));
                }
                if ui.button("标点全角").small().disabled(disabled).clicked() {
                    pending_replace = Some(to_full_width_punct(&self.text));
                }
                if ui
                    .button("还原")
                    .icon(IconName::Undo)
                    .small()
                    .disabled(disabled || self.raw_text.is_empty())
                    .clicked()
                {
                    do_restore = true;
                }
            });

            // 底部主操作行
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                if !self.hint.is_empty() {
                    ui.text(&self.hint).text_sm().muted();
                }
                ui.spacer();
                if ui
                    .button("复制")
                    .icon(IconName::Copy)
                    .small()
                    .disabled(disabled)
                    .clicked()
                {
                    do_copy = true;
                }
                if ui
                    .button("复制并关闭")
                    .icon(IconName::Copy)
                    .primary()
                    .small()
                    .disabled(disabled)
                    .clicked()
                {
                    do_copy_close = true;
                }
            });

            // 预处理通过 replace_text 提交，保留 Ctrl+Z 撤销栈
            if let Some(next) = pending_replace {
                let len = self.text.len();
                ui.replace_text(&input_resp, 0..len, &next);
                self.hint.clear();
                self.hint_at = None;
            }
            if do_restore {
                let len = self.text.len();
                let raw = self.raw_text.clone();
                ui.replace_text(&input_resp, 0..len, &raw);
                self.set_hint("已还原原始结果");
            }
            if do_copy || do_copy_close {
                let to_copy = match ui.text_selection(&input_resp) {
                    Some(sel) if !sel.range().is_empty() => self.text[sel.range()].to_string(),
                    _ => self.text.clone(),
                };
                if crate::win::set_clipboard_text(&to_copy) {
                    if do_copy_close {
                        self.open = false;
                        ui.close_window();
                    } else {
                        self.set_hint("已复制");
                    }
                } else {
                    self.set_hint("复制失败");
                }
            }
        });
    }
}

// ---------- 百度 OCR 客户端与按月额度状态缓存 ----------

#[derive(Default, Serialize, Deserialize)]
struct OcrState {
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    token_expires_at: u64,
    /// 接口标识 -> 已耗尽月份 "YYYY-MM"
    #[serde(default)]
    exhausted_month: BTreeMap<String, String>,
}

fn state_path() -> PathBuf {
    crate::config::data_dir().join("ocr-state.json")
}

fn load_state() -> OcrState {
    fs::read_to_string(state_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(state: &OcrState) {
    if let Ok(json) = serde_json::to_string_pretty(state) {
        let _ = fs::write(state_path(), json);
    }
}

fn current_month() -> String {
    let st = unsafe { GetLocalTime() };
    format!("{:04}-{:02}", st.wYear, st.wMonth)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn make_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(HTTP_TIMEOUT_SECS)))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                // ureq 3 默认 root_certs 为 WebPki，搭配 native-tls 时必须显式切换为系统根证书
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
}

fn fetch_token(agent: &ureq::Agent, api_key: &str, secret_key: &str) -> Result<(String, u64), String> {
    let url = format!(
        "https://aip.baidubce.com/oauth/2.0/token?grant_type=client_credentials&client_id={}&client_secret={}",
        url_encode(api_key),
        url_encode(secret_key)
    );
    let mut resp = agent
        .post(&url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send_empty()
        .map_err(|e| format!("获取 access_token 失败：{e}"))?;
    let body = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("读取 token 响应失败：{e}"))?;
    let v: Value = serde_json::from_str(&body).map_err(|e| format!("token 响应 JSON 无效：{e}"))?;
    if let Some(err) = v.get("error_description").and_then(|x| x.as_str()) {
        return Err(format!("鉴权失败：{err}"));
    }
    let token = v
        .get("access_token")
        .and_then(|x| x.as_str())
        .ok_or_else(|| "token 响应缺少 access_token".to_string())?
        .to_string();
    let expires_in = v.get("expires_in").and_then(|x| x.as_u64()).unwrap_or(2_592_000);
    let expires_at = now_unix_secs() + expires_in.saturating_sub(TOKEN_MARGIN_SECS);
    Ok((token, expires_at))
}

fn get_token(
    agent: &ureq::Agent,
    state: &mut OcrState,
    api_key: &str,
    secret_key: &str,
    force_refresh: bool,
) -> Result<String, String> {
    let now = now_unix_secs();
    if !force_refresh
        && state.api_key == api_key
        && !state.access_token.is_empty()
        && state.token_expires_at > now
    {
        return Ok(state.access_token.clone());
    }
    let (token, expires_at) = fetch_token(agent, api_key, secret_key)?;
    state.api_key = api_key.to_string();
    state.access_token = token.clone();
    state.token_expires_at = expires_at;
    save_state(state);
    Ok(token)
}

fn recognize(
    api_key: &str,
    secret_key: &str,
    pixels: &[u8],
    w: u32,
    h: u32,
) -> Result<OcrSuccess, String> {
    let img_bytes = encode_for_ocr(pixels, w, h)?;
    let form_body = format!("image={}&probability=true", url_encode(&base64_encode(&img_bytes)));
    let agent = make_agent();
    let month = current_month();

    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = load_state();
    state.exhausted_month.retain(|_, m| m == &month);

    let mut token = get_token(&agent, &mut state, api_key, secret_key, false)?;
    let mut tried_any = false;

    for (slug, label) in ENDPOINTS {
        if state.exhausted_month.get(slug).map(String::as_str) == Some(month.as_str()) {
            continue;
        }
        tried_any = true;

        let mut retried_token = false;
        loop {
            let url = format!(
                "https://aip.baidubce.com/rest/2.0/ocr/v1/{slug}?access_token={}",
                url_encode(&token)
            );
            let mut resp = agent
                .post(&url)
                .header("Content-Type", "application/x-www-form-urlencoded")
                .send(form_body.as_bytes())
                .map_err(|e| format!("请求 {label} 失败：{e}"))?;
            let text = resp
                .body_mut()
                .read_to_string()
                .map_err(|e| format!("读取 {label} 响应失败：{e}"))?;
            let v: Value =
                serde_json::from_str(&text).map_err(|e| format!("{label} 响应 JSON 无效：{e}"))?;

            if let Some(code) = v.get("error_code").and_then(|x| x.as_i64()) {
                let msg = v
                    .get("error_msg")
                    .and_then(|x| x.as_str())
                    .unwrap_or("未知错误");
                if (code == 110 || code == 111) && !retried_token {
                    retried_token = true;
                    token = get_token(&agent, &mut state, api_key, secret_key, true)?;
                    continue;
                }
                if code == 17 || code == 19 {
                    crate::log::info(format!(
                        "[shot/ocr] {label} ({slug}) 额度耗尽 (code={code})，切换下一个接口"
                    ));
                    state.exhausted_month.insert(slug.to_string(), month.clone());
                    save_state(&state);
                    break;
                }
                return Err(format!("{label} ({slug}) 返回错误 ({code})：{msg}"));
            }

            let (text, avg_prob, min_prob) = parse_words_result(&v);
            return Ok(OcrSuccess {
                text,
                label: label.to_string(),
                slug: slug.to_string(),
                avg_prob,
                min_prob,
            });
        }
    }

    if !tried_any {
        Err("本月 4 个百度 OCR 接口额度均已记录为耗尽（下月自动重置）".into())
    } else {
        Err("4 个百度 OCR 接口额度均已用完".into())
    }
}

// ---------- 图片缩放与内存 WIC 编码 ----------

fn encode_for_ocr(pixels: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    if w == 0 || h == 0 || pixels.len() < (w as usize) * (h as usize) * 4 {
        return Err("无效图像数据".into());
    }
    let (owned, ew, eh);
    let src: &[u8] = if w > MAX_SIDE || h > MAX_SIDE {
        let scale = MAX_SIDE as f64 / w.max(h) as f64;
        ew = ((w as f64 * scale).round() as u32).clamp(1, MAX_SIDE);
        eh = ((h as f64 * scale).round() as u32).clamp(1, MAX_SIDE);
        owned = downscale_bgra(pixels, w, h, ew, eh);
        &owned
    } else {
        ew = w;
        eh = h;
        pixels
    };

    let png = encode_bgra_mem(src, ew, eh, None)?;
    if png.len() <= MAX_IMAGE_BYTES {
        return Ok(png);
    }
    let jpg85 = encode_bgra_mem(src, ew, eh, Some(0.85))?;
    if jpg85.len() <= MAX_IMAGE_BYTES {
        return Ok(jpg85);
    }
    encode_bgra_mem(src, ew, eh, Some(0.75))
}

fn downscale_bgra(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut dst = vec![0u8; (dw as usize) * (dh as usize) * 4];
    let sw_us = sw as usize;
    let sh_us = sh as usize;
    for dy in 0..dh as usize {
        let sy0 = dy * sh_us / dh as usize;
        let sy1 = ((dy + 1) * sh_us / dh as usize).max(sy0 + 1).min(sh_us);
        for dx in 0..dw as usize {
            let sx0 = dx * sw_us / dw as usize;
            let sx1 = ((dx + 1) * sw_us / dw as usize).max(sx0 + 1).min(sw_us);
            let mut sum = [0u32; 4];
            let mut cnt = 0u32;
            for sy in sy0..sy1 {
                let row = sy * sw_us;
                for sx in sx0..sx1 {
                    let i = (row + sx) * 4;
                    sum[0] += src[i] as u32;
                    sum[1] += src[i + 1] as u32;
                    sum[2] += src[i + 2] as u32;
                    sum[3] += src[i + 3] as u32;
                    cnt += 1;
                }
            }
            let di = (dy * dw as usize + dx) * 4;
            dst[di] = (sum[0] / cnt) as u8;
            dst[di + 1] = (sum[1] / cnt) as u8;
            dst[di + 2] = (sum[2] / cnt) as u8;
            dst[di + 3] = (sum[3] / cnt) as u8;
        }
    }
    dst
}

fn encode_bgra_mem(pixels: &[u8], w: u32, h: u32, jpeg_quality: Option<f32>) -> Result<Vec<u8>, String> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if hr.is_err() && hr.0 != -2147417850 {
            return Err(format!("CoInitializeEx 失败: {hr:?}"));
        }
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)
            .map_err(|e| format!("创建内存流失败：{e}"))?;
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC factory 失败：{e}"))?;
        let container = match jpeg_quality {
            Some(_) => &GUID_ContainerFormatJpeg,
            None => &GUID_ContainerFormatPng,
        };
        let encoder = factory
            .CreateEncoder(container, ptr::null())
            .map_err(|e| format!("WIC encoder 失败：{e}"))?;
        encoder
            .Initialize(&stream, WICBitmapEncoderNoCache)
            .map_err(|e| format!("WIC encoder 初始化失败：{e}"))?;
        let mut frame = None;
        let mut opts: Option<IPropertyBag2> = None;
        encoder
            .CreateNewFrame(&mut frame, &mut opts)
            .map_err(|e| format!("WIC 创建帧失败：{e}"))?;
        let frame = frame.ok_or("WIC frame 为空")?;

        if let (Some(quality), Some(bag)) = (jpeg_quality, opts.as_ref()) {
            let mut prop_name = wide("ImageQuality");
            let pb = PROPBAG2 {
                pstrName: PWSTR(prop_name.as_mut_ptr()),
                ..Default::default()
            };
            let var = VARIANT::from(quality);
            let _ = bag.Write(1, &pb, &var);
        }

        frame
            .Initialize(opts.as_ref())
            .map_err(|e| format!("WIC frame 初始化失败：{e}"))?;
        frame.SetSize(w, h).map_err(|e| format!("WIC SetSize 失败：{e}"))?;

        if jpeg_quality.is_some() {
            let mut fmt = GUID_WICPixelFormat24bppBGR;
            frame
                .SetPixelFormat(&mut fmt)
                .map_err(|e| format!("WIC SetPixelFormat 失败：{e}"))?;
            let src_row = (w as usize) * 4;
            let dst_row = ((w as usize) * 3 + 3) & !3;
            let mut bgr = vec![0u8; dst_row * h as usize];
            for y in 0..h as usize {
                let srow = &pixels[y * src_row..(y + 1) * src_row];
                let drow = &mut bgr[y * dst_row..y * dst_row + (w as usize) * 3];
                for x in 0..w as usize {
                    drow[x * 3] = srow[x * 4];
                    drow[x * 3 + 1] = srow[x * 4 + 1];
                    drow[x * 3 + 2] = srow[x * 4 + 2];
                }
            }
            frame
                .WritePixels(h, dst_row as u32, &bgr)
                .map_err(|e| format!("WIC 写入像素失败：{e}"))?;
        } else {
            let mut fmt = GUID_WICPixelFormat32bppBGRA;
            frame
                .SetPixelFormat(&mut fmt)
                .map_err(|e| format!("WIC SetPixelFormat 失败：{e}"))?;
            frame
                .WritePixels(h, w * 4, pixels)
                .map_err(|e| format!("WIC 写入像素失败：{e}"))?;
        }

        frame.Commit().map_err(|e| format!("WIC frame Commit 失败：{e}"))?;
        encoder.Commit().map_err(|e| format!("WIC encoder Commit 失败：{e}"))?;

        let hglobal = GetHGlobalFromStream(&stream)
            .map_err(|e| format!("获取内存流句柄失败：{e}"))?;
        let size = GlobalSize(hglobal);
        let p = GlobalLock(hglobal) as *const u8;
        if p.is_null() || size == 0 {
            let _ = GlobalUnlock(hglobal);
            return Err("编码结果为空".into());
        }
        let out = std::slice::from_raw_parts(p, size).to_vec();
        let _ = GlobalUnlock(hglobal);
        Ok(out)
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = if chunk.len() > 1 { chunk[1] as usize } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as usize } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(n >> 18) & 63] as char);
        out.push(TABLE[(n >> 12) & 63] as char);
        out.push(if chunk.len() > 1 { TABLE[(n >> 6) & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[n & 63] as char } else { '=' });
    }
    out
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{b:02X}");
            }
        }
    }
    out
}

// ---------- 文本预处理（输出 LF，适配 cpui::textarea） ----------

fn split_lines_norm(text: &str) -> Vec<String> {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .map(String::from)
        .collect()
}

fn is_sentence_end(ch: char) -> bool {
    matches!(ch, '。' | '！' | '？' | '!' | '?' | ';' | '；' | ':' | '：')
}

fn push_joined(dst: &mut String, next: &str) {
    if !dst.is_empty() {
        let last = dst.chars().last().unwrap_or(' ');
        let first = next.chars().next().unwrap_or(' ');
        let need_space = (last.is_ascii_alphanumeric() && first.is_ascii_alphanumeric())
            || (last.is_ascii_punctuation()
                && !matches!(last, '-' | '(' | '[' | '/' | '\'')
                && first.is_ascii_alphanumeric());
        if need_space {
            dst.push(' ');
        }
    }
    dst.push_str(next);
}

fn is_isolated_icon_noise(text: &str) -> bool {
    let t = text.trim();
    let mut chars = t.chars();
    matches!(chars.next(), Some('®' | '℗')) && chars.next().is_none()
}

struct WordBox {
    text: String,
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

impl WordBox {
    fn center_y(&self) -> f64 {
        self.top + self.height * 0.5
    }
}

/// 解析百度 OCR `words_result`：含坐标时按 Y 轴聚类还原真实视觉行，并过滤孤立图标误识字符。
fn parse_words_result(v: &Value) -> (String, Option<f64>, Option<f64>) {
    let Some(arr) = v.get("words_result").and_then(|x| x.as_array()) else {
        return (String::new(), None, None);
    };
    let mut boxes: Vec<WordBox> = Vec::with_capacity(arr.len());
    let mut plain: Vec<String> = Vec::new();
    let mut has_location = false;
    let mut prob_sum = 0.0f64;
    let mut prob_weight = 0.0f64;
    let mut min_prob: Option<f64> = None;

    for item in arr {
        let Some(words) = item.get("words").and_then(|w| w.as_str()) else {
            continue;
        };
        if is_isolated_icon_noise(words) {
            continue;
        }
        if let Some(prob) = item.get("probability") {
            let weight = words.trim().chars().count().max(1) as f64;
            if let Some(avg) = prob.get("average").and_then(|x| x.as_f64()) {
                prob_sum += avg * weight;
                prob_weight += weight;
            }
            if let Some(m) = prob.get("min").and_then(|x| x.as_f64()) {
                min_prob = Some(match min_prob {
                    Some(cur) => cur.min(m),
                    None => m,
                });
            }
        }
        if let Some(loc) = item.get("location") {
            if let (Some(left), Some(top), Some(width), Some(height)) = (
                loc.get("left").and_then(|x| x.as_f64()),
                loc.get("top").and_then(|x| x.as_f64()),
                loc.get("width").and_then(|x| x.as_f64()),
                loc.get("height").and_then(|x| x.as_f64()),
            ) {
                has_location = true;
                boxes.push(WordBox {
                    text: words.to_string(),
                    left,
                    top,
                    width,
                    height: height.max(1.0),
                });
                continue;
            }
        }
        plain.push(words.to_string());
    }

    let avg_prob = (prob_weight > 0.0).then_some(prob_sum / prob_weight);

    if !has_location {
        return (plain.join("\n"), avg_prob, min_prob);
    }

    // 按垂直中心排序后聚类到同一视觉行
    boxes.sort_by(|a, b| a.center_y().total_cmp(&b.center_y()));
    let mut rows: Vec<(f64, f64, f64, f64, Vec<WordBox>)> = Vec::new();
    for b in boxes {
        let cy = b.center_y();
        let matched = rows.last_mut().is_some_and(|(row_cy, row_h, row_top, row_bot, _)| {
            let max_h = (*row_h).max(b.height);
            let min_h = (*row_h).min(b.height);
            let overlap = (*row_bot).min(b.top + b.height) - (*row_top).max(b.top);
            (cy - *row_cy).abs() <= max_h * 0.55 || overlap >= min_h * 0.35
        });
        if matched {
            if let Some((row_cy, row_h, row_top, row_bot, list)) = rows.last_mut() {
                let n = list.len() as f64;
                *row_cy = (*row_cy * n + cy) / (n + 1.0);
                *row_h = (*row_h * n + b.height) / (n + 1.0);
                *row_top = (*row_top).min(b.top);
                *row_bot = (*row_bot).max(b.top + b.height);
                list.push(b);
            }
        } else {
            let top = b.top;
            let bot = b.top + b.height;
            let h = b.height;
            rows.push((cy, h, top, bot, vec![b]));
        }
    }

    let mut out_lines: Vec<String> = Vec::with_capacity(rows.len());
    for (_, _, _, _, mut list) in rows {
        list.sort_by(|a, b| a.left.total_cmp(&b.left));
        let mut line = String::new();
        let mut prev_right = 0.0f64;
        let mut prev_h = 0.0f64;
        for b in list {
            let piece = b.text.trim();
            if piece.is_empty() {
                continue;
            }
            if !line.is_empty() {
                let gap = b.left - prev_right;
                let last = line.chars().last().unwrap_or(' ');
                let first = piece.chars().next().unwrap_or(' ');
                let no_space_before = matches!(
                    first,
                    '、' | '，' | '。' | '：' | '；' | '！' | '？' | '）' | '】' | '」' | '』'
                        | ',' | '.' | ':' | ';' | '!' | '?' | ')' | ']'
                );
                let no_space_after = matches!(last, '（' | '【' | '「' | '『' | '(' | '[' | '/');
                let gap_space = gap > prev_h.max(b.height) * 0.22;
                let word_space = (last.is_ascii_alphanumeric() && first.is_ascii_alphanumeric())
                    || (matches!(last, ':' | '：' | ',' | '，') && first.is_ascii_alphanumeric());
                if !no_space_before && !no_space_after && (gap_space || word_space) {
                    line.push(' ');
                }
            }
            line.push_str(piece);
            prev_right = prev_right.max(b.left + b.width);
            prev_h = b.height;
        }
        if !line.is_empty() {
            out_lines.push(line);
        }
    }
    (out_lines.join("\n"), avg_prob, min_prob)
}

fn display_width(s: &str) -> usize {
    s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

fn starts_with_list_marker(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !is_bullet_char(first) {
        return false;
    }
    let rest = chars.as_str().trim_start_matches([' ', '\t', '\u{3000}']);
    !rest.is_empty() && !(first == '-' && rest.starts_with(|c: char| c.is_ascii_digit() || c == '-'))
}

/// 智能合并被迫换行的行：保留空行分段、句末标点后的换行、列表项边界，以及明显短于行宽的独立行。
fn merge_lines(text: &str) -> String {
    let lines = split_lines_norm(text);
    let max_width = lines
        .iter()
        .map(|l| display_width(l.trim()))
        .max()
        .unwrap_or(0);
    let min_wrap_width = if max_width >= 24 {
        (max_width * 3) / 4
    } else {
        0
    };

    let mut out: Vec<String> = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            out.push(String::new());
            continue;
        }
        let should_join = out
            .last()
            .filter(|prev| !prev.is_empty())
            .map(|prev| {
                let ends_sentence = prev.chars().last().is_some_and(is_sentence_end);
                let prev_wide_enough = display_width(prev) >= min_wrap_width;
                !ends_sentence && prev_wide_enough && !starts_with_list_marker(trimmed)
            })
            .unwrap_or(false);
        if should_join {
            if let Some(prev) = out.last_mut() {
                push_joined(prev, trimmed);
            }
        } else {
            out.push(trimmed.to_string());
        }
    }
    out.join("\n")
}

/// 合并并压缩所有换行符，将全部非空内容合为一个段落。
fn merge_all(text: &str) -> String {
    let mut out = String::new();
    for line in split_lines_norm(text) {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            push_joined(&mut out, trimmed);
        }
    }
    out
}

fn is_bullet_char(c: char) -> bool {
    matches!(
        c,
        '·' | '•' | '∙' | '●' | '○' | '▪' | '▫' | '◆' | '◇' | '‣' | '▸' | '►' | '–' | '—' | '-' | '*'
    )
}

/// 删除行首列表符号（点号、圆点、`-`、`*` 等及其后紧跟的空白），跳过负数与纯分隔线。
fn strip_list_markers(text: &str) -> String {
    split_lines_norm(text)
        .into_iter()
        .map(|line| {
            let trimmed = line.trim_start();
            let indent = &line[..line.len() - trimmed.len()];
            let mut chars = trimmed.chars();
            let Some(first) = chars.next() else {
                return line;
            };
            if !is_bullet_char(first) {
                return line;
            }
            let rest = chars.as_str().trim_start_matches([' ', '\t', '\u{3000}']);
            if rest.is_empty() {
                return line;
            }
            if first == '-' && rest.starts_with(|c: char| c.is_ascii_digit() || c == '-') {
                return line;
            }
            format!("{indent}{rest}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 多个连续空行压缩为单个空行，去除首尾空行。
fn merge_blank_lines(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut prev_blank = true;
    for line in split_lines_norm(text) {
        if line.trim().is_empty() {
            if !prev_blank {
                out.push(String::new());
                prev_blank = true;
            }
        } else {
            out.push(line);
            prev_blank = false;
        }
    }
    while out.last().is_some_and(|s| s.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

/// 删除所有空行。
fn remove_blank_lines(text: &str) -> String {
    split_lines_norm(text)
        .into_iter()
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// 去除每行首尾空白，并将行内连续空格/Tab 合并为单个空格。
fn trim_lines(text: &str) -> String {
    split_lines_norm(text)
        .into_iter()
        .map(|l| {
            let trimmed = l.trim();
            let mut s = String::with_capacity(trimmed.len());
            let mut in_sp = false;
            for c in trimmed.chars() {
                if c == ' ' || c == '\t' {
                    if !in_sp {
                        s.push(' ');
                        in_sp = true;
                    }
                } else {
                    s.push(c);
                    in_sp = false;
                }
            }
            s
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 中文/全角标点转英文半角标点。
fn to_half_width_punct(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '，' | '、' => out.push(','),
            '。' => out.push('.'),
            '！' => out.push('!'),
            '？' => out.push('?'),
            '；' => out.push(';'),
            '：' => out.push(':'),
            '（' => out.push('('),
            '）' => out.push(')'),
            '【' | '「' | '『' => out.push('['),
            '】' | '」' | '』' => out.push(']'),
            '“' | '”' => out.push('"'),
            '‘' | '’' => out.push('\''),
            '《' => out.push('<'),
            '》' => out.push('>'),
            '　' => out.push(' '),
            '\u{FF01}'..='\u{FF5E}' => {
                if let Some(ch) = char::from_u32(c as u32 - 0xFEE0) {
                    out.push(ch);
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// 英文半角标点转中文全角标点（保留小数点与时间冒号）。
fn to_full_width_punct(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() * 2);
    let mut dquote_open = true;
    let mut squote_open = true;
    for (i, &c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).map(|j| chars[j]);
        let next = chars.get(i + 1).copied();
        let between_digits = prev.is_some_and(|p| p.is_ascii_digit())
            && next.is_some_and(|n| n.is_ascii_digit());
        match c {
            ',' if !between_digits => out.push('，'),
            '.' if !between_digits => out.push('。'),
            '!' => out.push('！'),
            '?' => out.push('？'),
            ';' => out.push('；'),
            ':' if !between_digits => out.push('：'),
            '(' => out.push('（'),
            ')' => out.push('）'),
            '[' => out.push('【'),
            ']' => out.push('】'),
            '"' => {
                out.push(if dquote_open { '“' } else { '”' });
                dquote_open = !dquote_open;
            }
            '\'' => {
                out.push(if squote_open { '‘' } else { '’' });
                squote_open = !squote_open;
            }
            _ => out.push(c),
        }
    }
    out
}

/// 统计总字符数（不含 `\r`）与非空白字符数。
fn char_counts(text: &str) -> (usize, usize) {
    let mut total = 0usize;
    let mut non_ws = 0usize;
    for c in text.chars() {
        if c == '\r' {
            continue;
        }
        total += 1;
        if !c.is_whitespace() {
            non_ws += 1;
        }
    }
    (total, non_ws)
}
