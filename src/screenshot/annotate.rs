//! 截图标注的数据模型与软件光栅化。
//!
//! overlay 用 egui 画预览，导出（复制 / 保存 / 贴图）时用本模块把标注真正烘焙进
//! RGBA 像素。文字与序号借助 Windows GDI 生成灰度覆盖蒙版，避免引入字体资源。
//!
//! 所有坐标都是「整张显示器截图」的物理像素；烘焙时通过 `origin` 减去选区偏移。

use super::capture::Capture;

pub const COLOR_RED: [u8; 4] = [231, 76, 60, 255];
pub const COLOR_YELLOW: [u8; 4] = [241, 196, 15, 255];
pub const COLOR_GREEN: [u8; 4] = [46, 204, 113, 255];
pub const COLOR_BLUE: [u8; 4] = [59, 130, 246, 255];
pub const COLOR_DARK: [u8; 4] = [31, 41, 55, 255];
pub const COLOR_WHITE: [u8; 4] = [255, 255, 255, 255];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LineStyle {
    #[default]
    Solid,
    Dashed,
    Dotted,
    DashDot,
}

impl LineStyle {
    pub fn next(self) -> Self {
        match self {
            Self::Solid => Self::Dashed,
            Self::Dashed => Self::Dotted,
            Self::Dotted => Self::DashDot,
            Self::DashDot => Self::Solid,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Solid => "实线",
            Self::Dashed => "虚线",
            Self::Dotted => "点线",
            Self::DashDot => "点划线",
        }
    }
}

/// 箭头端点的刻画方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadStyle {
    Solid,
    /// 尺寸线用的短实心头。
    Dim,
    /// 描边头 + 空心锥形箭身。
    Hollow,
    /// 实心锥形（箭身收尖）。
    Taper,
    None,
}

/// 箭头种类：以参考图为唯一标准（6 种）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ArrowKind {
    /// 实心箭头（单向，圆尾）。
    #[default]
    Solid,
    /// 实心箭头（双向）。
    SolidBoth,
    /// 空心箭头（单向，描边头 + 空心锥形箭身）。
    Hollow,
    /// 锥形箭头（单向，实心箭身收尖）。
    Taper,
    /// 端点横线（工字形，无箭头）。
    BarsBoth,
    /// 尺寸线（两端横线 + 双向实心箭头）。
    BarArrowBoth,
}

impl ArrowKind {
    /// 下拉框顺序，与参考图一致。
    pub const ALL: [ArrowKind; 6] = [
        ArrowKind::Solid,
        ArrowKind::SolidBoth,
        ArrowKind::Hollow,
        ArrowKind::Taper,
        ArrowKind::BarsBoth,
        ArrowKind::BarArrowBoth,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Solid => "实心箭头",
            Self::SolidBoth => "实心双向",
            Self::Hollow => "空心箭头",
            Self::Taper => "锥形箭头",
            Self::BarsBoth => "端点横线",
            Self::BarArrowBoth => "尺寸线",
        }
    }

    /// `(起点箭头, 终点箭头, 端点横线)`。
    pub fn traits(self) -> (bool, bool, bool) {
        match self {
            Self::Solid | Self::Hollow | Self::Taper => (false, true, false),
            Self::SolidBoth => (true, true, false),
            Self::BarsBoth => (false, false, true),
            Self::BarArrowBoth => (true, true, true),
        }
    }

    pub fn head_style(self) -> HeadStyle {
        match self {
            Self::Solid | Self::SolidBoth => HeadStyle::Solid,
            Self::Hollow => HeadStyle::Hollow,
            Self::Taper => HeadStyle::Taper,
            Self::BarsBoth => HeadStyle::None,
            Self::BarArrowBoth => HeadStyle::Dim,
        }
    }

    /// 实心单向箭头在尾部是否加圆帽（参考图 1/3/7 的圆尾）。
    pub fn round_tail(self) -> bool {
        matches!(self, Self::Solid)
    }
}

/// 序号样式（参考 PixPin 的序号样式面板）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum NumberStyle {
    /// 实心圆（数字按底色取反差色）。
    #[default]
    Circle,
    /// 实心圆 + 外圈。
    Ring,
    /// 空心圆（描边，数字取描边色）。
    Hollow,
    /// 纯数字（无底色）。
    Plain,
    /// 实心圆角方形。
    Square,
}

impl NumberStyle {
    /// 下拉框顺序，与参考面板一致。
    pub const ALL: [NumberStyle; 5] = [
        NumberStyle::Circle,
        NumberStyle::Ring,
        NumberStyle::Hollow,
        NumberStyle::Plain,
        NumberStyle::Square,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Circle => "实心圆",
            Self::Ring => "圆+外圈",
            Self::Hollow => "空心圆",
            Self::Plain => "纯数字",
            Self::Square => "圆角方",
        }
    }
}

/// 底色上的数字颜色：浅底用黑字，深底用白字。
pub fn contrast_text(bg: [u8; 4]) -> [u8; 4] {
    let lum = 0.299 * bg[0] as f32 + 0.587 * bg[1] as f32 + 0.114 * bg[2] as f32;
    if lum > 140.0 {
        [0, 0, 0, 255]
    } else {
        [255, 255, 255, 255]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct P(pub f32, pub f32);

/// 一条标注。坐标原点为整张显示器截图左上角。
#[derive(Clone, Debug, PartialEq)]
pub enum Anno {
    Rect {
        a: P,
        b: P,
        width: f32,
        color: [u8; 4],
        line: LineStyle,
        fill: bool,
    },
    Arrow {
        a: P,
        b: P,
        width: f32,
        color: [u8; 4],
        line: LineStyle,
        kind: ArrowKind,
    },
    Pen {
        points: Vec<P>,
        width: f32,
        color: [u8; 4],
        line: LineStyle,
    },
    Text {
        at: P,
        text: String,
        size: f32,
        color: [u8; 4],
        bold: bool,
        italic: bool,
        underline: bool,
        font: String,
    },
    Number {
        at: P,
        n: u32,
        size: f32,
        color: [u8; 4],
        style: NumberStyle,
    },
    Mosaic {
        a: P,
        b: P,
        block: f32,
    },
}

impl Anno {
    /// 包围盒（图像像素）。
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        match self {
            Anno::Rect { a, b, width, .. } | Anno::Arrow { a, b, width, .. } => {
                let pad = width * 0.5 + 2.0;
                (
                    a.0.min(b.0) - pad,
                    a.1.min(b.1) - pad,
                    a.0.max(b.0) + pad,
                    a.1.max(b.1) + pad,
                )
            }
            Anno::Pen { points, width, .. } => {
                let pad = width * 0.5 + 2.0;
                let mut r = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
                for p in points {
                    r.0 = r.0.min(p.0);
                    r.1 = r.1.min(p.1);
                    r.2 = r.2.max(p.0);
                    r.3 = r.3.max(p.1);
                }
                if r.0 > r.2 {
                    return (0.0, 0.0, 0.0, 0.0);
                }
                (r.0 - pad, r.1 - pad, r.2 + pad, r.3 + pad)
            }
            Anno::Text { at, text, size, .. } => {
                let w = text.chars().count() as f32 * size * 0.62 + 4.0;
                (at.0, at.1, at.0 + w, at.1 + size * 1.3)
            }
            Anno::Number { at, size, .. } => {
                let r = size * 0.8;
                (at.0 - r, at.1 - r, at.0 + r, at.1 + r)
            }
            Anno::Mosaic { a, b, .. } => (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)),
        }
    }

    /// 平移一段距离（图像像素），用于再次拖动已画的标注。
    pub fn moved(&self, dx: f32, dy: f32) -> Anno {
        match self {
            Anno::Rect {
                a,
                b,
                width,
                color,
                line,
                fill,
            } => Anno::Rect {
                a: P(a.0 + dx, a.1 + dy),
                b: P(b.0 + dx, b.1 + dy),
                width: *width,
                color: *color,
                line: *line,
                fill: *fill,
            },
            Anno::Arrow {
                a,
                b,
                width,
                color,
                line,
                kind,
            } => Anno::Arrow {
                a: P(a.0 + dx, a.1 + dy),
                b: P(b.0 + dx, b.1 + dy),
                width: *width,
                color: *color,
                line: *line,
                kind: *kind,
            },
            Anno::Pen {
                points,
                width,
                color,
                line,
            } => Anno::Pen {
                points: points.iter().map(|p| P(p.0 + dx, p.1 + dy)).collect(),
                width: *width,
                color: *color,
                line: *line,
            },
            Anno::Text {
                at,
                text,
                size,
                color,
                bold,
                italic,
                underline,
                font,
            } => Anno::Text {
                at: P(at.0 + dx, at.1 + dy),
                text: text.clone(),
                size: *size,
                color: *color,
                bold: *bold,
                italic: *italic,
                underline: *underline,
                font: font.clone(),
            },
            Anno::Number {
                at,
                n,
                size,
                color,
                style,
            } => Anno::Number {
                at: P(at.0 + dx, at.1 + dy),
                n: *n,
                size: *size,
                color: *color,
                style: *style,
            },
            Anno::Mosaic { a, b, block } => Anno::Mosaic {
                a: P(a.0 + dx, a.1 + dy),
                b: P(b.0 + dx, b.1 + dy),
                block: *block,
            },
        }
    }

    /// 点击是否命中该标注（`tol` 为额外容差，图像像素）。
    pub fn hit(&self, p: P, tol: f32) -> bool {
        let (x0, y0, x1, y1) = self.bounds();
        if p.0 < x0 - tol || p.0 > x1 + tol || p.1 < y0 - tol || p.1 > y1 + tol {
            return false;
        }
        match self {
            Anno::Rect {
                a, b, width, fill, ..
            } => {
                let (rx0, ry0) = (a.0.min(b.0), a.1.min(b.1));
                let (rx1, ry1) = (a.0.max(b.0), a.1.max(b.1));
                if *fill {
                    return p.0 >= rx0 - tol
                        && p.0 <= rx1 + tol
                        && p.1 >= ry0 - tol
                        && p.1 <= ry1 + tol;
                }
                let t = tol + width * 0.5;
                (p.0 >= rx0 - t && p.0 <= rx1 + t && p.1 >= ry0 - t && p.1 <= ry1 + t)
                    && !(p.0 > rx0 + t && p.0 < rx1 - t && p.1 > ry0 + t && p.1 < ry1 - t)
            }
            Anno::Arrow { a, b, width, .. } => {
                dist_point_segment(p, *a, *b).0 <= tol + width * 0.5 + 2.0
            }
            Anno::Pen { points, width, .. } => {
                let t = tol + width * 0.5 + 1.0;
                points
                    .windows(2)
                    .any(|w| dist_point_segment(p, w[0], w[1]).0 <= t)
                    || (points.len() == 1 && dist_point_segment(p, points[0], points[0]).0 <= t)
            }
            Anno::Text { .. } => true,
            Anno::Number { at, size, .. } => {
                let d = ((p.0 - at.0).powi(2) + (p.1 - at.1).powi(2)).sqrt();
                d <= size * 0.9 + tol
            }
            Anno::Mosaic { a, b, .. } => {
                p.0 >= a.0.min(b.0) - tol
                    && p.0 <= a.0.max(b.0) + tol
                    && p.1 >= a.1.min(b.1) - tol
                    && p.1 <= a.1.max(b.1) + tol
            }
        }
    }
}

/// 把标注烘焙到已裁剪好的选区图像上。`origin` 为选区在整屏中的左上角像素。
pub fn rasterize(base: &Capture, annos: &[Anno], origin: (u32, u32)) -> Capture {
    let mut out = base.clone();
    let (ox, oy) = (origin.0 as f32, origin.1 as f32);
    for anno in annos {
        match anno {
            Anno::Rect {
                a,
                b,
                width,
                color,
                line,
                fill,
            } => {
                let a = P(a.0 - ox, a.1 - oy);
                let b = P(b.0 - ox, b.1 - oy);
                let x0 = a.0.min(b.0);
                let y0 = a.1.min(b.1);
                let x1 = a.0.max(b.0);
                let y1 = a.1.max(b.1);
                if *fill {
                    let mut tint = *color;
                    tint[3] = 90;
                    fill_rect(&mut out, P(x0, y0), P(x1, y1), tint);
                }
                draw_segment(&mut out, P(x0, y0), P(x1, y0), *width, *color, *line);
                draw_segment(&mut out, P(x1, y0), P(x1, y1), *width, *color, *line);
                draw_segment(&mut out, P(x1, y1), P(x0, y1), *width, *color, *line);
                draw_segment(&mut out, P(x0, y1), P(x0, y0), *width, *color, *line);
            }
            Anno::Arrow {
                a,
                b,
                width,
                color,
                line,
                kind,
            } => {
                let a = P(a.0 - ox, a.1 - oy);
                let b = P(b.0 - ox, b.1 - oy);
                draw_arrow(&mut out, a, b, *width, *color, *line, *kind);
            }
            Anno::Pen {
                points,
                width,
                color,
                line,
            } => {
                for w in points.windows(2) {
                    draw_segment(
                        &mut out,
                        P(w[0].0 - ox, w[0].1 - oy),
                        P(w[1].0 - ox, w[1].1 - oy),
                        *width,
                        *color,
                        *line,
                    );
                }
                if let Some(p) = points.first() {
                    draw_disc(&mut out, P(p.0 - ox, p.1 - oy), *width * 0.5, *color);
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
                font,
            } => {
                draw_text(
                    &mut out,
                    text,
                    P(at.0 - ox, at.1 - oy),
                    *size,
                    *color,
                    *bold,
                    *italic,
                    *underline,
                    font,
                );
            }
            Anno::Number {
                at,
                n,
                size,
                color,
                style,
            } => {
                let c = P(at.0 - ox, at.1 - oy);
                let label = n.to_string();
                let font_px = (size * 1.1).round().max(10.0) as i32;
                match style {
                    NumberStyle::Circle => {
                        draw_disc(&mut out, c, size * 0.8, *color);
                        draw_number_text(&mut out, &label, c, font_px, contrast_text(*color));
                    }
                    NumberStyle::Ring => {
                        draw_disc(&mut out, c, size * 0.62, *color);
                        draw_ring(&mut out, c, size * 0.95, size * 0.16, *color);
                        draw_number_text(&mut out, &label, c, font_px, contrast_text(*color));
                    }
                    NumberStyle::Hollow => {
                        draw_ring(&mut out, c, size * 0.8, size * 0.14, *color);
                        draw_number_text(&mut out, &label, c, font_px, *color);
                    }
                    NumberStyle::Square => {
                        fill_round_rect(&mut out, c, size * 0.8, size * 0.8, size * 0.22, *color);
                        draw_number_text(&mut out, &label, c, font_px, contrast_text(*color));
                    }
                    NumberStyle::Plain => {
                        draw_text(
                            &mut out,
                            &label,
                            c,
                            *size,
                            *color,
                            true,
                            false,
                            false,
                            "Microsoft YaHei",
                        );
                    }
                }
            }
            Anno::Mosaic { a, b, block } => {
                let a = P(a.0 - ox, a.1 - oy);
                let b = P(b.0 - ox, b.1 - oy);
                pixelate(&mut out, a, b, *block);
            }
        }
    }
    out
}

fn blend(buf: &mut [u8], w: i32, h: i32, x: i32, y: i32, color: [u8; 4], alpha: f32) {
    if x < 0 || y < 0 || x >= w || y >= h || alpha <= 0.0 {
        return;
    }
    let idx = ((y * w + x) * 4) as usize;
    if idx + 3 >= buf.len() {
        return;
    }
    let a = alpha.clamp(0.0, 1.0) * (color[3] as f32 / 255.0);
    for i in 0..3 {
        let dst = buf[idx + i] as f32;
        buf[idx + i] = (dst * (1.0 - a) + color[i] as f32 * a).round() as u8;
    }
    let da = buf[idx + 3] as f32 / 255.0;
    buf[idx + 3] = ((da + a * (1.0 - da)) * 255.0).round().clamp(0.0, 255.0) as u8;
}

fn fill_rect(base: &mut Capture, a: P, b: P, color: [u8; 4]) {
    let (w, h) = (base.width as i32, base.height as i32);
    let x0 = a.0.floor() as i32;
    let y0 = a.1.floor() as i32;
    let x1 = b.0.ceil() as i32;
    let y1 = b.1.ceil() as i32;
    for y in y0..=y1 {
        for x in x0..=x1 {
            blend(&mut base.rgba, w, h, x, y, color, color[3] as f32 / 255.0);
        }
    }
}

fn dist_point_segment(p: P, a: P, b: P) -> (f32, f32) {
    let (px, py) = (p.0, p.1);
    let (ax, ay) = (a.0, a.1);
    let (bx, by) = (b.0, b.1);
    let dx = bx - ax;
    let dy = by - ay;
    let len2 = dx * dx + dy * dy;
    if len2 <= f32::EPSILON {
        return (((px - ax).powi(2) + (py - ay).powi(2)).sqrt(), 0.0);
    }
    let t = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
    let cx = ax + t * dx;
    let cy = ay + t * dy;
    (
        ((px - cx).powi(2) + (py - cy).powi(2)).sqrt(),
        t * len2.sqrt(),
    )
}

fn pattern_allows(t: f32, style: LineStyle, width: f32) -> bool {
    match style {
        LineStyle::Solid => true,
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
    }
}

fn draw_segment(base: &mut Capture, a: P, b: P, width: f32, color: [u8; 4], style: LineStyle) {
    let r = (width * 0.5).max(1.0);
    let x0 = (a.0.min(b.0) - r).floor() as i32;
    let y0 = (a.1.min(b.1) - r).floor() as i32;
    let x1 = (a.0.max(b.0) + r).ceil() as i32;
    let y1 = (a.1.max(b.1) + r).ceil() as i32;
    let (bw, bh) = (base.width as i32, base.height as i32);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let (d, t) = dist_point_segment(P((x as f32) + 0.5, (y as f32) + 0.5), a, b);
            if !pattern_allows(t, style, width) {
                continue;
            }
            let coverage = (r + 0.5 - d).clamp(0.0, 1.0);
            blend(&mut base.rgba, bw, bh, x, y, color, coverage);
        }
    }
}

fn draw_disc(base: &mut Capture, c: P, radius: f32, color: [u8; 4]) {
    let r = radius.max(1.0);
    let (bw, bh) = (base.width as i32, base.height as i32);
    for y in ((c.1 - r).floor() as i32)..=((c.1 + r).ceil() as i32) {
        for x in ((c.0 - r).floor() as i32)..=((c.0 + r).ceil() as i32) {
            let dx = (x as f32) + 0.5 - c.0;
            let dy = (y as f32) + 0.5 - c.1;
            let d = (dx * dx + dy * dy).sqrt();
            let coverage = (r + 0.5 - d).clamp(0.0, 1.0);
            blend(&mut base.rgba, bw, bh, x, y, color, coverage);
        }
    }
}

/// 圆环（序号「空心圆 / 圆+外圈」）。
fn draw_ring(base: &mut Capture, c: P, radius: f32, thickness: f32, color: [u8; 4]) {
    let r = radius.max(1.0);
    let half = (thickness * 0.5).max(0.5);
    let outer = r + half;
    let inner = (r - half).max(0.0);
    let (bw, bh) = (base.width as i32, base.height as i32);
    for y in ((c.1 - outer).floor() as i32)..=((c.1 + outer).ceil() as i32) {
        for x in ((c.0 - outer).floor() as i32)..=((c.0 + outer).ceil() as i32) {
            let dx = (x as f32) + 0.5 - c.0;
            let dy = (y as f32) + 0.5 - c.1;
            let d = (dx * dx + dy * dy).sqrt();
            let coverage = (outer + 0.5 - d).clamp(0.0, 1.0) * (d - inner + 0.5).clamp(0.0, 1.0);
            blend(&mut base.rgba, bw, bh, x, y, color, coverage);
        }
    }
}

/// 圆角矩形（序号「圆角方」）。
fn fill_round_rect(base: &mut Capture, c: P, hw: f32, hh: f32, radius: f32, color: [u8; 4]) {
    let r = radius.clamp(0.0, hw.min(hh));
    let (bw, bh) = (base.width as i32, base.height as i32);
    for y in ((c.1 - hh).floor() as i32)..=((c.1 + hh).ceil() as i32) {
        for x in ((c.0 - hw).floor() as i32)..=((c.0 + hw).ceil() as i32) {
            let dx = ((x as f32) + 0.5 - c.0).abs() - (hw - r);
            let dy = ((y as f32) + 0.5 - c.1).abs() - (hh - r);
            let d = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() + dx.max(dy).min(0.0) - r;
            let coverage = (0.5 - d).clamp(0.0, 1.0);
            blend(&mut base.rgba, bw, bh, x, y, color, coverage);
        }
    }
}

/// 序号数字：以 `c` 为中心居中绘制。
fn draw_number_text(base: &mut Capture, text: &str, c: P, px: i32, color: [u8; 4]) {
    let (w, h, mask) =
        text_mask(text, px, true, false, false, "Microsoft YaHei").unwrap_or((0, 0, Vec::new()));
    if w > 0 {
        let x = c.0 - w as f32 * 0.5;
        let y = c.1 - h as f32 * 0.5;
        composite_mask(base, x, y, w, h, &mask, color);
    }
}

/// 箭头各部分的几何；箭身方向为 `tail → tip`。
#[derive(Clone, Copy, Debug)]
pub struct ArrowGeom {
    pub tip: P,
    /// 头部后缘两翼（最宽处，也是两翼的尖端）。
    pub left: P,
    pub right: P,
    /// 后缘缺口中心：位于两翼连线之前，使两翼呈后掠状。
    pub notch: P,
    /// 箭身根部（位于头部后缘，锥形/空心箭身从这里起）。
    pub inner_l: P,
    pub inner_r: P,
    pub tail: P,
}

/// 计算箭头几何。比例取自参考图逐像素测量：
/// 头长 = 2.9×线宽（宽头 3.0、空心 3.2、尺寸线 1.9），
/// 头宽/头长 = 0.535（宽头 0.685、空心 0.50、尺寸线 0.735），
/// 箭身根部宽度按样式取 1.2/1.34×线宽。
pub fn arrow_geom(tail: P, tip: P, width: f32, style: HeadStyle) -> Option<ArrowGeom> {
    let (dx, dy) = (tip.0 - tail.0, tip.1 - tail.1);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1.0 {
        return None;
    }
    let (ux, uy) = (dx / len, dy / len);
    let (len_mult, ratio, body_half, notch_frac) = match style {
        HeadStyle::Dim => (1.9, 0.735, 0.60, 0.84),
        HeadStyle::Hollow => (3.2, 0.50, 0.67, 0.80),
        HeadStyle::Taper => (2.9, 0.535, 0.67, 0.88),
        HeadStyle::Solid | HeadStyle::None => (2.9, 0.535, 0.60, 0.82),
    };
    let head = (width * len_mult).min(len * 0.85);
    let half = head * ratio;
    let bw = width * body_half;
    let nx = -uy;
    let ny = ux;
    let bc = P(tip.0 - ux * head, tip.1 - uy * head);
    let nd = head * notch_frac;
    let notch = P(tip.0 - ux * nd, tip.1 - uy * nd);
    Some(ArrowGeom {
        tip,
        left: P(bc.0 + nx * half, bc.1 + ny * half),
        right: P(bc.0 - nx * half, bc.1 - ny * half),
        notch,
        inner_l: P(bc.0 + nx * bw, bc.1 + ny * bw),
        inner_r: P(bc.0 - nx * bw, bc.1 - ny * bw),
        tail,
    })
}

/// 头长（尖端到后缘）：箭身要收进头内部，避免圆帽越过头尖。
pub fn head_extent(width: f32, style: HeadStyle) -> f32 {
    let m = match style {
        HeadStyle::Dim => 1.9,
        HeadStyle::Hollow => 3.2,
        HeadStyle::Taper | HeadStyle::Solid | HeadStyle::None => 2.9,
    };
    width * m
}

/// 端点横线：返回垂直于箭身、以 `tip` 为中心的两个端点（半长 2.5×线宽）。
pub fn bar_geometry(from: P, tip: P, width: f32) -> Option<(P, P)> {
    let (dx, dy) = (tip.0 - from.0, tip.1 - from.1);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1.0 {
        return None;
    }
    let (ux, uy) = (dx / len, dy / len);
    let half = (width * 2.5).max(5.0);
    Some((
        P(tip.0 - uy * half, tip.1 + ux * half),
        P(tip.0 + uy * half, tip.1 - ux * half),
    ))
}

fn draw_arrow(
    base: &mut Capture,
    a: P,
    b: P,
    width: f32,
    color: [u8; 4],
    line: LineStyle,
    kind: ArrowKind,
) {
    let (start, end, bars) = kind.traits();
    let style = kind.head_style();
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = (dx * dx + dy * dy).sqrt().max(1.0);
    let (ux, uy) = (dx / len, dy / len);
    // 带横条的箭头：箭尖从横条内缘再留一点空隙（参考图 9）。
    let inset = if bars && (start || end) {
        width * 0.76
    } else {
        0.0
    };
    let ta = P(a.0 + ux * inset, a.1 + uy * inset);
    let tb = P(b.0 - ux * inset, b.1 - uy * inset);
    // 锥形/空心箭头的箭身由箭头轮廓自身构成，不再单画中轴线。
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
        draw_segment(
            base,
            P(ta.0 + ux * sa, ta.1 + uy * sa),
            P(tb.0 - ux * sb, tb.1 - uy * sb),
            width,
            color,
            line,
        );
        // 参考图 1/3/7 的尾部是圆帽。
        if kind.round_tail() {
            draw_disc(base, a, width * 0.5, color);
        }
    }
    if bars {
        // 端点横线为方角矩形：长 5×线宽、厚约 1.1×线宽。
        for (p, q) in [(a, b), (b, a)] {
            draw_bar(base, p, q, width, color);
        }
    }
    if end {
        draw_head(base, a, tb, width, color, style);
    }
    if start {
        draw_head(base, b, ta, width, color, style);
    }
}

/// 端点横线：垂直于箭身、以 `tip` 为中心的方角矩形。
fn draw_bar(base: &mut Capture, from: P, tip: P, width: f32, color: [u8; 4]) {
    let Some((l, r)) = bar_geometry(from, tip, width) else {
        return;
    };
    let (dx, dy) = (tip.0 - from.0, tip.1 - from.1);
    let len = (dx * dx + dy * dy).sqrt().max(1.0);
    let (ux, uy) = (dx / len, dy / len);
    let h = width * 0.56;
    let q0 = P(l.0 + ux * h, l.1 + uy * h);
    let q1 = P(r.0 + ux * h, r.1 + uy * h);
    let q2 = P(r.0 - ux * h, r.1 - uy * h);
    let q3 = P(l.0 - ux * h, l.1 - uy * h);
    fill_polygon(base, &[q0, q1, q2, q3], color);
}

/// 在 `tip` 处画箭头；`from` 为箭身方向。
fn draw_head(base: &mut Capture, from: P, tip: P, width: f32, color: [u8; 4], style: HeadStyle) {
    if style == HeadStyle::None {
        return;
    }
    let Some(g) = arrow_geom(from, tip, width, style) else {
        return;
    };
    match style {
        HeadStyle::Solid | HeadStyle::Dim => {
            // 后掠双翼：tip → right → notch → left 的凹四边形，单次填充无接缝。
            fill_polygon(base, &[g.tip, g.right, g.notch, g.left], color);
        }
        HeadStyle::Taper => {
            // 头部双翼 + 收尖箭身合成单个多边形，避免接缝。
            fill_polygon(
                base,
                &[g.tip, g.left, g.inner_l, g.tail, g.inner_r, g.right],
                color,
            );
        }
        HeadStyle::Hollow => {
            // 描边头 + 空心锥形箭身：整支箭头轮廓为闭合折线（含头部后缘到箭身的连接段）。
            let w = (width * 0.42).max(1.0);
            for seg in [
                (g.tip, g.left),
                (g.left, g.inner_l),
                (g.inner_l, g.tail),
                (g.inner_r, g.tail),
                (g.inner_r, g.right),
                (g.right, g.tip),
            ] {
                draw_segment(base, seg.0, seg.1, w, color, LineStyle::Solid);
            }
        }
        HeadStyle::None => {}
    }
}

/// 填充任意简单多边形（可凹），按到多边形边界的有符号距离做抗锯齿。
/// 与「拆成多个三角形分别填充」不同，内部不产生接缝。
fn fill_polygon(base: &mut Capture, pts: &[P], color: [u8; 4]) {
    let n = pts.len();
    if n < 3 {
        return;
    }
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for p in pts {
        min_x = min_x.min(p.0);
        max_x = max_x.max(p.0);
        min_y = min_y.min(p.1);
        max_y = max_y.max(p.1);
    }
    let (min_x, max_x) = (min_x.floor() as i32, max_x.ceil() as i32);
    let (min_y, max_y) = (min_y.floor() as i32, max_y.ceil() as i32);
    let (bw, bh) = (base.width as i32, base.height as i32);
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let q = P(x as f32 + 0.5, y as f32 + 0.5);
            // 射线法判内外 + 到最近边的距离。
            let mut inside = false;
            let mut d = f32::INFINITY;
            for i in 0..n {
                let a = pts[i];
                let b = pts[(i + 1) % n];
                if (a.1 > q.1) != (b.1 > q.1) {
                    let t = (q.1 - a.1) / (b.1 - a.1);
                    if q.0 < a.0 + t * (b.0 - a.0) {
                        inside = !inside;
                    }
                }
                d = d.min(dist_point_segment(q, a, b).0);
            }
            let coverage = if inside {
                (d + 0.5).clamp(0.0, 1.0)
            } else {
                (0.5 - d).clamp(0.0, 1.0)
            };
            if coverage > 0.0 {
                blend(&mut base.rgba, bw, bh, x, y, color, coverage);
            }
        }
    }
}

/// 对矩形区域做块状马赛克（就地平均）。
fn pixelate(base: &mut Capture, a: P, b: P, block: f32) {
    let w = base.width as i32;
    let h = base.height as i32;
    let x0 = a.0.min(b.0).floor().max(0.0) as i32;
    let y0 = a.1.min(b.1).floor().max(0.0) as i32;
    let x1 = a.0.max(b.0).ceil().min(w as f32) as i32;
    let y1 = a.1.max(b.1).ceil().min(h as f32) as i32;
    let step = block.round().max(2.0) as i32;
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let mut by = y0;
    while by < y1 {
        let mut bx = x0;
        while bx < x1 {
            let ex = (bx + step).min(x1);
            let ey = (by + step).min(y1);
            let mut sum = [0u32; 4];
            let mut count = 0u32;
            for y in by..ey {
                for x in bx..ex {
                    let idx = ((y * w + x) * 4) as usize;
                    for (i, slot) in sum.iter_mut().enumerate() {
                        *slot += base.rgba[idx + i] as u32;
                    }
                    count += 1;
                }
            }
            let denom = count.max(1);
            let avg = [
                (sum[0] / denom) as u8,
                (sum[1] / denom) as u8,
                (sum[2] / denom) as u8,
                (sum[3] / denom) as u8,
            ];
            for y in by..ey {
                for x in bx..ex {
                    let idx = ((y * w + x) * 4) as usize;
                    base.rgba[idx..idx + 4].copy_from_slice(&avg);
                }
            }
            bx += step;
        }
        by += step;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    base: &mut Capture,
    text: &str,
    at: P,
    px_size: f32,
    color: [u8; 4],
    bold: bool,
    italic: bool,
    underline: bool,
    font: &str,
) {
    if text.is_empty() || px_size < 4.0 {
        return;
    }
    let Ok((w, h, mask)) = text_mask(text, px_size.round() as i32, bold, italic, underline, font)
    else {
        return;
    };
    composite_mask(base, at.0, at.1, w, h, &mask, color);
}

fn composite_mask(base: &mut Capture, x: f32, y: f32, w: i32, h: i32, mask: &[u8], color: [u8; 4]) {
    let (bw, bh) = (base.width as i32, base.height as i32);
    let ox = x.round() as i32;
    let oy = y.round() as i32;
    for row in 0..h {
        for col in 0..w {
            let m = mask[(row * w + col) as usize] as f32 / 255.0;
            blend(&mut base.rgba, bw, bh, ox + col, oy + row, color, m);
        }
    }
}

/// 用 GDI 把文字画到黑白位图，返回灰度覆盖蒙版（白=不透明）。
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn text_mask(
    text: &str,
    px_size: i32,
    bold: bool,
    italic: bool,
    underline: bool,
    font: &str,
) -> Result<(i32, i32, Vec<u8>), ()> {
    use windows::core::w;
    use windows::Win32::Foundation::{COLORREF, RECT};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC,
        DeleteObject, FillRect, GetTextExtentPoint32W, SelectObject, SetBkMode, SetTextColor,
        TextOutW, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS,
        DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, HGDIOBJ, OUT_DEFAULT_PRECIS, TRANSPARENT,
    };

    let utf16: Vec<u16> = text.encode_utf16().collect();
    if utf16.is_empty() {
        return Err(());
    }
    let face = match font {
        "SimSun" => w!("SimSun"),
        "SimHei" => w!("SimHei"),
        "Arial" => w!("Arial"),
        _ => w!("Microsoft YaHei"),
    };
    // SAFETY: 所有 GDI 句柄在下方成对释放；创建失败分支逐一清理。
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return Err(());
        }
        let font = CreateFontW(
            -px_size.max(8),
            0,
            0,
            0,
            if bold { 700 } else { 400 },
            italic as u32,
            underline as u32,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            DEFAULT_PITCH.0 as u32,
            face,
        );
        if font.is_invalid() {
            let _ = DeleteDC(dc);
            return Err(());
        }
        let old_font = SelectObject(dc, HGDIOBJ(font.0));
        let mut size = windows::Win32::Foundation::SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &utf16, &mut size);
        let w = size.cx.max(1) + 4;
        let h = size.cy.max(1) + 6;
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            SelectObject(dc, old_font);
            let _ = DeleteObject(HGDIOBJ(font.0));
            let _ = DeleteDC(dc);
            return Err(());
        };
        let old_bmp = SelectObject(dc, HGDIOBJ(bmp.0));
        let brush = CreateSolidBrush(COLORREF(0));
        let rc = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        FillRect(dc, &rc, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        let _ = TextOutW(dc, 2, 2, &utf16);
        let raw = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
        let mut mask = vec![0u8; (w * h) as usize];
        for (i, px) in raw.as_chunks::<4>().0.iter().enumerate() {
            mask[i] = px[0].max(px[1]).max(px[2]);
        }
        SelectObject(dc, old_bmp);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        SelectObject(dc, old_font);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = DeleteDC(dc);
        Ok((w, h, mask))
    }
}

#[cfg(not(windows))]
#[allow(clippy::too_many_arguments)]
fn text_mask(
    _text: &str,
    _px_size: i32,
    _bold: bool,
    _italic: bool,
    _underline: bool,
    _font: &str,
) -> Result<(i32, i32, Vec<u8>), ()> {
    Err(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn white(w: u32, h: u32) -> Capture {
        Capture {
            width: w,
            height: h,
            rgba: vec![255; (w * h * 4) as usize],
        }
    }

    fn rect_anno() -> Anno {
        Anno::Rect {
            a: P(2.0, 2.0),
            b: P(17.0, 17.0),
            width: 2.0,
            color: COLOR_RED,
            line: LineStyle::Solid,
            fill: false,
        }
    }

    #[test]
    fn rect_outline_marks_border_only() {
        let cap = rasterize(&white(20, 20), &[rect_anno()], (0, 0));
        let at = |x: u32, y: u32| cap.rgba[((y * 20 + x) * 4 + 1) as usize];
        assert!(at(2, 2) < 200, "边框像素应被涂色");
        assert_eq!(at(9, 9), 255, "内部不应被涂色");
    }

    #[test]
    fn mosaic_uniformizes_region() {
        let mut cap = white(16, 16);
        for y in 0..16 {
            for x in 0..8 {
                let i = ((y * 16 + x) * 4) as usize;
                cap.rgba[i] = 0;
            }
        }
        let annos = vec![Anno::Mosaic {
            a: P(0.0, 0.0),
            b: P(16.0, 16.0),
            block: 16.0,
        }];
        let out = rasterize(&cap, &annos, (0, 0));
        let first = &out.rgba[0..4];
        for px in out.rgba.as_chunks::<4>().0 {
            assert_eq!(px, first, "整块应被平均成同一颜色");
        }
    }

    #[test]
    fn offset_maps_annotation_into_cropped_image() {
        let annos = vec![Anno::Mosaic {
            a: P(20.0, 20.0),
            b: P(30.0, 30.0),
            block: 4.0,
        }];
        let out = rasterize(&white(10, 10), &annos, (20, 20));
        assert_eq!((out.width, out.height), (10, 10));
    }

    #[test]
    fn arrow_text_and_number_change_pixels() {
        let cap = white(220, 90);
        let annos = vec![
            Anno::Arrow {
                a: P(10.0, 80.0),
                b: P(200.0, 80.0),
                width: 3.0,
                color: COLOR_RED,
                line: LineStyle::Solid,
                kind: ArrowKind::SolidBoth,
            },
            Anno::Text {
                at: P(20.0, 10.0),
                text: "标注 A1".to_string(),
                size: 24.0,
                color: COLOR_BLUE,
                bold: true,
                italic: false,
                underline: true,
                font: "Microsoft YaHei".to_string(),
            },
            Anno::Number {
                at: P(185.0, 40.0),
                n: 2,
                size: 24.0,
                color: COLOR_GREEN,
                style: NumberStyle::Circle,
            },
        ];
        let out = rasterize(&cap, &annos, (0, 0));
        let changed = |x0: u32, y0: u32, x1: u32, y1: u32| {
            let mut n = 0;
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = ((y * 220 + x) * 4) as usize;
                    if out.rgba[i] != 255 || out.rgba[i + 1] != 255 || out.rgba[i + 2] != 255 {
                        n += 1;
                    }
                }
            }
            n
        };
        assert!(changed(5, 74, 210, 87) > 50, "箭头应被绘制");
        assert!(changed(15, 5, 150, 42) > 20, "文字应被绘制");
        assert!(changed(163, 18, 210, 62) > 50, "序号圆点应被绘制");
    }

    #[test]
    fn dashed_line_leaves_gaps() {
        let annos = vec![Anno::Arrow {
            a: P(5.0, 20.0),
            b: P(195.0, 20.0),
            width: 2.0,
            color: COLOR_RED,
            line: LineStyle::Dashed,
            kind: ArrowKind::BarsBoth,
        }];
        let out = rasterize(&white(200, 40), &annos, (0, 0));
        let mut lit = 0;
        let mut dark = 0;
        for x in 10..90 {
            let i = ((20 * 200 + x) * 4 + 1) as usize;
            if out.rgba[i] < 200 {
                lit += 1;
            } else {
                dark += 1;
            }
        }
        assert!(lit > 10 && dark > 10, "虚线应有明暗交替: {lit}/{dark}");
    }

    #[test]
    fn arrow_head_matches_reference_ratios() {
        // 参考图 1：线宽 9px，头长 26px、头宽 28px。
        let g = arrow_geom(P(0.0, 50.0), P(200.0, 50.0), 9.0, HeadStyle::Solid).unwrap();
        let head_len = g.tip.0 - g.left.0;
        let half = (g.left.1 - g.right.1).abs() * 0.5;
        assert!(
            (head_len - 26.1).abs() < 0.6,
            "头长应为 2.9×线宽: {head_len}"
        );
        assert!((half - 14.0).abs() < 0.6, "头半宽应为 14: {half}");
    }

    #[test]
    fn shaft_cap_does_not_overshoot_tip() {
        // 单向实心箭头：箭身不能以圆帽越过箭尖（否则箭尖会变钝/变长）。
        let annos = vec![Anno::Arrow {
            a: P(20.0, 100.0),
            b: P(20.0, 40.0),
            width: 9.0,
            color: COLOR_RED,
            line: LineStyle::Solid,
            kind: ArrowKind::Solid,
        }];
        let out = rasterize(&white(40, 140), &annos, (0, 0));
        // 箭尖在第 39 行（y=40 的尖端），其上方不应有着色像素。
        let lit = (0..38)
            .filter(|y| out.rgba[((y * 40 + 20) * 4 + 1) as usize] < 200)
            .count();
        assert_eq!(lit, 0, "箭尖上方不应有箭身圆帽: {lit}");
    }

    #[test]
    fn solid_arrow_tip_is_pointed() {
        let annos = vec![Anno::Arrow {
            a: P(10.0, 20.0),
            b: P(190.0, 20.0),
            width: 3.0,
            color: COLOR_RED,
            line: LineStyle::Solid,
            kind: ArrowKind::Solid,
        }];
        let out = rasterize(&white(200, 40), &annos, (0, 0));
        // 距尖端 2px 的竖列只应有很少的着色像素（钝头会铺满整列）。
        let mut lit = 0;
        for y in 0..40 {
            let i = ((y * 200 + 187) * 4 + 1) as usize;
            if out.rgba[i] < 200 {
                lit += 1;
            }
        }
        assert!((1..=6).contains(&lit), "尖端应收缩为少量像素: {lit}");
    }

    #[test]
    fn bars_and_taper_are_drawn() {
        let bars = vec![Anno::Arrow {
            a: P(20.0, 20.0),
            b: P(180.0, 20.0),
            width: 2.0,
            color: COLOR_RED,
            line: LineStyle::Solid,
            kind: ArrowKind::BarsBoth,
        }];
        let out = rasterize(&white(200, 40), &bars, (0, 0));
        let at = |x: u32, y: u32| out.rgba[((y * 200 + x) * 4 + 1) as usize];
        assert!(at(20, 23) < 200, "起点应有横线");
        assert!(at(180, 23) < 200, "终点应有横线");

        // 锥形箭头：尾部收尖，尾端外侧不应被大面积填色。
        let taper = vec![Anno::Arrow {
            a: P(10.0, 20.0),
            b: P(190.0, 20.0),
            width: 4.0,
            color: COLOR_RED,
            line: LineStyle::Solid,
            kind: ArrowKind::Taper,
        }];
        let out = rasterize(&white(200, 40), &taper, (0, 0));
        let width_at = |x: u32| {
            (0..40)
                .filter(|y| out.rgba[((y * 200 + x) * 4 + 1) as usize] < 200)
                .count()
        };
        assert!(
            width_at(30) < width_at(165),
            "箭身应向尾部收尖: {} / {}",
            width_at(30),
            width_at(165)
        );
    }

    /// 与参考图同尺寸的对照渲染（需 `ARROW_CMP_OUT` 指定输出路径）。
    /// 手动运行：`$env:ARROW_CMP_OUT="...\mine.png"; cargo test export_arrow_reference -- --ignored`
    #[test]
    #[ignore]
    fn export_arrow_reference_render() {
        let Ok(out_path) = std::env::var("ARROW_CMP_OUT") else {
            return;
        };
        let (w, h) = (587u32, 343u32);
        let base = Capture {
            width: w,
            height: h,
            rgba: vec![0; (w * h * 4) as usize],
        };
        let green = [106u8, 172, 97, 255];
        // (顶端 x, 顶端, 底端 x, 底端, 类型)：坐标与长度逐支取自参考图实测，
        // 含参考图自身 2~8px 的轻微倾斜，便于按同一中线叠加比对。
        let specs: [(f32, f32, f32, f32, ArrowKind); 8] = [
            (39.5, 41.0, 41.0, 293.5, ArrowKind::Solid),
            (87.5, 43.0, 95.0, 289.0, ArrowKind::SolidBoth),
            (210.5, 62.0, 208.5, 297.0, ArrowKind::Hollow),
            (262.5, 62.0, 256.0, 287.0, ArrowKind::Taper),
            (317.0, 69.5, 320.0, 306.0, ArrowKind::BarsBoth),
            (395.0, 58.0, 403.5, 310.5, ArrowKind::Solid),
            (448.5, 77.0, 454.0, 317.0, ArrowKind::SolidBoth),
            (511.5, 76.5, 516.0, 315.0, ArrowKind::BarArrowBoth),
        ];
        let annos: Vec<Anno> = specs
            .iter()
            .map(|&(xt, top, xb, bottom, kind)| Anno::Arrow {
                a: P(xb, bottom),
                b: P(xt, top),
                width: 9.0,
                color: green,
                line: LineStyle::Solid,
                kind,
            })
            .collect();
        let out = rasterize(&base, &annos, (0, 0));
        let img = image::RgbaImage::from_raw(w, h, out.rgba).expect("尺寸匹配");
        img.save(&out_path).expect("保存对比渲染");
    }

    #[test]
    fn annotations_can_be_hit_and_moved() {
        let rect = Anno::Rect {
            a: P(10.0, 10.0),
            b: P(60.0, 50.0),
            width: 2.0,
            color: COLOR_RED,
            line: LineStyle::Solid,
            fill: false,
        };
        assert!(rect.hit(P(10.0, 30.0), 3.0), "应能点中描边");
        assert!(!rect.hit(P(35.0, 30.0), 3.0), "空心底内部不应命中");
        let m = rect.moved(5.0, -5.0);
        assert!(m.hit(P(15.0, 25.0), 3.0), "平移后应随之移动");

        let arrow = Anno::Arrow {
            a: P(10.0, 20.0),
            b: P(90.0, 20.0),
            width: 3.0,
            color: COLOR_RED,
            line: LineStyle::Solid,
            kind: ArrowKind::Solid,
        };
        assert!(arrow.hit(P(50.0, 21.0), 2.0), "应能点中箭身");

        let num = Anno::Number {
            at: P(50.0, 50.0),
            n: 1,
            size: 20.0,
            color: COLOR_RED,
            style: NumberStyle::Circle,
        };
        assert!(num.hit(P(52.0, 52.0), 0.0), "应能点中序号");
        assert!(
            num.moved(10.0, 10.0).hit(P(62.0, 62.0), 0.0),
            "序号应可平移"
        );
    }
}
