//! 壁纸快照与几何映射：一次解码，两处复用。
//!
//! 1. 启动台背景：读系统当前壁纸 → 大幅缩小 → 盒式模糊，模拟磨砂底图；
//! 2. 盒子文字深浅：同一张低分辨率图按显示方式（填充/适应/跨屏平铺…）映射回
//!    壁纸图片像素，取盒子矩形区域的平均亮度。
//!
//! 快照只取很低的分辨率（宽 480），平均值足以判断「浅底/深底」，成本可忽略。

use std::path::{Path, PathBuf};

use windows::core::{w, PCWSTR};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

use crate::platform::PxRect;

const DESKTOP_KEY: PCWSTR = w!("Control Panel\\Desktop");
const VALUE_WALLPAPER: PCWSTR = w!("Wallpaper");
const VALUE_STYLE: PCWSTR = w!("WallpaperStyle");
const VALUE_TILE: PCWSTR = w!("TileWallpaper");

/// Windows 桌面壁纸的摆放方式（对应「个性化 → 背景 → 契合度」）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WallpaperStyle {
    /// 填充：每块屏各自等比放大到铺满，超出部分裁掉（Win10/11 默认）。
    Fill,
    /// 适应：每块屏各自等比缩放到完整可见，留白处显示纯色。
    Fit,
    /// 拉伸：每块屏各自非等比拉满。
    Stretch,
    /// 居中：按原始像素尺寸居中，四周留纯色。
    Center,
    /// 平铺：按原始像素尺寸重复平铺。
    Tile,
    /// 跨屏：整张图覆盖所有显示器组成的包围盒。
    Span,
}

impl WallpaperStyle {
    /// 注册表字符串 → 摆放方式。无法识别时按 Win10/11 默认的「填充」处理。
    pub fn parse(style: &str, tile: &str) -> Self {
        if tile.trim() == "1" {
            return Self::Tile;
        }
        match style.trim() {
            "10" => Self::Fill,
            "6" => Self::Fit,
            "2" => Self::Stretch,
            "0" => Self::Center,
            "22" => Self::Span,
            _ => Self::Fill,
        }
    }
}

/// 一张低分辨率、预模糊的壁纸快照，附带映射所需的原图尺寸与摆放方式。
#[derive(Clone, Debug)]
pub struct Snapshot {
    /// 快照像素宽度（缩小后的分析图）。
    pub width: u32,
    /// 快照像素高度。
    pub height: u32,
    /// RGBA8，长度 = width * height * 4。
    pub rgba: Vec<u8>,
    /// 壁纸原图宽度：几何映射必须用原图尺寸，否则「居中/平铺」会算错缩放。
    pub source_width: u32,
    pub source_height: u32,
    pub style: WallpaperStyle,
    /// 生成这份快照时的壁纸指纹，用于变更后去重。
    pub fingerprint: String,
}

/// 区域采样结果：平均颜色（sRGB）、平均相对亮度（线性）、亮度离散度。
#[derive(Clone, Copy, Debug, Default)]
pub struct RegionSample {
    /// 区域平均颜色，各分量 0..1（sRGB 编码值，可直接与主题色混合）。
    pub rgb: [f32; 3],
    /// 平均相对亮度（线性空间，0..1），用于深浅判定。
    pub luma: f32,
    /// 亮度的标准差（线性空间）：越大说明区域越「花」，判定需要更宽的滞回带。
    pub spread: f32,
}

impl RegionSample {
    /// 盒子自身的半透明底色叠加在壁纸上，得到文字实际所在的背景色。
    ///
    /// `alpha` 即 `BoxConfig::alpha`：0 完全透出壁纸，255 完全遮住壁纸。
    pub fn blend(self, fill: [u8; 3], alpha: u8) -> Self {
        let t = alpha as f32 / 255.0;
        if t <= 0.0 {
            return self;
        }
        let mut rgb = self.rgb;
        for (channel, value) in rgb.iter_mut().zip(fill) {
            *channel = *channel * (1.0 - t) + (value as f32 / 255.0) * t;
        }
        Self {
            rgb,
            luma: relative_luminance(rgb),
            // 底色越不透明，壁纸花纹对文字的影响越小，离散度同步收缩。
            spread: self.spread * (1.0 - t),
        }
    }
}

/// sRGB 通道 → 线性光强。
fn linear(channel: f32) -> f32 {
    if channel <= 0.04045 {
        channel / 12.92
    } else {
        ((channel + 0.055) / 1.055).powf(2.4)
    }
}

/// 相对亮度（WCAG 定义，0..1）。
pub fn relative_luminance(rgb: [f32; 3]) -> f32 {
    0.2126 * linear(rgb[0]) + 0.7152 * linear(rgb[1]) + 0.0722 * linear(rgb[2])
}

/// 读一张低分辨率壁纸快照。任何一步失败（纯色桌面、文件缺失、解码失败）都返回
/// `None`，调用方回退到主题色/纯色渐变。
///
/// 按候选顺序逐个尝试：换图瞬间转码副本可能写了一半，此时直接读注册表指向的原图，
/// 避免一次瞬时解码失败把盒内文字打回主题色。
pub fn snapshot(target_w: u32) -> Option<Snapshot> {
    load_snapshot(target_w.clamp(120, 960), true, 2)
}

/// 取一张**可直接绘制**的壁纸快照：不做预模糊，允许更高分辨率。
///
/// 叠加层改成 Progman 子窗口后失去 DWM 逐像素透明，透明像素会渲染成黑色，
/// 因此盒子区域必须先自绘一层壁纸底图。这里按屏幕宽度取图，保证 1:1 附近的清晰度。
pub fn render_snapshot(target_w: u32) -> Option<Snapshot> {
    load_snapshot(target_w.clamp(320, 2560), false, 0)
}

fn load_snapshot(target_w: u32, blur: bool, radius: u32) -> Option<Snapshot> {
    // 与指纹保持一致：即使本次从备选文件解码，指纹仍覆盖全部候选。
    let fingerprint = fingerprint();
    for path in candidate_paths() {
        // TranscodedWallpaper 没有扩展名，必须按内容嗅探格式（image::open 依赖扩展名）。
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) => {
                log::warn!("壁纸快照：读取 {} 失败: {e}", path.display());
                continue;
            }
        };
        let img = match image::load_from_memory(&bytes) {
            Ok(img) => img,
            Err(e) => {
                log::warn!("壁纸快照：解码 {} 失败: {e}", path.display());
                continue;
            }
        };
        let (source_width, source_height) = (img.width().max(1), img.height().max(1));
        let target_h = ((source_height as f32 / source_width as f32) * target_w as f32)
            .round()
            .max(1.0) as u32;
        let mut small = img
            .resize_exact(target_w, target_h, image::imageops::FilterType::Triangle)
            .to_rgba8();
        if blur {
            box_blur(&mut small, radius);
        }
        return Some(Snapshot {
            width: small.width(),
            height: small.height(),
            rgba: small.into_raw(),
            source_width,
            source_height,
            style: current_style(),
            fingerprint,
        });
    }
    None
}

/// 当前壁纸的指纹：所有候选文件的路径 + 修改时间 + 长度 + 内容哈希 + 摆放方式。
///
/// 幻灯片轮播会改写 `TranscodedWallpaper`，因此这个指纹能覆盖「换了壁纸」的所有
/// 正常途径；文件头哈希兜底 mtime 不可靠的换图途径，只读 metadata 与 64KB 文件头，
/// 开销可忽略。
pub fn fingerprint() -> String {
    let paths = candidate_paths();
    if paths.is_empty() {
        return format!("solid|{}", style_token());
    }
    let mut fp = String::new();
    for path in &paths {
        fp.push_str(&file_signature(path));
        fp.push(';');
    }
    format!("{fp}|{}", style_token())
}

fn file_signature(path: &Path) -> String {
    let mut sig = path.to_string_lossy().into_owned();
    if let Ok(meta) = std::fs::metadata(path) {
        if let Ok(modified) = meta.modified() {
            if let Ok(since_epoch) = modified.duration_since(std::time::UNIX_EPOCH) {
                sig.push('|');
                sig.push_str(&since_epoch.as_millis().to_string());
            }
        }
        sig.push('|');
        sig.push_str(&meta.len().to_string());
    }
    // 有些换图途径会保留甚至回退转码文件的修改时间，仅靠 mtime/长度并不可靠；
    // 取文件头 64KB 的内容哈希兜底（幻灯片轮播也会改写内容）。
    use std::io::Read;
    if let Ok(file) = std::fs::File::open(path) {
        let mut head = Vec::with_capacity(64 * 1024);
        if file.take(64 * 1024).read_to_end(&mut head).is_ok() && !head.is_empty() {
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for byte in &head {
                hash ^= *byte as u64;
                hash = hash.wrapping_mul(0x100_0000_01b3);
            }
            sig.push('|');
            sig.push_str(&format!("{hash:016x}"));
        }
    }
    sig
}

fn style_token() -> String {
    let style = registry_string(DESKTOP_KEY, VALUE_STYLE).unwrap_or_default();
    let tile = registry_string(DESKTOP_KEY, VALUE_TILE).unwrap_or_default();
    format!("{style}|{tile}")
}

fn current_style() -> WallpaperStyle {
    let style = registry_string(DESKTOP_KEY, VALUE_STYLE).unwrap_or_default();
    let tile = registry_string(DESKTOP_KEY, VALUE_TILE).unwrap_or_default();
    WallpaperStyle::parse(&style, &tile)
}

/// 当前壁纸候选文件（按优先级）。纯色桌面（注册表 `Wallpaper` 为空）没有图片可
/// 采样，返回空列表；否则优先取 Windows 转码后的副本（兼容 slideshow / 任意格式），
/// 再退回注册表原路径与系统自带壁纸，逐个尝试以容忍转码瞬间的半成品文件。
fn candidate_paths() -> Vec<PathBuf> {
    // 注册表读得到且为空 = 用户选了「纯色」，此时残留的 TranscodedWallpaper 是
    // 上一张壁纸的旧副本，不能拿来判断颜色。
    let mut configured = None;
    if let Some(value) = registry_string(DESKTOP_KEY, VALUE_WALLPAPER) {
        if value.trim().is_empty() {
            return Vec::new();
        }
        configured = Some(value);
    }
    let mut paths = Vec::with_capacity(3);
    if let Some(app_data) = std::env::var_os("APPDATA") {
        let transcoded =
            PathBuf::from(app_data).join("Microsoft\\Windows\\Themes\\TranscodedWallpaper");
        if transcoded.is_file() {
            paths.push(transcoded);
        }
    }
    if let Some(value) = &configured {
        let path = PathBuf::from(value.trim());
        if path.is_file() {
            paths.push(path);
        }
    }
    let fallback = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join(r"Web\Wallpaper\Windows\img0.jpg");
    if fallback.is_file() {
        paths.push(fallback);
    }
    paths
}

fn registry_string(key: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut buf = vec![0u16; 512];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: 输出缓冲区为有效栈内存，长度与 size 一致。
    let res = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    if res.is_err() {
        return None;
    }
    // 空字符串也代表「已配置且为空」（纯色桌面），不能当成读取失败。
    let len = (size as usize / 2).saturating_sub(1).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// 屏幕物理像素矩形 → 壁纸图像归一化坐标 `[u0, v0, u1, v1]`，已裁剪到图像范围。
///
/// 返回 `None` 表示矩形完全落在图像外（「适应/居中」的留白区），调用方回退主题色。
/// 所有几何都在物理像素空间：`rect` 与 `monitors` 都来自 Win32 的 rcMonitor，
/// 因此混合 DPI 下每块屏都按自己的物理尺寸映射，不会串屏。
pub fn map_region_to_image(
    rect: PxRect,
    style: WallpaperStyle,
    image: (u32, u32),
    monitors: &[PxRect],
) -> Option<[f32; 4]> {
    let iw = image.0.max(1) as f32;
    let ih = image.1.max(1) as f32;
    let union = monitors_union(monitors).unwrap_or(rect);
    let monitor = monitor_for(rect, monitors).unwrap_or(union);
    let (mx, my) = (monitor.x as f32, monitor.y as f32);
    let (mw, mh) = (monitor.w.max(1) as f32, monitor.h.max(1) as f32);
    let x0 = rect.x as f32;
    let y0 = rect.y as f32;
    let x1 = rect.right() as f32;
    let y1 = rect.bottom() as f32;

    let (u0, v0, u1, v1) = match style {
        WallpaperStyle::Stretch => (
            (x0 - mx) / mw,
            (y0 - my) / mh,
            (x1 - mx) / mw,
            (y1 - my) / mh,
        ),
        WallpaperStyle::Fill
        | WallpaperStyle::Fit
        | WallpaperStyle::Center
        | WallpaperStyle::Span => {
            // 统一成「绘制区」：起点 + 实际绘制尺寸，再换算到归一化坐标。
            let (dx, dy, dw, dh) = match style {
                WallpaperStyle::Fill => {
                    let s = (mw / iw).max(mh / ih);
                    let (dw, dh) = (iw * s, ih * s);
                    (mx + (mw - dw) * 0.5, my + (mh - dh) * 0.5, dw, dh)
                }
                WallpaperStyle::Fit => {
                    let s = (mw / iw).min(mh / ih);
                    let (dw, dh) = (iw * s, ih * s);
                    (mx + (mw - dw) * 0.5, my + (mh - dh) * 0.5, dw, dh)
                }
                WallpaperStyle::Center => (mx + (mw - iw) * 0.5, my + (mh - ih) * 0.5, iw, ih),
                _ => {
                    let (uw, uh) = (union.w.max(1) as f32, union.h.max(1) as f32);
                    let s = (uw / iw).max(uh / ih);
                    let (dw, dh) = (iw * s, ih * s);
                    (
                        union.x as f32 + (uw - dw) * 0.5,
                        union.y as f32 + (uh - dh) * 0.5,
                        dw,
                        dh,
                    )
                }
            };
            (
                (x0 - dx) / dw,
                (y0 - dy) / dh,
                (x1 - dx) / dw,
                (y1 - dy) / dh,
            )
        }
        WallpaperStyle::Tile => {
            // 平铺以该屏左上角为锚点；跨越一整张图时直接取整张的平均（近似即可）。
            let span_x = (x1 - x0) / iw;
            let span_y = (y1 - y0) / ih;
            let fx = (x0 - mx).rem_euclid(iw) / iw;
            let fy = (y0 - my).rem_euclid(ih) / ih;
            if span_x >= 1.0 {
                (0.0, fy, 1.0, fy + span_y)
            } else if span_y >= 1.0 {
                (fx, 0.0, fx + span_x, 1.0)
            } else {
                (fx, fy, fx + span_x, fy + span_y)
            }
        }
    };

    let u0 = u0.max(0.0);
    let v0 = v0.max(0.0);
    let u1 = u1.min(1.0);
    let v1 = v1.min(1.0);
    (u1 > u0 && v1 > v0).then_some([u0, v0, u1, v1])
}

fn monitors_union(monitors: &[PxRect]) -> Option<PxRect> {
    let first = monitors.first()?;
    let (mut left, mut top) = (first.x, first.y);
    let (mut right, mut bottom) = (first.right(), first.bottom());
    for m in &monitors[1..] {
        left = left.min(m.x);
        top = top.min(m.y);
        right = right.max(m.right());
        bottom = bottom.max(m.bottom());
    }
    Some(PxRect {
        x: left,
        y: top,
        w: (right - left).max(1),
        h: (bottom - top).max(1),
    })
}

/// 矩形中心所在（或最近）的显示器；没有显示器信息时返回 `None`。
fn monitor_for(rect: PxRect, monitors: &[PxRect]) -> Option<PxRect> {
    if monitors.is_empty() {
        return None;
    }
    let cx = rect.x as f32 + rect.w as f32 * 0.5;
    let cy = rect.y as f32 + rect.h as f32 * 0.5;
    monitors
        .iter()
        .find(|m| {
            cx >= m.x as f32 && cx < m.right() as f32 && cy >= m.y as f32 && cy < m.bottom() as f32
        })
        .or_else(|| {
            monitors.iter().min_by(|a, b| {
                let da = (a.x as f32 + a.w as f32 * 0.5 - cx).powi(2)
                    + (a.y as f32 + a.h as f32 * 0.5 - cy).powi(2);
                let db = (b.x as f32 + b.w as f32 * 0.5 - cx).powi(2)
                    + (b.y as f32 + b.h as f32 * 0.5 - cy).powi(2);
                da.total_cmp(&db)
            })
        })
        .copied()
}

impl Snapshot {
    /// 采样屏幕矩形对应的壁纸区域，返回平均颜色/亮度/离散度。
    ///
    /// 采样步长按区域大小自适应（最多约 4096 个样本），拖动盒子时每帧重算也不卡。
    pub fn sample(&self, rect: PxRect, monitors: &[PxRect]) -> Option<RegionSample> {
        let uv = map_region_to_image(
            rect,
            self.style,
            (self.source_width, self.source_height),
            monitors,
        )?;
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 || self.rgba.len() < w * h * 4 {
            return None;
        }
        let x0 = ((uv[0] * w as f32).floor() as usize).min(w - 1);
        let y0 = ((uv[1] * h as f32).floor() as usize).min(h - 1);
        let x1 = ((uv[2] * w as f32).ceil() as usize).clamp(x0 + 1, w);
        let y1 = ((uv[3] * h as f32).ceil() as usize).clamp(y0 + 1, h);
        let area = (x1 - x0) * (y1 - y0);
        let step = ((area as f32 / 4096.0).sqrt().ceil() as usize).max(1);

        let (mut sr, mut sg, mut sb) = (0.0f64, 0.0f64, 0.0f64);
        let (mut sum, mut sum_sq, mut count) = (0.0f64, 0.0f64, 0.0f64);
        for y in (y0..y1).step_by(step) {
            let row = y * w;
            for x in (x0..x1).step_by(step) {
                let i = (row + x) * 4;
                let r = self.rgba[i] as f32 / 255.0;
                let g = self.rgba[i + 1] as f32 / 255.0;
                let b = self.rgba[i + 2] as f32 / 255.0;
                let luma = (0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)) as f64;
                sr += r as f64;
                sg += g as f64;
                sb += b as f64;
                sum += luma;
                sum_sq += luma * luma;
                count += 1.0;
            }
        }
        if count <= 0.0 {
            return None;
        }
        let mean = sum / count;
        let variance = (sum_sq / count - mean * mean).max(0.0);
        Some(RegionSample {
            rgb: [
                (sr / count) as f32,
                (sg / count) as f32,
                (sb / count) as f32,
            ],
            luma: mean as f32,
            spread: variance.sqrt() as f32,
        })
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> PxRect {
        PxRect { x, y, w, h }
    }

    #[test]
    fn style_parses_registry_strings() {
        assert_eq!(WallpaperStyle::parse("10", "0"), WallpaperStyle::Fill);
        assert_eq!(WallpaperStyle::parse("6", "0"), WallpaperStyle::Fit);
        assert_eq!(WallpaperStyle::parse("2", "0"), WallpaperStyle::Stretch);
        assert_eq!(WallpaperStyle::parse("0", "0"), WallpaperStyle::Center);
        assert_eq!(WallpaperStyle::parse("22", "0"), WallpaperStyle::Span);
        // 平铺只看 TileWallpaper，与 WallpaperStyle 无关。
        assert_eq!(WallpaperStyle::parse("10", "1"), WallpaperStyle::Tile);
        // 未知值按 Win10/11 默认「填充」。
        assert_eq!(WallpaperStyle::parse("", ""), WallpaperStyle::Fill);
    }

    #[test]
    fn stretch_maps_monitor_to_full_image() {
        let uv = map_region_to_image(
            rect(0, 0, 1920, 1080),
            WallpaperStyle::Stretch,
            (800, 600),
            &[rect(0, 0, 1920, 1080)],
        )
        .unwrap();
        assert!((uv[0] - 0.0).abs() < 1e-5 && (uv[1] - 0.0).abs() < 1e-5);
        assert!((uv[2] - 1.0).abs() < 1e-5 && (uv[3] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn fill_centers_wide_image_and_crops_sides() {
        // 屏 1920×1080，图 3000×1000（更宽）：填充后高度铺满，左右各裁掉一部分。
        let uv = map_region_to_image(
            rect(0, 0, 1920, 1080),
            WallpaperStyle::Fill,
            (3000, 1000),
            &[rect(0, 0, 1920, 1080)],
        )
        .unwrap();
        // 缩放 s = 1080/1000 = 1.08，绘制宽 3240 → 左裁 660px，占原图 660/3240。
        assert!((uv[0] - 660.0 / 3240.0).abs() < 1e-4);
        assert!((uv[2] - (660.0 + 1920.0) / 3240.0).abs() < 1e-4);
        assert!((uv[1] - 0.0).abs() < 1e-5 && (uv[3] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn fit_and_center_return_none_in_letterbox_area() {
        // 图 100×100 居中在 1920×1080 屏上：四周都是纯色留白。
        let monitors = [rect(0, 0, 1920, 1080)];
        assert!(map_region_to_image(
            rect(0, 0, 100, 100),
            WallpaperStyle::Center,
            (100, 100),
            &monitors
        )
        .is_none());
        // 居中区域本身能映射。
        let uv = map_region_to_image(
            rect(910, 490, 100, 100),
            WallpaperStyle::Center,
            (100, 100),
            &monitors,
        )
        .unwrap();
        assert!((uv[0] - 0.0).abs() < 1e-5 && (uv[2] - 1.0).abs() < 1e-5);
        // 适应（等比缩放）：图完整可见，角落仍在留白里。
        assert!(map_region_to_image(
            rect(0, 0, 100, 100),
            WallpaperStyle::Fit,
            (100, 100),
            &monitors
        )
        .is_none());
    }

    #[test]
    fn span_maps_each_monitor_to_its_slice() {
        let monitors = [rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)];
        // 跨屏图 3840×1080：左右两屏正好各占一半。
        let left = map_region_to_image(
            rect(0, 0, 1920, 1080),
            WallpaperStyle::Span,
            (3840, 1080),
            &monitors,
        )
        .unwrap();
        let right = map_region_to_image(
            rect(1920, 0, 1920, 1080),
            WallpaperStyle::Span,
            (3840, 1080),
            &monitors,
        )
        .unwrap();
        assert!((left[0] - 0.0).abs() < 1e-4 && (left[2] - 0.5).abs() < 1e-4);
        assert!((right[0] - 0.5).abs() < 1e-4 && (right[2] - 1.0).abs() < 1e-4);
    }

    #[test]
    fn tile_wraps_around_image() {
        // 100×100 的图平铺在屏上：x=150 落在第二块，归一化回到 0.5。
        let uv = map_region_to_image(
            rect(150, 0, 50, 50),
            WallpaperStyle::Tile,
            (100, 100),
            &[rect(0, 0, 1000, 800)],
        )
        .unwrap();
        assert!((uv[0] - 0.5).abs() < 1e-5);
        assert!((uv[2] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn sampling_averages_region_color() {
        // 2×1 图：左黑右白。Stretch 到 2×1 的屏上，左半区域应接近黑色。
        let snapshot = Snapshot {
            width: 2,
            height: 1,
            rgba: vec![0, 0, 0, 255, 255, 255, 255, 255],
            source_width: 2,
            source_height: 1,
            style: WallpaperStyle::Stretch,
            fingerprint: String::new(),
        };
        let monitors = [rect(0, 0, 2, 1)];
        let left = snapshot.sample(rect(0, 0, 1, 1), &monitors).unwrap();
        let right = snapshot.sample(rect(1, 0, 1, 1), &monitors).unwrap();
        assert!(left.luma < 1e-5 && left.rgb[0] < 1e-5);
        assert!(right.luma > 0.99 && right.rgb[0] > 0.99);
        assert!(left.spread < 1e-5);
    }

    #[test]
    fn blending_opaque_fill_ignores_wallpaper() {
        let sample = RegionSample {
            rgb: [0.0, 0.0, 0.0],
            luma: 0.0,
            spread: 0.3,
        };
        let opaque = sample.blend([255, 255, 255], 255);
        assert!(opaque.luma > 0.99);
        assert!(opaque.spread < 1e-5);
        // 完全透明时保留壁纸采样。
        let clear = sample.blend([255, 255, 255], 0);
        assert!(clear.luma < 1e-5);
        assert!((clear.spread - 0.3).abs() < 1e-6);
    }
}
