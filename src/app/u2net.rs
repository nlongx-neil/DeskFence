//! U2Netp 显著性主体分割：把宠物从复杂背景里抠出来。
//!
//! 模型 `assets/u2netp.onnx` 用 `include_bytes!` 嵌进可执行文件，随 exe 分发，
//! 不需要额外的模型目录或 DLL。推理走纯 Rust 的 tract-onnx：模型解析 + 图优化
//! 要花几百毫秒，所以用 `OnceLock` 缓存编译好的执行计划，只有第一次抠图付这份成本；
//! 解析失败也只尝试一次，之后直接回落到传统的色键抠图。

use std::sync::{Mutex, OnceLock};

use image::{GrayImage, RgbaImage};
use tract_onnx::prelude::*;

/// 模型输入边长（U2Netp 固定 320x320）。
const SIDE: usize = 320;
/// ImageNet 归一化参数，与 U2Net 训练时的预处理一致。
const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];

type Plan = Arc<TypedRunnableModel>;

/// 编译好的执行计划；外层 `None` 表示模型不可用（只尝试一次）。
static PLAN: OnceLock<Option<Mutex<Plan>>> = OnceLock::new();

fn plan() -> Option<&'static Mutex<Plan>> {
    PLAN.get_or_init(|| {
        build_plan()
            .map_err(|e| log::warn!("U2Netp 模型不可用：{e}"))
            .ok()
            .map(Mutex::new)
    })
    .as_ref()
}

fn build_plan() -> TractResult<Plan> {
    let bytes = include_bytes!("../../assets/u2netp.onnx");
    let mut cursor = std::io::Cursor::new(bytes.as_slice());
    tract_onnx::onnx()
        .model_for_read(&mut cursor)?
        .into_optimized()?
        .into_runnable()
}

/// 计算与原图同尺寸的主体软掩码（255 = 前景，0 = 背景）。
///
/// 模型不可用、输出尺寸异常或整张图都是同一概率时返回 `None`，由调用方回落。
pub(crate) fn subject_alpha(img: &RgbaImage) -> Option<GrayImage> {
    let (w, h) = img.dimensions();
    if w < 8 || h < 8 {
        return None;
    }
    let plan = plan()?;
    let input = prepare_input(img)?;
    let outputs = {
        let plan = plan.lock().ok()?;
        let tensor: Tensor = input.into();
        plan.run(tvec!(tensor.into()))
            .map_err(|e| log::warn!("U2Netp 推理失败：{e}"))
            .ok()?
    };
    let prob = outputs.first()?.to_plain_array_view::<f32>().ok()?;
    if prob.len() != SIDE * SIDE {
        log::warn!("U2Netp 输出尺寸异常：{}", prob.len());
        return None;
    }
    let flat = prob.as_slice()?;
    let mut lo = f32::MAX;
    let mut hi = f32::MIN;
    for &v in flat {
        if v.is_finite() {
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    // 最小值与最大值相同：模型认为整张图概率一致，没有可分割的主体。
    if hi <= lo {
        return None;
    }
    // 先归一化保存，放大回原尺寸后再压成 alpha，边缘过渡更平滑。
    let mut small = GrayImage::new(SIDE as u32, SIDE as u32);
    for (px, &v) in small.pixels_mut().zip(flat.iter()) {
        let m = ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
        *px = image::Luma([(m * 255.0).round() as u8]);
    }
    if (w, h) == (SIDE as u32, SIDE as u32) {
        return Some(soften(small));
    }
    Some(soften(image::imageops::resize(
        &small,
        w,
        h,
        image::imageops::FilterType::Triangle,
    )))
}

/// 把 U2Netp 的概率图转成软 alpha：0.2 以下全透明，0.6 以上全不透明，中间线性过渡。
///
/// 直接用原始概率会在毛发边缘留一圈半透明灰纱；这条阈值带既收紧了边缘，
/// 又保留了过渡，不会出现硬锯齿。
fn soften(mut mask: GrayImage) -> GrayImage {
    for px in mask.pixels_mut() {
        let m = px.0[0] as f32 / 255.0;
        px.0[0] = (((m - 0.2) / 0.4).clamp(0.0, 1.0) * 255.0).round() as u8;
    }
    mask
}

/// RGB → 320x320 → `(v/255 - mean)/std`，排成 1x3x320x320 的 NCHW 张量。
fn prepare_input(img: &RgbaImage) -> Option<tract_ndarray::Array4<f32>> {
    let small = image::imageops::resize(
        img,
        SIDE as u32,
        SIDE as u32,
        image::imageops::FilterType::Triangle,
    );
    let plane = SIDE * SIDE;
    let mut data = vec![0f32; 3 * plane];
    for y in 0..SIDE {
        for x in 0..SIDE {
            let p = small.get_pixel(x as u32, y as u32).0;
            // 原图可能自带半透明背景：先与白底合成，避免把“透明”当成纯黑。
            let a = p[3] as f32 / 255.0;
            for (c, (mean, std)) in MEAN.iter().zip(STD.iter()).enumerate() {
                let v = (p[c] as f32 * a + 255.0 * (1.0 - a)) / 255.0;
                data[c * plane + y * SIDE + x] = (v - mean) / std;
            }
        }
    }
    tract_ndarray::Array4::from_shape_vec((1, 3, SIDE, SIDE), data).ok()
}
