//! 盒子文字深浅：用盒子自己的屏幕矩形采样壁纸，判定文字走浅色还是深色。
//!
//! 判定只产出两档（浅色文字 / 深色文字），都直接映射到现有主题调色板，不引入
//! 新配色；带滞回，避免文字颜色在临界壁纸上反复跳变。

use crate::platform::wallpaper::{RegionSample, Snapshot};
use crate::platform::PxRect;
use crate::ui::theme::{self, Palette};

/// 深色文字与浅色文字的分界：壁纸区域的平均相对亮度（线性空间）。
///
/// 0.19 是「近白文字」与「近黑文字」对比度相等的交点附近，正好对应视觉上的
/// 明暗中点；低于它用浅色文字，高于它用深色文字。
pub const CROSSOVER: f32 = 0.19;
/// 最小回差：即使壁纸很均匀也要留出带宽，避免在临界值上抖动。
const MIN_HYSTERESIS: f32 = 0.04;
/// 回差上限：壁纸再花也不能宽到永远不切换。
const MAX_HYSTERESIS: f32 = 0.12;

/// 文字色调：`Light` = 浅色（白）文字，`Dark` = 深色文字。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextTone {
    Light,
    Dark,
}

impl TextTone {
    /// 是否用浅色文字（即背景偏深）。
    pub fn is_light(self) -> bool {
        matches!(self, TextTone::Light)
    }
}

/// 带滞回的深浅判定。
///
/// `prev` 是上一次的判定结果：只有亮度越过「分界 ± 回差带」才切换。
/// 回差随区域亮度离散度放宽——越花的壁纸越不轻易换色。
pub fn decide(sample: &RegionSample, prev: Option<TextTone>) -> TextTone {
    let band = (MIN_HYSTERESIS + sample.spread * 0.5).clamp(MIN_HYSTERESIS, MAX_HYSTERESIS);
    match prev {
        Some(TextTone::Light) if sample.luma > CROSSOVER + band => TextTone::Dark,
        Some(TextTone::Light) => TextTone::Light,
        Some(TextTone::Dark) if sample.luma < CROSSOVER - band => TextTone::Light,
        Some(TextTone::Dark) => TextTone::Dark,
        None if sample.luma >= CROSSOVER => TextTone::Dark,
        None => TextTone::Light,
    }
}

/// 某次判定的完整结果，便于日志中给出依据。
#[derive(Clone, Copy, Debug)]
pub struct Measurement {
    pub tone: TextTone,
    pub sample: RegionSample,
}

/// 采样盒子矩形并按需叠加盒子自身半透明底色，再判定深浅。
///
/// 返回 `None` 表示壁纸在该区域不可用（纯色桌面、图片缺失、适应/居中留白），
/// 调用方应回退到当前主题色。
pub fn measure(
    snapshot: &Snapshot,
    rect: PxRect,
    monitors: &[PxRect],
    fill: [u8; 3],
    alpha: u8,
    prev: Option<TextTone>,
) -> Option<Measurement> {
    let sample = snapshot.sample(rect, monitors)?.blend(fill, alpha);
    Some(Measurement {
        tone: decide(&sample, prev),
        sample,
    })
}

/// 按文字色调取一套盒内调色板。
///
/// 浅色文字配深色表面、深色文字配浅色表面，两者都直接复用现有主题令牌，
/// 所以强调色、圆角、阴影等设计语义保持不变。
pub fn palette(base: &Palette, tone: TextTone) -> Palette {
    let want_dark_surfaces = tone.is_light();
    if want_dark_surfaces == base.dark {
        *base
    } else {
        theme::palette(want_dark_surfaces)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(luma: f32, spread: f32) -> RegionSample {
        RegionSample {
            rgb: [luma, luma, luma],
            luma,
            spread,
        }
    }

    #[test]
    fn first_decision_splits_at_crossover() {
        assert_eq!(decide(&sample(0.10, 0.0), None), TextTone::Light);
        assert_eq!(decide(&sample(0.30, 0.0), None), TextTone::Dark);
        // 恰好在分界上：默认走深色文字（浅底更常见）。
        assert_eq!(decide(&sample(CROSSOVER, 0.0), None), TextTone::Dark);
    }

    #[test]
    fn hysteresis_keeps_previous_inside_band() {
        // 均匀区域：回差 0.04，带宽 [0.15, 0.23]。
        assert_eq!(
            decide(&sample(0.22, 0.0), Some(TextTone::Light)),
            TextTone::Light
        );
        assert_eq!(
            decide(&sample(0.24, 0.0), Some(TextTone::Light)),
            TextTone::Dark
        );
        assert_eq!(
            decide(&sample(0.16, 0.0), Some(TextTone::Dark)),
            TextTone::Dark
        );
        assert_eq!(
            decide(&sample(0.14, 0.0), Some(TextTone::Dark)),
            TextTone::Light
        );
    }

    #[test]
    fn spread_widens_hysteresis_band() {
        // 很花的区域（spread 0.3 → 回差放宽到 0.12）：亮度 0.30 也不切换。
        assert_eq!(
            decide(&sample(0.30, 0.30), Some(TextTone::Light)),
            TextTone::Light
        );
        // 但越过上限仍然切换。
        assert_eq!(
            decide(&sample(0.32, 0.30), Some(TextTone::Light)),
            TextTone::Dark
        );
    }

    #[test]
    fn palette_flips_surfaces_with_tone() {
        let dark = theme::palette(true);
        // 深色底 → 浅色文字：保持深色表面。
        let on_dark = palette(&dark, TextTone::Light);
        assert!(on_dark.dark);
        assert_eq!(on_dark.text, dark.text);
        // 浅色底 → 深色文字：切到浅色表面令牌。
        let on_light = palette(&dark, TextTone::Dark);
        assert!(!on_light.dark);
        assert_eq!(on_light.text, theme::palette(false).text);
    }
}
