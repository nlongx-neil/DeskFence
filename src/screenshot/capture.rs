//! 屏幕捕获：GDI `BitBlt` 抓取物理像素，供截图 overlay 与文字识别使用。
//!
//! 只读取屏幕、不写盘；坐标一律使用虚拟屏幕物理像素，DPI 换算由调用方负责。

use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    GetMonitorInfoW, MonitorFromPoint, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST, SRCCOPY,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN,
};

use crate::platform::PxRect;

/// 一次屏幕捕获的 RGBA 图像（物理像素，每行 `width * 4` 字节）。
#[derive(Clone, Debug)]
pub struct Capture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Capture {
    /// 截取子区域（坐标以图像左上角为原点，物理像素）。
    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Option<Capture> {
        if w == 0 || h == 0 || x.saturating_add(w) > self.width || y.saturating_add(h) > self.height
        {
            return None;
        }
        let stride = self.width as usize * 4;
        let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
        for row in 0..h as usize {
            let start = (y as usize + row) * stride + x as usize * 4;
            rgba.extend_from_slice(&self.rgba[start..start + w as usize * 4]);
        }
        Some(Capture {
            width: w,
            height: h,
            rgba,
        })
    }
}

/// 光标所在显示器的完整矩形（含任务栏）与 DPI 缩放。
pub fn monitor_at_cursor() -> (PxRect, f32) {
    // SAFETY: 只读查询光标位置与显示器信息。
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let mut dx = 0u32;
            let mut dy = 0u32;
            let scale = if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok()
                && dx > 0
            {
                dx as f32 / 96.0
            } else {
                crate::platform::desktop::system_scale().max(1.0)
            };
            let r = info.rcMonitor;
            return (
                PxRect {
                    x: r.left,
                    y: r.top,
                    w: r.right - r.left,
                    h: r.bottom - r.top,
                },
                scale.max(1.0),
            );
        }
    }
    (
        virtual_screen(),
        crate::platform::desktop::system_scale().max(1.0),
    )
}

/// 主屏矩形（物理像素），`monitor_at_cursor` 失败时兜底。
pub fn virtual_screen() -> PxRect {
    // SAFETY: 只读查询系统度量。
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if w > 0 && h > 0 {
            return PxRect { x, y, w, h };
        }
    }
    PxRect {
        x: 0,
        y: 0,
        w: 1,
        h: 1,
    }
}

/// 光标所在显示器的**工作区**矩形（排除任务栏）与 DPI 缩放。
///
/// 截图覆盖层用它而不是整块显示器：窗口恰好铺满整屏时 DWM 会走全屏直出路径，
/// 透明通道失效变成整屏黑；同时全屏窗口会让任务栏自动隐藏、只露出一条边，
/// 看起来像桌面在抖。工作区尺寸本来就比屏幕小一圈，天然避开这两个问题。
pub fn work_area_at_cursor() -> (PxRect, f32) {
    // SAFETY: 只读查询光标位置与显示器信息。
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let mut dx = 0u32;
            let mut dy = 0u32;
            let scale = if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok()
                && dx > 0
            {
                dx as f32 / 96.0
            } else {
                crate::platform::desktop::system_scale().max(1.0)
            };
            let r = info.rcWork;
            if r.right > r.left && r.bottom > r.top {
                return (
                    PxRect {
                        x: r.left,
                        y: r.top,
                        w: r.right - r.left,
                        h: r.bottom - r.top,
                    },
                    scale.max(1.0),
                );
            }
        }
    }
    monitor_at_cursor()
}

/// 截取屏幕矩形（虚拟屏幕物理像素）。结果与 `rect.w/h` 一致。
pub fn capture_rect(rect: PxRect) -> anyhow::Result<Capture> {
    if rect.w <= 0 || rect.h <= 0 {
        anyhow::bail!("截图区域为空");
    }
    // SAFETY: 下方每个 GDI 句柄都在同一作用域内成对释放；失败分支提前返回前已释放。
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            anyhow::bail!("获取屏幕 DC 失败");
        }
        let mem = CreateCompatibleDC(Some(screen));
        if mem.is_invalid() {
            let _ = ReleaseDC(None, screen);
            anyhow::bail!("创建内存 DC 失败");
        }
        let bitmap = CreateCompatibleBitmap(screen, rect.w, rect.h);
        if bitmap.is_invalid() {
            let _ = DeleteDC(mem);
            let _ = ReleaseDC(None, screen);
            anyhow::bail!("创建兼容位图失败");
        }
        let old = SelectObject(mem, HGDIOBJ(bitmap.0));
        let blt = BitBlt(
            mem,
            0,
            0,
            rect.w,
            rect.h,
            Some(screen),
            rect.x,
            rect.y,
            SRCCOPY,
        );
        if let Err(e) = blt {
            let _ = SelectObject(mem, old);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(mem);
            let _ = ReleaseDC(None, screen);
            anyhow::bail!("BitBlt 失败: {e}");
        }

        // GetDIBits 要求位图未选入 DC，先恢复旧的选中对象。
        let _ = SelectObject(mem, old);
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: rect.w,
                biHeight: -rect.h, // 负值 = top-down，避免逐行翻转
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut rgba = vec![0u8; rect.w as usize * rect.h as usize * 4];
        let lines = GetDIBits(
            mem,
            bitmap,
            0,
            rect.h as u32,
            Some(rgba.as_mut_ptr().cast()),
            &mut bmi,
            DIB_RGB_COLORS,
        );

        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(mem);
        let _ = ReleaseDC(None, screen);

        if lines != rect.h {
            anyhow::bail!("读取像素失败（GetDIBits 返回 {lines}/{h}）", h = rect.h);
        }
        // GDI 给出 BGRA 且 alpha 恒为 0：交换红蓝通道并补不透明 alpha。
        for px in rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            px[3] = 255;
        }
        Ok(Capture {
            width: rect.w as u32,
            height: rect.h as u32,
            rgba,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Capture {
        Capture {
            width: 3,
            height: 2,
            rgba: vec![
                1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255, 13, 14, 15, 255, 16, 17,
                18, 255,
            ],
        }
    }

    #[test]
    fn crop_reads_expected_region() {
        let c = sample().crop(1, 1, 2, 1).unwrap();
        assert_eq!((c.width, c.height), (2, 1));
        assert_eq!(&c.rgba, &[13, 14, 15, 255, 16, 17, 18, 255]);
    }

    #[test]
    fn crop_rejects_out_of_bounds() {
        let c = sample();
        assert!(c.crop(2, 0, 2, 1).is_none());
        assert!(c.crop(0, 0, 0, 1).is_none());
    }

    /// 真实抓取当前光标所在显示器，验证 BitBlt + GetDIBits 链路。
    #[test]
    #[ignore = "需要真实桌面会话"]
    fn captures_monitor_under_cursor() {
        let (rect, scale) = monitor_at_cursor();
        assert!(rect.w > 0 && rect.h > 0, "显示器矩形应有效: {rect:?}");
        assert!(scale >= 1.0);
        let cap = capture_rect(rect).expect("屏幕捕获应成功");
        assert_eq!((cap.width, cap.height), (rect.w as u32, rect.h as u32));
        assert_eq!(cap.rgba.len(), cap.width as usize * cap.height as usize * 4);
        assert!(
            cap.rgba.chunks(4).all(|px| px[3] == 255),
            "alpha 应为不透明"
        );
    }
}
