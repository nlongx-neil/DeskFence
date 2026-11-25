//! DeskKeeper 品牌标：纯程序化矢量光栅化，不读取任何位图资源。
//!
//! 视觉沿用 UI 规范 v2 的令牌色：强调色 `#6EA8FF`、警示色 `#C08234`、深色表面 `#1B1D21`。
//! 造型是 2×2 的「盒子」：三个浅色格 + 一个暖色格（暖色格上压一张白色卡片），
//! 表达「把桌面收进盒子里」。
//!
//! 几何定义在 1024×1024 画布上，用圆角矩形 SDF（有符号距离场）判定覆盖，
//! 再按 4× 超采样降采样得到抗锯齿 RGBA。窗口图标、托盘 HICON 与 build.rs
//! 生成 exe 资源 ICO 都调用同一份 `render`，保证三处图标完全一致。

/// 画布边长（几何坐标系）。
const CANVAS: f32 = 1024.0;
/// 超采样上限：小尺寸 4×，≥128px 时 2× 已足够（降采样后仍有抗锯齿）。
const MAX_SS: u32 = 4;

const TILE_TOP: [f32; 3] = [
    0x5A as f32 / 255.0,
    0x82 as f32 / 255.0,
    0xC8 as f32 / 255.0,
];
const TILE_BOTTOM: [f32; 3] = [
    0x1F as f32 / 255.0,
    0x2C as f32 / 255.0,
    0x46 as f32 / 255.0,
];
const CELL_TOP: [f32; 3] = [
    0xF4 as f32 / 255.0,
    0xF8 as f32 / 255.0,
    0xFF as f32 / 255.0,
];
const CELL_BOTTOM: [f32; 3] = [
    0xD2 as f32 / 255.0,
    0xDE as f32 / 255.0,
    0xF2 as f32 / 255.0,
];
const WARM_TOP: [f32; 3] = [
    0xE3 as f32 / 255.0,
    0xB4 as f32 / 255.0,
    0x75 as f32 / 255.0,
];
const WARM_BOTTOM: [f32; 3] = [
    0xC0 as f32 / 255.0,
    0x82 as f32 / 255.0,
    0x34 as f32 / 255.0,
];

/// 渲染 `size × size` 的 RGBA8 图标（自上而下排列）。
pub fn render(size: u32) -> (u32, u32, Vec<u8>) {
    let size = size.max(1);
    let ss = if size >= 128 { 2 } else { MAX_SS };
    let n = size * ss;
    let mut sums = vec![[0.0f32; 4]; (size * size) as usize];
    let step = CANVAS / n as f32;
    for sy in 0..n {
        let y = (sy as f32 + 0.5) * step;
        for sx in 0..n {
            let x = (sx as f32 + 0.5) * step;
            let c = sample(x, y);
            let idx = ((sy / ss) * size + (sx / ss)) as usize;
            // 预乘 alpha 累加，降采样时才对颜色做平均，避免透明边缘发黑。
            sums[idx][0] += c[0] * c[3];
            sums[idx][1] += c[1] * c[3];
            sums[idx][2] += c[2] * c[3];
            sums[idx][3] += c[3];
        }
    }

    let total = (ss * ss) as f32;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for s in sums {
        let alpha = s[3] / total;
        if alpha <= 0.0001 {
            rgba.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        rgba.push(((s[0] / s[3]).clamp(0.0, 1.0) * 255.0).round() as u8);
        rgba.push(((s[1] / s[3]).clamp(0.0, 1.0) * 255.0).round() as u8);
        rgba.push(((s[2] / s[3]).clamp(0.0, 1.0) * 255.0).round() as u8);
        rgba.push((alpha.clamp(0.0, 1.0) * 255.0).round() as u8);
    }
    (size, size, rgba)
}

/// 一个采样点的颜色（未预乘，画布外为全透明）。
fn sample(x: f32, y: f32) -> [f32; 4] {
    // 底板：圆角方形，外缘留 6% 透明边。
    let tile = sd_round_rect(x, y, 512.0, 512.0, 452.0, 452.0, 200.0);
    if tile > 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }

    // 对角渐变 + 顶部柔光 + 底部压暗，形成轻微的立体感。
    let t = ((x + y) * 0.5 / CANVAS).clamp(0.0, 1.0);
    let mut c = lerp3(TILE_TOP, TILE_BOTTOM, t);
    if y < 560.0 {
        let gloss = ((560.0 - y) / 560.0).powf(2.2) * 0.16;
        c = over(c, [1.0, 1.0, 1.0], gloss);
    }
    if y > 512.0 {
        let shade = (y - 512.0) / 512.0 * 0.10;
        c = over(c, [0.0, 0.0, 0.0], shade);
    }
    // 内缘 1px 高光：让圆角边缘在深色任务栏上也有轮廓。
    let inside = -tile;
    if inside < 9.0 {
        c = over(c, [1.0, 1.0, 1.0], (1.0 - inside / 9.0) * 0.12);
    }

    // 2×2 格子：三浅一暖。格子位置固定，间距 80。
    const CELLS: [(f32, f32); 4] = [
        (332.0, 332.0),
        (692.0, 332.0),
        (332.0, 692.0),
        (692.0, 692.0),
    ];
    for (i, (cx, cy)) in CELLS.iter().enumerate() {
        if sd_round_rect(x, y, *cx, *cy, 140.0, 140.0, 62.0) <= 0.0 {
            let t = ((y - (cy - 140.0)) / 280.0).clamp(0.0, 1.0);
            c = if i == 3 {
                lerp3(WARM_TOP, WARM_BOTTOM, t)
            } else {
                lerp3(CELL_TOP, CELL_BOTTOM, t)
            };
        }
    }

    // 暖色格上的白色卡片：呼应「盒子里装着一张便签」。
    if sd_round_rect(x, y, 692.0, 692.0, 66.0, 66.0, 34.0) <= 0.0 {
        c = over(c, [1.0, 1.0, 1.0], 0.95);
    }

    [c[0], c[1], c[2], 1.0]
}

/// 圆角矩形有符号距离：`<= 0` 表示在内部。
fn sd_round_rect(px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hw - r);
    let qy = (py - cy).abs() - (hh - r);
    let ax = qx.max(0.0);
    let ay = qy.max(0.0);
    (ax * ax + ay * ay).sqrt() + qx.max(qy).min(0.0) - r
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn over(dst: [f32; 3], src: [f32; 3], alpha: f32) -> [f32; 3] {
    let a = alpha.clamp(0.0, 1.0);
    [
        dst[0] + (src[0] - dst[0]) * a,
        dst[1] + (src[1] - dst[1]) * a,
        dst[2] + (src[2] - dst[2]) * a,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_has_opaque_center_and_transparent_corners() {
        let (w, h, rgba) = render(32);
        assert_eq!((w, h), (32, 32));
        assert_eq!(rgba.len(), 32 * 32 * 4);
        let center = ((16 * 32) + 16) * 4;
        assert!(rgba[center + 3] > 200, "中心应不透明");
        assert_eq!(rgba[3], 0, "左上角圆角外应透明");
        assert_eq!(rgba[(32 * 32 - 1) * 4 + 3], 0, "右下角圆角外应透明");
    }

    #[test]
    fn swatch_cell_keeps_brand_accent() {
        // 暖色格中心附近应明显偏暖（R > B），证明四宫格语义没有丢。
        let (_, _, rgba) = render(64);
        let x = 36usize;
        let y = 43usize;
        let i = (y * 64 + x) * 4;
        assert!(rgba[i] > rgba[i + 2], "暖色格应保留暖色强调");
    }
}
