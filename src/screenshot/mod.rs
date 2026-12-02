//! 截图（类 PixPin 的屏幕工具）。
//!
//! 模块自包含：屏幕捕获、选区 overlay、剪贴板写入与 PNG 保存都放在这里；
//! 主程序只负责在托盘/热键触发时调用 [`ShotState::start`]，并在每帧调用
//! [`ShotState::show`] 显示独立视口。

pub mod annotate;
pub mod capture;
#[cfg(windows)]
mod ocr;

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

use eframe::egui;

use crate::platform::PxRect;
use annotate::{
    arrow_geom, bar_geometry, head_extent, Anno, ArrowKind, HeadStyle, LineStyle, NumberStyle,
    COLOR_BLUE, COLOR_DARK, COLOR_GREEN, COLOR_RED, COLOR_WHITE, COLOR_YELLOW, P,
};
use capture::Capture;

/// 当前标注工具。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tool {
    #[default]
    None,
    Rect,
    Arrow,
    Pen,
    Text,
    Number,
    Mosaic,
}

/// 新建标注使用的样式（属性条中修改，仅影响后续标注）。
#[derive(Clone, Debug)]
struct AnnoStyle {
    color: [u8; 4],
    width: f32,
    line: LineStyle,
    arrow: ArrowKind,
    rect_fill: bool,
    text_bold: bool,
    text_italic: bool,
    text_underline: bool,
    text_font: &'static str,
    text_size: f32,
    number_style: NumberStyle,
    number_size: f32,
    mosaic_block: f32,
}

impl AnnoStyle {
    /// 把已有文字标注的样式同步到属性条（再次选中 / 再次编辑时使用）。
    fn load_text(&mut self, anno: &Anno, scale: f32) {
        let Anno::Text {
            size,
            color,
            bold,
            italic,
            underline,
            font,
            ..
        } = anno
        else {
            return;
        };
        self.color = *color;
        self.text_size = (*size / scale.max(0.01)).clamp(8.0, 72.0);
        self.text_bold = *bold;
        self.text_italic = *italic;
        self.text_underline = *underline;
        self.text_font = match font.as_str() {
            "SimHei" => "SimHei",
            "SimSun" => "SimSun",
            "Arial" => "Arial",
            _ => "Microsoft YaHei",
        };
    }

    /// 把属性条上的文字样式写回已有文字标注。
    fn apply_to_text(&self, anno: &mut Anno, scale: f32) {
        let Anno::Text {
            size,
            color,
            bold,
            italic,
            underline,
            font,
            ..
        } = anno
        else {
            return;
        };
        *size = self.text_size * scale;
        *color = self.color;
        *bold = self.text_bold;
        *italic = self.text_italic;
        *underline = self.text_underline;
        *font = self.text_font.to_string();
    }
}

impl Default for AnnoStyle {
    fn default() -> Self {
        Self {
            color: COLOR_RED,
            width: 3.0,
            line: LineStyle::Solid,
            arrow: ArrowKind::default(),
            rect_fill: false,
            text_bold: false,
            text_italic: false,
            text_underline: false,
            text_font: "Microsoft YaHei",
            text_size: 22.0,
            number_style: NumberStyle::Circle,
            number_size: 22.0,
            mosaic_block: 12.0,
        }
    }
}

/// 选区锚点 / 整体移动。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Handle {
    N,
    S,
    E,
    W,
    NE,
    NW,
    SE,
    SW,
    Move,
}

#[derive(Clone, Copy, Debug)]
struct SelEdit {
    mode: Handle,
    start_sel: Sel,
    start_pt: (f32, f32),
}

/// 拖动已有标注：记录起始位置与该标注的原始副本。
struct AnnoMove {
    idx: usize,
    start_pt: (f32, f32),
    orig: Anno,
}

/// 工具条上的矢量图标（不使用位图资源）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Icon {
    Select,
    Rect,
    Pen,
    Arrow,
    Text,
    Number,
    Mosaic,
    Undo,
    Copy,
    Save,
    Pin,
    Ocr,
    Long,
    Close,
}

/// 无文字按钮：深色底、悬停/选中高亮，图标由 egui 矢量绘制。
fn icon_button(ui: &mut egui::Ui, icon: Icon, selected: bool, tip: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(30.0, 28.0), egui::Sense::click());
    let painter = ui.painter();
    if selected || resp.hovered() {
        painter.rect_filled(
            rect,
            egui::CornerRadius::same(6),
            if selected {
                egui::Color32::from_rgb(0, 122, 255)
            } else {
                egui::Color32::from_white_alpha(30)
            },
        );
    }
    let c = rect.center();
    let col = egui::Color32::WHITE;
    let stroke = egui::Stroke::new(1.6, col);
    let pt = |dx: f32, dy: f32| egui::pos2(c.x + dx, c.y + dy);
    match icon {
        Icon::Select => {
            painter.add(egui::Shape::convex_polygon(
                vec![pt(-4.5, -7.0), pt(5.0, 2.5), pt(1.0, 3.5), pt(0.5, 8.0)],
                col,
                egui::Stroke::NONE,
            ));
        }
        Icon::Rect => {
            painter.rect_stroke(
                egui::Rect::from_center_size(c, egui::vec2(14.0, 11.0)),
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        Icon::Pen => {
            painter.line_segment([pt(-6.0, 6.0), pt(4.0, -4.0)], stroke);
            painter.add(egui::Shape::convex_polygon(
                vec![pt(-7.5, 7.5), pt(-5.0, 6.5), pt(-6.5, 5.0)],
                col,
                egui::Stroke::NONE,
            ));
        }
        Icon::Arrow => {
            painter.line_segment([pt(-6.0, 6.0), pt(4.5, -4.5)], stroke);
            painter.add(egui::Shape::convex_polygon(
                vec![pt(7.0, -7.0), pt(0.5, -5.5), pt(5.5, -0.5)],
                col,
                egui::Stroke::NONE,
            ));
        }
        Icon::Text => {
            painter.text(
                c,
                egui::Align2::CENTER_CENTER,
                "T",
                egui::FontId::proportional(17.0),
                col,
            );
        }
        Icon::Number => {
            painter.circle_stroke(c, 8.0, stroke);
            painter.text(
                c,
                egui::Align2::CENTER_CENTER,
                "1",
                egui::FontId::proportional(11.0),
                col,
            );
        }
        Icon::Mosaic => {
            for (dx, dy) in [(-5.0, -5.0), (1.0, -5.0), (-5.0, 1.0), (1.0, 1.0)] {
                painter.rect_filled(
                    egui::Rect::from_min_size(pt(dx, dy), egui::vec2(4.5, 4.5)),
                    egui::CornerRadius::ZERO,
                    col,
                );
            }
        }
        Icon::Long => {
            // 上下边线 + 向下箭头：自动向下滚动拼接。
            painter.line_segment([pt(-7.0, -7.0), pt(-7.0, 7.0)], stroke);
            painter.line_segment([pt(7.0, -7.0), pt(7.0, 7.0)], stroke);
            painter.line_segment([pt(0.0, -6.5), pt(0.0, 2.5)], stroke);
            painter.add(egui::Shape::convex_polygon(
                vec![pt(0.0, 7.0), pt(-3.5, 2.0), pt(3.5, 2.0)],
                col,
                egui::Stroke::NONE,
            ));
        }
        Icon::Undo => {
            painter.add(egui::Shape::line(
                vec![
                    pt(-6.5, 0.0),
                    pt(-5.0, -4.5),
                    pt(-1.0, -6.0),
                    pt(3.5, -4.5),
                    pt(5.5, -1.0),
                ],
                stroke,
            ));
            painter.add(egui::Shape::convex_polygon(
                vec![pt(-9.0, -1.5), pt(-4.0, -3.5), pt(-5.0, 2.5)],
                col,
                egui::Stroke::NONE,
            ));
        }
        Icon::Copy => {
            painter.rect_stroke(
                egui::Rect::from_min_size(pt(-6.5, -6.5), egui::vec2(9.0, 11.0)),
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.rect_stroke(
                egui::Rect::from_min_size(pt(-1.0, -2.0), egui::vec2(9.0, 11.0)),
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        Icon::Save => {
            painter.rect_stroke(
                egui::Rect::from_center_size(c, egui::vec2(13.0, 13.0)),
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.line_segment([pt(-4.0, -6.5), pt(4.0, -6.5)], stroke);
            painter.rect_stroke(
                egui::Rect::from_min_size(pt(-3.5, 1.0), egui::vec2(7.0, 5.0)),
                egui::CornerRadius::ZERO,
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        Icon::Pin => {
            painter.circle_stroke(pt(0.0, -4.0), 3.2, stroke);
            painter.line_segment([pt(0.0, -1.0), pt(0.0, 7.0)], stroke);
            painter.line_segment([pt(-2.5, 7.0), pt(2.5, 7.0)], stroke);
        }
        Icon::Ocr => {
            painter.rect_stroke(
                egui::Rect::from_center_size(c, egui::vec2(13.0, 12.0)),
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            for (i, w) in [9.0f32, 7.0, 9.0].iter().enumerate() {
                let y = -3.0 + i as f32 * 3.5;
                painter.line_segment([pt(-w / 2.0, y), pt(w / 2.0, y)], stroke);
            }
        }
        Icon::Close => {
            painter.line_segment([pt(-5.0, -5.0), pt(5.0, 5.0)], stroke);
            painter.line_segment([pt(5.0, -5.0), pt(-5.0, 5.0)], stroke);
        }
    }
    resp.on_hover_text(tip)
}

/// 选区（图像物理像素坐标，已归一化为左上/右下）。
#[derive(Clone, Copy, Debug, PartialEq)]
struct Sel {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl Sel {
    fn from_points(a: (f32, f32), b: (f32, f32)) -> Self {
        Self {
            x0: a.0.min(b.0),
            y0: a.1.min(b.1),
            x1: a.0.max(b.0),
            y1: a.1.max(b.1),
        }
    }

    fn w(&self) -> f32 {
        (self.x1 - self.x0).max(0.0)
    }

    fn h(&self) -> f32 {
        (self.y1 - self.y0).max(0.0)
    }

    /// 四舍五入到像素并夹到图像范围内；太小返回 None。
    fn pixel_rect(&self, w: u32, h: u32) -> Option<(u32, u32, u32, u32)> {
        let x = self.x0.round().clamp(0.0, w as f32) as u32;
        let y = self.y0.round().clamp(0.0, h as f32) as u32;
        let right = self.x1.round().clamp(0.0, w as f32) as u32;
        let bottom = self.y1.round().clamp(0.0, h as f32) as u32;
        let (pw, ph) = (right.saturating_sub(x), bottom.saturating_sub(y));
        (pw >= 2 && ph >= 2).then_some((x, y, pw, ph))
    }
}

/// 一张贴在屏幕最上层的截图。
struct Pin {
    id: u64,
    texture: egui::TextureHandle,
    /// 原始像素（复制 / 保存 / 识别 / 再次编辑都用它）。
    image: Capture,
    /// 逻辑屏幕坐标（egui 点）。
    pos: egui::Pos2,
    /// 当前显示尺寸（逻辑点）。
    size: egui::Vec2,
    /// 原始显示尺寸（100% 缩放）。
    base: egui::Vec2,
    /// 锁定后不可拖动、不可缩放。
    locked: bool,
    /// 窗口置顶。
    topmost: bool,
    /// 首次显示时才把 pos 下发给窗口；之后由系统拖动，避免每帧 SetPosition 打架。
    fresh: bool,
}

/// 贴图右键菜单 / 快捷键触发的动作，循环结束后统一执行。
#[derive(Clone, Copy, Debug)]
enum PinAction {
    Copy,
    Save,
    Ocr,
    Edit,
    Close,
    ToggleTop,
    ToggleLock,
    /// 在指定全局坐标处弹出右键菜单。
    OpenMenu(egui::Pos2),
}

/// 独立视口的贴图右键菜单（贴图窗口往往很小，菜单不能画在里面）。
struct PinMenu {
    pin_id: u64,
    pos: egui::Pos2,
    /// 已经显示的帧数：首帧请求焦点。
    frames: u32,
    /// 是否获得过焦点（获得后失焦即关闭）。
    focused_once: bool,
}

/// 贴图持久化清单（`pins/pins.toml`），图像按 id 存为 `pins/pin-<id>.png`。
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct PinStore {
    #[serde(default)]
    pins: Vec<PinMeta>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct PinMeta {
    id: u64,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    #[serde(default)]
    bw: f32,
    #[serde(default)]
    bh: f32,
    #[serde(default)]
    locked: bool,
    #[serde(default = "default_topmost")]
    topmost: bool,
}

fn default_topmost() -> bool {
    true
}

/// 已关闭贴图的历史记录（最多 [`MAX_PIN_HISTORY`] 张，最近关闭的排在最后）。
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct PinHistoryStore {
    #[serde(default)]
    pins: Vec<PinMeta>,
}

/// 截图动作的最终结果，由主程序转成托盘提示。
#[derive(Clone, Debug)]
pub enum ShotOutcome {
    Copied,
    Saved(PathBuf),
    OcrStarted,
    Pinned,
    Error(String),
}

/// 长截图方向：自动向下或向右滚动。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LongDir {
    #[default]
    Vertical,
    Horizontal,
}

/// 截图运行时状态（只由 UI 线程访问）。
#[derive(Default)]
pub struct ShotState {
    active: bool,
    monitor: PxRect,
    scale: f32,
    image: Option<Capture>,
    texture: Option<egui::TextureHandle>,
    /// 选区阶段不冻结屏幕：overlay 只画遮罩/选区，背后画面实时更新。
    live: bool,
    /// 上一次 overlay 窗口矩形（逻辑点），长截图结果按它适配显示。
    last_full: Option<egui::Rect>,
    /// 当前选区在屏幕上的绝对矩形（物理像素），长截图从这里滚动抓取。
    live_rect: Option<PxRect>,
    /// 长截图方向。
    long_dir: LongDir,
    /// 长截图后台任务接收端。
    long_rx: Option<Receiver<Result<Capture, String>>>,
    long_busy: bool,
    /// 长截图取消标志（关闭界面时通知后台线程停止滚动）。
    long_cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// 长截图结果已画好，等本帧绘制结束后再解除 DWM 隐形。
    uncloak_pending: bool,
    /// 长截图结果待按窗口尺寸适配显示。
    long_fit_pending: bool,
    /// 关闭截图时把纹理延缓到下一帧再释放：取消发生在当前帧绘制之前，
    /// 立即释放会让本帧截图图像缺纹理而不绘制，表现为闪一下。
    retired_texture: Option<egui::TextureHandle>,
    selection: Option<Sel>,
    anchor: Option<(f32, f32)>,
    dragging: bool,
    want_focus: bool,
    save_dir: Option<PathBuf>,
    /// 「截图并识别文字」入口：选区完成即自动识别。
    auto_ocr: bool,
    /// 标注工具与已完成的标注。
    tool: Tool,
    style: AnnoStyle,
    annos: Vec<Anno>,
    draft: Option<Anno>,
    drag_start: Option<P>,
    sel_edit: Option<SelEdit>,
    /// 正在拖动已有标注（再次调整位置）。
    anno_move: Option<AnnoMove>,
    /// 选中的已有标注（可拖动、可删除）。
    anno_sel: Option<usize>,
    text_at: Option<P>,
    text_buf: String,
    text_needs_focus: bool,
    /// 正在编辑的已有文字标注下标；`None` 表示新建文字。
    text_target: Option<usize>,
    /// 后台识别通道。
    ocr_rx: Option<Receiver<Result<String, String>>>,
    /// 识别结果窗口状态。
    ocr_open: bool,
    ocr_busy: bool,
    ocr_text: String,
    ocr_error: Option<String>,
    ocr_notice: Option<String>,
    /// 已贴在屏幕上的图片（最多 8 张，超出时丢弃最早的）。
    pins: Vec<Pin>,
    next_pin_id: u64,
    /// 正在从贴图再次进入编辑的贴图 id（编辑结束后据此替换旧贴图）。
    ///
    /// 编辑期间不隐藏原贴图窗口：Windows 每次 `ShowWindow` 都会触发 DWM 整屏重组，
    /// 表现为开关编辑时闪一下；overlay 图像与原贴图完全重合，留着更稳。
    editing_pin: Option<u64>,
    /// 当前打开的贴图右键菜单。
    pin_menu: Option<PinMenu>,
    /// 再次标注时图像相对 overlay 窗口的内缩矩形（逻辑点）；None 表示窗口与图像等大。
    edit_image_rect: Option<egui::Rect>,
    /// 贴图清单是否有未落盘的改动。
    pins_dirty: bool,
    /// 是否已从磁盘恢复过贴图（只在首帧恢复一次）。
    pins_restored: bool,
}

impl ShotState {
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// 开始一次截图：抓取光标所在显示器（含任务栏），并上传为纹理。
    pub fn start(&mut self, ctx: &egui::Context, save_dir: Option<&str>) -> Result<(), String> {
        if self.active {
            return Ok(());
        }
        let (monitor, scale) = capture::work_area_at_cursor();
        // 选区阶段不冻结屏幕：窗口保持透明，背后画面实时可见
        // （网页/视频继续动，滚轮也能透传滚动）；松手时再抓取选区。
        self.texture = Some(ctx.load_texture(
            "deskneat-screenshot-live",
            egui::ColorImage::from_rgba_unmultiplied([1, 1], &[0, 0, 0, 0]),
            egui::TextureOptions::NEAREST,
        ));
        self.monitor = monitor;
        self.scale = scale.max(1.0);
        self.image = Some(Capture {
            width: monitor.w.max(1) as u32,
            height: monitor.h.max(1) as u32,
            rgba: Vec::new(),
        });
        self.live = true;
        self.live_rect = None;
        self.long_rx = None;
        self.long_busy = false;
        self.long_fit_pending = false;
        self.selection = None;
        self.anchor = None;
        self.dragging = false;
        self.want_focus = true;
        self.active = true;
        self.auto_ocr = false;
        self.ocr_notice = None;
        self.tool = Tool::None;
        self.annos.clear();
        self.draft = None;
        self.drag_start = None;
        self.sel_edit = None;
        self.anno_move = None;
        self.anno_sel = None;
        self.text_at = None;
        self.text_buf.clear();
        self.text_needs_focus = false;
        self.text_target = None;
        self.editing_pin = None;
        self.edit_image_rect = None;
        self.save_dir = save_dir
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        log::info!(
            "开始截图：显示器 {}x{} @ ({}, {})，缩放 {:.2}",
            monitor.w,
            monitor.h,
            monitor.x,
            monitor.y,
            self.scale
        );
        ctx.request_repaint();
        Ok(())
    }

    /// 「截图并识别文字」：选区完成后直接进入识别。
    pub fn start_ocr_mode(
        &mut self,
        ctx: &egui::Context,
        save_dir: Option<&str>,
    ) -> Result<(), String> {
        self.start(ctx, save_dir)?;
        self.auto_ocr = true;
        Ok(())
    }

    pub fn cancel(&mut self) {
        if self.active {
            log::info!("截图已取消");
        }
        self.active = false;
        self.image = None;
        self.live = false;
        self.live_rect = None;
        self.long_rx = None;
        if self.long_busy {
            self.long_cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
            crate::platform::pet::set_cloaked_and_flush(crate::i18n::tr("DeskNeat · 截图"), false);
        }
        self.long_busy = false;
        self.long_fit_pending = false;
        self.uncloak_pending = false;
        // 纹理延后到下一帧释放：本帧仍可能绘制冻结画面。
        self.retired_texture = self.texture.take();
        self.selection = None;
        self.anchor = None;
        self.dragging = false;
        self.want_focus = false;
        self.auto_ocr = false;
        self.tool = Tool::None;
        self.annos.clear();
        self.draft = None;
        self.drag_start = None;
        self.sel_edit = None;
        self.anno_move = None;
        self.anno_sel = None;
        self.text_at = None;
        self.text_buf.clear();
        self.text_target = None;
        self.editing_pin = None;
        self.edit_image_rect = None;
    }

    /// 主程序每帧调用：处理截图 overlay、轮询识别结果并显示结果窗口。
    pub fn show(&mut self, ctx: &egui::Context) -> Option<ShotOutcome> {
        // 上一帧已结束，此时释放延后销毁的截图纹理是安全的。
        if !self.active {
            self.retired_texture = None;
        }
        if !self.pins_restored {
            self.pins_restored = true;
            self.restore_pins(ctx);
        }
        self.poll_ocr(ctx);
        let mut outcome = self.show_overlay(ctx);
        if let Some(o) = self.poll_long_shot(ctx) {
            outcome = Some(o);
        }
        self.show_ocr_window(ctx);
        if let Some(o) = self.show_pins(ctx) {
            outcome = Some(o);
        }
        if let Some(o) = self.show_pin_menu(ctx) {
            outcome = Some(o);
        }
        // 实时选区阶段才把滚轮转给背后窗口；冻结后再转会让人以为画面没滚动。
        crate::platform::pet::set_wheel_passthrough(self.active && self.live);
        if self.pins_dirty {
            self.pins_dirty = false;
            self.save_pin_store();
        }
        if self.retired_texture.is_some() {
            // 保证下一帧一定到来，把纹理真正释放掉。
            ctx.request_repaint();
        }
        outcome
    }

    /// 显示选区 overlay，返回需要提示的结果。
    fn show_overlay(&mut self, ctx: &egui::Context) -> Option<ShotOutcome> {
        if !self.active {
            return None;
        }
        // 图像与纹理需要移交给闭包：闭包内不能再借用 self，否则无法在执行动作时
        // 清理状态。结束后按是否关闭决定放回还是丢弃。
        let Some(image) = self.image.take() else {
            self.cancel();
            return None;
        };
        let Some(texture) = self.texture.take() else {
            self.cancel();
            return None;
        };
        let save_dir = self.save_dir.clone();
        let viewport_id = egui::ViewportId::from_hash_of("deskneat-screenshot");
        let position = egui::pos2(
            self.monitor.x as f32 / self.scale,
            self.monitor.y as f32 / self.scale,
        );
        // 覆盖层按工作区（排除任务栏）铺满，再留 2 个逻辑点余量：
        // 恰好铺满整屏时 DWM 会走全屏/直出路径，透明通道失效变成整屏黑。
        let size = overlay_window_size(self.monitor, self.scale);
        let builder = crate::ui::viewport_builder(true)
            .with_title(crate::i18n::tr("DeskNeat · 截图"))
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top()
            // 创建时不激活，避免抢焦点。
            .with_active(false)
            // 建窗即显示：窗口本身是透明的，首帧就是桌面透过遮罩的样子，不会闪黑屏。
            // （隐藏建窗再 Visible(true) 会让 DWM 重新走一次全屏路径，又变回黑屏。）
            .with_taskbar(false)
            .with_position(position)
            .with_inner_size(size);

        let (img_w, img_h) = (image.width, image.height);
        let monitor_origin = (self.monitor.x as f32, self.monitor.y as f32);
        let win_scale = self.scale.max(1.0);
        let mut outcome: Option<ShotOutcome> = None;
        let mut close = false;
        let mut sel = self.selection;
        let mut anchor = self.anchor;
        let mut dragging = self.dragging;
        let need_focus = self.want_focus;
        self.want_focus = false;
        let auto_ocr = self.auto_ocr;
        let mut new_ocr_rx: Option<Receiver<Result<String, String>>> = None;
        let mut pin_request: Option<(Capture, egui::Pos2, egui::Vec2)> = None;
        // 保存对话框在视口绘制结束后再弹，避免在 egui 帧内重入消息循环。
        let mut save_request: Option<Capture> = None;
        let mut tool = self.tool;
        let mut annos = std::mem::take(&mut self.annos);
        let mut draft = self.draft.take();
        let mut drag_start = self.drag_start;
        let mut text_at = self.text_at;
        let mut text_buf = std::mem::take(&mut self.text_buf);
        let mut text_needs_focus = self.text_needs_focus;
        let mut text_target = self.text_target;
        let mut style = self.style.clone();
        let mut sel_edit = self.sel_edit;
        let mut anno_move = self.anno_move.take();
        let mut anno_sel = self.anno_sel;
        if self.long_fit_pending {
            if let Some(full) = self.last_full {
                self.edit_image_rect = Some(fit_longshot_rect(full, img_w, img_h));
            }
            self.long_fit_pending = false;
        }
        let edit_image_rect = self.edit_image_rect;
        let live = self.live;
        let monitor = self.monitor;
        let live_rect = self.live_rect;
        let long_busy = self.long_busy;
        let mut long_dir = self.long_dir;
        let mut new_long: Option<(PxRect, LongDir)> = None;
        let mut observed_full: Option<egui::Rect> = None;
        // 实时选区阶段松手抓到的画面：闭包内先暂存，绘制结束后替换状态。
        let mut live_capture: Option<(Capture, egui::Rect, PxRect)> = None;
        // 本帧刚从实时选区切成冻结图：窗口仍保持隐形，下一帧画好冻结图再解除。
        let mut live_transition = false;

        ctx.show_viewport_immediate(viewport_id, builder, |ui, _class| {
            // 窗口可能是本帧刚创建的：先装非客户区子类化并去掉标题栏样式，
            // 保证本帧绘制前窗口已不会画出系统标题栏（否则会闪出「DeskNeat · 截图」）。
            // 实时选区阶段同时把滚轮转给背后窗口，方便先滚动网页再截。
            crate::platform::pet::make_borderless_forward_wheel(crate::i18n::tr("DeskNeat · 截图"));
            let full = ui.max_rect();
            observed_full = Some(full);
            // 图像绘制区域：首次截图与窗口等大；再次标注时窗口四周留白，图像内缩。
            let image_rect = edit_image_rect
                .map(|r| r.translate(full.min.to_vec2()))
                .unwrap_or(full);
            let painter = ui.painter().clone();
            // 实时选区阶段没有冻结画面：窗口本身就是透明的，直接让桌面透出来。
            // 不画那张 1×1 占位纹理——首帧纹理还没上传，画它可能被当成整屏黑色。
            if !live {
                painter.image(
                    texture.id(),
                    image_rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
            }
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);

            let to_px = |p: egui::Pos2| -> (f32, f32) {
                let x = (p.x - image_rect.left()) / image_rect.width().max(1.0) * img_w as f32;
                let y = (p.y - image_rect.top()) / image_rect.height().max(1.0) * img_h as f32;
                (x.clamp(0.0, img_w as f32), y.clamp(0.0, img_h as f32))
            };
            let to_p = |p: egui::Pos2| -> P {
                let (x, y) = to_px(p);
                P(x, y)
            };
            let sel_rect_pts = |s: Sel| -> egui::Rect {
                let sx = image_rect.width() / img_w.max(1) as f32;
                let sy = image_rect.height() / img_h.max(1) as f32;
                egui::Rect::from_min_max(
                    egui::pos2(image_rect.left() + s.x0 * sx, image_rect.top() + s.y0 * sy),
                    egui::pos2(image_rect.left() + s.x1 * sx, image_rect.top() + s.y1 * sy),
                )
            };
            // 已有文字被选中时，属性条展示文字样式并直接作用到该标注。
            let selected_text = (if tool == Tool::None { anno_sel } else { None })
                .filter(|i| matches!(annos.get(*i), Some(Anno::Text { .. })));
            // 文字编辑中或选中文字时都显示文字属性条（即使当前是选择工具）。
            let prop_tool = if text_at.is_some() || selected_text.is_some() {
                Tool::Text
            } else {
                tool
            };
            // 底部工具条：优先放在选区下方，空间不足时放上方。
            let bar_rect =
                sel.map(|s| toolbar_rect(sel_rect_pts(s), full, prop_tool, live_rect.is_some()));
            let pointer = ui.input(|i| i.pointer.latest_pos());
            // 下拉框展开时，弹层在工具条之外；此时必须屏蔽选区/标注的裸指针处理。
            let popup_open = ui.ctx().any_popup_open();
            let in_rect = |p: Option<egui::Pos2>, r: Option<egui::Rect>| match (p, r) {
                (Some(p), Some(r)) => r.contains(p),
                _ => false,
            };
            // 工具条实际宽度可能比预估宽（长截图控件、语言切换）；用 egui 自己的
            // 「指针是否落在某个 Area 上」判定兜底，避免点按钮同时触发选区移动。
            let pointer_in_bars =
                in_rect(pointer, bar_rect) || popup_open || ui.ctx().is_pointer_over_egui();
            let map_to_pts = |p: P| -> egui::Pos2 {
                egui::pos2(
                    image_rect.left() + p.0 / img_w.max(1) as f32 * image_rect.width(),
                    image_rect.top() + p.1 / img_h.max(1) as f32 * image_rect.height(),
                )
            };
            let editor_rect =
                text_at.map(|at| text_editor_rect(map_to_pts(at), &text_buf, style.text_size));
            let (pressed, down, released, secondary, escape, enter, dbl) = ui.input(|i| {
                (
                    i.pointer.primary_pressed(),
                    i.pointer.primary_down(),
                    i.pointer.primary_released(),
                    i.pointer.secondary_clicked(),
                    i.key_pressed(egui::Key::Escape),
                    i.key_pressed(egui::Key::Enter),
                    i.pointer
                        .button_double_clicked(egui::PointerButton::Primary),
                )
            });
            let sel_px = sel.and_then(|s| s.pixel_rect(img_w, img_h));
            let clamp_sel = |q: (f32, f32)| -> P {
                if let Some((x, y, w, h)) = sel_px {
                    P(
                        q.0.clamp(x as f32, (x + w) as f32),
                        q.1.clamp(y as f32, (y + h) as f32),
                    )
                } else {
                    P(q.0, q.1)
                }
            };
            let handle_at =
                |p: egui::Pos2, s: Sel| -> Option<Handle> { hit_handle(sel_rect_pts(s), p) };

            // 文字标注提交：Enter 或点击输入框外。提交后同一帧继续处理其它工具，
            // 避免「先文字、再画其他标注」时第一次按下被吞掉。
            let had_editor = text_at.is_some();
            // 点击输入框外提交文字后，本次按下不再触发选区/标注手势。
            let mut swallow_press = false;
            if text_at.is_some() {
                let click_outside = pressed
                    && !pointer_in_bars
                    && pointer.is_some_and(|p| editor_rect.is_none_or(|r| !r.contains(p)));
                if escape || secondary {
                    text_at = None;
                    text_buf.clear();
                    text_target = None;
                } else if enter || click_outside {
                    commit_text_edit(
                        &mut annos,
                        &mut text_target,
                        &mut text_at,
                        &mut text_buf,
                        &style,
                        win_scale,
                    );
                    swallow_press = click_outside;
                }
            }
            if !had_editor && text_at.is_none() && (escape || secondary) && !popup_open {
                close = true;
            }
            if !close && !popup_open && !swallow_press {
                // 锚点缩放优先于任何工具：即使正在使用标注工具，也能拖锚点改尺寸。
                if text_at.is_none() {
                    if pressed && !pointer_in_bars {
                        if let (Some(p), Some(existing)) = (pointer, sel) {
                            if let Some(mode) = handle_at(p, existing) {
                                sel_edit = Some(SelEdit {
                                    mode,
                                    start_sel: existing,
                                    start_pt: to_px(p),
                                });
                            }
                        }
                    }
                    if let Some(edit) = sel_edit {
                        if down {
                            if let Some(p) = pointer {
                                let (px, py) = to_px(p);
                                sel = Some(apply_sel_edit(
                                    edit.start_sel,
                                    edit.mode,
                                    px - edit.start_pt.0,
                                    py - edit.start_pt.1,
                                    img_w,
                                    img_h,
                                ));
                            }
                        }
                        if released {
                            sel_edit = None;
                        }
                    }
                }
                if text_at.is_none() && tool == Tool::None {
                    if pressed && !pointer_in_bars && sel_edit.is_none() && anno_move.is_none() {
                        if let Some(p) = pointer {
                            let pp = to_px(p);
                            // 点中已有标注时拖动它（后可再次调整位置），否则才移动/新建选区。
                            if let Some(idx) =
                                annos.iter().rposition(|a| a.hit(to_p(p), 6.0 * win_scale))
                            {
                                if dbl && matches!(annos[idx], Anno::Text { .. }) {
                                    // 双击已有文字：就地再次编辑，样式同步到属性条。
                                    if let Anno::Text { at, text, .. } = &annos[idx] {
                                        text_at = Some(*at);
                                        text_buf = text.clone();
                                    }
                                    text_target = Some(idx);
                                    style.load_text(&annos[idx], win_scale);
                                    text_needs_focus = true;
                                    anno_sel = None;
                                    anno_move = None;
                                } else {
                                    anno_sel = Some(idx);
                                    if matches!(annos[idx], Anno::Text { .. }) {
                                        // 选中文字后属性条直接改它的样式。
                                        style.load_text(&annos[idx], win_scale);
                                    }
                                    anno_move = Some(AnnoMove {
                                        idx,
                                        start_pt: pp,
                                        orig: annos[idx].clone(),
                                    });
                                }
                            } else {
                                anno_sel = None;
                                if let Some(existing) = sel {
                                    if sel_rect_pts(existing).contains(p) {
                                        sel_edit = Some(SelEdit {
                                            mode: Handle::Move,
                                            start_sel: existing,
                                            start_pt: pp,
                                        });
                                    } else {
                                        anchor = Some(pp);
                                        dragging = true;
                                        sel = None;
                                    }
                                } else {
                                    anchor = Some(pp);
                                    dragging = true;
                                    sel = None;
                                }
                            }
                        }
                    }
                    // 拖动已有标注：按起始点位移整体平移。
                    if anno_move.is_some() {
                        if down {
                            if let (Some(m), Some(p)) = (&anno_move, pointer) {
                                let (px, py) = to_px(p);
                                let moved = m.orig.moved(px - m.start_pt.0, py - m.start_pt.1);
                                if let Some(slot) = annos.get_mut(m.idx) {
                                    *slot = moved;
                                }
                            }
                        }
                        if released {
                            anno_move = None;
                        }
                    }
                    // Delete / Backspace 删除选中的标注。
                    let del = ui.input(|i| {
                        i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace)
                    });
                    if del {
                        if let Some(idx) = anno_sel.take() {
                            if idx < annos.len() {
                                annos.remove(idx);
                            }
                            anno_move = None;
                        }
                    }
                    if sel_edit.is_none() && dragging && down {
                        if let (Some(a), Some(p)) = (anchor, pointer) {
                            sel = Some(Sel::from_points(a, to_px(p)));
                        }
                    }
                    if released {
                        if let Some(s) = sel {
                            if s.w() < 4.0 || s.h() < 4.0 {
                                sel = None;
                            }
                        }
                        dragging = false;
                        anchor = None;
                        if live && !close {
                            // 实时选区：松手时抓取选区（抓取前临时隐形 overlay，避免把
                            // 遮罩/边框截进去）。抓到后下一帧切换为冻结图像进入标注。
                            if let Some(s) = sel {
                                if let Some((x, y, w, h)) = s.pixel_rect(img_w, img_h) {
                                    let abs = PxRect {
                                        x: monitor.x + x as i32,
                                        y: monitor.y + y as i32,
                                        w: w as i32,
                                        h: h as i32,
                                    };
                                    let title = crate::i18n::tr("DeskNeat · 截图");
                                    crate::platform::pet::set_cloaked_and_flush(title, true);
                                    let captured = capture::capture_rect(abs);
                                    match captured {
                                        Ok(part) => {
                                            if auto_ocr && !pointer_in_bars {
                                                match spawn_ocr(part) {
                                                    Ok(rx) => {
                                                        new_ocr_rx = Some(rx);
                                                        outcome = Some(ShotOutcome::OcrStarted);
                                                    }
                                                    Err(e) => outcome = Some(ShotOutcome::Error(e)),
                                                }
                                                close = true;
                                            } else {
                                                // 选区在窗口内的逻辑矩形（相对窗口左上角）。
                                                // 保持隐形，等下一帧把冻结图画好后再解除，
                                                // 避免先闪回一帧实时遮罩。
                                                let ratio = image_rect.width() / img_w as f32;
                                                let sel_pts = egui::Rect::from_min_max(
                                                    image_rect.min + egui::vec2(s.x0, s.y0) * ratio,
                                                    image_rect.min + egui::vec2(s.x1, s.y1) * ratio,
                                                )
                                                .translate(-full.min.to_vec2());
                                                live_capture = Some((part, sel_pts, abs));
                                            }
                                        }
                                        Err(e) => {
                                            crate::platform::pet::set_cloaked_and_flush(
                                                title, false,
                                            );
                                            outcome = Some(ShotOutcome::Error(e.to_string()));
                                        }
                                    }
                                }
                            }
                        } else if auto_ocr && !pointer_in_bars {
                            // 「截图并识别文字」入口：松手即识别，不再等工具条点击。
                            if let Some(s) = sel {
                                if let Some((x, y, w, h)) = s.pixel_rect(img_w, img_h) {
                                    if let Some(part) = image.crop(x, y, w, h) {
                                        match spawn_ocr(part) {
                                            Ok(rx) => {
                                                new_ocr_rx = Some(rx);
                                                outcome = Some(ShotOutcome::OcrStarted);
                                            }
                                            Err(e) => outcome = Some(ShotOutcome::Error(e)),
                                        }
                                        close = true;
                                    }
                                }
                            }
                        }
                    }
                    if enter && !live {
                        if let Some(s) = sel {
                            if let Some((x, y, w, h)) = s.pixel_rect(img_w, img_h) {
                                if let Some(part) = export_region(&image, &annos, x, y, w, h) {
                                    outcome = Some(match write_clipboard(&part) {
                                        Ok(()) => ShotOutcome::Copied,
                                        Err(e) => ShotOutcome::Error(e),
                                    });
                                    close = true;
                                }
                            }
                        }
                    }
                } else if text_at.is_none() {
                    let inside_sel = match (pointer, sel_px) {
                        (Some(p), Some((x, y, w, h))) => {
                            let (px, py) = to_px(p);
                            px >= x as f32
                                && py >= y as f32
                                && px <= (x + w) as f32
                                && py <= (y + h) as f32
                        }
                        _ => false,
                    };
                    if pressed && !pointer_in_bars && inside_sel && sel_edit.is_none() {
                        if let Some(p) = pointer {
                            let q = clamp_sel(to_px(p));
                            match tool {
                                Tool::Text => {
                                    text_at = Some(q);
                                    text_buf.clear();
                                    text_target = None;
                                    text_needs_focus = true;
                                    anno_sel = None;
                                    anno_move = None;
                                }
                                Tool::Number => {
                                    let n = annos
                                        .iter()
                                        .filter(|a| matches!(a, Anno::Number { .. }))
                                        .count() as u32
                                        + 1;
                                    annos.push(Anno::Number {
                                        at: q,
                                        n,
                                        size: style.number_size * win_scale,
                                        color: style.color,
                                        style: style.number_style,
                                    });
                                }
                                Tool::Rect => {
                                    drag_start = Some(q);
                                    draft = Some(Anno::Rect {
                                        a: q,
                                        b: q,
                                        width: style.width * win_scale,
                                        color: style.color,
                                        line: style.line,
                                        fill: style.rect_fill,
                                    });
                                }
                                Tool::Arrow => {
                                    drag_start = Some(q);
                                    draft = Some(Anno::Arrow {
                                        a: q,
                                        b: q,
                                        width: style.width * win_scale,
                                        color: style.color,
                                        line: style.line,
                                        kind: style.arrow,
                                    });
                                }
                                Tool::Mosaic => {
                                    drag_start = Some(q);
                                    draft = Some(Anno::Mosaic {
                                        a: q,
                                        b: q,
                                        block: (style.mosaic_block * win_scale).max(4.0),
                                    });
                                }
                                Tool::Pen => {
                                    drag_start = Some(q);
                                    draft = Some(Anno::Pen {
                                        points: vec![q],
                                        width: style.width * win_scale,
                                        color: style.color,
                                        line: style.line,
                                    });
                                }
                                Tool::None => {}
                            }
                        }
                    }
                    if down {
                        if let (Some(start), Some(p)) = (drag_start, pointer) {
                            let q = clamp_sel(to_px(p));
                            if tool == Tool::Pen {
                                if let Some(Anno::Pen { points, .. }) = &mut draft {
                                    let far = points.last().is_none_or(|l| {
                                        ((l.0 - q.0).powi(2) + (l.1 - q.1).powi(2)).sqrt()
                                            > 2.0 * win_scale
                                    });
                                    if far {
                                        points.push(q);
                                    }
                                }
                            } else if tool == Tool::Rect {
                                draft = Some(Anno::Rect {
                                    a: start,
                                    b: q,
                                    width: style.width * win_scale,
                                    color: style.color,
                                    line: style.line,
                                    fill: style.rect_fill,
                                });
                            } else if tool == Tool::Arrow {
                                draft = Some(Anno::Arrow {
                                    a: start,
                                    b: q,
                                    width: style.width * win_scale,
                                    color: style.color,
                                    line: style.line,
                                    kind: style.arrow,
                                });
                            } else if tool == Tool::Mosaic {
                                draft = Some(Anno::Mosaic {
                                    a: start,
                                    b: q,
                                    block: (style.mosaic_block * win_scale).max(4.0),
                                });
                            }
                        }
                    }
                    if released {
                        if let Some(d) = draft.take() {
                            let keep = match &d {
                                Anno::Rect { a, b, .. } => {
                                    (a.0 - b.0).abs().max((a.1 - b.1).abs()) > 3.0 * win_scale
                                }
                                Anno::Arrow { a, b, .. } => {
                                    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
                                        > 3.0 * win_scale
                                }
                                Anno::Mosaic { a, b, .. } => {
                                    (a.0 - b.0).abs() > 2.0 && (a.1 - b.1).abs() > 2.0
                                }
                                Anno::Pen { points, .. } => points.len() >= 2,
                                _ => true,
                            };
                            if keep {
                                annos.push(d);
                            }
                        }
                        drag_start = None;
                    }
                }
            }

            // 滚轮微调当前工具的主尺寸（对齐 PixPin 的滚轮调笔画粗细习惯）。
            let wheel = ui.input(|i| i.smooth_scroll_delta.y);
            if wheel.abs() > 0.5 && !close && !popup_open && !pointer_in_bars && text_at.is_none() {
                let step = wheel.signum();
                match tool {
                    Tool::Rect | Tool::Arrow | Tool::Pen => {
                        style.width = (style.width + step).clamp(1.0, 30.0);
                    }
                    Tool::Text => {
                        style.text_size = (style.text_size + step).clamp(8.0, 72.0);
                    }
                    Tool::Number => {
                        style.number_size = (style.number_size + step).clamp(8.0, 72.0);
                    }
                    Tool::Mosaic => {
                        style.mosaic_block = (style.mosaic_block + step * 2.0).clamp(4.0, 40.0);
                    }
                    Tool::None => {}
                }
            }

            // 锚点/选区/标注移动的光标反馈。
            if let (Some(p), Some(s)) = (pointer, sel) {
                if !pointer_in_bars {
                    if text_at.is_some() && editor_rect.is_some_and(|r| r.contains(p)) {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
                    } else {
                        let on_anno = tool == Tool::None
                            && annos.iter().any(|a| a.hit(to_p(p), 6.0 * win_scale));
                        let icon = match handle_at(p, s) {
                            Some(Handle::N | Handle::S) => egui::CursorIcon::ResizeVertical,
                            Some(Handle::E | Handle::W) => egui::CursorIcon::ResizeHorizontal,
                            Some(Handle::NE | Handle::SW) => egui::CursorIcon::ResizeNeSw,
                            Some(Handle::NW | Handle::SE) => egui::CursorIcon::ResizeNwSe,
                            Some(Handle::Move) => egui::CursorIcon::Move,
                            None if anno_move.is_some() => egui::CursorIcon::Grabbing,
                            // 选择工具下，点中标注可再次拖动。
                            None if on_anno => egui::CursorIcon::Grab,
                            // 选择工具下，选区内部的按下是整体移动。
                            None if tool == Tool::None && sel_rect_pts(s).contains(p) => {
                                egui::CursorIcon::Move
                            }
                            // 序号工具直接以序号预览代替光标，不显示十字星。
                            None if tool == Tool::Number => egui::CursorIcon::None,
                            None => egui::CursorIcon::Crosshair,
                        };
                        ui.ctx().set_cursor_icon(icon);
                    }
                }
            }

            // 选区外压暗，突出截取范围。
            let dim = egui::Color32::from_black_alpha(118);
            {
                match sel {
                    Some(s) if !close => {
                        let r = sel_rect_pts(s);
                        painter.rect_filled(
                            egui::Rect::from_min_max(
                                image_rect.min,
                                egui::pos2(image_rect.right(), r.top()),
                            ),
                            egui::CornerRadius::ZERO,
                            dim,
                        );
                        painter.rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(image_rect.left(), r.bottom()),
                                image_rect.max,
                            ),
                            egui::CornerRadius::ZERO,
                            dim,
                        );
                        painter.rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(image_rect.left(), r.top()),
                                egui::pos2(r.left(), r.bottom()),
                            ),
                            egui::CornerRadius::ZERO,
                            dim,
                        );
                        painter.rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(r.right(), r.top()),
                                egui::pos2(image_rect.right(), r.bottom()),
                            ),
                            egui::CornerRadius::ZERO,
                            dim,
                        );
                        let accent = egui::Color32::from_rgb(0, 122, 255);
                        painter.rect_stroke(
                            r,
                            egui::CornerRadius::ZERO,
                            egui::Stroke::new(1.5, accent),
                            egui::StrokeKind::Inside,
                        );
                        // 8 个白色圆点控制柄（四角 + 四边中点）。
                        for hp in [
                            r.left_top(),
                            egui::pos2(r.center().x, r.top()),
                            r.right_top(),
                            egui::pos2(r.right(), r.center().y),
                            r.right_bottom(),
                            egui::pos2(r.center().x, r.bottom()),
                            r.left_bottom(),
                            egui::pos2(r.left(), r.center().y),
                        ] {
                            painter.circle_filled(hp, 4.0, egui::Color32::WHITE);
                            painter.circle_stroke(hp, 4.0, egui::Stroke::new(1.5, accent));
                        }
                        let label =
                            format!("{} × {}", (s.w().round() as u32), (s.h().round() as u32));
                        let text_pos = egui::pos2(r.left(), (r.top() - 20.0).max(full.top() + 2.0));
                        let galley = painter.layout_no_wrap(
                            label,
                            egui::FontId::proportional(12.0),
                            egui::Color32::WHITE,
                        );
                        let bg = egui::Rect::from_min_size(
                            text_pos - egui::vec2(4.0, 2.0),
                            galley.size() + egui::vec2(8.0, 4.0),
                        );
                        painter.rect_filled(
                            bg,
                            egui::CornerRadius::same(4),
                            egui::Color32::from_black_alpha(190),
                        );
                        painter.galley(text_pos, galley, egui::Color32::WHITE);
                    }
                    _ => {
                        painter.rect_filled(image_rect, egui::CornerRadius::ZERO, dim);
                    }
                }
            }

            if edit_image_rect.is_none() {
                painter.text(
                    egui::pos2(image_rect.center().x, image_rect.top() + 16.0),
                    egui::Align2::CENTER_TOP,
                    crate::i18n::tr("拖动鼠标选择区域 · 滚轮可滚动背后窗口 · 回车复制 · Esc 取消"),
                    egui::FontId::proportional(13.0),
                    egui::Color32::from_white_alpha(220),
                );
            }

            // 标注预览（真正像素在导出时烘焙）。
            if !close {
                if let Some(s) = sel {
                    let clip = painter.with_clip_rect(sel_rect_pts(s));
                    // 正在编辑的文字由实时输入框绘制，避免旧文字与输入框重叠。
                    for (i, a) in annos.iter().enumerate() {
                        if Some(i) == text_target {
                            continue;
                        }
                        draw_annotation_preview(&clip, a, image_rect, img_w, img_h, &image);
                    }
                    for a in draft.iter() {
                        draw_annotation_preview(&clip, a, image_rect, img_w, img_h, &image);
                    }
                }
            }

            // 选中标注：蓝色虚线框 + 四角方块，提示可拖动 / Delete 删除。
            if !close && tool == Tool::None && text_at.is_none() {
                if let Some(a) = anno_sel.and_then(|i| annos.get(i)) {
                    let (x0, y0, x1, y1) = a.bounds();
                    let r = egui::Rect::from_min_max(map_to_pts(P(x0, y0)), map_to_pts(P(x1, y1)))
                        .intersect(painter.clip_rect());
                    let accent = egui::Color32::from_rgb(0, 122, 255);
                    let edge = |p: egui::Pos2, q: egui::Pos2| {
                        preview_line(&painter, p, q, accent, 1.2, LineStyle::Dashed)
                    };
                    edge(r.left_top(), r.right_top());
                    edge(r.right_top(), r.right_bottom());
                    edge(r.right_bottom(), r.left_bottom());
                    edge(r.left_bottom(), r.left_top());
                    for c in [
                        r.left_top(),
                        r.right_top(),
                        r.right_bottom(),
                        r.left_bottom(),
                    ] {
                        painter.rect_filled(
                            egui::Rect::from_center_size(c, egui::vec2(5.0, 5.0)),
                            egui::CornerRadius::ZERO,
                            accent,
                        );
                    }
                }
            }

            // 序号工具：光标处直接预览下一个序号（不显示十字星）。
            if !close && tool == Tool::Number && text_at.is_none() && !pointer_in_bars {
                if let (Some(p), Some(s)) = (pointer, sel) {
                    if sel_rect_pts(s).contains(p) {
                        let n = annos
                            .iter()
                            .filter(|a| matches!(a, Anno::Number { .. }))
                            .count() as u32
                            + 1;
                        let ghost = Anno::Number {
                            at: clamp_sel(to_px(p)),
                            n,
                            size: style.number_size * win_scale,
                            color: style.color,
                            style: style.number_style,
                        };
                        let clip = painter.with_clip_rect(sel_rect_pts(s));
                        draw_annotation_preview(&clip, &ghost, image_rect, img_w, img_h, &image);
                    }
                }
            }

            // 文字标注输入框：文字按最终样式实时绘制（所见即所得）。
            if let Some(at) = text_at {
                if !close {
                    let font_px = style.text_size.max(8.0);
                    let rect = text_editor_rect(map_to_pts(at), &text_buf, font_px);
                    let col =
                        egui::Color32::from_rgb(style.color[0], style.color[1], style.color[2]);
                    let accent = egui::Color32::from_rgb(0, 122, 255);
                    painter.rect_filled(
                        rect.expand(3.0),
                        egui::CornerRadius::same(6),
                        egui::Color32::from_black_alpha(40),
                    );
                    painter.rect_stroke(
                        rect.expand(3.0),
                        egui::CornerRadius::same(6),
                        egui::Stroke::new(1.2, accent),
                        egui::StrokeKind::Inside,
                    );
                    let bold = style.text_bold;
                    let font_id = egui::FontId::proportional(font_px);
                    let (italic, underline) = (style.text_italic, style.text_underline);
                    let mut layouter =
                        |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap_width: f32| {
                            let mut job = egui::text::LayoutJob::default();
                            job.wrap.max_width = wrap_width;
                            job.append(
                                buf.as_str(),
                                0.0,
                                egui::TextFormat {
                                    font_id: font_id.clone(),
                                    color: col,
                                    italics: italic,
                                    underline: if underline {
                                        egui::Stroke::new(1.0, col)
                                    } else {
                                        egui::Stroke::NONE
                                    },
                                    ..Default::default()
                                },
                            );
                            ui.ctx().fonts_mut(|f| f.layout_job(job))
                        };
                    let out = ui
                        .scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                            ui.style_mut().visuals.text_cursor.stroke =
                                egui::Stroke::new(1.4, egui::Color32::WHITE);
                            egui::TextEdit::singleline(&mut text_buf)
                                .id(egui::Id::unique("deskneat-shot-text"))
                                .hint_text(crate::i18n::tr("输入文字"))
                                .frame(egui::Frame::NONE)
                                .margin(egui::Margin::ZERO)
                                .desired_width(rect.width())
                                .text_color(col)
                                .font(font_id.clone())
                                .layouter(&mut layouter)
                                .show(ui)
                        })
                        .inner;
                    if text_needs_focus {
                        out.response.request_focus();
                        text_needs_focus = false;
                    }
                    // TextEdit 不支持加粗：再叠一层轻微偏移的字形模拟粗体（与导出预览一致）。
                    if bold {
                        painter.galley(
                            out.galley_pos + egui::vec2(0.7, 0.0),
                            out.galley.clone(),
                            col,
                        );
                    }
                }
            }

            // PixPin 风格的单条工具条：左侧标注工具，右侧导出与取消。
            if let (Some(s), Some(tr), false) = (sel, bar_rect, dragging) {
                if !close {
                    egui::Area::new(egui::Id::unique("deskneat-shot-toolbar"))
                        .fixed_pos(tr.min)
                        .order(egui::Order::Foreground)
                        .show(ui.ctx(), |ui| {
                            egui::Frame::new()
                                .fill(egui::Color32::from_rgba_unmultiplied(24, 26, 30, 242))
                                .inner_margin(egui::Margin::symmetric(5, 4))
                                .corner_radius(egui::CornerRadius::same(10))
                                .stroke(egui::Stroke::new(1.0, egui::Color32::from_white_alpha(26)))
                                .show(ui, |ui| {
                                    ui.vertical(|ui| {
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing = egui::vec2(2.0, 0.0);
                                            // 长截图：方向下拉 + 自动滚动拼接。
                                            // 以当前选区为准换算回屏幕物理矩形（支持选区内缩/裁剪）。
                                            let long_rect = match (live_rect, sel) {
                                                (Some(base), Some(s)) => s
                                                    .pixel_rect(img_w, img_h)
                                                    .map(|(x, y, w, h)| PxRect {
                                                        x: base.x + x as i32,
                                                        y: base.y + y as i32,
                                                        w: w as i32,
                                                        h: h as i32,
                                                    }),
                                                _ => None,
                                            };
                                            if let Some(rect) = long_rect {
                                                if long_busy {
                                                    ui.add(egui::Spinner::new().size(14.0));
                                                    ui.label(
                                                        egui::RichText::new(crate::i18n::tr(
                                                            "滚动截图中…",
                                                        ))
                                                        .size(12.0),
                                                    );
                                                } else {
                                                    egui::ComboBox::from_id_salt(
                                                        "deskneat-long-dir",
                                                    )
                                                    .width(58.0)
                                                    .selected_text(match long_dir {
                                                        LongDir::Vertical => {
                                                            crate::i18n::tr("纵向")
                                                        }
                                                        LongDir::Horizontal => {
                                                            crate::i18n::tr("横向")
                                                        }
                                                    })
                                                    .show_ui(ui, |ui| {
                                                        ui.selectable_value(
                                                            &mut long_dir,
                                                            LongDir::Vertical,
                                                            crate::i18n::tr("纵向"),
                                                        );
                                                        ui.selectable_value(
                                                            &mut long_dir,
                                                            LongDir::Horizontal,
                                                            crate::i18n::tr("横向"),
                                                        );
                                                    });
                                                    if icon_button(
                                                        ui,
                                                        Icon::Long,
                                                        false,
                                                        crate::i18n::tr("长截图（自动滚动拼接）"),
                                                    )
                                                    .clicked()
                                                    {
                                                        new_long = Some((rect, long_dir));
                                                    }
                                                }
                                                ui.separator();
                                            }
                                            let mut pick =
                                            |ui: &mut egui::Ui, t: Tool, icon: Icon, tip: &str| {
                                                if icon_button(ui, icon, tool == t, tip).clicked() {
                                                    if tool != t {
                                                        // 切换工具前先提交正在输入的文字，
                                                        // 避免残留输入框吞掉后续标注手势。
                                                        commit_text_edit(
                                                            &mut annos,
                                                            &mut text_target,
                                                            &mut text_at,
                                                            &mut text_buf,
                                                            &style,
                                                            win_scale,
                                                        );
                                                        text_at = None;
                                                        text_buf.clear();
                                                        // 清掉半途手势，避免切换工具后卡住。
                                                        sel_edit = None;
                                                        anno_move = None;
                                                        drag_start = None;
                                                        draft = None;
                                                    }
                                                    tool = t;
                                                }
                                            };
                                            pick(
                                                ui,
                                                Tool::None,
                                                Icon::Select,
                                                crate::i18n::tr("选择"),
                                            );
                                            pick(
                                                ui,
                                                Tool::Rect,
                                                Icon::Rect,
                                                crate::i18n::tr("矩形"),
                                            );
                                            pick(ui, Tool::Pen, Icon::Pen, crate::i18n::tr("画笔"));
                                            pick(
                                                ui,
                                                Tool::Arrow,
                                                Icon::Arrow,
                                                crate::i18n::tr("箭头"),
                                            );
                                            pick(
                                                ui,
                                                Tool::Text,
                                                Icon::Text,
                                                crate::i18n::tr("文字"),
                                            );
                                            pick(
                                                ui,
                                                Tool::Number,
                                                Icon::Number,
                                                crate::i18n::tr("序号"),
                                            );
                                            pick(
                                                ui,
                                                Tool::Mosaic,
                                                Icon::Mosaic,
                                                crate::i18n::tr("马赛克"),
                                            );
                                            ui.separator();
                                            if icon_button(
                                                ui,
                                                Icon::Undo,
                                                false,
                                                crate::i18n::tr("撤销"),
                                            )
                                            .clicked()
                                            {
                                                annos.pop();
                                            }
                                            ui.separator();
                                            if icon_button(
                                                ui,
                                                Icon::Copy,
                                                false,
                                                crate::i18n::tr("复制"),
                                            )
                                            .clicked()
                                            {
                                                if let Some((x, y, w, h)) =
                                                    s.pixel_rect(img_w, img_h)
                                                {
                                                    commit_text_edit(
                                                        &mut annos,
                                                        &mut text_target,
                                                        &mut text_at,
                                                        &mut text_buf,
                                                        &style,
                                                        win_scale,
                                                    );
                                                    if let Some(part) =
                                                        export_region(&image, &annos, x, y, w, h)
                                                    {
                                                        outcome =
                                                            Some(match write_clipboard(&part) {
                                                                Ok(()) => ShotOutcome::Copied,
                                                                Err(e) => ShotOutcome::Error(e),
                                                            });
                                                        close = true;
                                                    }
                                                }
                                            }
                                            if icon_button(
                                                ui,
                                                Icon::Save,
                                                false,
                                                crate::i18n::tr("保存"),
                                            )
                                            .clicked()
                                            {
                                                if let Some((x, y, w, h)) =
                                                    s.pixel_rect(img_w, img_h)
                                                {
                                                    commit_text_edit(
                                                        &mut annos,
                                                        &mut text_target,
                                                        &mut text_at,
                                                        &mut text_buf,
                                                        &style,
                                                        win_scale,
                                                    );
                                                    if let Some(part) =
                                                        export_region(&image, &annos, x, y, w, h)
                                                    {
                                                        // 弹「另存为」对话框选择保存位置。
                                                        save_request = Some(part);
                                                    }
                                                }
                                            }
                                            if icon_button(
                                                ui,
                                                Icon::Pin,
                                                false,
                                                crate::i18n::tr("贴图"),
                                            )
                                            .clicked()
                                            {
                                                if let Some((x, y, w, h)) =
                                                    s.pixel_rect(img_w, img_h)
                                                {
                                                    commit_text_edit(
                                                        &mut annos,
                                                        &mut text_target,
                                                        &mut text_at,
                                                        &mut text_buf,
                                                        &style,
                                                        win_scale,
                                                    );
                                                    if let Some(part) =
                                                        export_region(&image, &annos, x, y, w, h)
                                                    {
                                                        let img_off = image_rect.min - full.min;
                                                        let pos = egui::pos2(
                                                            monitor_origin.0 / win_scale
                                                                + img_off.x
                                                                + x as f32 / win_scale,
                                                            monitor_origin.1 / win_scale
                                                                + img_off.y
                                                                + y as f32 / win_scale,
                                                        );
                                                        let size = egui::vec2(
                                                            w as f32 / win_scale,
                                                            h as f32 / win_scale,
                                                        );
                                                        pin_request = Some((part, pos, size));
                                                        close = true;
                                                    }
                                                }
                                            }
                                            if icon_button(
                                                ui,
                                                Icon::Ocr,
                                                false,
                                                crate::i18n::tr("识别文字"),
                                            )
                                            .clicked()
                                            {
                                                if let Some((x, y, w, h)) =
                                                    s.pixel_rect(img_w, img_h)
                                                {
                                                    if let Some(part) = image.crop(x, y, w, h) {
                                                        match spawn_ocr(part) {
                                                            Ok(rx) => {
                                                                new_ocr_rx = Some(rx);
                                                                outcome =
                                                                    Some(ShotOutcome::OcrStarted);
                                                            }
                                                            Err(e) => {
                                                                outcome =
                                                                    Some(ShotOutcome::Error(e))
                                                            }
                                                        }
                                                        close = true;
                                                    }
                                                }
                                            }
                                            ui.separator();
                                            if icon_button(
                                                ui,
                                                Icon::Close,
                                                false,
                                                crate::i18n::tr("取消"),
                                            )
                                            .clicked()
                                            {
                                                close = true;
                                            }
                                        });
                                        if prop_tool != Tool::None {
                                            ui.add_space(3.0);
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing =
                                                    egui::vec2(6.0, 0.0);
                                                property_row(ui, prop_tool, &mut style);
                                            });
                                        }
                                    });
                                });
                        });
                }
            }
        });

        // 选中文字时，属性条上的样式修改立即写回该标注（无需再次进入编辑）。
        if !close && text_at.is_none() && tool == Tool::None {
            if let Some(idx) = anno_sel {
                if let Some(anno) = annos.get_mut(idx) {
                    style.apply_to_text(anno, win_scale);
                }
            }
        }

        self.selection = sel;
        self.anchor = anchor;
        self.dragging = dragging;
        if let Some(rx) = new_ocr_rx {
            self.ocr_rx = Some(rx);
            self.ocr_busy = true;
            log::info!("文字识别任务已开始");
        }
        if let Some((part, pos, size)) = pin_request {
            self.add_pin(ctx, part, pos, size);
            outcome = Some(ShotOutcome::Pinned);
        }
        if let Some((cap, edit_rect, abs)) = live_capture {
            // 实时选区已抓成静止图像：下一帧起按冻结图走标注流程，图像正好压在选区上，
            // 选区外仍是实时画面，不会整屏卡住。
            let (cw, ch) = (cap.width, cap.height);
            let color =
                egui::ColorImage::from_rgba_unmultiplied([cw as usize, ch as usize], &cap.rgba);
            self.texture =
                Some(ctx.load_texture("deskneat-screenshot", color, egui::TextureOptions::NEAREST));
            self.image = Some(cap);
            self.selection = Some(Sel {
                x0: 0.0,
                y0: 0.0,
                x1: cw as f32,
                y1: ch as f32,
            });
            self.edit_image_rect = Some(edit_rect);
            self.live = false;
            self.live_rect = Some(abs);
            self.long_fit_pending = false;
            self.want_focus = false;
            self.tool = tool;
            self.annos = annos;
            self.draft = draft;
            self.drag_start = drag_start;
            self.text_at = text_at;
            self.text_buf = text_buf;
            self.text_needs_focus = text_needs_focus;
            self.text_target = text_target;
            self.retired_texture = Some(texture);
            self.uncloak_pending = true;
            live_transition = true;
            ctx.request_repaint();
        } else if close {
            // 从贴图再次编辑后重新贴图：旧贴图由新贴图替代。
            if matches!(&outcome, Some(ShotOutcome::Pinned)) {
                if let Some(id) = self.editing_pin {
                    if let Some(pin) = self.pins.iter().find(|p| p.id == id) {
                        let meta = pin.meta();
                        self.push_pin_history(meta);
                    }
                    self.pins.retain(|p| p.id != id);
                    self.pins_dirty = true;
                }
            }
            self.cancel();
            // 本帧 overlay 已用这张纹理绘制过；立即释放会导致本帧绘制缺纹理
            // （截图整块消失 = 闪屏），留到下一帧再释放。
            self.retired_texture = Some(texture);
        } else {
            self.image = Some(image);
            self.texture = Some(texture);
            self.want_focus = false;
            self.tool = tool;
            self.annos = annos;
            self.draft = draft;
            self.drag_start = drag_start;
            self.text_at = text_at;
            self.text_buf = text_buf;
            self.text_needs_focus = text_needs_focus;
            self.text_target = text_target;
        }
        if let Some(part) = save_request {
            // 「另存为」对话框：成功才关闭截图界面，取消则原样返回。
            match save_png_dialog(
                &part,
                save_dir.as_deref(),
                crate::i18n::tr("DeskNeat · 截图"),
            ) {
                Ok(Some(path)) => {
                    outcome = Some(ShotOutcome::Saved(path));
                    self.cancel();
                }
                Ok(None) => {
                    ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Focus);
                    ctx.request_repaint();
                }
                Err(e) => outcome = Some(ShotOutcome::Error(e)),
            }
        }
        if need_focus {
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Focus);
        }
        self.style = style;
        if !close {
            self.sel_edit = sel_edit;
            self.anno_move = anno_move;
            self.anno_sel = anno_sel;
        }
        if let Some(f) = observed_full {
            self.last_full = Some(f);
        }
        self.long_dir = long_dir;
        if let Some((rect, dir)) = new_long {
            self.start_long_shot(ctx, rect, dir);
        }
        if self.uncloak_pending && !live_transition {
            // 长截图结果/实时选区冻结图已在本帧画好（此前窗口一直 DWM 隐形），现在解除。
            crate::platform::pet::set_cloaked_and_flush(crate::i18n::tr("DeskNeat · 截图"), false);
            self.uncloak_pending = false;
        }
        if self.ocr_rx.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
        outcome
    }

    /// 新建一张贴图；超过上限时丢弃最早的一张。
    fn add_pin(&mut self, ctx: &egui::Context, image: Capture, pos: egui::Pos2, size: egui::Vec2) {
        while self.pins.len() >= MAX_PINS {
            if let Some(old) = self.pins.first() {
                let meta = old.meta();
                self.push_pin_history(meta);
            }
            self.pins.remove(0);
        }
        let color = egui::ColorImage::from_rgba_unmultiplied(
            [image.width as usize, image.height as usize],
            &image.rgba,
        );
        self.next_pin_id = self.next_pin_id.wrapping_add(1);
        let texture = ctx.load_texture(
            format!("deskneat-pin-{}", self.next_pin_id),
            color,
            egui::TextureOptions::LINEAR,
        );
        log::info!(
            "已贴图 {}×{} @ ({:.0}, {:.0})",
            image.width,
            image.height,
            pos.x,
            pos.y
        );
        write_pin_image(self.next_pin_id, &image);
        self.pins.push(Pin {
            id: self.next_pin_id,
            texture,
            image,
            pos,
            size,
            base: size,
            locked: false,
            topmost: true,
            fresh: true,
        });
        self.pins_dirty = true;
        ctx.request_repaint();
    }

    /// 显示所有贴图窗口：拖动移动、滚轮/右下角缩放、右键菜单与快捷键。
    fn show_pins(&mut self, ctx: &egui::Context) -> Option<ShotOutcome> {
        if self.pins.is_empty() {
            return None;
        }
        let save_dir = self.save_dir.clone();
        let mut actions: Vec<(u64, PinAction)> = Vec::new();
        let mut outcome: Option<ShotOutcome> = None;
        let mut dismiss_menu = false;
        let mut geometry_dirty = false;
        for pin in &mut self.pins {
            let pin_id = pin.id;
            let viewport_id = egui::ViewportId::from_hash_of(("deskneat-pin", pin_id));
            let mut builder = crate::ui::viewport_builder(true)
                .with_title(crate::i18n::tr("DeskNeat · 贴图"))
                .with_decorations(false)
                .with_resizable(false)
                .with_window_level(if pin.topmost {
                    egui::WindowLevel::AlwaysOnTop
                } else {
                    egui::WindowLevel::Normal
                })
                .with_taskbar(false)
                .with_visible(true)
                // 建窗时不激活：首帧激活会让 DWM 重画窗口框/标题栏。绘制完首帧再显式 Focus。
                .with_active(false)
                .with_inner_size(pin.size);
            if pin.fresh {
                builder = builder.with_position(pin.pos);
            }
            let fresh = pin.fresh;
            let tex_id = pin.texture.id();
            let base = pin.base;
            let pin_pos = pin.pos;
            let locked = pin.locked;
            let mut size = pin.size;
            let mut live_pos: Option<egui::Pos2> = None;
            let mut action: Option<PinAction> = None;
            ctx.show_viewport_immediate(viewport_id, builder, |ui, _class| {
                if fresh {
                    // 新贴图窗口本帧才创建：先装 NC 子类化/去边框，避免激活时闪出标题栏。
                    crate::platform::pet::make_borderless(crate::i18n::tr("DeskNeat · 贴图"));
                }
                // 窗口被系统拖动后会改变实际位置，回读以保持 pos 与界面一致。
                live_pos = ui.input(|i| i.viewport().inner_rect.map(|r| r.min));
                let full = ui.max_rect();
                let painter = ui.painter().clone();
                painter.image(
                    tex_id,
                    full,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
                painter.rect_stroke(
                    full,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(1.0, egui::Color32::from_white_alpha(60)),
                    egui::StrokeKind::Inside,
                );
                if locked {
                    // 左上角锁形标记，提示当前不可拖动。
                    let badge = egui::Rect::from_min_size(
                        full.min + egui::vec2(4.0, 4.0),
                        egui::vec2(18.0, 18.0),
                    );
                    painter.rect_filled(
                        badge,
                        egui::CornerRadius::same(4),
                        egui::Color32::from_black_alpha(150),
                    );
                    let c = badge.center();
                    painter.rect_filled(
                        egui::Rect::from_center_size(
                            c + egui::vec2(0.0, 2.0),
                            egui::vec2(7.0, 6.0),
                        ),
                        egui::CornerRadius::same(1),
                        egui::Color32::WHITE,
                    );
                    painter.circle_stroke(
                        c + egui::vec2(0.0, -3.0),
                        3.0,
                        egui::Stroke::new(1.4, egui::Color32::WHITE),
                    );
                }
                // 右下角缩放手柄。
                let handle = egui::Rect::from_min_max(
                    egui::pos2(full.right() - 16.0, full.bottom() - 16.0),
                    full.max,
                );
                let resize = ui.interact(
                    handle,
                    egui::Id::unique(("deskneat-pin-resize", pin_id)),
                    egui::Sense::drag(),
                );
                if resize.hovered() && !locked {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeNwSe);
                }
                let drag = ui.interact(
                    full,
                    egui::Id::unique(("deskneat-pin-drag", pin_id)),
                    egui::Sense::click_and_drag(),
                );
                if drag.drag_started() && !locked && !resize.hovered() {
                    ui.ctx()
                        .send_viewport_cmd_to(viewport_id, egui::ViewportCommand::StartDrag);
                }
                // 键盘快捷键。
                let (escape, space, key_t, key_l, key_o, copy, save, close_req) = ui.input(|i| {
                    (
                        i.key_pressed(egui::Key::Escape),
                        i.key_pressed(egui::Key::Space),
                        i.key_pressed(egui::Key::T),
                        i.key_pressed(egui::Key::L),
                        i.key_pressed(egui::Key::O),
                        i.modifiers.ctrl && i.key_pressed(egui::Key::C),
                        i.modifiers.ctrl && i.key_pressed(egui::Key::S),
                        i.viewport().close_requested(),
                    )
                });
                if (escape || close_req) && !locked {
                    action = Some(PinAction::Close);
                } else if copy {
                    action = Some(PinAction::Copy);
                } else if save {
                    action = Some(PinAction::Save);
                } else if space {
                    action = Some(PinAction::Edit);
                } else if key_o {
                    action = Some(PinAction::Ocr);
                } else if key_t {
                    action = Some(PinAction::ToggleTop);
                } else if key_l {
                    action = Some(PinAction::ToggleLock);
                }
                if !locked
                    && ui.input(|i| {
                        i.pointer
                            .button_double_clicked(egui::PointerButton::Primary)
                    })
                {
                    action = Some(PinAction::Close);
                }
                // 右键：在独立视口弹出菜单（贴图窗口太小，放不下菜单）。
                if drag.clicked() {
                    dismiss_menu = true;
                }
                if drag.secondary_clicked() {
                    let local = ui
                        .input(|i| i.pointer.interact_pos())
                        .unwrap_or(full.center());
                    action = Some(PinAction::OpenMenu(pin_pos + local.to_vec2()));
                }
                // 滚轮缩放（锁定时忽略）。
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if !locked && scroll.abs() > 0.1 && ui.rect_contains_pointer(full) {
                    let factor = (1.0 + scroll * 0.0015).clamp(0.8, 1.25);
                    let aspect = if base.y > 0.0 { base.x / base.y } else { 1.0 };
                    let w = (size.x * factor).clamp(40.0, 4000.0);
                    size = egui::vec2(w, (w / aspect.max(0.05)).clamp(40.0, 4000.0));
                }
                // 右下角拖拽缩放（保持宽高比）。
                if !locked && (resize.dragged() || resize.drag_started()) {
                    let start_id = egui::Id::unique(("deskneat-pin-resize-start", pin_id));
                    if resize.drag_started() {
                        ui.ctx().data_mut(|d| d.insert_temp(start_id, size));
                    }
                    let start = ui
                        .ctx()
                        .data(|d| d.get_temp::<egui::Vec2>(start_id))
                        .unwrap_or(size);
                    let delta = resize.drag_delta();
                    let aspect = if base.y > 0.0 { base.x / base.y } else { 1.0 };
                    let dw = if delta.x.abs() >= (delta.y * aspect).abs() {
                        delta.x
                    } else {
                        delta.y * aspect
                    };
                    let w = (start.x + dw).clamp(40.0, 4000.0);
                    size = egui::vec2(w, (w / aspect.max(0.05)).clamp(40.0, 4000.0));
                    ui.ctx().request_repaint();
                }
                // 右上角关闭按钮（悬停时显示；锁定时不显示，需先解锁）。
                if !locked {
                    let btn = egui::Rect::from_min_size(
                        egui::pos2(full.right() - 24.0, full.top() + 4.0),
                        egui::vec2(20.0, 20.0),
                    );
                    let close_resp = ui.interact(
                        btn,
                        egui::Id::unique(("deskneat-pin-close", pin_id)),
                        egui::Sense::click(),
                    );
                    if close_resp.hovered() || close_resp.clicked() {
                        painter.rect_filled(
                            btn,
                            egui::CornerRadius::same(10),
                            egui::Color32::from_black_alpha(170),
                        );
                        painter.text(
                            btn.center(),
                            egui::Align2::CENTER_CENTER,
                            "×",
                            egui::FontId::proportional(15.0),
                            egui::Color32::WHITE,
                        );
                        if close_resp.clicked() {
                            action = Some(PinAction::Close);
                        }
                    }
                }
            });
            if let Some(p) = live_pos {
                if (p - pin.pos).length() > 0.5 {
                    pin.pos = p;
                    geometry_dirty = true;
                }
            }
            pin.fresh = false;
            if fresh {
                // 首帧已绘制：再激活窗口，让空格 / Esc 等快捷键立即可用。
                ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Focus);
            }
            if (size - pin.size).length() > 0.5 {
                pin.size = size;
                ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::InnerSize(size));
                geometry_dirty = true;
            }
            if let Some(a) = action {
                actions.push((pin_id, a));
            }
        }
        if geometry_dirty {
            self.pins_dirty = true;
        }
        // 已有窗口的样式兜底（新窗口已在首帧闭包开头处理）。
        crate::platform::pet::make_borderless(crate::i18n::tr("DeskNeat · 贴图"));
        if dismiss_menu {
            self.pin_menu = None;
        }
        for (id, action) in actions {
            if let Some(o) = self.apply_pin_action(ctx, id, action, save_dir.as_deref()) {
                outcome = Some(o);
            }
        }
        outcome
    }

    /// 执行贴图菜单/快捷键动作。
    fn apply_pin_action(
        &mut self,
        ctx: &egui::Context,
        id: u64,
        action: PinAction,
        save_dir: Option<&Path>,
    ) -> Option<ShotOutcome> {
        let viewport_id = egui::ViewportId::from_hash_of(("deskneat-pin", id));
        match action {
            PinAction::Close => {
                // 锁定状态下任何关闭入口都不生效，必须先解锁。
                if self.pins.iter().any(|p| p.id == id && p.locked) {
                    log::info!("贴图 {id} 已锁定，忽略关闭请求");
                    ctx.request_repaint();
                    return None;
                }
                // 关闭的贴图进入历史（保留像素），可用托盘/热键恢复。
                if let Some(pin) = self.pins.iter().find(|p| p.id == id) {
                    let meta = pin.meta();
                    self.push_pin_history(meta);
                }
                self.pins.retain(|p| p.id != id);
                self.pins_dirty = true;
                log::info!("贴图已关闭：{id}");
                ctx.request_repaint();
                None
            }
            PinAction::ToggleTop => {
                if let Some(pin) = self.pins.iter_mut().find(|p| p.id == id) {
                    pin.topmost = !pin.topmost;
                    let level = if pin.topmost {
                        egui::WindowLevel::AlwaysOnTop
                    } else {
                        egui::WindowLevel::Normal
                    };
                    ctx.send_viewport_cmd_to(
                        viewport_id,
                        egui::ViewportCommand::WindowLevel(level),
                    );
                    log::info!("贴图 {id} 置顶：{}", pin.topmost);
                }
                self.pins_dirty = true;
                ctx.request_repaint();
                None
            }
            PinAction::ToggleLock => {
                if let Some(pin) = self.pins.iter_mut().find(|p| p.id == id) {
                    pin.locked = !pin.locked;
                    log::info!("贴图 {id} 锁定：{}", pin.locked);
                }
                self.pins_dirty = true;
                ctx.request_repaint();
                None
            }
            PinAction::Copy => {
                let image = self.pins.iter().find(|p| p.id == id).map(|p| &p.image)?;
                Some(match write_clipboard(image) {
                    Ok(()) => ShotOutcome::Copied,
                    Err(e) => ShotOutcome::Error(e),
                })
            }
            PinAction::Save => {
                let image = self.pins.iter().find(|p| p.id == id).map(|p| &p.image)?;
                // 弹「另存为」对话框选择保存位置；取消时不提示。
                match save_png_dialog(image, save_dir, crate::i18n::tr("DeskNeat · 贴图")) {
                    Ok(Some(path)) => Some(ShotOutcome::Saved(path)),
                    Ok(None) => None,
                    Err(e) => Some(ShotOutcome::Error(e)),
                }
            }
            PinAction::Ocr => {
                let image = self
                    .pins
                    .iter()
                    .find(|p| p.id == id)
                    .map(|p| p.image.clone())?;
                match spawn_ocr(image) {
                    Ok(rx) => {
                        self.ocr_rx = Some(rx);
                        self.ocr_busy = true;
                        log::info!("贴图文字识别任务已开始");
                        Some(ShotOutcome::OcrStarted)
                    }
                    Err(e) => Some(ShotOutcome::Error(e)),
                }
            }
            PinAction::Edit => {
                self.reenter_pin_edit(ctx, id);
                None
            }
            PinAction::OpenMenu(click) => {
                let (pin_pos, pin_size) = self
                    .pins
                    .iter()
                    .find(|p| p.id == id)
                    .map(|p| (p.pos, p.size))
                    .unwrap_or((click, egui::Vec2::ZERO));
                let pos = place_pin_menu(pin_pos, pin_size, click);
                match self.pin_menu.as_mut() {
                    // 同一贴图再次右键：只挪位置，保持已显示的窗口，避免重新隐藏闪一下。
                    Some(menu) if menu.pin_id == id => menu.pos = pos,
                    _ => {
                        self.pin_menu = Some(PinMenu {
                            pin_id: id,
                            pos,
                            frames: 0,
                            focused_once: false,
                        });
                    }
                }
                ctx.request_repaint();
                None
            }
        }
    }

    /// 从贴图重新进入标注编辑：把贴图像素灌回 overlay。
    fn reenter_pin_edit(&mut self, ctx: &egui::Context, id: u64) {
        let Some(pin) = self.pins.iter().find(|p| p.id == id) else {
            return;
        };
        let image = pin.image.clone();
        let pos = pin.pos;
        let screen = pin.size;
        let scale = (image.width as f32 / screen.x.max(1.0)).max(1.0);
        // 工具条最大 640×70：给图像四周留出空白，保证工具条落在贴图外面。
        let (mon, dpi) = capture::monitor_at_cursor();
        let dpi = dpi.max(1.0);
        let mon_l = mon.x as f32 / dpi;
        let mon_t = mon.y as f32 / dpi;
        let mon_r = (mon.x + mon.w) as f32 / dpi;
        let mon_b = (mon.y + mon.h) as f32 / dpi;
        let side = ((640.0 - screen.x) / 2.0 + 8.0).max(24.0);
        let vert = 84.0;
        let win_w = (screen.x + side * 2.0)
            .min((mon_r - mon_l).max(screen.x))
            .max(screen.x);
        let win_h = (screen.y + vert * 2.0)
            .min((mon_b - mon_t).max(screen.y))
            .max(screen.y);
        let win_x = (pos.x - side).clamp(mon_l, (mon_r - win_w).max(mon_l));
        let win_y = (pos.y - vert).clamp(mon_t, (mon_b - win_h).max(mon_t));
        let img_off = egui::pos2(pos.x - win_x, pos.y - win_y);
        let monitor = PxRect {
            x: (win_x * scale).round() as i32,
            y: (win_y * scale).round() as i32,
            w: (win_w * scale).round().max(1.0) as i32,
            h: (win_h * scale).round().max(1.0) as i32,
        };
        let color = egui::ColorImage::from_rgba_unmultiplied(
            [image.width as usize, image.height as usize],
            &image.rgba,
        );
        self.texture =
            Some(ctx.load_texture("deskneat-screenshot", color, egui::TextureOptions::NEAREST));
        self.selection = Some(Sel {
            x0: 0.0,
            y0: 0.0,
            x1: image.width as f32,
            y1: image.height as f32,
        });
        self.image = Some(image);
        self.monitor = monitor;
        self.scale = scale;
        self.live = false;
        self.live_rect = None;
        self.long_busy = false;
        self.long_rx = None;
        self.long_fit_pending = false;
        self.edit_image_rect = Some(egui::Rect::from_min_size(img_off, screen));
        self.anchor = None;
        self.dragging = false;
        self.want_focus = true;
        self.active = true;
        self.auto_ocr = false;
        self.ocr_notice = None;
        self.tool = Tool::None;
        self.annos.clear();
        self.draft = None;
        self.drag_start = None;
        self.sel_edit = None;
        self.anno_move = None;
        self.anno_sel = None;
        self.text_at = None;
        self.text_buf.clear();
        self.text_needs_focus = false;
        self.text_target = None;
        self.editing_pin = Some(id);
        log::info!("贴图 {id} 再次进入编辑");
        ctx.request_repaint();
    }

    /// 显示贴图右键菜单（独立小窗口，失焦 / Esc 关闭）。
    fn show_pin_menu(&mut self, ctx: &egui::Context) -> Option<ShotOutcome> {
        let menu = self.pin_menu.as_ref()?;
        let pin_id = menu.pin_id;
        let pos = menu.pos;
        let frames = menu.frames;
        let mut got_focus = menu.focused_once;
        let Some(pin) = self.pins.iter().find(|p| p.id == pin_id) else {
            self.pin_menu = None;
            return None;
        };
        let (locked, topmost) = (pin.locked, pin.topmost);
        let viewport_id = egui::ViewportId::from_hash_of(("deskneat-pin-menu", pin_id));
        let builder = crate::ui::viewport_builder(true)
            .with_title(crate::i18n::tr("DeskNeat · 贴图菜单"))
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_active(false)
            // 同上：immediate viewport 不能以隐藏状态创建，否则 eframe 跳过整帧、
            // `show_viewport_immediate` 直接 panic。首帧画好后再显式显示/聚焦。
            .with_visible(true)
            .with_position(pos)
            .with_inner_size([PIN_MENU_W, PIN_MENU_H]);
        let mut action: Option<PinAction> = None;
        let mut close = false;
        ctx.show_viewport_immediate(viewport_id, builder, |ui, _class| {
            // 首帧窗口刚创建：先装 NC 子类化/去边框，再做首帧隐形，避免闪出标题栏/空白表面。
            crate::platform::pet::make_borderless(crate::i18n::tr("DeskNeat · 贴图菜单"));
            if frames == 0 {
                crate::platform::pet::set_cloaked(crate::i18n::tr("DeskNeat · 贴图菜单"), true);
            }
            // 铺满窗口，避免底部留白透出桌面。
            ui.painter().rect_filled(
                ui.max_rect(),
                egui::CornerRadius::same(6),
                egui::Color32::from_rgb(32, 32, 34),
            );
            let focused = ui.input(|i| i.viewport().focused);
            if focused == Some(true) {
                got_focus = true;
            } else if got_focus && focused == Some(false) {
                // 用户点了别处：关闭菜单。
                close = true;
            }
            if ui.input(|i| i.key_pressed(egui::Key::Escape))
                || ui.input(|i| i.viewport().close_requested())
            {
                close = true;
            }
            // 菜单打开时也支持 Ctrl+C 直接复制贴图。
            if ui.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::C)) {
                action = Some(PinAction::Copy);
                close = true;
            }
            egui::Frame::NONE
                .fill(egui::Color32::from_rgb(32, 32, 34))
                .stroke(egui::Stroke::new(1.0, egui::Color32::from_white_alpha(30)))
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::same(6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if pin_menu_row(ui, crate::i18n::tr("识别文字"), "O", false, true) {
                        action = Some(PinAction::Ocr);
                        close = true;
                    }
                    if pin_menu_row(ui, crate::i18n::tr("复制图像"), "Ctrl+C", false, true) {
                        action = Some(PinAction::Copy);
                        close = true;
                    }
                    if pin_menu_row(ui, crate::i18n::tr("保存图像"), "Ctrl+S", false, true) {
                        action = Some(PinAction::Save);
                        close = true;
                    }
                    ui.separator();
                    if pin_menu_row(ui, crate::i18n::tr("编辑标注"), "空格", false, true) {
                        action = Some(PinAction::Edit);
                        close = true;
                    }
                    ui.separator();
                    if pin_menu_row(ui, crate::i18n::tr("窗口置顶"), "T", topmost, true) {
                        action = Some(PinAction::ToggleTop);
                        close = true;
                    }
                    if pin_menu_row(ui, crate::i18n::tr("锁定位置"), "L", locked, true) {
                        action = Some(PinAction::ToggleLock);
                        close = true;
                    }
                    ui.separator();
                    // 锁定时禁止关闭，需先解锁（菜单项置灰）。
                    if pin_menu_row(ui, crate::i18n::tr("关闭"), "Esc", false, !locked) {
                        action = Some(PinAction::Close);
                        close = true;
                    }
                });
        });
        if frames == 0 {
            // 首帧已绘制：解除隐形；内容没问题再显示并获取焦点（只做一次，避免反复激活造成闪烁）。
            crate::platform::pet::set_cloaked(crate::i18n::tr("DeskNeat · 贴图菜单"), false);
        }
        if frames == 0 && !close {
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Focus);
        }
        if let Some(m) = self.pin_menu.as_mut() {
            m.frames = m.frames.saturating_add(1);
            m.focused_once = got_focus;
        }
        if close {
            self.pin_menu = None;
        }
        if let Some(a) = action {
            let save_dir = self.save_dir.clone();
            return self.apply_pin_action(ctx, pin_id, a, save_dir.as_deref());
        }
        None
    }

    /// 把当前贴图清单写入 `pins/pins.toml`。
    fn save_pin_store(&self) {
        let dir = pin_dir();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            log::warn!("创建贴图目录失败: {e}");
            return;
        }
        let store = PinStore {
            pins: self
                .pins
                .iter()
                .map(|p| PinMeta {
                    id: p.id,
                    x: p.pos.x,
                    y: p.pos.y,
                    w: p.size.x,
                    h: p.size.y,
                    bw: p.base.x,
                    bh: p.base.y,
                    locked: p.locked,
                    topmost: p.topmost,
                })
                .collect(),
        };
        let Ok(text) = toml::to_string_pretty(&store) else {
            log::warn!("序列化贴图清单失败");
            return;
        };
        if let Err(e) = std::fs::write(dir.join("pins.toml"), text) {
            log::warn!("保存贴图清单失败: {e}");
        }
    }

    /// 启动时恢复上次留下的贴图；清单或像素缺失时静默跳过。
    /// 按元数据把 `pins/pin-<id>.png` 读成贴图（缺失的条目跳过）。
    fn pins_from_metas(&mut self, ctx: &egui::Context, metas: Vec<PinMeta>) -> Vec<Pin> {
        let mut restored = Vec::new();
        for meta in metas {
            let Ok(img) = image::open(pin_image_path(meta.id)) else {
                continue;
            };
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            if w == 0 || h == 0 {
                continue;
            }
            let image = Capture {
                width: w,
                height: h,
                rgba: rgba.into_raw(),
            };
            let color =
                egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &image.rgba);
            let texture = ctx.load_texture(
                format!("deskneat-pin-{}", meta.id),
                color,
                egui::TextureOptions::LINEAR,
            );
            let size = egui::vec2(meta.w.max(1.0), meta.h.max(1.0));
            let base = if meta.bw > 1.0 && meta.bh > 1.0 {
                egui::vec2(meta.bw, meta.bh)
            } else {
                size
            };
            self.next_pin_id = self.next_pin_id.max(meta.id.wrapping_add(1));
            restored.push(Pin {
                id: meta.id,
                texture,
                image,
                pos: egui::pos2(meta.x, meta.y),
                size,
                base,
                locked: meta.locked,
                topmost: meta.topmost,
                fresh: true,
            });
        }
        restored
    }

    /// 读取磁盘上的贴图清单与像素，构造贴图列表（不修改已有状态）。
    fn load_saved_pins(&mut self, ctx: &egui::Context) -> Vec<Pin> {
        let Ok(text) = std::fs::read_to_string(pin_dir().join("pins.toml")) else {
            return Vec::new();
        };
        let Ok(store) = toml::from_str::<PinStore>(&text) else {
            log::warn!("贴图清单损坏，忽略历史贴图");
            return Vec::new();
        };
        let mut restored = self.pins_from_metas(ctx, store.pins);
        if restored.len() > MAX_PINS {
            let drop = restored.len() - MAX_PINS;
            restored.drain(0..drop);
        }
        restored
    }

    /// 读取已关闭贴图的历史记录。
    fn load_pin_history(&self) -> Vec<PinMeta> {
        let Ok(text) = std::fs::read_to_string(pin_history_path()) else {
            return Vec::new();
        };
        let Ok(store) = toml::from_str::<PinHistoryStore>(&text) else {
            return Vec::new();
        };
        let mut list = store.pins;
        list.truncate(MAX_PIN_HISTORY);
        list
    }

    fn save_pin_history(&self, list: &[PinMeta]) {
        let dir = pin_dir();
        let _ = std::fs::create_dir_all(&dir);
        let store = PinHistoryStore {
            pins: list.to_vec(),
        };
        if let Ok(text) = toml::to_string_pretty(&store) {
            if let Err(e) = std::fs::write(pin_history_path(), text) {
                log::warn!("保存贴图历史失败: {e}");
            }
        }
    }

    /// 把一张关闭的贴图记入历史；超出上限时删除最旧的像素。
    fn push_pin_history(&mut self, meta: PinMeta) {
        let mut list = self.load_pin_history();
        list.retain(|m| m.id != meta.id);
        list.push(meta);
        while list.len() > MAX_PIN_HISTORY {
            let old = list.remove(0);
            if !self.pins.iter().any(|p| p.id == old.id) {
                let _ = std::fs::remove_file(pin_image_path(old.id));
            }
        }
        self.save_pin_history(&list);
    }

    /// 启动时恢复上次留下的贴图；清单或像素缺失时静默跳过。
    fn restore_pins(&mut self, ctx: &egui::Context) {
        let restored = self.load_saved_pins(ctx);
        if !restored.is_empty() {
            log::info!("从磁盘恢复 {} 张贴图", restored.len());
        }
        self.pins = restored;
        ctx.request_repaint();
    }

    /// 恢复最近关闭的一张历史贴图（每次只恢复一张）；返回是否恢复成功。
    pub fn restore_one_history_pin(&mut self, ctx: &egui::Context) -> bool {
        self.pins_restored = true;
        if self.pins.len() >= MAX_PINS {
            log::info!("贴图已达上限，无法恢复历史贴图");
            return false;
        }
        let mut history = self.load_pin_history();
        // 从最近关闭的开始，跳过已被当前贴图占用的 id。
        while let Some(meta) = history.pop() {
            let id = meta.id;
            if self.pins.iter().any(|p| p.id == id) {
                continue;
            }
            let Some(pin) = self.pins_from_metas(ctx, vec![meta]).pop() else {
                // 像素文件缺失，跳过这张继续找上一张。
                continue;
            };
            self.save_pin_history(&history);
            log::info!("恢复历史贴图 {id}");
            self.pins.push(pin);
            ctx.request_repaint();
            return true;
        }
        // 历史里没有可用的了，顺带写回清理后的清单。
        self.save_pin_history(&history);
        false
    }

    /// 轮询后台识别结果；完成后打开结果窗口。
    /// 轮询长截图后台任务：完成后把拼接结果按窗口尺寸适配显示。
    fn poll_long_shot(&mut self, ctx: &egui::Context) -> Option<ShotOutcome> {
        let rx = self.long_rx.take()?;
        match rx.try_recv() {
            Ok(Ok(cap)) => {
                self.long_busy = false;
                self.long_fit_pending = true;
                self.uncloak_pending = true;
                self.live_rect = None;
                let (cw, ch) = (cap.width, cap.height);
                let color =
                    egui::ColorImage::from_rgba_unmultiplied([cw as usize, ch as usize], &cap.rgba);
                self.texture = Some(ctx.load_texture(
                    "deskneat-longshot",
                    color,
                    egui::TextureOptions::NEAREST,
                ));
                self.image = Some(cap);
                self.selection = Some(Sel {
                    x0: 0.0,
                    y0: 0.0,
                    x1: cw as f32,
                    y1: ch as f32,
                });
                self.annos.clear();
                self.draft = None;
                self.edit_image_rect = None;
                log::info!("长截图完成：{cw}x{ch}");
                ctx.request_repaint();
                None
            }
            Ok(Err(e)) => {
                self.long_busy = false;
                self.uncloak_pending = true;
                log::warn!("长截图失败: {e}");
                ctx.request_repaint();
                Some(ShotOutcome::Error(e))
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.long_rx = Some(rx);
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                None
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.long_busy = false;
                self.uncloak_pending = true;
                ctx.request_repaint();
                Some(ShotOutcome::Error("长截图线程已退出".to_string()))
            }
        }
    }

    /// 启动长截图：先隐形 overlay，再在后台反复滚动选区并拼接。
    fn start_long_shot(&mut self, ctx: &egui::Context, rect: PxRect, dir: LongDir) {
        if self.long_busy {
            return;
        }
        let cx = rect.x + rect.w / 2;
        let cy = rect.y + rect.h / 2;
        // SAFETY: 只查询光标下窗口句柄，不持有。
        let Some(target) = (unsafe { crate::platform::pet::wheel_target_at(cx, cy) }) else {
            log::warn!("长截图：选区下方没有可滚动窗口");
            return;
        };
        let target = target.0 as isize;
        self.long_busy = true;
        self.long_cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel = self.long_cancel.clone();
        crate::platform::pet::set_cloaked_and_flush(crate::i18n::tr("DeskNeat · 截图"), true);
        let (tx, rx) = std::sync::mpsc::channel();
        self.long_rx = Some(rx);
        std::thread::spawn(move || {
            let result = long_shot_worker(rect, target, dir, cancel);
            let _ = tx.send(result);
        });
        log::info!("长截图开始：{:?} {}x{}", dir, rect.w, rect.h);
        ctx.request_repaint();
    }

    fn poll_ocr(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.ocr_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(result) => {
                self.ocr_rx = None;
                self.ocr_busy = false;
                self.ocr_open = true;
                self.ocr_notice = None;
                match result {
                    Ok(text) => {
                        let chars = text.chars().count();
                        log::info!("文字识别完成：{chars} 个字符");
                        self.ocr_text = text;
                        self.ocr_error = None;
                    }
                    Err(e) => {
                        log::warn!("文字识别失败: {e}");
                        self.ocr_text.clear();
                        self.ocr_error = Some(e);
                    }
                }
                ctx.request_repaint();
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(80));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.ocr_rx = None;
                self.ocr_busy = false;
                self.ocr_open = true;
                self.ocr_error = Some("文字识别线程已退出".to_string());
            }
        }
    }

    /// 文字识别结果窗口：可选文本 + 复制全部 / 关闭。
    fn show_ocr_window(&mut self, ctx: &egui::Context) {
        if !self.ocr_open {
            return;
        }
        let viewport_id = egui::ViewportId::from_hash_of("deskneat-ocr");
        // 普通不透明窗口：必须显式 `transparent = false`。子视口默认会继承根视口
        // （桌面叠加层）的透明设置，漏写就会在点击切换前台时闪出桌面图标。
        let builder = crate::ui::viewport_builder(false)
            .with_title(crate::i18n::tr("DeskNeat · 文字识别"))
            .with_inner_size([560.0, 440.0])
            .with_min_inner_size([360.0, 240.0])
            .with_resizable(true)
            .with_always_on_top();
        let text = std::mem::take(&mut self.ocr_text);
        let error = self.ocr_error.take();
        let busy = self.ocr_busy;
        let notice = self.ocr_notice.take();
        let mut close = false;
        let mut copied = false;

        ctx.show_viewport_immediate(viewport_id, builder, |ui, _class| {
            crate::platform::pet::make_borderless(crate::i18n::tr("DeskNeat · 文字识别"));
            // 应用主窗口的 clear_color 是全透明的，独立视口必须自己铺不透明背景。
            ui.painter().rect_filled(
                ui.max_rect(),
                egui::CornerRadius::ZERO,
                ui.visuals().panel_fill,
            );
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                close = true;
            }
            if ui.input(|i| i.viewport().close_requested()) {
                close = true;
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading(crate::i18n::tr("识别结果"));
                ui.add_space(8.0);
                if busy {
                    ui.spinner();
                    ui.label(crate::i18n::tr("识别中…"));
                } else if let Some(n) = &notice {
                    ui.label(egui::RichText::new(n).color(egui::Color32::from_rgb(90, 200, 140)));
                }
            });
            ui.separator();
            if let Some(err) = &error {
                ui.colored_label(egui::Color32::from_rgb(240, 120, 120), err.as_str());
                ui.add_space(6.0);
                ui.label(crate::i18n::tr(
                    "可在「设置 → 时间和语言 → 语言」中为系统添加文字识别语言包后重试。",
                ));
            }
            let available = ui.available_height() - 44.0;
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .max_height(available.max(80.0))
                .show(ui, |ui| {
                    if text.is_empty() && !busy && error.is_none() {
                        ui.weak(crate::i18n::tr("未识别到文字"));
                    } else if !text.is_empty() {
                        ui.add(egui::Label::new(&text).selectable(true));
                    }
                });
            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !text.is_empty(),
                        egui::Button::new(crate::i18n::tr("复制全部")),
                    )
                    .clicked()
                {
                    copied = crate::platform::clipboard_native::write_text(&text, None);
                }
                if ui.button(crate::i18n::tr("关闭")).clicked() {
                    close = true;
                }
            });
        });

        self.ocr_text = text;
        self.ocr_error = error;
        self.ocr_notice = notice;
        if copied {
            self.ocr_notice = Some(crate::i18n::tr("已复制到剪贴板").to_string());
            ctx.request_repaint();
        }
        if close {
            self.ocr_open = false;
            self.ocr_notice = None;
            self.ocr_busy = false;
        }
    }
}

/// 贴图右键菜单的窗口尺寸（逻辑点）。
const PIN_MENU_W: f32 = 236.0;
const PIN_MENU_H: f32 = 236.0;
/// 同时存在的贴图上限，超出时丢弃最早的。
const MAX_PINS: usize = 8;
/// 已关闭贴图的历史保留数量（可通过热键/托盘恢复）。
const MAX_PIN_HISTORY: usize = 8;

/// 贴图持久化目录（`<数据目录>/pins`）。
fn pin_dir() -> PathBuf {
    crate::util::data_dir().join("pins")
}

/// 贴图像素文件路径（按 id 唯一）。
fn pin_image_path(id: u64) -> PathBuf {
    pin_dir().join(format!("pin-{id}.png"))
}

/// 把贴图像素写入磁盘；失败只记日志，不影响贴图本身。
fn write_pin_image(id: u64, image: &Capture) {
    let dir = pin_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log::warn!("创建贴图目录失败: {e}");
        return;
    }
    let Some(buffer) = image::RgbaImage::from_raw(image.width, image.height, image.rgba.clone())
    else {
        return;
    };
    if let Err(e) = buffer.save_with_format(pin_image_path(id), image::ImageFormat::Png) {
        log::warn!("保存贴图像素失败: {e}");
    }
}

/// 已关闭贴图的历史清单文件。
fn pin_history_path() -> PathBuf {
    pin_dir().join("history.toml")
}

impl Pin {
    fn meta(&self) -> PinMeta {
        PinMeta {
            id: self.id,
            x: self.pos.x,
            y: self.pos.y,
            w: self.size.x,
            h: self.size.y,
            bw: self.base.x,
            bh: self.base.y,
            locked: self.locked,
            topmost: self.topmost,
        }
    }
}

/// 把贴图菜单放到贴图旁边（优先右侧，其次左侧），避免遮挡贴图本身。
fn place_pin_menu(pin_pos: egui::Pos2, pin_size: egui::Vec2, click: egui::Pos2) -> egui::Pos2 {
    let (monitor, dpi) = capture::monitor_at_cursor();
    let dpi = dpi.max(1.0);
    let left = monitor.x as f32 / dpi;
    let top = monitor.y as f32 / dpi;
    let right = (monitor.x + monitor.w) as f32 / dpi;
    let bottom = (monitor.y + monitor.h) as f32 / dpi;
    let mut x = pin_pos.x + pin_size.x + 8.0;
    if x + PIN_MENU_W > right {
        x = pin_pos.x - PIN_MENU_W - 8.0;
    }
    let x = x.clamp(left, (right - PIN_MENU_W).max(left));
    let y = (click.y - 8.0).clamp(top, (bottom - PIN_MENU_H).max(top));
    egui::pos2(x, y)
}

/// 菜单行：左侧标题（可带勾选），右侧快捷键，整行可点击；`enabled=false` 时置灰不可点。
fn pin_menu_row(
    ui: &mut egui::Ui,
    label: &str,
    shortcut: &str,
    checked: bool,
    enabled: bool,
) -> bool {
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 24.0), egui::Sense::click());
    let painter = ui.painter();
    if enabled && resp.hovered() {
        painter.rect_filled(
            rect,
            egui::CornerRadius::same(4),
            egui::Color32::from_white_alpha(22),
        );
    }
    let text_col = if enabled {
        egui::Color32::from_gray(225)
    } else {
        egui::Color32::from_gray(110)
    };
    if checked {
        painter.text(
            rect.left_center() + egui::vec2(8.0, 0.0),
            egui::Align2::LEFT_CENTER,
            "✓",
            egui::FontId::proportional(14.0),
            egui::Color32::from_rgb(80, 180, 255),
        );
    }
    painter.text(
        rect.left_center() + egui::vec2(22.0, 0.0),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(14.0),
        text_col,
    );
    if !shortcut.is_empty() {
        painter.text(
            rect.right_center() - egui::vec2(8.0, 0.0),
            egui::Align2::RIGHT_CENTER,
            shortcut,
            egui::FontId::proportional(12.0),
            if enabled {
                egui::Color32::from_gray(150)
            } else {
                egui::Color32::from_gray(90)
            },
        );
    }
    enabled && resp.clicked()
}

/// 计算标注工具条位置：优先放在选区下方，空间不足时放上方。
///
/// 再次标注小贴图时，overlay 窗口可能比工具条还窄；夹取范围必须保证
/// `min <= max`，否则 `f32::clamp` 会 panic（旧实现即崩在这里）。
fn toolbar_rect(
    image_rect: egui::Rect,
    window: egui::Rect,
    tool: Tool,
    long_controls: bool,
) -> egui::Rect {
    // 长截图的方向下拉 + 开始按钮常驻在工具条左侧，需要额外宽度。
    let extra = if long_controls { 96.0 } else { 0.0 };
    let want_w: f32 = if tool == Tool::None {
        444.0 + extra
    } else {
        640.0 + extra
    };
    let h: f32 = if tool == Tool::None { 44.0 } else { 70.0 };
    let w = want_w.min((window.width() - 12.0).max(120.0));
    let lo = window.left() + 6.0;
    let hi = (window.right() - w - 6.0).max(lo);
    let x = (image_rect.center().x - w * 0.5).clamp(lo, hi);
    let y = if image_rect.bottom() + 10.0 + h <= window.bottom() - 6.0 {
        image_rect.bottom() + 10.0
    } else {
        (image_rect.top() - 10.0 - h).max(window.top() + 6.0)
    };
    egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h))
}

/// 应用锚点拖拽 / 整体移动，结果归一化并夹在图像范围内。
fn apply_sel_edit(start: Sel, mode: Handle, dx: f32, dy: f32, img_w: u32, img_h: u32) -> Sel {
    let mut s = start;
    if mode == Handle::Move {
        let w = s.x1 - s.x0;
        let h = s.y1 - s.y0;
        let nx = (s.x0 + dx).clamp(0.0, (img_w as f32 - w).max(0.0));
        let ny = (s.y0 + dy).clamp(0.0, (img_h as f32 - h).max(0.0));
        s.x0 = nx;
        s.x1 = nx + w;
        s.y0 = ny;
        s.y1 = ny + h;
    } else {
        if matches!(mode, Handle::W | Handle::NW | Handle::SW) {
            s.x0 += dx;
        }
        if matches!(mode, Handle::E | Handle::NE | Handle::SE) {
            s.x1 += dx;
        }
        if matches!(mode, Handle::N | Handle::NW | Handle::NE) {
            s.y0 += dy;
        }
        if matches!(mode, Handle::S | Handle::SW | Handle::SE) {
            s.y1 += dy;
        }
        s.x0 = s.x0.clamp(0.0, img_w as f32);
        s.x1 = s.x1.clamp(0.0, img_w as f32);
        s.y0 = s.y0.clamp(0.0, img_h as f32);
        s.y1 = s.y1.clamp(0.0, img_h as f32);
    }
    Sel {
        x0: s.x0.min(s.x1),
        y0: s.y0.min(s.y1),
        x1: s.x0.max(s.x1),
        y1: s.y0.max(s.y1),
    }
}

/// 文字输入框的屏幕矩形：随内容与字号增长，避免长文字被截断得太厉害。
fn text_editor_rect(at: egui::Pos2, text: &str, font_px: f32) -> egui::Rect {
    let chars = text.chars().count().max(1) as f32;
    let w = (chars * font_px * 0.62 + 36.0).clamp(160.0, 640.0);
    let h = (font_px * 1.45 + 10.0).max(30.0);
    egui::Rect::from_min_size(at, egui::vec2(w, h))
}

/// 提交文字编辑：已有目标原位替换，新建则追加；内容为空时删除原标注。
fn commit_text_edit(
    annos: &mut Vec<Anno>,
    target: &mut Option<usize>,
    at: &mut Option<P>,
    buf: &mut String,
    style: &AnnoStyle,
    scale: f32,
) {
    let text = std::mem::take(buf);
    let Some(pos) = at.take() else {
        *target = None;
        return;
    };
    let empty = text.trim().is_empty();
    let make = |at: P, text: String| Anno::Text {
        at,
        text,
        size: style.text_size * scale,
        color: style.color,
        bold: style.text_bold,
        italic: style.text_italic,
        underline: style.text_underline,
        font: style.text_font.to_string(),
    };
    match target.take() {
        Some(idx) if idx < annos.len() => {
            if empty {
                annos.remove(idx);
            } else {
                annos[idx] = make(pos, text);
            }
        }
        Some(_) => {}
        None if !empty => annos.push(make(pos, text)),
        None => {}
    }
}

/// 命中选区的缩放锚点：先看 8 个圆点（半径 12pt），再兜底判边框热区（7pt）。
fn hit_handle(r: egui::Rect, p: egui::Pos2) -> Option<Handle> {
    const CORNER: f32 = 12.0;
    const EDGE: f32 = 7.0;
    let pts = [
        (r.left_top(), Handle::NW),
        (egui::pos2(r.center().x, r.top()), Handle::N),
        (r.right_top(), Handle::NE),
        (egui::pos2(r.right(), r.center().y), Handle::E),
        (r.right_bottom(), Handle::SE),
        (egui::pos2(r.center().x, r.bottom()), Handle::S),
        (r.left_bottom(), Handle::SW),
        (egui::pos2(r.left(), r.center().y), Handle::W),
    ];
    if let Some((_, h)) = pts.iter().find(|(hp, _)| hp.distance(p) <= CORNER) {
        return Some(*h);
    }
    // 边缘热区：贴近边框也能缩放，而不必精确点中圆点。
    let near_l = (p.x - r.left()).abs() <= EDGE;
    let near_r = (p.x - r.right()).abs() <= EDGE;
    let near_t = (p.y - r.top()).abs() <= EDGE;
    let near_b = (p.y - r.bottom()).abs() <= EDGE;
    let in_x = p.x >= r.left() - EDGE && p.x <= r.right() + EDGE;
    let in_y = p.y >= r.top() - EDGE && p.y <= r.bottom() + EDGE;
    Some(match (near_l, near_r, near_t, near_b) {
        (true, _, true, _) => Handle::NW,
        (_, true, true, _) => Handle::NE,
        (true, _, _, true) => Handle::SW,
        (_, true, _, true) => Handle::SE,
        (_, _, true, _) if in_x => Handle::N,
        (_, _, _, true) if in_x => Handle::S,
        (true, _, _, _) if in_y => Handle::W,
        (_, true, _, _) if in_y => Handle::E,
        _ => return None,
    })
}

/// 从整屏截图裁出选区，并把标注烘焙进去。
fn export_region(
    image: &Capture,
    annos: &[Anno],
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> Option<Capture> {
    let part = image.crop(x, y, w, h)?;
    Some(annotate::rasterize(&part, annos, (x, y)))
}

/// 统一样式的下拉框；返回用户新选择的值。
fn style_combo<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id: &str,
    current: T,
    options: &[(T, &str)],
    width: f32,
) -> Option<T> {
    let label = options
        .iter()
        .find(|(v, _)| *v == current)
        .map(|(_, l)| *l)
        .unwrap_or("");
    let mut chosen = None;
    egui::ComboBox::from_id_salt(id)
        .selected_text(label)
        .width(width)
        .show_ui(ui, |ui| {
            for (value, text) in options {
                if ui.selectable_label(current == *value, *text).clicked() {
                    chosen = Some(*value);
                    ui.close();
                }
            }
        });
    chosen
}

/// 图例下拉框：收起态与展开项都用矢量图例绘制，不显示文字描述。
fn legend_combo<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id: &str,
    current: T,
    options: &[T],
    width: f32,
    draw: &dyn Fn(&egui::Painter, egui::Rect, T),
) -> Option<T> {
    let height = 22.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    let bg = if resp.hovered() {
        egui::Color32::from_white_alpha(30)
    } else {
        egui::Color32::from_white_alpha(14)
    };
    let painter = ui.painter().clone();
    painter.rect_filled(rect, egui::CornerRadius::same(4), bg);
    draw(&painter, rect.shrink2(egui::vec2(8.0, 0.0)), current);
    // 右侧展开指示三角。
    let (cx, cy) = (rect.right() - 7.0, rect.center().y);
    painter.add(egui::Shape::convex_polygon(
        vec![
            egui::pos2(cx - 3.0, cy - 1.5),
            egui::pos2(cx + 3.0, cy - 1.5),
            egui::pos2(cx, cy + 2.0),
        ],
        egui::Color32::from_white_alpha(190),
        egui::Stroke::NONE,
    ));
    let mut chosen = None;
    egui::Popup::menu(&resp)
        .id(ui.make_persistent_id(id))
        .width(width)
        .show(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
            for opt in options {
                let (r, it) =
                    ui.allocate_exact_size(egui::vec2(width - 12.0, 24.0), egui::Sense::click());
                let p = ui.painter().clone();
                if *opt == current {
                    p.rect_filled(
                        r,
                        egui::CornerRadius::same(4),
                        egui::Color32::from_rgb(0, 122, 255),
                    );
                } else if it.hovered() {
                    p.rect_filled(
                        r,
                        egui::CornerRadius::same(4),
                        egui::Color32::from_white_alpha(22),
                    );
                }
                draw(&p, r.shrink2(egui::vec2(8.0, 0.0)), *opt);
                if it.clicked() {
                    chosen = Some(*opt);
                    ui.close();
                }
            }
        });
    chosen
}

/// 画一支箭头（预览、图例共用）：箭身 + 端点横线 + 箭头。
fn paint_arrow_shape(
    painter: &egui::Painter,
    tail: egui::Pos2,
    tip: egui::Pos2,
    width: f32,
    color: egui::Color32,
    line: LineStyle,
    kind: ArrowKind,
) {
    let (start, end, bars) = kind.traits();
    let style = kind.head_style();
    let (dx, dy) = (tip.x - tail.x, tip.y - tail.y);
    let len = (dx * dx + dy * dy).sqrt().max(1.0);
    let (ux, uy) = (dx / len, dy / len);
    // 带横条的箭头：箭尖从横条内缘再留一点空隙。
    let inset = if bars && (start || end) {
        width * 0.76
    } else {
        0.0
    };
    let ta = egui::pos2(tail.x + ux * inset, tail.y + uy * inset);
    let tb = egui::pos2(tip.x - ux * inset, tip.y - uy * inset);
    // 锥形/空心箭头的箭身即轮廓本身。
    if !matches!(style, HeadStyle::Taper | HeadStyle::Hollow) {
        // 有箭头的一端把箭身收进头内部，避免圆帽越过头尖。
        let span = (len - inset * 2.0).max(1.0);
        let sa = if start {
            head_extent(width, style).min(span * 0.45)
        } else {
            0.0
        };
        let sb = if end {
            head_extent(width, style).min(span * 0.45)
        } else {
            0.0
        };
        preview_line(
            painter,
            egui::pos2(ta.x + ux * sa, ta.y + uy * sa),
            egui::pos2(tb.x - ux * sb, tb.y - uy * sb),
            color,
            width,
            line,
        );
        if kind.round_tail() {
            painter.circle_filled(tail, width * 0.5, color);
        }
    }
    if bars {
        // 端点横线为方角矩形：长 5×线宽、厚约 1.1×线宽。
        for (f, t) in [(tail, tip), (tip, tail)] {
            if let Some((l, r)) = bar_geometry(P(f.x, f.y), P(t.x, t.y), width) {
                let (dx, dy) = (t.x - f.x, t.y - f.y);
                let len = (dx * dx + dy * dy).sqrt().max(1.0);
                let (ux, uy) = (dx / len, dy / len);
                let h = width * 0.56;
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        egui::pos2(l.0 + ux * h, l.1 + uy * h),
                        egui::pos2(r.0 + ux * h, r.1 + uy * h),
                        egui::pos2(r.0 - ux * h, r.1 - uy * h),
                        egui::pos2(l.0 - ux * h, l.1 - uy * h),
                    ],
                    color,
                    egui::Stroke::NONE,
                ));
            }
        }
    }
    let head = |from: egui::Pos2, to: egui::Pos2, style: HeadStyle| {
        if style == HeadStyle::None {
            return;
        }
        let Some(g) = arrow_geom(P(from.x, from.y), P(to.x, to.y), width, style) else {
            return;
        };
        let pt = |q: P| egui::pos2(q.0, q.1);
        let tri = |a: P, b: P, c: P| {
            painter.add(egui::Shape::convex_polygon(
                vec![pt(a), pt(b), pt(c)],
                color,
                egui::Stroke::NONE,
            ));
        };
        match style {
            HeadStyle::Solid | HeadStyle::Dim | HeadStyle::Taper => {
                // 后掠双翼：tip → right → notch → left 的凹四边形。
                tri(g.tip, g.right, g.notch);
                tri(g.tip, g.notch, g.left);
                if style == HeadStyle::Taper {
                    tri(g.inner_l, g.inner_r, g.tail);
                }
            }
            HeadStyle::Hollow => {
                let s = egui::Stroke::new((width * 0.42).max(1.0), color);
                for (a, b) in [
                    (g.tip, g.left),
                    (g.left, g.inner_l),
                    (g.inner_l, g.tail),
                    (g.inner_r, g.tail),
                    (g.inner_r, g.right),
                    (g.right, g.tip),
                ] {
                    painter.line_segment([pt(a), pt(b)], s);
                }
            }
            HeadStyle::None => {}
        }
    };
    if end {
        head(tail, tb, style);
    }
    if start {
        head(tip, ta, style);
    }
}

/// 箭头图例：一条横线 + 对应端点样式。
fn arrow_legend(painter: &egui::Painter, rect: egui::Rect, kind: ArrowKind, color: egui::Color32) {
    let cy = rect.center().y;
    let (x0, x1) = (rect.left() + 2.0, rect.right() - 2.0);
    paint_arrow_shape(
        painter,
        egui::pos2(x0, cy),
        egui::pos2(x1, cy),
        1.5,
        color,
        LineStyle::Solid,
        kind,
    );
}

/// 序号图例：一个小号样例数字，展示底形与配色。
fn number_legend(
    painter: &egui::Painter,
    rect: egui::Rect,
    style: NumberStyle,
    color: egui::Color32,
) {
    let c = rect.center();
    let r = 8.0;
    let fg = annotate::contrast_text([color.r(), color.g(), color.b(), 255]);
    let fg = egui::Color32::from_rgb(fg[0], fg[1], fg[2]);
    let font = egui::FontId::proportional(11.0);
    let digit = |col: egui::Color32| {
        painter.text(c, egui::Align2::CENTER_CENTER, "4", font.clone(), col);
    };
    match style {
        NumberStyle::Circle => {
            painter.circle_filled(c, r, color);
            digit(fg);
        }
        NumberStyle::Ring => {
            painter.circle_filled(c, r * 0.72, color);
            painter.circle_stroke(c, r * 1.12, egui::Stroke::new(r * 0.2, color));
            digit(fg);
        }
        NumberStyle::Hollow => {
            painter.circle_stroke(c, r, egui::Stroke::new(1.8, color));
            digit(color);
        }
        NumberStyle::Plain => digit(color),
        NumberStyle::Square => {
            painter.rect_filled(
                egui::Rect::from_center_size(c, egui::vec2(r * 1.8, r * 1.8)),
                egui::CornerRadius::same(4),
                color,
            );
            digit(fg);
        }
    }
}

/// 数值框：拖动调整，悬停时滚轮也能以 `step` 微调。
fn size_drag(ui: &mut egui::Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>, step: f32) {
    let resp = ui.add(egui::DragValue::new(value).range(range.clone()).speed(step));
    if resp.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll.abs() > 0.5 {
            *value = (*value + step * scroll.signum()).clamp(*range.start(), *range.end());
            ui.ctx().request_repaint();
        }
    }
}

/// 属性条：按当前工具展示线型、粗细、颜色、字体等选项（多选项均为下拉框）。
fn property_row(ui: &mut egui::Ui, tool: Tool, style: &mut AnnoStyle) {
    const LINES: [(LineStyle, &str); 4] = [
        (LineStyle::Solid, "实线"),
        (LineStyle::Dashed, "虚线"),
        (LineStyle::Dotted, "点线"),
        (LineStyle::DashDot, "点划线"),
    ];
    // 箭头/序号只画图例，不写文字；深色在当前深色工具条上改成浅色以保证可见。
    let legend_col = {
        let c = style.color;
        let lum = 0.299 * c[0] as f32 + 0.587 * c[1] as f32 + 0.114 * c[2] as f32;
        if lum < 70.0 {
            egui::Color32::from_rgb(225, 225, 225)
        } else {
            egui::Color32::from_rgb(c[0], c[1], c[2])
        }
    };
    const FONTS: [(&str, &str); 4] = [
        ("Microsoft YaHei", "微软雅黑"),
        ("SimHei", "黑体"),
        ("SimSun", "宋体"),
        ("Arial", "Arial"),
    ];
    let chip = |ui: &mut egui::Ui, label: &str, selected: bool| -> bool {
        ui.selectable_label(selected, egui::RichText::new(label).size(12.0))
            .clicked()
    };
    if matches!(tool, Tool::Rect | Tool::Arrow | Tool::Pen) {
        ui.label(egui::RichText::new("线型").size(12.0));
        if let Some(v) = style_combo(ui, "line_style", style.line, &LINES, 78.0) {
            style.line = v;
        }
    }
    match tool {
        Tool::Rect => {
            ui.label(egui::RichText::new(crate::i18n::tr("粗细")).size(12.0));
            size_drag(ui, &mut style.width, 1.0..=30.0, 0.2);
            if let Some(v) = style_combo(
                ui,
                "rect_fill",
                style.rect_fill,
                &[(false, "描边"), (true, "填充")],
                64.0,
            ) {
                style.rect_fill = v;
            }
        }
        Tool::Arrow => {
            ui.label(egui::RichText::new("箭头").size(12.0));
            if let Some(v) = legend_combo(
                ui,
                "arrow_kind",
                style.arrow,
                &ArrowKind::ALL,
                100.0,
                &|p, r, k| arrow_legend(p, r, k, legend_col),
            ) {
                style.arrow = v;
            }
            ui.label(egui::RichText::new(crate::i18n::tr("粗细")).size(12.0));
            size_drag(ui, &mut style.width, 1.0..=30.0, 0.2);
        }
        Tool::Pen => {
            ui.label(egui::RichText::new(crate::i18n::tr("粗细")).size(12.0));
            size_drag(ui, &mut style.width, 1.0..=30.0, 0.2);
        }
        Tool::Text => {
            if chip(ui, "B", style.text_bold) {
                style.text_bold = !style.text_bold;
            }
            if chip(ui, "I", style.text_italic) {
                style.text_italic = !style.text_italic;
            }
            if chip(ui, "U", style.text_underline) {
                style.text_underline = !style.text_underline;
            }
            ui.label(egui::RichText::new(crate::i18n::tr("字号")).size(12.0));
            size_drag(ui, &mut style.text_size, 8.0..=72.0, 0.5);
            ui.label(egui::RichText::new("字体").size(12.0));
            if let Some(v) = style_combo(ui, "text_font", style.text_font, &FONTS, 92.0) {
                style.text_font = v;
            }
        }
        Tool::Number => {
            ui.label(egui::RichText::new("样式").size(12.0));
            if let Some(v) = legend_combo(
                ui,
                "number_style",
                style.number_style,
                &NumberStyle::ALL,
                84.0,
                &|p, r, s| number_legend(p, r, s, legend_col),
            ) {
                style.number_style = v;
            }
            ui.label(egui::RichText::new(crate::i18n::tr("大小")).size(12.0));
            size_drag(ui, &mut style.number_size, 8.0..=72.0, 0.5);
        }
        Tool::Mosaic => {
            ui.label(egui::RichText::new(crate::i18n::tr("块大小")).size(12.0));
            size_drag(ui, &mut style.mosaic_block, 4.0..=40.0, 0.5);
        }
        Tool::None => {}
    }
    if matches!(
        tool,
        Tool::Rect | Tool::Arrow | Tool::Pen | Tool::Text | Tool::Number
    ) {
        ui.separator();
        for color in [
            COLOR_RED,
            COLOR_YELLOW,
            COLOR_GREEN,
            COLOR_BLUE,
            COLOR_DARK,
            COLOR_WHITE,
        ] {
            if color_swatch(ui, color, style.color == color) {
                style.color = color;
            }
        }
    }
}

/// 颜色方块，选中时套一圈白环。
fn color_swatch(ui: &mut egui::Ui, color: [u8; 4], selected: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(17.0, 17.0), egui::Sense::click());
    let painter = ui.painter();
    painter.rect_filled(
        rect.shrink(1.0),
        egui::CornerRadius::same(4),
        egui::Color32::from_rgb(color[0], color[1], color[2]),
    );
    if selected {
        painter.rect_stroke(
            rect.shrink(0.5),
            egui::CornerRadius::same(5),
            egui::Stroke::new(2.0, egui::Color32::WHITE),
            egui::StrokeKind::Inside,
        );
    }
    resp.clicked()
}

/// 按线型预览一条线段。
fn preview_line(
    painter: &egui::Painter,
    a: egui::Pos2,
    b: egui::Pos2,
    color: egui::Color32,
    width: f32,
    style: LineStyle,
) {
    let stroke = egui::Stroke::new(width.max(1.0), color);
    if style == LineStyle::Solid {
        painter.line_segment([a, b], stroke);
        return;
    }
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 0.5 {
        return;
    }
    let (ux, uy) = (dx / len, dy / len);
    let mut t = 0.0;
    while t < len {
        let lit = match style {
            LineStyle::Dashed => {
                let dash = (width * 3.0).max(9.0);
                let gap = (width * 1.8).max(6.0);
                t % (dash + gap) < dash
            }
            LineStyle::Dotted => {
                let dot = (width * 1.15).max(2.0);
                let gap = (width * 1.6).max(5.0);
                t % (dot + gap) < dot
            }
            LineStyle::DashDot => {
                let dash = (width * 3.0).max(9.0);
                let gap = (width * 1.3).max(4.0);
                let dot = (width * 1.1).max(2.0);
                let p = t % (dash + gap + dot + gap);
                p < dash || (p >= dash + gap && p < dash + gap + dot)
            }
            LineStyle::Solid => true,
        };
        if lit {
            let step = 3.0f32.min(len - t);
            painter.line_segment(
                [
                    egui::pos2(a.x + ux * t, a.y + uy * t),
                    egui::pos2(a.x + ux * (t + step), a.y + uy * (t + step)),
                ],
                stroke,
            );
        }
        t += 3.0;
    }
}

/// 在 overlay 上预览一条标注（与导出光栅化保持同一几何）。
fn draw_annotation_preview(
    painter: &egui::Painter,
    anno: &Anno,
    full: egui::Rect,
    img_w: u32,
    img_h: u32,
    image: &Capture,
) {
    let sx = full.width() / img_w.max(1) as f32;
    let sy = full.height() / img_h.max(1) as f32;
    let map = |p: P| egui::pos2(full.left() + p.0 * sx, full.top() + p.1 * sy);
    let zero = egui::CornerRadius::ZERO;
    match anno {
        Anno::Rect {
            a,
            b,
            width,
            color,
            line,
            fill,
        } => {
            let r = egui::Rect::from_two_pos(map(*a), map(*b));
            let col = egui::Color32::from_rgb(color[0], color[1], color[2]);
            if *fill {
                painter.rect_filled(
                    r,
                    zero,
                    egui::Color32::from_rgba_unmultiplied(color[0], color[1], color[2], 90),
                );
            }
            let w = (*width * sx).max(1.0);
            preview_line(painter, r.left_top(), r.right_top(), col, w, *line);
            preview_line(painter, r.right_top(), r.right_bottom(), col, w, *line);
            preview_line(painter, r.right_bottom(), r.left_bottom(), col, w, *line);
            preview_line(painter, r.left_bottom(), r.left_top(), col, w, *line);
        }
        Anno::Arrow {
            a,
            b,
            width,
            color,
            line,
            kind,
        } => {
            let (pa, pb) = (map(*a), map(*b));
            let col = egui::Color32::from_rgb(color[0], color[1], color[2]);
            let w = (*width * sx).max(1.0);
            paint_arrow_shape(painter, pa, pb, w, col, *line, *kind);
        }
        Anno::Pen {
            points,
            width,
            color,
            line,
        } => {
            let col = egui::Color32::from_rgb(color[0], color[1], color[2]);
            for w in points.windows(2) {
                preview_line(
                    painter,
                    map(w[0]),
                    map(w[1]),
                    col,
                    (*width * sx).max(1.0),
                    *line,
                );
            }
        }
        Anno::Text {
            at,
            text,
            size,
            color,
            bold,
            italic,
            underline,
            ..
        } => {
            let col = egui::Color32::from_rgb(color[0], color[1], color[2]);
            let mut job = egui::text::LayoutJob::default();
            job.append(
                text,
                0.0,
                egui::TextFormat {
                    font_id: egui::FontId::proportional((size * sx).max(8.0)),
                    color: col,
                    italics: *italic,
                    underline: if *underline {
                        egui::Stroke::new(1.0, col)
                    } else {
                        egui::Stroke::NONE
                    },
                    ..Default::default()
                },
            );
            let galley = painter.layout_job(job);
            let pos = map(*at);
            painter.galley(pos, galley.clone(), col);
            if *bold {
                painter.galley(pos + egui::vec2(0.7, 0.0), galley, col);
            }
        }
        Anno::Number {
            at,
            n,
            size,
            color,
            style,
        } => {
            let c = map(*at);
            let col = egui::Color32::from_rgb(color[0], color[1], color[2]);
            let fg = annotate::contrast_text(*color);
            let fg = egui::Color32::from_rgb(fg[0], fg[1], fg[2]);
            let r = size * sx;
            let font = egui::FontId::proportional((r * 1.1).max(8.0));
            let label = n.to_string();
            let text = |col: egui::Color32| {
                painter.text(c, egui::Align2::CENTER_CENTER, &label, font.clone(), col);
            };
            match style {
                NumberStyle::Circle => {
                    painter.circle_filled(c, r * 0.8, col);
                    text(fg);
                }
                NumberStyle::Ring => {
                    painter.circle_filled(c, r * 0.62, col);
                    painter.circle_stroke(c, r * 0.95, egui::Stroke::new(r * 0.16, col));
                    text(fg);
                }
                NumberStyle::Hollow => {
                    painter.circle_stroke(c, r * 0.8, egui::Stroke::new(r * 0.14, col));
                    text(col);
                }
                NumberStyle::Square => {
                    painter.rect_filled(
                        egui::Rect::from_center_size(c, egui::vec2(r * 1.6, r * 1.6)),
                        egui::CornerRadius::same((r * 0.22) as u8),
                        col,
                    );
                    text(fg);
                }
                NumberStyle::Plain => {
                    painter.text(c, egui::Align2::LEFT_TOP, &label, font, col);
                }
            }
        }
        Anno::Mosaic { a, b, block } => {
            let (x0, y0) = (a.0.min(b.0), a.1.min(b.1));
            let (x1, y1) = (a.0.max(b.0), a.1.max(b.1));
            let step = (*block).max(2.0);
            let mut y = y0;
            while y < y1 {
                let mut x = x0;
                while x < x1 {
                    let ex = (x + step).min(x1);
                    let ey = (y + step).min(y1);
                    let cx =
                        ((x + ex) * 0.5).clamp(0.0, image.width.saturating_sub(1) as f32) as u32;
                    let cy =
                        ((y + ey) * 0.5).clamp(0.0, image.height.saturating_sub(1) as f32) as u32;
                    let idx = ((cy * image.width + cx) * 4) as usize;
                    let col = egui::Color32::from_rgb(
                        image.rgba[idx],
                        image.rgba[idx + 1],
                        image.rgba[idx + 2],
                    );
                    painter.rect_filled(
                        egui::Rect::from_min_max(map(P(x, y)), map(P(ex, ey))),
                        zero,
                        col,
                    );
                    x += step;
                }
                y += step;
            }
        }
    }
}

/// 在后台线程执行文字识别；返回结果通道。
fn spawn_ocr(image: Capture) -> Result<Receiver<Result<String, String>>, String> {
    #[cfg(windows)]
    {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("screenshot-ocr".into())
            .spawn(move || {
                let result = ocr::recognize(&image).map_err(|e| e.to_string());
                let _ = tx.send(result);
            })
            .map_err(|e| format!("启动识别线程失败: {e}"))?;
        Ok(rx)
    }
    #[cfg(not(windows))]
    {
        let _ = image;
        Err("当前平台不支持文字识别".to_string())
    }
}

/// 把 RGBA 图像写入系统剪贴板。
pub fn write_clipboard(image: &Capture) -> Result<(), String> {
    if crate::platform::clipboard_native::write_image(image.width, image.height, &image.rgba) {
        log::info!("截图已复制到剪贴板: {}x{}", image.width, image.height);
        Ok(())
    } else {
        Err("写入剪贴板失败".to_string())
    }
}

/// 默认截图目录：`我的图片\Screenshots`，取不到时退回数据目录。
pub fn default_save_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("USERPROFILE") {
        return PathBuf::from(home).join("Pictures").join("Screenshots");
    }
    crate::util::data_dir().join("screenshots")
}

/// 弹出系统「另存为」对话框并保存为 PNG；取消时返回 `Ok(None)`。
pub fn save_png_dialog(
    image: &Capture,
    dir: Option<&Path>,
    owner_title: &str,
) -> Result<Option<PathBuf>, String> {
    let dir = dir.map(Path::to_path_buf).unwrap_or_else(default_save_dir);
    let _ = std::fs::create_dir_all(&dir);
    let stamp = crate::util::format_datetime(crate::util::now_secs())
        .replace([':', ' '], "-")
        .replace('/', "-");
    let name = format!("DeskNeat_{stamp}.png");
    let Some(path) =
        crate::platform::pet::pick_save_file(owner_title, crate::i18n::tr("保存截图"), &name, &dir)
    else {
        return Ok(None);
    };
    write_png(image, &path)?;
    Ok(Some(path))
}

/// 把 RGBA 图像写成 PNG 文件。
fn write_png(image: &Capture, path: &Path) -> Result<(), String> {
    let buffer = image::RgbaImage::from_raw(image.width, image.height, image.rgba.clone())
        .ok_or_else(|| "截图数据尺寸不一致".to_string())?;
    buffer
        .save_with_format(path, image::ImageFormat::Png)
        .map_err(|e| format!("保存截图失败: {e}"))?;
    log::info!("截图已保存: {}", path.display());
    Ok(())
}

/// 截图覆盖层窗口尺寸（逻辑点）。
///
/// 必须比显示器小一点：窗口恰好铺满整屏时 DWM 会走全屏直出路径，透明通道失效，
/// 覆盖层会变成整屏纯黑（实测全屏=黑，内缩 2 点=正常透明）。
fn overlay_window_size(monitor: PxRect, scale: f32) -> egui::Vec2 {
    let scale = scale.max(1.0);
    egui::vec2(
        (monitor.w as f32 / scale - 2.0).max(1.0),
        (monitor.h as f32 / scale - 2.0).max(1.0),
    )
}

/// 长截图结果按窗口尺寸等比适配（相对窗口左上角），避免超高图超出屏幕。
fn fit_longshot_rect(full: egui::Rect, img_w: u32, img_h: u32) -> egui::Rect {
    let top = 56.0;
    let margin = 20.0;
    let avail_w = (full.width() - margin * 2.0).max(64.0);
    let avail_h = (full.height() - top - margin).max(64.0);
    let scale = (avail_w / img_w.max(1) as f32)
        .min(avail_h / img_h.max(1) as f32)
        .min(1.0);
    let w = img_w.max(1) as f32 * scale;
    let h = img_h.max(1) as f32 * scale;
    let x = (full.width() - w) / 2.0;
    let y = top + (avail_h - h) / 2.0;
    egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h))
}

/// 长截图重叠比对条带高度（像素）。
const LONG_STRIP: u32 = 32;

/// 后台长截图：反复向目标窗口滚动并拼接，直到没有新内容或达到尺寸上限。
fn long_shot_worker(
    rect: PxRect,
    target: isize,
    dir: LongDir,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<Capture, String> {
    use std::sync::atomic::Ordering;
    let hwnd = windows::Win32::Foundation::HWND(target as *mut core::ffi::c_void);
    let (cx, cy) = (rect.x + rect.w / 2, rect.y + rect.h / 2);
    let horizontal = dir == LongDir::Horizontal;
    let mut acc = capture::capture_rect(rect).map_err(|e| e.to_string())?;
    let mut steps = 0;
    while steps < 80 {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if (horizontal && acc.width >= 24000) || (!horizontal && acc.height >= 24000) {
            break;
        }
        // 总像素上限：避免宽选区纵向拼接把内存吃满（约 160MB 的 RGBA）。
        if acc.width as u64 * acc.height as u64 > 40_000_000 {
            break;
        }
        crate::platform::pet::post_wheel_dir(hwnd, horizontal, cx, cy);
        std::thread::sleep(std::time::Duration::from_millis(350));
        let frame = match capture::capture_rect(rect) {
            Ok(f) => f,
            Err(_) => break,
        };
        match append_long_frame(&mut acc, &frame, horizontal) {
            Some(added) if added > 0 => steps += 1,
            // 0：已经到底或没有滚动；None：画面变化太大找不到重叠，停止避免拼坏。
            _ => break,
        }
    }
    Ok(acc)
}

/// 把新一帧按重叠区域拼到累计图像末尾；返回新增的行/列数（0 表示没有新内容）。
fn append_long_frame(acc: &mut Capture, frame: &Capture, horizontal: bool) -> Option<u32> {
    if horizontal {
        if frame.height != acc.height {
            return None;
        }
        let overlap = find_long_overlap(acc, frame, true)?;
        let start = overlap + LONG_STRIP;
        if start >= frame.width {
            return Some(0);
        }
        let add = frame.width - start;
        let (w, h) = (acc.width + add, acc.height);
        let src_stride = frame.width as usize * 4;
        let dst_stride = w as usize * 4;
        let acc_stride = acc.width as usize * 4;
        let mut rgba = vec![0u8; w as usize * h as usize * 4];
        for row in 0..h as usize {
            let dst = row * dst_stride;
            rgba[dst..dst + acc_stride]
                .copy_from_slice(&acc.rgba[row * acc_stride..(row + 1) * acc_stride]);
            let src = row * src_stride + start as usize * 4;
            let extra = add as usize * 4;
            rgba[dst + acc_stride..dst + acc_stride + extra]
                .copy_from_slice(&frame.rgba[src..src + extra]);
        }
        acc.width = w;
        acc.rgba = rgba;
        Some(add)
    } else {
        if frame.width != acc.width {
            return None;
        }
        let overlap = find_long_overlap(acc, frame, false)?;
        let start = overlap + LONG_STRIP;
        if start >= frame.height {
            return Some(0);
        }
        let add = frame.height - start;
        let stride = acc.width as usize * 4;
        let mut rgba = Vec::with_capacity((acc.height + add) as usize * stride);
        rgba.extend_from_slice(&acc.rgba);
        rgba.extend_from_slice(
            &frame.rgba[start as usize * stride..frame.height as usize * stride],
        );
        acc.height += add;
        acc.rgba = rgba;
        Some(add)
    }
}

/// 在 `frame` 中寻找与 `acc` 末尾条带最匹配的偏移（纵向为 y，横向为 x）。
///
/// 用 RGB 平均亮度做粗采样比对；页面有视频/动画时相似度不够会返回 None，宁可停止
/// 也不要把错位画面拼进去。
fn find_long_overlap(acc: &Capture, frame: &Capture, horizontal: bool) -> Option<u32> {
    if acc.width == 0 || acc.height == 0 {
        return None;
    }
    let strip = LONG_STRIP
        .min(if horizontal { acc.width } else { acc.height })
        .min(if horizontal {
            frame.width
        } else {
            frame.height
        });
    if strip < 8 {
        return None;
    }
    let acc_stride = acc.width as usize * 4;
    let f_stride = frame.width as usize * 4;
    let limit = if horizontal {
        frame.width.saturating_sub(strip)
    } else {
        frame.height.saturating_sub(strip)
    };
    let mut best = (u64::MAX, 0u32);
    for off in (0..=limit).step_by(2) {
        let mut diff = 0u64;
        let mut n = 0u64;
        for a in (0..strip).step_by(4) {
            if horizontal {
                let ac = (acc.width - strip + a) as usize;
                let fc = (off + a) as usize;
                for r in (0..acc.height).step_by(8) {
                    let ai = r as usize * acc_stride + ac * 4;
                    let fi = r as usize * f_stride + fc * 4;
                    diff += luma_diff(&acc.rgba[ai..ai + 3], &frame.rgba[fi..fi + 3]);
                    n += 1;
                }
            } else {
                let ar = (acc.height - strip + a) as usize;
                let fr = (off + a) as usize;
                for c in (0..acc.width).step_by(8) {
                    let ai = ar * acc_stride + c as usize * 4;
                    let fi = fr * f_stride + c as usize * 4;
                    diff += luma_diff(&acc.rgba[ai..ai + 3], &frame.rgba[fi..fi + 3]);
                    n += 1;
                }
            }
        }
        if n == 0 {
            continue;
        }
        let avg = diff / n;
        if avg < best.0 {
            best = (avg, off);
        }
    }
    // 同一块内容抗锯齿/缩放会有极小差异；阈值取每通道约 8。
    if best.0 <= 24 {
        Some(best.1)
    } else {
        None
    }
}

fn luma_diff(a: &[u8], b: &[u8]) -> u64 {
    let la = a[0] as i32 + a[1] as i32 + a[2] as i32;
    let lb = b[0] as i32 + b[1] as i32 + b[2] as i32;
    (la - lb).unsigned_abs() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 复现回归：再次标注小贴图时，旧实现用 `.clamp(min, max)` 且 min > max，
    /// 触发 `assertion failed: min <= max` 崩溃。这里同时校验工具条不压住贴图。
    #[test]
    fn toolbar_avoids_image_and_survives_tiny_window() {
        let window = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(656.0, 308.0));
        let image_rect =
            egui::Rect::from_min_size(egui::pos2(198.0, 84.0), egui::vec2(260.0, 140.0));
        for long_controls in [false, true] {
            for tool in [Tool::None, Tool::Rect, Tool::Arrow, Tool::Text] {
                let bar = toolbar_rect(image_rect, window, tool, long_controls);
                assert!(window.contains_rect(bar), "{tool:?} 工具条应完全落在窗口内");
                assert!(!bar.intersects(image_rect), "{tool:?} 工具条不得遮挡贴图");
            }
        }
        // 窗口比工具条还小也不能 panic。
        let tiny = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(200.0, 120.0));
        let bar = toolbar_rect(
            egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(180.0, 90.0)),
            tiny,
            Tool::Rect,
            true,
        );
        assert!(bar.width() <= tiny.width());
    }

    #[test]
    fn selection_normalizes_reversed_drag() {
        let s = Sel::from_points((100.0, 80.0), (20.0, 10.0));
        assert_eq!((s.x0, s.y0, s.x1, s.y1), (20.0, 10.0, 100.0, 80.0));
        assert_eq!(s.pixel_rect(200, 100), Some((20, 10, 80, 70)));
    }

    #[test]
    fn selection_rejects_tiny_or_out_of_range() {
        let tiny = Sel::from_points((10.0, 10.0), (11.0, 11.0));
        assert!(tiny.pixel_rect(200, 100).is_none());
        let outside = Sel::from_points((-50.0, -50.0), (500.0, 500.0));
        assert_eq!(outside.pixel_rect(200, 100), Some((0, 0, 200, 100)));
    }

    #[test]
    fn anchor_edit_resizes_and_moves_with_clamping() {
        let s = Sel {
            x0: 10.0,
            y0: 10.0,
            x1: 110.0,
            y1: 60.0,
        };
        let e = apply_sel_edit(s, Handle::SE, 40.0, 20.0, 200, 100);
        assert_eq!((e.x0, e.y0, e.x1, e.y1), (10.0, 10.0, 150.0, 80.0));
        let e = apply_sel_edit(s, Handle::NW, -30.0, -30.0, 200, 100);
        assert_eq!((e.x0, e.y0, e.x1, e.y1), (0.0, 0.0, 110.0, 60.0));
        let e = apply_sel_edit(s, Handle::Move, 500.0, 500.0, 200, 100);
        assert_eq!((e.x0, e.y0, e.x1, e.y1), (100.0, 50.0, 200.0, 100.0));
        // 反向拖拽穿越后仍然归一化。
        let e = apply_sel_edit(s, Handle::E, -200.0, 0.0, 200, 100);
        assert_eq!((e.x0, e.x1), (0.0, 10.0));
    }

    #[test]
    fn property_row_renders_for_every_tool() {
        for tool in [
            Tool::Rect,
            Tool::Arrow,
            Tool::Pen,
            Tool::Text,
            Tool::Number,
            Tool::Mosaic,
        ] {
            let ctx = egui::Context::default();
            let mut style = AnnoStyle::default();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                property_row(ui, tool, &mut style);
            });
            // 无渲染后端：丢弃字体纹理增量，避免 epaint 在 Drop 时 panic。
            output.textures_delta.clear();
            assert!(!output.shapes.is_empty(), "{tool:?} 的属性条应有绘制输出");
            // 默认值不应被渲染过程改写。
            assert_eq!(style.line, LineStyle::Solid);
            assert_eq!(style.arrow, ArrowKind::Solid);
            assert_eq!(style.number_style, NumberStyle::Circle);
            assert_eq!(style.text_font, "Microsoft YaHei");
        }
    }

    #[test]
    fn text_edit_commits_replaces_and_removes() {
        let style = AnnoStyle::default();
        let mut annos = Vec::new();
        let mut target = None;
        let mut at = Some(P(10.0, 20.0));
        let mut buf = "你好".to_string();
        commit_text_edit(&mut annos, &mut target, &mut at, &mut buf, &style, 1.0);
        assert_eq!(annos.len(), 1);
        assert!(matches!(&annos[0], Anno::Text { text, .. } if text == "你好"));
        // 再次编辑已有文字：原位替换而不是追加。
        target = Some(0);
        at = Some(P(10.0, 20.0));
        buf = "改".to_string();
        commit_text_edit(&mut annos, &mut target, &mut at, &mut buf, &style, 1.0);
        assert_eq!(annos.len(), 1);
        assert!(matches!(&annos[0], Anno::Text { text, .. } if text == "改"));
        // 清空内容提交：删除该标注。
        target = Some(0);
        at = Some(P(10.0, 20.0));
        buf.clear();
        commit_text_edit(&mut annos, &mut target, &mut at, &mut buf, &style, 1.0);
        assert!(annos.is_empty());
        assert!(at.is_none() && target.is_none());
    }

    #[test]
    fn handles_hit_corners_edges_and_ignore_interior() {
        let r = egui::Rect::from_min_max(egui::pos2(20.0, 30.0), egui::pos2(220.0, 130.0));
        // 四角与四边中点。
        assert_eq!(hit_handle(r, r.left_top()), Some(Handle::NW));
        assert_eq!(hit_handle(r, r.right_top()), Some(Handle::NE));
        assert_eq!(hit_handle(r, r.left_bottom()), Some(Handle::SW));
        assert_eq!(hit_handle(r, r.right_bottom()), Some(Handle::SE));
        assert_eq!(
            hit_handle(r, egui::pos2(r.center().x, r.top())),
            Some(Handle::N)
        );
        assert_eq!(
            hit_handle(r, egui::pos2(r.right(), r.center().y)),
            Some(Handle::E)
        );
        assert_eq!(
            hit_handle(r, egui::pos2(r.center().x, r.bottom())),
            Some(Handle::S)
        );
        assert_eq!(
            hit_handle(r, egui::pos2(r.left(), r.center().y)),
            Some(Handle::W)
        );
        // 圆点命中半径内仍属于该锚点。
        assert_eq!(
            hit_handle(r, r.left_top() + egui::vec2(8.0, 8.0)),
            Some(Handle::NW)
        );
        // 边框内侧几像素也可缩放。
        assert_eq!(
            hit_handle(r, egui::pos2(r.left() + 4.0, r.center().y)),
            Some(Handle::W)
        );
        // 选区内部的普通位置不触发缩放（交给标注工具）。
        assert_eq!(hit_handle(r, r.center()), None);
        // 远离选区的位置不触发缩放。
        assert_eq!(hit_handle(r, egui::pos2(500.0, 500.0)), None);
    }

    /// 生成一张「页面」的局部截图：每行颜色由全局行号决定，便于验证拼接位置。
    fn page_frame(page_w: u32, start_row: u32, height: u32) -> Capture {
        let mut rgba = Vec::with_capacity((page_w * height * 4) as usize);
        for y in 0..height {
            let v = ((start_row + y) % 200) as u8;
            for _ in 0..page_w {
                rgba.extend_from_slice(&[v, v.wrapping_add(7), v.wrapping_add(13), 255]);
            }
        }
        Capture {
            width: page_w,
            height,
            rgba,
        }
    }

    fn frame_row(img: &Capture, y: u32) -> [u8; 4] {
        let i = (y as usize * img.width as usize) * 4;
        [
            img.rgba[i],
            img.rgba[i + 1],
            img.rgba[i + 2],
            img.rgba[i + 3],
        ]
    }

    fn frame_col(img: &Capture, x: u32, y: u32) -> [u8; 4] {
        let i = (y as usize * img.width as usize + x as usize) * 4;
        [
            img.rgba[i],
            img.rgba[i + 1],
            img.rgba[i + 2],
            img.rgba[i + 3],
        ]
    }

    #[test]
    fn overlay_window_is_slightly_smaller_than_monitor() {
        // 全屏尺寸会让 DWM 丢掉透明通道（整屏黑），必须留出缺口。
        let monitor = PxRect {
            x: 0,
            y: 0,
            w: 3840,
            h: 2160,
        };
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let size = overlay_window_size(monitor, scale);
            assert!(size.x * scale < monitor.w as f32);
            assert!(size.y * scale < monitor.h as f32);
            // 缺口只应有几个物理像素，不能明显缩小可用区域。
            assert!(monitor.w as f32 - size.x * scale <= 4.0);
            assert!(monitor.h as f32 - size.y * scale <= 4.0);
        }
    }

    #[test]
    fn long_shot_stitches_vertical_overlap() {
        let mut acc = page_frame(16, 0, 100);
        let next = page_frame(16, 20, 100);
        let added = append_long_frame(&mut acc, &next, false).expect("应找到重叠");
        assert_eq!(added, 20);
        assert_eq!(acc.height, 120);
        // 拼接口应连续：第 100 行对应页面第 100 行。
        assert_eq!(frame_row(&acc, 100), frame_row(&next, 80));
        assert_eq!(frame_row(&acc, 119), frame_row(&next, 99));
    }

    #[test]
    fn long_shot_stitches_horizontal_overlap() {
        // 横向：按列生成渐变色，用列坐标区分列。
        let make = |start_col: u32| {
            let (w, h) = (100u32, 12u32);
            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    let v = ((start_col + x) % 200) as u8;
                    rgba.extend_from_slice(&[v, v.wrapping_add(5), y as u8, 255]);
                }
            }
            Capture {
                width: w,
                height: h,
                rgba,
            }
        };
        let mut acc = make(0);
        let next = make(30);
        let added = append_long_frame(&mut acc, &next, true).expect("应找到重叠");
        assert_eq!(added, 30);
        assert_eq!(acc.width, 130);
        assert_eq!(frame_col(&acc, 100, 0), frame_col(&next, 70, 0));
        assert_eq!(frame_col(&acc, 129, 5), frame_col(&next, 99, 5));
    }

    #[test]
    fn long_shot_stops_when_no_new_content() {
        let mut acc = page_frame(16, 0, 100);
        let same = page_frame(16, 0, 100);
        assert_eq!(append_long_frame(&mut acc, &same, false), Some(0));
        assert_eq!(acc.height, 100);
    }
}
