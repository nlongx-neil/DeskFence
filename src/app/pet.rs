//! 桌面宠物：独立透明置顶窗口、单图动效、拖动记忆、点击提示与到期气泡。
//!
//! 宠物窗口与叠加层完全解耦：它是独立视口（标题不同），不参与叠加层的看门狗，
//! 因此可以置顶在普通窗口之上；位置始终夹在工作区内，不会压住任务栏。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use egui::{Color32, ColorImage, Pos2, Rect, TextureHandle, Vec2};

use crate::config::{PetAnimMode, PetConfig};
use crate::platform::pet as native;
use crate::platform::PxRect;
use crate::ui::theme;

/// 宠物窗口四周留白（逻辑点）：容纳呼吸/摆动的位移，避免贴边被裁。
const PAD_PT: f32 = 10.0;
/// 拖动判定阈值（物理像素）：小于它算点击。
const DRAG_THRESHOLD_PX: f32 = 4.0;
/// 呼吸周期与幅度。
const BREATH_PERIOD: f32 = 3.2;
const BREATH_AMPLITUDE: f32 = 0.015;
/// 摆动周期与角度（弧度，约 ±1°）。
const SWAY_PERIOD: f32 = 5.0;
const SWAY_RADIANS: f32 = 0.0175;
/// 眨眼：每 3–7 秒一次，一次 220ms（闭合快、睁开稍慢）。
const BLINK_SECS: f32 = 0.22;
/// 点击压扁回弹时长。
const SQUASH_SECS: f32 = 0.18;
/// 点击提示语停留。
const SAY_DWELL: Duration = Duration::from_secs(4);
/// 单条到期气泡停留 8 秒；多条合并 12 秒。
const DUE_DWELL: Duration = Duration::from_secs(8);
const DUE_MERGED_DWELL: Duration = Duration::from_secs(12);
/// 两条合并提示之间的最小间隔（避免退出全屏后连刷）。
const RECAP_COOLDOWN: Duration = Duration::from_secs(5 * 60);
/// 抑制探测节流。
const PROBE_INTERVAL: Duration = Duration::from_millis(500);
/// 安静时长（右键菜单固定 1 小时）。
const MUTE_DURATION: Duration = Duration::from_secs(60 * 60);
/// 纹理最长边：原图过大时先缩小，控制显存与解码耗时。
const TEXTURE_MAX: u32 = 512;
/// 抠图羽化宽度（颜色距离）。
const KEY_FEATHER: u8 = 32;

/// 左/右眼区域（归一化 `[x, y, w, h]`）的列表。
pub(crate) type EyeRects = Vec<[f32; 4]>;

/// 已加载的宠物图像。
struct LoadedPet {
    texture: TextureHandle,
    /// 处理后的像素尺寸。
    w: u32,
    h: u32,
    /// 处理后的宽高比（宽 / 高）。
    aspect: f32,
    /// 眼睛区域；`None` 表示这张图没有可眨眼的位置。
    eye: Option<EyeArt>,
}

/// 眼睛区域的绘制参数（归一化坐标 + 从图里采样的毛色）。
#[derive(Clone)]
pub(crate) struct EyeArt {
    /// 每只眼睛一个眼睑；双眼图通常是两个，侧脸图是一个。
    lids: Vec<EyeLid>,
}

#[derive(Clone)]
struct EyeLid {
    /// 归一化 `[x, y, w, h]`，相对裁边后的纹理。
    rect: [f32; 4],
    /// 睑缘各列毛色（从左到右）。眼睛上方若是白色鼻梁/花纹，会被逐列保留。
    edge: Vec<Color32>,
}

/// 气泡内容。
#[derive(Clone)]
enum BubbleKind {
    /// 点击宠物时的随机提示语。
    Say(String),
    /// 待办到期。
    Due {
        box_id: String,
        items: Vec<DueLine>,
        /// 合并的提醒总数（可能大于 `items.len()`）。
        total: usize,
    },
    /// 抑制/静默结束后的一次性汇总。
    Recap {
        count: usize,
        box_id: Option<String>,
    },
}

#[derive(Clone)]
struct DueLine {
    box_id: String,
    todo_id: String,
    text: String,
}

struct Bubble {
    kind: BubbleKind,
    until: Instant,
}

/// 气泡视口的共享状态：延迟视口在自己的回调里绘制，不能借用 `DeskApp`，
/// 因此绘制所需的数据与按钮输出都放在这里。
struct BubblePaint {
    kind: BubbleKind,
    pal: theme::Palette,
    border: Color32,
    /// 输出：指针是否悬停在气泡上（用于顺延停留时间）。
    hovered: bool,
    /// 输出：关闭气泡 / 安静 1 小时 / 稍后提醒 / 打开待办盒子。
    dismiss: bool,
    mute: bool,
    snooze: Vec<DueLine>,
    view_box: Option<String>,
}

struct DragState {
    start_cursor: (i32, i32),
    win_pos: (f32, f32),
    moved: bool,
}

/// 宠物运行时状态（跨帧保存；与配置分离，避免每帧写盘）。
#[derive(Default)]
pub(super) struct PetRuntime {
    loaded: Option<LoadedPet>,
    /// 已加载图片的签名（路径 + mtime + 影响像素的处理参数）。
    load_sig: Option<String>,
    /// 加载失败的签名：同一份坏图只记一次日志。
    load_failed: Option<String>,
    /// 最近一次绘制时的窗口物理尺寸。
    window_px: Vec2,
    /// 窗口左上角（物理像素）。
    pos: Option<(f32, f32)>,
    /// 宠物视口的实际缩放（points → px）。
    pp: f32,
    /// 只在首次绘制/换图后记录一次尺寸日志。
    logged_metrics: bool,
    anim_start: Option<Instant>,
    drag: Option<DragState>,
    bubble: Option<Bubble>,
    menu_open: bool,
    menu_lbtn_prev: bool,
    last_line: Option<usize>,
    squash_at: Option<Instant>,
    /// 安静截止时刻。
    muted_until: Option<Instant>,
    /// 抑制期间积压的提醒数与首个盒子。
    deferred: usize,
    deferred_box: Option<String>,
    last_recap: Option<Instant>,
    /// 抑制探测节流。
    last_probe: Option<Instant>,
    suppressed: bool,
    /// 抑制开始/结束只在变化时记日志。
    suppress_logged: bool,
}

impl PetRuntime {
    pub(super) fn available(&self) -> bool {
        self.loaded.is_some()
    }

    pub(super) fn window_exists(&self) -> bool {
        native::pet_hwnd().is_some()
    }

    pub(super) fn muted(&self, now: Instant) -> bool {
        self.muted_until.is_some_and(|until| now < until)
    }

    /// 配置里的图片/抠图参数变化后强制重新解码。
    pub(super) fn reset_load(&mut self) {
        self.loaded = None;
        self.load_sig = None;
        self.load_failed = None;
        self.window_px = Vec2::ZERO;
        self.logged_metrics = false;
    }

    /// 清除拖动记录，下次回到默认位置。
    pub(super) fn reset_position(&mut self) {
        self.pos = None;
        self.drag = None;
    }

    /// 把 (盒 id, 待办 id, 文本) 转成气泡项并入队。
    pub(super) fn push_due_items(&mut self, items: &[(String, String, String)], now: Instant) {
        let due: Vec<DueLine> = items
            .iter()
            .map(|(box_id, todo_id, text)| DueLine {
                box_id: box_id.clone(),
                todo_id: todo_id.clone(),
                text: text.clone(),
            })
            .collect();
        self.push_due(due, items.len(), now);
    }

    fn hide(&mut self) {
        self.bubble = None;
        self.menu_open = false;
        self.drag = None;
        self.deferred = 0;
        self.deferred_box = None;
    }

    /// 按配置签名加载图片；路径/抠图参数不变时是空操作。
    fn ensure_loaded(&mut self, ctx: &egui::Context, cfg: &PetConfig) {
        let Some(path) = source_image(cfg) else {
            self.loaded = None;
            self.load_sig = None;
            return;
        };
        let sig = image_signature(&path, cfg);
        if self.load_sig.as_deref() == Some(sig.as_str()) {
            return;
        }
        if self.load_failed.as_deref() == Some(sig.as_str()) {
            return;
        }
        match load_pet_image(ctx, &path, cfg) {
            Ok(loaded) => {
                log::info!(
                    "桌面宠物图片已加载：{}（{}x{}，可眨眼={}）",
                    path.display(),
                    loaded.w,
                    loaded.h,
                    loaded.eye.is_some()
                );
                self.loaded = Some(loaded);
                self.load_sig = Some(sig);
                self.load_failed = None;
                self.window_px = Vec2::ZERO;
                self.logged_metrics = false;
            }
            Err(e) => {
                log::warn!("桌面宠物图片加载失败（{}）：{e}", path.display());
                self.loaded = None;
                self.load_sig = Some(sig.clone());
                self.load_failed = Some(sig);
            }
        }
    }

    /// 首次摆放：配置里有拖动记录就沿用，否则落在主屏右下角。
    fn ensure_pos(
        &mut self,
        cfg: &PetConfig,
        size: Vec2,
        areas: &[PxRect],
        primary: PxRect,
    ) -> (f32, f32) {
        let raw = match (cfg.x, cfg.y) {
            (Some(x), Some(y)) => (x, y),
            _ => self.pos.unwrap_or_else(|| {
                (
                    primary.right() as f32 - size.x - 48.0,
                    primary.bottom() as f32 - size.y - 48.0,
                )
            }),
        };
        let clamped = clamp_to_areas(raw, size, areas, primary);
        self.pos = Some(clamped);
        clamped
    }

    /// 点击：随机换一条提示语，不连续重复。
    fn on_click(&mut self, lines: &[String], now: Instant) {
        if matches!(
            self.bubble.as_ref().map(|b| &b.kind),
            Some(BubbleKind::Due { .. })
        ) {
            // 到期提醒优先，点击不把它顶掉。
            return;
        }
        self.squash_at = Some(now);
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as usize)
            .unwrap_or(0);
        let Some(idx) = next_line(lines.len(), self.last_line, seed) else {
            return;
        };
        if let Some(line) = lines.get(idx) {
            let text = line.trim();
            if text.is_empty() {
                return;
            }
            self.last_line = Some(idx);
            self.bubble = Some(Bubble {
                kind: BubbleKind::Say(text.to_string()),
                until: now + SAY_DWELL,
            });
        }
    }

    /// 到期提醒并入当前气泡；已有到期气泡时合并计数。
    fn push_due(&mut self, items: Vec<DueLine>, total: usize, now: Instant) {
        if let Some(Bubble {
            kind:
                BubbleKind::Due {
                    box_id,
                    items: cur,
                    total: cur_total,
                },
            until,
        }) = self.bubble.as_mut()
        {
            let add = items.len();
            for item in items {
                if cur.len() < 3 {
                    cur.push(item);
                }
            }
            let _ = box_id;
            *cur_total = (*cur_total + add).max(total);
            *until = now + DUE_MERGED_DWELL;
            return;
        }
        let box_id = items
            .iter()
            .find_map(|i| (!i.box_id.is_empty()).then(|| i.box_id.clone()))
            .unwrap_or_default();
        let dwell = if total > 1 {
            DUE_MERGED_DWELL
        } else {
            DUE_DWELL
        };
        self.bubble = Some(Bubble {
            kind: BubbleKind::Due {
                box_id,
                items,
                total,
            },
            until: now + dwell,
        });
    }

    /// 抑制期间排队；恢复后由 [`Self::maybe_recap`] 合并提示一次。
    pub(super) fn defer(&mut self, count: usize, box_id: String) {
        self.deferred += count;
        if self.deferred_box.is_none() {
            self.deferred_box = Some(box_id);
        }
    }

    /// 抑制结束后补一条合并提示（5 分钟冷却）。
    fn maybe_recap(&mut self, now: Instant) {
        if self.deferred == 0 || self.suppressed {
            return;
        }
        let count = std::mem::take(&mut self.deferred);
        let box_id = self.deferred_box.take();
        if !recap_allowed(self.last_recap, now) {
            log::info!("宠物恢复：积压 {count} 项，距上次合并不足 5 分钟，本次不补提示");
            return;
        }
        log::info!("宠物恢复：合并提示期间 {count} 项提醒");
        self.last_recap = Some(now);
        self.bubble = Some(Bubble {
            kind: BubbleKind::Recap { count, box_id },
            until: now + DUE_MERGED_DWELL,
        });
    }

    /// 抑制探测（500ms 节流）；返回当前是否被抑制。
    fn probe_suppression(&mut self, now: Instant) -> bool {
        if self
            .last_probe
            .is_none_or(|last| now.duration_since(last) >= PROBE_INTERVAL)
        {
            self.last_probe = Some(now);
            let hit = native::suppression();
            self.suppressed = hit.is_some();
            match (&hit, self.suppress_logged) {
                (Some(s), false) => {
                    log::info!("宠物提示被抑制：{}", s.describe());
                    self.suppress_logged = true;
                }
                (None, true) => {
                    log::info!("宠物提示抑制解除");
                    self.suppress_logged = false;
                }
                _ => {}
            }
        }
        self.suppressed
    }
}

/// 当前动效来源对应的单图路径（P0 只实现单图；序列帧在 P1 接入）。
fn source_image(cfg: &PetConfig) -> Option<PathBuf> {
    if cfg.anim == PetAnimMode::Frames || cfg.anim == PetAnimMode::Sheet {
        return None;
    }
    let text = cfg.image.trim();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

/// 像素处理签名（路径 + mtime + 抠图参数），供设置页预览缓存复用。
pub(crate) fn pixel_signature(path: &Path, cfg: &PetConfig) -> String {
    let meta = std::fs::metadata(path).ok();
    let mtime = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let len = meta.map(|m| m.len()).unwrap_or(0);
    format!(
        "{}|{mtime}|{len}|{}|{}",
        path.display(),
        cfg.remove_bg,
        cfg.bg_tolerance
    )
}

fn image_signature(path: &Path, cfg: &PetConfig) -> String {
    format!(
        "{}|{:?}|{}",
        pixel_signature(path, cfg),
        cfg.eye_rect,
        cfg.blink_auto
    )
}

/// 解码 → 预缩 → 抠背 → 裁边 → 缩到纹理尺寸。
fn process_pixels(path: &Path, cfg: &PetConfig) -> Result<(image::RgbaImage, bool), String> {
    let mut img = image::open(path)
        .map_err(|e| format!("解码失败：{e}"))?
        .to_rgba8();
    // 超大图片先缩到可显示尺寸，再做抠图/裁边，避免 4K 图逐像素扫描拖慢首帧。
    if img.width().max(img.height()) > TEXTURE_MAX * 2 {
        img = fit_for_texture(img, TEXTURE_MAX * 2);
    }
    let keyed = if cfg.remove_bg {
        key_background(&mut img, cfg.bg_tolerance, KEY_FEATHER)
    } else {
        false
    };
    let cropped = crop_alpha(&img).ok_or_else(|| "图片全透明（抠图后没有可见像素）".to_string())?;
    Ok((fit_for_texture(cropped, TEXTURE_MAX), keyed))
}

fn load_pet_image(ctx: &egui::Context, path: &Path, cfg: &PetConfig) -> Result<LoadedPet, String> {
    let started = Instant::now();
    let (fitted, keyed) = process_pixels(path, cfg)?;
    let auto = detect_eye_band(&fitted);
    let eye = resolve_eye(&fitted, cfg, auto.clone());
    let (w, h) = fitted.dimensions();
    let color = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], fitted.as_raw());
    let texture = ctx.load_texture("deskkeeper-pet", color, egui::TextureOptions::LINEAR);
    let auto_text = auto
        .as_ref()
        .map(|v| {
            v.iter()
                .map(|r| fmt_rect(*r))
                .collect::<Vec<_>>()
                .join(" / ")
        })
        .unwrap_or_else(|| "无".into());
    match &eye {
        Some(e) => log::info!(
            "宠物眼睛区域：{}（自动={}，手动={:?}，眨眼={}）",
            e.lids
                .iter()
                .map(|l| fmt_rect(l.rect))
                .collect::<Vec<_>>()
                .join(" / "),
            auto_text,
            cfg.eye_rect.map(fmt_rect),
            cfg.blink
        ),
        None => log::info!(
            "宠物眼睛：自动定位失败（自动={}，手动={:?}），本次不眨眼",
            auto_text,
            cfg.eye_rect.map(fmt_rect)
        ),
    }
    log::debug!(
        "宠物图片处理完成：{}x{}，抠背景={keyed}，耗时 {} ms",
        w,
        h,
        started.elapsed().as_millis()
    );
    Ok(LoadedPet {
        texture,
        w,
        h,
        aspect: w as f32 / h.max(1) as f32,
        eye,
    })
}

/// 设置页预览：返回处理后的图片与自动定位出的每只眼睛区域（不建纹理）。
pub(crate) fn settings_preview(
    path: &Path,
    cfg: &PetConfig,
) -> Result<(image::RgbaImage, Option<EyeRects>), String> {
    let (img, _) = process_pixels(path, cfg)?;
    let auto = detect_eye_band(&img);
    Ok((img, auto))
}

fn fmt_rect(r: [f32; 4]) -> String {
    format!(
        "{:.0}%,{:.0}% {:.0}%x{:.0}%",
        r[0] * 100.0,
        r[1] * 100.0,
        r[2] * 100.0,
        r[3] * 100.0
    )
}

/// 手动框选优先；未框选时按 `blink_auto` 决定是否采用自动定位。
fn resolve_eye(img: &image::RgbaImage, cfg: &PetConfig, auto: Option<EyeRects>) -> Option<EyeArt> {
    let manual = cfg.eye_rect.filter(|r| valid_eye_rect(*r));
    let bands = match (manual, cfg.blink_auto) {
        (Some(r), _) => split_eye_band(r),
        (None, true) => auto?,
        (None, false) => return None,
    };
    let lids = bands
        .into_iter()
        .filter(|r| valid_eye_rect(*r))
        .map(|rect| EyeLid {
            rect,
            edge: sample_lid_colors(img, rect, 12),
        })
        .collect::<Vec<_>>();
    if lids.is_empty() {
        return None;
    }
    Some(EyeArt { lids })
}

/// 手动框的是「双眼区域」时，从中点切成左右两个眼睑，避免把鼻梁一起盖上。
fn split_eye_band(band: [f32; 4]) -> Vec<[f32; 4]> {
    if band[2] < 0.06 || band[2] < band[3] * 1.2 {
        return vec![band];
    }
    let half = band[2] * 0.5;
    vec![
        [band[0], band[1], half, band[3]],
        [band[0] + half, band[1], half, band[3]],
    ]
}

pub(crate) fn valid_eye_rect(r: [f32; 4]) -> bool {
    r.iter().all(|v| v.is_finite())
        && r[2] >= 0.01
        && r[3] >= 0.01
        && r[0] >= 0.0
        && r[1] >= 0.0
        && r[0] + r[2] <= 1.001
        && r[1] + r[3] <= 1.001
}

/// 把图片等比缩到最长边不超过 `max_side`。
fn fit_for_texture(img: image::RgbaImage, max_side: u32) -> image::RgbaImage {
    let (w, h) = img.dimensions();
    let longest = w.max(h);
    if longest <= max_side || longest == 0 {
        return img;
    }
    let scale = max_side as f32 / longest as f32;
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Lanczos3)
}

/// 无透明通道时按四角纯色抠背景：从边缘泛洪，只删与边界连通的背景色。
///
/// 用泛洪而不是全图色键，避免把主体内部与被抠颜色相同的区域（白衬衫等）打穿。
/// 返回是否真的删掉了背景。
fn key_background(img: &mut image::RgbaImage, tolerance: u8, feather: u8) -> bool {
    let (w, h) = img.dimensions();
    if w < 3 || h < 3 {
        return false;
    }
    // 已有 alpha 的图尊重原图，不再抠。
    if img.pixels().any(|p| p[3] < 250) {
        return false;
    }
    let corners = [
        *img.get_pixel(0, 0),
        *img.get_pixel(w - 1, 0),
        *img.get_pixel(0, h - 1),
        *img.get_pixel(w - 1, h - 1),
    ];
    // 四个角颜色差异太大 → 不是纯色背景，放弃抠图，避免误删主体。
    let (mut lo, mut hi) = ([255u8; 3], [0u8; 3]);
    for px in &corners {
        for c in 0..3 {
            lo[c] = lo[c].min(px[c]);
            hi[c] = hi[c].max(px[c]);
        }
    }
    if (0..3).any(|c| hi[c].saturating_sub(lo[c]) > 48) {
        log::debug!("宠物图片四角颜色差异过大，跳过背景抠图");
        return false;
    }
    let key = [
        corners.iter().map(|p| p[0] as u32).sum::<u32>() / 4,
        corners.iter().map(|p| p[1] as u32).sum::<u32>() / 4,
        corners.iter().map(|p| p[2] as u32).sum::<u32>() / 4,
    ];
    let key = [key[0] as u8, key[1] as u8, key[2] as u8];

    struct BgFill<'a> {
        img: &'a image::RgbaImage,
        key: [u8; 3],
        tolerance: u8,
        w: u32,
        visited: Vec<bool>,
        queue: VecDeque<(u32, u32)>,
    }

    impl BgFill<'_> {
        fn push(&mut self, x: u32, y: u32) {
            let i = (y * self.w + x) as usize;
            if !self.visited[i]
                && color_distance(self.img.get_pixel(x, y).0, self.key) <= self.tolerance
            {
                self.visited[i] = true;
                self.queue.push_back((x, y));
            }
        }
    }

    let (visited, removed) = {
        let mut fill = BgFill {
            img,
            key,
            tolerance,
            w,
            visited: vec![false; (w * h) as usize],
            queue: VecDeque::new(),
        };
        for x in 0..w {
            fill.push(x, 0);
            fill.push(x, h - 1);
        }
        for y in 0..h {
            fill.push(0, y);
            fill.push(w - 1, y);
        }
        let mut removed = 0usize;
        while let Some((x, y)) = fill.queue.pop_front() {
            removed += 1;
            if x > 0 {
                fill.push(x - 1, y);
            }
            if x + 1 < w {
                fill.push(x + 1, y);
            }
            if y > 0 {
                fill.push(x, y - 1);
            }
            if y + 1 < h {
                fill.push(x, y + 1);
            }
        }
        (fill.visited, removed)
    };
    if removed == 0 {
        return false;
    }
    // 羽化：紧贴背景的半透明边缘按颜色距离渐变，避免锯齿。
    let idx = |x: u32, y: u32| (y * w + x) as usize;
    for y in 0..h {
        for x in 0..w {
            let i = idx(x, y);
            if visited[i] {
                // 透明像素的 RGB 一并清零，避免后续缩放把背景色插值到主体边缘。
                img.get_pixel_mut(x, y).0 = [0, 0, 0, 0];
                continue;
            }
            let touches = (x > 0 && visited[idx(x - 1, y)])
                || (x + 1 < w && visited[idx(x + 1, y)])
                || (y > 0 && visited[idx(x, y - 1)])
                || (y + 1 < h && visited[idx(x, y + 1)]);
            if !touches {
                continue;
            }
            let d = color_distance(img.get_pixel(x, y).0, key);
            if d <= tolerance.saturating_add(feather) {
                let span = feather.max(1) as f32;
                let alpha = ((d.saturating_sub(tolerance)) as f32 / span).clamp(0.0, 1.0);
                let px = img.get_pixel_mut(x, y);
                px.0[3] = (alpha * 255.0) as u8;
                // 去绿色溢出：主体边缘常混入背景绿，压掉 G 通道的高光可消除绿边。
                if px.0[1] > px.0[0] && px.0[1] > px.0[2] {
                    let cap = px.0[0].max(px.0[2]).saturating_add(8);
                    if px.0[1] > cap {
                        px.0[1] = cap;
                    }
                }
            }
        }
    }
    // 背景色会顺着 JPEG 色度扩散到毛发边缘 1–3px，向外再做 3 环去绿。
    let mut near = visited;
    for _ in 0..3 {
        let mut ring = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let i = idx(x, y);
                if near[i] {
                    continue;
                }
                let adjacent = (x > 0 && near[idx(x - 1, y)])
                    || (x + 1 < w && near[idx(x + 1, y)])
                    || (y > 0 && near[idx(x, y - 1)])
                    || (y + 1 < h && near[idx(x, y + 1)]);
                if !adjacent {
                    continue;
                }
                let px = img.get_pixel_mut(x, y);
                if px.0[1] > px.0[0] && px.0[1] > px.0[2] {
                    let cap = px.0[0].max(px.0[2]).saturating_add(8);
                    if px.0[1] > cap {
                        px.0[1] = cap;
                    }
                }
                ring.push(i);
            }
        }
        if ring.is_empty() {
            break;
        }
        for i in ring {
            near[i] = true;
        }
    }
    true
}

fn color_distance(px: [u8; 4], key: [u8; 3]) -> u8 {
    (0..3).map(|c| px[c].abs_diff(key[c])).max().unwrap_or(0)
}

/// 裁掉四周透明留白；只保留面积最大的不透明连通块的外接矩形。
///
/// 抠图后常会留下零星的 JPEG 噪点/色块，如果按「任意 alpha>8 像素」取边界，
/// 远处的噪点会把画布撑大，宠物在纹理里只占一小块。这里按连通块取最大主体，
/// 既能贴紧宠物，也能把远处噪点裁掉。
fn crop_alpha(img: &image::RgbaImage) -> Option<image::RgbaImage> {
    let (w, h) = img.dimensions();
    let mut visited = vec![false; (w * h) as usize];
    let mut queue = VecDeque::new();
    let mut best: Option<(u64, (u32, u32, u32, u32))> = None;
    for sy in 0..h {
        for sx in 0..w {
            let si = (sy * w + sx) as usize;
            if visited[si] || img.get_pixel(sx, sy).0[3] <= 8 {
                continue;
            }
            visited[si] = true;
            queue.clear();
            queue.push_back((sx, sy));
            let (mut min_x, mut min_y, mut max_x, mut max_y) = (sx, sy, sx, sy);
            let mut count = 0u64;
            while let Some((x, y)) = queue.pop_front() {
                count += 1;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                let mut push = |nx: u32, ny: u32, visited: &mut Vec<bool>| {
                    let i = (ny * w + nx) as usize;
                    if !visited[i] && img.get_pixel(nx, ny).0[3] > 8 {
                        visited[i] = true;
                        queue.push_back((nx, ny));
                    }
                };
                if x > 0 {
                    push(x - 1, y, &mut visited);
                }
                if x + 1 < w {
                    push(x + 1, y, &mut visited);
                }
                if y > 0 {
                    push(x, y - 1, &mut visited);
                }
                if y + 1 < h {
                    push(x, y + 1, &mut visited);
                }
            }
            if best.is_none_or(|(best_count, _)| count > best_count) {
                best = Some((count, (min_x, min_y, max_x, max_y)));
            }
        }
    }
    let (_, (min_x, min_y, max_x, max_y)) = best?;
    Some(
        image::imageops::crop_imm(img, min_x, min_y, max_x - min_x + 1, max_y - min_y + 1)
            .to_image(),
    )
}

fn luma(p: [u8; 4]) -> f64 {
    0.299 * p[0] as f64 + 0.587 * p[1] as f64 + 0.114 * p[2] as f64
}

/// 自动定位眼睛：在图片上半部找成对（或单个）暗色连通块，外扩成眼睛区域。
///
/// 返回归一化 `[x, y, w, h]`（相对裁边后的图片）。找不到成对暗区、或整体是
/// 纯色图标时返回 `None`——这类图没有可用的眼睛位置，不应硬做眨眼。
pub(crate) fn detect_eye_band(img: &image::RgbaImage) -> Option<EyeRects> {
    let (w, h) = img.dimensions();
    if w < 24 || h < 24 {
        return None;
    }
    let upper = ((h as f32 * 0.58) as u32).clamp(1, h);
    let mut lum_sum = 0.0;
    let mut opaque = 0u64;
    for y in 0..upper {
        for x in 0..w {
            let p = img.get_pixel(x, y).0;
            if p[3] < 200 {
                continue;
            }
            lum_sum += luma(p);
            opaque += 1;
        }
    }
    if opaque < 200 {
        return None;
    }
    let mean = lum_sum / opaque as f64;
    // 整张上半部就很暗时没有明暗对比，无法可靠判断。
    if mean < 24.0 {
        return None;
    }
    let thresh = mean * 0.55;

    #[derive(Clone, Copy)]
    struct Blob {
        count: u32,
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        cx: f32,
        cy: f32,
    }
    let mut blobs: Vec<Blob> = Vec::new();
    let mut seen = vec![false; (w * h) as usize];
    let mut queue: VecDeque<(u32, u32)> = VecDeque::new();
    for sy in 0..upper {
        for sx in 0..w {
            let si = (sy * w + sx) as usize;
            let p = img.get_pixel(sx, sy).0;
            if seen[si] || p[3] < 200 || luma(p) >= thresh {
                continue;
            }
            seen[si] = true;
            queue.clear();
            queue.push_back((sx, sy));
            let (mut x0, mut y0, mut x1, mut y1) = (sx, sy, sx, sy);
            let mut count = 0u32;
            while let Some((x, y)) = queue.pop_front() {
                count += 1;
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
                let mut push = |nx: u32, ny: u32, seen: &mut Vec<bool>| {
                    if ny >= upper {
                        return;
                    }
                    let i = (ny * w + nx) as usize;
                    let q = img.get_pixel(nx, ny).0;
                    if !seen[i] && q[3] >= 200 && luma(q) < thresh {
                        seen[i] = true;
                        queue.push_back((nx, ny));
                    }
                };
                if x > 0 {
                    push(x - 1, y, &mut seen);
                }
                if x + 1 < w {
                    push(x + 1, y, &mut seen);
                }
                if y > 0 {
                    push(x, y - 1, &mut seen);
                }
                if y + 1 < upper {
                    push(x, y + 1, &mut seen);
                }
            }
            if count < 6 {
                continue;
            }
            let bw = x1 - x0 + 1;
            let bh = y1 - y0 + 1;
            // 眼睛不会占满半张图；过大的暗块多是衣服、头发或阴影。
            if bw as f32 > w as f32 * 0.30 || bh as f32 > h as f32 * 0.20 {
                continue;
            }
            blobs.push(Blob {
                count,
                x0,
                y0,
                x1,
                y1,
                cx: (x0 + x1) as f32 * 0.5,
                cy: (y0 + y1) as f32 * 0.5,
            });
        }
    }

    // 优先找左右成对、高度接近的暗块。
    let mut pair: Option<(f64, Blob, Blob)> = None;
    for i in 0..blobs.len() {
        for j in (i + 1)..blobs.len() {
            let (a, b) = if blobs[i].cx <= blobs[j].cx {
                (&blobs[i], &blobs[j])
            } else {
                (&blobs[j], &blobs[i])
            };
            let dy = (a.cy - b.cy).abs();
            if dy > h as f32 * 0.05 {
                continue;
            }
            let ha = (a.y1 - a.y0 + 1) as f32;
            let hb = (b.y1 - b.y0 + 1) as f32;
            if ha.max(hb) > ha.min(hb) * 2.5 + 2.0 {
                continue;
            }
            let gap = b.x0 as f32 - a.x1 as f32;
            if gap < 2.0 || gap > w as f32 * 0.45 {
                continue;
            }
            if (b.x1 - a.x0 + 1) as f32 > w as f32 * 0.55 {
                continue;
            }
            let score = (a.count + b.count) as f64 / (1.0 + dy as f64);
            if pair.as_ref().is_none_or(|(s, _, _)| score > *s) {
                pair = Some((score, *a, *b));
            }
        }
    }

    log::debug!(
        "眼睛候选暗块：{}",
        blobs
            .iter()
            .map(|b| format!(
                "[{},{} {}x{} n={}]",
                b.x0,
                b.y0,
                b.x1 - b.x0 + 1,
                b.y1 - b.y0 + 1,
                b.count
            ))
            .collect::<Vec<_>>()
            .join(" ")
    );

    let bands: Vec<[f32; 4]> = if let Some((_, a, b)) = pair {
        // 每只眼睛单独一个眼睑，中间鼻梁完全不覆盖。
        let eye_rect = |blob: &Blob| {
            let bw = (blob.x1 - blob.x0 + 1) as f32;
            let bh = (blob.y1 - blob.y0 + 1) as f32;
            let eye_w = (bw * 1.25).clamp(w as f32 * 0.035, w as f32 * 0.14);
            let eye_h = (bh * 1.15).clamp(h as f32 * 0.02, h as f32 * 0.07);
            [
                (blob.cx - eye_w * 0.5) / w as f32,
                (blob.cy - eye_h * 0.5) / h as f32,
                eye_w / w as f32,
                eye_h / h as f32,
            ]
        };
        vec![eye_rect(&a), eye_rect(&b)]
    } else {
        // 侧脸等情况只有一只眼睛：取最大的暗块，外扩成眼睛大小。
        let b = blobs.iter().max_by_key(|b| b.count)?;
        if b.count < ((w as f32 * h as f32 * 0.0004) as u32).max(8) {
            return None;
        }
        let bw = (b.x1 - b.x0 + 1) as f32;
        let eye_w = (bw * 3.0).clamp(w as f32 * 0.06, w as f32 * 0.16);
        let eye_h = (eye_w * 0.55).clamp(h as f32 * 0.04, h as f32 * 0.15);
        vec![[
            (b.cx - eye_w * 0.5) / w as f32,
            (b.cy - eye_h * 0.5) / h as f32,
            eye_w / w as f32,
            eye_h / h as f32,
        ]]
    };
    let bands: Vec<[f32; 4]> = bands.into_iter().map(clamp_eye_rect).collect();
    // 眼睛区域里必须有足够多的不透明像素，避免把透明边角当眼睛。
    if bands.iter().any(|r| opaque_ratio(img, *r) < 0.55) {
        return None;
    }
    Some(bands)
}

fn clamp_eye_rect(r: [f32; 4]) -> [f32; 4] {
    let w = r[2].clamp(0.02, 0.6);
    let h = r[3].clamp(0.02, 0.3);
    let x = r[0].clamp(0.0, 1.0 - w);
    let y = r[1].clamp(0.0, 1.0 - h);
    [x, y, w, h]
}

fn opaque_ratio(img: &image::RgbaImage, r: [f32; 4]) -> f32 {
    let (w, h) = img.dimensions();
    let x0 = (r[0] * w as f32) as u32;
    let y0 = (r[1] * h as f32) as u32;
    let x1 = ((r[0] + r[2]) * w as f32).min(w as f32) as u32;
    let y1 = ((r[1] + r[3]) * h as f32).min(h as f32) as u32;
    let mut n = 0u32;
    let mut opaque = 0u32;
    for y in y0..y1 {
        for x in x0..x1 {
            n += 1;
            if img.get_pixel(x, y).0[3] >= 200 {
                opaque += 1;
            }
        }
    }
    if n == 0 {
        return 0.0;
    }
    opaque as f32 / n as f32
}

/// 按列采样眼睛上方的毛色，供眼睑逐列上色（保留鼻梁白纹、花纹的横向变化）。
fn sample_lid_colors(img: &image::RgbaImage, rect: [f32; 4], cols: usize) -> Vec<Color32> {
    let (w, h) = img.dimensions();
    let x0 = rect[0] * w as f32;
    let y0 = rect[1] * h as f32;
    let ew = rect[2] * w as f32;
    let eh = rect[3] * h as f32;
    // 取眼睛上方一条带：从上睑再往上 1.1 倍眼高，到眼睛上沿稍上方。
    let ry0 = (y0 - eh * 0.30).max(0.0);
    let ry1 = (y0 - eh * 0.02).max(ry0 + 1.0).min(h as f32);
    // 眼睛两侧的毛色（狗/猫脸颊通常比额头更接近真实毛色），与上方采样各取一半。
    let side_y = ((y0 + eh * 0.5) as u32).min(h - 1);
    let sample_at = |x: f32| -> Option<[u8; 3]> {
        let x = x.clamp(0.0, w as f32 - 1.0) as u32;
        let p = img.get_pixel(x, side_y).0;
        (p[3] >= 180).then_some([p[0], p[1], p[2]])
    };
    let side = match (sample_at(x0 - ew * 0.25), sample_at(x0 + ew * 1.25)) {
        (Some(a), Some(b)) => Some([
            ((a[0] as u16 + b[0] as u16) / 2) as u8,
            ((a[1] as u16 + b[1] as u16) / 2) as u8,
            ((a[2] as u16 + b[2] as u16) / 2) as u8,
        ]),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let cols = cols.max(2);
    let mut out = Vec::with_capacity(cols);
    for i in 0..cols {
        let xn = (i as f32 + 0.5) / cols as f32;
        let xc = x0 + ew * xn;
        let mut acc = [0u64; 3];
        let mut n = 0u64;
        for y in (ry0 as u32)..(ry1 as u32) {
            for x in ((xc - 1.5).max(0.0) as u32)..=((xc + 1.5).min(w as f32 - 1.0) as u32) {
                let p = img.get_pixel(x, y).0;
                if p[3] < 180 {
                    continue;
                }
                for c in 0..3 {
                    acc[c] += p[c] as u64;
                }
                n += 1;
            }
        }
        if n == 0 {
            out.push(Color32::from_gray(128));
            continue;
        }
        let mut c = [(acc[0] / n) as u8, (acc[1] / n) as u8, (acc[2] / n) as u8];
        if let Some(s) = side {
            for k in 0..3 {
                c[k] = ((c[k] as u32 * 65 + s[k] as u32 * 35) / 100) as u8;
            }
        }
        out.push(Color32::from_rgb(c[0], c[1], c[2]));
    }
    out
}

fn with_alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

fn darken(c: Color32, k: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(
        (c.r() as f32 * k) as u8,
        (c.g() as f32 * k) as u8,
        (c.b() as f32 * k) as u8,
        c.a(),
    )
}

/// 呼吸纵向缩放：以 1 为基准上下浮动 ±1.5%。
fn breath_scale(t: f32, enabled: bool) -> f32 {
    if !enabled {
        return 1.0;
    }
    1.0 + BREATH_AMPLITUDE * (std::f32::consts::TAU * t / BREATH_PERIOD).sin()
}

/// 摆动角度（弧度，±1°）。
fn sway_angle(t: f32, enabled: bool) -> f32 {
    if !enabled {
        return 0.0;
    }
    SWAY_RADIANS * (std::f32::consts::TAU * t / SWAY_PERIOD).sin()
}

/// 眨眼进度 0..1：闭合（0–35%，缓入）、保持（35–50%）、睁开（50–100%，缓出）。
///
/// 间隔按 3.2/5.4/4.1/6.6 秒循环（均落在 3–7 秒），避免机械式等间隔。
fn blink_amount(t: f32, enabled: bool) -> f32 {
    if !enabled {
        return 0.0;
    }
    const INTERVALS: [f32; 4] = [3.2, 5.4, 4.1, 6.6];
    const PERIOD: f32 = 19.3;
    let local = t.rem_euclid(PERIOD);
    let mut acc = 0.0;
    for interval in INTERVALS {
        if local < acc + interval {
            let phase = (local - acc) / interval;
            let blink_fraction = BLINK_SECS / interval;
            if phase >= blink_fraction {
                return 0.0;
            }
            let p = phase / blink_fraction;
            return if p < 0.35 {
                // 缓入：先慢后快，避免眼皮突然跳下来。
                let x = p / 0.35;
                0.5 - 0.5 * (std::f32::consts::PI * x).cos()
            } else if p < 0.5 {
                1.0
            } else {
                // 睁开比闭合稍慢。
                let x = (p - 0.5) / 0.5;
                0.5 + 0.5 * (std::f32::consts::PI * x).cos()
            };
        }
        acc += interval;
    }
    0.0
}

/// 测试用：`DESKKEEPER_PET_BLINK_PHASE` 固定眨眼进度（0=睁眼，0.5=半闭，1=闭眼）。
fn forced_blink_phase() -> Option<f32> {
    use std::sync::OnceLock;
    static V: OnceLock<Option<f32>> = OnceLock::new();
    *V.get_or_init(|| {
        std::env::var("DESKKEEPER_PET_BLINK_PHASE")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .map(|v| v.clamp(0.0, 1.0))
    })
}

/// 测试用：`DESKKEEPER_PET_DEBUG_EYES=1` 在宠物上画出眼睛区域红框。
fn debug_eyes() -> bool {
    use std::sync::OnceLock;
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| {
        std::env::var("DESKKEEPER_PET_DEBUG_EYES")
            .map(|v| v.trim() == "1")
            .unwrap_or(false)
    })
}

/// 测试用：`DESKKEEPER_PET_ANIM_T` 固定动画时间，便于逐帧对比身体是否移动。
fn forced_anim_time() -> Option<f32> {
    use std::sync::OnceLock;
    static V: OnceLock<Option<f32>> = OnceLock::new();
    *V.get_or_init(|| {
        std::env::var("DESKKEEPER_PET_ANIM_T")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
    })
}

/// 点击压扁回弹：前 180ms 内纵向 0.9 → 1.0，横向 1.05 → 1.0。
fn squash_scale(since: Option<Instant>, now: Instant) -> (f32, f32) {
    let Some(at) = since else {
        return (1.0, 1.0);
    };
    let p = (now.duration_since(at).as_secs_f32() / SQUASH_SECS).clamp(0.0, 1.0);
    let amount = 1.0 - p;
    (1.0 - 0.10 * amount, 1.0 + 0.05 * amount)
}

/// 挑下一条提示语：不与上一条相同。
fn next_line(len: usize, last: Option<usize>, seed: usize) -> Option<usize> {
    match len {
        0 => None,
        1 => Some(0),
        n => {
            let mut idx = seed % n;
            if Some(idx) == last {
                idx = (idx + 1) % n;
            }
            Some(idx)
        }
    }
}

fn recap_allowed(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|at| now.duration_since(at) >= RECAP_COOLDOWN)
}

/// 在显示器工作区集合里夹取窗口位置，保证整窗可见且不压任务栏。
fn clamp_to_areas(pos: (f32, f32), size: Vec2, areas: &[PxRect], primary: PxRect) -> (f32, f32) {
    let areas = if areas.is_empty() {
        std::slice::from_ref(&primary)
    } else {
        areas
    };
    let center = (pos.0 + size.x * 0.5, pos.1 + size.y * 0.5);
    let area = areas
        .iter()
        .find(|a| {
            center.0 >= a.x as f32
                && center.0 <= a.right() as f32
                && center.1 >= a.y as f32
                && center.1 <= a.bottom() as f32
        })
        .or_else(|| {
            areas.iter().min_by(|a, b| {
                let da = (a.x as f32 + a.w as f32 * 0.5 - center.0).powi(2)
                    + (a.y as f32 + a.h as f32 * 0.5 - center.1).powi(2);
                let db = (b.x as f32 + b.w as f32 * 0.5 - center.0).powi(2)
                    + (b.y as f32 + b.h as f32 * 0.5 - center.1).powi(2);
                da.total_cmp(&db)
            })
        });
    let Some(area) = area else {
        return primary_clamp(pos, size, primary);
    };
    clamp_in_area(pos, size, *area)
}

fn clamp_in_area(pos: (f32, f32), size: Vec2, area: PxRect) -> (f32, f32) {
    let max_x = (area.right() as f32 - size.x).max(area.x as f32);
    let max_y = (area.bottom() as f32 - size.y).max(area.y as f32);
    (
        pos.0.clamp(area.x as f32, max_x),
        pos.1.clamp(area.y as f32, max_y),
    )
}

fn primary_clamp(pos: (f32, f32), size: Vec2, area: PxRect) -> (f32, f32) {
    clamp_in_area(pos, size, area)
}

/// 气泡位置：优先放在宠物上方，放不下就放下方，最后夹回工作区。
fn bubble_position(
    pet: (f32, f32),
    pet_size: Vec2,
    bubble: Vec2,
    areas: &[PxRect],
    primary: PxRect,
) -> (f32, f32) {
    const GAP: f32 = 10.0;
    let center_x = pet.0 + pet_size.x * 0.5;
    let mut x = center_x - bubble.x * 0.5;
    let mut y = pet.1 - bubble.y - GAP;
    let area = areas
        .iter()
        .find(|a| {
            center_x >= a.x as f32
                && center_x <= a.right() as f32
                && pet.1 >= a.y as f32
                && pet.1 <= a.bottom() as f32
        })
        .copied()
        .unwrap_or(primary);
    if y < area.y as f32 {
        y = pet.1 + pet_size.y + GAP;
    }
    x = x.clamp(
        area.x as f32,
        (area.right() as f32 - bubble.x).max(area.x as f32),
    );
    y = y.clamp(
        area.y as f32,
        (area.bottom() as f32 - bubble.y).max(area.y as f32),
    );
    (x, y)
}

/// 用可旋转的纹理网格绘制宠物（egui 的 `image()` 只能画轴对齐矩形）。
fn paint_rotated_texture(
    painter: &egui::Painter,
    texture: egui::TextureId,
    rect: Rect,
    angle: f32,
    tint: Color32,
) {
    let c = rect.center();
    let (sin, cos) = angle.sin_cos();
    let rot = |p: Pos2| {
        let d = p - c;
        Pos2::new(c.x + d.x * cos - d.y * sin, c.y + d.x * sin + d.y * cos)
    };
    let mut mesh = egui::Mesh::with_texture(texture);
    let base = mesh.vertices.len() as u32;
    let uv = [
        (Pos2::new(0.0, 0.0), rect.left_top()),
        (Pos2::new(1.0, 0.0), rect.right_top()),
        (Pos2::new(1.0, 1.0), rect.right_bottom()),
        (Pos2::new(0.0, 1.0), rect.left_bottom()),
    ];
    for (uv, pos) in uv {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: rot(pos),
            uv,
            color: tint,
        });
    }
    mesh.indices
        .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    painter.add(egui::Shape::mesh(mesh));
}

/// 只在眼睛区域画上下眼睑，身体与其余像素完全不动。
///
/// `amount` 0=睁眼、1=闭眼。上睑从眼睛上沿滑下，睑缘是一条向下鼓的弧线；
/// 颜色逐列取自眼睛上方的毛色，因此鼻梁白纹、花纹不会被打断。整张纹理不做缩放。
fn paint_eye_lids(painter: &egui::Painter, pet: Rect, angle: f32, eye: &EyeArt, amount: f32) {
    if amount <= 0.02 {
        return;
    }
    for lid in &eye.lids {
        paint_one_lid(painter, pet, angle, lid, amount);
    }
}

fn paint_one_lid(painter: &egui::Painter, pet: Rect, angle: f32, lid: &EyeLid, amount: f32) {
    if lid.edge.len() < 2 {
        return;
    }
    let c = pet.center();
    let (sin, cos) = angle.sin_cos();
    let rot = |p: Pos2| {
        let d = p - c;
        Pos2::new(c.x + d.x * cos - d.y * sin, c.y + d.x * sin + d.y * cos)
    };
    let ex0 = pet.left() + lid.rect[0] * pet.width();
    let ey0 = pet.top() + lid.rect[1] * pet.height();
    let ew = lid.rect[2] * pet.width();
    let eh = lid.rect[3] * pet.height();
    let cx = ex0 + ew * 0.5;
    let cy = ey0 + eh * 0.5;
    let rx = ew * 0.50;
    let ry = eh * 0.46;
    let travel = amount.clamp(0.0, 1.0);
    let cols = lid.edge.len();
    let column_color =
        |tn: f32| lid.edge[((tn * (cols - 1) as f32).round() as usize).min(cols - 1)];
    const STEPS: usize = 18;

    // 上眼睑：沿眼睛上缘的椭圆弧，睑缘是一条从眼角到眼角、中间下压的弧线。
    // 两端自然收尖，不会出现矩形贴片。
    let mut upper = egui::Mesh::default();
    for i in 0..=STEPS {
        let tn = i as f32 / STEPS as f32;
        let theta = std::f32::consts::PI + std::f32::consts::PI * tn;
        let arc = Pos2::new(cx + rx * theta.cos(), cy + ry * theta.sin());
        let bulge = (std::f32::consts::PI * tn).sin().powf(0.75);
        let edge_y = cy + ry * (0.05 + 0.65 * travel) * bulge;
        let ec = column_color(tn);
        let base = upper.vertices.len() as u32;
        upper.vertices.push(egui::epaint::Vertex {
            pos: rot(arc),
            uv: egui::Pos2::ZERO,
            color: with_alpha(darken(ec, 0.93), (120.0 + 110.0 * travel) as u8),
        });
        upper.vertices.push(egui::epaint::Vertex {
            pos: rot(Pos2::new(cx + rx * theta.cos(), edge_y)),
            uv: egui::Pos2::ZERO,
            color: with_alpha(ec, (125.0 + 105.0 * travel) as u8),
        });
        if i > 0 {
            let p = base - 2;
            upper
                .indices
                .extend_from_slice(&[p, p + 1, base, base, p + 1, base + 1]);
        }
    }
    painter.add(egui::Shape::mesh(upper));

    // 睑缘褶皱线：沿上睑下缘画一条更深的细线。
    let mut crease = Vec::with_capacity(STEPS + 1);
    for i in 0..=STEPS {
        let tn = i as f32 / STEPS as f32;
        let bulge = (std::f32::consts::PI * tn).sin().powf(0.75);
        let edge_y = cy + ry * (0.05 + 0.65 * travel) * bulge;
        crease.push(rot(Pos2::new(
            cx + rx * (std::f32::consts::PI + std::f32::consts::PI * tn).cos(),
            edge_y,
        )));
    }
    let avg = {
        let n = lid.edge.len() as u32;
        let r = lid.edge.iter().map(|c| c.r() as u32).sum::<u32>() / n;
        let g = lid.edge.iter().map(|c| c.g() as u32).sum::<u32>() / n;
        let b = lid.edge.iter().map(|c| c.b() as u32).sum::<u32>() / n;
        Color32::from_rgba_unmultiplied(r as u8, g as u8, b as u8, 170)
    };
    painter.add(egui::Shape::line(
        crease,
        egui::Stroke::new(1.2, darken(avg, 0.55)),
    ));

    // 下眼睑：沿眼睛下缘轻轻上抬，闭合时与上睑合拢。
    if travel > 0.35 {
        let mut lower = egui::Mesh::default();
        for i in 0..=STEPS {
            let tn = i as f32 / STEPS as f32;
            let theta = std::f32::consts::PI * tn;
            let arc = Pos2::new(cx + rx * theta.cos(), cy + ry * theta.sin());
            let bulge = (std::f32::consts::PI * tn).sin().powf(0.75);
            let edge_y = cy + ry * (1.0 - 0.16 * travel * bulge);
            let ec = column_color(tn);
            let base = lower.vertices.len() as u32;
            lower.vertices.push(egui::epaint::Vertex {
                pos: rot(Pos2::new(cx + rx * theta.cos(), edge_y)),
                uv: egui::Pos2::ZERO,
                color: darken(ec, 0.95),
            });
            lower.vertices.push(egui::epaint::Vertex {
                pos: rot(arc),
                uv: egui::Pos2::ZERO,
                color: darken(ec, 0.88),
            });
            if i > 0 {
                let p = base - 2;
                lower
                    .indices
                    .extend_from_slice(&[p, p + 1, base, base, p + 1, base + 1]);
            }
        }
        painter.add(egui::Shape::mesh(lower));
    }
}
/// 绘制圆角卡片底。
fn paint_card(ui: &egui::Ui, rect: Rect, pal: &theme::Palette, border: Color32) {
    // 与弹窗/菜单统一浮层底板（r14 + 1px 边框），不再单独维护一套深色值。
    let bg = crate::ui::tokens::overlay_bg(pal.dark);
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(theme::RADIUS_MD), bg);
    ui.painter().rect_stroke(
        rect,
        egui::CornerRadius::same(theme::RADIUS_MD),
        egui::Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );
}

/// 气泡/菜单视口共用的构建参数。
fn popup_builder(title: &str, pos: (f32, f32), size: Vec2, pp: f32) -> egui::ViewportBuilder {
    egui::ViewportBuilder::default()
        .with_title(title)
        .with_decorations(false)
        .with_resizable(false)
        .with_always_on_top()
        .with_taskbar(false)
        .with_transparent(true)
        .with_active(false)
        .with_inner_size(size)
        .with_position(egui::pos2(pos.0 / pp, pos.1 / pp))
}

impl super::DeskApp {
    /// 每帧绘制宠物、气泡与右键菜单；配置关闭时不创建视口（窗口随之销毁）。
    pub(super) fn show_pet(&mut self) {
        let now = Instant::now();
        if !self.cfg.pet.enabled {
            self.pet.hide();
            return;
        }
        let ctx = self.ctx.clone();
        let pcfg = self.cfg.pet.clone();
        let animations = self.cfg.desktop.animations;
        self.pet.ensure_loaded(&ctx, &pcfg);
        if !self.pet.available() {
            self.pet.hide();
            return;
        }

        let pp = self.scale.max(1.0);
        let primary = crate::platform::desktop::primary_work_area();
        let areas: Vec<PxRect> = if self.monitors.is_empty() {
            vec![primary]
        } else {
            self.monitors.iter().map(|m| m.work).collect()
        };

        let (tex_id, aspect, eye) = match self.pet.loaded.as_ref() {
            Some(l) => (l.texture.id(), l.aspect, l.eye.clone()),
            None => return,
        };
        // 帧内只读一次环境变量（测试用），避免每帧解析。
        let forced_phase = forced_blink_phase();
        let forced_t = forced_anim_time();
        let height_pt = pcfg.height_pt.clamp(48.0, 512.0);
        let width_pt = height_pt * aspect;
        let size_pt = Vec2::new(width_pt + PAD_PT * 2.0, height_pt + PAD_PT * 2.0);
        // 位置/夹取用物理像素；窗口创建后会有真实尺寸，下一帧按真实尺寸再夹一次。
        let size_px = size_pt * pp;
        let pos = self.pet.ensure_pos(&pcfg, size_px, &areas, primary);
        let pos_pt = egui::pos2(pos.0 / pp, pos.1 / pp);

        let viewport_id = egui::ViewportId::from_hash_of("deskkeeper-pet");
        let builder = egui::ViewportBuilder::default()
            .with_title(native::PET_TITLE)
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_transparent(true)
            .with_active(false)
            .with_inner_size(size_pt)
            .with_position(pos_pt);

        let mut click = false;
        let mut open_menu = false;
        let mut drag_end: Option<(f32, f32)> = None;
        let rt = &mut self.pet;

        ctx.show_viewport_immediate(viewport_id, builder, |ui, _class| {
            native::ensure_style(native::PET_TITLE, true);
            let full = ui.max_rect();
            let pp_actual = ui.ctx().pixels_per_point().max(0.5);
            rt.pp = pp_actual;
            rt.window_px = full.size() * pp_actual;
            let resp = ui.interact(
                full,
                egui::Id::unique("deskkeeper-pet-body"),
                egui::Sense::click_and_drag(),
            );
            if resp.clicked() {
                click = true;
            }
            if resp.secondary_clicked() {
                open_menu = true;
            }

            let t = forced_t.unwrap_or_else(|| rt.anim_start.get_or_insert(now).elapsed().as_secs_f32());
            // 眨眼只在确实定位到眼睛、且总开关打开时启用；不再整图缩放。
            let blink_enabled = animations && pcfg.blink && eye.is_some();
            let blink = forced_phase.unwrap_or_else(|| blink_amount(t, blink_enabled));
            let breathing = breath_scale(t, animations);
            let (sq_x, sq_y) = squash_scale(rt.squash_at, now);
            let angle = sway_angle(t, animations);

            let pad = PAD_PT;
            let center_x = full.center().x;
            let base_h = height_pt.min(full.height() - pad * 2.0);
            let h = (base_h * breathing * sq_y).max(1.0);
            let w = (h * aspect.max(0.01) * sq_x).max(1.0);
            let bottom = full.bottom() - pad;
            let rect = Rect::from_min_max(
                egui::pos2(center_x - w * 0.5, bottom - h),
                egui::pos2(center_x + w * 0.5, bottom),
            );
            paint_rotated_texture(ui.painter(), tex_id, rect, angle, Color32::WHITE);
            if let Some(eye) = &eye {
                paint_eye_lids(ui.painter(), rect, angle, eye, blink);
                if debug_eyes() {
                    for lid in &eye.lids {
                        let r = Rect::from_min_size(
                            egui::pos2(
                                rect.left() + lid.rect[0] * rect.width(),
                                rect.top() + lid.rect[1] * rect.height(),
                            ),
                            egui::vec2(lid.rect[2] * rect.width(), lid.rect[3] * rect.height()),
                        );
                        ui.painter().rect_stroke(
                            r,
                            0.0,
                            egui::Stroke::new(1.5, Color32::RED),
                            egui::StrokeKind::Inside,
                        );
                    }
                }
            }
            if !rt.logged_metrics {
                rt.logged_metrics = true;
                log::info!(
                    "宠物视口：pp={pp_actual:.2}，点尺寸={:.1}x{:.1}，设定高度={height_pt:.0}pt，绘制高度={:.1}pt",
                    full.width(),
                    full.height(),
                    h
                );
            }

            // 拖动：用全局光标算位移，窗口移动不会污染窗口内坐标。
            if resp.drag_started() {
                if let Some(c) = native::cursor_pos() {
                    rt.drag = Some(DragState {
                        start_cursor: c,
                        win_pos: pos,
                        moved: false,
                    });
                }
            }
            if let Some(drag) = rt.drag.as_mut() {
                if let Some(c) = native::cursor_pos() {
                    let dx = (c.0 - drag.start_cursor.0) as f32;
                    let dy = (c.1 - drag.start_cursor.1) as f32;
                    if !drag.moved && (dx.abs() > DRAG_THRESHOLD_PX || dy.abs() > DRAG_THRESHOLD_PX)
                    {
                        drag.moved = true;
                    }
                    if drag.moved {
                        let want = (drag.win_pos.0 + dx, drag.win_pos.1 + dy);
                        let clamped = clamp_to_areas(want, size_px, &areas, primary);
                        rt.pos = Some(clamped);
                        if let Some(hwnd) = native::pet_hwnd() {
                            native::move_window(hwnd, clamped.0, clamped.1);
                        }
                    }
                }
                // 用全局按键状态兜底：鼠标在窗口外松开时 egui 可能收不到抬起事件。
                let released = !native::left_down() || ui.input(|i| !i.pointer.primary_down());
                if released || resp.drag_stopped() {
                    if drag.moved {
                        drag_end = rt.pos;
                    }
                    rt.drag = None;
                }
            }

            // 外部移动（DPI 变化/系统恢复）后把窗口拉回记录坐标，并按真实尺寸重新夹取。
            if rt.drag.is_none() {
                if let Some(hwnd) = native::pet_hwnd() {
                    if let Some(r) = native::outer_rect(hwnd) {
                        let actual = Vec2::new(r.w as f32, r.h as f32);
                        let want = clamp_to_areas(rt.pos.unwrap_or(pos), actual, &areas, primary);
                        rt.pos = Some(want);
                        if (r.x as f32 - want.0).abs() > 1.5 || (r.y as f32 - want.1).abs() > 1.5 {
                            native::move_window(hwnd, want.0, want.1);
                        }
                    }
                }
            }
        });

        if click {
            self.pet.on_click(&pcfg.click_lines, now);
        }
        if open_menu {
            self.pet.menu_open = true;
        }
        if let Some(pos) = drag_end {
            self.cfg.pet.x = Some(pos.0);
            self.cfg.pet.y = Some(pos.1);
            self.persist();
            log::info!("桌面宠物位置已记住：{},{}", pos.0, pos.1);
        }

        // 抑制解除后补一条合并提示。
        let suppressed = self.pet.probe_suppression(now);
        if !suppressed {
            self.pet.maybe_recap(now);
        }
        if suppressed {
            self.pet.bubble = None;
        }

        let pp_view = self.pet.pp.max(0.5);
        self.show_pet_bubble(&areas, primary, pp_view, now);
        self.show_pet_menu(&areas, primary, pp_view, now);

        // 压扁回弹期间用 16ms 刷新（约 60fps）保证点击反馈顺滑；其余时间 33ms 省电。
        let squashing = self
            .pet
            .squash_at
            .is_some_and(|at| now.duration_since(at).as_secs_f32() < SQUASH_SECS);
        self.ctx.request_repaint_after(if squashing {
            Duration::from_millis(16)
        } else {
            Duration::from_millis(33)
        });
    }

    /// 到期/点击提示气泡（独立小视口，画在宠物上方或下方）。
    fn show_pet_bubble(&mut self, areas: &[PxRect], primary: PxRect, pp: f32, now: Instant) {
        // 用延迟视口承载气泡：窗口只在有气泡时显示，隐藏时 eframe 不做 egui pass、
        // 不清屏也不 swap（每帧开销≈0）；首次显示的建窗/建 GL 表面发生在主视口这一帧
        // 绘制之后，不会像即时视口那样卡住点击那一帧。
        let active = match self.pet.bubble.as_ref() {
            Some(b) if now < b.until => true,
            Some(_) => {
                self.pet.bubble = None;
                false
            }
            None => false,
        };
        let kind = if active {
            self.pet
                .bubble
                .as_ref()
                .map(|b| b.kind.clone())
                .unwrap_or(BubbleKind::Say(String::new()))
        } else {
            BubbleKind::Say(String::new())
        };
        let pet_pos = self.pet.pos.unwrap_or((0.0, 0.0));
        let pet_size = self.pet.window_px;
        let pal = self.pal;
        let border = if pal.dark {
            Color32::from_white_alpha(36)
        } else {
            Color32::from_black_alpha(28)
        };

        let (size_pt, pos) = if active {
            // 尺寸按内容估算：到期卡片比点击提示高。
            let (w_pt, h_pt) = match &kind {
                BubbleKind::Say(_) => (260.0, 64.0),
                BubbleKind::Due { items, total, .. } => {
                    let extra = if *total > items.len() { 16.0 } else { 0.0 };
                    (300.0, 126.0 + items.len() as f32 * 18.0 + extra)
                }
                BubbleKind::Recap { .. } => (300.0, 96.0),
            };
            let size_pt = Vec2::new(w_pt, h_pt);
            let size_px = size_pt * pp;
            (
                size_pt,
                bubble_position(pet_pos, pet_size, size_px, areas, primary),
            )
        } else {
            // 保留点击提示的尺寸，避免气泡真正出现时再触发窗口 resize。
            (Vec2::new(260.0, 64.0), (-10000.0, -10000.0))
        };

        let ctx = self.ctx.clone();
        let viewport_id = egui::ViewportId::from_hash_of("deskkeeper-pet-bubble");
        let builder = popup_builder(native::BUBBLE_TITLE, pos, size_pt, pp).with_visible(active);
        let state = Arc::new(Mutex::new(BubblePaint {
            kind: kind.clone(),
            pal,
            border,
            hovered: false,
            dismiss: false,
            mute: false,
            snooze: Vec::new(),
            view_box: None,
        }));
        {
            let state = Arc::clone(&state);
            ctx.show_viewport_deferred(viewport_id, builder, move |ui, _class| {
                native::ensure_style(native::BUBBLE_TITLE, false);
                let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
                let full = ui.max_rect();
                paint_card(ui, full, &g.pal, g.border);
                g.hovered = ui.rect_contains_pointer(full);
                let pal = g.pal;
                let kind = g.kind.clone();
                let box_id = match &kind {
                    BubbleKind::Due { box_id, .. } => Some(box_id.clone()),
                    BubbleKind::Recap { box_id, .. } => box_id.clone(),
                    BubbleKind::Say(_) => None,
                };
                let mut dismiss = false;
                let mut snooze: Vec<DueLine> = Vec::new();
                let mut view_box: Option<String> = None;
                let mut mute = false;
                let inner = full.shrink(crate::ui::tokens::S3);
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(inner)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                    |ui| {
                        // 气泡按钮与设置页统一：28 高、10px 圆角。
                        ui.spacing_mut().interact_size.y = 28.0;
                        ui.spacing_mut().button_padding = egui::vec2(10.0, 4.0);
                        match &kind {
                            BubbleKind::Say(text) => {
                                ui.add_space(2.0);
                                ui.label(
                                    egui::RichText::new(text)
                                        .size(crate::ui::tokens::T_BODY)
                                        .color(pal.text)
                                        .strong(),
                                );
                            }
                            BubbleKind::Due { items, total, .. } => {
                                ui.label(
                                    egui::RichText::new("待办到期")
                                        .size(12.5)
                                        .color(pal.accent)
                                        .strong(),
                                );
                                ui.add_space(2.0);
                                for item in items.iter().take(3) {
                                    ui.label(
                                        egui::RichText::new(&item.text).size(12.0).color(pal.text),
                                    );
                                }
                                if *total > items.len() {
                                    ui.label(
                                        egui::RichText::new(format!("…等 {total} 项"))
                                            .size(11.5)
                                            .color(pal.text_dim),
                                    );
                                }
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    if ui.button("稍后提醒").clicked() {
                                        snooze = items.clone();
                                        dismiss = true;
                                    }
                                    if ui.button("安静 1 小时").clicked() {
                                        mute = true;
                                        dismiss = true;
                                    }
                                });
                                ui.horizontal(|ui| {
                                    if ui.button("查看待办").clicked() {
                                        view_box = items.iter().find_map(|i| {
                                            (!i.box_id.is_empty()).then(|| i.box_id.clone())
                                        });
                                        dismiss = true;
                                    }
                                    if ui.button("知道了").clicked() {
                                        dismiss = true;
                                    }
                                });
                            }
                            BubbleKind::Recap { count, .. } => {
                                ui.label(
                                    egui::RichText::new(format!("刚才有 {count} 项待办到期"))
                                        .size(12.5)
                                        .color(pal.text)
                                        .strong(),
                                );
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    if ui.button("安静 1 小时").clicked() {
                                        mute = true;
                                        dismiss = true;
                                    }
                                    if ui.button("查看待办").clicked() {
                                        view_box = box_id.clone();
                                        dismiss = true;
                                    }
                                    if ui.button("知道了").clicked() {
                                        dismiss = true;
                                    }
                                });
                            }
                        }
                    },
                );
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    dismiss = true;
                }
                g.dismiss |= dismiss;
                g.mute |= mute;
                if !snooze.is_empty() {
                    g.snooze = snooze;
                }
                if view_box.is_some() {
                    g.view_box = view_box;
                }
            });
        }
        if active {
            // 延迟视口不跟随父视口重绘：有气泡时补一次，保证内容/位置同步。
            ctx.request_repaint_of(viewport_id);
        }
        let (dismiss, mute, snooze, view_box, hovered) = {
            let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
            let out = (
                g.dismiss,
                g.mute,
                std::mem::take(&mut g.snooze),
                g.view_box.take(),
                g.hovered,
            );
            g.dismiss = false;
            g.mute = false;
            g.hovered = false;
            out
        };
        if hovered {
            // 悬停时顺延，避免看到一半消失。
            if let Some(b) = self.pet.bubble.as_mut() {
                b.until = b.until.max(now + Duration::from_secs(1));
            }
        }

        if dismiss {
            self.pet.bubble = None;
        }
        if mute {
            self.pet.muted_until = Some(now + MUTE_DURATION);
            self.pet.bubble = None;
            self.toast_msg("宠物已安静 1 小时，期间不弹到期提示");
            log::info!("桌面宠物安静 1 小时（气泡）");
        }
        if !snooze.is_empty() {
            for item in &snooze {
                if let Some(idx) = self.cfg.boxes.iter().position(|b| b.id == item.box_id) {
                    self.snooze_todo(idx, &item.todo_id);
                }
            }
        }
        if let Some(box_id) = view_box {
            self.activate_todo_box(&box_id);
        }
    }

    /// 右键菜单：安静 1 小时 / 查看待办 / 隐藏宠物 / 打开设置。
    fn show_pet_menu(&mut self, areas: &[PxRect], primary: PxRect, pp: f32, now: Instant) {
        if !self.pet.menu_open {
            return;
        }
        let pet_pos = self.pet.pos.unwrap_or((0.0, 0.0));
        let pet_size = self.pet.window_px;
        let size_pt = Vec2::new(188.0, 132.0);
        let size_px = size_pt * pp;
        const GAP: f32 = 8.0;
        let mut pos = (pet_pos.0 + pet_size.x + GAP, pet_pos.1 - size_px.y * 0.25);
        // 右侧放不下就改放左侧。
        let area = areas
            .iter()
            .find(|a| pet_pos.0 >= a.x as f32 && pet_pos.0 <= a.right() as f32)
            .copied()
            .unwrap_or(primary);
        if pos.0 + size_px.x > area.right() as f32 {
            pos.0 = pet_pos.0 - size_px.x - GAP;
        }
        pos = clamp_to_areas(pos, size_px, areas, primary);

        // 点菜单外任意位置关闭（宠物窗口不抢焦点，无法靠失焦事件）。
        let ldown = native::left_down();
        if ldown && !self.pet.menu_lbtn_prev {
            if let Some((cx, cy)) = native::cursor_pos() {
                let inside = cx as f32 >= pos.0
                    && cx as f32 <= pos.0 + size_px.x
                    && cy as f32 >= pos.1
                    && cy as f32 <= pos.1 + size_px.y;
                if !inside {
                    self.pet.menu_open = false;
                }
            }
        }
        self.pet.menu_lbtn_prev = ldown;
        if !self.pet.menu_open {
            return;
        }

        let pal = self.pal;
        let border = if pal.dark {
            Color32::from_white_alpha(36)
        } else {
            Color32::from_black_alpha(28)
        };
        let mut mute = false;
        let mut view_todo = false;
        let mut hide = false;
        let mut settings = false;
        let ctx = self.ctx.clone();
        let viewport_id = egui::ViewportId::from_hash_of("deskkeeper-pet-menu");
        let builder = popup_builder(native::MENU_TITLE, pos, size_pt, pp);
        let rt = &mut self.pet;
        ctx.show_viewport_immediate(viewport_id, builder, |ui, _class| {
            native::ensure_style(native::MENU_TITLE, false);
            let full = ui.max_rect();
            paint_card(ui, full, &pal, border);
            let inner = full.shrink(8.0);
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(inner)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    let width = ui.available_width();
                    let muted = rt.muted(now);
                    let mute_label = if muted {
                        "取消安静"
                    } else {
                        "安静 1 小时"
                    };
                    if ui
                        .add_sized([width, 26.0], egui::Button::new(mute_label))
                        .clicked()
                    {
                        mute = true;
                    }
                    if ui
                        .add_sized([width, 26.0], egui::Button::new("查看待办"))
                        .clicked()
                    {
                        view_todo = true;
                    }
                    if ui
                        .add_sized([width, 26.0], egui::Button::new("隐藏宠物"))
                        .clicked()
                    {
                        hide = true;
                    }
                    if ui
                        .add_sized([width, 26.0], egui::Button::new("打开设置"))
                        .clicked()
                    {
                        settings = true;
                    }
                },
            );
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                rt.menu_open = false;
            }
        });

        if mute {
            self.pet.menu_open = false;
            if self.pet.muted(now) {
                self.pet.muted_until = None;
                self.pet.bubble = None;
                self.toast_msg("已取消安静");
                log::info!("桌面宠物取消安静");
            } else {
                self.pet.muted_until = Some(now + MUTE_DURATION);
                self.pet.bubble = None;
                self.toast_msg("宠物已安静 1 小时，期间不弹到期提示");
                log::info!("桌面宠物安静 1 小时");
            }
        }
        if view_todo {
            self.pet.menu_open = false;
            match self.first_todo_box_id() {
                Some(id) => self.activate_todo_box(&id),
                None => self.toast_msg("当前没有待办盒"),
            }
        }
        if hide {
            self.pet.menu_open = false;
            self.cfg.pet.enabled = false;
            self.persist();
            self.toast_msg("桌面宠物已隐藏（可在设置页重新启用）");
        }
        if settings {
            self.pet.menu_open = false;
            self.open_settings();
        }
    }

    /// 首个未关闭的待办盒：右键「查看待办」在没有具体提醒时的落点。
    fn first_todo_box_id(&self) -> Option<String> {
        self.cfg
            .boxes
            .iter()
            .find(|b| b.kind == crate::config::BoxKind::Todo && !b.closed)
            .map(|b| b.id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn img(w: u32, h: u32, fill: [u8; 4]) -> image::RgbaImage {
        image::RgbaImage::from_pixel(w, h, Rgba(fill))
    }

    #[test]
    fn keying_removes_border_but_keeps_enclosed_same_color() {
        // 白底 + 蓝色边框 + 内部白色区域：泛洪只能删外圈，不能打穿内部。
        let mut im = img(9, 9, [255, 255, 255, 255]);
        for x in 0..9 {
            for y in 0..9 {
                if (2..7).contains(&x) && (2..7).contains(&y) {
                    im.put_pixel(x, y, Rgba([30, 60, 200, 255]));
                }
            }
        }
        assert!(key_background(&mut im, 18, 32));
        assert_eq!(im.get_pixel(0, 0).0[3], 0, "外圈背景应被抠掉");
        assert_eq!(im.get_pixel(4, 4).0[3], 255, "内部同色区域必须保留");
    }

    #[test]
    fn keying_respects_existing_alpha() {
        let mut im = img(4, 4, [0, 0, 0, 0]);
        assert!(!key_background(&mut im, 18, 32), "已有 alpha 不再抠背景");
    }

    #[test]
    fn crop_finds_visible_bounds() {
        let mut im = img(10, 10, [0, 0, 0, 0]);
        for x in 3..7 {
            for y in 2..8 {
                im.put_pixel(x, y, Rgba([1, 2, 3, 255]));
            }
        }
        let out = crop_alpha(&im).expect("应有可见像素");
        assert_eq!(out.dimensions(), (4, 6));
    }

    #[test]
    fn crop_ignores_far_specks() {
        let mut im = img(20, 20, [0, 0, 0, 0]);
        for x in 3..7 {
            for y in 2..8 {
                im.put_pixel(x, y, Rgba([1, 2, 3, 255]));
            }
        }
        // 远处一个孤立噪点，不应把画布撑大。
        im.put_pixel(18, 18, Rgba([1, 2, 3, 255]));
        let out = crop_alpha(&im).expect("应有主体");
        assert_eq!(out.dimensions(), (4, 6));
    }

    #[test]
    fn fully_transparent_image_has_no_crop() {
        assert!(crop_alpha(&img(8, 8, [0, 0, 0, 0])).is_none());
    }

    #[test]
    fn eye_detection_finds_two_dark_blobs() {
        // 透明底 + 浅色身体 + 上半部两个暗色眼睛。
        let mut im = img(200, 260, [0, 0, 0, 0]);
        for x in 40..160 {
            for y in 30..240 {
                im.put_pixel(x, y, Rgba([220, 180, 140, 255]));
            }
        }
        for cx in [80u32, 120] {
            for x in (cx - 4)..(cx + 4) {
                for y in 90..102 {
                    im.put_pixel(x, y, Rgba([35, 25, 20, 255]));
                }
            }
        }
        let rects = detect_eye_band(&im).expect("应定位到双眼");
        assert_eq!(rects.len(), 2, "双眼应拆成两个眼睑：{rects:?}");
        let left = rects[0];
        let right = rects[1];
        assert!(
            left[0] < 80.0 / 200.0 && left[0] + left[2] > 76.0 / 200.0,
            "左框应覆盖左眼：{left:?}"
        );
        assert!(
            right[0] < 124.0 / 200.0 && right[0] + right[2] > 120.0 / 200.0,
            "右框应覆盖右眼：{right:?}"
        );
        assert!(left[1] < 90.0 / 260.0, "上边界应在眼睛上方");
        assert!(left[1] + left[3] > 102.0 / 260.0, "下边界应在眼睛下方");
    }

    #[test]
    fn eye_detection_rejects_flat_icons() {
        let mut im = img(40, 40, [0, 0, 0, 0]);
        for x in 8..32 {
            for y in 8..32 {
                im.put_pixel(x, y, Rgba([70, 110, 200, 255]));
            }
        }
        assert!(
            detect_eye_band(&im).is_none(),
            "纯色图标没有眼睛，不应硬定位"
        );
        assert!(detect_eye_band(&img(40, 40, [80, 80, 80, 255])).is_none());
    }

    #[test]
    fn lid_colors_sample_fur_above_eyes_per_column() {
        let mut im = img(40, 40, [0, 0, 0, 0]);
        for x in 5..35 {
            for y in 5..35 {
                im.put_pixel(x, y, Rgba([200, 160, 120, 255]));
            }
        }
        // 左半边额头是白毛，右半边是深棕毛；眼睛本身是黑的。
        for x in 12..22 {
            for y in 8..13 {
                im.put_pixel(x, y, Rgba([240, 240, 240, 255]));
            }
        }
        for x in 22..32 {
            for y in 8..13 {
                im.put_pixel(x, y, Rgba([90, 60, 40, 255]));
            }
        }
        for x in 14..26 {
            for y in 14..22 {
                im.put_pixel(x, y, Rgba([20, 20, 20, 255]));
            }
        }
        let rect = [13.0 / 40.0, 13.0 / 40.0, 14.0 / 40.0, 10.0 / 40.0];
        let cols = sample_lid_colors(&im, rect, 8);
        assert_eq!(cols.len(), 8);
        assert!(cols[0].r() > 200, "左侧应采到白毛：{:?}", cols[0]);
        assert!(cols[7].r() < 170, "右侧应采到深棕毛：{:?}", cols[7]);
        // 中间列位于眼睛正上方，采到的是额头白毛而不是黑色眼睛。
        assert!(cols[3].r() > 200, "应采眼睛上方的毛色：{:?}", cols[3]);
    }

    #[test]
    fn clamp_keeps_window_inside_work_area() {
        let areas = [
            PxRect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1040,
            },
            PxRect {
                x: 1920,
                y: 0,
                w: 1280,
                h: 1000,
            },
        ];
        let size = Vec2::new(200.0, 200.0);
        let (x, y) = clamp_to_areas((1700.0, -50.0), size, &areas, areas[0]);
        assert!(x >= 0.0 && x + size.x <= 1920.0, "x={x}");
        assert!(y >= 0.0, "y={y}");
        // 落在第二屏中心附近时应留在第二屏。
        let (x, _) = clamp_to_areas((2800.0, 100.0), size, &areas, areas[0]);
        assert!((1920.0..=3000.0).contains(&x), "x={x}");
    }

    #[test]
    fn bubble_goes_above_when_room() {
        let area = PxRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        let (_, y) = bubble_position(
            (500.0, 600.0),
            Vec2::new(150.0, 150.0),
            Vec2::new(300.0, 120.0),
            &[area],
            area,
        );
        assert!(y + 120.0 <= 600.0, "气泡应整体在宠物上方，y={y}");
    }

    #[test]
    fn bubble_flips_below_near_top_edge() {
        let area = PxRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        let (_, y) = bubble_position(
            (500.0, 20.0),
            Vec2::new(150.0, 150.0),
            Vec2::new(300.0, 120.0),
            &[area],
            area,
        );
        assert!(y >= 20.0 + 150.0, "空间不足时应落到宠物下方，y={y}");
    }

    #[test]
    fn blink_amount_reaches_full_close_and_returns() {
        assert_eq!(blink_amount(1.0, false), 0.0, "关闭时不产生闭眼帧");
        let samples: Vec<f32> = (0..2200)
            .map(|i| blink_amount(i as f32 * 0.01, true))
            .collect();
        assert!(samples.iter().any(|a| *a > 0.98), "应出现完全闭眼的一帧");
        assert!(
            samples.iter().any(|a| *a > 0.3 && *a < 0.7),
            "应出现半闭的过渡帧"
        );
        // 眨眼之间必须完全睁开，不能长期半闭。
        assert!(
            samples.iter().filter(|a| **a > 0.0).count() < samples.len() / 4,
            "闭眼帧占比过高"
        );
    }

    #[test]
    fn valid_eye_rect_requires_inside_bounds() {
        assert!(valid_eye_rect([0.2, 0.1, 0.3, 0.1]));
        assert!(!valid_eye_rect([0.9, 0.1, 0.3, 0.1]));
        assert!(!valid_eye_rect([0.1, 0.1, 0.0, 0.1]));
        assert!(!valid_eye_rect([f32::NAN, 0.1, 0.3, 0.1]));
    }

    #[test]
    fn breathing_and_sway_are_disabled_when_animations_off() {
        assert_eq!(breath_scale(1.3, false), 1.0);
        assert_eq!(sway_angle(1.3, false), 0.0);
    }

    #[test]
    fn next_line_never_repeats_last() {
        assert_eq!(next_line(0, None, 0), None);
        assert_eq!(next_line(1, Some(0), 9), Some(0));
        for seed in 0..10 {
            let idx = next_line(4, Some(seed % 4), seed).unwrap();
            assert_ne!(idx, seed % 4);
        }
    }

    #[test]
    fn recap_has_five_minute_cooldown() {
        let now = Instant::now();
        assert!(recap_allowed(None, now));
        assert!(!recap_allowed(Some(now), now + Duration::from_secs(299)));
        assert!(recap_allowed(Some(now), now + Duration::from_secs(300)));
    }
}
