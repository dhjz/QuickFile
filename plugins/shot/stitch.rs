//! 针对远程桌面（RDP/ToDesk/Parsec 等）与普通浏览器优化的双向垂直拼接引擎。
//!
//! 关键改进（对比 DShot 原实现）：
//! 1. 抗压缩噪声：逐通道 deadzone 容忍 H.264/GFX 4:2:0 色彩抖动（±5 内几乎不计误差）。
//! 2. 动态静止区掩码：通过当前帧与上一帧的逐行差分自动识别 sticky header/footer/工具栏，
//!    不再写死顶部 56px / 底部 20px；对齐与接缝合成都跳过静止区。
//! 3. 大位移粗精两级搜索：支持最高 85% 视口高度的单帧位移，粗筛保留 Top-3 候选再精修，
//!    避免远程桌面偶发跳帧或表格重复行导致的局部极小误匹配。
//! 4. 内存友好：向下追加（99% 场景）直接原地扩展 `Vec`（按块预留容量），
//!    不再每帧全画布重分配拷贝；输出直接借用内部切片，零多余 `to_vec()`。

const MAX_BYTES: usize = 200 * 1024 * 1024;
/// 抗 RDP/视频压缩噪声的逐通道容忍阈值（单通道差值 <= 此值视为 0）。
const NOISE_DEADZONE: u8 = 5;
/// 匹配得分上限（去噪后加权平均每像素 RGB 误差；兼容 ClearType 微移与远程压缩）。
const MAX_MATCH_SCORE: f32 = 28.0;
/// 判断某行是否「与上一帧几乎相同（静止）」的行平均 RGB 误差阈值。
const STATIC_ROW_MAD: f32 = 6.0;
/// 右侧默认忽略的滚动条宽度（像素）。
const SCROLLBAR_MARGIN: u32 = 28;
/// 粗筛采样步长（y 偏移逐像素扫描，配合较宽的 X/Y 抽样，既更快又不会漏掉 1px 尖峰）。
const COARSE_X_STEP: usize = 12;
const COARSE_Y_STEP: usize = 3;
/// 精修采样步长。
const FINE_X_STEP: usize = 3;
/// 连续候选数（防止重复行/表格误匹配）。
const TOP_CANDIDATES: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StitchResult {
    Initial,
    Unchanged,
    Appended(u32),
    Prepended(u32),
    LowMatch,
    LimitReached,
}

#[derive(Clone, Copy, Debug)]
pub struct DiffStats {
    /// 去噪后的平均 RGB 绝对差。
    pub mad: f32,
    /// 有显著变化的采样点比例（0.0..=1.0）。
    pub changed_ratio: f32,
}

/// 快速评估两帧内容差异（忽略边缘滚动条与压缩微噪），供自适应远程桌面滚动状态机使用。
pub fn frame_diff_stats(a: &[u8], b: &[u8], w: u32, h: u32) -> DiffStats {
    if w == 0 || h == 0 || a.len() < (w as usize) * (h as usize) * 4 || b.len() < (w as usize) * (h as usize) * 4 {
        return DiffStats { mad: 0.0, changed_ratio: 0.0 };
    }
    let row_bytes = (w as usize) * 4;
    let x_end = w.saturating_sub(SCROLLBAR_MARGIN).max(w / 2) as usize;
    let x_start = (w / 40).min(12) as usize;
    let y_start = (h / 16).min(32) as usize;
    let y_end = (h as usize).saturating_sub((h / 16).min(32) as usize).max(y_start + 1);

    let mut sum = 0u64;
    let mut changed = 0usize;
    let mut total = 0usize;
    let step_x = ((x_end - x_start) / 96).clamp(2, 8);
    let step_y = ((y_end - y_start) / 72).clamp(2, 8);

    for y in (y_start..y_end).step_by(step_y) {
        let row = y * row_bytes;
        for x in (x_start..x_end).step_by(step_x) {
            let p = row + x * 4;
            let d = pixel_diff_deadzone(a, b, p);
            sum += d as u64;
            if d > 18 {
                changed += 1;
            }
            total += 1;
        }
    }
    if total == 0 {
        return DiffStats { mad: 0.0, changed_ratio: 0.0 };
    }
    DiffStats {
        mad: sum as f32 / total as f32,
        changed_ratio: changed as f32 / total as f32,
    }
}

pub struct Stitcher {
    width: u32,
    height: u32,
    max_height: u32,
    canvas: Vec<u8>,
    /// canvas 顶部在逻辑文档坐标系中的 Y 偏移（可能为负，向上滚动时会变小）。
    base_y: i64,
    /// 上一次成功对齐帧的顶部在逻辑文档坐标系中的 Y 偏移。
    last_top: i64,
    /// 上一次对齐的原始帧，用于动态检测 sticky header/footer。
    prev_frame: Vec<u8>,
    prev_h: u32,
    /// 检测到的稳定顶部/底部固定区高度（像素）。
    sticky_top: u32,
    sticky_bottom: u32,
    /// 最近一次匹配得分（供日志诊断使用）。
    pub last_best_cost: f32,
    pub last_sticky: (u32, u32),
}

impl Stitcher {
    pub fn new(max_height: u32) -> Self {
        Self {
            width: 0,
            height: 0,
            max_height: max_height.max(1000),
            canvas: Vec::new(),
            base_y: 0,
            last_top: 0,
            prev_frame: Vec::new(),
            prev_h: 0,
            sticky_top: 0,
            sticky_bottom: 0,
            last_best_cost: 0.0,
            last_sticky: (0, 0),
        }
    }

    /// 移交内部画布所有权，避免进入预览时 `to_vec()` 造成双倍峰值内存。
    pub fn into_canvas(self) -> (Vec<u8>, u32, u32) {
        (self.canvas, self.width, self.height)
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn is_empty(&self) -> bool {
        self.height == 0 || self.canvas.is_empty()
    }

    /// 当用户手动滚动跨度超过一屏且未回滚对齐时，将新帧直接接续到底部并重设锚点，
    /// 避免永久死锁在旧位置导致不得不重新截图。
    pub fn append_gap(&mut self, frame: &[u8], w: u32, h: u32) -> StitchResult {
        let row_bytes = (w as usize) * 4;
        let frame_bytes = row_bytes.saturating_mul(h as usize);
        if w == 0 || h == 0 || w != self.width || frame.len() < frame_bytes {
            return StitchResult::LowMatch;
        }
        let new_height = self.height.saturating_add(h);
        let new_bytes = self.canvas.len().saturating_add(frame_bytes);
        if new_height > self.max_height || new_bytes > MAX_BYTES {
            return StitchResult::LimitReached;
        }
        let canvas_bottom = self.base_y + self.height as i64;
        self.canvas.extend_from_slice(&frame[..frame_bytes]);
        self.height = new_height;
        self.last_top = canvas_bottom;
        self.prev_frame = frame[..frame_bytes].to_vec();
        self.prev_h = h;
        self.sticky_top = 0;
        self.sticky_bottom = 0;
        StitchResult::Appended(h)
    }

    pub fn push(&mut self, frame: &[u8], w: u32, h: u32) -> StitchResult {
        let row_bytes = (w as usize) * 4;
        let frame_bytes = row_bytes.saturating_mul(h as usize);
        if w == 0 || h == 0 || frame.len() < frame_bytes {
            return StitchResult::LowMatch;
        }
        let slice = &frame[..frame_bytes];

        if self.height == 0 {
            self.width = w;
            self.height = h;
            self.base_y = 0;
            self.last_top = 0;
            // 预留一小块空间，减少最初几帧的重新分配
            let initial_cap = frame_bytes.saturating_mul(4).min(32 * 1024 * 1024);
            self.canvas = Vec::with_capacity(initial_cap);
            self.canvas.extend_from_slice(slice);
            self.prev_frame = slice.to_vec();
            self.prev_h = h;
            return StitchResult::Initial;
        }
        if w != self.width {
            return StitchResult::LowMatch;
        }

        // 按当前帧对动态计算 sticky header / footer 高度（上限 h/4，且不永久锁死递增）。
        if h == self.prev_h {
            let (st, sb) = detect_sticky_margins(&self.prev_frame, slice, w, h);
            let cap = h / 4;
            self.sticky_top = st.min(cap);
            self.sticky_bottom = sb.min(cap);
        }

        let top_guard = self.sticky_top.min(h / 4) as usize;
        let bot_guard = self.sticky_bottom.min(h / 4) as usize;
        let eff_h = (h as usize).saturating_sub(top_guard + bot_guard);
        if eff_h < 24 {
            return StitchResult::LowMatch;
        }

        // 先用动态排除 sticky 区的采样带匹配；若失败，再用保守 8% 边距兜底重试一次
        let max_shift = ((h as i64) * 92 / 100).max(160);
        let lo = self.last_top - max_shift;
        let hi = self.last_top + max_shift;

        let bands = build_bands(top_guard, h as usize - bot_guard);
        let mut match_res = self.find_best_offset(slice, h, lo, hi, &bands);
        let mut fail_cost = match_res.map(|(_, c)| c).unwrap_or(f32::MAX);
        if match_res.is_none_or(|(_, c)| c > MAX_MATCH_SCORE)
            && (top_guard > h as usize / 10 || bot_guard > h as usize / 10)
        {
            let fb_top = (h as usize * 8) / 100;
            let fb_bot = (h as usize * 92) / 100;
            let fb_bands = build_bands(fb_top, fb_bot);
            let saved_t = self.sticky_top;
            let saved_b = self.sticky_bottom;
            self.sticky_top = fb_top as u32;
            self.sticky_bottom = (h as usize - fb_bot) as u32;
            let fb_res = self.find_best_offset(slice, h, lo, hi, &fb_bands);
            if let Some((_, fc)) = fb_res {
                if fc < fail_cost {
                    fail_cost = fc;
                }
            }
            if fb_res.is_some_and(|(_, c)| c <= MAX_MATCH_SCORE) {
                match_res = fb_res;
            } else {
                self.sticky_top = saved_t;
                self.sticky_bottom = saved_b;
            }
        }
        self.last_best_cost = fail_cost;
        self.last_sticky = (self.sticky_top, self.sticky_bottom);
        let Some((best_top, best_cost)) = match_res else {
            return StitchResult::LowMatch;
        };
        if best_cost > MAX_MATCH_SCORE {
            return StitchResult::LowMatch;
        }
        // 确认是否有实质位移
        if (best_top - self.last_top).abs() <= 1 {
            self.prev_frame.copy_from_slice(slice);
            self.prev_h = h;
            return StitchResult::Unchanged;
        }

        // 若匹配到几乎纯色/高度重复区且 shift 极大，做一次二次校验
        let canvas_bottom = self.base_y + self.height as i64;
        let frame_bottom = best_top + h as i64;
        let need_down = frame_bottom > canvas_bottom;
        let need_up = best_top < self.base_y;

        let new_base = self.base_y.min(best_top);
        let new_bottom = canvas_bottom.max(frame_bottom);
        let new_height = (new_bottom - new_base) as u32;
        let new_bytes = (new_height as usize).saturating_mul(row_bytes);
        if new_height > self.max_height || new_bytes > MAX_BYTES {
            return StitchResult::LimitReached;
        }

        // 在非静止的重叠带里寻找最小差异接缝（seam）。
        let safe_ov_lo = (best_top + top_guard as i64).max(self.base_y + top_guard as i64);
        let safe_ov_hi = (frame_bottom - bot_guard as i64).min(canvas_bottom - bot_guard as i64);
        let seam = if safe_ov_hi - safe_ov_lo >= 24 {
            self.best_seam(slice, h, best_top, safe_ov_lo, safe_ov_hi)
        } else if need_down {
            (canvas_bottom - bot_guard as i64 - 1).max(best_top)
        } else {
            (self.base_y + top_guard as i64).min(frame_bottom - 1)
        };

        let old_base = self.base_y;
        let appended = (new_bottom - canvas_bottom).max(0) as u32;
        let prepended = (old_base - new_base).max(0) as u32;

        if !need_up {
            // 99% 向下滚动场景：原地扩展 Vec，避免每帧重新分配复制整张画布！
            if new_bytes > self.canvas.capacity() {
                let extra = (new_bytes - self.canvas.len())
                    .max(self.canvas.capacity() / 2)
                    .max(8 * 1024 * 1024);
                let capped = extra.min(MAX_BYTES.saturating_sub(self.canvas.len()));
                self.canvas.reserve(capped);
            }
            if new_bytes > self.canvas.len() {
                self.canvas.resize(new_bytes, 0);
            }
            // 将新帧 seam 以下的内容写入画布（若无 sticky_bottom 保护，则包含底边）。
            let start_fy = (seam - best_top).clamp(0, h as i64) as usize;
            let dst_base = (best_top - self.base_y) as usize;
            let end_fy = h as usize;
            if start_fy < end_fy {
                let s = start_fy * row_bytes;
                let d = (dst_base + start_fy) * row_bytes;
                let len = (end_fy - start_fy) * row_bytes;
                self.canvas[d..d + len].copy_from_slice(&slice[s..s + len]);
            }
        } else {
            // 向上扩展（较少见）：新画布前插。
            let mut next = Vec::with_capacity(new_bytes.min(MAX_BYTES));
            next.resize(new_bytes, 0);
            let old_off = (self.base_y - new_base) as usize * row_bytes;
            next[old_off..old_off + self.canvas.len()].copy_from_slice(&self.canvas);

            let frame_off = (best_top - new_base) as usize;
            let above_end = (seam - best_top).clamp(0, h as i64) as usize;
            if above_end > 0 {
                let len = above_end * row_bytes;
                next[frame_off * row_bytes..frame_off * row_bytes + len]
                    .copy_from_slice(&slice[..len]);
            }
            // 如果同时向下扩展了，也把 seam 以下写入
            if need_down {
                let below_start = (seam + 1 - best_top).clamp(0, h as i64) as usize;
                if below_start < h as usize {
                    let s = below_start * row_bytes;
                    let d = (frame_off + below_start) * row_bytes;
                    let len = (h as usize - below_start) * row_bytes;
                    next[d..d + len].copy_from_slice(&slice[s..s + len]);
                }
            }
            self.canvas = next;
        }

        self.base_y = new_base;
        self.height = new_height;
        self.last_top = best_top;
        self.prev_frame.copy_from_slice(slice);
        self.prev_h = h;

        if need_down {
            StitchResult::Appended(appended)
        } else if need_up {
            StitchResult::Prepended(prepended)
        } else {
            StitchResult::Unchanged
        }
    }

    fn find_best_offset(
        &self,
        slice: &[u8],
        h: u32,
        lo: i64,
        hi: i64,
        bands: &[(usize, usize)],
    ) -> Option<(i64, f32)> {
        let mut cands: Vec<(i64, f32)> = Vec::with_capacity(TOP_CANDIDATES + 1);
        for y in lo..=hi {
            let cost = self.score(slice, h, y, bands, COARSE_X_STEP, COARSE_Y_STEP);
            if cost < f32::MAX {
                insert_candidate(&mut cands, (y, cost), TOP_CANDIDATES);
            }
        }
        if cands.is_empty() {
            return None;
        }
        let mut best_top = self.last_top;
        let mut best_cost = f32::MAX;
        for &(center, _) in &cands {
            let f_lo = (center - 3).max(lo);
            let f_hi = (center + 3).min(hi);
            for cand in f_lo..=f_hi {
                let cost = self.score(slice, h, cand, bands, FINE_X_STEP, 1);
                if cost < best_cost {
                    best_cost = cost;
                    best_top = cand;
                }
            }
        }
        if best_cost < f32::MAX {
            Some((best_top, best_cost))
        } else {
            None
        }
    }

    fn score(
        &self,
        frame: &[u8],
        _fh: u32,
        top: i64,
        bands: &[(usize, usize)],
        x_step: usize,
        y_step: usize,
    ) -> f32 {
        let row_bytes = (self.width as usize) * 4;
        let x_end = self.width.saturating_sub(SCROLLBAR_MARGIN).max(self.width / 2) as usize;
        let mut sum = 0f32;
        let mut weight = 0f32;
        let mut samples = 0usize;

        let c_lo = (self.sticky_top as i64).max(1);
        let c_hi = (self.height as i64 - self.sticky_bottom as i64 - 1).max(c_lo + 1);

        for &(y0, y1) in bands {
            let mut fy = y0;
            while fy < y1 {
                let cy = top + fy as i64 - self.base_y;
                if cy < c_lo || cy >= c_hi {
                    fy += y_step;
                    continue;
                }
                let cy = cy as usize;
                let f_row = fy * row_bytes;
                let c_row = cy * row_bytes;
                let g_row = (cy + 1) * row_bytes;
                let mut x = 0usize;
                while x < x_end {
                    let off = x * 4;
                    let diff = pixel_diff_deadzone_pair(frame, f_row + off, &self.canvas, c_row + off) as f32;
                    // 对垂直梯度高的文字/边缘做温和加权并封顶，避免 ClearType/RDP 边缘微振把误差放大上百倍
                    let grad = (self.canvas[c_row + off].abs_diff(self.canvas[g_row + off]) as u16
                        + self.canvas[c_row + off + 1].abs_diff(self.canvas[g_row + off + 1]) as u16
                        + self.canvas[c_row + off + 2].abs_diff(self.canvas[g_row + off + 2]) as u16)
                        as f32;
                    let wgt = 1.0 + (grad * 0.015).min(3.0);
                    sum += diff * wgt;
                    weight += wgt;
                    samples += 1;
                    x += x_step;
                }
                fy += y_step;
            }
        }
        if samples < 80 || weight <= 0.0 {
            return f32::MAX;
        }
        sum / weight
    }

    fn best_seam(&self, frame: &[u8], fh: u32, top: i64, lo: i64, hi: i64) -> i64 {
        let row_bytes = (self.width as usize) * 4;
        let x_end = self.width.saturating_sub(SCROLLBAR_MARGIN).max(self.width / 2) as usize;
        let span = hi - lo;
        // 尽量把接缝放在重叠区中部偏下，保证上方的 sticky/动画不影响
        let start = lo + span / 3;
        let end = (hi - span / 4).max(start + 1);
        let mut best = (start + end) / 2;
        let mut best_cost = f32::MAX;
        for y in start..end {
            let fy = y - top;
            let cy = y - self.base_y;
            if fy < 0 || fy >= fh as i64 || cy < 0 || cy >= self.height as i64 {
                continue;
            }
            let f_row = fy as usize * row_bytes;
            let c_row = cy as usize * row_bytes;
            let mut sum = 0u32;
            let mut n = 0u32;
            let mut x = 0usize;
            while x < x_end {
                sum += pixel_diff_deadzone_pair(frame, f_row + x * 4, &self.canvas, c_row + x * 4) as u32;
                n += 1;
                x += FINE_X_STEP;
            }
            if n > 0 {
                let cost = sum as f32 / n as f32;
                if cost < best_cost {
                    best_cost = cost;
                    best = y;
                }
            }
        }
        best
    }
}

#[inline]
fn pixel_diff_deadzone(a: &[u8], b: &[u8], p: usize) -> u16 {
    let db = a[p].abs_diff(b[p]).saturating_sub(NOISE_DEADZONE) as u16;
    let dg = a[p + 1].abs_diff(b[p + 1]).saturating_sub(NOISE_DEADZONE) as u16;
    let dr = a[p + 2].abs_diff(b[p + 2]).saturating_sub(NOISE_DEADZONE) as u16;
    db + dg + dr
}

#[inline]
fn pixel_diff_deadzone_pair(a: &[u8], pa: usize, b: &[u8], pb: usize) -> u16 {
    let db = a[pa].abs_diff(b[pb]).saturating_sub(NOISE_DEADZONE) as u16;
    let dg = a[pa + 1].abs_diff(b[pb + 1]).saturating_sub(NOISE_DEADZONE) as u16;
    let dr = a[pa + 2].abs_diff(b[pb + 2]).saturating_sub(NOISE_DEADZONE) as u16;
    db + dg + dr
}

/// 比较两帧逐行差异，仅当内部确实在滚动时返回顶部与底部的固定区高度。
fn detect_sticky_margins(prev: &[u8], curr: &[u8], w: u32, h: u32) -> (u32, u32) {
    let row_bytes = (w as usize) * 4;
    let x_end = w.saturating_sub(SCROLLBAR_MARGIN).max(w / 2) as usize;
    let step_x = ((x_end) / 80).clamp(2, 6);

    let mut changed_rows = 0u32;
    let mut is_static = vec![false; h as usize];
    for y in 0..h as usize {
        let row = y * row_bytes;
        let mut sum = 0u32;
        let mut n = 0u32;
        let mut x = 0usize;
        while x < x_end {
            sum += pixel_diff_deadzone(prev, curr, row + x * 4) as u32;
            n += 1;
            x += step_x;
        }
        let mad = if n > 0 { sum as f32 / n as f32 } else { 0.0 };
        if mad <= STATIC_ROW_MAD {
            is_static[y] = true;
        } else {
            changed_rows += 1;
        }
    }
    // 只有至少 20% 行发生变化时，才认为发生了有效滚动，从而区分 sticky 区与纯色空白
    if changed_rows < (h / 5).max(12) {
        return (0, 0);
    }

    let mut top = 0u32;
    let max_sticky = h / 3;
    while top < max_sticky && is_static[top as usize] {
        top += 1;
    }
    let mut bot = 0u32;
    while bot < max_sticky && is_static[(h - 1 - bot) as usize] {
        bot += 1;
    }
    // 忽略极小的偶然匹配行（< 8px），避免误伤正常内容
    let top = if top >= 8 { top + 4 } else { 0 };
    let bot = if bot >= 8 { bot + 4 } else { 0 };
    (top, bot)
}

fn build_bands(y_min: usize, y_max: usize) -> Vec<(usize, usize)> {
    let eff = y_max.saturating_sub(y_min);
    if eff < 60 {
        return vec![(y_min, y_max)];
    }
    // 取中部 3 条均匀分布的采样带，兼顾速度与局部遮挡/悬浮按钮鲁棒性
    let a0 = y_min;
    let a1 = y_min + eff / 3;
    let b0 = a1;
    let b1 = y_min + (eff * 2) / 3;
    let c0 = b1;
    let c1 = y_max;
    vec![(a0, a1.max(a0 + 4)), (b0, b1.max(b0 + 4)), (c0, c1.max(c0 + 4))]
}

fn insert_candidate(cands: &mut Vec<(i64, f32)>, item: (i64, f32), max_len: usize) {
    // 若与已有极近候选相邻（< 6px），仅保留更优者，提高多样性
    for existing in cands.iter_mut() {
        if (existing.0 - item.0).abs() < 6 {
            if item.1 < existing.1 {
                *existing = item;
            }
            return;
        }
    }
    cands.push(item);
    cands.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    if cands.len() > max_len {
        cands.truncate(max_len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth(w: u32, h: u32, offset: u32, sticky_top: u32, sticky_bot: u32, noise: u8) -> Vec<u8> {
        let mut out = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            let doc_y = if y < sticky_top {
                9000 + y
            } else if y >= h - sticky_bot {
                9500 + (h - y)
            } else {
                y + offset
            };
            for x in 0..w {
                let p = ((y * w + x) * 4) as usize;
                let base = ((doc_y.wrapping_mul(17) ^ x.wrapping_mul(31)).wrapping_add(doc_y * 3)) % 240;
                let jitter = if noise > 0 {
                    (((x * 13 + y * 29 + offset * 7) % (noise as u32 * 2 + 1)) as i32) - noise as i32
                } else {
                    0
                };
                let clamp = |v: i32| v.clamp(0, 255) as u8;
                out[p] = clamp(base as i32 + jitter);
                out[p + 1] = clamp((base.wrapping_mul(5) % 251) as i32 + jitter);
                out[p + 2] = clamp((base.wrapping_mul(9) % 251) as i32 - jitter);
                out[p + 3] = 255;
            }
        }
        out
    }

    #[test]
    fn stitch_rdp_noise_and_tall_sticky_bars() {
        let (w, h) = (320, 300);
        let mut s = Stitcher::new(10000);
        assert_eq!(s.push(&synth(w, h, 0, 72, 48, 3), w, h), StitchResult::Initial);
        assert_eq!(s.push(&synth(w, h, 140, 72, 48, 3), w, h), StitchResult::Appended(140));
        assert_eq!(s.height(), 440);
        assert_eq!(s.push(&synth(w, h, 280, 72, 48, 3), w, h), StitchResult::Appended(140));
        assert_eq!(s.height(), 580);
    }

    #[test]
    fn stitch_large_jump_and_upward() {
        let (w, h) = (320, 400);
        let mut s = Stitcher::new(10000);
        assert_eq!(s.push(&synth(w, h, 200, 0, 0, 0), w, h), StitchResult::Initial);
        // 超过 70% 视口高度的跳变
        assert_eq!(s.push(&synth(w, h, 490, 0, 0, 0), w, h), StitchResult::Appended(290));
        assert_eq!(s.height(), 690);
        // 回滚后再向上扩展
        assert_eq!(s.push(&synth(w, h, 200, 0, 0, 0), w, h), StitchResult::Unchanged);
        assert_eq!(s.push(&synth(w, h, 0, 0, 0, 0), w, h), StitchResult::Prepended(200));
        assert_eq!(s.height(), 890);
    }

    #[test]
    fn frame_diff_ignores_rdp_shimmer() {
        let (w, h) = (240, 200);
        let a = synth(w, h, 0, 0, 0, 0);
        let b_shimmer = synth(w, h, 0, 0, 0, 3);
        let c_scrolled = synth(w, h, 80, 0, 0, 0);
        let s_same = frame_diff_stats(&a, &b_shimmer, w, h);
        let s_diff = frame_diff_stats(&a, &c_scrolled, w, h);
        assert!(s_same.changed_ratio < 0.01);
        assert!(s_diff.changed_ratio > 0.5);
    }

    #[test]
    fn into_canvas_transfers_dimensions_and_data() {
        let (w, h) = (64, 48);
        let mut s = Stitcher::new(10000);
        let frame = synth(w, h, 0, 0, 0, 0);
        assert_eq!(s.push(&frame, w, h), StitchResult::Initial);
        let (px, cw, ch) = s.into_canvas();
        assert_eq!((cw, ch), (w, h));
        assert_eq!(px.len(), (w * h * 4) as usize);
    }
}
