//! 空格预览面板的纯几何定位。
//!
//! 优先级：
//! 1. 不与被预览的**图标矩形**相交；
//! 2. 完整落在某一块显示器工作区内，绝不跨屏、不压任务栏；
//! 3. 离图标尽可能近：偏移按图标尺寸比例计算，而不是固定像素；
//! 4. 盒子只作为轻量惩罚项——为了贴近图标，允许压住盒子空白/边缘，
//!    但能避开时优先避开。
//!
//! 候选点由「图标四侧、每块工作区四边、每个盒子四边」的 x/y 组合而成，
//! 边缘空间不足时自然翻到另一侧，不需要单独的翻转分支。

use egui::{Rect, Vec2};

/// 盒子交叠在评分里的权重（逻辑点²）。远小于“距离²”，
/// 因此 10~20px 的贴边盒子交叠不会把面板赶到几百像素外。
const BOX_OVERLAP_WEIGHT: f32 = 0.02;

/// 一次定位结果。
#[derive(Clone, Copy, Debug)]
pub struct Placement {
    pub rect: Rect,
    /// 与所有盒子交叠的总面积（逻辑点²）；0 表示完全避开。
    pub box_overlap: f32,
    /// 与图标矩形之间的最小水平/垂直间距。
    pub gap: (f32, f32),
    /// 0=右侧 1=左侧 2=下方 3=上方 4=斜向。
    pub side: u8,
}

#[derive(Clone, Copy)]
struct Score {
    total: f32,
    overlap: f32,
    side: u8,
}

impl Score {
    fn better_than(&self, other: &Score) -> bool {
        if (self.total - other.total).abs() > 0.5 {
            return self.total < other.total;
        }
        if (self.overlap - other.overlap).abs() > 0.5 {
            return self.overlap < other.overlap;
        }
        self.side < other.side
    }
}

fn side_of(rect: Rect, icon: Rect) -> u8 {
    if rect.left() >= icon.right() - 0.5 {
        0
    } else if rect.right() <= icon.left() + 0.5 {
        1
    } else if rect.top() >= icon.bottom() - 0.5 {
        2
    } else if rect.bottom() <= icon.top() + 0.5 {
        3
    } else {
        4
    }
}

fn overlap_area(a: Rect, b: Rect) -> f32 {
    let w = (a.right().min(b.right()) - a.left().max(b.left())).max(0.0);
    let h = (a.bottom().min(b.bottom()) - a.top().max(b.top())).max(0.0);
    w * h
}

/// 面板与图标矩形之间的水平/垂直间隙（重叠时对应方向为 0）。
fn gaps(rect: Rect, icon: Rect) -> (f32, f32) {
    let dx = (icon.left() - rect.right())
        .max(rect.left() - icon.right())
        .max(0.0);
    let dy = (icon.top() - rect.bottom())
        .max(rect.top() - icon.bottom())
        .max(0.0);
    (dx, dy)
}

fn push_unique(v: &mut Vec<f32>, x: f32) {
    if !v.iter().any(|p| (p - x).abs() < 0.5) {
        v.push(x);
    }
}

/// `works`：每块显示器工作区（逻辑点）及是否允许落位（只有与锚点同 DPI 的屏
/// 才允许，避免面板尺寸按错误缩放绘制）。`boxes`：所有未关闭盒子的逻辑矩形，
/// 作为轻量避让项。
pub fn place_preview(
    icon: Rect,
    size: Vec2,
    gap: f32,
    edge: f32,
    works: &[(Rect, bool)],
    boxes: &[Rect],
) -> Option<Placement> {
    let w = size.x.max(1.0);
    let h = size.y.max(1.0);
    let mut best: Option<(Placement, Score)> = None;

    for (work, allowed) in works.iter() {
        if !*allowed {
            continue;
        }
        if work.width() <= edge * 2.0 || work.height() <= edge * 2.0 {
            continue;
        }
        // 这块屏放不下整块面板：跳过，避免被裁。
        if w > work.width() - edge * 2.0 || h > work.height() - edge * 2.0 {
            continue;
        }

        let mut xs = Vec::with_capacity(24);
        let mut ys = Vec::with_capacity(24);
        push_unique(&mut xs, icon.right() + gap);
        push_unique(&mut xs, icon.left() - gap - w);
        push_unique(&mut xs, icon.left());
        push_unique(&mut xs, icon.center().x - w * 0.5);
        push_unique(&mut ys, icon.top());
        push_unique(&mut ys, icon.bottom() + gap);
        push_unique(&mut ys, icon.top() - gap - h);
        push_unique(&mut ys, icon.center().y - h * 0.5);

        for b in boxes {
            push_unique(&mut xs, b.right() + gap);
            push_unique(&mut xs, b.left() - gap - w);
            push_unique(&mut xs, b.center().x - w * 0.5);
            push_unique(&mut ys, b.bottom() + gap);
            push_unique(&mut ys, b.top() - gap - h);
            push_unique(&mut ys, b.center().y - h * 0.5);
        }
        for (other, _) in works {
            push_unique(&mut xs, other.left() + edge);
            push_unique(&mut xs, other.right() - edge - w);
            push_unique(&mut ys, other.top() + edge);
            push_unique(&mut ys, other.bottom() - edge - h);
        }

        for &x in &xs {
            for &y in &ys {
                let rect = Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h));
                // 必须完整落在本工作区内。
                if rect.left() < work.left() + edge - 0.5
                    || rect.right() > work.right() - edge + 0.5
                    || rect.top() < work.top() + edge - 0.5
                    || rect.bottom() > work.bottom() - edge + 0.5
                {
                    continue;
                }
                // 绝不遮住被预览的图标（留 2px 余量）。
                if rect.intersects(icon.expand(2.0)) {
                    continue;
                }
                let overlap = boxes.iter().map(|b| overlap_area(rect, *b)).sum();
                let (dx, dy) = gaps(rect, icon);
                let total = dx * dx + dy * dy + overlap * BOX_OVERLAP_WEIGHT;
                let score = Score {
                    total,
                    overlap,
                    side: side_of(rect, icon),
                };
                let replace = best
                    .as_ref()
                    .map(|(_, s)| score.better_than(s))
                    .unwrap_or(true);
                if replace {
                    best = Some((
                        Placement {
                            rect,
                            box_overlap: overlap,
                            gap: (dx, dy),
                            side: score.side,
                        },
                        score,
                    ));
                }
            }
        }
    }
    best.map(|(p, _)| p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h))
    }

    fn px() -> Vec2 {
        egui::vec2(560.0, 640.0)
    }

    fn work() -> Vec<(Rect, bool)> {
        vec![(r(0.0, 0.0, 1920.0, 1080.0), true)]
    }

    #[test]
    fn opens_on_right_with_icon_gap() {
        let icon = r(120.0, 110.0, 43.0, 43.0);
        let p = place_preview(icon, px(), 6.0, 8.0, &work(), &[]).unwrap();
        assert!((p.gap.0 - 6.0).abs() < 0.5);
        assert!(!p.rect.intersects(icon));
    }

    #[test]
    fn flips_left_at_right_edge() {
        let icon = r(1800.0, 200.0, 43.0, 43.0);
        let p = place_preview(icon, px(), 6.0, 8.0, &work(), &[]).unwrap();
        assert!(p.rect.right() <= icon.left() + 0.5);
        assert!(p.rect.left() >= 8.0);
        assert!(!p.rect.intersects(icon));
    }

    #[test]
    fn stays_inside_bottom_edge() {
        let icon = r(100.0, 1000.0, 43.0, 43.0);
        let p = place_preview(icon, px(), 6.0, 8.0, &work(), &[]).unwrap();
        assert!(p.rect.top() >= 8.0);
        assert!(p.rect.bottom() <= 1080.0 - 8.0 + 0.5);
        assert!(!p.rect.intersects(icon));
    }

    #[test]
    fn stays_close_even_with_box_obstacle() {
        let icon = r(400.0, 400.0, 43.0, 43.0);
        // 盒子紧贴图标右侧，覆盖了“右侧 6px”的位置。
        let bx = r(icon.right() + 4.0, 300.0, 500.0, 400.0);
        let p = place_preview(icon, px(), 6.0, 8.0, &work(), &[bx]).unwrap();
        let min_gap = p.gap.0.min(p.gap.1);
        assert!(min_gap <= 24.0, "panel pushed too far: {:?}", p.gap);
        assert!(!p.rect.intersects(icon));
    }

    #[test]
    fn never_straddles_monitor_boundary() {
        let works = vec![
            (r(0.0, 0.0, 1920.0, 1080.0), true),
            (r(1920.0, 0.0, 1920.0, 1080.0), true),
        ];
        let icon = r(1800.0, 200.0, 43.0, 43.0);
        let p = place_preview(icon, px(), 6.0, 8.0, &works, &[]).unwrap();
        let inside = works
            .iter()
            .any(|(w, _)| p.rect.left() >= w.left() && p.rect.right() <= w.right());
        assert!(inside, "panel straddles boundary: {:?}", p.rect);
        assert!(!p.rect.intersects(icon));
    }

    #[test]
    fn ignores_disallowed_monitor() {
        let works = vec![
            (r(0.0, 0.0, 1920.0, 1080.0), true),
            (r(1920.0, 0.0, 1920.0, 1080.0), false),
        ];
        let icon = r(1800.0, 200.0, 43.0, 43.0);
        let p = place_preview(icon, px(), 6.0, 8.0, &works, &[]).unwrap();
        assert!(p.rect.right() <= 1920.0);
    }
}
