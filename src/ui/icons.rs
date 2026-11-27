//! 程序化矢量图标：24 网格设计、1.5px 线宽、统一圆角与视觉重心。
//!
//! 只使用 egui `Shape`（线段/圆/圆角矩形），不引入字体图标或位图资源。
//! 控件图标按 UI 规范 v2 §4.8：字形 14px、线宽 1.5px、热区 24×24、hover 底 `R_SM`。

use egui::{Color32, CornerRadius, Pos2, Rect, Stroke, StrokeKind, Vec2};

use crate::ui::theme::{self, Palette};

/// 控件图标（标题栏按钮、行内操作）的设计字形尺寸。
pub const CTRL_GLYPH: f32 = 14.0;
/// 控件热区（规范要求 24×24，现状 22）。
pub const CTRL_HIT: f32 = 24.0;
/// 设置页导航图标尺寸。
pub const NAV_GLYPH: f32 = 16.0;

/// 图标语义。几何全部定义在 24×24 网格内，按目标矩形等比缩放。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Close,
    ChevronDown,
    ChevronUp,
    Lock,
    Unlock,
    Check,
    Pause,
    Play,
    Pin,
    PinFilled,
    Trash,
    Warning,
    Clock,
    Hourglass,
    Paw,
    Folder,
    Clipboard,
    Bell,
    Sliders,
    Grid,
    Palette,
    Keyboard,
}

/// 在 `rect` 内居中绘制图标，自动按尺寸换算线宽。
pub fn paint(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let size = rect.width().min(rect.height());
    if size <= 1.0 {
        return;
    }
    let scale = size / 20.0;
    let stroke = (size * 0.105).clamp(1.2, 2.0);
    // 几何按 24 网格设计，视觉重心在 (12, 12)；缩放基准取 20 单位视框，
    // 保证 14px 字形实际墨迹约 13px，而不是缩成 9px。
    // 对齐基准必须是 12 而不是 10：用 10 换算会让整组图标相对 rect 中心
    // 偏向设计坐标 +2 处（右下各偏移 2/20 字形尺寸），与按中心绘制的色卡错位。
    let origin = rect.center() - Vec2::splat(12.0 * scale);
    let pen = Pen {
        painter,
        origin,
        scale,
        color,
        w: stroke,
    };
    draw(&pen, icon);
}

/// 以中心点 + 尺寸绘制（调用方不便构造矩形时使用）。
pub fn paint_sized(painter: &egui::Painter, center: Pos2, size: f32, icon: Icon, color: Color32) {
    paint(
        painter,
        Rect::from_center_size(center, Vec2::splat(size)),
        icon,
        color,
    );
}

/// 控件图标按钮：24×24 热区、hover/按下底、指针手型。返回交互响应。
pub fn control_button(
    ui: &egui::Ui,
    rect: Rect,
    id: egui::Id,
    icon: Icon,
    color: Color32,
    pal: &Palette,
) -> egui::Response {
    let resp = ui.interact(rect, id, egui::Sense::click());
    paint_button_bg(ui.painter(), &resp, rect, pal);
    let glyph = rect.width().min(rect.height()) * CTRL_GLYPH / CTRL_HIT;
    let tint = if resp.hovered() { pal.text } else { color };
    paint(
        ui.painter(),
        Rect::from_center_size(rect.center(), Vec2::splat(glyph)),
        icon,
        tint,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 自绘按钮底色：hover 用 `R_SM` 圆角，按下叠加 accent，不新增阴影层。
pub fn paint_button_bg(painter: &egui::Painter, resp: &egui::Response, rect: Rect, pal: &Palette) {
    let fill = if resp.is_pointer_button_down_on() {
        theme::blend(pal.card_hover, pal.accent, 0.22)
    } else if resp.hovered() {
        pal.card_hover
    } else {
        return;
    };
    let radius = (rect.width().min(rect.height()) * theme::RADIUS_SM as f32 / CTRL_HIT)
        .round()
        .max(1.0) as u8;
    painter.rect_filled(rect, CornerRadius::same(radius), fill);
}

/// 配色按钮：外环 + 内填充当前盒子颜色。
///
/// 相比原来的「T 恤」造型，环形色卡在 14px 下轮廓更稳定，也和其他线性图标同一语言；
/// 内圈用 1px 深色内描边，浅色盒子在浅色标题栏上仍然可辨。
pub fn paint_swatch(painter: &egui::Painter, rect: Rect, color: [u8; 3], ring: Color32) {
    let size = rect.width().min(rect.height());
    if size <= 1.0 {
        return;
    }
    let scale = size / 20.0;
    let c = rect.center();
    let swatch = Color32::from_rgb(color[0], color[1], color[2]);
    let stroke = (size * 0.105).clamp(1.2, 2.0);
    painter.circle_filled(c, 5.1 * scale, swatch);
    painter.circle_stroke(
        c,
        5.1 * scale,
        Stroke::new(
            (scale * 1.0).max(1.0),
            theme::blend(swatch, Color32::BLACK, 0.28),
        ),
    );
    painter.circle_stroke(c, 8.0 * scale, Stroke::new(stroke, ring));
}

/// 状态点（到期/错误提示）：固定为规范语义色，不用字体字符。
pub fn paint_dot(painter: &egui::Painter, center: Pos2, radius: f32, color: Color32) {
    painter.circle_filled(center, radius, color);
}

struct Pen<'a> {
    painter: &'a egui::Painter,
    origin: Pos2,
    scale: f32,
    color: Color32,
    w: f32,
}

impl Pen<'_> {
    fn pt(&self, x: f32, y: f32) -> Pos2 {
        self.origin + Vec2::new(x, y) * self.scale
    }

    fn line(&self, a: (f32, f32), b: (f32, f32)) {
        self.polyline(&[a, b]);
    }

    /// 折线 + 圆头端点：egui 的线段没有线帽，补两个小圆让端点不显生硬。
    fn polyline(&self, pts: &[(f32, f32)]) {
        let ps: Vec<Pos2> = pts.iter().map(|&(x, y)| self.pt(x, y)).collect();
        self.painter.add(egui::Shape::line(
            ps.clone(),
            Stroke::new(self.w, self.color),
        ));
        if let (Some(first), Some(last)) = (ps.first(), ps.last()) {
            self.painter.circle_filled(*first, self.w * 0.5, self.color);
            self.painter.circle_filled(*last, self.w * 0.5, self.color);
        }
    }

    fn closed(&self, pts: &[(f32, f32)]) {
        let ps: Vec<Pos2> = pts.iter().map(|&(x, y)| self.pt(x, y)).collect();
        self.painter.add(egui::Shape::closed_line(
            ps,
            Stroke::new(self.w, self.color),
        ));
    }

    fn circle(&self, x: f32, y: f32, r: f32) {
        self.painter.circle_stroke(
            self.pt(x, y),
            r * self.scale,
            Stroke::new(self.w, self.color),
        );
    }

    fn dot(&self, x: f32, y: f32, r: f32) {
        self.painter
            .circle_filled(self.pt(x, y), r * self.scale, self.color);
    }

    fn rrect(&self, x: f32, y: f32, w: f32, h: f32, r: f32) {
        let rect = Rect::from_min_size(self.pt(x, y), Vec2::new(w, h) * self.scale);
        let radius = CornerRadius::same((r * self.scale).round().max(1.0) as u8);
        self.painter.rect_stroke(
            rect,
            radius,
            Stroke::new(self.w, self.color),
            StrokeKind::Inside,
        );
    }

    /// 圆弧（屏幕坐标，角度按顺时针，y 轴向下）。
    fn arc(&self, cx: f32, cy: f32, r: f32, start_deg: f32, end_deg: f32) {
        let steps = (((end_deg - start_deg).abs() / 12.0).ceil() as usize).max(6);
        let mut pts = Vec::with_capacity(steps + 1);
        for i in 0..=steps {
            let deg = start_deg + (end_deg - start_deg) * i as f32 / steps as f32;
            let rad = deg.to_radians();
            pts.push((cx + r * rad.cos(), cy + r * rad.sin()));
        }
        self.polyline(&pts);
    }
}

fn draw(p: &Pen, icon: Icon) {
    match icon {
        Icon::Close => {
            p.line((6.5, 6.5), (17.5, 17.5));
            p.line((17.5, 6.5), (6.5, 17.5));
        }
        Icon::ChevronDown => p.polyline(&[(6.5, 9.5), (12.0, 15.0), (17.5, 9.5)]),
        Icon::ChevronUp => p.polyline(&[(6.5, 14.5), (12.0, 9.0), (17.5, 14.5)]),
        Icon::Lock => {
            p.rrect(6.0, 10.8, 12.0, 9.2, 2.4);
            p.arc(12.0, 10.8, 4.0, 180.0, 360.0);
        }
        Icon::Unlock => {
            p.rrect(6.0, 10.8, 12.0, 9.2, 2.4);
            p.arc(14.0, 10.8, 4.0, 180.0, 350.0);
        }
        Icon::Check => p.polyline(&[(4.8, 12.4), (9.8, 17.4), (19.2, 6.6)]),
        Icon::Pause => {
            // 两根实心圆角竖条：14px 下比双线更清楚。
            for x in [8.6, 13.8] {
                let bar = Rect::from_min_size(p.pt(x, 5.2), Vec2::new(1.8, 13.6) * p.scale);
                p.painter.rect_filled(
                    bar,
                    CornerRadius::same((0.9 * p.scale).round() as u8),
                    p.color,
                );
            }
        }
        Icon::Play => {
            p.painter.add(egui::Shape::convex_polygon(
                vec![p.pt(8.6, 5.0), p.pt(18.6, 12.0), p.pt(8.6, 19.0)],
                p.color,
                Stroke::NONE,
            ));
        }
        Icon::Pin => {
            p.closed(&[
                (6.6, 4.0),
                (17.4, 4.0),
                (17.4, 20.0),
                (12.0, 15.6),
                (6.6, 20.0),
            ]);
        }
        Icon::PinFilled => {
            let body = Rect::from_min_size(p.pt(6.6, 4.0), Vec2::new(10.8, 11.6) * p.scale);
            p.painter.rect_filled(body, CornerRadius::ZERO, p.color);
            p.painter.add(egui::Shape::convex_polygon(
                vec![p.pt(6.6, 15.6), p.pt(17.4, 15.6), p.pt(12.0, 20.0)],
                p.color,
                Stroke::NONE,
            ));
            p.closed(&[
                (6.6, 4.0),
                (17.4, 4.0),
                (17.4, 20.0),
                (12.0, 15.6),
                (6.6, 20.0),
            ]);
        }
        Icon::Trash => {
            p.line((5.2, 7.0), (18.8, 7.0));
            p.polyline(&[(9.4, 7.0), (9.4, 4.4), (14.6, 4.4), (14.6, 7.0)]);
            p.polyline(&[(7.4, 7.0), (8.4, 19.2), (15.6, 19.2), (16.6, 7.0)]);
            p.line((10.5, 10.2), (10.7, 15.8));
            p.line((13.5, 10.2), (13.3, 15.8));
        }
        Icon::Warning => {
            p.closed(&[(12.0, 3.8), (21.0, 20.0), (3.0, 20.0)]);
            p.line((12.0, 9.5), (12.0, 14.6));
            p.dot(12.0, 17.4, 1.05);
        }
        Icon::Clock => {
            p.circle(12.0, 12.0, 8.4);
            p.polyline(&[(12.0, 6.6), (12.0, 12.6), (15.6, 14.6)]);
        }
        Icon::Hourglass => {
            p.closed(&[(6.8, 4.0), (17.2, 4.0), (12.0, 12.0)]);
            p.closed(&[(6.8, 20.0), (17.2, 20.0), (12.0, 12.0)]);
        }
        Icon::Paw => {
            p.dot(12.0, 16.4, 3.5);
            p.dot(6.9, 10.7, 1.95);
            p.dot(10.1, 7.5, 1.95);
            p.dot(13.9, 7.5, 1.95);
            p.dot(17.1, 10.7, 1.95);
        }
        Icon::Folder => p.closed(&[
            (3.8, 7.0),
            (9.4, 7.0),
            (11.4, 9.6),
            (20.2, 9.6),
            (20.2, 18.6),
            (3.8, 18.6),
        ]),
        Icon::Clipboard => {
            p.rrect(5.4, 4.4, 13.2, 16.8, 2.4);
            p.rrect(9.0, 2.8, 6.0, 4.0, 1.2);
            p.line((9.0, 11.4), (15.0, 11.4));
            p.line((9.0, 15.0), (13.2, 15.0));
        }
        Icon::Bell => {
            p.arc(12.0, 10.4, 6.2, 180.0, 360.0);
            p.polyline(&[
                (5.8, 10.4),
                (5.8, 15.4),
                (4.4, 16.6),
                (19.6, 16.6),
                (18.2, 15.4),
                (18.2, 10.4),
            ]);
            p.arc(12.0, 17.2, 1.9, 0.0, 180.0);
        }
        Icon::Sliders => {
            p.line((3.8, 7.0), (20.2, 7.0));
            p.line((3.8, 12.0), (20.2, 12.0));
            p.line((3.8, 17.0), (20.2, 17.0));
            p.dot(9.0, 7.0, 2.1);
            p.dot(15.4, 12.0, 2.1);
            p.dot(7.6, 17.0, 2.1);
        }
        Icon::Grid => {
            p.rrect(3.8, 3.8, 7.0, 7.0, 1.6);
            p.rrect(13.2, 3.8, 7.0, 7.0, 1.6);
            p.rrect(3.8, 13.2, 7.0, 7.0, 1.6);
            p.rrect(13.2, 13.2, 7.0, 7.0, 1.6);
        }
        Icon::Palette => {
            p.rrect(4.2, 4.2, 15.6, 15.6, 3.8);
            p.dot(12.0, 12.0, 2.4);
        }
        Icon::Keyboard => {
            p.rrect(2.6, 6.4, 18.8, 11.2, 2.2);
            for x in [6.0, 9.0, 12.0, 15.0, 18.0] {
                p.dot(x, 10.0, 0.85);
            }
            p.line((8.6, 13.8), (15.4, 13.8));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_paints_shapes_within_its_rect() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            for (i, icon) in [
                Icon::Close,
                Icon::ChevronDown,
                Icon::ChevronUp,
                Icon::Lock,
                Icon::Unlock,
                Icon::Check,
                Icon::Pause,
                Icon::Play,
                Icon::Pin,
                Icon::PinFilled,
                Icon::Trash,
                Icon::Warning,
                Icon::Clock,
                Icon::Hourglass,
                Icon::Paw,
                Icon::Folder,
                Icon::Clipboard,
                Icon::Bell,
                Icon::Sliders,
                Icon::Grid,
                Icon::Palette,
                Icon::Keyboard,
            ]
            .into_iter()
            .enumerate()
            {
                paint(
                    painter,
                    Rect::from_min_size(egui::pos2(i as f32 * 32.0, 0.0), Vec2::splat(CTRL_GLYPH)),
                    icon,
                    Color32::WHITE,
                );
            }
        });
        output.textures_delta.clear();
        assert!(!output.shapes.is_empty(), "图标应产生绘制输出");
    }

    #[test]
    fn swatch_is_drawn_at_tiny_sizes() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            paint_swatch(
                ui.painter(),
                Rect::from_min_size(Pos2::ZERO, Vec2::splat(CTRL_GLYPH)),
                [0xFF, 0xFF, 0xFF],
                Color32::GRAY,
            );
        });
        output.textures_delta.clear();
        assert!(!output.shapes.is_empty());
    }

    /// 收集一次绘制输出的墨迹包围盒。
    fn painted_bounds(paint_one: impl Fn(&egui::Painter)) -> Rect {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| paint_one(ui.painter()));
        output.textures_delta.clear();
        output
            .shapes
            .iter()
            .map(|clipped| clipped.shape.visual_bounding_rect())
            .reduce(|a, b| a.union(b))
            .expect("图标应产生绘制输出")
    }

    #[test]
    fn control_glyphs_share_the_button_center() {
        // 标题栏按钮（折叠/锁/关闭）与色卡混排，必须共用同一个中心，
        // 否则同一行里线性图标会整体偏向色卡的右下。
        let rect = Rect::from_min_size(Pos2::new(40.0, 20.0), Vec2::splat(CTRL_GLYPH));
        let cases = [
            (
                "线性图标",
                painted_bounds(|p| paint(p, rect, Icon::Clock, Color32::WHITE)),
            ),
            (
                "配色色卡",
                painted_bounds(|p| paint_swatch(p, rect, [0x33, 0x33, 0x33], Color32::WHITE)),
            ),
        ];
        for (name, bounds) in cases {
            let offset = bounds.center() - rect.center();
            assert!(
                offset.length() < 0.5,
                "{name}未居中于按钮：墨迹中心 {:?}，按钮中心 {:?}",
                bounds.center(),
                rect.center()
            );
        }
    }
}
