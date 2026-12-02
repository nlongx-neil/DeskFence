//! Windows 内置文字识别（`Windows.Media.Ocr`）。
//!
//! 使用系统自带 OCR 引擎，不引入任何第三方原生依赖；中文识别依赖系统已安装的
//! 语言包（简体中文 Windows 默认可用）。调用方应在后台线程运行 [`recognize`]。

use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use super::capture::Capture;

/// 保证 WinRT 调用所在线程已初始化 COM；重复初始化与 MTA 冲突都安全处理。
struct ComGuard {
    uninit: bool,
}

impl ComGuard {
    fn new() -> Self {
        // SAFETY: 只初始化当前线程的 COM 套间，Drop 中配对释放。
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self { uninit: hr.is_ok() }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            // SAFETY: 与 CoInitializeEx 成功调用配对。
            unsafe { CoUninitialize() };
        }
    }
}

/// 创建识别引擎：优先用户语言，失败后退到系统已安装的第一个识别语言。
fn create_engine() -> anyhow::Result<OcrEngine> {
    match OcrEngine::TryCreateFromUserProfileLanguages() {
        Ok(engine) => Ok(engine),
        Err(_) => {
            let langs = OcrEngine::AvailableRecognizerLanguages()
                .map_err(|e| anyhow::anyhow!("系统文字识别不可用（{e}）"))?;
            let count = langs.Size().unwrap_or(0);
            if count == 0 {
                anyhow::bail!(
                    "系统未安装文字识别语言包，请在「设置 → 时间和语言 → 语言」中添加中文/英文的 OCR 支持"
                );
            }
            let lang = langs
                .GetAt(0)
                .map_err(|e| anyhow::anyhow!("读取识别语言失败（{e}）"))?;
            OcrEngine::TryCreateFromLanguage(&lang)
                .map_err(|e| anyhow::anyhow!("创建文字识别引擎失败（{e}）"))
        }
    }
}

/// 对整张 RGBA 截图做文字识别，返回纯文本（保留引擎给出的换行）。
///
/// 识别前会做尺寸归一化：过小的图放大、超过引擎上限的图缩小，并在四周补白边，
/// 让贴近边缘的文字也能被完整识别；首次结果为空白时换一档缩放再试一次。
pub fn recognize(image: &Capture) -> anyhow::Result<String> {
    if image.width == 0 || image.height == 0 {
        anyhow::bail!("截图区域为空");
    }
    let _com = ComGuard::new();
    let engine = create_engine()?;
    let max = OcrEngine::MaxImageDimension().unwrap_or(4096).max(1);

    let largest = image.width.max(image.height) as f32;
    let primary = if largest > max as f32 {
        max as f32 / largest
    } else if largest < 800.0 {
        (900.0 / largest).clamp(1.5, 3.0)
    } else {
        1.0
    };
    let scales: &[f32] = if largest > max as f32 {
        &[primary]
    } else if primary != 1.0 {
        &[primary, 1.0]
    } else {
        &[1.0, 2.0]
    };

    let mut first_err: Option<anyhow::Error> = None;
    let mut text = String::new();
    for (i, scale) in scales.iter().enumerate() {
        let prepared = prepare(image, *scale, max);
        match recognize_one(&engine, &prepared) {
            Ok(result) => {
                if result.chars().any(|c| !c.is_whitespace()) {
                    return Ok(result);
                }
                text = result;
            }
            Err(e) => {
                if i == 0 {
                    first_err = Some(e);
                }
            }
        }
    }
    match first_err {
        Some(e) if text.is_empty() => Err(e),
        _ => Ok(text),
    }
}

/// 按比例缩放并补白边，结果不超过 `max` 边长。
fn prepare(image: &Capture, scale: f32, max: u32) -> Capture {
    const PAD: u32 = 12;
    let body_max = max.saturating_sub(PAD * 2).max(1);
    let mut w = ((image.width as f32 * scale).round() as u32).max(1);
    let mut h = ((image.height as f32 * scale).round() as u32).max(1);
    if w.max(h) > body_max {
        let factor = body_max as f32 / w.max(h) as f32;
        w = ((w as f32 * factor).round() as u32).max(1);
        h = ((h as f32 * factor).round() as u32).max(1);
    }
    let Some(src) = image::RgbaImage::from_raw(image.width, image.height, image.rgba.clone())
    else {
        return image.clone();
    };
    let resized = if (w, h) == (image.width, image.height) {
        src
    } else {
        image::imageops::resize(&src, w, h, image::imageops::FilterType::Lanczos3)
    };
    let mut out =
        image::RgbaImage::from_pixel(w + PAD * 2, h + PAD * 2, image::Rgba([255, 255, 255, 255]));
    image::imageops::overlay(&mut out, &resized, PAD as i64, PAD as i64);
    Capture {
        width: out.width(),
        height: out.height(),
        rgba: out.into_raw(),
    }
}

/// 用已创建的引擎识别一张（已预处理过的）图。
fn recognize_one(engine: &OcrEngine, image: &Capture) -> anyhow::Result<String> {
    // SoftwareBitmap 需要 BGRA 顺序；截图内部是 RGBA。
    let mut bgra = Vec::with_capacity(image.rgba.len());
    for px in image.rgba.as_chunks::<4>().0 {
        bgra.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    let writer = DataWriter::new().map_err(|e| anyhow::anyhow!("创建像素缓冲失败（{e}）"))?;
    writer
        .WriteBytes(&bgra)
        .map_err(|e| anyhow::anyhow!("写入像素缓冲失败（{e}）"))?;
    let buffer = writer
        .DetachBuffer()
        .map_err(|e| anyhow::anyhow!("读取像素缓冲失败（{e}）"))?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        image.width as i32,
        image.height as i32,
    )
    .map_err(|e| anyhow::anyhow!("创建识别位图失败（{e}）"))?;

    let op = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| anyhow::anyhow!("启动识别失败（{e}）"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let status = op
            .Status()
            .map_err(|e| anyhow::anyhow!("查询识别状态失败（{e}）"))?;
        match status.0 {
            0 => {
                // Started
                if std::time::Instant::now() >= deadline {
                    anyhow::bail!("文字识别超时");
                }
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
            1 => {
                // Completed
                let result = op
                    .GetResults()
                    .map_err(|e| anyhow::anyhow!("读取识别结果失败（{e}）"))?;
                let text = result
                    .Text()
                    .map_err(|e| anyhow::anyhow!("读取识别文本失败（{e}）"))?;
                return Ok(text.to_string_lossy());
            }
            2 => anyhow::bail!("文字识别已取消"),
            _ => anyhow::bail!("文字识别失败"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;
    use windows::Win32::Foundation::{COLORREF, RECT};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC,
        DeleteObject, DrawTextW, FillRect, SelectObject, SetBkMode, SetTextColor, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
        DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER, HGDIOBJ,
        OUT_DEFAULT_PRECIS, TRANSPARENT,
    };

    /// 预处理：小图按比例放大并补白边，超大图压缩到引擎上限内。
    #[test]
    fn prepare_scales_and_pads() {
        let small = Capture {
            width: 100,
            height: 50,
            rgba: vec![0; 100 * 50 * 4],
        };
        let out = prepare(&small, 2.0, 4096);
        assert_eq!((out.width, out.height), (224, 124));
        assert_eq!(&out.rgba[0..4], &[255, 255, 255, 255]);

        let wide = Capture {
            width: 5000,
            height: 10,
            rgba: vec![0; 5000 * 10 * 4],
        };
        let out = prepare(&wide, 1.0, 4096);
        assert!(out.width <= 4096 && out.height <= 4096);
        assert!(out.width > out.height);
    }

    /// 真实运行系统 OCR：用 GDI 画一行白字到 480×160 位图，再识别回文本。
    ///
    /// 需要系统已安装任意 OCR 语言包，因此默认 ignored；用
    /// `cargo test --lib screenshot::ocr::tests::recognizes_rendered_text -- --ignored` 执行。
    #[test]
    #[ignore = "需要系统安装 OCR 语言包"]
    fn recognizes_rendered_text() {
        const W: i32 = 480;
        const H: i32 = 160;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: W,
                biHeight: -H,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: 位图/DC/字体均在作用域内成对释放。
        unsafe {
            let dc = CreateCompatibleDC(None);
            let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .expect("创建 DIB 失败");
            let old = SelectObject(dc, HGDIOBJ(bmp.0));
            let rc = RECT {
                left: 0,
                top: 0,
                right: W,
                bottom: H,
            };
            let brush = CreateSolidBrush(COLORREF(0));
            FillRect(dc, &rc, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            let font = CreateFontW(
                -72,
                0,
                0,
                0,
                700,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                DEFAULT_PITCH.0 as u32,
                w!("Arial"),
            );
            let old_font = SelectObject(dc, HGDIOBJ(font.0));
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0x00FF_FFFF));
            let mut text: Vec<u16> = "HELLO 123".encode_utf16().collect();
            let mut text_rc = rc;
            DrawTextW(
                dc,
                &mut text,
                &mut text_rc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            // 位图内存是 BGRA（alpha 未定义），转成 RGBA。
            let raw = std::slice::from_raw_parts(bits as *const u8, (W * H * 4) as usize);
            let mut rgba = Vec::with_capacity((W * H * 4) as usize);
            for px in raw.as_chunks::<4>().0 {
                rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
            SelectObject(dc, old_font);
            let _ = DeleteObject(HGDIOBJ(font.0));
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(dc);

            let capture = Capture {
                width: W as u32,
                height: H as u32,
                rgba,
            };
            let text = recognize(&capture).expect("系统 OCR 应可用");
            assert!(
                text.to_uppercase().contains("HELLO"),
                "识别结果不符合预期: {text:?}"
            );
        }
    }
}
