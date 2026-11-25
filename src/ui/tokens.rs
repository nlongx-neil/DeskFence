//! UI 令牌 v2：间距、圆角、字阶、语义色、阴影与动效。
//!
//! 规范见 `docs/ui-refresh/ui-refresh-spec.md` §4。旧令牌（`theme::SPACE`、
//! `theme::RADIUS_*`）继续保留并引用这里，保证迁移期只有一份数值来源。
//! 新增绘制代码不要再写字面量间距/圆角/字号。

use egui::{Color32, CornerRadius, Id};
use std::sync::atomic::Ordering;

/// 4/8 双栅格：结构间距用 8 的倍数，图标与文字的光学间距用 4。
pub const S1: f32 = 4.0;
pub const S2: f32 = 8.0;
pub const S3: f32 = 12.0;
pub const S4: f32 = 16.0;
pub const S5: f32 = 24.0;
pub const S6: f32 = 32.0;
pub const S7: f32 = 40.0;

/// 圆角四档 + 胶囊。
pub const R_XS: u8 = 4;
pub const R_SM: u8 = 10;
pub const R_MD: u8 = 14;
pub const R_LG: u8 = 18;

/// 胶囊圆角：取高度一半（动态圆角只允许这一种）。
pub fn pill(height: f32) -> CornerRadius {
    CornerRadius::same((height * 0.5).round().clamp(0.0, 255.0) as u8)
}

/// 文字阶梯（字号，逻辑点）。
pub const T_DISPLAY: f32 = 18.0;
pub const T_TITLE: f32 = 15.5;
pub const T_SECTION: f32 = 13.5;
pub const T_BODY: f32 = 12.5;
pub const T_LABEL: f32 = 12.0;
pub const T_HINT: f32 = 11.5;
pub const T_MICRO: f32 = 11.0;
/// 组件内最小字号；低于它只允许装饰性笔画。
pub const T_MIN: f32 = 9.0;

/// 语义色：全应用只保留这四个角色色。
pub const ACCENT: Color32 = Color32::from_rgb(0x6E, 0xA8, 0xFF);
pub const DANGER: Color32 = Color32::from_rgb(0xCB, 0x40, 0x40);
pub const WARNING: Color32 = Color32::from_rgb(0xC0, 0x82, 0x34);
pub const SUCCESS: Color32 = Color32::from_rgb(0x3E, 0x9A, 0x6A);

/// 失效引用等"警告但不阻断"的红色。
pub fn danger_soft() -> Color32 {
    with_alpha(DANGER, 204)
}

pub fn with_alpha(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

/// 叠加一层彩色并保留底色的 alpha（盒子玻璃层专用）。
pub fn tint_over(base: Color32, tint: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let a = f32::from(base.a()) / 255.0;
    if a <= 0.0 {
        return base;
    }
    // `Color32` 内部是预乘 alpha，先还原成直通分量再混色，否则半透明盒子里
    // 叠白会被二次预乘、越叠越暗。
    let un = |v: u8| (f32::from(v) / a).clamp(0.0, 255.0);
    let mix = |x: f32, y: u8| (x + (f32::from(y) - x) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        mix(un(base.r()), tint.r()),
        mix(un(base.g()), tint.g()),
        mix(un(base.b()), tint.b()),
        base.a(),
    )
}

/// 浮层统一底板（弹窗/菜单/Toast/气泡）。
pub fn overlay_bg(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgba_unmultiplied(0x1E, 0x21, 0x29, 250)
    } else {
        Color32::from_rgb(0xFC, 0xFD, 0xFF)
    }
}

/// 状态层：叠加在任意表面上的 hover / pressed / selected。
pub fn hover_layer(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgba_unmultiplied(255, 255, 255, 15)
    } else {
        Color32::from_black_alpha(10)
    }
}

pub fn pressed_layer(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgba_unmultiplied(255, 255, 255, 26)
    } else {
        Color32::from_black_alpha(18)
    }
}

pub fn selected_layer(dark: bool) -> Color32 {
    with_alpha(ACCENT, if dark { 31 } else { 36 })
}

pub fn selected_hover_layer(dark: bool) -> Color32 {
    with_alpha(ACCENT, if dark { 41 } else { 46 })
}

/// 阴影档位：E1 卡片、E2 浮层、E3 确认框/设置窗。
pub fn shadow_e1(dark: bool, hover_t: f32) -> [egui::epaint::Shadow; 2] {
    let t = hover_t.clamp(0.0, 1.0);
    let (tight, ambient) = if dark { (31.0, 20.0) } else { (11.0, 8.0) };
    [
        egui::epaint::Shadow {
            offset: [0, 2],
            blur: 4,
            spread: 0,
            color: Color32::from_black_alpha((tight * (1.0 + 0.2 * t)).round() as u8),
        },
        egui::epaint::Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha((ambient * (1.0 + 0.2 * t)).round() as u8),
        },
    ]
}

pub fn shadow_e2(dark: bool) -> egui::epaint::Shadow {
    egui::epaint::Shadow {
        offset: [0, 10],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 56 } else { 20 }),
    }
}

pub fn shadow_e3(dark: bool) -> egui::epaint::Shadow {
    egui::epaint::Shadow {
        offset: [0, 16],
        blur: 40,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 66 } else { 26 }),
    }
}

/// 动效时长（秒）。
pub const M_FAST: f32 = 0.120;
pub const M_BASE: f32 = 0.160;
pub const M_ENTER: f32 = 0.220;
pub const M_SPRING: f32 = 0.320;

/// `standard`：cubic-bezier(0.2, 0, 0, 1)，用 smoothstep 近似。
pub fn ease_standard(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// `enter`：cubic-bezier(0.16, 1, 0.3, 1)，用三次缓出近似。
pub fn ease_enter(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// 带曲线的布尔过渡；高对比度下时长归零，避免闪烁。
pub fn animate_bool(
    ctx: &egui::Context,
    id: Id,
    value: bool,
    duration: f32,
    easing: fn(f32) -> f32,
) -> f32 {
    let duration = motion_time(duration);
    if duration <= 0.0 {
        return if value { 1.0 } else { 0.0 };
    }
    ctx.animate_bool_with_time_and_easing(id, value, duration, easing)
}

/// 带曲线的数值过渡（`t` 为 0..1 的线性进度，由调用方保持目标值）。
pub fn animate_value(
    ctx: &egui::Context,
    id: Id,
    target: f32,
    duration: f32,
    easing: fn(f32) -> f32,
) -> f32 {
    let duration = motion_time(duration);
    if duration <= 0.0 {
        return target;
    }
    easing(ctx.animate_value_with_time(id, target, duration))
}

/// 高对比度下的系统文字色（`COLOR_WINDOWTEXT`），未开启时为 `None`。
pub fn high_contrast_text() -> Option<Color32> {
    let cached = HC_COLOR.load(Ordering::Relaxed);
    if cached == HC_UNKNOWN {
        let probed = probe_high_contrast();
        set_high_contrast(probed);
        probed
    } else {
        decode(cached)
    }
}

/// 主题切换时由 `apply_theme` 调用：重新查询并写入缓存。
pub fn refresh_high_contrast() -> Option<Color32> {
    let probed = probe_high_contrast();
    set_high_contrast(probed);
    probed
}

/// 主题切换时由 `apply_theme` 推送，避免每帧重复查询系统设置。
pub fn set_high_contrast(text: Option<Color32>) {
    HC_COLOR.store(encode(text), Ordering::Relaxed);
}

fn probe_high_contrast() -> Option<Color32> {
    crate::platform::desktop::high_contrast_border().map(|c| {
        Color32::from_rgb(
            (c & 0xFF) as u8,
            (c >> 8 & 0xFF) as u8,
            (c >> 16 & 0xFF) as u8,
        )
    })
}

const HC_UNKNOWN: u32 = u32::MAX;
static HC_COLOR: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(HC_UNKNOWN);

fn encode(text: Option<Color32>) -> u32 {
    match text {
        None => 0,
        Some(c) => {
            0x0100_0000 | (u32::from(c.r()) << 16) | (u32::from(c.g()) << 8) | u32::from(c.b())
        }
    }
}

fn decode(v: u32) -> Option<Color32> {
    if v == 0 || v == HC_UNKNOWN {
        None
    } else {
        Some(Color32::from_rgb(
            (v >> 16 & 0xFF) as u8,
            (v >> 8 & 0xFF) as u8,
            (v & 0xFF) as u8,
        ))
    }
}

/// 高对比度开启时时长归零。
pub fn motion_time(duration: f32) -> f32 {
    if high_contrast_text().is_some() {
        0.0
    } else {
        duration
    }
}

/// 状态层描边宽度：高对比度下 2px 系统色，普通 2px accent。
pub fn focus_stroke(width: f32, color: Color32) -> egui::Stroke {
    if let Some(system) = high_contrast_text() {
        egui::Stroke::new(width.max(2.0), system)
    } else {
        egui::Stroke::new(width, color)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spacing_is_a_4_point_scale() {
        let scale = [S1, S2, S3, S4, S5, S6, S7];
        for v in scale {
            assert_eq!((v / S1).fract(), 0.0, "{v} 不是 4 的倍数");
        }
        for pair in scale.windows(2) {
            assert!(pair[0] < pair[1], "间距必须递增：{pair:?}");
        }
    }

    #[test]
    fn type_scale_is_descending() {
        let scale = [
            T_DISPLAY, T_TITLE, T_SECTION, T_BODY, T_LABEL, T_HINT, T_MICRO, T_MIN,
        ];
        for pair in scale.windows(2) {
            assert!(pair[0] > pair[1], "字阶必须严格递减：{pair:?}");
        }
        assert!(scale[scale.len() - 1] >= 9.0);
    }

    #[test]
    fn easing_stays_in_unit_range_and_is_monotonic() {
        for f in [ease_standard, ease_enter] {
            let mut prev = f(0.0);
            assert_eq!(prev, 0.0);
            assert_eq!(f(1.0), 1.0);
            for i in 0..=100 {
                let t = i as f32 / 100.0;
                let v = f(t);
                assert!((0.0..=1.0).contains(&v), "越界：{v}");
                assert!(v >= prev - 1e-6, "非单调：{} -> {}", prev, v);
                prev = v;
            }
        }
    }

    #[test]
    fn overlay_and_state_layers_are_translucent() {
        assert!(overlay_bg(true).a() >= 245);
        assert!(hover_layer(true).a() < 40);
        assert!(selected_layer(true).a() < 60);
        assert!(danger_soft().a() < DANGER.a());
    }

    #[test]
    fn high_contrast_codec_roundtrips() {
        assert_eq!(decode(encode(None)), None);
        let c = Color32::from_rgb(1, 2, 3);
        let back = decode(encode(Some(c))).expect("应能还原系统色");
        assert_eq!((back.r(), back.g(), back.b()), (1, 2, 3));
    }

    #[test]
    fn tinting_glass_keeps_alpha_and_brightens() {
        let base = Color32::from_rgba_unmultiplied(40, 60, 90, 120);
        let tinted = tint_over(base, Color32::WHITE, 0.1);
        assert_eq!(tinted.a(), base.a());
        // 还原直通分量后应比原色更亮，且不会被二次预乘变暗。
        let un = |c: Color32| f32::from(c.r()) / (f32::from(c.a()) / 255.0);
        assert!(un(tinted) > un(base) + 10.0);
        assert!(un(tinted) <= 255.0);
    }
}
