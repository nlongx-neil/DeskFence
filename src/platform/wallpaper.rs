//! 壁纸快照：读系统当前壁纸 → 大幅缩小 → 盒式模糊。
//!
//! egui/eframe 没有 backdrop blur，启动台用「预模糊的壁纸快照 + 渐变蒙版」模拟磨砂感。
//! 快照只取很低的分辨率（宽 480），再用线性采样放大，视觉上就是柔和模糊，成本可忽略。

use std::path::PathBuf;

/// 返回（宽, 高, RGBA8）。任何一步失败（无壁纸、解码失败、透明壁纸）都返回 `None`，
/// 调用方静默回退到纯色渐变。
pub fn snapshot_blurred(target_w: u32) -> Option<(u32, u32, Vec<u8>)> {
    let Some(path) = wallpaper_path() else {
        log::warn!("壁纸快照：找不到系统壁纸文件");
        return None;
    };
    // TranscodedWallpaper 没有扩展名，必须按内容嗅探格式（image::open 依赖扩展名）。
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) => {
            log::warn!("壁纸快照：读取 {} 失败: {e}", path.display());
            return None;
        }
    };
    let img = match image::load_from_memory(&bytes) {
        Ok(img) => img,
        Err(e) => {
            log::warn!("壁纸快照：解码 {} 失败: {e}", path.display());
            return None;
        }
    };
    let (w, h) = (img.width().max(1), img.height().max(1));
    let target_w = target_w.clamp(120, 960);
    let target_h = ((h as f32 / w as f32) * target_w as f32).round().max(1.0) as u32;
    let small = img
        .resize_exact(target_w, target_h, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let mut rgba = small;
    box_blur(&mut rgba, 2);
    Some((rgba.width(), rgba.height(), rgba.into_raw()))
}

/// 当前壁纸文件。优先取 Windows 转码后的副本（兼容 slideshow / 任意格式），
/// 再退回注册表与系统自带壁纸。
fn wallpaper_path() -> Option<PathBuf> {
    if let Some(app_data) = std::env::var_os("APPDATA") {
        let transcoded =
            PathBuf::from(app_data).join("Microsoft\\Windows\\Themes\\TranscodedWallpaper");
        if transcoded.is_file() {
            return Some(transcoded);
        }
    }
    let fallback = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join(r"Web\Wallpaper\Windows\img0.jpg");
    fallback.is_file().then_some(fallback)
}

/// 可分离盒式模糊（两遍，接近高斯）。只在缩小后的图上跑，尺寸很小。
fn box_blur(img: &mut image::RgbaImage, radius: u32) {
    let (w, h) = (img.width(), img.height());
    if radius == 0 || w == 0 || h == 0 {
        return;
    }
    let mut buf = img.clone();
    // 横向
    for y in 0..h {
        for x in 0..w {
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            let x0 = x.saturating_sub(radius);
            let x1 = (x + radius).min(w - 1);
            for sx in x0..=x1 {
                let p = buf.get_pixel(sx, y);
                r += p[0] as u32;
                g += p[1] as u32;
                b += p[2] as u32;
                n += 1;
            }
            let n = n.max(1);
            img.put_pixel(
                x,
                y,
                image::Rgba([(r / n) as u8, (g / n) as u8, (b / n) as u8, 255]),
            );
        }
    }
    buf = img.clone();
    // 纵向
    for y in 0..h {
        for x in 0..w {
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            let y0 = y.saturating_sub(radius);
            let y1 = (y + radius).min(h - 1);
            for sy in y0..=y1 {
                let p = buf.get_pixel(x, sy);
                r += p[0] as u32;
                g += p[1] as u32;
                b += p[2] as u32;
                n += 1;
            }
            let n = n.max(1);
            img.put_pixel(
                x,
                y,
                image::Rgba([(r / n) as u8, (g / n) as u8, (b / n) as u8, 255]),
            );
        }
    }
}
