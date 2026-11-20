//! 深浅色主题与全局控件风格。

use egui::{Color32, CornerRadius, Stroke};

use crate::config::ThemeMode;
use crate::platform::desktop;

/// 8pt 间距栅格：所有内边距、间距、行高都取它的整数倍，避免各处出现 3/5/7px 的碎值。
pub const SPACE: f32 = 8.0;

/// 圆角三档：小控件 10 / 卡片 14 / 大浮层 18。
pub const RADIUS_SM: u8 = 10;
pub const RADIUS_MD: u8 = 14;
pub const RADIUS_LG: u8 = 18;

/// `n` 个栅格单位（逻辑点）。
pub fn space(n: f32) -> f32 {
    n * SPACE
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    /// 三级表面：窗口底 / 卡片 / 抬升层（hover、输入框、浮层头）。
    pub window_bg: Color32,
    pub card_bg: Color32,
    pub card_hover: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    /// 次要文字（说明、分组标题、占位符）：比 `text` 弱，但在各自底色上仍 ≥ 4.5:1。
    pub text_muted: Color32,
    pub accent: Color32,
    /// 描边：深色下 8% 白，浅色下 8% 黑。
    pub border: Color32,
    pub selection: Color32,
}

pub fn palette(dark: bool) -> Palette {
    if dark {
        // 严格按设计令牌：表面 #1B1D21 / #24272C / #2C3036，描边 #FFFFFF14（≈8%），
        // 强调色 #6EA8FF。
        Palette {
            dark: true,
            window_bg: Color32::from_rgb(0x1B, 0x1D, 0x21),
            card_bg: Color32::from_rgb(0x24, 0x27, 0x2C),
            card_hover: Color32::from_rgb(0x2C, 0x30, 0x36),
            text: Color32::from_rgb(0xE8, 0xEB, 0xF2),
            text_dim: Color32::from_rgb(0x96, 0x9C, 0xAA),
            text_muted: Color32::from_rgb(0xA7, 0xAD, 0xBB),
            accent: Color32::from_rgb(0x6E, 0xA8, 0xFF),
            border: Color32::from_rgba_unmultiplied(0xFF, 0xFF, 0xFF, 0x14),
            selection: Color32::from_rgb(0x34, 0x56, 0x8C),
        }
    } else {
        // 浅色主题不照搬深色令牌：同样的层级关系换成浅灰/白，文字保持深色，
        // 避免出现「深底深字」。
        Palette {
            dark: false,
            window_bg: Color32::from_rgb(0xF4, 0xF6, 0xFA),
            card_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            card_hover: Color32::from_rgb(0xEC, 0xF0, 0xF8),
            text: Color32::from_rgb(30, 34, 42),
            text_dim: Color32::from_rgb(102, 108, 122),
            text_muted: Color32::from_rgb(0x4E, 0x54, 0x62),
            accent: Color32::from_rgb(52, 108, 196),
            border: Color32::from_rgba_unmultiplied(0x00, 0x00, 0x00, 0x16),
            selection: Color32::from_rgb(210, 224, 246),
        }
    }
}

/// 按比例混合两个颜色（`t` 为 0 取 `a`，1 取 `b`）。
pub fn blend(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        f(a.r(), b.r()),
        f(a.g(), b.g()),
        f(a.b(), b.b()),
        f(a.a(), b.a()),
    )
}

/// 卡片双层阴影：4px 紧阴影 + 24px 环境阴影（`epaint::Shadow` 走真实高斯模糊）。
/// `hover_t` 为 0..1 的 hover 过渡进度，阴影随之加深、扩散，形成轻微「抬起」感。
pub fn card_shadows(pal: &Palette, hover_t: f32) -> [egui::epaint::Shadow; 2] {
    let t = hover_t.clamp(0.0, 1.0);
    let (tight_a, ambient_a) = if pal.dark {
        (120.0, 78.0)
    } else {
        (42.0, 30.0)
    };
    let tight = egui::epaint::Shadow {
        offset: [0, 2],
        blur: 4,
        spread: 0,
        color: Color32::from_black_alpha((tight_a * (0.85 + 0.35 * t)) as u8),
    };
    let ambient = egui::epaint::Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha((ambient_a * (0.8 + 0.45 * t)) as u8),
    };
    [tight, ambient]
}

/// 绘制带双层真实模糊阴影的卡片底（不含描边，调用方按交互态自己画）。
pub fn paint_card_body(
    painter: &egui::Painter,
    rect: egui::Rect,
    radius: u8,
    fill: Color32,
    hover_t: f32,
    pal: &Palette,
) {
    let radius = CornerRadius::same(radius);
    for shadow in card_shadows(pal, hover_t) {
        painter.add(shadow.as_shape(rect, radius));
    }
    // hover 时整体提亮 5%，与阴影加深一起构成过渡。
    painter.rect_filled(
        rect,
        radius,
        fill.gamma_multiply(1.0 + 0.05 * hover_t.clamp(0.0, 1.0)),
    );
}

/// 竖直双色渐变（顶点色 Mesh，不依赖纹理）。
pub fn paint_vertical_gradient(
    painter: &egui::Painter,
    rect: egui::Rect,
    top: Color32,
    bottom: Color32,
) {
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), top);
    mesh.colored_vertex(rect.right_top(), top);
    mesh.colored_vertex(rect.left_bottom(), bottom);
    mesh.colored_vertex(rect.right_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(2, 1, 3);
    painter.add(egui::Shape::mesh(mesh));
}

/// 顶部圆角的标题栏渐变：中间条带用 Mesh，左右两端用同色实底圆角矩形补角，
/// 避免 Mesh 的矩形裁剪破坏卡片圆角。
pub fn paint_header_gradient(
    painter: &egui::Painter,
    rect: egui::Rect,
    radius: u8,
    top: Color32,
    bottom: Color32,
) {
    let r = radius as f32;
    let inner = egui::Rect::from_min_max(
        egui::pos2(rect.left() + r, rect.top()),
        egui::pos2(rect.right() - r, rect.bottom()),
    );
    if inner.width() > 0.5 {
        paint_vertical_gradient(&painter.with_clip_rect(inner), inner, top, bottom);
    }
    if r > 0.5 {
        let left =
            egui::Rect::from_min_max(rect.left_top(), egui::pos2(rect.left() + r, rect.bottom()));
        let right = egui::Rect::from_min_max(
            egui::pos2(rect.right() - r, rect.top()),
            rect.right_bottom(),
        );
        painter.rect_filled(
            left,
            CornerRadius {
                nw: radius,
                ne: 0,
                sw: 0,
                se: 0,
            },
            top,
        );
        painter.rect_filled(
            right,
            CornerRadius {
                nw: 0,
                ne: radius,
                sw: 0,
                se: 0,
            },
            top,
        );
    }
}

/// 名称文字阴影强度。名称始终是白字，所以浅色主题（常配浅色壁纸）需要更深的
/// 阴影来保证对比度，不能照搬深色主题的数值。
pub fn label_shadow_alpha(dark: bool, hovered: bool) -> (u8, u8) {
    match (dark, hovered) {
        (true, true) => (150, 70),
        (true, false) => (120, 45),
        (false, true) => (175, 82),
        (false, false) => (150, 62),
    }
}

/// 名称文字与两层阴影的颜色。桌面、启动台、盒子共用一套绘制，只是取色不同。
#[derive(Clone, Copy, Debug)]
pub struct LabelColors {
    pub text: Color32,
    pub near: Color32,
    pub far: Color32,
}

/// 深色底上的名称：白字 + 黑阴影（沿用桌面/启动台既有语义）。
pub fn label_colors(dark: bool, hovered: bool) -> LabelColors {
    let (near, far) = label_shadow_alpha(dark, hovered);
    LabelColors {
        text: Color32::WHITE,
        near: Color32::from_black_alpha(near),
        far: Color32::from_black_alpha(far),
    }
}

/// 浅色底上的名称：深字 + 白阴影。保留同样的「阴影托底」手段，
/// 只是把阴影反相，避免深字叠黑阴影糊成一团。
pub fn label_colors_on_light(hovered: bool) -> LabelColors {
    let (near, far) = if hovered { (200, 120) } else { (180, 100) };
    LabelColors {
        text: palette(false).text,
        near: Color32::from_white_alpha(near),
        far: Color32::from_white_alpha(far),
    }
}

/// 设置页分组卡片：嵌套两个 `Frame::shadow` 得到 4px 紧阴影 + 24px 环境阴影。
pub fn group_card(ui: &mut egui::Ui, pal: &Palette, add: impl FnOnce(&mut egui::Ui)) {
    let radius = CornerRadius::same(RADIUS_MD);
    let [tight, ambient] = card_shadows(pal, 0.0);
    egui::Frame::new()
        .corner_radius(radius)
        .shadow(tight)
        .inner_margin(egui::Margin::ZERO)
        .show(ui, |ui| {
            egui::Frame::new()
                .fill(pal.card_bg)
                .stroke(Stroke::new(1.0, pal.border))
                .corner_radius(radius)
                .shadow(ambient)
                .inner_margin(egui::Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    add(ui);
                });
        });
}

/// 自绘开关：药丸轨道 + 圆点，hover / 按下 / 禁用三态，160ms 属性动画。
/// Tab 可聚焦，空格或回车切换。
pub fn switch(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    pal: &Palette,
    value: &mut bool,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, mut resp) = ui.allocate_exact_size(egui::vec2(38.0, 21.0), sense);
    if enabled {
        let keys = ui.input(|i| i.key_pressed(egui::Key::Space) || i.key_pressed(egui::Key::Enter));
        if resp.clicked() || (resp.has_focus() && keys) {
            *value = !*value;
            resp.mark_changed();
        }
    }
    let t = ui
        .ctx()
        .animate_bool_with_time(ui.scope_id().with(("switch", &id_salt)), *value, 0.16);
    let radius = CornerRadius::same(RADIUS_SM);
    let off = if pal.dark {
        Color32::from_rgb(0x35, 0x39, 0x40)
    } else {
        Color32::from_rgb(0xD6, 0xDB, 0xE4)
    };
    let hovered = enabled && resp.hovered();
    let pressed = enabled && resp.is_pointer_button_down_on();
    let mut track = blend(off, pal.accent, t);
    if !enabled {
        track = track.gamma_multiply(0.55);
    } else if pressed {
        track = track.gamma_multiply(0.9);
    } else if hovered {
        track = track.gamma_multiply(1.1);
    }
    ui.painter().rect_filled(rect, radius, track);
    ui.painter().rect_stroke(
        rect,
        radius,
        Stroke::new(
            1.0,
            if resp.has_focus() && enabled {
                pal.accent
            } else if hovered {
                blend(pal.border, pal.accent, 0.5)
            } else {
                pal.border
            },
        ),
        egui::StrokeKind::Inside,
    );
    let knob = if enabled {
        Color32::WHITE
    } else {
        Color32::from_gray(215)
    };
    let cx = egui::lerp((rect.left() + 10.5)..=(rect.right() - 10.5), t);
    let knob_r = if pressed { 7.2 } else { 7.0 };
    ui.painter()
        .circle_filled(egui::pos2(cx, rect.center().y), knob_r, knob);
    if resp.has_focus() && enabled {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            CornerRadius::same(RADIUS_SM + 1),
            Stroke::new(1.5, pal.accent),
            egui::StrokeKind::Inside,
        );
    }
    if enabled {
        resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    resp
}

fn slider_impl(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash,
    pal: &Palette,
    t: &mut f32,
    enabled: bool,
    key_step: f32,
) -> egui::Response {
    let width = ui.available_width().clamp(120.0, 260.0);
    let sense = if enabled {
        egui::Sense::click_and_drag()
    } else {
        egui::Sense::hover()
    };
    let (rect, mut resp) = ui.allocate_exact_size(egui::vec2(width, 22.0), sense);
    let before = *t;
    if enabled {
        if (resp.dragged() || resp.clicked()) && resp.interact_pointer_pos().is_some() {
            let p = resp.interact_pointer_pos().unwrap_or(rect.center());
            *t = ((p.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
        }
        if resp.has_focus() {
            let d = ui.input(|i| {
                if i.key_pressed(egui::Key::ArrowRight) || i.key_pressed(egui::Key::ArrowUp) {
                    key_step
                } else if i.key_pressed(egui::Key::ArrowLeft) || i.key_pressed(egui::Key::ArrowDown)
                {
                    -key_step
                } else {
                    0.0
                }
            });
            if d != 0.0 {
                *t = (*t + d).clamp(0.0, 1.0);
            }
        }
    }
    if (*t - before).abs() > f32::EPSILON {
        resp.mark_changed();
    }
    let hovered = enabled && resp.hovered();
    let pressed = enabled && resp.is_pointer_button_down_on();
    let track = egui::Rect::from_center_size(rect.center(), egui::vec2(rect.width(), 5.0));
    let track_r = CornerRadius::same(3);
    let bg = if pal.dark {
        Color32::from_rgb(0x35, 0x39, 0x40)
    } else {
        Color32::from_rgb(0xD6, 0xDB, 0xE4)
    };
    ui.painter().rect_filled(track, track_r, bg);
    let filled =
        egui::Rect::from_min_size(track.min, egui::vec2(track.width() * *t, track.height()));
    let accent = if enabled {
        if pressed {
            pal.accent.gamma_multiply(0.9)
        } else if hovered {
            pal.accent.gamma_multiply(1.1)
        } else {
            pal.accent
        }
    } else {
        pal.accent.gamma_multiply(0.45)
    };
    ui.painter().rect_filled(filled, track_r, accent);
    let cx = (track.left() + track.width() * *t).clamp(track.left(), track.right());
    let knob_r = if pressed {
        8.0
    } else if hovered {
        7.5
    } else {
        7.0
    };
    ui.painter().circle_filled(
        egui::pos2(cx, track.center().y),
        knob_r,
        if enabled {
            Color32::WHITE
        } else {
            Color32::from_gray(220)
        },
    );
    ui.painter().circle_stroke(
        egui::pos2(cx, track.center().y),
        knob_r,
        Stroke::new(
            1.0,
            if hovered && enabled {
                pal.accent
            } else {
                pal.border
            },
        ),
    );
    if resp.has_focus() && enabled {
        ui.painter().rect_stroke(
            rect.shrink(1.0),
            CornerRadius::same(RADIUS_SM),
            Stroke::new(1.0, pal.accent),
            egui::StrokeKind::Inside,
        );
    }
    if enabled {
        resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    let _ = id_salt;
    resp
}

/// 自绘浮点滑杆（带 hover/pressed/disabled 三态与键盘调节）。
pub fn slider_f32(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash,
    pal: &Palette,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    enabled: bool,
    key_step: f32,
) -> egui::Response {
    let span = (*range.end() - *range.start()).max(f32::EPSILON);
    let mut t = ((*value - *range.start()) / span).clamp(0.0, 1.0);
    let resp = slider_impl(ui, id_salt, pal, &mut t, enabled, key_step / span);
    if resp.changed() {
        *value = *range.start() + span * t;
    }
    resp
}

/// 自绘整数滑杆。
pub fn slider_u32(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash,
    pal: &Palette,
    value: &mut u32,
    range: std::ops::RangeInclusive<u32>,
    enabled: bool,
) -> egui::Response {
    let start = *range.start() as f32;
    let span = (*range.end() as f32 - start).max(1.0);
    let mut t = ((*value as f32 - start) / span).clamp(0.0, 1.0);
    let resp = slider_impl(ui, id_salt, pal, &mut t, enabled, 1.0 / span);
    if resp.changed() {
        *value = (start + span * t).round() as u32;
    }
    resp
}

pub fn is_dark(theme: ThemeMode) -> bool {
    match theme {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::Auto => desktop::system_is_dark(),
    }
}

pub fn palette_for(theme: ThemeMode) -> Palette {
    palette(is_dark(theme))
}

/// 行内编辑框（盒子标题、图标名称）浮在深色半透明底上：统一白字、白色光标、
/// 深蓝选中底 + 白色描边，保证深浅主题下选中文字都清晰可见。
pub fn apply_inline_edit_visuals(ui: &mut egui::Ui) {
    let v = ui.visuals_mut();
    v.text_cursor.stroke = Stroke::new(2.0, Color32::WHITE);
    v.selection.bg_fill = Color32::from_rgb(38, 92, 176);
    v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
}

/// 弹窗内的文本输入框：光标与选中色跟随主题，深色下白字、浅色下深字都清晰。
pub fn apply_popup_edit_visuals(ui: &mut egui::Ui, pal: &Palette) {
    let v = ui.visuals_mut();
    v.text_cursor.stroke = Stroke::new(2.0, pal.text);
    v.selection.bg_fill = if pal.dark {
        Color32::from_rgb(38, 92, 176)
    } else {
        pal.selection
    };
    v.selection.stroke = Stroke::new(1.0, pal.text);
}

/// 弹窗统一圆角（窗口/浮层）；菜单略小一档，保持层级差异但不割裂。
pub const POPUP_RADIUS: u8 = 12;
pub const MENU_RADIUS: u8 = 10;

/// 统一弹窗底板：深色半透明 / 浅色实底 + 1px 边框 + 柔和投影 + 16px 内边距。
/// 半透明盒子上弹出时也不会与盒底色混在一起（底板始终比盒子更不透明、更亮）。
pub fn popup_frame(pal: &Palette, dark: bool) -> egui::Frame {
    let fill = if dark {
        Color32::from_rgba_unmultiplied(30, 33, 41, 252)
    } else {
        Color32::from_rgb(252, 253, 255)
    };
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(POPUP_RADIUS))
        .inner_margin(egui::Margin::same(16))
        .shadow(egui::epaint::Shadow {
            offset: [0, 10],
            blur: 28,
            spread: 0,
            color: Color32::from_black_alpha(if dark { 150 } else { 60 }),
        })
}

/// 右键/下拉菜单底板：比弹窗更紧凑，投影更轻。
pub fn menu_frame(pal: &Palette, dark: bool) -> egui::Frame {
    let fill = if dark {
        Color32::from_rgba_unmultiplied(28, 31, 38, 250)
    } else {
        Color32::from_rgb(252, 253, 255)
    };
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(MENU_RADIUS))
        .inner_margin(egui::Margin::symmetric(8, 8))
        .shadow(egui::epaint::Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(if dark { 120 } else { 45 }),
        })
}

/// 弹窗标题（15.5 / 强 / 主文字色）。
pub fn popup_title(text: impl Into<String>, pal: &Palette) -> egui::RichText {
    egui::RichText::new(text)
        .size(15.5)
        .strong()
        .color(pal.text)
}

/// 弹窗正文（12.5 / 主文字色，行距由调用方控制）。
pub fn popup_body(text: impl Into<String>, pal: &Palette) -> egui::RichText {
    egui::RichText::new(text).size(12.5).color(pal.text)
}

/// 统一无边框弹窗入口（确认框、配色框等所有浮层都走这里，避免各自复制尺寸参数）。
///
/// `center` 是弹窗的居中点（egui 点）。调用方必须传「目标显示器工作区」的中心，
/// 不能依赖 `anchor(CENTER_CENTER)`：叠加层视口横跨全部显示器工作区的并集，
/// 并集中心在双屏并排时正好落在两屏交界处，弹窗会被拆到两块屏上（一半压在
/// 另一块屏的窗口下面，看起来能点、实际点不到）。
///
/// 根因备注：egui `Window` 的默认高度是 420，而内容底部按钮行用
/// `Layout::right_to_left(Align::Center)` 会把按钮在“可用高度 - 内容高度”里垂直居中。
/// `Resize` 又会把这个被撑高的内容尺寸写回下一帧的可用高度，形成
/// “内容 + 剩余/2”的正反馈，最终弹窗高度接近内容的两倍，按钮上下出现大块空白。
/// 这里把默认高度设为 0，让高度由内容撑开；按钮行再固定 30px 行高（见 [`popup_buttons`]）。
pub fn popup_window(
    id: egui::Id,
    title: &str,
    pal: &Palette,
    dark: bool,
    center: egui::Pos2,
) -> egui::Window<'static> {
    egui::Window::new(title.to_owned())
        .id(id)
        .title_bar(false)
        .frame(popup_frame(pal, dark))
        .pivot(egui::Align2::CENTER_CENTER)
        .fixed_pos(center)
        .default_size(egui::vec2(360.0, 0.0))
        .min_width(320.0)
        .collapsible(false)
        .resizable(false)
}

/// 弹窗底部按钮行：固定 30px 行高 + 右对齐。
///
/// 不要直接用 `ui.with_layout(right_to_left, Align::Center)`：它会占满剩余高度并
/// 把按钮上下摊开。固定行高后按钮紧贴内容底部，上下只保留调用方显式添加的间距。
pub fn popup_buttons<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), 30.0),
        egui::Layout::right_to_left(egui::Align::Center),
        add,
    )
    .inner
}

/// 辅助说明（11.5 / 次文字色）。
pub fn popup_hint(text: impl Into<String>, pal: &Palette) -> egui::RichText {
    egui::RichText::new(text).size(11.5).color(pal.text_dim)
}

pub const DANGER: Color32 = Color32::from_rgb(203, 64, 64);

/// 主按钮：accent 实底、白字；危险操作用警示色实底。
pub fn primary_button(
    ui: &mut egui::Ui,
    text: &str,
    danger: bool,
    pal: &Palette,
) -> egui::Response {
    let fill = if danger { DANGER } else { pal.accent };
    ui.add(
        egui::Button::new(
            egui::RichText::new(text)
                .size(12.5)
                .strong()
                .color(Color32::WHITE),
        )
        .fill(fill)
        .stroke(Stroke::new(1.0, fill.gamma_multiply(0.85)))
        .min_size(egui::vec2(88.0, 30.0)),
    )
}

/// 次按钮：透明底 + 细边框，hover 时用卡片色。
pub fn ghost_button(ui: &mut egui::Ui, text: &str, pal: &Palette) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).size(12.5).color(pal.text))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0, pal.border))
            .min_size(egui::vec2(80.0, 30.0)),
    )
}

/// 菜单里的危险项：默认红字，hover 仍走卡片底色。
pub fn danger_menu_text(text: impl Into<String>) -> egui::RichText {
    egui::RichText::new(text).size(12.5).color(DANGER)
}

/// 应用全局视觉风格（对根视口与设置窗口视口共享的 egui Context 生效）。
pub fn apply(ctx: &egui::Context, dark: bool) {
    let p = palette(dark);
    let mut visuals = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.panel_fill = p.window_bg;
    visuals.window_fill = p.window_bg;
    visuals.extreme_bg_color = if dark {
        Color32::from_rgb(18, 20, 25)
    } else {
        Color32::from_rgb(255, 255, 255)
    };
    visuals.faint_bg_color = p.card_bg;
    visuals.window_corner_radius = CornerRadius::same(RADIUS_MD);
    visuals.menu_corner_radius = CornerRadius::same(RADIUS_SM);
    visuals.window_stroke = Stroke::new(1.0, p.border);
    visuals.widgets.noninteractive.bg_fill = p.card_bg;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    visuals.widgets.inactive.bg_fill = p.card_bg;
    visuals.widgets.inactive.weak_bg_fill = p.card_bg;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);
    visuals.widgets.hovered.bg_fill = p.card_hover;
    visuals.widgets.hovered.weak_bg_fill = p.card_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, p.border);
    visuals.widgets.active.bg_fill = p.selection;
    visuals.widgets.active.weak_bg_fill = p.selection;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(RADIUS_SM);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(RADIUS_SM);
    visuals.widgets.active.corner_radius = CornerRadius::same(RADIUS_SM);
    visuals.widgets.open.corner_radius = CornerRadius::same(RADIUS_SM);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(RADIUS_SM);
    visuals.widgets.inactive.expansion = 0.0;
    visuals.widgets.hovered.expansion = 1.0;
    visuals.widgets.active.expansion = 1.0;
    visuals.selection.bg_fill = p.selection;
    visuals.selection.stroke = Stroke::new(1.0, p.accent);
    visuals.override_text_color = Some(p.text);
    visuals.hyperlink_color = p.accent;
    ctx.set_visuals(visuals);

    ctx.all_styles_mut(|style| {
        style.animation_time = 0.12;
        style.spacing.item_spacing = egui::vec2(SPACE, SPACE);
        style.spacing.button_padding = egui::vec2(10.0, 6.0);
        style.spacing.interact_size.y = 26.0;
        style.spacing.scroll.bar_width = 8.0;
    });
}

/// sRGB 颜色的 WCAG 相对亮度（0..1）。
fn relative_luminance(c: Color32) -> f32 {
    let lin = |v: u8| {
        let s = v as f32 / 255.0;
        if s <= 0.039_28 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
}

/// 两个颜色的 WCAG 对比度（1..21）。方案 P6 要求正文/次要文字 ≥ 4.5:1。
pub fn contrast_ratio(fg: Color32, bg: Color32) -> f32 {
    let (a, b) = (relative_luminance(fg), relative_luminance(bg));
    let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
    (hi + 0.05) / (lo + 0.05)
}

/// P6 自检：深/浅主题里实际用于卡片正文与次要文字的三组组合，打印对比度；
/// 任一组低于 4.5:1 记 warn（便于从日志直接发现主题回归）。
pub fn log_contrast_self_check() {
    for dark in [true, false] {
        let p = palette(dark);
        for (name, fg, bg) in [
            ("正文/卡片底", p.text, p.card_bg),
            ("正文/hover 底", p.text, p.card_hover),
            ("次要/hover 底", p.text_dim, p.card_hover),
        ] {
            let ratio = contrast_ratio(fg, bg);
            if ratio < 4.5 {
                log::warn!(
                    "主题对比度不足：{}（{}）{ratio:.2}:1",
                    if dark { "深色" } else { "浅色" },
                    name
                );
            } else {
                log::info!(
                    "主题对比度：{}（{}）{ratio:.2}:1",
                    if dark { "深色" } else { "浅色" },
                    name
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{contrast_ratio, palette};

    /// P6 验收 ①：深/浅主题下正文与次要文字在其底色上都 ≥ 4.5:1。
    #[test]
    fn contrast_meets_aa_in_both_themes() {
        for dark in [true, false] {
            let p = palette(dark);
            let cases = [
                ("text/card_bg", p.text, p.card_bg),
                ("text/card_hover", p.text, p.card_hover),
                ("text_dim/card_bg", p.text_dim, p.card_bg),
                ("text_dim/card_hover", p.text_dim, p.card_hover),
                ("text_muted/card_bg", p.text_muted, p.card_bg),
            ];
            for (name, fg, bg) in cases {
                let r = contrast_ratio(fg, bg);
                assert!(
                    r >= 4.5,
                    "{}（{}）对比度 {r:.2} < 4.5",
                    if dark { "深色" } else { "浅色" },
                    name
                );
            }
        }
    }
}
