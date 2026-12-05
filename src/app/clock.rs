//! 桌面时钟组件：数字/指针两种样式，可拖动、可配色、可透明。
//!
//! 约束：
//! - 直接绘制在主叠加层视口内，不新建窗口：不抢焦点、不进任务栏/Alt+Tab；
//! - 交互注册在背景之后、图标与盒子之前，图标/盒子优先命中，时钟不挡它们；
//! - 只在时间边界请求重绘（显示秒 → 每秒，否则 → 每分钟），空闲不产生满帧重绘；
//! - 位置/尺寸用物理像素存储（与盒子同一坐标语义），换屏/改分辨率后夹回工作区。

use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use egui::{Align2, Color32, FontFamily, FontId, Id, Mesh, Pos2, Rect, Sense, Shape, Stroke, Vec2};

use crate::config::{
    ClockConfig, ClockStyle, DialStyle, DigitalSkin, HandStyle, TickStyle, CLOCK_SIZE_RANGE,
};
use crate::platform::desktop::MonitorInfo;
use crate::platform::PxRect;
use crate::reminder::time::{civil_from_days, LocalTime, LocalZone, SystemZone};

use super::DeskApp;

/// 判定「仍在屏幕上」的最小可见面积比例；低于它整体移入最近显示器。
const VISIBLE_RATIO: f32 = 0.6;
/// 首次放置时距主屏工作区边缘的留白（物理像素）。
const PLACE_MARGIN: f32 = 28.0;

/// 当前本地时间（秒级）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ClockTime {
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// 0 = 周日 … 6 = 周六
    pub weekday: u8,
    pub month: u8,
    pub day: u8,
}

/// 当前本地时间（秒级）与当前秒内的小数进度（0.0..1.0）。
///
/// 时间显示与下一次重绘都基于同一次系统时间读取，避免跨秒读取导致
/// 「显示已经是下一秒、调度却按上一秒算」。
pub(super) fn now_clock_time_with_subsec() -> (ClockTime, f64) {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let utc = d.as_secs() as i64;
    let subsec = f64::from(d.subsec_nanos()) / 1e9;
    let local = SystemZone.utc_to_local(utc);
    (clock_time_from(utc, local), subsec)
}

/// 把 UTC 秒 + 本地时间（天/分）合成为时钟要显示的字段。
fn clock_time_from(utc: i64, local: LocalTime) -> ClockTime {
    let (_, month, day) = civil_from_days(local.day);
    ClockTime {
        hour: (local.minute / 60) as u8,
        minute: (local.minute % 60) as u8,
        second: utc.rem_euclid(60) as u8,
        weekday: local.weekday(),
        month: month as u8,
        day: day as u8,
    }
}

/// `HH:MM` 或 `HH:MM:SS`。
pub(super) fn format_time(t: &ClockTime, show_seconds: bool) -> String {
    if show_seconds {
        format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second)
    } else {
        format!("{:02}:{:02}", t.hour, t.minute)
    }
}

/// 日期行：`11月21日 周五`。
pub(super) fn format_date(t: &ClockTime) -> String {
    crate::i18n::trf(
        "{}月{}日 {}",
        &[&t.month, &t.day, &weekday_label(t.weekday)],
    )
}

/// 科技风的紧凑日期：`11-21 周五`（同样长度的数字段让 HUD 观感更整齐）。
pub(super) fn format_date_tech(t: &ClockTime) -> String {
    format!("{:02}-{:02} {}", t.month, t.day, weekday_label(t.weekday))
}

fn weekday_label(weekday: u8) -> &'static str {
    const NAMES: [&str; 7] = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];
    crate::i18n::tr(NAMES[weekday as usize % 7])
}

/// 时/分/秒针角度（弧度，0 = 12 点方向，顺时针）。
///
/// `use_seconds = false` 时时/分针只按整分计算，避免分钟刷新模式下偶尔因输入帧
/// 重绘导致指针轻微跳动。
pub(super) fn hand_angles(t: &ClockTime, use_seconds: bool) -> (f32, f32, f32) {
    let s = if use_seconds {
        f32::from(t.second)
    } else {
        0.0
    };
    let m = f32::from(t.minute) + s / 60.0;
    let h = f32::from(t.hour % 12) + m / 60.0;
    (
        h * std::f32::consts::TAU / 12.0,
        m * std::f32::consts::TAU / 60.0,
        s * std::f32::consts::TAU / 60.0,
    )
}

/// 角度 → 单位方向（屏幕坐标 y 向下）。
pub(super) fn hand_vector(angle: f32) -> Vec2 {
    Vec2::new(angle.sin(), -angle.cos())
}

/// 距离下一次整秒/整分边界的时间（含 12ms 余量，避免在边界前一刻醒来）。
///
/// `subsec` 是当前秒内已经走过的比例：调度必须从真实相位反算剩余时间，
/// 而不是固定睡 1.02 秒。固定间隔会累计 20ms/秒的相位漂移，漂过边界后
/// 就会表现为「某一秒多停一拍、下一次连跳两秒」。
pub(super) fn next_tick_secs(subsec: f64, second: u8, show_seconds: bool) -> f64 {
    const MARGIN: f64 = 0.012;
    let subsec = subsec.clamp(0.0, 0.999_999);
    let remaining = if show_seconds {
        1.0 - subsec
    } else {
        // 距下一个整分（秒数归零）还有多少秒。
        f64::from(60u16.saturating_sub(u16::from(second))) - subsec
    };
    remaining.max(0.001) + MARGIN
}

/// 时钟颜色按配置不透明度合成（保留 RGB，只改 alpha）。
pub(super) fn color_with_alpha(rgb: [u8; 3], alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], alpha)
}

/// 文字阴影不透明度：跟随主体透明度，始终保持「主体 : 阴影」的固定比例。
pub(super) fn shadow_alpha(alpha: u8) -> u8 {
    (u32::from(alpha) * 45 / 100) as u8
}

/// 组件横向比例：数字/翻页钟显示秒时保持字/卡片尺寸不变，只把宽度向右扩展。
fn clock_aspect(cfg: &ClockConfig) -> f32 {
    match cfg.style {
        ClockStyle::Digital => {
            if cfg.show_seconds {
                1.60
            } else {
                1.0
            }
        }
        ClockStyle::Flip => {
            if cfg.show_seconds {
                1.47
            } else {
                1.0
            }
        }
        ClockStyle::Analog => 1.0,
    }
}

/// 组件外框尺寸（物理像素）：高度取配置值，宽度按样式/秒位自然增长。
fn clock_pixel_size(cfg: &ClockConfig) -> (f32, f32) {
    let h = cfg
        .size
        .clamp(*CLOCK_SIZE_RANGE.start(), *CLOCK_SIZE_RANGE.end());
    (h * clock_aspect(cfg), h)
}

/// 组件外框（逻辑点）：位置与尺寸都以物理像素存储，这里统一换算。
fn clock_rect(cfg: &ClockConfig, scale: f32) -> Rect {
    let scale = scale.max(1.0);
    let (w, h) = clock_pixel_size(cfg);
    Rect::from_min_size(
        egui::pos2(cfg.x / scale, cfg.y / scale),
        Vec2::new(w / scale, h / scale),
    )
}

/// 时钟当前占用的逻辑矩形；未启用/整理层隐藏时返回 `None`。
///
/// 叠加层改成桌面子窗口后没有逐像素透明，窗口区域必须覆盖所有需要绘制的控件，
/// 时钟是其中之一。
impl DeskApp {
    pub(super) fn clock_region_rect(&self) -> Option<Rect> {
        if !self.cfg.clock.enabled || !self.overlay_visible || self.launcher_open {
            return None;
        }
        Some(self.clock_display_rect(self.scale.max(1.0)))
    }
}

/// 与单块显示器工作区的重叠面积。
fn overlap_area(x: f32, y: f32, w: f32, h: f32, work: PxRect) -> f32 {
    let left = x.max(work.x as f32);
    let top = y.max(work.y as f32);
    let right = (x + w).min(work.right() as f32);
    let bottom = (y + h).min(work.bottom() as f32);
    (right - left).max(0.0) * (bottom - top).max(0.0)
}

/// 全部工作区的包围盒（忽略 0 面积记录：虚拟显示驱动/枚举早期可能返回空工作区）。
fn union_bounds(monitors: &[MonitorInfo]) -> Option<(f32, f32, f32, f32)> {
    let mut left = f32::MAX;
    let mut top = f32::MAX;
    let mut right = f32::MIN;
    let mut bottom = f32::MIN;
    let mut found = false;
    for m in monitors.iter().filter(|m| m.work.w > 0 && m.work.h > 0) {
        found = true;
        left = left.min(m.work.x as f32);
        top = top.min(m.work.y as f32);
        right = right.max(m.work.right() as f32);
        bottom = bottom.max(m.work.bottom() as f32);
    }
    found.then_some((left, top, right, bottom))
}

/// 把左上角夹进给定矩形（允许组件比矩形大：此时贴住左上角）。
fn clamp_into(x: f32, y: f32, w: f32, h: f32, bounds: (f32, f32, f32, f32)) -> (f32, f32) {
    let (left, top, right, bottom) = bounds;
    (
        x.clamp(left, (right - w).max(left)),
        y.clamp(top, (bottom - h).max(top)),
    )
}

/// 拖动过程中的夹取：始终留在所有工作区的包围盒内，不会拖丢。
pub(super) fn clamp_clock_rect_to_union(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    monitors: &[MonitorInfo],
) -> (f32, f32) {
    let Some((left, top, right, bottom)) = union_bounds(monitors) else {
        return (x, y);
    };
    clamp_into(x, y, w, h, (left, top, right, bottom))
}

/// 正方形组件的兼容入口（测试与旧调用）。
#[cfg(test)]
pub(super) fn clamp_clock_to_union(
    x: f32,
    y: f32,
    size: f32,
    monitors: &[MonitorInfo],
) -> (f32, f32) {
    clamp_clock_rect_to_union(x, y, size, size, monitors)
}

/// 落定/显示器变化后的夹取：可见面积不足 60% 时整体移入最近显示器。
///
/// 之所以不能只做包围盒夹取：多屏错位摆放时包围盒里有「不属于任何屏」的空洞，
/// 只夹包围盒会让时钟落进空洞里完全看不见。
pub(super) fn settle_clock_rect(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    monitors: &[MonitorInfo],
) -> (f32, f32) {
    if monitors.is_empty() {
        return (x, y);
    }
    let valid: Vec<&MonitorInfo> = monitors
        .iter()
        .filter(|m| m.work.w > 0 && m.work.h > 0)
        .collect();
    if valid.is_empty() {
        return (x, y);
    }
    let best = valid
        .iter()
        .map(|m| overlap_area(x, y, w, h, m.work))
        .fold(0.0_f32, f32::max);
    if best >= w * h * VISIBLE_RATIO {
        return clamp_clock_rect_to_union(x, y, w, h, monitors);
    }
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let target = valid
        .iter()
        .min_by(|a, b| {
            let da = (a.work.x as f32 + a.work.w as f32 * 0.5 - cx).powi(2)
                + (a.work.y as f32 + a.work.h as f32 * 0.5 - cy).powi(2);
            let db = (b.work.x as f32 + b.work.w as f32 * 0.5 - cx).powi(2)
                + (b.work.y as f32 + b.work.h as f32 * 0.5 - cy).powi(2);
            da.total_cmp(&db)
        })
        .copied()
        .unwrap_or(&monitors[0]);
    let area = target.work;
    clamp_into(
        x,
        y,
        w,
        h,
        (
            area.x as f32,
            area.y as f32,
            area.right() as f32,
            area.bottom() as f32,
        ),
    )
}

/// 正方形组件的兼容入口（测试与旧调用）。
#[cfg(test)]
pub(super) fn settle_clock_pos(x: f32, y: f32, size: f32, monitors: &[MonitorInfo]) -> (f32, f32) {
    settle_clock_rect(x, y, size, size, monitors)
}

/// 负坐标表示「尚未放置」：此时不能参与夹取，否则会被拖到 (0,0)。
fn needs_placement(x: f32, y: f32) -> bool {
    x < 0.0 || y < 0.0
}

/// 九宫格快速定位锚点（时钟外框相对基准显示器工作区的对齐方式）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClockAnchor {
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

impl ClockAnchor {
    /// 设置页 3×3 网格的排列顺序（行优先）。
    pub(crate) const GRID: [[ClockAnchor; 3]; 3] = [
        [Self::TopLeft, Self::Top, Self::TopRight],
        [Self::Left, Self::Center, Self::Right],
        [Self::BottomLeft, Self::Bottom, Self::BottomRight],
    ];

    pub(crate) fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            Self::TopLeft => "左上",
            Self::Top => "顶部",
            Self::TopRight => "右上",
            Self::Left => "居左",
            Self::Center => "居中",
            Self::Right => "居右",
            Self::BottomLeft => "左下",
            Self::Bottom => "底部",
            Self::BottomRight => "右下",
        })
    }

    /// (列, 行)：0 = 起始边，1 = 居中，2 = 终止边。
    fn axes(self) -> (u8, u8) {
        match self {
            Self::TopLeft => (0, 0),
            Self::Top => (1, 0),
            Self::TopRight => (2, 0),
            Self::Left => (0, 1),
            Self::Center => (1, 1),
            Self::Right => (2, 1),
            Self::BottomLeft => (0, 2),
            Self::Bottom => (1, 2),
            Self::BottomRight => (2, 2),
        }
    }
}

/// 九宫格定位：外框贴边时保留与默认落位一致的 `margin`；屏幕比组件还小时贴左上，
/// 结果始终夹在工作区内（任务栏已在工作区之外，因此不会被压住）。
fn anchor_clock_rect(area: PxRect, w: f32, h: f32, anchor: ClockAnchor, margin: f32) -> (f32, f32) {
    let (col, row) = anchor.axes();
    let min_x = area.x as f32;
    let min_y = area.y as f32;
    let max_x = (area.right() as f32 - w).max(min_x);
    let max_y = (area.bottom() as f32 - h).max(min_y);
    let x = match col {
        0 => min_x + margin,
        2 => max_x - margin,
        _ => min_x + (area.w as f32 - w) * 0.5,
    };
    let y = match row {
        0 => min_y + margin,
        2 => max_y - margin,
        _ => min_y + (area.h as f32 - h) * 0.5,
    };
    (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
}

/// 正方形组件的兼容入口（测试与旧调用）。
#[cfg(test)]
fn anchor_clock_pos(area: PxRect, size: f32, anchor: ClockAnchor, margin: f32) -> (f32, f32) {
    anchor_clock_rect(area, size, size, anchor, margin)
}

/// 默认锚点：主屏顶部水平居中。
///
/// 只用于尚未保存过位置的配置；已有 x/y 的用户位置一律不动。
fn default_clock_rect(area: PxRect, w: f32, _h: f32, margin: f32) -> (f32, f32) {
    let x = area.x as f32 + ((area.w as f32 - w) * 0.5).max(0.0);
    let y = area.y as f32 + margin;
    (x, y)
}

/// 正方形组件的兼容入口（测试与旧调用）。
#[cfg(test)]
fn default_clock_pos(area: PxRect, size: f32, margin: f32) -> (f32, f32) {
    default_clock_rect(area, size, size, margin)
}

impl DeskApp {
    /// 时钟当前所在屏的工作区（按重叠面积最大者归属）；未放置或完全离屏时回退主屏。
    fn clock_work_area(&self) -> PxRect {
        let (x, y) = (self.cfg.clock.x, self.cfg.clock.y);
        if !needs_placement(x, y) {
            let (w, h) = clock_pixel_size(&self.cfg.clock);
            let mut best: Option<(f32, PxRect)> = None;
            for m in self
                .monitors
                .iter()
                .filter(|m| m.work.w > 0 && m.work.h > 0)
            {
                let area = overlap_area(x, y, w, h, m.work);
                if best.is_none_or(|(best, _)| area > best) {
                    best = Some((area, m.work));
                }
            }
            if let Some((area, work)) = best {
                if area > 0.0 {
                    return work;
                }
            }
        }
        crate::platform::desktop::primary_work_area()
    }

    /// 设置页九宫格定位：按「时钟当前所在屏」的工作区对齐并立即落盘。
    ///
    /// 与拖动共用同一份 x/y；落位后若显示器变化，仍由 `settle_clock_pos` 夹回可见区。
    pub(super) fn snap_clock_to(&mut self, anchor: ClockAnchor) {
        let (w, h) = clock_pixel_size(&self.cfg.clock);
        let area = self.clock_work_area();
        let (x, y) = anchor_clock_rect(area, w, h, anchor, PLACE_MARGIN);
        self.cfg.clock.x = x;
        self.cfg.clock.y = y;
        self.ctx.request_repaint();
        self.persist();
        log::info!(
            "桌面时钟快速定位：{} → ({:.0}, {:.0})，基准工作区 {},{},{}x{}",
            anchor.label(),
            x,
            y,
            area.x,
            area.y,
            area.w,
            area.h
        );
    }

    /// 首次启用/旧配置无位置时放到主屏顶部居中，并把越界位置夹回工作区。
    pub(super) fn ensure_clock_placement(&mut self) {
        self.cfg.clock.size = self
            .cfg
            .clock
            .size
            .clamp(*CLOCK_SIZE_RANGE.start(), *CLOCK_SIZE_RANGE.end());
        let area = crate::platform::desktop::primary_work_area();
        log::info!(
            "桌面时钟启动值 {},{}；主屏工作区 {},{},{}x{}；显示器 {} 块",
            self.cfg.clock.x,
            self.cfg.clock.y,
            area.x,
            area.y,
            area.w,
            area.h,
            self.monitors.len()
        );
        if needs_placement(self.cfg.clock.x, self.cfg.clock.y) {
            let (w, h) = clock_pixel_size(&self.cfg.clock);
            let (x, y) = default_clock_rect(area, w, h, PLACE_MARGIN);
            self.cfg.clock.x = x;
            self.cfg.clock.y = y;
            log::info!("桌面时钟默认放置：顶部居中 ({:.0}, {:.0})", x, y);
        }
        self.clamp_clock_to_work_area();
        log::info!(
            "桌面时钟：位置 {},{} 尺寸 {}px（{} 块显示器，缩放 {:.2}）",
            self.cfg.clock.x,
            self.cfg.clock.y,
            self.cfg.clock.size,
            self.monitors.len(),
            self.scale
        );
    }

    /// 显示器/分辨率变化后重新落位（只在位置真的变化时请求重绘）。
    pub(super) fn clamp_clock_to_work_area(&mut self) {
        // 负坐标是「尚未放置」的哨兵：此时不能夹取，否则会被拖到 (0,0)，
        // 下一次启动就再也不会走右上角的首次放置逻辑。
        if needs_placement(self.cfg.clock.x, self.cfg.clock.y) {
            return;
        }
        let (w, h) = clock_pixel_size(&self.cfg.clock);
        let (x, y) = settle_clock_rect(self.cfg.clock.x, self.cfg.clock.y, w, h, &self.monitors);
        if (x, y) != (self.cfg.clock.x, self.cfg.clock.y) {
            self.cfg.clock.x = x;
            self.cfg.clock.y = y;
            self.ctx.request_repaint();
        }
    }

    /// 实际显示外框：宽度随秒位增长后，若越过当前屏幕右缘就向左扩展；
    /// 只修正本帧的 rect，不改写已保存的 x，关掉秒位后能回到原位置。
    fn clock_display_rect(&self, scale: f32) -> Rect {
        let rect = clock_rect(&self.cfg.clock, scale);
        let area = self.clock_work_area();
        let scale = scale.max(1.0);
        let left = area.x as f32 / scale;
        let top = area.y as f32 / scale;
        let right = area.right() as f32 / scale;
        let bottom = area.bottom() as f32 / scale;
        let x = rect.left().clamp(left, (right - rect.width()).max(left));
        let y = rect.top().clamp(top, (bottom - rect.height()).max(top));
        Rect::from_min_size(egui::pos2(x, y), rect.size())
    }

    /// 指针是否落在时钟上（用于桌面框选/右键菜单避让）。
    pub(super) fn clock_contains(&self, pos: Pos2) -> bool {
        if !self.cfg.clock.enabled || !self.overlay_visible || self.launcher_open {
            return false;
        }
        // 必须用叠加层视口的实际 pixels_per_point：换分辨率后它与「有效 DPI 缩放」
        // 可能不一致，用错会把时钟画到屏幕外。
        self.clock_display_rect(self.ctx.pixels_per_point())
            .contains(pos)
    }

    /// 绘制时钟并处理拖动。必须在桌面背景之后、图标/盒子之前调用。
    pub(super) fn draw_clock(&mut self, ui: &mut egui::Ui) {
        if !self.cfg.clock.enabled || !self.overlay_visible || self.launcher_open {
            self.clock_drag = None;
            return;
        }
        let scale = ui.ctx().pixels_per_point().max(1.0);
        let rect = self.clock_display_rect(scale);
        let resp = ui.interact(rect, Id::unique("desktop-clock"), Sense::click_and_drag());

        if resp.hovered() {
            ui.ctx().set_cursor_icon(if resp.dragged() {
                egui::CursorIcon::Grabbing
            } else {
                egui::CursorIcon::Grab
            });
        }
        if resp.drag_started() {
            if let Some(p) = ui.input(|i| i.pointer.interact_pos()) {
                self.clock_drag = Some(p - rect.min);
            }
        }
        if resp.dragged() {
            if let (Some(grab), Some(p)) = (self.clock_drag, ui.input(|i| i.pointer.interact_pos()))
            {
                let nx = (p.x - grab.x) * scale;
                let ny = (p.y - grab.y) * scale;
                let (w, h) = clock_pixel_size(&self.cfg.clock);
                let (nx, ny) = clamp_clock_rect_to_union(nx, ny, w, h, &self.monitors);
                self.cfg.clock.x = nx;
                self.cfg.clock.y = ny;
            }
        }
        if resp.drag_stopped() {
            self.clock_drag = None;
            // 松手后落定：贴边/跨屏缝隙时整体移入最近工作区，再写盘。
            let (w, h) = clock_pixel_size(&self.cfg.clock);
            let (nx, ny) =
                settle_clock_rect(self.cfg.clock.x, self.cfg.clock.y, w, h, &self.monitors);
            self.cfg.clock.x = nx;
            self.cfg.clock.y = ny;
            self.persist();
        }

        // 右键快速切换表盘：选中即生效并落盘，不必打开设置页。
        // 表盘只属于指针样式；数字/翻页钟上不弹这个菜单，避免选了看不到变化。
        if self.cfg.clock.style == ClockStyle::Analog {
            let dial_before = self.cfg.clock.dial;
            resp.context_menu(|ui| {
                ui.set_min_width(132.0);
                ui.label(egui::RichText::new(crate::i18n::tr("表盘材质")).strong());
                ui.separator();
                for style in DialStyle::ALL {
                    let selected = self.cfg.clock.dial == style;
                    if ui.radio(selected, style.label()).clicked() {
                        self.cfg.clock.dial = style;
                        ui.close();
                    }
                }
            });
            if self.cfg.clock.dial != dial_before {
                self.persist();
                ui.ctx().request_repaint();
                log::info!("桌面时钟右键切换表盘：{}", self.cfg.clock.dial.label());
            }
        }

        let cfg = self.cfg.clock.clone();
        let rect = self.clock_display_rect(scale);
        let (time, subsec) = now_clock_time_with_subsec();
        match cfg.style {
            ClockStyle::Digital => paint_digital(ui, rect, &time, &cfg),
            ClockStyle::Analog => {
                paint_analog(ui, rect, &time, &cfg, self.cfg.desktop.animations, subsec)
            }
            ClockStyle::Flip => paint_flip(ui, rect, &time, &cfg, subsec),
        }
        // 只在时间边界醒来：显示秒 → 下一秒，否则 → 下一分钟。
        ui.ctx()
            .request_repaint_after(Duration::from_secs_f64(next_tick_secs(
                subsec,
                time.second,
                cfg.show_seconds,
            )));
    }
}

fn paint_text(
    painter: &egui::Painter,
    pos: Pos2,
    text: &str,
    font: FontId,
    color: Color32,
    shadow: Color32,
    shadow_dy: f32,
) {
    // 轻微下移的暗影让文字在任意壁纸上都能读清（与桌面名称同一手法）。
    painter.text(
        pos + Vec2::new(0.0, shadow_dy),
        Align2::CENTER_CENTER,
        text,
        font.clone(),
        shadow,
    );
    painter.text(pos, Align2::CENTER_CENTER, text, font, color);
}

fn digital_font(cfg: &ClockConfig, size: f32) -> FontId {
    let family = if cfg.digital_skin == DigitalSkin::Bold {
        // 界面已加载系统粗体中文字族；缺失时整族回退到常规字重，再靠偏移加粗兜底。
        FontFamily::Name("zh_bold".into())
    } else {
        FontFamily::Proportional
    };
    FontId::new(size, family)
}

fn paint_digital(ui: &egui::Ui, rect: Rect, t: &ClockTime, cfg: &ClockConfig) {
    let color = color_with_alpha(cfg.color, cfg.alpha);
    let center = rect.center();
    // 字号只由高度决定：显示秒时不再缩小字号，而是由组件整体向右加宽。
    let time_size = rect.height() * 0.30;
    let date_size = (rect.height() * 0.095).max(9.0);
    let time_center = if cfg.show_date {
        center - Vec2::new(0.0, rect.height() * 0.07)
    } else {
        center
    };
    if cfg.digital_skin == DigitalSkin::Capsule {
        // 胶囊底：固有深色材质，仅受整体不透明度影响；边框带一点主色。
        let painter = ui.painter();
        let panel = rect.shrink2(Vec2::new(rect.height() * 0.10, rect.height() * 0.16));
        // UI 令牌：大尺寸胶囊用 R_LG，小尺寸退到 R_MD。
        let radius = egui::CornerRadius::same(if rect.height() >= 160.0 {
            crate::ui::tokens::R_LG
        } else {
            crate::ui::tokens::R_MD
        });
        painter.rect_filled(
            panel,
            radius,
            rgb_with_alpha([14, 18, 26], alpha_of(cfg.alpha, 0.62)),
        );
        painter.rect_stroke(
            panel,
            radius,
            Stroke::new(1.0, fade(color, alpha_of(cfg.alpha, 0.35))),
            egui::StrokeKind::Inside,
        );
    }
    paint_digital_line(
        ui,
        time_center,
        &format_time(t, cfg.show_seconds),
        digital_font(cfg, time_size),
        color,
        cfg.digital_skin,
        cfg.alpha,
    );
    if cfg.show_date {
        paint_digital_line(
            ui,
            egui::pos2(center.x, center.y + rect.height() * 0.30),
            &format_date(t),
            digital_font(cfg, date_size),
            color,
            cfg.digital_skin,
            cfg.alpha,
        );
    }
}

/// 数字皮肤只改变字重/描边/发光/底，不改排版。
fn paint_digital_line(
    ui: &egui::Ui,
    pos: Pos2,
    text: &str,
    font: FontId,
    color: Color32,
    skin: DigitalSkin,
    alpha: u8,
) {
    let painter = ui.painter();
    let shadow = Color32::from_black_alpha(shadow_alpha(alpha));
    match skin {
        DigitalSkin::Plain => paint_text(painter, pos, text, font, color, shadow, 1.5),
        DigitalSkin::Bold => {
            // 真粗体 + 轻微四向偏移：字体缺失时仍有明显加粗，避免两种字重看起来一样。
            for (dx, dy) in [(-0.6, 0.0), (0.6, 0.0), (0.0, -0.6), (0.0, 0.6)] {
                painter.text(
                    pos + Vec2::new(dx, dy),
                    Align2::CENTER_CENTER,
                    text,
                    font.clone(),
                    color,
                );
            }
            paint_text(
                painter,
                pos,
                text,
                font,
                color,
                Color32::from_black_alpha(alpha_of(alpha, 0.60)),
                2.0,
            );
        }
        DigitalSkin::Outline => {
            // 深色描边：浅色壁纸上的可读性最好，主体仍是用户颜色。
            let outline = Color32::from_black_alpha(alpha_of(alpha, 0.80));
            for (dx, dy) in [
                (-1.4, 0.0),
                (1.4, 0.0),
                (0.0, -1.4),
                (0.0, 1.4),
                (-1.0, -1.0),
                (1.0, -1.0),
                (-1.0, 1.0),
                (1.0, 1.0),
            ] {
                painter.text(
                    pos + Vec2::new(dx, dy),
                    Align2::CENTER_CENTER,
                    text,
                    font.clone(),
                    outline,
                );
            }
            painter.text(pos, Align2::CENTER_CENTER, text, font, color);
        }
        DigitalSkin::Glow => {
            // 四向 + 对角低透明度副本近似辉光，只在时间边界绘制。
            let glow = fade(color, alpha_of(alpha, 0.24));
            for (dx, dy) in [
                (-2.0, 0.0),
                (2.0, 0.0),
                (0.0, -2.0),
                (0.0, 2.0),
                (-1.3, -1.3),
                (1.3, -1.3),
                (-1.3, 1.3),
                (1.3, 1.3),
            ] {
                painter.text(
                    pos + Vec2::new(dx, dy),
                    Align2::CENTER_CENTER,
                    text,
                    font.clone(),
                    glow,
                );
            }
            paint_text(painter, pos, text, font, color, shadow, 1.2);
        }
        DigitalSkin::Capsule => paint_text(painter, pos, text, font, color, shadow, 1.2),
    }
}

/// 单个翻页单元的动画状态：`prev` 是上一张卡面，`cur` 是当前数值。
#[derive(Clone, Copy)]
struct FlipUnit {
    prev: u8,
    cur: u8,
    start: f64,
}

/// 时/分/秒三个翻页单元的动画状态（秒位关闭时第三项不参与绘制）。
#[derive(Clone, Copy)]
struct FlipState {
    units: [FlipUnit; 3],
}

impl FlipState {
    fn new(values: [u8; 3]) -> Self {
        Self {
            units: values.map(|v| FlipUnit {
                prev: v,
                cur: v,
                start: f64::NEG_INFINITY,
            }),
        }
    }
}

/// 翻页时长（秒）：300–400ms 区间内取 320ms，让透视与明暗变化看得清。
const FLIP_SECS: f64 = crate::ui::tokens::M_ENTER as f64;

fn paint_flip(ui: &egui::Ui, rect: Rect, t: &ClockTime, cfg: &ClockConfig, subsec: f64) {
    let alpha = cfg.alpha;
    let painter = ui.painter();
    let values = [t.hour, t.minute, t.second];
    let count = if cfg.show_seconds { 3 } else { 2 };
    let now = ui.input(|i| i.time);

    let id = Id::unique("clock-flip-anim");
    let mut state = ui
        .ctx()
        .data(|d| d.get_temp::<FlipState>(id))
        .unwrap_or_else(|| FlipState::new(values));
    let mut animating = false;
    for (i, &value) in values.iter().enumerate().take(count) {
        let unit = &mut state.units[i];
        if unit.cur != value {
            unit.prev = unit.cur;
            unit.cur = value;
            // 动画从真实整秒边界起算，而不是从「检测到变化的那一帧」起算；
            // 这样即使唤醒晚了十几毫秒，翻页节奏仍与墙上时钟对齐。
            unit.start = now - subsec;
        }
        if now - unit.start < FLIP_SECS {
            animating = true;
        }
    }
    ui.ctx().data_mut(|d| d.insert_temp(id, state));

    // 浅色面板：参考图里整体浮在浅色底上，这里用很低的透明度，避免变成一块实心白板。
    let panel_rgb = mix_rgb([248, 249, 251], cfg.color, 0.06);
    let panel_radius = egui::CornerRadius::same(crate::ui::tokens::R_MD);
    painter.rect_filled(
        rect.shrink(rect.height() * 0.012),
        panel_radius,
        rgb_with_alpha(panel_rgb, alpha_of(alpha, 0.32)),
    );

    let pad_x = rect.height() * 0.045;
    let gap = rect.height() * 0.028;
    let date_h = if cfg.show_date {
        rect.height() * 0.17
    } else {
        0.0
    };
    let cards_h = (rect.height() - date_h) * 0.76;
    let cards_top = rect.top() + (rect.height() - date_h - cards_h) * 0.5;
    let group_w = rect.width() - pad_x * 2.0;
    let card_w = (group_w - gap * (count as f32 - 1.0)) / count as f32;
    let card_radius = egui::CornerRadius::same(crate::ui::tokens::R_MD);
    let font_size = (card_w * 0.72).min(cards_h * 0.84);
    let font = FontId::new(font_size, FontFamily::Name("zh_bold".into()));
    // 卡面是暖白纸色，混入少量用户色；数字用对比度化后的用户色。
    let paper_top = mix_rgb([252, 248, 240], cfg.color, 0.10);
    let paper_bottom = mix_rgb([242, 235, 223], cfg.color, 0.12);
    let digit = rgb_with_alpha(ink_rgb(cfg.color, true), alpha);
    let seam = rgb_with_alpha([36, 39, 46], alpha_of(alpha, 0.55));
    let seam_hi = Color32::from_white_alpha(alpha_of(alpha, 0.35));

    for (i, unit) in state.units.iter().take(count).enumerate() {
        let card = Rect::from_min_size(
            egui::pos2(rect.left() + pad_x + i as f32 * (card_w + gap), cards_top),
            Vec2::new(card_w, cards_h),
        );
        let elapsed = now - unit.start;
        let p = (elapsed / FLIP_SECS).clamp(0.0, 1.0) as f32;
        let seam_y = card.center().y;
        let top_half = Rect::from_min_max(card.min, egui::pos2(card.max.x, seam_y));
        let bottom_half = Rect::from_min_max(egui::pos2(card.min.x, seam_y), card.max);
        let prev_text = format!("{:02}", unit.prev);
        let cur_text = format!("{:02}", unit.cur);
        let flipping = p < 1.0 && unit.prev != unit.cur;
        // 换值点固定在 90°（纸片立起、投影高度为 0 的那一帧）：
        // 之前上下两半都显示旧值，之后都显示新值，避免半旧半新的一帧。
        let show_old = flipping && p < 0.5;

        // 柔和投影：三层由远及近，模拟纸片浮在面板上的环境光。
        for (dy, expand, a) in [
            (0.075, 0.050, 0.050),
            (0.045, 0.028, 0.080),
            (0.022, 0.012, 0.100),
        ] {
            painter.rect_filled(
                card.translate(Vec2::new(0.0, cards_h * dy))
                    .expand(cards_h * expand),
                card_radius,
                Color32::from_black_alpha(alpha_of(alpha, a)),
            );
        }
        // 1.5px 纸厚边：只从卡片底缘露出一条暖灰。
        painter.rect_filled(
            card.translate(Vec2::new(0.0, cards_h * 0.012))
                .shrink2(Vec2::new(cards_h * 0.006, 0.0)),
            card_radius,
            rgb_with_alpha(
                mix_rgb(paper_bottom, [170, 156, 132], 0.35),
                alpha_of(alpha, 0.85),
            ),
        );
        // 暖白竖向渐变 + 固定网格纸纤维（一次性生成，每帧只换算坐标）。
        rounded_rect_gradient(
            painter,
            card,
            cards_h * 0.12,
            rgb_with_alpha(paper_top, alpha_of(alpha, 0.98)),
            rgb_with_alpha(paper_bottom, alpha_of(alpha, 0.98)),
        );
        let paper_clip = painter.with_clip_rect(card);
        for fiber in paper_fibers() {
            let x0 = card.left() + fiber.x * card.width();
            let y0 = card.top() + fiber.y * card.height();
            let color = if fiber.light {
                Color32::from_white_alpha(alpha_of(alpha, 0.10))
            } else {
                rgb_with_alpha([176, 158, 128], alpha_of(alpha, 0.08))
            };
            paper_clip.line_segment(
                [
                    egui::pos2(x0, y0),
                    egui::pos2(x0 + fiber.dx * card.width(), y0 + fiber.dy * card.height()),
                ],
                Stroke::new(0.7, color),
            );
        }
        // 四角内侧的一圈微高光与外侧暖灰描边，让边缘有厚度而不是硬切。
        painter.rect_stroke(
            card.shrink(0.6),
            card_radius,
            Stroke::new(1.0, Color32::from_white_alpha(alpha_of(alpha, 0.22))),
            egui::StrokeKind::Inside,
        );
        painter.rect_stroke(
            card,
            card_radius,
            Stroke::new(1.0, rgb_with_alpha([198, 184, 160], alpha_of(alpha, 0.50))),
            egui::StrokeKind::Inside,
        );
        let (top_text, bottom_text) = if show_old {
            (&prev_text, &prev_text)
        } else {
            (&cur_text, &cur_text)
        };
        painter.with_clip_rect(top_half).text(
            card.center(),
            Align2::CENTER_CENTER,
            top_text,
            font.clone(),
            digit,
        );
        painter.with_clip_rect(bottom_half).text(
            card.center(),
            Align2::CENTER_CENTER,
            bottom_text,
            font.clone(),
            digit,
        );
        if flipping {
            // 下半张纸片以中缝为轴向上翻：0° 平铺在下半张，90° 立起，180° 贴到上半张。
            let theta = p * std::f32::consts::PI;
            let (sin_t, cos_t) = theta.sin_cos();
            let height = cards_h * 0.5 * cos_t.abs();
            if height > 0.75 {
                // 透视：自由边离观察者更远时收窄；翻起时压暗，贴回时恢复。
                let free_w = card_w * (1.0 - 0.12 * sin_t);
                let free_l = card.center().x - free_w * 0.5;
                let free_r = card.center().x + free_w * 0.5;
                let (y_free, y_seam) = if p < 0.5 {
                    (seam_y + height, seam_y)
                } else {
                    (seam_y - height, seam_y)
                };
                let shade = 0.30 * sin_t;
                let leaf_top = mix_rgb(paper_top, [92, 72, 48], shade);
                let leaf_bottom = mix_rgb(paper_bottom, [52, 40, 26], shade * 1.1);
                quad_gradient(
                    painter,
                    [
                        egui::pos2(free_l, y_free),
                        egui::pos2(free_r, y_free),
                        egui::pos2(card.right(), y_seam),
                        egui::pos2(card.left(), y_seam),
                    ],
                    rgb_with_alpha(leaf_top, alpha_of(alpha, 0.99)),
                    rgb_with_alpha(leaf_bottom, alpha_of(alpha, 0.99)),
                );
                // 纸片前半程带旧值下半张，越过 90° 后换成新值上半张。
                let leaf_text = if p < 0.5 { &prev_text } else { &cur_text };
                let clip = Rect::from_min_max(
                    egui::pos2(free_l, y_free.min(y_seam)),
                    egui::pos2(free_r, y_free.max(y_seam)),
                );
                let squash = cos_t.abs().clamp(0.05, 1.0);
                let leaf_font = FontId::new(
                    (font_size * squash).max(1.0),
                    FontFamily::Name("zh_bold".into()),
                );
                // 文字始终以中缝为中心，再按透视压缩；裁剪后只保留纸片所在的那半张。
                painter.with_clip_rect(clip).text(
                    egui::pos2(card.center().x, seam_y),
                    Align2::CENTER_CENTER,
                    leaf_text,
                    leaf_font,
                    digit,
                );
                // 自由边：贴回时带一道极细高光，翻起时转为环境阴影。
                let edge_hi = if p < 0.5 {
                    Color32::from_white_alpha(alpha_of(alpha, 0.16 * (1.0 - sin_t)))
                } else {
                    Color32::from_black_alpha(alpha_of(alpha, 0.18 * sin_t))
                };
                painter.line_segment(
                    [egui::pos2(free_l, y_free), egui::pos2(free_r, y_free)],
                    Stroke::new(1.1, edge_hi),
                );
                // 自由边的环境投影：翻得越高越深，分两层避免硬边。
                for (offset, width, strength) in [
                    (cards_h * 0.020, 2.5_f32, 0.10),
                    (cards_h * 0.045, 4.5, 0.05),
                ] {
                    let edge_y = if p < 0.5 {
                        y_free + offset
                    } else {
                        y_free - offset
                    };
                    painter.line_segment(
                        [egui::pos2(free_l, edge_y), egui::pos2(free_r, edge_y)],
                        Stroke::new(
                            width.max(1.0),
                            Color32::from_black_alpha(alpha_of(alpha, strength * sin_t)),
                        ),
                    );
                }
            }
            // 沿中缝的投影：纸片立起时最重，落回后消失。
            painter.rect_filled(
                Rect::from_center_size(
                    egui::pos2(card.center().x, seam_y),
                    Vec2::new(card_w, cards_h * 0.10),
                ),
                egui::CornerRadius::ZERO,
                Color32::from_black_alpha(alpha_of(alpha, 0.30 * sin_t)),
            );
        }
        // 中缝与两侧缺口。
        painter.line_segment(
            [
                egui::pos2(card.left() + 1.0, seam_y),
                egui::pos2(card.right() - 1.0, seam_y),
            ],
            Stroke::new(1.0, seam),
        );
        painter.line_segment(
            [
                egui::pos2(card.left() + 1.0, seam_y + 1.5),
                egui::pos2(card.right() - 1.0, seam_y + 1.5),
            ],
            Stroke::new(1.0, seam_hi),
        );
        let notch_w = (cards_h * 0.030).max(2.0);
        let notch_h = (cards_h * 0.10).max(3.0);
        for x in [card.left(), card.right() - notch_w] {
            painter.rect_filled(
                Rect::from_min_size(
                    egui::pos2(x, seam_y - notch_h * 0.5),
                    Vec2::new(notch_w, notch_h),
                ),
                egui::CornerRadius::same((notch_w * 0.5).round().clamp(0.0, 255.0) as u8),
                seam,
            );
        }
    }

    if cfg.show_date {
        let date_font = FontId::proportional((rect.height() * 0.075).max(9.0));
        paint_text(
            painter,
            egui::pos2(rect.center().x, rect.bottom() - date_h * 0.40),
            &format_date(t),
            date_font,
            digit,
            Color32::from_black_alpha(alpha_of(alpha, 0.30)),
            1.0,
        );
    }

    // 只在翻页期间补请求重绘；空闲仍由 draw_clock 的时间边界驱动。
    if animating {
        ui.ctx().request_repaint();
    }
}

/// 表盘几何（逻辑点）：所有材质共用同一外框，样式切换不改变组件占位。
#[derive(Clone, Copy)]
struct Face {
    center: Pos2,
    radius: f32,
    w: f32,
}

impl Face {
    fn new(rect: Rect) -> Self {
        let w = rect.width();
        Self {
            center: rect.center(),
            radius: (w * 0.5 - w * 0.05).max(1.0),
            w,
        }
    }

    fn polar(&self, angle: f32, dist: f32) -> Pos2 {
        self.center + hand_vector(angle) * dist
    }
}

/// 一次绘制里复用的颜色：指针/刻度用色 + 秒针强调色 + 整体不透明度。
#[derive(Clone, Copy)]
struct PaintColors {
    ink: Color32,
    accent: Color32,
    alpha: u8,
}

fn alpha_of(alpha: u8, factor: f32) -> u8 {
    (f32::from(alpha) * factor).round().clamp(0.0, 255.0) as u8
}

fn rgb_with_alpha(rgb: [u8; 3], alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], alpha)
}

fn fade(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

fn rgb_luma(rgb: [u8; 3]) -> f32 {
    (0.2126 * f32::from(rgb[0]) + 0.7152 * f32::from(rgb[1]) + 0.0722 * f32::from(rgb[2])) / 255.0
}

fn mix_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    [f(a[0], b[0]), f(a[1], b[1]), f(a[2], b[2])]
}

/// 指针/刻度的实际用色：浅色盘面自动压暗、深色盘面自动提亮。
///
/// 只改明度、保留色相，用户选的色相仍然生效；经典款不做这一处理，保持原行为。
fn ink_rgb(user: [u8; 3], light_face: bool) -> [u8; 3] {
    let l = rgb_luma(user);
    if light_face {
        if l <= 0.30 {
            return user;
        }
        let t = ((l - 0.20) / (l - 0.07)).clamp(0.0, 1.0);
        mix_rgb(user, [16, 16, 18], t)
    } else {
        if l >= 0.60 {
            return user;
        }
        let t = ((0.82 - l) / (1.0 - l)).clamp(0.0, 1.0);
        mix_rgb(user, [246, 248, 252], t)
    }
}

/// 秒针强调色：由用户颜色向材质色偏移（写实/卡通/水墨为红系，科技为青）。
fn accent_rgb(hands: HandStyle, light_face: bool, user: [u8; 3]) -> [u8; 3] {
    let tint = match hands {
        HandStyle::Classic => return user,
        HandStyle::Realistic => [198, 64, 52],
        HandStyle::Cartoon => [226, 74, 46],
        HandStyle::Ink => [176, 58, 46],
        HandStyle::Tech => [56, 214, 240],
        HandStyle::Baton => [226, 170, 58],
        HandStyle::Skeleton => [128, 142, 160],
        HandStyle::Leaf => [96, 148, 92],
    };
    ink_rgb(mix_rgb(user, tint, 0.6), light_face)
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        f(a.r(), b.r()),
        f(a.g(), b.g()),
        f(a.b(), b.b()),
        f(a.a(), b.a()),
    )
}

fn gradient_segments(radius: f32) -> usize {
    ((radius * 1.6) as usize).clamp(64, 192)
}

/// 顶点色竖向渐变圆：自适应分段 + 1.25pt 羽化环。
///
/// 旧实现固定 32 段且外沿是硬边，半径较大或高 DPR 时能看出多边形棱角；
/// 这里按半径加密分段，并在最外圈插一层透明顶点，让边缘按 alpha 自然淡出，
/// 不再依赖外圈描边去遮锯齿。
fn circle_gradient(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    top: Color32,
    bottom: Color32,
) {
    if radius <= 0.0 {
        return;
    }
    let segments = gradient_segments(radius);
    let feather = 1.25_f32.min(radius * 0.08);
    let inner_radius = (radius - feather).max(0.0);
    let color_at = |y: f32| {
        let t = ((y - (center.y - radius)) / (radius * 2.0)).clamp(0.0, 1.0);
        lerp_color(top, bottom, t)
    };
    let clear = |c: Color32| Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 0);

    let mut mesh = Mesh::default();
    mesh.vertices.push(egui::epaint::Vertex {
        pos: center,
        uv: Pos2::ZERO,
        color: color_at(center.y),
    });
    for i in 0..=segments {
        let angle = i as f32 / segments as f32 * std::f32::consts::TAU;
        let dir = Vec2::new(angle.sin(), -angle.cos());
        let pos = center + dir * inner_radius;
        mesh.vertices.push(egui::epaint::Vertex {
            pos,
            uv: Pos2::ZERO,
            color: color_at(pos.y),
        });
        let pos = center + dir * radius;
        mesh.vertices.push(egui::epaint::Vertex {
            pos,
            uv: Pos2::ZERO,
            color: clear(color_at(pos.y)),
        });
    }
    // 圆心扇形填满内侧，外侧再连一圈 alpha 渐变。
    for i in 0..segments as u32 {
        let inner_a = 1 + i * 2;
        let inner_b = inner_a + 2;
        mesh.add_triangle(0, inner_a, inner_b);
        mesh.add_triangle(inner_a, inner_b, inner_b + 1);
        mesh.add_triangle(inner_a, inner_b + 1, inner_a + 1);
    }
    painter.add(Shape::mesh(mesh));
}

/// 圆弧描边（用于金属高光/科技虚线环）；按弧长自适应细分，避免大半径下出现折线。
fn arc_stroke(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    stroke: Stroke,
    start: f32,
    end: f32,
) {
    let steps = (((end - start).abs() * radius / 2.5).ceil() as usize).clamp(16, 128);
    let points: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let a = start + (end - start) * i as f32 / steps as f32;
            center + hand_vector(a) * radius
        })
        .collect();
    painter.add(Shape::line(points, stroke));
}

/// 圆角矩形竖向渐变：用于翻页钟卡面，避免整块纯色。
fn rounded_rect_gradient(
    painter: &egui::Painter,
    rect: Rect,
    radius: f32,
    top: Color32,
    bottom: Color32,
) {
    let r = radius.clamp(0.0, rect.width().min(rect.height()) * 0.5);
    if r <= 0.0 {
        painter.rect_filled(rect, egui::CornerRadius::ZERO, top);
        return;
    }
    let mut points = Vec::with_capacity(40);
    let corners = [
        (
            rect.right() - r,
            rect.top() + r,
            -std::f32::consts::FRAC_PI_2,
            0.0,
        ),
        (
            rect.right() - r,
            rect.bottom() - r,
            0.0,
            std::f32::consts::FRAC_PI_2,
        ),
        (
            rect.left() + r,
            rect.bottom() - r,
            std::f32::consts::FRAC_PI_2,
            std::f32::consts::PI,
        ),
        (
            rect.left() + r,
            rect.top() + r,
            std::f32::consts::PI,
            std::f32::consts::PI * 1.5,
        ),
    ];
    for (cx, cy, a0, a1) in corners {
        for i in 0..=8 {
            let a = a0 + (a1 - a0) * i as f32 / 8.0;
            points.push(egui::pos2(cx + a.cos() * r, cy + a.sin() * r));
        }
    }
    let color_at = |y: f32| {
        let t = ((y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0);
        lerp_color(top, bottom, t)
    };
    let mut mesh = Mesh::default();
    mesh.vertices.push(egui::epaint::Vertex {
        pos: rect.center(),
        uv: Pos2::ZERO,
        color: color_at(rect.center().y),
    });
    for p in &points {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: *p,
            uv: Pos2::ZERO,
            color: color_at(p.y),
        });
    }
    let n = points.len() as u32;
    for i in 0..n {
        let next = 1 + (i + 1) % n;
        mesh.add_triangle(0, 1 + i, next);
    }
    painter.add(Shape::mesh(mesh));
}

/// 任意四边形竖向渐变（翻页纸片）。
fn quad_gradient(painter: &egui::Painter, points: [Pos2; 4], top: Color32, bottom: Color32) {
    let min_y = points.iter().map(|p| p.y).fold(f32::MAX, f32::min);
    let max_y = points.iter().map(|p| p.y).fold(f32::MIN, f32::max);
    let color_at = |y: f32| {
        let t = ((y - min_y) / (max_y - min_y).max(0.5)).clamp(0.0, 1.0);
        lerp_color(top, bottom, t)
    };
    let mut mesh = Mesh::default();
    for p in points {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: p,
            uv: Pos2::ZERO,
            color: color_at(p.y),
        });
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(Shape::mesh(mesh));
}

/// 翻页钟纸纤维（归一化坐标）：一次性生成，之后每帧只做坐标换算，不做随机重算。
#[derive(Clone, Copy)]
struct PaperFiber {
    x: f32,
    y: f32,
    dx: f32,
    dy: f32,
    light: bool,
}

fn paper_fibers() -> &'static [PaperFiber] {
    static FIBERS: OnceLock<Vec<PaperFiber>> = OnceLock::new();
    FIBERS.get_or_init(|| {
        let mut state = 0x9E37_79B9_u32;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as f32 / u32::MAX as f32
        };
        (0..96)
            .map(|_| PaperFiber {
                x: next(),
                y: next(),
                dx: (next() - 0.5) * 0.012,
                dy: (next() - 0.5) * 0.006,
                light: next() > 0.55,
            })
            .collect()
    })
}

fn paint_analog(
    ui: &egui::Ui,
    rect: Rect,
    t: &ClockTime,
    cfg: &ClockConfig,
    animate: bool,
    subsec: f64,
) {
    let face = Face::new(rect);
    let painter = ui.painter();
    let light = cfg.dial.is_light_face();
    let ink = if cfg.dial == DialStyle::Classic {
        cfg.color
    } else if cfg.dial == DialStyle::YinYang {
        // 黑白两半都需要可读：取压暗/提亮两个方向的中间值。
        mix_rgb(ink_rgb(cfg.color, true), ink_rgb(cfg.color, false), 0.5)
    } else {
        ink_rgb(cfg.color, light)
    };
    let colors = PaintColors {
        ink: rgb_with_alpha(ink, cfg.alpha),
        accent: rgb_with_alpha(accent_rgb(cfg.hands, light, cfg.color), cfg.alpha),
        alpha: cfg.alpha,
    };

    match cfg.dial {
        DialStyle::Classic => dial_classic(painter, face, colors, cfg.ticks),
        DialStyle::Realistic => dial_realistic(painter, face, colors, cfg.ticks),
        DialStyle::Cartoon => dial_cartoon(painter, face, colors, cfg.ticks),
        DialStyle::Ink => {
            let (hour_a, minute_a, second_a) = hand_angles(t, cfg.show_seconds);
            let motion = if animate {
                // 以「秒针/分针跳变」为起笔时刻：只在刚移动的那一拍飘出墨尾，
                // 动画播完就停止重绘，不引入常驻满帧刷新。
                let now = ui.input(|i| i.time);
                let key = if cfg.show_seconds {
                    100_000 + u32::from(t.second)
                } else {
                    u32::from(t.hour) * 60 + u32::from(t.minute)
                };
                let id = Id::unique("clock-ink-motion");
                let mut stored = ui.ctx().data(|d| d.get_temp::<(u32, f64)>(id));
                let start = match stored {
                    Some((k, ts)) if k == key => ts,
                    _ => {
                        let elapsed = if cfg.show_seconds {
                            subsec
                        } else {
                            f64::from(t.second) + subsec
                        };
                        stored = Some((key, now - elapsed));
                        now - elapsed
                    }
                };
                if let Some(v) = stored {
                    ui.ctx().data_mut(|d| d.insert_temp(id, v));
                }
                let duration = if cfg.show_seconds { 0.62 } else { 1.10 };
                let progress = ((now - start) / duration).clamp(0.0, 1.0) as f32;
                if progress < 1.0 {
                    // 墨尾是装饰动效，30fps 足够顺滑；满帧重绘会让常驻 CPU 翻倍
                    // （实测空闲 39-41fps、约 23% 单核）。
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(33));
                }
                InkMotion {
                    progress,
                    hour: hour_a,
                    minute: minute_a,
                    second: second_a,
                    show_seconds: cfg.show_seconds,
                }
            } else {
                InkMotion::STILL
            };
            dial_ink(painter, face, colors, cfg.ticks, motion);
        }
        DialStyle::Tech => dial_tech(painter, face, colors, cfg.ticks),
        DialStyle::Wood => dial_wood(painter, face, colors, cfg.ticks),
        DialStyle::Leather => dial_leather(painter, face, colors, cfg.ticks),
        DialStyle::Metal => dial_metal(painter, face, colors, cfg.ticks),
        DialStyle::Glass => dial_glass(painter, face, colors, cfg.ticks),
        DialStyle::Paper => dial_paper(painter, face, colors, cfg.ticks),
        DialStyle::Neon => dial_neon(painter, face, colors, cfg.ticks),
        DialStyle::Shichen => dial_shichen(painter, face, colors, cfg.ticks, t.hour),
        DialStyle::YinYang => {
            // 动效受「显示秒」与全局「平滑动画」共同控制；否则保持静态朝向。
            let now = ui.input(|i| i.time);
            let id = Id::unique("clock-yinyang-anim");
            let mut anim = ui
                .ctx()
                .data(|d| d.get_temp::<(u8, f64)>(id))
                .unwrap_or((t.second, f64::NEG_INFINITY));
            if anim.0 != t.second {
                // 与翻页钟相同：以整秒边界作为动画起点，避免唤醒抖动改变节奏。
                anim = (t.second, now - subsec);
            }
            let p = ((now - anim.1) / 0.26).clamp(0.0, 1.0) as f32;
            ui.ctx().data_mut(|d| d.insert_temp(id, anim));
            let (rotation, flow) = if animate && cfg.show_seconds {
                if p < 1.0 {
                    // 和墨尾一样限到 30fps：翻页时长 0.26s，满帧收益有限但 CPU 翻倍。
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(33));
                }
                let eased = p * p * (3.0 - 2.0 * p);
                let phase = f32::from(t.second) + eased;
                (
                    phase * std::f32::consts::TAU / 60.0,
                    (phase * std::f32::consts::TAU / 30.0).sin(),
                )
            } else {
                (0.0, 0.0)
            };
            dial_yin_yang(painter, face, colors, cfg.ticks, cfg.color, rotation, flow);
        }
    }
    if cfg.show_date {
        paint_analog_date(painter, face, t, cfg, colors);
    }
    paint_hands(painter, face, t, cfg, colors);
}

/// 统一的刻度覆盖：材质选「跟随材质」时各表盘用自己的画法，否则统一画 12 格。
fn paint_ticks(painter: &egui::Painter, face: Face, colors: PaintColors, ticks: TickStyle) {
    match ticks {
        TickStyle::Material | TickStyle::None => {}
        TickStyle::Short => {
            for i in 0..12 {
                let long = i % 3 == 0;
                let dir = hand_vector(i as f32 * std::f32::consts::TAU / 12.0);
                let outer = face.radius * 0.85;
                let inner = outer - face.radius * if long { 0.085 } else { 0.045 };
                painter.line_segment(
                    [face.center + dir * inner, face.center + dir * outer],
                    Stroke::new(
                        (face.w * if long { 0.014 } else { 0.008 }).max(1.0),
                        colors.ink,
                    ),
                );
            }
        }
        TickStyle::Roman => {
            const ROMAN: [&str; 12] = [
                "XII", "I", "II", "III", "IV", "V", "VI", "VII", "VIII", "IX", "X", "XI",
            ];
            let font = FontId::proportional((face.w * 0.072).max(7.0));
            for (i, label) in ROMAN.iter().enumerate() {
                let pos = face.polar(i as f32 * std::f32::consts::TAU / 12.0, face.radius * 0.72);
                painter.text(pos, Align2::CENTER_CENTER, *label, font.clone(), colors.ink);
            }
        }
    }
}

fn dial_classic(painter: &egui::Painter, face: Face, colors: PaintColors, ticks: TickStyle) {
    // 表盘：极淡的暗底，避免浅色壁纸上指针与背景糊在一起。
    painter.circle_filled(
        face.center,
        face.radius,
        Color32::from_black_alpha(alpha_of(colors.alpha, 0.22)),
    );
    painter.circle_stroke(
        face.center,
        face.radius,
        Stroke::new((face.w * 0.012).max(1.0), colors.ink),
    );

    if ticks != TickStyle::Material {
        paint_ticks(painter, face, colors, ticks);
        return;
    }
    // 12 个刻度，3/6/9/12 点位置加长加粗。
    for i in 0..12 {
        let long = i % 3 == 0;
        let dir = hand_vector(i as f32 * std::f32::consts::TAU / 12.0);
        let outer = face.radius - face.w * 0.03;
        let inner = outer - face.radius * if long { 0.16 } else { 0.09 };
        painter.line_segment(
            [face.center + dir * inner, face.center + dir * outer],
            Stroke::new(
                (face.w * if long { 0.018 } else { 0.010 }).max(1.0),
                colors.ink,
            ),
        );
    }
}

fn dial_realistic(painter: &egui::Painter, face: Face, colors: PaintColors, ticks: TickStyle) {
    let alpha = colors.alpha;
    let w = face.w;
    // 金属外圈：上亮下暗的竖向渐变。
    circle_gradient(
        painter,
        face.center,
        face.radius,
        rgb_with_alpha([236, 239, 244], alpha_of(alpha, 0.96)),
        rgb_with_alpha([146, 152, 162], alpha_of(alpha, 0.96)),
    );
    // 拉丝：外圈内沿半径方向的稀疏细线（确定性生成，不铺位图）。
    for i in 0..84 {
        let angle = i as f32 / 84.0 * std::f32::consts::TAU;
        let shade = if i % 2 == 0 {
            [255, 255, 255]
        } else {
            [120, 126, 136]
        };
        painter.line_segment(
            [
                face.polar(angle, face.radius * 0.815),
                face.polar(angle, face.radius * 0.965),
            ],
            Stroke::new(0.6, rgb_with_alpha(shade, alpha_of(alpha, 0.18))),
        );
    }
    // 内盘：近白微暖的渐变，压住壁纸杂色。
    let inner = face.radius * 0.80;
    circle_gradient(
        painter,
        face.center,
        inner,
        rgb_with_alpha([253, 253, 251], alpha_of(alpha, 0.98)),
        rgb_with_alpha([213, 217, 223], alpha_of(alpha, 0.98)),
    );
    // 内外圈交界与高光弧。
    painter.circle_stroke(
        face.center,
        inner,
        Stroke::new(
            (w * 0.006).max(1.0),
            rgb_with_alpha([70, 75, 84], alpha_of(alpha, 0.35)),
        ),
    );
    arc_stroke(
        painter,
        face.center,
        face.radius * 0.985,
        Stroke::new(
            (w * 0.010).max(1.0),
            Color32::from_white_alpha(alpha_of(alpha, 0.35)),
        ),
        -0.85,
        0.85,
    );
    arc_stroke(
        painter,
        face.center,
        face.radius * 0.985,
        Stroke::new(
            (w * 0.010).max(1.0),
            Color32::from_black_alpha(alpha_of(alpha, 0.18)),
        ),
        std::f32::consts::PI - 0.85,
        std::f32::consts::PI + 0.85,
    );
    // 60 分刻度；整点位置更长、用指针色。
    if ticks == TickStyle::Material {
        for i in 0..60 {
            let angle = i as f32 / 60.0 * std::f32::consts::TAU;
            let major = i % 5 == 0;
            let (from, to) = if major {
                (inner * 0.88, inner * 0.95)
            } else {
                (inner * 0.92, inner * 0.95)
            };
            let color = if major {
                colors.ink
            } else {
                rgb_with_alpha([90, 95, 104], alpha_of(alpha, 0.55))
            };
            let width = if major {
                (w * 0.009).max(1.0)
            } else {
                (w * 0.004).max(0.8)
            };
            painter.line_segment(
                [face.polar(angle, from), face.polar(angle, to)],
                Stroke::new(width, color),
            );
        }
    } else {
        paint_ticks(painter, face, colors, ticks);
    }
}

fn dial_cartoon(painter: &egui::Painter, face: Face, colors: PaintColors, ticks: TickStyle) {
    let alpha = colors.alpha;
    let w = face.w;
    let r = face.radius;
    // 奶油盘面：微暖渐变 + 深色厚描边（固有材质色，不随用户颜色）。
    circle_gradient(
        painter,
        face.center,
        r,
        rgb_with_alpha([255, 249, 230], alpha_of(alpha, 0.97)),
        rgb_with_alpha([255, 228, 182], alpha_of(alpha, 0.97)),
    );
    // 彩色波点：低透糖果色，让盘面有玩具感又不抢指针。
    for (dx, dy, rad, rgb) in [
        (-0.52, -0.30, 0.042, [116, 196, 184]),
        (0.46, -0.38, 0.030, [242, 148, 108]),
        (0.56, 0.10, 0.026, [116, 196, 184]),
        (-0.32, 0.34, 0.022, [242, 148, 108]),
        (-0.02, -0.55, 0.020, [242, 190, 96]),
        (0.20, 0.52, 0.018, [116, 196, 184]),
    ] {
        painter.circle_filled(
            face.center + Vec2::new(dx * r, dy * r),
            r * rad,
            rgb_with_alpha(rgb, alpha_of(alpha, 0.20)),
        );
    }
    // 内圈糖果细环 + 贴纸外框（粗描边 + 内侧高光）。
    painter.circle_stroke(
        face.center,
        r * 0.895,
        Stroke::new(
            (w * 0.006).max(1.2),
            rgb_with_alpha([242, 148, 108], alpha_of(alpha, 0.42)),
        ),
    );
    painter.circle_stroke(
        face.center,
        r - w * 0.011,
        Stroke::new(
            (w * 0.024).max(2.5),
            rgb_with_alpha([43, 39, 34], alpha_of(alpha, 0.96)),
        ),
    );
    painter.circle_stroke(
        face.center,
        r - w * 0.029,
        Stroke::new(
            (w * 0.005).max(1.0),
            Color32::from_white_alpha(alpha_of(alpha, 0.35)),
        ),
    );
    // 小星光：右上角两点十字闪光。
    for (dx, dy, s, rgb) in [
        (0.33, -0.50, 0.026, [242, 148, 108]),
        (0.55, -0.22, 0.016, [116, 196, 184]),
    ] {
        let c = face.center + Vec2::new(dx * r, dy * r);
        let len = r * s;
        let stroke = Stroke::new(
            (w * 0.003).max(0.8),
            rgb_with_alpha(rgb, alpha_of(alpha, 0.55)),
        );
        painter.line_segment([c + Vec2::new(-len, 0.0), c + Vec2::new(len, 0.0)], stroke);
        painter.line_segment([c + Vec2::new(0.0, -len), c + Vec2::new(0.0, len)], stroke);
    }
    // 12 个刻度；其他刻度样式统一覆盖。
    if ticks != TickStyle::Material {
        paint_ticks(painter, face, colors, ticks);
        return;
    }
    for i in 0..12 {
        let angle = i as f32 * std::f32::consts::TAU / 12.0;
        if i % 3 == 0 {
            // 四正位：深色描边糖果圆钮，12 点用朱红，其余薄荷绿。
            let p = face.polar(angle, r * 0.775);
            let rad = (w * 0.026).max(3.0);
            painter.circle_filled(p, rad, rgb_with_alpha([43, 39, 34], alpha_of(alpha, 0.95)));
            let core = if i == 0 {
                rgb_with_alpha([226, 74, 46], alpha)
            } else {
                rgb_with_alpha([116, 196, 184], alpha)
            };
            painter.circle_filled(p, rad * 0.60, core);
        } else {
            // 其余：短胖圆头胶囊刻度。
            capsule_hand(
                painter,
                face.center,
                angle,
                -(r * 0.800),
                r * 0.865,
                (w * 0.013).max(1.6),
                rgb_with_alpha([58, 52, 45], alpha_of(alpha, 0.90)),
            );
        }
    }
}

/// 水墨表盘指针飘墨的动效参数：`progress` 为本拍动画进度（1 = 静止）。
#[derive(Clone, Copy)]
struct InkMotion {
    progress: f32,
    hour: f32,
    minute: f32,
    second: f32,
    show_seconds: bool,
}

impl InkMotion {
    /// 关闭动画或未到跳变拍时的静止状态（不绘制飘动的雾）。
    const STILL: Self = Self {
        progress: 1.0,
        hour: 0.0,
        minute: 0.0,
        second: 0.0,
        show_seconds: false,
    };
}

fn dial_ink(
    painter: &egui::Painter,
    face: Face,
    colors: PaintColors,
    ticks: TickStyle,
    motion: InkMotion,
) {
    let alpha = colors.alpha;
    let w = face.w;
    let r = face.radius;
    let tau = std::f32::consts::TAU;

    // 1) 宣纸底：暖白竖向渐变，只保留少量纸纹，把画面让给留白。
    circle_gradient(
        painter,
        face.center,
        r,
        rgb_with_alpha([249, 245, 235], alpha_of(alpha, 0.96)),
        rgb_with_alpha([238, 230, 214], alpha_of(alpha, 0.96)),
    );
    for i in 0..40u32 {
        let a = hash01(11, i) * tau;
        let dist = r * (0.16 + hash01(13, i) * 0.80);
        let p = face.center + hand_vector(a) * dist;
        let ang = hash01(17, i) * tau;
        let len = r * (0.012 + hash01(19, i) * 0.030);
        let dir = Vec2::new(ang.cos(), ang.sin());
        painter.line_segment(
            [p, p + dir * len],
            Stroke::new(0.7, rgb_with_alpha([150, 136, 110], alpha_of(alpha, 0.09))),
        );
    }

    // 2) 淡朱红日：低透明度圆盘 + 更淡的光晕，作为整幅留白的焦点。
    let sun = face.center + Vec2::new(r * 0.24, -r * 0.30);
    painter.circle_filled(
        sun,
        r * 0.135,
        rgb_with_alpha([196, 90, 68], alpha_of(alpha, 0.10)),
    );
    painter.circle_filled(
        sun,
        r * 0.105,
        rgb_with_alpha([196, 84, 62], alpha_of(alpha, 0.24)),
    );

    // 3) 两层远山：尖峰起伏、向下淡出成雾，贴着圆形盘面自然收口。
    ink_ridge(
        painter,
        face,
        InkRidge {
            base: 0.38,
            amp: 0.22,
            phase: 0.7,
            peaks: [(-0.38, 0.34, 1.0), (0.30, 0.45, 0.62), (0.78, 0.30, 0.45)],
            rgb: [112, 120, 114],
            top_alpha: 0.16,
            bottom_alpha: 0.01,
        },
        alpha,
    );
    ink_ridge(
        painter,
        face,
        InkRidge {
            base: 0.72,
            amp: 0.20,
            phase: 2.5,
            peaks: [(-0.52, 0.40, 0.85), (0.20, 0.34, 1.0), (0.76, 0.35, 0.55)],
            rgb: [48, 54, 51],
            top_alpha: 0.30,
            bottom_alpha: 0.02,
        },
        alpha,
    );

    // 4) 飞鸟：三点淡墨小「人」字，落在左上方留白里。
    let bird_ink = rgb_with_alpha([56, 54, 50], alpha_of(alpha, 0.42));
    for (dx, dy, s) in [
        (-0.44, -0.34, 0.030),
        (-0.33, -0.43, 0.022),
        (-0.22, -0.30, 0.017),
    ] {
        let c = face.center + Vec2::new(dx * r, dy * r);
        let span = r * s;
        let wing = Stroke::new((w * 0.0035).max(0.8), bird_ink);
        painter.line_segment([c + Vec2::new(-span, span * 0.45), c], wing);
        painter.line_segment([c, c + Vec2::new(span, span * 0.45)], wing);
    }

    // 5) 外沿墨晕：断续淡墨外扩 + 细墨线，保留手绘感而不画成机械圆环。
    for (start, end, factor, seed) in [
        (-3.10, -0.30, 0.55, 71u32),
        (-0.02, 1.30, 0.46, 73),
        (1.46, 2.80, 0.50, 79),
    ] {
        ink_arc(
            painter,
            face.center,
            InkArc {
                radius: r * 1.004,
                width: (w * 0.024).max(2.5),
                start,
                end,
                seed,
            },
            rgb_with_alpha([60, 56, 50], alpha_of(alpha, factor * 0.10)),
        );
        ink_arc(
            painter,
            face.center,
            InkArc {
                radius: r * 0.997,
                width: (w * 0.0055).max(1.0),
                start,
                end,
                seed: seed + 17,
            },
            rgb_with_alpha([42, 40, 36], alpha_of(alpha, factor * 0.62)),
        );
    }

    // 6) 刻度：四正位长锋浓墨，其余短锋淡墨，每笔带淡墨托底。
    if ticks != TickStyle::Material {
        paint_ticks(painter, face, colors, ticks);
    } else {
        for i in 0..12u32 {
            let major = i % 3 == 0;
            let jitter = hash01(31, i) * 0.008;
            let angle = i as f32 * tau / 12.0;
            let outer = r * (0.855 + jitter);
            let inner = outer - r * if major { 0.18 } else { 0.065 };
            let half_w = (w * if major { 0.0115 } else { 0.0052 }).max(1.0);
            ink_tick(
                painter,
                face.center,
                InkTick {
                    angle,
                    inner,
                    outer,
                    half_w,
                    major,
                },
                colors.ink,
                alpha,
            );
        }
    }

    // 7) 指针墨雾：常态极淡地萦绕在指针周围；指针跳变后，
    //    更浓的一层雾向身后散开、膨胀并淡去，形成「跟随飘动」。
    for (angle, dist, seed) in [
        (motion.hour, r * 0.46, 601u32),
        (motion.minute, r * 0.68, 631),
    ] {
        ink_mist(
            painter,
            face,
            colors,
            InkMist {
                angle,
                dist,
                color: colors.ink,
                count: 7,
                alpha: 0.09,
                drift: 0.0,
                grow: 0.0,
                progress: 0.0,
                seed,
            },
        );
    }
    if motion.show_seconds {
        ink_mist(
            painter,
            face,
            colors,
            InkMist {
                angle: motion.second,
                dist: r * 0.78,
                color: colors.ink,
                count: 7,
                alpha: 0.09,
                drift: 0.0,
                grow: 0.0,
                progress: 0.0,
                seed: 661,
            },
        );
    }
    if motion.progress < 1.0 {
        let strength = (1.0 - motion.progress).powf(1.4);
        let (angle, dist) = if motion.show_seconds {
            (motion.second, r * 0.78)
        } else {
            (motion.minute, r * 0.68)
        };
        // 整只手的一层雾晕，把点状雾团连成一片。
        mist_puff(
            painter,
            face.polar(angle, dist * 0.86),
            r * 0.22,
            colors.ink,
            alpha_of(colors.alpha, 0.06 + 0.10 * strength),
            733,
        );
        ink_mist(
            painter,
            face,
            colors,
            InkMist {
                angle,
                dist,
                color: colors.ink,
                count: 12,
                alpha: 0.22 * strength,
                drift: 0.55,
                grow: 1.6,
                progress: motion.progress,
                seed: 907,
            },
        );
    }

    // 8) 朱印：左下角实心小印，压一道略亮的印边。
    let seal = Rect::from_center_size(
        face.center + Vec2::new(-r * 0.36, r * 0.40),
        Vec2::splat(r * 0.105),
    );
    painter.rect_filled(
        seal,
        egui::CornerRadius::same(1),
        rgb_with_alpha([178, 56, 44], alpha_of(alpha, 0.86)),
    );
    // 印面只保留一圈略亮的压印边，避免看起来像加号图标。
    painter.rect_stroke(
        seal.shrink(seal.width() * 0.16),
        egui::CornerRadius::same(0),
        Stroke::new(
            (w * 0.0028).max(0.7),
            rgb_with_alpha([214, 120, 96], alpha_of(alpha, 0.55)),
        ),
        egui::StrokeKind::Inside,
    );
}

/// 指针周围一层墨雾的参数。
#[derive(Clone, Copy)]
struct InkMist {
    angle: f32,
    dist: f32,
    color: Color32,
    count: u32,
    /// 相对表盘不透明度的浓度系数（0..1）。
    alpha: f32,
    /// 本拍向指针身后散开的弧度。
    drift: f32,
    /// 雾团随进度膨胀的倍率。
    grow: f32,
    progress: f32,
    seed: u32,
}

/// 在指针周围铺开若干软边雾团：位置、大小、浓淡都由确定性哈希扰动。
///
/// 播放时雾团向指针身后散开、膨胀并淡出，看起来像水墨被指针带起后
/// 慢慢洇散，而不是一条有硬边的拖尾。
fn ink_mist(painter: &egui::Painter, face: Face, colors: PaintColors, mist: InkMist) {
    let r = face.radius;
    let tau = std::f32::consts::TAU;
    for k in 0..mist.count {
        let s = mist.seed + k * 13;
        // 横向散开 ±0.22 rad，让雾团包住指针两侧而不是排成一条线。
        let spread = (hash01(s, 1) - 0.5) * 0.44;
        let swirl = (mist.progress * tau + hash01(s, 2) * tau).sin() * 0.05;
        let back = mist.drift * mist.progress * (0.35 + hash01(s, 3) * 0.65);
        let angle = mist.angle + spread + swirl - back;
        // 雾团沿指针从根部一直铺到针尖，而不是只堆在针尖附近。
        let dist = mist.dist * (0.52 + hash01(s, 4) * 0.50);
        let rad = r * (0.045 + hash01(s, 5) * 0.045) * (1.0 + mist.grow * mist.progress);
        // 越靠近指针越浓，向外逐渐稀薄，雾才像「萦绕」而不是一团团棉花。
        let a = mist.alpha * (0.55 + hash01(s, 6) * 0.45) * (1.0 - spread.abs() * 1.2);
        mist_puff(
            painter,
            face.polar(angle, dist),
            rad,
            mist.color,
            alpha_of(colors.alpha, a),
            s,
        );
    }
}

/// 软边墨雾团：中心最浓，按环向外平滑淡到 0，轮廓带轻微确定性抖动。
fn mist_puff(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    color: Color32,
    alpha: u8,
    seed: u32,
) {
    if radius <= 0.0 || alpha == 0 {
        return;
    }
    const RINGS: usize = 4;
    const SEG: usize = 20;
    let mut mesh = Mesh::default();
    mesh.vertices.push(egui::epaint::Vertex {
        pos: center,
        uv: Pos2::ZERO,
        color: fade(color, alpha),
    });
    for ring in 1..=RINGS {
        let frac = ring as f32 / RINGS as f32;
        let ring_color = fade(color, alpha_of(alpha, (1.0 - frac).powf(1.5)));
        for i in 0..SEG {
            let ang = i as f32 / SEG as f32 * std::f32::consts::TAU;
            let jitter = 0.92 + hash01(seed, (ring * SEG + i) as u32) * 0.16;
            mesh.vertices.push(egui::epaint::Vertex {
                pos: center + Vec2::new(ang.sin(), -ang.cos()) * (radius * frac * jitter),
                uv: Pos2::ZERO,
                color: ring_color,
            });
        }
    }
    // 中心扇形 + 环间四边形。
    for i in 0..SEG as u32 {
        let next = (i + 1) % SEG as u32;
        mesh.add_triangle(0, 1 + i, 1 + next);
    }
    for ring in 0..RINGS as u32 - 1 {
        let base = 1 + ring * SEG as u32;
        for i in 0..SEG as u32 {
            let next = (i + 1) % SEG as u32;
            mesh.add_triangle(base + i, base + next, base + SEG as u32 + i);
            mesh.add_triangle(base + next, base + SEG as u32 + next, base + SEG as u32 + i);
        }
    }
    painter.add(Shape::mesh(mesh));
}

/// 水墨远山的一层：山脊基准、峰形与从山脊向下的淡出。
#[derive(Clone, Copy)]
struct InkRidge {
    base: f32,
    amp: f32,
    phase: f32,
    /// 三座山峰的 (中心, 半宽, 相对高度)，叠加成起伏山脊。
    peaks: [(f32, f32, f32); 3],
    rgb: [u8; 3],
    top_alpha: f32,
    bottom_alpha: f32,
}

/// 远山：按列采样山峰轮廓，向圆形盘面底部连成网格并渐隐成雾。
fn ink_ridge(painter: &egui::Painter, face: Face, layer: InkRidge, alpha: u8) {
    let r = face.radius;
    const SAMPLES: usize = 96;
    let bottom_color = rgb_with_alpha(layer.rgb, alpha_of(alpha, layer.bottom_alpha));
    let mut mesh = Mesh::default();
    let mut crest: Vec<Pos2> = Vec::new();
    let mut prev: Option<(u32, u32)> = None;
    for i in 0..=SAMPLES {
        let nx = -0.995 + 1.99 * i as f32 / SAMPLES as f32;
        let chord = (1.0 - nx * nx).max(0.0).sqrt() * r * 0.995;
        // 三座山峰按高度叠加，形成圆滑起伏的山脊。
        let mut h = 0.0_f32;
        for (center, width, height) in layer.peaks {
            let d = ((nx - center) / width).abs();
            if d < 1.0 {
                h += height * (1.0 - d).powf(1.8);
            }
        }
        h += 0.02 * (nx * 9.0 + layer.phase).sin();
        let ridge = r * (layer.base - layer.amp * h);
        let top_y = ridge.min(chord - 0.5);
        if top_y >= chord - 1.0 {
            prev = None;
            continue;
        }
        let x = nx * r;
        let top = face.center + Vec2::new(x, top_y);
        let bottom = face.center + Vec2::new(x, chord);
        crest.push(top);
        // 沿山体横向做缓慢的浓淡变化，避免整片山像一块纯色。
        let shade = (1.0
            + 0.18 * (nx * 2.7 + layer.phase * 1.3).sin()
            + 0.08 * (nx * 6.0 + layer.phase).sin())
        .clamp(0.72, 1.28);
        let column_top = rgb_with_alpha(
            layer.rgb,
            alpha_of(alpha, (layer.top_alpha * shade).clamp(0.0, 1.0)),
        );
        let ia = mesh.vertices.len() as u32;
        mesh.vertices.push(egui::epaint::Vertex {
            pos: top,
            uv: Pos2::ZERO,
            color: column_top,
        });
        mesh.vertices.push(egui::epaint::Vertex {
            pos: bottom,
            uv: Pos2::ZERO,
            color: bottom_color,
        });
        if let Some((pt, pb)) = prev {
            mesh.add_triangle(pt, pb, ia);
            mesh.add_triangle(pb, ia + 1, ia);
        }
        prev = Some((ia, ia + 1));
    }
    painter.add(Shape::mesh(mesh));
    if crest.len() >= 2 {
        // 先铺一道更宽的淡墨作为洇边，再压一道细而实的山脊线。
        painter.add(Shape::line(
            crest.clone(),
            Stroke::new(
                (face.w * 0.012).max(2.0),
                rgb_with_alpha(layer.rgb, alpha_of(alpha, layer.top_alpha * 0.45)),
            ),
        ));
        painter.add(Shape::line(
            crest,
            Stroke::new(
                (face.w * 0.0032).max(0.8),
                rgb_with_alpha(layer.rgb, alpha_of(alpha, layer.top_alpha * 1.2)),
            ),
        ));
    }
}

fn dial_tech(painter: &egui::Painter, face: Face, colors: PaintColors, ticks: TickStyle) {
    let alpha = colors.alpha;
    let w = face.w;
    let r = face.radius;
    let accent = colors.accent;
    // 深色面板：上偏蓝、下近黑。
    circle_gradient(
        painter,
        face.center,
        r,
        rgb_with_alpha([13, 30, 43], alpha_of(alpha, 0.95)),
        rgb_with_alpha([3, 7, 12], alpha_of(alpha, 0.95)),
    );
    // 中心辉光：三层次第减弱的同心圆，近似径向光晕。
    for (scale, factor) in [(0.94, 0.030), (0.64, 0.035), (0.34, 0.045)] {
        painter.circle_filled(
            face.center,
            r * scale,
            fade(accent, alpha_of(alpha, factor)),
        );
    }
    // 扫描线：细密横线，弱到只增加质感。
    let step = (w * 0.030).max(3.0);
    let mut y = -r * 0.93;
    while y < r * 0.93 {
        let chord = (r * r - y * y).max(0.0).sqrt() * 0.93;
        painter.line_segment(
            [
                face.center + Vec2::new(-chord, y),
                face.center + Vec2::new(chord, y),
            ],
            Stroke::new(0.7, rgb_with_alpha([80, 200, 220], alpha_of(alpha, 0.035))),
        );
        y += step;
    }
    // 外圈发光：三层同心环近似辉光。
    for (scale, factor, width) in [(1.0, 0.30, 0.012), (0.97, 0.20, 0.008), (0.94, 0.10, 0.020)] {
        painter.circle_stroke(
            face.center,
            r * scale,
            Stroke::new((w * width).max(1.0), fade(accent, alpha_of(alpha, factor))),
        );
    }
    // 四象限定位括号：在 12/3/6/9 两侧各压一小段弧。
    for i in 0..4 {
        let axis = i as f32 * std::f32::consts::FRAC_PI_2;
        for side in [-1.0_f32, 1.0] {
            let mid = axis + side * 0.20;
            arc_stroke(
                painter,
                face.center,
                r * 0.885,
                Stroke::new((w * 0.011).max(1.2), fade(accent, alpha_of(alpha, 0.70))),
                mid - 0.10,
                mid + 0.10,
            );
        }
    }
    // 十字准星：极淡的横竖参考线。
    painter.line_segment(
        [
            face.center + Vec2::new(-r * 0.86, 0.0),
            face.center + Vec2::new(r * 0.86, 0.0),
        ],
        Stroke::new(0.6, fade(accent, alpha_of(alpha, 0.10))),
    );
    painter.line_segment(
        [
            face.center + Vec2::new(0.0, -r * 0.86),
            face.center + Vec2::new(0.0, r * 0.86),
        ],
        Stroke::new(0.6, fade(accent, alpha_of(alpha, 0.10))),
    );
    // 60 刻度：整点用发光强调色，其余用暗青；其他刻度样式统一覆盖。
    if ticks != TickStyle::Material {
        paint_ticks(painter, face, colors, ticks);
    } else {
        for i in 0..60 {
            let major = i % 5 == 0;
            let angle = i as f32 / 60.0 * std::f32::consts::TAU;
            let outer = r * 0.93;
            let inner = outer - r * if major { 0.115 } else { 0.042 };
            let from = face.polar(angle, inner);
            let to = face.polar(angle, outer);
            if major {
                glow_line(painter, from, to, (w * 0.009).max(0.9), accent);
            } else {
                painter.line_segment(
                    [from, to],
                    Stroke::new(
                        (w * 0.0045).max(0.7),
                        rgb_with_alpha([70, 150, 170], alpha_of(alpha, 0.50)),
                    ),
                );
            }
        }
    }
    // 内圈虚线弧 + 游标点：只画短弧段，像 HUD 刻度环。
    for i in 0..12 {
        let start = i as f32 / 12.0 * std::f32::consts::TAU + 0.10;
        arc_stroke(
            painter,
            face.center,
            r * 0.63,
            Stroke::new(
                (w * 0.004).max(0.8),
                rgb_with_alpha([46, 120, 140], alpha_of(alpha, 0.45)),
            ),
            start,
            start + 0.34,
        );
    }
    painter.circle_stroke(
        face.center,
        r * 0.215,
        Stroke::new((w * 0.003).max(0.7), fade(accent, alpha_of(alpha, 0.30))),
    );
}

fn dial_wood(painter: &egui::Painter, face: Face, colors: PaintColors, ticks: TickStyle) {
    let alpha = colors.alpha;
    let w = face.w;
    // 木盘：上暖下深的竖向渐变（固有材质色，不随用户颜色）。
    circle_gradient(
        painter,
        face.center,
        face.radius,
        rgb_with_alpha([176, 122, 70], alpha_of(alpha, 0.97)),
        rgb_with_alpha([108, 64, 32], alpha_of(alpha, 0.97)),
    );
    // 木纹：确定性正弦竖纹，超出盘面的点直接跳过（无位图）。
    for i in 0..9u32 {
        let base = -0.78 + i as f32 * 0.195;
        let phase = i as f32 * 1.7;
        let mut pts: Vec<Pos2> = Vec::new();
        for k in 0..=16u32 {
            let ty = -0.92 + k as f32 / 16.0 * 1.84;
            let jitter = (ty * 3.4 + phase).sin() * 0.045;
            let p = face.center + Vec2::new((base + jitter) * face.radius, ty * face.radius);
            if p.distance(face.center) <= face.radius * 0.94 {
                pts.push(p);
            }
        }
        if pts.len() >= 2 {
            painter.add(Shape::line(
                pts,
                Stroke::new(
                    (w * 0.0035).max(0.8),
                    rgb_with_alpha([78, 44, 22], alpha_of(alpha, 0.34)),
                ),
            ));
        }
    }
    // 黄铜外圈：亮铜描边 + 内侧暗线与高光弧（固有材质色）。
    painter.circle_stroke(
        face.center,
        face.radius * 0.985,
        Stroke::new(
            (w * 0.022).max(2.0),
            rgb_with_alpha([198, 156, 84], alpha_of(alpha, 0.95)),
        ),
    );
    painter.circle_stroke(
        face.center,
        face.radius * 0.952,
        Stroke::new(
            (w * 0.004).max(0.8),
            rgb_with_alpha([96, 62, 26], alpha_of(alpha, 0.55)),
        ),
    );
    arc_stroke(
        painter,
        face.center,
        face.radius * 0.985,
        Stroke::new(
            (w * 0.008).max(1.0),
            Color32::from_white_alpha(alpha_of(alpha, 0.30)),
        ),
        -0.9,
        0.3,
    );
    if ticks != TickStyle::Material {
        paint_ticks(painter, face, colors, ticks);
        return;
    }
    // 12 个刻度：每格外侧一颗铜钉 + 指针色短线。
    for i in 0..12 {
        let angle = i as f32 * std::f32::consts::TAU / 12.0;
        painter.circle_filled(
            face.polar(angle, face.radius * 0.80),
            (w * 0.008).max(1.2),
            rgb_with_alpha([216, 178, 106], alpha_of(alpha, 0.90)),
        );
        let long = i % 3 == 0;
        let outer = face.radius * 0.92;
        let inner = outer - face.radius * if long { 0.10 } else { 0.06 };
        painter.line_segment(
            [face.polar(angle, inner), face.polar(angle, outer)],
            Stroke::new((w * if long { 0.012 } else { 0.008 }).max(1.0), colors.ink),
        );
    }
}

fn dial_leather(painter: &egui::Painter, face: Face, colors: PaintColors, ticks: TickStyle) {
    let alpha = colors.alpha;
    let w = face.w;
    // 深棕皮革：上浅下深的渐变（固有材质色）。
    circle_gradient(
        painter,
        face.center,
        face.radius,
        rgb_with_alpha([96, 60, 42], alpha_of(alpha, 0.97)),
        rgb_with_alpha([46, 27, 19], alpha_of(alpha, 0.97)),
    );
    // 皮纹：确定性深浅小点，模拟荔枝纹。
    for i in 0..130u32 {
        let seed = i.wrapping_mul(2_246_822_519);
        let angle = (seed % 3600) as f32 / 3600.0 * std::f32::consts::TAU;
        let r = face.radius * (0.06 + ((seed >> 12) % 860) as f32 / 1000.0);
        let d = face.radius * (0.004 + ((seed >> 22) % 14) as f32 / 1000.0);
        let rgb = if i % 2 == 0 {
            [38, 22, 15]
        } else {
            [138, 96, 68]
        };
        painter.circle_filled(
            face.polar(angle, r),
            d,
            rgb_with_alpha(rgb, alpha_of(alpha, 0.22)),
        );
    }
    // 缝线：沿外缘的虚线短弧（固有米色线）。
    for i in 0..54 {
        let start = i as f32 / 54.0 * std::f32::consts::TAU;
        arc_stroke(
            painter,
            face.center,
            face.radius * 0.90,
            Stroke::new(
                (w * 0.006).max(1.0),
                rgb_with_alpha([236, 214, 168], alpha_of(alpha, 0.55)),
            ),
            start,
            start + 0.045,
        );
    }
    // 压边与内圈凹槽。
    painter.circle_stroke(
        face.center,
        face.radius * 0.995,
        Stroke::new(
            (w * 0.014).max(1.5),
            rgb_with_alpha([32, 18, 12], alpha_of(alpha, 0.90)),
        ),
    );
    painter.circle_stroke(
        face.center,
        face.radius * 0.855,
        Stroke::new(
            (w * 0.003).max(0.8),
            rgb_with_alpha([24, 14, 9], alpha_of(alpha, 0.35)),
        ),
    );
    if ticks != TickStyle::Material {
        paint_ticks(painter, face, colors, ticks);
        return;
    }
    for i in 0..12 {
        let long = i % 3 == 0;
        let angle = i as f32 * std::f32::consts::TAU / 12.0;
        let outer = face.radius * 0.82;
        let inner = outer - face.radius * if long { 0.11 } else { 0.06 };
        painter.line_segment(
            [face.polar(angle, inner), face.polar(angle, outer)],
            Stroke::new((w * if long { 0.012 } else { 0.007 }).max(1.0), colors.ink),
        );
    }
}

fn dial_metal(painter: &egui::Painter, face: Face, colors: PaintColors, ticks: TickStyle) {
    let alpha = colors.alpha;
    let w = face.w;
    // 钢质盘面：冷灰竖向渐变（固有材质色）。
    circle_gradient(
        painter,
        face.center,
        face.radius,
        rgb_with_alpha([250, 251, 253], alpha_of(alpha, 0.97)),
        rgb_with_alpha([176, 182, 192], alpha_of(alpha, 0.97)),
    );
    // 同心抛光纹：几圈明暗交替的细环。
    for (scale, light, factor) in [
        (0.90, true, 0.22),
        (0.78, false, 0.18),
        (0.64, true, 0.14),
        (0.46, false, 0.12),
    ] {
        let rgb = if light {
            [255, 255, 255]
        } else {
            [96, 102, 112]
        };
        painter.circle_stroke(
            face.center,
            face.radius * scale,
            Stroke::new(1.0, rgb_with_alpha(rgb, alpha_of(alpha, factor))),
        );
    }
    // 拉丝：外圈稀疏的径向细线。
    for i in 0..120u32 {
        let angle = i as f32 / 120.0 * std::f32::consts::TAU;
        let rgb = if i % 2 == 0 {
            [255, 255, 255]
        } else {
            [110, 116, 126]
        };
        painter.line_segment(
            [
                face.polar(angle, face.radius * 0.50),
                face.polar(angle, face.radius * 0.95),
            ],
            Stroke::new(0.6, rgb_with_alpha(rgb, alpha_of(alpha, 0.10))),
        );
    }
    // 斜向高光带：一块低透明度白色多边形，压出金属反光。
    painter.add(Shape::convex_polygon(
        vec![
            face.polar(-1.15, face.radius * 0.30),
            face.polar(-0.95, face.radius * 0.98),
            face.polar(-0.72, face.radius * 0.98),
            face.polar(-0.92, face.radius * 0.30),
        ],
        Color32::from_white_alpha(alpha_of(alpha, 0.10)),
        Stroke::NONE,
    ));
    // 倒角：外沿亮线 + 内沿暗线。
    painter.circle_stroke(
        face.center,
        face.radius * 0.992,
        Stroke::new(
            (w * 0.008).max(1.0),
            Color32::from_white_alpha(alpha_of(alpha, 0.55)),
        ),
    );
    painter.circle_stroke(
        face.center,
        face.radius * 0.94,
        Stroke::new(
            (w * 0.004).max(0.8),
            rgb_with_alpha([96, 102, 112], alpha_of(alpha, 0.30)),
        ),
    );
    if ticks != TickStyle::Material {
        paint_ticks(painter, face, colors, ticks);
        return;
    }
    // 60 分刻度：整点用指针色，其余深灰。
    for i in 0..60 {
        let major = i % 5 == 0;
        let angle = i as f32 / 60.0 * std::f32::consts::TAU;
        let outer = face.radius * 0.90;
        let inner = outer - face.radius * if major { 0.11 } else { 0.045 };
        let color = if major {
            colors.ink
        } else {
            rgb_with_alpha([88, 94, 104], alpha_of(alpha, 0.50))
        };
        let width = (w * if major { 0.009 } else { 0.004 }).max(0.8);
        painter.line_segment(
            [face.polar(angle, inner), face.polar(angle, outer)],
            Stroke::new(width, color),
        );
    }
}

fn dial_glass(painter: &egui::Painter, face: Face, colors: PaintColors, ticks: TickStyle) {
    let alpha = colors.alpha;
    let w = face.w;
    let r = face.radius;
    // 1) 更透的冷白→浅蓝玻璃底，壁纸会自然透出来。
    circle_gradient(
        painter,
        face.center,
        r,
        rgb_with_alpha([220, 238, 250], alpha_of(alpha, 0.22)),
        rgb_with_alpha([148, 184, 212], alpha_of(alpha, 0.18)),
    );
    // 2) 磨砂内圈：靠外缘的一圈雾面厚度。
    for (scale, band, factor) in [(0.962, 0.070, 0.050), (0.905, 0.040, 0.030)] {
        painter.circle_stroke(
            face.center,
            r * scale,
            Stroke::new(
                (r * band).max(2.0),
                Color32::from_white_alpha(alpha_of(alpha, factor)),
            ),
        );
    }
    // 3) 斜向反光带：按列生成柔和网格，横向透明度渐变，没有条纹。
    glass_sheen(painter, face, alpha);
    // 4) 边缘：亮白外沿 + 冷色细线，做出玻璃切边。
    painter.circle_stroke(
        face.center,
        r * 0.995,
        Stroke::new(
            (w * 0.010).max(1.0),
            Color32::from_white_alpha(alpha_of(alpha, 0.65)),
        ),
    );
    // 外沿暗线：浅色壁纸上也能勾出玻璃轮廓。
    painter.circle_stroke(
        face.center,
        r * 1.002,
        Stroke::new(
            (w * 0.0025).max(0.6),
            rgb_with_alpha([36, 52, 66], alpha_of(alpha, 0.18)),
        ),
    );
    painter.circle_stroke(
        face.center,
        r * 0.982,
        Stroke::new(
            (w * 0.003).max(0.6),
            rgb_with_alpha([70, 100, 130], alpha_of(alpha, 0.28)),
        ),
    );
    painter.circle_stroke(
        face.center,
        r * 0.930,
        Stroke::new(
            (w * 0.004).max(0.8),
            rgb_with_alpha([92, 138, 176], alpha_of(alpha, 0.38)),
        ),
    );
    // 5) 高光弧：左上主反光 + 内侧副反光 + 底部冷色回光。
    arc_stroke(
        painter,
        face.center,
        r * 0.965,
        Stroke::new(
            (w * 0.008).max(1.0),
            Color32::from_white_alpha(alpha_of(alpha, 0.60)),
        ),
        -2.45,
        -1.02,
    );
    arc_stroke(
        painter,
        face.center,
        r * 0.800,
        Stroke::new(
            (w * 0.010).max(1.0),
            Color32::from_white_alpha(alpha_of(alpha, 0.28)),
        ),
        -1.25,
        -0.15,
    );
    arc_stroke(
        painter,
        face.center,
        r * 0.900,
        Stroke::new(
            (w * 0.004).max(0.7),
            Color32::from_white_alpha(alpha_of(alpha, 0.20)),
        ),
        2.05,
        2.85,
    );
    arc_stroke(
        painter,
        face.center,
        r * 0.860,
        Stroke::new(
            (w * 0.008).max(0.8),
            rgb_with_alpha([60, 90, 120], alpha_of(alpha, 0.18)),
        ),
        std::f32::consts::PI - 0.7,
        std::f32::consts::PI + 0.5,
    );
    // 6) 柔光斑：三层同心圆代替硬边圆点，像玻璃上的漫反射。
    for (scale, factor) in [(0.135, 0.05), (0.085, 0.08), (0.040, 0.18)] {
        painter.circle_filled(
            face.center + Vec2::new(-r * 0.36, -r * 0.40),
            r * scale,
            Color32::from_white_alpha(alpha_of(alpha, factor)),
        );
    }
    // 7) 两粒微小气泡，增加玻璃质感但不喧宾夺主。
    for (dx, dy, rad) in [(0.42, -0.14, 0.016), (0.30, 0.36, 0.010)] {
        let p = face.center + Vec2::new(dx * r, dy * r);
        painter.circle_stroke(
            p,
            r * rad,
            Stroke::new(
                (w * 0.0018).max(0.6),
                Color32::from_white_alpha(alpha_of(alpha, 0.35)),
            ),
        );
    }
    if ticks != TickStyle::Material {
        paint_ticks(painter, face, colors, ticks);
        return;
    }
    // 8) 双色蚀刻刻度：深色描边 + 白色芯，浅/深壁纸上都能读清。
    for i in 0..12 {
        let long = i % 3 == 0;
        let angle = i as f32 * std::f32::consts::TAU / 12.0;
        let outer = r * 0.860;
        let inner = outer - r * if long { 0.120 } else { 0.055 };
        let a = face.polar(angle, inner);
        let b = face.polar(angle, outer);
        painter.line_segment(
            [a, b],
            Stroke::new(
                (w * if long { 0.015 } else { 0.009 }).max(1.4),
                rgb_with_alpha([38, 58, 78], alpha_of(alpha, 0.40)),
            ),
        );
        painter.line_segment(
            [a, b],
            Stroke::new(
                (w * if long { 0.006 } else { 0.004 }).max(0.8),
                Color32::from_white_alpha(alpha_of(alpha, 0.75)),
            ),
        );
    }
}

/// 玻璃斜向反光带：沿 45° 方向按列生成网格，横向透明度由边缘向中心渐强。
fn glass_sheen(painter: &egui::Painter, face: Face, alpha: u8) {
    let r = face.radius;
    let dir = Vec2::new(0.72, -0.69).normalized();
    let normal = Vec2::new(-dir.y, dir.x);
    let half_band = r * 0.20;
    // 四条纵向顶点：两侧全透，中间两级高光。
    let offsets = [-1.0_f32, -0.34, 0.34, 1.0];
    let alphas = [0.0_f32, 0.055, 0.055, 0.0];
    const COLS: usize = 28;
    let limit = r * 0.985;
    let mut mesh = Mesh::default();
    let mut prev: Option<[u32; 4]> = None;
    for i in 0..=COLS {
        let t = i as f32 / COLS as f32 * 2.0 - 1.0;
        let along = t * limit;
        let mut ids = [0u32; 4];
        for (row, off) in offsets.iter().enumerate() {
            let o = off * half_band;
            let max_along = (limit * limit - o * o).max(0.0).sqrt();
            let a = along.clamp(-max_along, max_along);
            ids[row] = mesh.vertices.len() as u32;
            mesh.vertices.push(egui::epaint::Vertex {
                pos: face.center + dir * a + normal * o,
                uv: Pos2::ZERO,
                color: Color32::from_white_alpha(alpha_of(alpha, alphas[row])),
            });
        }
        if let Some(pv) = prev {
            for row in 0..3 {
                mesh.add_triangle(pv[row], pv[row + 1], ids[row]);
                mesh.add_triangle(pv[row + 1], ids[row + 1], ids[row]);
            }
        }
        prev = Some(ids);
    }
    painter.add(Shape::mesh(mesh));
}

fn dial_paper(painter: &egui::Painter, face: Face, colors: PaintColors, ticks: TickStyle) {
    let alpha = colors.alpha;
    let w = face.w;
    // 米色纸张：微暖渐变（固有材质色）。
    circle_gradient(
        painter,
        face.center,
        face.radius,
        rgb_with_alpha([251, 248, 238], alpha_of(alpha, 0.97)),
        rgb_with_alpha([234, 226, 204], alpha_of(alpha, 0.97)),
    );
    // 点阵：规则网格小点，裁在盘面内。
    let step = (w * 0.073).max(3.0);
    let extent = face.radius * 0.84;
    let mut y = -extent;
    while y <= extent {
        let mut x = -extent;
        while x <= extent {
            if x * x + y * y <= extent * extent {
                painter.circle_filled(
                    face.center + Vec2::new(x, y),
                    (w * 0.0026).max(0.6),
                    rgb_with_alpha([150, 132, 96], alpha_of(alpha, 0.22)),
                );
            }
            x += step;
        }
        y += step;
    }
    // 页边双线 + 右下折角。
    painter.circle_stroke(
        face.center,
        face.radius * 0.992,
        Stroke::new(
            (w * 0.004).max(0.8),
            rgb_with_alpha([196, 178, 140], alpha_of(alpha, 0.55)),
        ),
    );
    painter.circle_stroke(
        face.center,
        face.radius * 0.90,
        Stroke::new(
            (w * 0.003).max(0.8),
            rgb_with_alpha([196, 178, 140], alpha_of(alpha, 0.30)),
        ),
    );
    painter.add(Shape::convex_polygon(
        vec![
            face.center + Vec2::new(face.radius * 0.36, face.radius * 0.62),
            face.center + Vec2::new(face.radius * 0.62, face.radius * 0.36),
            face.center + Vec2::new(face.radius * 0.62, face.radius * 0.62),
        ],
        rgb_with_alpha([226, 214, 186], alpha_of(alpha, 0.90)),
        Stroke::new(1.0, rgb_with_alpha([176, 156, 118], alpha_of(alpha, 0.55))),
    ));
    if ticks != TickStyle::Material {
        paint_ticks(painter, face, colors, ticks);
        return;
    }
    for i in 0..12 {
        let long = i % 3 == 0;
        let angle = i as f32 * std::f32::consts::TAU / 12.0;
        let outer = face.radius * 0.84;
        let inner = outer - face.radius * if long { 0.10 } else { 0.05 };
        painter.line_segment(
            [face.polar(angle, inner), face.polar(angle, outer)],
            Stroke::new((w * if long { 0.012 } else { 0.007 }).max(1.0), colors.ink),
        );
    }
}

fn dial_neon(painter: &egui::Painter, face: Face, colors: PaintColors, ticks: TickStyle) {
    let alpha = colors.alpha;
    let w = face.w;
    // 黑玻璃底：近黑渐变（固有材质色）。
    circle_gradient(
        painter,
        face.center,
        face.radius,
        rgb_with_alpha([13, 13, 22], alpha_of(alpha, 0.94)),
        rgb_with_alpha([4, 4, 8], alpha_of(alpha, 0.94)),
    );
    // 双色霓虹灯管：品红外圈 + 青色内圈，多层描边近似辉光（固有材质色）。
    let magenta = rgb_with_alpha([238, 74, 182], alpha);
    let cyan = rgb_with_alpha([72, 214, 240], alpha);
    for (scale, factor, width) in [
        (1.0, 0.18, 0.030),
        (0.965, 0.34, 0.016),
        (0.94, 0.55, 0.008),
    ] {
        painter.circle_stroke(
            face.center,
            face.radius * scale,
            Stroke::new((w * width).max(1.0), fade(magenta, alpha_of(alpha, factor))),
        );
    }
    for (scale, factor, width) in [(0.72, 0.14, 0.020), (0.70, 0.38, 0.008)] {
        painter.circle_stroke(
            face.center,
            face.radius * scale,
            Stroke::new((w * width).max(1.0), fade(cyan, alpha_of(alpha, factor))),
        );
    }
    if ticks != TickStyle::Material {
        paint_ticks(painter, face, colors, ticks);
        return;
    }
    // 12 个霓虹刻度：品红/青交替。
    for i in 0..12 {
        let major = i % 3 == 0;
        let angle = i as f32 * std::f32::consts::TAU / 12.0;
        let outer = face.radius * 0.88;
        let inner = outer - face.radius * if major { 0.13 } else { 0.07 };
        let color = if i % 2 == 0 { magenta } else { cyan };
        painter.line_segment(
            [face.polar(angle, inner), face.polar(angle, outer)],
            Stroke::new(
                (w * if major { 0.014 } else { 0.008 }).max(1.0),
                fade(color, alpha_of(alpha, 0.90)),
            ),
        );
    }
}

/// 阴阳鱼：阳底 + 阴半圆 + 上下两个半圆鱼腹，S 形分界随 `rotation` 旋转、随 `flow` 摆动。
fn dial_yin_yang(
    painter: &egui::Painter,
    face: Face,
    colors: PaintColors,
    ticks: TickStyle,
    user: [u8; 3],
    rotation: f32,
    flow: f32,
) {
    let alpha = colors.alpha;
    let r = face.radius;
    let center = face.center;
    // 两种主色都混入用户颜色；眼睛直接使用对方主色。
    let yang = rgb_with_alpha(mix_rgb([247, 244, 236], user, 0.18), alpha);
    let yin = rgb_with_alpha(mix_rgb([22, 23, 28], user, 0.22), alpha);
    let (sin, cos) = (rotation.sin(), rotation.cos());
    let rot = |v: Vec2| Vec2::new(v.x * cos - v.y * sin, v.x * sin + v.y * cos);
    let p = |x: f32, y: f32| center + rot(Vec2::new(x * r, y * r));

    painter.circle_filled(center, r, yang);
    // 阴色左半圆：从上极点沿左弧到下极点，回程由多边形自动闭合。
    let mut half: Vec<Pos2> = Vec::with_capacity(26);
    half.push(p(0.0, -1.0));
    for i in 1..24 {
        let th = i as f32 / 24.0 * std::f32::consts::PI;
        half.push(p(-th.sin(), -th.cos()));
    }
    half.push(p(0.0, 1.0));
    painter.add(Shape::convex_polygon(half, yin, Stroke::NONE));

    // 两个鱼腹：上为阴、下为阳；flow 让两个圆心反向轻微错位，分界因此缓慢流动。
    let bx = flow * 0.022;
    let bulb = 0.5;
    painter.circle_filled(p(bx, -bulb), r * bulb, yin);
    painter.circle_filled(p(-bx, bulb), r * bulb, yang);

    // 鱼眼随整圈呼吸一次（0° 与 360° 时最大），静止时保持 1.0。
    let breath = 1.0 - 0.12 * (0.5 - 0.5 * rotation.cos());
    let eye = r * 0.10 * breath;
    painter.circle_filled(p(-bx, bulb), eye, yin);
    painter.circle_filled(p(bx, -bulb), eye, yang);

    // 外圈固定，不随内部旋转，方便读数。
    painter.circle_stroke(
        center,
        r * 0.995,
        Stroke::new(
            (face.w * 0.006).max(1.0),
            fade(colors.ink, alpha_of(alpha, 0.55)),
        ),
    );
    if ticks != TickStyle::Material {
        paint_ticks(painter, face, colors, ticks);
    }
}

/// 十二地支，顺序与本文件的时辰环一致（子鼠、丑牛……亥猪）。
const SHICHEN_BRANCH: [&str; 12] = [
    "子", "丑", "寅", "卯", "辰", "巳", "午", "未", "申", "酉", "戌", "亥",
];

/// 小时 → 时辰序号：子时（23:00–00:59）为 0，此后每两小时进一位。
fn shichen_index(hour: u8) -> usize {
    ((u16::from(hour) + 1) % 24 / 2) as usize
}

/// 十二时辰：绢帛底 + 地支环，中心放大显示当前时辰对应的生肖。
fn dial_shichen(
    painter: &egui::Painter,
    face: Face,
    colors: PaintColors,
    ticks: TickStyle,
    hour: u8,
) {
    let alpha = colors.alpha;
    let w = face.w;
    let r = face.radius;
    let center = face.center;
    let idx = shichen_index(hour);
    let vermilion = rgb_with_alpha([162, 58, 44], alpha);
    let ink = rgb_with_alpha([46, 40, 34], alpha_of(alpha, 0.82));

    // 1) 绢帛底：暖白竖向渐变 + 极淡的横向绢纹。
    circle_gradient(
        painter,
        center,
        r,
        rgb_with_alpha([252, 247, 232], alpha_of(alpha, 0.97)),
        rgb_with_alpha([232, 214, 184], alpha_of(alpha, 0.97)),
    );
    for i in 0..22u32 {
        let y = center.y + (hash01(41, i) - 0.5) * r * 1.9;
        let half = ((r * r - (y - center.y).powi(2)).max(0.0)).sqrt() * 0.94;
        let x0 = center.x - half + hash01(43, i) * half * 0.2;
        let x1 = center.x + half - hash01(47, i) * half * 0.2;
        painter.line_segment(
            [egui::pos2(x0, y), egui::pos2(x1, y)],
            Stroke::new(0.6, rgb_with_alpha([150, 120, 84], alpha_of(alpha, 0.05))),
        );
    }

    // 2) 内外朱环。
    painter.circle_stroke(
        center,
        r * 0.995,
        Stroke::new((w * 0.006).max(1.0), vermilion),
    );
    painter.circle_stroke(
        center,
        r * 0.80,
        Stroke::new(
            (w * 0.003).max(0.7),
            rgb_with_alpha([162, 58, 44], alpha_of(alpha, 0.38)),
        ),
    );

    // 3) 十二地支：当前时辰用朱印圆底反白，其余浓墨。
    let branch_font = FontId::proportional((w * 0.072).max(crate::ui::tokens::T_MIN));
    for (i, label) in SHICHEN_BRANCH.iter().enumerate() {
        let angle = i as f32 * std::f32::consts::TAU / 12.0;
        let pos = center + hand_vector(angle) * (r * 0.715);
        if i == idx {
            painter.circle_filled(pos, r * 0.092, vermilion);
            painter.text(
                pos,
                Align2::CENTER_CENTER,
                *label,
                branch_font.clone(),
                rgb_with_alpha([252, 244, 226], alpha),
            );
        } else {
            painter.text(pos, Align2::CENTER_CENTER, *label, branch_font.clone(), ink);
        }
    }

    // 4) 中心圆牌：卡通生肖 + 时辰名 + 日期。
    let medallion = r * 0.55;
    painter.circle_filled(
        center,
        medallion,
        rgb_with_alpha([247, 236, 214], alpha_of(alpha, 0.95)),
    );
    painter.circle_stroke(
        center,
        medallion,
        Stroke::new(
            (w * 0.0028).max(0.8),
            rgb_with_alpha([162, 58, 44], alpha_of(alpha, 0.55)),
        ),
    );
    let animal = center + Vec2::new(0.0, -r * 0.10);
    painter.circle_filled(
        animal,
        r * 0.40,
        Color32::from_white_alpha(alpha_of(alpha, 0.35)),
    );
    // 放大 18% 绘制，让生肖在圆牌里更醒目。
    zodiac_face(painter, animal, r * 1.18, idx, alpha);
    painter.text(
        center + Vec2::new(0.0, r * 0.24),
        Align2::CENTER_CENTER,
        crate::i18n::trf("{}时", &[&SHICHEN_BRANCH[idx]]),
        FontId::proportional((w * 0.072).max(crate::ui::tokens::T_MIN)),
        ink,
    );

    // 5) 外圈刻度：朱红短线，四正位加长。
    if ticks == TickStyle::Material {
        for i in 0..12u32 {
            let angle = i as f32 / 12.0 * std::f32::consts::TAU;
            let major = i % 3 == 0;
            let inner = r * if major { 0.902 } else { 0.922 };
            painter.line_segment(
                [
                    center + hand_vector(angle) * inner,
                    center + hand_vector(angle) * (r * 0.952),
                ],
                Stroke::new(
                    (w * if major { 0.0065 } else { 0.0034 }).max(0.7),
                    rgb_with_alpha([162, 58, 44], alpha_of(alpha, 0.62)),
                ),
            );
        }
    } else {
        paint_ticks(painter, face, colors, ticks);
    }
}

/// 椭圆采样点（不含闭合重复点）。
fn ellipse_points(center: Pos2, rx: f32, ry: f32, steps: usize) -> Vec<Pos2> {
    (0..steps)
        .map(|i| {
            let a = i as f32 / steps as f32 * std::f32::consts::TAU;
            center + Vec2::new(a.cos() * rx, a.sin() * ry)
        })
        .collect()
}

fn fill_ellipse(
    painter: &egui::Painter,
    center: Pos2,
    rx: f32,
    ry: f32,
    steps: usize,
    color: Color32,
) {
    if rx <= 0.0 || ry <= 0.0 {
        return;
    }
    painter.add(Shape::convex_polygon(
        ellipse_points(center, rx, ry, steps),
        color,
        Stroke::NONE,
    ));
}

/// 旋转椭圆：耳廓、垂耳等有朝向的部件使用。
fn fill_ellipse_rot(
    painter: &egui::Painter,
    center: Pos2,
    rx: f32,
    ry: f32,
    angle: f32,
    steps: usize,
    color: Color32,
) {
    if rx <= 0.0 || ry <= 0.0 {
        return;
    }
    let (sin, cos) = (angle.sin(), angle.cos());
    let points: Vec<Pos2> = ellipse_points(Pos2::ZERO, rx, ry, steps)
        .into_iter()
        .map(|p| center + Vec2::new(p.x * cos - p.y * sin, p.x * sin + p.y * cos))
        .collect();
    painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
}

/// 二次贝塞尔描边：嘴、须、角等细节共用。
fn stroke_curve(painter: &egui::Painter, from: Pos2, ctrl: Pos2, to: Pos2, stroke: Stroke) {
    const STEPS: usize = 14;
    let points: Vec<Pos2> = (0..=STEPS)
        .map(|i| {
            let t = i as f32 / STEPS as f32;
            let u = 1.0 - t;
            let p =
                from.to_vec2() * (u * u) + ctrl.to_vec2() * (2.0 * u * t) + to.to_vec2() * (t * t);
            egui::pos2(p.x, p.y)
        })
        .collect();
    painter.add(Shape::line(points, stroke));
}

/// 生肖共用的眼睛：两点墨瞳 + 高光。
fn zodiac_eyes(painter: &egui::Painter, c: Pos2, r: f32, alpha: u8) {
    for side in [-1.0_f32, 1.0] {
        let eye = c + Vec2::new(side * r * 0.075, -r * 0.015);
        painter.circle_filled(eye, r * 0.026, rgb_with_alpha([38, 32, 30], alpha));
        painter.circle_filled(
            eye + Vec2::new(-r * 0.008, -r * 0.009),
            r * 0.009,
            Color32::from_white_alpha(alpha_of(alpha, 0.90)),
        );
    }
}

/// 生肖共用的微笑：一段下弯的细线。
fn zodiac_smile(painter: &egui::Painter, c: Pos2, r: f32, alpha: u8) {
    stroke_curve(
        painter,
        c + Vec2::new(-r * 0.05, r * 0.075),
        c + Vec2::new(0.0, r * 0.10),
        c + Vec2::new(r * 0.05, r * 0.075),
        Stroke::new(
            (r * 0.008).max(0.8),
            rgb_with_alpha([58, 42, 38], alpha_of(alpha, 0.80)),
        ),
    );
}

/// 生肖共用的腮红。
fn zodiac_blush(painter: &egui::Painter, c: Pos2, r: f32, alpha: u8, rgb: [u8; 3]) {
    for side in [-1.0_f32, 1.0] {
        fill_ellipse(
            painter,
            c + Vec2::new(side * r * 0.135, r * 0.05),
            r * 0.045,
            r * 0.028,
            16,
            rgb_with_alpha(rgb, alpha_of(alpha, 0.30)),
        );
    }
}

/// 按时辰序号绘制卡通生肖头像（子鼠、丑牛……亥猪）。
fn zodiac_face(painter: &egui::Painter, c: Pos2, r: f32, idx: usize, alpha: u8) {
    match idx % 12 {
        0 => zodiac_rat(painter, c, r, alpha),
        1 => zodiac_ox(painter, c, r, alpha),
        2 => zodiac_tiger(painter, c, r, alpha),
        3 => zodiac_rabbit(painter, c, r, alpha),
        4 => zodiac_dragon(painter, c, r, alpha),
        5 => zodiac_snake(painter, c, r, alpha),
        6 => zodiac_horse(painter, c, r, alpha),
        7 => zodiac_goat(painter, c, r, alpha),
        8 => zodiac_monkey(painter, c, r, alpha),
        9 => zodiac_rooster(painter, c, r, alpha),
        10 => zodiac_dog(painter, c, r, alpha),
        _ => zodiac_pig(painter, c, r, alpha),
    }
}

fn zodiac_rat(painter: &egui::Painter, c: Pos2, r: f32, alpha: u8) {
    let fur = rgb_with_alpha([172, 168, 164], alpha);
    for side in [-1.0_f32, 1.0] {
        painter.circle_filled(c + Vec2::new(side * r * 0.14, -r * 0.13), r * 0.095, fur);
        painter.circle_filled(
            c + Vec2::new(side * r * 0.14, -r * 0.13),
            r * 0.055,
            rgb_with_alpha([236, 176, 180], alpha),
        );
    }
    painter.circle_filled(c, r * 0.20, fur);
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, r * 0.06),
        r * 0.115,
        r * 0.085,
        22,
        rgb_with_alpha([218, 212, 206], alpha),
    );
    painter.circle_filled(
        c + Vec2::new(0.0, r * 0.055),
        r * 0.022,
        rgb_with_alpha([226, 120, 128], alpha),
    );
    // 胡须：左右各三根。
    for side in [-1.0_f32, 1.0] {
        for k in 0..3u32 {
            let y = r * (0.02 + k as f32 * 0.025);
            painter.line_segment(
                [
                    c + Vec2::new(side * r * 0.11, y),
                    c + Vec2::new(side * r * 0.24, y - r * 0.02),
                ],
                Stroke::new(
                    (r * 0.004).max(0.6),
                    rgb_with_alpha([120, 108, 100], alpha_of(alpha, 0.70)),
                ),
            );
        }
    }
    zodiac_eyes(painter, c, r, alpha);
    zodiac_smile(painter, c, r, alpha);
    zodiac_blush(painter, c, r, alpha, [228, 140, 148]);
}

fn zodiac_ox(painter: &egui::Painter, c: Pos2, r: f32, alpha: u8) {
    let fur = rgb_with_alpha([158, 120, 88], alpha);
    let dark = rgb_with_alpha([122, 90, 66], alpha);
    let horn = rgb_with_alpha([236, 224, 196], alpha);
    for side in [-1.0_f32, 1.0] {
        // 牛角：由额角向外上方弯出。
        stroke_curve(
            painter,
            c + Vec2::new(side * r * 0.08, -r * 0.17),
            c + Vec2::new(side * r * 0.24, -r * 0.26),
            c + Vec2::new(side * r * 0.31, -r * 0.10),
            Stroke::new((r * 0.045).max(2.0), horn),
        );
        fill_ellipse(
            painter,
            c + Vec2::new(side * r * 0.21, -r * 0.045),
            r * 0.07,
            r * 0.042,
            18,
            dark,
        );
    }
    painter.circle_filled(c, r * 0.20, fur);
    // 额前毛。
    painter.add(Shape::convex_polygon(
        vec![
            c + Vec2::new(-r * 0.05, -r * 0.18),
            c + Vec2::new(r * 0.05, -r * 0.18),
            c + Vec2::new(0.0, -r * 0.27),
        ],
        dark,
        Stroke::NONE,
    ));
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, r * 0.08),
        r * 0.12,
        r * 0.08,
        22,
        rgb_with_alpha([226, 208, 186], alpha),
    );
    for side in [-1.0_f32, 1.0] {
        painter.circle_filled(c + Vec2::new(side * r * 0.045, r * 0.075), r * 0.016, dark);
    }
    zodiac_eyes(painter, c, r, alpha);
    zodiac_smile(painter, c, r, alpha);
}

fn zodiac_tiger(painter: &egui::Painter, c: Pos2, r: f32, alpha: u8) {
    let fur = rgb_with_alpha([232, 152, 62], alpha);
    let stripe = rgb_with_alpha([70, 48, 38], alpha);
    for side in [-1.0_f32, 1.0] {
        painter.circle_filled(c + Vec2::new(side * r * 0.15, -r * 0.14), r * 0.075, fur);
        painter.circle_filled(
            c + Vec2::new(side * r * 0.15, -r * 0.14),
            r * 0.038,
            rgb_with_alpha([120, 70, 50], alpha),
        );
    }
    painter.circle_filled(c, r * 0.20, fur);
    // 额头三横纹与两颊虎纹。
    for k in 0..3u32 {
        let y = -r * 0.14 + k as f32 * r * 0.035;
        painter.line_segment(
            [c + Vec2::new(-r * 0.05, y), c + Vec2::new(r * 0.05, y)],
            Stroke::new((r * 0.012).max(1.0), stripe),
        );
    }
    for side in [-1.0_f32, 1.0] {
        for k in 0..2u32 {
            let y = -r * 0.03 + k as f32 * r * 0.045;
            painter.line_segment(
                [
                    c + Vec2::new(side * r * 0.13, y),
                    c + Vec2::new(side * r * 0.22, y),
                ],
                Stroke::new((r * 0.010).max(0.8), stripe),
            );
        }
    }
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, r * 0.075),
        r * 0.105,
        r * 0.075,
        22,
        rgb_with_alpha([250, 240, 220], alpha),
    );
    painter.circle_filled(c + Vec2::new(0.0, r * 0.035), r * 0.020, stripe);
    zodiac_eyes(painter, c, r, alpha);
    zodiac_smile(painter, c, r, alpha);
}

fn zodiac_rabbit(painter: &egui::Painter, c: Pos2, r: f32, alpha: u8) {
    let fur = rgb_with_alpha([246, 238, 228], alpha);
    let inner = rgb_with_alpha([238, 164, 172], alpha);
    for side in [-1.0_f32, 1.0] {
        fill_ellipse_rot(
            painter,
            c + Vec2::new(side * r * 0.09, -r * 0.30),
            r * 0.062,
            r * 0.155,
            side * 0.16,
            22,
            fur,
        );
        fill_ellipse_rot(
            painter,
            c + Vec2::new(side * r * 0.09, -r * 0.30),
            r * 0.034,
            r * 0.110,
            side * 0.16,
            18,
            inner,
        );
    }
    painter.circle_filled(c, r * 0.20, fur);
    painter.circle_filled(
        c + Vec2::new(0.0, r * 0.045),
        r * 0.020,
        rgb_with_alpha([226, 130, 140], alpha),
    );
    // 三瓣嘴。
    painter.line_segment(
        [c + Vec2::new(0.0, r * 0.065), c + Vec2::new(0.0, r * 0.10)],
        Stroke::new(
            (r * 0.006).max(0.7),
            rgb_with_alpha([150, 96, 92], alpha_of(alpha, 0.80)),
        ),
    );
    for side in [-1.0_f32, 1.0] {
        stroke_curve(
            painter,
            c + Vec2::new(0.0, r * 0.095),
            c + Vec2::new(side * r * 0.030, r * 0.115),
            c + Vec2::new(side * r * 0.055, r * 0.10),
            Stroke::new(
                (r * 0.005).max(0.7),
                rgb_with_alpha([150, 96, 92], alpha_of(alpha, 0.80)),
            ),
        );
    }
    zodiac_eyes(painter, c, r, alpha);
    zodiac_blush(painter, c, r, alpha, [240, 160, 168]);
}

fn zodiac_dragon(painter: &egui::Painter, c: Pos2, r: f32, alpha: u8) {
    let body = rgb_with_alpha([104, 174, 128], alpha);
    let dark = rgb_with_alpha([70, 132, 96], alpha);
    let gold = rgb_with_alpha([214, 178, 96], alpha);
    // 鹿角与分叉。
    for side in [-1.0_f32, 1.0] {
        stroke_curve(
            painter,
            c + Vec2::new(side * r * 0.08, -r * 0.17),
            c + Vec2::new(side * r * 0.14, -r * 0.31),
            c + Vec2::new(side * r * 0.22, -r * 0.38),
            Stroke::new((r * 0.030).max(1.6), gold),
        );
        stroke_curve(
            painter,
            c + Vec2::new(side * r * 0.15, -r * 0.30),
            c + Vec2::new(side * r * 0.22, -r * 0.33),
            c + Vec2::new(side * r * 0.27, -r * 0.28),
            Stroke::new((r * 0.020).max(1.2), gold),
        );
    }
    // 鬃毛：金色鬃圈探出头顶两侧。
    for k in 0..5u32 {
        let a = -0.9 + k as f32 * 0.45;
        painter.circle_filled(c + hand_vector(a) * (r * 0.27), r * 0.055, gold);
    }
    painter.circle_filled(c, r * 0.20, body);
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, r * 0.085),
        r * 0.12,
        r * 0.07,
        22,
        rgb_with_alpha([172, 214, 170], alpha),
    );
    for side in [-1.0_f32, 1.0] {
        painter.circle_filled(c + Vec2::new(side * r * 0.045, r * 0.065), r * 0.015, dark);
    }
    // 龙须。
    for side in [-1.0_f32, 1.0] {
        stroke_curve(
            painter,
            c + Vec2::new(side * r * 0.10, r * 0.09),
            c + Vec2::new(side * r * 0.22, r * 0.13),
            c + Vec2::new(side * r * 0.27, r * 0.03),
            Stroke::new((r * 0.005).max(0.7), gold),
        );
    }
    zodiac_eyes(painter, c, r, alpha);
    zodiac_smile(painter, c, r, alpha);
}

fn zodiac_snake(painter: &egui::Painter, c: Pos2, r: f32, alpha: u8) {
    let body = rgb_with_alpha([116, 176, 126], alpha);
    let dark = rgb_with_alpha([78, 136, 96], alpha);
    // 盘身：三圈同心环。
    for k in 0..3u32 {
        painter.circle_stroke(
            c + Vec2::new(0.0, r * 0.24),
            r * (0.16 - k as f32 * 0.045),
            Stroke::new((r * 0.040).max(1.6), if k % 2 == 0 { body } else { dark }),
        );
    }
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, -r * 0.05),
        r * 0.145,
        r * 0.125,
        24,
        rgb_with_alpha([150, 200, 152], alpha),
    );
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, -r * 0.09),
        r * 0.06,
        r * 0.035,
        18,
        dark,
    );
    // 信子：从吻部探出的红色分叉。
    let mouth = c + Vec2::new(0.0, r * 0.09);
    let tip = mouth + Vec2::new(0.0, r * 0.06);
    let tongue = Stroke::new((r * 0.008).max(0.8), rgb_with_alpha([200, 60, 60], alpha));
    painter.line_segment([mouth, tip], tongue);
    painter.line_segment([tip, tip + Vec2::new(-r * 0.030, r * 0.028)], tongue);
    painter.line_segment([tip, tip + Vec2::new(r * 0.030, r * 0.028)], tongue);
    zodiac_eyes(painter, c + Vec2::new(0.0, -r * 0.03), r, alpha);
}

fn zodiac_horse(painter: &egui::Painter, c: Pos2, r: f32, alpha: u8) {
    let coat = rgb_with_alpha([172, 120, 82], alpha);
    let mane = rgb_with_alpha([86, 60, 44], alpha);
    for side in [-1.0_f32, 1.0] {
        painter.add(Shape::convex_polygon(
            vec![
                c + Vec2::new(side * r * 0.10, -r * 0.18),
                c + Vec2::new(side * r * 0.16, -r * 0.30),
                c + Vec2::new(side * r * 0.18, -r * 0.16),
            ],
            coat,
            Stroke::NONE,
        ));
        painter.add(Shape::convex_polygon(
            vec![
                c + Vec2::new(side * r * 0.12, -r * 0.18),
                c + Vec2::new(side * r * 0.155, -r * 0.26),
                c + Vec2::new(side * r * 0.165, -r * 0.17),
            ],
            rgb_with_alpha([220, 170, 150], alpha),
            Stroke::NONE,
        ));
    }
    // 长脸与鬃毛。
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, -r * 0.01),
        r * 0.165,
        r * 0.21,
        26,
        coat,
    );
    stroke_curve(
        painter,
        c + Vec2::new(-r * 0.14, -r * 0.16),
        c + Vec2::new(0.0, -r * 0.30),
        c + Vec2::new(r * 0.14, -r * 0.16),
        Stroke::new((r * 0.05).max(2.0), mane),
    );
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, r * 0.12),
        r * 0.10,
        r * 0.065,
        22,
        rgb_with_alpha([228, 210, 184], alpha),
    );
    for side in [-1.0_f32, 1.0] {
        painter.circle_filled(c + Vec2::new(side * r * 0.035, r * 0.105), r * 0.014, mane);
    }
    zodiac_eyes(painter, c + Vec2::new(0.0, -r * 0.04), r, alpha);
    zodiac_smile(painter, c + Vec2::new(0.0, r * 0.03), r, alpha);
}

fn zodiac_goat(painter: &egui::Painter, c: Pos2, r: f32, alpha: u8) {
    let wool = rgb_with_alpha([242, 236, 222], alpha);
    let horn = rgb_with_alpha([206, 186, 146], alpha);
    let skin = rgb_with_alpha([228, 210, 180], alpha);
    // 卷角：两个圆环。
    for side in [-1.0_f32, 1.0] {
        arc_stroke(
            painter,
            c + Vec2::new(side * r * 0.17, -r * 0.19),
            r * 0.072,
            Stroke::new((r * 0.024).max(1.4), horn),
            0.0,
            std::f32::consts::TAU,
        );
    }
    // 羊毛团：探出头顶。
    for k in 0..5u32 {
        painter.circle_filled(
            c + Vec2::new((k as f32 - 2.0) * r * 0.07, -r * 0.22),
            r * 0.07,
            wool,
        );
    }
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, r * 0.02),
        r * 0.17,
        r * 0.16,
        24,
        skin,
    );
    for side in [-1.0_f32, 1.0] {
        fill_ellipse(
            painter,
            c + Vec2::new(side * r * 0.19, -r * 0.02),
            r * 0.065,
            r * 0.035,
            18,
            skin,
        );
    }
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, r * 0.10),
        r * 0.09,
        r * 0.06,
        20,
        wool,
    );
    painter.circle_filled(
        c + Vec2::new(0.0, r * 0.085),
        r * 0.016,
        rgb_with_alpha([170, 130, 120], alpha),
    );
    // 山羊胡。
    painter.add(Shape::convex_polygon(
        vec![
            c + Vec2::new(-r * 0.035, r * 0.19),
            c + Vec2::new(r * 0.035, r * 0.19),
            c + Vec2::new(0.0, r * 0.27),
        ],
        wool,
        Stroke::NONE,
    ));
    zodiac_eyes(painter, c, r, alpha);
    zodiac_smile(painter, c, r, alpha);
}

fn zodiac_monkey(painter: &egui::Painter, c: Pos2, r: f32, alpha: u8) {
    let fur = rgb_with_alpha([172, 132, 94], alpha);
    let dark = rgb_with_alpha([110, 80, 58], alpha);
    for side in [-1.0_f32, 1.0] {
        painter.circle_filled(c + Vec2::new(side * r * 0.20, -r * 0.01), r * 0.075, fur);
        painter.circle_filled(
            c + Vec2::new(side * r * 0.20, -r * 0.01),
            r * 0.042,
            rgb_with_alpha([226, 180, 170], alpha),
        );
    }
    painter.circle_filled(c, r * 0.20, fur);
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, r * 0.02),
        r * 0.145,
        r * 0.16,
        26,
        rgb_with_alpha([244, 222, 194], alpha),
    );
    // 头顶呆毛。
    stroke_curve(
        painter,
        c + Vec2::new(-r * 0.02, -r * 0.19),
        c + Vec2::new(0.0, -r * 0.27),
        c + Vec2::new(r * 0.05, -r * 0.24),
        Stroke::new((r * 0.012).max(1.0), dark),
    );
    zodiac_eyes(painter, c, r, alpha);
    for side in [-1.0_f32, 1.0] {
        painter.circle_filled(c + Vec2::new(side * r * 0.022, r * 0.045), r * 0.010, dark);
    }
    zodiac_smile(painter, c, r, alpha);
    zodiac_blush(painter, c, r, alpha, [228, 150, 150]);
}

fn zodiac_rooster(painter: &egui::Painter, c: Pos2, r: f32, alpha: u8) {
    let feather = rgb_with_alpha([248, 243, 232], alpha);
    let red = rgb_with_alpha([200, 62, 52], alpha);
    let gold = rgb_with_alpha([230, 176, 70], alpha);
    // 鸡冠。
    for (dx, dy, rad) in [
        (-0.09, -0.24, 0.055),
        (0.0, -0.28, 0.065),
        (0.09, -0.24, 0.055),
    ] {
        painter.circle_filled(c + Vec2::new(r * dx, r * dy), r * rad, red);
    }
    // 颈羽：暖金色描边把白脸从米色底盘里托出来。
    painter.circle_filled(c, r * 0.245, rgb_with_alpha([232, 176, 96], alpha));
    painter.circle_filled(c, r * 0.20, feather);
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, r * 0.145),
        r * 0.035,
        r * 0.05,
        18,
        red,
    );
    // 喙。
    painter.add(Shape::convex_polygon(
        vec![
            c + Vec2::new(-r * 0.045, r * 0.06),
            c + Vec2::new(r * 0.045, r * 0.06),
            c + Vec2::new(0.0, r * 0.115),
        ],
        gold,
        Stroke::NONE,
    ));
    zodiac_eyes(painter, c, r, alpha);
    zodiac_blush(painter, c, r, alpha, [230, 140, 120]);
}

fn zodiac_dog(painter: &egui::Painter, c: Pos2, r: f32, alpha: u8) {
    let fur = rgb_with_alpha([204, 162, 112], alpha);
    let ear = rgb_with_alpha([142, 104, 70], alpha);
    for side in [-1.0_f32, 1.0] {
        fill_ellipse_rot(
            painter,
            c + Vec2::new(side * r * 0.17, -r * 0.02),
            r * 0.065,
            r * 0.13,
            side * 0.25,
            22,
            ear,
        );
    }
    painter.circle_filled(c, r * 0.20, fur);
    // 一只眼的斑块。
    fill_ellipse(
        painter,
        c + Vec2::new(-r * 0.09, -r * 0.03),
        r * 0.055,
        r * 0.045,
        18,
        ear,
    );
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, r * 0.08),
        r * 0.11,
        r * 0.075,
        22,
        rgb_with_alpha([242, 228, 206], alpha),
    );
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, r * 0.04),
        r * 0.03,
        r * 0.022,
        16,
        rgb_with_alpha([56, 44, 40], alpha),
    );
    // 吐舌。
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, r * 0.155),
        r * 0.028,
        r * 0.035,
        16,
        rgb_with_alpha([236, 140, 146], alpha),
    );
    zodiac_eyes(painter, c, r, alpha);
    zodiac_blush(painter, c, r, alpha, [220, 150, 120]);
}

fn zodiac_pig(painter: &egui::Painter, c: Pos2, r: f32, alpha: u8) {
    let skin = rgb_with_alpha([240, 178, 172], alpha);
    let dark = rgb_with_alpha([214, 136, 134], alpha);
    for side in [-1.0_f32, 1.0] {
        painter.add(Shape::convex_polygon(
            vec![
                c + Vec2::new(side * r * 0.06, -r * 0.17),
                c + Vec2::new(side * r * 0.19, -r * 0.28),
                c + Vec2::new(side * r * 0.21, -r * 0.12),
            ],
            dark,
            Stroke::NONE,
        ));
    }
    painter.circle_filled(c, r * 0.20, skin);
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, r * 0.06),
        r * 0.105,
        r * 0.075,
        22,
        dark,
    );
    for side in [-1.0_f32, 1.0] {
        fill_ellipse(
            painter,
            c + Vec2::new(side * r * 0.038, r * 0.06),
            r * 0.017,
            r * 0.024,
            14,
            rgb_with_alpha([130, 70, 74], alpha),
        );
    }
    zodiac_eyes(painter, c, r, alpha);
    zodiac_blush(painter, c, r, alpha, [236, 130, 130]);
}

fn paint_analog_date(
    painter: &egui::Painter,
    face: Face,
    t: &ClockTime,
    cfg: &ClockConfig,
    colors: PaintColors,
) {
    let alpha = colors.alpha;
    match cfg.dial {
        DialStyle::Cartoon => {
            // 卡通：奶油色对话气泡，深色粗描边 + 小尾巴，和盘面贴纸感一致。
            let font = FontId::proportional((face.w * 0.066).max(crate::ui::tokens::T_MIN));
            let galley = painter.layout_no_wrap(format_date(t), font, colors.ink);
            let pill = Rect::from_center_size(
                face.center + Vec2::new(0.0, face.radius * 0.50),
                galley.size() + Vec2::new(face.w * 0.060, face.w * 0.030),
            );
            let radius = (pill.height() * 0.5).round() as u8;
            painter.rect_filled(
                pill,
                egui::CornerRadius::same(radius),
                rgb_with_alpha([255, 249, 233], alpha_of(alpha, 0.95)),
            );
            painter.rect_stroke(
                pill,
                egui::CornerRadius::same(radius),
                Stroke::new(
                    (face.w * 0.005).max(1.5),
                    rgb_with_alpha([43, 39, 34], alpha_of(alpha, 0.95)),
                ),
                egui::StrokeKind::Inside,
            );
            // 气泡尾巴：向下的三角，与描边同色。
            let tail_y = pill.bottom() - 1.0;
            painter.add(Shape::convex_polygon(
                vec![
                    Pos2::new(pill.center().x - face.w * 0.016, tail_y),
                    Pos2::new(pill.center().x + face.w * 0.016, tail_y),
                    Pos2::new(pill.center().x + face.w * 0.030, tail_y + face.w * 0.026),
                ],
                rgb_with_alpha([43, 39, 34], alpha_of(alpha, 0.95)),
                Stroke::NONE,
            ));
            painter.galley(pill.center() - galley.size() * 0.5, galley, colors.ink);
        }
        DialStyle::Tech => {
            // 科技风：紧凑的 `11-21 周五` 数字读数，装进淡描边胶囊。
            let font = FontId::proportional((face.w * 0.058).max(crate::ui::tokens::T_MIN));
            let galley = painter.layout_no_wrap(format_date_tech(t), font, colors.accent);
            let pill = Rect::from_center_size(
                face.center + Vec2::new(0.0, face.radius * 0.50),
                galley.size() + Vec2::new(face.w * 0.048, face.w * 0.028),
            );
            let radius = (pill.height() * 0.5).round() as u8;
            painter.rect_filled(
                pill,
                egui::CornerRadius::same(radius),
                rgb_with_alpha([3, 10, 17], alpha_of(alpha, 0.62)),
            );
            painter.rect_stroke(
                pill,
                egui::CornerRadius::same(radius),
                Stroke::new(
                    (face.w * 0.0022).max(0.7),
                    fade(colors.accent, alpha_of(alpha, 0.45)),
                ),
                egui::StrokeKind::Inside,
            );
            painter.galley(pill.center() - galley.size() * 0.5, galley, colors.accent);
        }
        DialStyle::Realistic => {
            let font = FontId::proportional((face.w * 0.075).max(crate::ui::tokens::T_MIN));
            paint_text(
                painter,
                face.center + Vec2::new(0.0, face.radius * 0.50),
                &format_date(t),
                font,
                colors.ink,
                Color32::from_black_alpha(alpha_of(alpha, 0.18)),
                1.0,
            );
        }
        DialStyle::Ink => {
            // 水墨：日期缩小后放进右下留白区，避开左下的朱印。
            let font = FontId::proportional((face.w * 0.066).max(crate::ui::tokens::T_MIN));
            paint_text(
                painter,
                face.center + Vec2::new(face.radius * 0.16, face.radius * 0.52),
                &format_date(t),
                font,
                colors.ink,
                rgb_with_alpha([120, 100, 74], alpha_of(alpha, 0.22)),
                0.8,
            );
        }
        DialStyle::Shichen => {
            // 十二时辰：日期收进中心圆牌的底行，避开外圈地支。
            let font = FontId::proportional((face.w * 0.050).max(crate::ui::tokens::T_MIN));
            paint_text(
                painter,
                face.center + Vec2::new(0.0, face.radius * 0.42),
                &crate::i18n::trf("{}月{}日", &[&t.month, &t.day]),
                font,
                fade(colors.ink, alpha_of(alpha, 0.70)),
                rgb_with_alpha([120, 92, 60], alpha_of(alpha, 0.16)),
                0.6,
            );
        }
        DialStyle::YinYang => {
            // 跨黑白两半：浅色字 + 深色四向描边，保证任一鱼身上都能读清。
            let texture = format_date(t);
            let font = FontId::proportional((face.w * 0.070).max(crate::ui::tokens::T_MIN));
            let pos = face.center + Vec2::new(0.0, face.radius * 0.58);
            let yin = rgb_with_alpha(
                mix_rgb([22, 23, 28], cfg.color, 0.22),
                alpha_of(alpha, 0.85),
            );
            let yang = rgb_with_alpha(mix_rgb([247, 244, 236], cfg.color, 0.18), alpha);
            for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
                painter.text(
                    pos + Vec2::new(dx, dy),
                    Align2::CENTER_CENTER,
                    &texture,
                    font.clone(),
                    yin,
                );
            }
            painter.text(pos, Align2::CENTER_CENTER, texture, font, yang);
        }
        DialStyle::Classic => {
            let font = FontId::proportional((face.w * 0.085).max(crate::ui::tokens::T_MIN));
            paint_text(
                painter,
                face.center + Vec2::new(0.0, face.radius * 0.46),
                &format_date(t),
                font,
                colors.ink,
                Color32::from_black_alpha(shadow_alpha(alpha)),
                1.5,
            );
        }
        DialStyle::Wood => {
            let font = FontId::proportional((face.w * 0.078).max(crate::ui::tokens::T_MIN));
            paint_text(
                painter,
                face.center + Vec2::new(0.0, face.radius * 0.50),
                &format_date(t),
                font,
                colors.ink,
                Color32::from_black_alpha(alpha_of(alpha, 0.25)),
                1.0,
            );
        }
        DialStyle::Leather => {
            let font = FontId::proportional((face.w * 0.078).max(crate::ui::tokens::T_MIN));
            paint_text(
                painter,
                face.center + Vec2::new(0.0, face.radius * 0.50),
                &format_date(t),
                font,
                colors.ink,
                Color32::from_black_alpha(alpha_of(alpha, 0.40)),
                1.0,
            );
        }
        DialStyle::Metal => {
            let font = FontId::proportional((face.w * 0.075).max(crate::ui::tokens::T_MIN));
            paint_text(
                painter,
                face.center + Vec2::new(0.0, face.radius * 0.50),
                &format_date(t),
                font,
                colors.ink,
                Color32::from_black_alpha(alpha_of(alpha, 0.20)),
                1.0,
            );
        }
        DialStyle::Glass => {
            // 玻璃：磨砂胶囊底 + 深色字，壁纸再亮再暗都能读。
            let font = FontId::proportional((face.w * 0.064).max(crate::ui::tokens::T_MIN));
            let galley = painter.layout_no_wrap(format_date(t), font, colors.ink);
            let pill = Rect::from_center_size(
                face.center + Vec2::new(0.0, face.radius * 0.50),
                galley.size() + Vec2::new(face.w * 0.048, face.w * 0.024),
            );
            let radius = (pill.height() * 0.5).round() as u8;
            painter.rect_filled(
                pill,
                egui::CornerRadius::same(radius),
                Color32::from_white_alpha(alpha_of(alpha, 0.30)),
            );
            painter.rect_stroke(
                pill,
                egui::CornerRadius::same(radius),
                Stroke::new(
                    (face.w * 0.0022).max(0.7),
                    Color32::from_white_alpha(alpha_of(alpha, 0.45)),
                ),
                egui::StrokeKind::Inside,
            );
            painter.galley(pill.center() - galley.size() * 0.5, galley, colors.ink);
        }
        DialStyle::Paper => {
            let font = FontId::proportional((face.w * 0.078).max(crate::ui::tokens::T_MIN));
            paint_text(
                painter,
                face.center + Vec2::new(0.0, face.radius * 0.48),
                &format_date(t),
                font,
                colors.ink,
                rgb_with_alpha([120, 100, 74], alpha_of(alpha, 0.22)),
                0.8,
            );
        }
        DialStyle::Neon => {
            let font = FontId::proportional((face.w * 0.070).max(crate::ui::tokens::T_MIN));
            paint_text(
                painter,
                face.center + Vec2::new(0.0, face.radius * 0.46),
                &format_date(t),
                font,
                colors.accent,
                fade(colors.accent, alpha_of(alpha, 0.30)),
                1.0,
            );
        }
    }
}

/// 确定性哈希（0..1）：飞白、毛边与墨点复用，不引入随机数状态。
fn hash01(seed: u32, i: u32) -> f32 {
    let mut h = seed
        .wrapping_mul(0x9E37_79B9)
        .wrapping_add(i.wrapping_mul(0x85EB_CA6B));
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297A_2D39);
    h ^= h >> 15;
    (h & 0xFFFF) as f32 / 65_535.0
}

/// 不规则墨团：以中心为扇心的星形多边形，半径带确定性抖动。
///
/// 用扇心三角化而不是 `convex_polygon`：抖动后的轮廓并不保证凸，
/// 星形多边形相对中心一定可见，扇形三角化不会产生自交。
fn ink_blob(painter: &egui::Painter, center: Pos2, radius: f32, color: Color32, seed: u32) {
    if radius <= 0.0 {
        return;
    }
    const STEPS: usize = 20;
    let mut mesh = Mesh::default();
    mesh.vertices.push(egui::epaint::Vertex {
        pos: center,
        uv: Pos2::ZERO,
        color,
    });
    for i in 0..STEPS {
        let a = i as f32 / STEPS as f32 * std::f32::consts::TAU;
        let rr = radius * (0.86 + hash01(seed, i as u32) * 0.28);
        mesh.vertices.push(egui::epaint::Vertex {
            pos: center + Vec2::new(a.sin(), -a.cos()) * rr,
            uv: Pos2::ZERO,
            color,
        });
    }
    for i in 0..STEPS {
        mesh.add_triangle(0, 1 + i as u32, 1 + ((i + 1) % STEPS) as u32);
    }
    painter.add(Shape::mesh(mesh));
}

/// 一段毛边墨弧的参数。
#[derive(Clone, Copy)]
struct InkArc {
    radius: f32,
    width: f32,
    start: f32,
    end: f32,
    seed: u32,
}

/// 毛边墨弧：折线顶点带径向抖动，中段稳定、两端更毛，模拟墨在纸上的外扩。
fn ink_arc(painter: &egui::Painter, center: Pos2, arc: InkArc, color: Color32) {
    let span = (arc.end - arc.start).abs();
    let steps = ((span * arc.radius / 4.0).ceil() as usize).clamp(10, 64);
    let points: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            let a = arc.start + (arc.end - arc.start) * t;
            let edge = (t * std::f32::consts::PI).sin().max(0.0).sqrt();
            let jitter = (hash01(arc.seed, i as u32) - 0.5) * 0.008 * edge
                + (a * 13.0 + arc.seed as f32).sin() * 0.0022;
            center + hand_vector(a) * (arc.radius * (1.0 + jitter))
        })
        .collect();
    painter.add(Shape::line(points, Stroke::new(arc.width, color)));
}

/// 水墨刻度的一笔：角度、位置范围、粗细与浓淡。
#[derive(Clone, Copy)]
struct InkTick {
    angle: f32,
    inner: f32,
    outer: f32,
    half_w: f32,
    major: bool,
}

/// 水墨刻度：淡墨托底 + 浓墨主笔，尖端收锋。
fn ink_tick(painter: &egui::Painter, center: Pos2, tick: InkTick, color: Color32, alpha: u8) {
    let dir = hand_vector(tick.angle);
    let normal = Vec2::new(-dir.y, dir.x);
    let base = center + dir * tick.inner;
    let waist = center + dir * (tick.inner + (tick.outer - tick.inner) * 0.45);
    let tip = center + dir * tick.outer;
    // 淡墨托底：先洇开一层更宽、更透的墨。
    let wash = tick.half_w * 1.7;
    painter.add(Shape::convex_polygon(
        vec![
            base + normal * wash,
            waist + normal * wash * 0.92,
            tip + normal * wash * 0.30,
            tip - normal * wash * 0.30,
            waist - normal * wash * 0.88,
            base - normal * wash,
        ],
        rgb_with_alpha(
            [58, 50, 42],
            alpha_of(alpha, if tick.major { 0.10 } else { 0.05 }),
        ),
        Stroke::NONE,
    ));
    // 浓墨主笔：根部略窄、腰部最宽、尖端成锋；非正位用淡墨。
    let tone = if tick.major {
        color
    } else {
        fade(color, alpha_of(color.a(), 0.62))
    };
    painter.add(Shape::convex_polygon(
        vec![
            base + normal * tick.half_w * 0.62,
            waist + normal * tick.half_w,
            tip,
            waist - normal * tick.half_w * 0.78,
            base - normal * tick.half_w * 0.62,
        ],
        tone,
        Stroke::NONE,
    ));
}

/// 一笔水墨指针的参数（角度、起笔/收笔长度与粗细）。
#[derive(Clone, Copy)]
struct BrushPen {
    angle: f32,
    tail: f32,
    len: f32,
    half_w: f32,
}

/// 水墨笔触：淡墨洇边 + 连续变宽的笔身，收笔收成尖端。
///
/// 不画断续飞白：小尺寸下飞白会被像素化成一节一节的断线，
/// 这里用干净的锥形笔身保证 100px 也能读清，只在大尺寸补一笔分叉笔锋。
fn ink_brush(painter: &egui::Painter, center: Pos2, pen: BrushPen, color: Color32) {
    let dir = hand_vector(pen.angle);
    let normal = Vec2::new(-dir.y, dir.x);
    let base = center - dir * pen.tail;
    let span = pen.tail + pen.len;
    let tip = base + dir * span;
    let shoulder = base + dir * (span * 0.30);

    // 淡墨洇边：比笔身宽一圈、更透，模拟墨在宣纸上散开。
    let wash = pen.half_w * 1.65;
    painter.add(Shape::convex_polygon(
        vec![
            base + normal * wash * 0.72,
            shoulder + normal * wash,
            tip + normal * wash * 0.22,
            tip - normal * wash * 0.22,
            shoulder - normal * wash * 0.92,
            base - normal * wash * 0.72,
        ],
        fade(color, alpha_of(color.a(), 0.22)),
        Stroke::NONE,
    ));

    // 笔身：起笔略窄、行笔最宽、尖端收锋。
    painter.add(Shape::convex_polygon(
        vec![
            base + normal * pen.half_w * 0.78,
            shoulder + normal * pen.half_w,
            tip,
            shoulder - normal * pen.half_w * 0.86,
            base - normal * pen.half_w * 0.70,
        ],
        color,
        Stroke::NONE,
    ));

    // 大尺寸下补一笔分叉：从笔身末段斜出一根更细的锋尖。
    if span > 90.0 {
        let fork_base = base + dir * (span * 0.72);
        painter.add(Shape::convex_polygon(
            vec![
                fork_base + normal * pen.half_w * 0.30,
                tip + normal * pen.half_w * 0.18,
                tip - dir * (span * 0.06) - normal * pen.half_w * 0.52,
            ],
            fade(color, alpha_of(color.a(), 0.72)),
            Stroke::NONE,
        ));
    }
}

/// 锥形指针（写实剑针/水墨笔锋）。`half_w` 是根部半宽，尖端收成一点。
fn tapered_hand(
    painter: &egui::Painter,
    center: Pos2,
    angle: f32,
    tail: f32,
    len: f32,
    half_w: f32,
    color: Color32,
) {
    let dir = hand_vector(angle);
    let normal = Vec2::new(-dir.y, dir.x);
    let base = center - dir * tail;
    let mid = center + dir * (len * 0.28);
    let tip = center + dir * len;
    painter.add(Shape::convex_polygon(
        vec![
            base + normal * half_w,
            mid + normal * half_w,
            tip,
            mid - normal * half_w,
            base - normal * half_w,
        ],
        color,
        Stroke::NONE,
    ));
}

/// 圆头粗针（卡通）。
fn capsule_hand(
    painter: &egui::Painter,
    center: Pos2,
    angle: f32,
    tail: f32,
    len: f32,
    width: f32,
    color: Color32,
) {
    let dir = hand_vector(angle);
    let from = center - dir * tail;
    let to = center + dir * len;
    painter.line_segment([from, to], Stroke::new(width, color));
    painter.circle_filled(to, width * 0.5, color);
    painter.circle_filled(from, width * 0.5, color);
}

/// 发光细线（科技风）：用三层不同宽度/透明度叠出辉光。
fn glow_line(painter: &egui::Painter, from: Pos2, to: Pos2, width: f32, color: Color32) {
    let alpha = color.a();
    painter.line_segment(
        [from, to],
        Stroke::new(width * 3.4, fade(color, alpha_of(alpha, 0.16))),
    );
    painter.line_segment(
        [from, to],
        Stroke::new(width * 1.8, fade(color, alpha_of(alpha, 0.34))),
    );
    painter.line_segment([from, to], Stroke::new(width, color));
}

/// 空心剑针（镂空）：只描边，露出下面的表盘。
fn outline_hand(
    painter: &egui::Painter,
    center: Pos2,
    angle: f32,
    tail: f32,
    len: f32,
    half_w: f32,
    color: Color32,
) {
    let dir = hand_vector(angle);
    let normal = Vec2::new(-dir.y, dir.x);
    let base = center - dir * tail;
    let mid = center + dir * (len * 0.30);
    let tip = center + dir * len;
    let width = (half_w * 0.35).max(1.0);
    painter.add(Shape::closed_line(
        vec![
            base + normal * half_w,
            mid + normal * half_w,
            tip,
            mid - normal * half_w,
            base - normal * half_w,
        ],
        Stroke::new(width, color),
    ));
    painter.line_segment(
        [center - dir * (tail * 0.4), tip],
        Stroke::new((width * 0.5).max(0.6), color),
    );
}

/// 叶形针：根部收窄、中段最宽、尖端收成一点。
fn leaf_hand(
    painter: &egui::Painter,
    center: Pos2,
    angle: f32,
    tail: f32,
    len: f32,
    half_w: f32,
    color: Color32,
) {
    let dir = hand_vector(angle);
    let normal = Vec2::new(-dir.y, dir.x);
    let base = center - dir * tail;
    let shoulder = center + dir * (len * 0.24);
    let tip = center + dir * len;
    painter.add(Shape::convex_polygon(
        vec![
            base,
            shoulder + normal * half_w,
            tip,
            shoulder - normal * half_w,
        ],
        color,
        Stroke::NONE,
    ));
    // 中脉：比主体略透，压出叶片的立体感。
    painter.line_segment(
        [center + dir * (len * 0.10), tip],
        Stroke::new(
            (half_w * 0.20).max(0.8),
            fade(color, alpha_of(color.a(), 0.35)),
        ),
    );
}

fn paint_hands(
    painter: &egui::Painter,
    face: Face,
    t: &ClockTime,
    cfg: &ClockConfig,
    colors: PaintColors,
) {
    let (hour_a, minute_a, second_a) = hand_angles(t, cfg.show_seconds);
    let w = face.w;
    let radius = face.radius;
    match cfg.hands {
        HandStyle::Classic => {
            for (angle, len, width) in [
                (hour_a, radius * 0.50, (w * 0.020).max(2.0)),
                (minute_a, radius * 0.72, (w * 0.013).max(1.5)),
            ] {
                let dir = hand_vector(angle);
                // 分针尾部略越过圆心，指针看起来更稳。
                painter.line_segment(
                    [face.center - dir * (w * 0.03), face.center + dir * len],
                    Stroke::new(width, colors.ink),
                );
            }
            if cfg.show_seconds {
                let dir = hand_vector(second_a);
                painter.line_segment(
                    [
                        face.center - dir * (w * 0.05),
                        face.center + dir * (radius * 0.80),
                    ],
                    Stroke::new((w * 0.007).max(1.0), colors.accent),
                );
            }
            painter.circle_filled(face.center, (w * 0.018).max(2.0), colors.ink);
        }
        HandStyle::Realistic => {
            tapered_hand(
                painter,
                face.center,
                hour_a,
                w * 0.035,
                radius * 0.52,
                w * 0.014,
                colors.ink,
            );
            tapered_hand(
                painter,
                face.center,
                minute_a,
                w * 0.045,
                radius * 0.78,
                w * 0.010,
                colors.ink,
            );
            if cfg.show_seconds {
                let dir = hand_vector(second_a);
                let from = face.center - dir * (w * 0.06);
                let to = face.center + dir * (radius * 0.84);
                painter.line_segment(
                    [from, to],
                    Stroke::new((w * 0.0055).max(1.0), colors.accent),
                );
                painter.circle_filled(from, (w * 0.012).max(1.5), colors.accent);
            }
            painter.circle_filled(face.center, (w * 0.020).max(2.0), colors.ink);
            painter.circle_stroke(
                face.center,
                (w * 0.020).max(2.0),
                Stroke::new(1.0, fade(colors.accent, alpha_of(colors.alpha, 0.65))),
            );
            painter.circle_filled(face.center, (w * 0.007).max(1.0), colors.accent);
        }
        HandStyle::Cartoon => {
            capsule_hand(
                painter,
                face.center,
                hour_a,
                w * 0.020,
                radius * 0.50,
                (w * 0.038).max(3.0),
                colors.ink,
            );
            capsule_hand(
                painter,
                face.center,
                minute_a,
                w * 0.030,
                radius * 0.72,
                (w * 0.028).max(2.5),
                colors.ink,
            );
            if cfg.show_seconds {
                capsule_hand(
                    painter,
                    face.center,
                    second_a,
                    w * 0.060,
                    radius * 0.80,
                    (w * 0.010).max(1.2),
                    colors.accent,
                );
            }
            painter.circle_filled(face.center, (w * 0.032).max(2.5), colors.ink);
            painter.circle_filled(face.center, (w * 0.016).max(1.5), colors.accent);
        }
        HandStyle::Ink => {
            // 时针浓墨：起笔重、行笔有粗细变化、收笔出锋。
            ink_brush(
                painter,
                face.center,
                BrushPen {
                    angle: hour_a,
                    tail: w * 0.032,
                    len: radius * 0.52,
                    half_w: w * 0.015,
                },
                colors.ink,
            );
            // 分针破墨：略微细一点、整体更透，与时针拉开浓淡层次。
            ink_brush(
                painter,
                face.center,
                BrushPen {
                    angle: minute_a,
                    tail: w * 0.045,
                    len: radius * 0.76,
                    half_w: w * 0.0095,
                },
                fade(colors.ink, alpha_of(colors.ink.a(), 0.82)),
            );
            if cfg.show_seconds {
                // 朱砂细笔：宽度约为分针的三分之一，同样带出锋。
                ink_brush(
                    painter,
                    face.center,
                    BrushPen {
                        angle: second_a,
                        tail: w * 0.052,
                        len: radius * 0.80,
                        half_w: (w * 0.0042).max(0.9),
                    },
                    colors.accent,
                );
            }
            // 落笔点：不规则墨团代替正圆轴心。
            ink_blob(painter, face.center, (w * 0.013).max(1.2), colors.ink, 431);
        }
        HandStyle::Tech => {
            // 再压一层暗底，保证发光边缘有足够对比。
            painter.circle_filled(
                face.center,
                radius * 0.80,
                rgb_with_alpha([5, 12, 18], alpha_of(colors.alpha, 0.25)),
            );
            for (angle, len, width) in [
                (hour_a, radius * 0.52, (w * 0.018).max(1.8)),
                (minute_a, radius * 0.74, (w * 0.011).max(1.2)),
            ] {
                let dir = hand_vector(angle);
                glow_line(
                    painter,
                    face.center - dir * (w * 0.03),
                    face.center + dir * len,
                    width,
                    colors.accent,
                );
            }
            if cfg.show_seconds {
                let dir = hand_vector(second_a);
                glow_line(
                    painter,
                    face.center - dir * (w * 0.05),
                    face.center + dir * (radius * 0.80),
                    (w * 0.005).max(0.8),
                    colors.accent,
                );
            }
            painter.circle_filled(face.center, (w * 0.020).max(2.0), colors.ink);
            painter.circle_stroke(
                face.center,
                (w * 0.014).max(1.5),
                Stroke::new(1.0, colors.accent),
            );
        }
        HandStyle::Baton => {
            // 圆头夜光条：外层指针色，内层强调色细条。
            for (angle, len, width) in [
                (hour_a, radius * 0.48, (w * 0.030).max(3.0)),
                (minute_a, radius * 0.72, (w * 0.022).max(2.0)),
            ] {
                capsule_hand(
                    painter,
                    face.center,
                    angle,
                    w * 0.025,
                    len,
                    width,
                    colors.ink,
                );
                let dir = hand_vector(angle);
                painter.line_segment(
                    [
                        face.center + dir * (len * 0.18),
                        face.center + dir * (len * 0.84),
                    ],
                    Stroke::new(
                        width * 0.32,
                        fade(colors.accent, alpha_of(colors.alpha, 0.90)),
                    ),
                );
            }
            if cfg.show_seconds {
                let dir = hand_vector(second_a);
                painter.line_segment(
                    [
                        face.center - dir * (w * 0.05),
                        face.center + dir * (radius * 0.82),
                    ],
                    Stroke::new((w * 0.006).max(1.0), colors.accent),
                );
                painter.circle_filled(
                    face.center - dir * (w * 0.05),
                    (w * 0.010).max(1.2),
                    colors.accent,
                );
            }
            painter.circle_filled(face.center, (w * 0.022).max(2.0), colors.ink);
            painter.circle_filled(face.center, (w * 0.010).max(1.2), colors.accent);
        }
        HandStyle::Skeleton => {
            // 镂空剑针：只描边，圆心也留空。
            outline_hand(
                painter,
                face.center,
                hour_a,
                w * 0.035,
                radius * 0.52,
                w * 0.020,
                colors.ink,
            );
            outline_hand(
                painter,
                face.center,
                minute_a,
                w * 0.045,
                radius * 0.78,
                w * 0.014,
                colors.ink,
            );
            if cfg.show_seconds {
                let dir = hand_vector(second_a);
                painter.line_segment(
                    [
                        face.center - dir * (w * 0.06),
                        face.center + dir * (radius * 0.84),
                    ],
                    Stroke::new((w * 0.0045).max(0.8), colors.accent),
                );
                painter.circle_filled(
                    face.center - dir * (w * 0.06),
                    (w * 0.010).max(1.2),
                    colors.accent,
                );
            }
            painter.circle_stroke(
                face.center,
                (w * 0.022).max(2.0),
                Stroke::new((w * 0.005).max(1.0), colors.ink),
            );
            painter.circle_filled(face.center, (w * 0.008).max(1.0), colors.accent);
        }
        HandStyle::Leaf => {
            leaf_hand(
                painter,
                face.center,
                hour_a,
                w * 0.020,
                radius * 0.50,
                (w * 0.030).max(2.0),
                colors.ink,
            );
            leaf_hand(
                painter,
                face.center,
                minute_a,
                w * 0.030,
                radius * 0.74,
                (w * 0.020).max(1.5),
                colors.ink,
            );
            if cfg.show_seconds {
                let dir = hand_vector(second_a);
                painter.line_segment(
                    [
                        face.center - dir * (w * 0.04),
                        face.center + dir * (radius * 0.80),
                    ],
                    Stroke::new((w * 0.0045).max(0.8), colors.accent),
                );
                painter.add(Shape::convex_polygon(
                    vec![
                        face.center + dir * (radius * 0.80),
                        face.center
                            + dir * (radius * 0.72)
                            + Vec2::new(-dir.y, dir.x) * (w * 0.014),
                        face.center
                            + dir * (radius * 0.72)
                            + Vec2::new(dir.y, -dir.x) * (w * 0.014),
                    ],
                    colors.accent,
                    Stroke::NONE,
                ));
            }
            painter.circle_filled(face.center, (w * 0.018).max(1.8), colors.ink);
            painter.circle_stroke(
                face.center,
                (w * 0.011).max(1.2),
                Stroke::new(1.0, colors.accent),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reminder::time::days_from_civil;

    fn mon(x: i32, y: i32, w: i32, h: i32) -> MonitorInfo {
        MonitorInfo {
            work: PxRect { x, y, w, h },
            scale: 1.0,
            primary: false,
        }
    }

    fn time(hour: u8, minute: u8, second: u8) -> ClockTime {
        ClockTime {
            hour,
            minute,
            second,
            weekday: 5,
            month: 11,
            day: 21,
        }
    }

    #[test]
    fn clock_time_uses_local_fields_and_utc_seconds() {
        let day = days_from_civil(2001, 9, 9);
        let t = clock_time_from(1_000_000_000, LocalTime::new(day, 60 + 46));
        assert_eq!((t.hour, t.minute, t.second), (1, 46, 40));
        assert_eq!(t.weekday, 0, "2001-09-09 是周日");
        assert_eq!((t.month, t.day), (9, 9));
    }

    #[test]
    fn ink_color_keeps_contrast_on_material_faces() {
        let default_user = [238, 242, 250];
        let dark = ink_rgb(default_user, true);
        assert!(
            rgb_luma(dark) < 0.32,
            "浅色盘面要把默认浅色指针压暗：{dark:?}"
        );
        // 已经足够深的颜色在浅盘面上保持原样。
        assert_eq!(ink_rgb([32, 30, 28], true), [32, 30, 28]);
        // 深色盘面反过来提亮，浅色用户色保持不变。
        assert!(rgb_luma(ink_rgb([20, 20, 20], false)) > 0.7);
        assert_eq!(ink_rgb(default_user, false), default_user);
    }

    #[test]
    fn accent_seconds_follow_hand_material_but_keep_user_tint() {
        let user = [238, 242, 250];
        // 经典针：秒针与用户色完全一致，保持旧版本行为。
        assert_eq!(accent_rgb(HandStyle::Classic, false, user), user);
        let realistic = accent_rgb(HandStyle::Realistic, true, user);
        let tech = accent_rgb(HandStyle::Tech, false, user);
        assert_ne!(realistic, tech, "不同材质应有不同的秒针强调色");
        assert!(tech[2] > tech[0], "科技风强调色偏青蓝");
        // 浅盘面上的红系秒针会被压暗，但仍保持红多于绿/蓝。
        assert!(realistic[0] > realistic[1]);
        assert!(rgb_luma(realistic) < 0.45);
    }

    #[test]
    fn all_dial_styles_have_matching_hand_presets() {
        for dial in DialStyle::ALL {
            assert!(
                HandStyle::ALL.contains(&dial.matching_hands()),
                "{} 应有配套表针",
                dial.label()
            );
        }
    }

    #[test]
    fn formats_time_with_and_without_seconds() {
        let t = time(9, 5, 3);
        assert_eq!(format_time(&t, false), "09:05");
        assert_eq!(format_time(&t, true), "09:05:03");
        assert_eq!(format_date(&t), "11月21日 周五");
        assert_eq!(format_date_tech(&t), "11-21 周五");
        assert_eq!(weekday_label(0), "周日");
        assert_eq!(weekday_label(6), "周六");
    }

    #[test]
    fn hand_angles_follow_clock_geometry() {
        let (h, m, _) = hand_angles(&time(3, 0, 0), false);
        assert!(
            (h - std::f32::consts::FRAC_PI_2).abs() < 1e-5,
            "3 点整时针朝 90°"
        );
        assert!(m.abs() < 1e-5, "0 分分针朝 12 点");
        let (h, m, _) = hand_angles(&time(12, 15, 0), false);
        assert!(h > 0.0 && h < 0.2, "12:15 时针刚过 12 点");
        assert!(
            (m - std::f32::consts::FRAC_PI_2).abs() < 1e-5,
            "15 分分针朝 3 点"
        );
        let (h, _, _) = hand_angles(&time(6, 30, 0), false);
        assert!(
            (h - 195.0_f32.to_radians()).abs() < 1e-5,
            "6:30 时针在 6 与 7 之间一半"
        );
        // 秒针开启时时/分针按秒平滑推进。
        let (_, m_smooth, s) = hand_angles(&time(12, 15, 30), true);
        assert!((s - std::f32::consts::PI).abs() < 1e-5);
        assert!(m_smooth > std::f32::consts::FRAC_PI_2);
    }

    #[test]
    fn hand_vector_points_clockwise_from_twelve() {
        let top = hand_vector(0.0);
        assert!(top.x.abs() < 1e-5 && (top.y + 1.0).abs() < 1e-5);
        let right = hand_vector(std::f32::consts::FRAC_PI_2);
        assert!((right.x - 1.0).abs() < 1e-5 && right.y.abs() < 1e-5);
        let bottom = hand_vector(std::f32::consts::PI);
        assert!(bottom.x.abs() < 1e-5 && (bottom.y - 1.0).abs() < 1e-5);
    }

    #[test]
    fn next_tick_aligns_to_second_or_minute_boundary() {
        // 秒模式：从当前秒内相位反算，只等到下一个整秒 + 12ms 余量。
        assert!((next_tick_secs(0.0, 30, true) - 1.012).abs() < 1e-6);
        assert!((next_tick_secs(0.45, 30, true) - 0.562).abs() < 1e-6);
        assert!((next_tick_secs(0.999, 59, true) - 0.013).abs() < 1e-6);
        // 分模式：等到秒数归零的瞬间。
        assert!((next_tick_secs(0.0, 0, false) - 60.012).abs() < 1e-6);
        assert!((next_tick_secs(0.25, 30, false) - 29.762).abs() < 1e-6);
        assert!((next_tick_secs(0.5, 59, false) - 0.512).abs() < 1e-6);
    }

    #[test]
    fn boundary_aligned_schedule_never_skips_or_repeats_a_second() {
        // 模拟 5000 次唤醒，每次带 0~40ms 调度抖动：每次看到的秒值必须恰好 +1。
        // 旧实现固定睡 1.02s，相位每拍漂移 20ms，约 50 拍后就会跳到 +2。
        let mut subsec = 0.431_f64;
        let mut second = 12u8;
        let mut rng = 0x1234_5678_9abc_def0_u64;
        for i in 0..5000 {
            let delay = next_tick_secs(subsec, second, true);
            rng = rng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let jitter = ((rng >> 33) as f64 / f64::from(u32::MAX)) * 0.040;
            let target = subsec + delay + jitter;
            let whole = target.floor() as u64;
            let next_second = ((u64::from(second) + whole) % 60) as u8;
            assert_eq!(
                next_second,
                (second + 1) % 60,
                "第 {i} 次唤醒漏秒/重复：subsec={subsec:.3} delay={delay:.3} jitter={jitter:.3}"
            );
            subsec = target - whole as f64;
            second = next_second;
        }
    }

    #[test]
    fn shichen_index_covers_each_two_hour_period() {
        // 子时跨午夜：23 点与 0 点同属「子」，此后每两小时进一位。
        let expected = [
            0u8, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 0,
        ];
        for (hour, idx) in expected.iter().enumerate() {
            assert_eq!(
                shichen_index(hour as u8),
                usize::from(*idx),
                "第 {hour} 点对应的时辰序号不符"
            );
        }
    }

    #[test]
    fn shichen_ring_labels_follow_branch_order() {
        assert_eq!(SHICHEN_BRANCH.len(), 12);
        assert_eq!(SHICHEN_BRANCH[0], "子");
        assert_eq!(SHICHEN_BRANCH[6], "午");
        // 中午 12 点是午时，午夜 23 点是子时。
        assert_eq!(SHICHEN_BRANCH[shichen_index(12)], "午");
        assert_eq!(SHICHEN_BRANCH[shichen_index(23)], "子");
    }

    #[test]
    fn every_dial_style_paints_shapes_headless() {
        // 无渲染后端的冒烟检查：每个表盘都要产生绘制输出，且不因几何退化 panic。
        let t = ClockTime {
            hour: 11,
            minute: 30,
            second: 15,
            weekday: 4,
            month: 12,
            day: 1,
        };
        for dial in DialStyle::ALL {
            let ctx = egui::Context::default();
            let cfg = ClockConfig {
                dial,
                show_seconds: true,
                show_date: true,
                ..ClockConfig::default()
            };
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(260.0));
                paint_analog(ui, rect, &t, &cfg, true, 0.25);
            });
            // 无 GPU 后端：丢弃字体纹理增量，避免 epaint 在 Drop 时 panic。
            output.textures_delta.clear();
            assert!(
                !output.shapes.is_empty(),
                "{} 表盘没有绘制输出",
                dial.label()
            );
        }
    }

    #[test]
    fn alpha_applies_only_to_transparency() {
        // egui 的 Color32 内部是预乘 alpha，读回时按未预乘比较。
        let c = color_with_alpha([10, 20, 30], 128).to_srgba_unmultiplied();
        assert_eq!(c, [10, 20, 30, 128]);
        assert_eq!(color_with_alpha([1, 2, 3], 0).a(), 0);
        assert_eq!(shadow_alpha(235), 105);
        assert_eq!(shadow_alpha(0), 0);
        // 阴影始终比主体更透明。
        for a in [24u8, 128, 255] {
            assert!(shadow_alpha(a) < a);
        }
    }

    #[test]
    fn drag_clamp_keeps_clock_inside_union() {
        let monitors = [mon(0, 0, 1920, 1040), mon(1920, 0, 1280, 1024)];
        assert_eq!(
            clamp_clock_to_union(100.0, 100.0, 156.0, &monitors),
            (100.0, 100.0)
        );
        // 拖出右侧：夹到包围盒右边缘。
        assert_eq!(
            clamp_clock_to_union(4000.0, 500.0, 156.0, &monitors),
            (3200.0 - 156.0, 500.0)
        );
        // 拖出顶部。
        assert_eq!(
            clamp_clock_to_union(100.0, -50.0, 156.0, &monitors),
            (100.0, 0.0)
        );
        assert_eq!(clamp_clock_to_union(1.0, 2.0, 156.0, &[]), (1.0, 2.0));
    }

    #[test]
    fn default_position_is_top_centered() {
        let area = PxRect {
            x: 0,
            y: 0,
            w: 3840,
            h: 2088,
        };
        assert_eq!(default_clock_pos(area, 156.0, 28.0), (1842.0, 28.0));
        // 副屏原点不为 0：在该屏内居中。
        let secondary = PxRect {
            x: 3840,
            y: 0,
            w: 1920,
            h: 1040,
        };
        assert_eq!(default_clock_pos(secondary, 156.0, 28.0), (4722.0, 28.0));
        // 屏比组件窄：贴左边而不是出现负坐标（负值会被当成「未放置」）。
        let small = PxRect {
            x: 10,
            y: 20,
            w: 100,
            h: 100,
        };
        assert_eq!(default_clock_pos(small, 156.0, 28.0), (10.0, 48.0));
    }

    #[test]
    fn anchor_positions_cover_the_nine_grid() {
        let area = PxRect {
            x: 0,
            y: 0,
            w: 3840,
            h: 2088,
        };
        let cases = [
            (ClockAnchor::TopLeft, (28.0, 28.0)),
            (ClockAnchor::Top, (1842.0, 28.0)),
            (ClockAnchor::TopRight, (3656.0, 28.0)),
            (ClockAnchor::Left, (28.0, 966.0)),
            (ClockAnchor::Center, (1842.0, 966.0)),
            (ClockAnchor::Right, (3656.0, 966.0)),
            (ClockAnchor::BottomLeft, (28.0, 1904.0)),
            (ClockAnchor::Bottom, (1842.0, 1904.0)),
            (ClockAnchor::BottomRight, (3656.0, 1904.0)),
        ];
        for (anchor, want) in cases {
            assert_eq!(
                anchor_clock_pos(area, 156.0, anchor, 28.0),
                want,
                "{}",
                anchor.label()
            );
        }
        // 副屏以自身工作区原点为基准。
        let secondary = PxRect {
            x: 3840,
            y: 0,
            w: 1920,
            h: 1040,
        };
        assert_eq!(
            anchor_clock_pos(secondary, 156.0, ClockAnchor::Center, 28.0),
            (4722.0, 442.0)
        );
        // 屏幕比时钟还小：统一贴左上，绝不产生负坐标（负值会被当成「未放置」）。
        let tiny = PxRect {
            x: 10,
            y: 20,
            w: 100,
            h: 100,
        };
        for anchor in ClockAnchor::GRID.into_iter().flatten() {
            assert_eq!(
                anchor_clock_pos(tiny, 156.0, anchor, 28.0),
                (10.0, 20.0),
                "{}",
                anchor.label()
            );
        }
    }

    #[test]
    fn unplaced_sentinel_is_not_treated_as_a_real_position() {
        assert!(needs_placement(-1.0, -1.0));
        assert!(needs_placement(100.0, -1.0));
        assert!(!needs_placement(0.0, 0.0));
    }

    #[test]
    fn zero_area_monitor_does_not_drag_clock_to_origin() {
        // 虚拟显示驱动/枚举早期可能返回 0 面积工作区，不能据此把时钟夹到 (0,0)。
        let monitors = [mon(0, 0, 0, 0)];
        assert_eq!(
            settle_clock_pos(3656.0, 28.0, 156.0, &monitors),
            (3656.0, 28.0)
        );
        assert_eq!(
            clamp_clock_to_union(3656.0, 28.0, 156.0, &monitors),
            (3656.0, 28.0)
        );
    }

    #[test]
    fn settle_moves_fully_offscreen_clock_into_nearest_monitor() {
        let monitors = [mon(0, 0, 1920, 1040), mon(1920, 0, 1280, 1024)];
        // 拔掉副屏后原位置失效：应整体移入剩下的屏。
        let (x, y) = settle_clock_pos(2400.0, 100.0, 156.0, &monitors[..1]);
        assert_eq!((x, y), (1920.0 - 156.0, 100.0));
        // 分辨率变小：旧坐标被夹回新工作区。
        let small = [mon(0, 0, 1280, 720)];
        let (x, y) = settle_clock_pos(1700.0, 900.0, 156.0, &small);
        assert_eq!((x, y), (1280.0 - 156.0, 720.0 - 156.0));
    }

    #[test]
    fn settle_keeps_mostly_visible_clock() {
        let monitors = [mon(0, 0, 1920, 1040)];
        // 可见面积仍 > 60%：保持位置（只做包围盒夹取，右侧最多贴到工作区边缘）。
        assert_eq!(
            settle_clock_pos(1800.0, 100.0, 156.0, &monitors),
            (1920.0 - 156.0, 100.0)
        );
        // 只露出一小条（< 60%）：整体移回屏内。
        assert_eq!(
            settle_clock_pos(1900.0, 100.0, 156.0, &monitors),
            (1920.0 - 156.0, 100.0)
        );
    }

    #[test]
    fn settle_fills_gap_between_offset_monitors() {
        // 两块屏上下错位，包围盒里存在不属于任何屏的空洞。
        let monitors = [mon(0, 0, 1920, 1080), mon(1920, 300, 1920, 1080)];
        let (x, y) = settle_clock_pos(1900.0, 0.0, 156.0, &monitors);
        // 落在左屏右边缘或右屏顶部之外 → 必须整体回到某块屏内。
        assert!(
            monitors
                .iter()
                .any(|m| overlap_area(x, y, 156.0, 156.0, m.work) >= 156.0 * 156.0 * 0.6),
            "落定后应完整落在某块屏上，实际 ({x}, {y})"
        );
    }

    #[test]
    fn digital_and_flip_grow_wider_with_seconds() {
        let mut cfg = ClockConfig {
            style: ClockStyle::Digital,
            show_seconds: false,
            ..ClockConfig::default()
        };
        let (w1, h1) = clock_pixel_size(&cfg);
        cfg.show_seconds = true;
        let (w2, h2) = clock_pixel_size(&cfg);
        assert_eq!(h1, h2, "高度不变，字号才不会被压小");
        assert!(w2 > w1 * 1.5, "显示秒应整体向右加宽");

        cfg.style = ClockStyle::Flip;
        cfg.show_seconds = false;
        let (w1, h1) = clock_pixel_size(&cfg);
        cfg.show_seconds = true;
        let (w2, h2) = clock_pixel_size(&cfg);
        assert_eq!(h1, h2);
        assert!(w2 > w1 * 1.4, "三张卡片应保持原卡宽，只增加总宽");
    }

    #[test]
    fn gradient_segments_scale_with_radius() {
        // 旧实现固定 32 段；表盘半径约 70pt 时应至少 64 段，避免肉眼可见的棱角。
        assert_eq!(gradient_segments(10.0), 64);
        assert!(gradient_segments(70.0) >= 100);
        assert_eq!(gradient_segments(200.0), 192);
    }

    #[test]
    fn right_anchor_and_clamp_account_for_wider_clock() {
        let area = PxRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        let width = 156.0 * 1.6;
        let (x, _) = anchor_clock_rect(area, width, 156.0, ClockAnchor::Right, 28.0);
        assert!((x + width - (1920.0 - 28.0)).abs() < 0.01);
        // 宽组件贴右缘落定时按新宽度夹取，不会裁掉秒位。
        let monitors = [mon(0, 0, 1920, 1040)];
        let (x, _) = settle_clock_rect(1900.0, 100.0, width, 156.0, &monitors);
        assert!((x - (1920.0 - width)).abs() < 0.01);
    }
}
