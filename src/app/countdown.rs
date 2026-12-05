//! 桌面倒计时组件：最多三个实例并存，可拖动、暂停/继续，到零后保持显示。
//!
//! 与时钟共用桌面坐标语义（物理像素）与多屏夹取；每实例独立记忆位置，
//! 颜色/透明度/尺寸由 `CountdownConfig` 统一控制。
//! 只在仍有运行中的实例时按秒请求重绘，暂停/结束不产生空闲重绘。

use std::time::Duration;

use egui::{Align2, Color32, FontFamily, FontId, Id, Pos2, Rect, Sense, Stroke, Vec2};

use crate::config::{
    split_countdown, CountdownConfig, CountdownItem, CLOCK_ALPHA_MIN, CLOCK_SIZE_RANGE,
    COUNTDOWN_MAX,
};
use crate::platform::desktop::MonitorInfo;
use crate::platform::PxRect;
use crate::reminder::scheduler::{now_secs, now_secs_and_subsec};

use super::clock::{clamp_clock_rect_to_union, next_tick_secs, settle_clock_rect};
use super::DeskApp;

/// 组件宽高比：四组「天/时/分/秒」卡片横向排列。
const ASPECT: f32 = 2.2;
/// 首次放置时距工作区边缘的留白（物理像素）。
const PLACE_MARGIN: f32 = 28.0;
/// 多个实例首次放置时的纵向间隔（物理像素）。
const STACK_GAP: f32 = 14.0;
/// 天/时/分/秒四张卡片各占的秒数，用于滚轮按卡片调节。
const CARD_UNIT_SECS: [i64; 4] = [86_400, 3_600, 60, 1];

/// 四张卡片的外框（天/时/分/秒）：绘制与滚轮命中共用同一套几何，避免错位。
fn card_rects(rect: Rect) -> [Rect; 4] {
    let h = rect.height();
    let card_top = rect.top() + h * 0.22;
    let card_h = h * 0.50;
    let card_w = h * 0.43;
    let gap = h * 0.045;
    let group_w = card_w * 4.0 + gap * 3.0;
    let x0 = rect.center().x - group_w * 0.5;
    std::array::from_fn(|i| {
        Rect::from_min_size(
            egui::pos2(x0 + i as f32 * (card_w + gap), card_top),
            Vec2::new(card_w, card_h),
        )
    })
}

/// 原始滚轮位移（点）：不经 `smooth_scroll_delta`，避免一格被分摊到多帧导致连跳。
fn raw_wheel_points(input: &egui::InputState) -> f32 {
    input
        .raw
        .events
        .iter()
        .filter_map(|event| match event {
            egui::Event::MouseWheel { unit, delta, .. } => Some(match unit {
                egui::MouseWheelUnit::Line => delta.y * 40.0,
                egui::MouseWheelUnit::Page => delta.y * 400.0,
                egui::MouseWheelUnit::Point => delta.y,
            }),
            _ => None,
        })
        .sum()
}

/// 把滚轮位移折算成档数；不足一档时按方向记一档，保证普通鼠标一格走一步。
fn wheel_steps(delta: f32) -> i32 {
    if delta.abs() < 0.01 {
        return 0;
    }
    let steps = (delta / 40.0).round() as i32;
    if steps == 0 {
        delta.signum() as i32
    } else {
        steps
    }
}

/// 组件外框尺寸（物理像素）：高度取配置值，宽度按四组卡片推导。
pub(super) fn countdown_pixel_size(cfg: &CountdownConfig) -> (f32, f32) {
    let h = cfg
        .size
        .clamp(*CLOCK_SIZE_RANGE.start(), *CLOCK_SIZE_RANGE.end());
    (h * ASPECT, h)
}

/// 与单块显示器工作区的重叠面积（与时钟同一口径）。
fn overlap_area(x: f32, y: f32, w: f32, h: f32, work: PxRect) -> f32 {
    let left = x.max(work.x as f32);
    let top = y.max(work.y as f32);
    let right = (x + w).min(work.right() as f32);
    let bottom = (y + h).min(work.bottom() as f32);
    (right - left).max(0.0) * (bottom - top).max(0.0)
}

/// 实例当前所在屏的工作区；未放置或完全离屏时回退主屏。
fn work_area_for(x: f32, y: f32, w: f32, h: f32, monitors: &[MonitorInfo]) -> PxRect {
    let mut best: Option<(f32, PxRect)> = None;
    for m in monitors.iter().filter(|m| m.work.w > 0 && m.work.h > 0) {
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
    crate::platform::desktop::primary_work_area()
}

/// 首次放置：主屏顶部居中，并在时钟下方依次纵向排开。
fn default_countdown_pos(
    area: PxRect,
    w: f32,
    h: f32,
    index: usize,
    clock_offset: f32,
    margin: f32,
) -> (f32, f32) {
    let x = area.x as f32 + ((area.w as f32 - w) * 0.5).max(0.0);
    let y = area.y as f32 + margin + clock_offset + index as f32 * (h + STACK_GAP);
    let max_y = (area.bottom() as f32 - h).max(area.y as f32);
    (x, y.min(max_y))
}

/// 已保存位置 → 本帧外框（逻辑点），越界时夹进当前显示器工作区。
fn item_display_rect(
    item: &CountdownItem,
    cfg: &CountdownConfig,
    monitors: &[MonitorInfo],
    scale: f32,
) -> Rect {
    let scale = scale.max(1.0);
    let (w, h) = countdown_pixel_size(cfg);
    let rect = Rect::from_min_size(
        egui::pos2(item.x / scale, item.y / scale),
        Vec2::new(w / scale, h / scale),
    );
    let area = work_area_for(item.x, item.y, w, h, monitors);
    let left = area.x as f32 / scale;
    let top = area.y as f32 / scale;
    let right = area.right() as f32 / scale;
    let bottom = area.bottom() as f32 / scale;
    let x = rect.left().clamp(left, (right - rect.width()).max(left));
    let y = rect.top().clamp(top, (bottom - rect.height()).max(top));
    Rect::from_min_size(egui::pos2(x, y), rect.size())
}

impl super::DeskApp {
    /// 各倒计时当前占用的逻辑矩形；未启用/整理层隐藏时为空。
    ///
    /// 桌面子窗口没有逐像素透明，窗口区域必须覆盖所有需要绘制的控件。
    pub(super) fn countdown_region_rects(&self) -> Vec<Rect> {
        if !self.overlay_visible || self.launcher_open {
            return Vec::new();
        }
        let scale = self.scale.max(1.0);
        self.cfg
            .countdown
            .items
            .iter()
            .filter(|it| it.x >= 0.0 && it.y >= 0.0)
            .map(|it| item_display_rect(it, &self.cfg.countdown, &self.monitors, scale))
            .collect()
    }
}

/// 图元用色工具（与时钟保持一致的 alpha 口径）。
fn with_alpha(rgb: [u8; 3], alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], alpha)
}

fn dim(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

fn scale_alpha(alpha: u8, factor: f32) -> u8 {
    (f32::from(alpha) * factor).round().clamp(0.0, 255.0) as u8
}

fn luma(rgb: [u8; 3]) -> f32 {
    (0.2126 * f32::from(rgb[0]) + 0.7152 * f32::from(rgb[1]) + 0.0722 * f32::from(rgb[2])) / 255.0
}

impl DeskApp {
    /// 新建一个倒计时；超过上限时提示而不入列。
    pub(super) fn create_countdown(&mut self, title: &str, minutes: u32) {
        if self.cfg.countdown.items.len() >= COUNTDOWN_MAX {
            self.toast_msg(crate::i18n::trf("最多同时 {} 个倒计时", &[&COUNTDOWN_MAX]));
            return;
        }
        let minutes = minutes.max(1);
        // 标题完全由用户决定（如「距离下班还有」）；留空时只显示数字卡片。
        let item = CountdownItem::new(title.trim(), minutes, now_secs());
        self.cfg.countdown.items.push(item);
        self.ctx.request_repaint();
        self.persist();
        log::info!("新建桌面倒计时：{} 分钟", minutes);
    }

    /// 检查到零的倒计时并发出一次提醒；同时为运行中的实例安排下一次唤醒。
    ///
    /// 不依赖叠加层是否可见：隐藏桌面或打开启动台时 `draw_countdowns` 不运行，
    /// 这里仍按秒推进，保证提醒准时。
    pub(super) fn poll_countdown_finish(&mut self) {
        // 与倒计时显示共用同一次时间读取，避免跨秒时显示与调度错位。
        let (now, subsec) = now_secs_and_subsec();
        let mut finished: Vec<String> = Vec::new();
        for item in &mut self.cfg.countdown.items {
            if item.notified || item.remaining_at(now) > 0 {
                continue;
            }
            item.notified = true;
            let title = item.title.trim();
            finished.push(if title.is_empty() {
                crate::i18n::tr("倒计时").to_string()
            } else {
                title.to_string()
            });
        }
        if !finished.is_empty() {
            self.persist();
            self.ctx.request_repaint();
            self.notify_countdown_finished(&finished);
        }
        if self
            .cfg
            .countdown
            .items
            .iter()
            .any(|item| item.is_running() && item.remaining_at(now) > 0)
        {
            // 对齐整秒边界：固定 1s 间隔会累积相位漂移，最终漏掉一秒。
            self.ctx
                .request_repaint_after(Duration::from_secs_f64(next_tick_secs(subsec, 0, true)));
        }
    }

    /// 倒计时结束提醒：优先托盘气泡，气泡通道不可用时退回叠加层 toast。
    fn notify_countdown_finished(&mut self, titles: &[String]) {
        let title = if titles.len() == 1 {
            crate::i18n::tr("倒计时结束").to_string()
        } else {
            crate::i18n::trf("{} 个倒计时结束", &[&titles.len()])
        };
        let body = titles.join("\n");
        if !crate::platform::message_window::notify_status(&title, &body) {
            log::warn!("倒计时结束气泡不可用，改用叠加层提示：{body}");
            self.toast_msg(format!("{title}：{body}"));
        }
    }

    /// 滚轮调节倒计时：`unit` 0=天 1=时 2=分 3=秒，`steps` 为正表示增加。
    ///
    /// 运行中直接改截止时间；暂停中只改冻结的剩余秒数，不擅自恢复运行。
    /// 人工把时间拨到零不触发结束提醒（视为用户主动归零）。
    fn adjust_countdown(&mut self, index: usize, unit: usize, steps: i32, now: i64) {
        let delta = CARD_UNIT_SECS.get(unit).copied().unwrap_or(1) * i64::from(steps);
        let item = &mut self.cfg.countdown.items[index];
        item.adjust_remaining(delta, now);
        log::debug!(
            "倒计时滚轮调节：第 {} 张卡片 {:+} 档 → 剩余 {} 秒",
            unit,
            steps,
            item.remaining_at(now)
        );
    }

    /// 指针是否落在任一倒计时上（框选/桌面右键避让）。
    pub(super) fn countdown_contains(&self, pos: Pos2) -> bool {
        if !self.overlay_visible || self.launcher_open {
            return false;
        }
        let scale = self.ctx.pixels_per_point().max(1.0);
        self.cfg.countdown.items.iter().any(|item| {
            item_display_rect(item, &self.cfg.countdown, &self.monitors, scale).contains(pos)
        })
    }

    /// 尺寸/分辨率变化后把每个实例夹回各自所在屏的工作区。
    pub(super) fn clamp_countdowns_to_work_area(&mut self) {
        let (w, h) = countdown_pixel_size(&self.cfg.countdown);
        let mut changed = false;
        for item in &mut self.cfg.countdown.items {
            if item.x < 0.0 || item.y < 0.0 {
                continue;
            }
            let (x, y) = settle_clock_rect(item.x, item.y, w, h, &self.monitors);
            if (x, y) != (item.x, item.y) {
                item.x = x;
                item.y = y;
                changed = true;
            }
        }
        if changed {
            self.ctx.request_repaint();
        }
    }

    /// 绘制全部倒计时并处理拖动、暂停与关闭。
    pub(super) fn draw_countdowns(&mut self, ui: &mut egui::Ui) {
        if !self.overlay_visible || self.launcher_open || self.cfg.countdown.items.is_empty() {
            self.countdown_drag = None;
            return;
        }
        let scale = ui.ctx().pixels_per_point().max(1.0);
        let (now, subsec) = now_secs_and_subsec();
        let mut persist = false;
        let mut ticking = false;
        let mut index = 0;
        // 弹窗打开时滚轮留给弹窗本身，不调节桌面组件。
        let wheel = if matches!(self.modal, super::Modal::None) {
            wheel_steps(ui.input(raw_wheel_points))
        } else {
            0
        };

        while index < self.cfg.countdown.items.len() {
            let (w, h) = countdown_pixel_size(&self.cfg.countdown);
            if self.cfg.countdown.items[index].x < 0.0 || self.cfg.countdown.items[index].y < 0.0 {
                let area = crate::platform::desktop::primary_work_area();
                let clock_offset = if self.cfg.clock.enabled {
                    self.cfg.clock.size + 18.0
                } else {
                    0.0
                };
                let (x, y) = default_countdown_pos(area, w, h, index, clock_offset, PLACE_MARGIN);
                let item = &mut self.cfg.countdown.items[index];
                item.x = x;
                item.y = y;
                persist = true;
            }

            let rect = item_display_rect(
                &self.cfg.countdown.items[index],
                &self.cfg.countdown,
                &self.monitors,
                scale,
            );
            let remaining = self.cfg.countdown.items[index].remaining_at(now);
            ticking |= self.cfg.countdown.items[index].is_running() && remaining > 0;

            let id = Id::unique("desktop-countdown").with(index);
            let resp = ui.interact(rect, id, Sense::click_and_drag());
            let hovered = ui.rect_contains_pointer(rect);
            if hovered {
                ui.ctx().set_cursor_icon(if resp.dragged() {
                    egui::CursorIcon::Grabbing
                } else {
                    egui::CursorIcon::Grab
                });
            }

            // 先登记按钮：后登记的控件优先命中，按下按钮不会同时拖动整块。
            let btn = 24.0;
            let close_rect = Rect::from_min_size(
                egui::pos2(rect.right() - btn - 4.0, rect.top() + 4.0),
                Vec2::splat(btn),
            );
            let pause_rect = Rect::from_min_size(
                egui::pos2(close_rect.left() - btn - 4.0, rect.top() + 4.0),
                Vec2::splat(btn),
            );
            let over_button = |p: Pos2| pause_rect.contains(p) || close_rect.contains(p);
            let pause_resp = ui.interact(pause_rect, id.with("pause"), Sense::click());
            let close_resp = ui.interact(close_rect, id.with("close"), Sense::click());

            if pause_resp.clicked() {
                let item = &mut self.cfg.countdown.items[index];
                if item.is_running() {
                    item.pause(now);
                } else {
                    item.resume(now);
                }
                persist = true;
            }
            if close_resp.clicked() {
                self.cfg.countdown.items.remove(index);
                self.countdown_drag = None;
                persist = true;
                continue;
            }

            // 滚轮落在哪张卡片，就按该单位加减：天/时/分/秒各走一步。
            if wheel != 0 {
                if let Some(pos) = ui.input(|i| i.pointer.hover_pos()) {
                    if let Some(unit) = card_rects(rect).iter().position(|card| card.contains(pos))
                    {
                        self.adjust_countdown(index, unit, wheel, now);
                        persist = true;
                        let item = &self.cfg.countdown.items[index];
                        ticking |= item.is_running() && item.remaining_at(now) > 0;
                    }
                }
            }

            if resp.drag_started() {
                if let Some(p) = ui
                    .input(|i| i.pointer.press_origin())
                    .filter(|p| !over_button(*p))
                {
                    self.countdown_drag = Some((index, p - rect.min));
                }
            }
            if resp.dragged() {
                if let Some((_, grab)) = self.countdown_drag.filter(|(di, _)| *di == index) {
                    if let Some(p) = ui.input(|i| i.pointer.interact_pos()) {
                        let nx = (p.x - grab.x) * scale;
                        let ny = (p.y - grab.y) * scale;
                        let (nx, ny) = clamp_clock_rect_to_union(nx, ny, w, h, &self.monitors);
                        let item = &mut self.cfg.countdown.items[index];
                        item.x = nx;
                        item.y = ny;
                    }
                }
            }
            if resp.drag_stopped() && matches!(self.countdown_drag, Some((di, _)) if di == index) {
                self.countdown_drag = None;
                let item = &mut self.cfg.countdown.items[index];
                let (nx, ny) = settle_clock_rect(item.x, item.y, w, h, &self.monitors);
                item.x = nx;
                item.y = ny;
                persist = true;
            }

            // 到零后保持显示；点击整块重新开始（按钮区域除外）。
            let finished = self.cfg.countdown.items[index].is_finished(now);
            let clicked = resp.clicked()
                && !ui
                    .input(|i| i.pointer.interact_pos())
                    .is_some_and(over_button);
            if clicked && finished {
                self.cfg.countdown.items[index].restart(now);
                persist = true;
                ticking = true;
            }

            let item = self.cfg.countdown.items[index].clone();
            paint_item(ui, rect, &item, &self.cfg.countdown, now, hovered);
            index += 1;
        }

        if persist {
            self.persist();
            ui.ctx().request_repaint();
        }
        if ticking {
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(next_tick_secs(subsec, 0, true)));
        }
    }
}

/// 标题行：空标题不显示占位文案；状态后缀只在有标题时用「·」连接。
fn title_line(title: &str, finished: bool, paused: bool) -> String {
    let base = title.trim();
    let state = if finished {
        crate::i18n::tr("已结束")
    } else if paused {
        crate::i18n::tr("已暂停")
    } else {
        ""
    };
    match (base.is_empty(), state.is_empty()) {
        (true, true) => String::new(),
        (true, false) => state.to_string(),
        (false, true) => base.to_string(),
        (false, false) => format!("{base} · {state}"),
    }
}

/// 绘制单个倒计时：标题 + 天/时/分/秒四张卡片 + 单位。
fn paint_item(
    ui: &egui::Ui,
    rect: Rect,
    item: &CountdownItem,
    cfg: &CountdownConfig,
    now: i64,
    hovered: bool,
) {
    let painter = ui.painter();
    let h = rect.height();
    let hc = crate::ui::tokens::high_contrast_text();
    // 高对比度下不透明度强制拉满，避免数字与壁纸糊在一起。
    let alpha = if hc.is_some() {
        255
    } else {
        cfg.alpha.max(CLOCK_ALPHA_MIN)
    };
    let ink = with_alpha(cfg.color, alpha);
    let remaining = item.remaining_at(now);
    let finished = remaining == 0;
    let paused = !item.is_running() && !finished;
    let (days, hours, minutes, seconds) = split_countdown(remaining);

    // 面板明暗跟随用户颜色：亮色数字配深色薄片，暗色数字配浅色薄片。
    let bright = luma(cfg.color) >= 0.55;
    let panel_rgb = if bright {
        [14, 18, 26]
    } else {
        [250, 250, 252]
    };
    let panel = with_alpha(
        panel_rgb,
        scale_alpha(alpha, if hc.is_some() { 0.55 } else { 0.38 }),
    );
    let border = if bright {
        dim(Color32::WHITE, scale_alpha(alpha, 0.18))
    } else {
        dim(Color32::BLACK, scale_alpha(alpha, 0.14))
    };
    let border_stroke = match hc {
        Some(system) => Stroke::new(2.0, system),
        None => Stroke::new(1.0, border),
    };
    let shadow = dim(Color32::BLACK, scale_alpha(alpha, 0.35));

    let title_y = rect.top() + h * 0.105;
    let title_size = (h * 0.085).max(9.0);
    let title = title_line(&item.title, finished, paused);
    let title_color = if finished {
        dim(crate::ui::tokens::DANGER, alpha)
    } else {
        dim(ink, scale_alpha(alpha, 0.82))
    };
    let title_clip = Rect::from_min_max(
        egui::pos2(rect.left() + 4.0, rect.top()),
        egui::pos2(rect.right() - 4.0, rect.top() + h * 0.22),
    );
    if !title.is_empty() {
        painter.with_clip_rect(title_clip).text(
            egui::pos2(rect.center().x, title_y),
            Align2::CENTER_CENTER,
            title,
            FontId::proportional(title_size),
            title_color,
        );
    }

    let cards = card_rects(rect);
    let card_h = cards[0].height();
    let number_color = if finished {
        dim(ink, scale_alpha(alpha, 0.45))
    } else if paused {
        dim(ink, scale_alpha(alpha, 0.62))
    } else {
        ink
    };
    let unit_color = dim(ink, scale_alpha(alpha, 0.72));
    let unit_size = (h * 0.075).max(crate::ui::tokens::T_MIN);
    let units = [
        crate::i18n::tr("天"),
        crate::i18n::tr("时"),
        crate::i18n::tr("分"),
        crate::i18n::tr("秒"),
    ];
    let values = [days, hours, minutes, seconds];

    for (i, value) in values.iter().enumerate() {
        let card = cards[i];
        let radius = crate::ui::tokens::R_MD;
        painter.rect_filled(card, egui::CornerRadius::same(radius), panel);
        painter.rect_stroke(
            card,
            egui::CornerRadius::same(radius),
            border_stroke,
            egui::StrokeKind::Inside,
        );

        let text = format!("{value:02}");
        // 天数超过两位时缩小字号，保证不越出卡片。
        let fit = (2.0 / text.len().max(2) as f32).clamp(0.55, 1.0);
        let number_size = card_h * 0.58 * fit;
        let font = FontId::new(number_size, FontFamily::Name("zh_bold".into()));
        let center = egui::pos2(card.center().x, card.center().y - h * 0.01);
        painter.text(
            center + Vec2::new(0.0, (h * 0.006).max(0.8)),
            Align2::CENTER_CENTER,
            &text,
            font.clone(),
            shadow,
        );
        painter.text(center, Align2::CENTER_CENTER, &text, font, number_color);

        painter.text(
            egui::pos2(card.center().x, card.bottom() + h * 0.075),
            Align2::CENTER_CENTER,
            units[i],
            FontId::proportional(unit_size),
            unit_color,
        );
    }

    if hovered {
        let btn = 24.0;
        let close_rect = Rect::from_min_size(
            egui::pos2(rect.right() - btn - 4.0, rect.top() + 4.0),
            Vec2::splat(btn),
        );
        let pause_rect = Rect::from_min_size(
            egui::pos2(close_rect.left() - btn - 4.0, rect.top() + 4.0),
            Vec2::splat(btn),
        );
        let bubble = dim(Color32::BLACK, scale_alpha(cfg.alpha, 0.42));
        let glyph = dim(Color32::WHITE, scale_alpha(cfg.alpha, 0.92));
        for (r, icon) in [
            (
                pause_rect,
                if item.is_running() {
                    crate::ui::icons::Icon::Pause
                } else {
                    crate::ui::icons::Icon::Play
                },
            ),
            (close_rect, crate::ui::icons::Icon::Close),
        ] {
            painter.circle_filled(r.center(), btn * 0.5, bubble);
            crate::ui::icons::paint_sized(painter, r.center(), 13.0, icon, glyph);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::title_line;

    #[test]
    fn custom_title_and_empty_title_rendering_rules() {
        assert_eq!(title_line("距离下班还有", false, false), "距离下班还有");
        // 只有空白也算空标题：运行中不画标题行。
        assert_eq!(title_line("   ", false, false), "");
        // 空标题 + 状态：只显示状态，不出现孤立的「·」。
        assert_eq!(title_line("", true, false), "已结束");
        assert_eq!(title_line("  ", false, true), "已暂停");
        assert_eq!(
            title_line("距离发布会还有", false, true),
            "距离发布会还有 · 已暂停"
        );
        assert_eq!(
            title_line("距离下班还有", true, false),
            "距离下班还有 · 已结束"
        );
    }
}
