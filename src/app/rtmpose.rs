//! RTMPose-m（AP-10K）眼关键点：从整张宠物图直接回归双眼位置。
//!
//! 模型 `assets/rtmpose-m-ap10k-w8.onnx` 是 **weight-only int8**：卷积/矩阵乘的权重压成
//! int8 并紧跟一个 `DequantizeLinear`，计算仍走 f32。这样体积从 52 MB 降到 13 MB，
//! 而 tract 能正确执行（真正的 QDQ int8 在 tract 上数值是错的，实测 argmax 大量不一致）。
//!
//! 输入与训练一致：整幅图等比补成正方形（黑底）→ 256×256 → BGR ImageNet 归一化；
//! 输出是 SimCC 的两条分布，argmax / 2 得到 256 裁切内的像素坐标。

use std::io::Cursor;
use std::sync::{Mutex, OnceLock};

use image::RgbaImage;
use tract_onnx::prelude::*;

/// 模型输入边长。
const SIDE: usize = 256;
/// SimCC 每轴的分箱数（17 点 × 512）。
const BINS: usize = 512;
/// SimCC 的 split ratio：分箱索引除以它得到像素坐标。
const SPLIT: f32 = 2.0;
/// BGR 顺序的 ImageNet 归一化参数。
const MEAN: [f32; 3] = [123.675, 116.28, 103.53];
const STD: [f32; 3] = [58.395, 57.12, 57.375];
/// 单眼最低置信度（SimCC 两轴峰值之和）。
///
/// 实测真实眼睛在 2.4–3.7，纯毛发/杂乱图上模型只给 0.4–0.7，门限取 1.8 能干净分开。
const MIN_SCORE: f32 = 1.8;
/// 只剩一只眼（侧脸）时的最低置信度：没有配对约束，要求更严。
const MIN_SINGLE_SCORE: f32 = 2.4;
/// 模型字节：weight-only int8，13 MB。
const MODEL: &[u8] = include_bytes!("../../assets/rtmpose-m-ap10k-w8.onnx");

type Plan = std::sync::Arc<TypedRunnableModel>;

/// 编译好的执行计划；外层 `None` 表示模型不可用（只尝试一次）。
static PLAN: OnceLock<Option<Mutex<Plan>>> = OnceLock::new();

fn plan() -> Option<&'static Mutex<Plan>> {
    PLAN.get_or_init(|| {
        build_plan()
            .map_err(|e| log::warn!("RTMPose 不可用：{e}"))
            .ok()
            .map(Mutex::new)
    })
    .as_ref()
}

fn build_plan() -> TractResult<Plan> {
    let mut cursor = Cursor::new(MODEL);
    tract_onnx::onnx()
        .model_for_read(&mut cursor)?
        .into_optimized()?
        .into_runnable()
}

/// 双眼中心（归一化 `[x, y]`，按从左到右排序）。
///
/// 只有置信度足够、且几何关系像一对眼睛时才返回；否则交回调用方的色块算法。
pub(crate) fn eye_points(img: &RgbaImage) -> Option<Vec<[f32; 2]>> {
    let (w, h) = img.dimensions();
    // 与色块算法一致：太小的图（图标/缩略图）不猜。
    if w < 24 || h < 24 {
        return None;
    }
    let plan = plan()?;
    let (data, side, pad_x, pad_y) = prepare(img)?;
    let arr = tract_ndarray::Array4::from_shape_vec((1, 3, SIDE, SIDE), data).ok()?;
    let tensor: Tensor = arr.into();
    let (kx, ky, scores) = {
        let plan = plan.lock().ok()?;
        let outputs = plan
            .run(tvec!(tensor.into()))
            .map_err(|e| log::warn!("RTMPose 推理失败：{e}"))
            .ok()?;
        decode(&outputs)?
    };
    // 裁切坐标 → 补边前的图像坐标 → 归一化。
    let to_img =
        |crop: f32, side: f32, pad: f32, full: f32| ((crop / SIDE as f32) * side - pad) / full;
    let mut cand: Vec<([f32; 2], f32)> = (0..2)
        .map(|i| {
            (
                [
                    to_img(kx[i], side, pad_x, w as f32),
                    to_img(ky[i], side, pad_y, h as f32),
                ],
                scores[i],
            )
        })
        .collect();
    // 配对与输出都按从左到右排序（顺序在过滤前定死，避免分数与点位错位）。
    cand.sort_by(|a, b| a.0[0].total_cmp(&b.0[0]));

    let trusted: Vec<[f32; 2]> = cand
        .iter()
        .filter(|(_, s)| *s >= MIN_SCORE)
        .map(|(p, _)| *p)
        .collect();
    match trusted.len() {
        2 => {
            let (a, b) = (trusted[0], trusted[1]);
            let dx = (b[0] - a[0]).abs();
            let dy = (b[1] - a[1]).abs();
            // 双眼间距必须合理；两眼明显不齐（扭头/杂乱图）时也不采用。
            // 斜阈值放到 0.75 是为了容下歪头 30°～40° 的照片。
            let sane = (0.05..=0.8).contains(&dx) && dy <= (dx * 0.75).max(0.04);
            sane.then_some(trusted)
        }
        1 if cand
            .iter()
            .any(|(p, s)| *s >= MIN_SINGLE_SCORE && p == &trusted[0]) =>
        {
            Some(trusted)
        }
        _ => None,
    }
}

/// 从两条 SimCC 分布里取两只眼的裁切内坐标（px）与置信度。
fn decode(outputs: &TVec<TValue>) -> Option<([f32; 2], [f32; 2], [f32; 2])> {
    let (sx, sy) = (outputs.first()?, outputs.get(1)?);
    let sx = sx.to_plain_array_view::<f32>().ok()?;
    let sy = sy.to_plain_array_view::<f32>().ok()?;
    let sx = sx.into_dimensionality::<tract_ndarray::Ix3>().ok()?;
    let sy = sy.into_dimensionality::<tract_ndarray::Ix3>().ok()?;
    if sx.shape() != [1, 17, BINS] || sy.shape() != [1, 17, BINS] {
        log::warn!("RTMPose 输出形状异常：{:?} / {:?}", sx.shape(), sy.shape());
        return None;
    }
    let mut kx = [0.0f32; 2];
    let mut ky = [0.0f32; 2];
    let mut scores = [0.0f32; 2];
    for i in 0..2 {
        let (bx, vx) = peak(&sx.as_slice()?[i * BINS..(i + 1) * BINS]);
        let (by, vy) = peak(&sy.as_slice()?[i * BINS..(i + 1) * BINS]);
        kx[i] = bx as f32 / SPLIT;
        ky[i] = by as f32 / SPLIT;
        scores[i] = vx + vy;
    }
    Some((kx, ky, scores))
}

/// 取一维分布的最大值与下标。
fn peak(row: &[f32]) -> (usize, f32) {
    let mut bi = 0usize;
    let mut bv = f32::NEG_INFINITY;
    for (i, &v) in row.iter().enumerate() {
        if v > bv {
            bv = v;
            bi = i;
        }
    }
    (bi, bv)
}

/// 透明背景合成黑底 → 正方形补边 → 256×256 → BGR 归一化。
fn prepare(img: &RgbaImage) -> Option<(Vec<f32>, f32, f32, f32)> {
    let (w, h) = img.dimensions();
    let side = w.max(h);
    let pad_x = (side - w) / 2;
    let pad_y = (side - h) / 2;
    // 等比补边而不是拉伸：先铺黑底，再把原图贴到中间。
    let mut square = image::RgbaImage::from_pixel(side, side, image::Rgba([0, 0, 0, 255]));
    image::imageops::overlay(&mut square, img, pad_x as i64, pad_y as i64);

    let small = image::imageops::resize(
        &square,
        SIDE as u32,
        SIDE as u32,
        image::imageops::FilterType::Triangle,
    );
    let plane = SIDE * SIDE;
    let mut data = vec![0f32; 3 * plane];
    for y in 0..SIDE {
        for x in 0..SIDE {
            let p = small.get_pixel(x as u32, y as u32).0;
            let a = p[3] as f32 / 255.0;
            let bgr = [p[2], p[1], p[0]];
            for (c, v) in bgr.iter().enumerate() {
                let v = *v as f32 * a;
                data[c * plane + y * SIDE + x] = (v - MEAN[c]) / STD[c];
            }
        }
    }
    Some((data, side as f32, pad_x as f32, pad_y as f32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_finds_max() {
        let row = [0.1, 0.5, 2.0, 0.3];
        assert_eq!(peak(&row), (2, 2.0));
    }

    #[test]
    fn prepare_keeps_aspect_by_padding() {
        // 宽图补成正方形：上方不应出现原图颜色，只有黑边。
        let img = image::RgbaImage::from_pixel(40, 20, image::Rgba([200, 100, 50, 255]));
        let (data, side, pad_x, pad_y) = prepare(&img).unwrap();
        assert_eq!(side, 40.0);
        assert_eq!((pad_x, pad_y), (0.0, 10.0));
        // 左上角是补出来的黑边：B 通道归一化后应为 (0-123.675)/58.395。
        assert!((data[0] - (0.0 - MEAN[0]) / STD[0]).abs() < 1e-3);
        assert_eq!(data.len(), 3 * SIDE * SIDE);
    }
}
