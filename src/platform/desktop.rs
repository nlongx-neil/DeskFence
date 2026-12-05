//! 桌面层接管：隐藏/恢复系统桌面图标、虚拟屏幕与多显示器度量、系统深浅色。

use super::PxRect;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use windows::core::{w, Error, BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CombineRgn, CreateRectRgn, DeleteObject, EnumDisplayMonitors, GetMonitorInfoW,
    GetSysColor, GetWindowRgn, MonitorFromPoint, RedrawWindow, SetWindowRgn, HDC, HMONITOR, HRGN,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, NULLREGION, RDW_ALLCHILDREN, RDW_INTERNALPAINT,
    RDW_INVALIDATE, RGN_OR, SYS_COLOR_INDEX,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForSystem, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_UPDATEDIR, SHCNF_PATHW};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, FindWindowExW, FindWindowW, GetAncestor, GetClassNameW,
    GetForegroundWindow, GetGUIThreadInfo, GetParent, GetShellWindow, GetSystemMetrics, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, GUITHREADINFO, IsIconic,
    IsWindow, IsWindowVisible, PostMessageW, SendMessageW, SetParent,
    SetWindowLongPtrW,
    SetWindowPos, ShowWindow, SystemParametersInfoW, GA_ROOT, GWL_EXSTYLE, GWL_STYLE, GW_HWNDNEXT,
    GW_HWNDPREV, GW_OWNER, HWND_NOTOPMOST, HWND_TOP, MONITORINFOF_PRIMARY, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SPI_GETHIGHCONTRAST,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, WM_COMMAND, WS_CAPTION, WS_CHILD, WS_EX_APPWINDOW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP,
    WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE,
};

/// `COLOR_WINDOWTEXT`（WM_SYSCOLOR 索引 8）。
const COLOR_WINDOWTEXT: SYS_COLOR_INDEX = SYS_COLOR_INDEX(8);
/// `HCF_HIGHCONTRASTON`。
const HCF_HIGHCONTRASTON: u32 = 0x0000_0001;

/// 虚拟屏幕（包含所有显示器的物理像素矩形）。
pub fn virtual_screen() -> PxRect {
    // SAFETY: GetSystemMetrics 为只读查询，无指针参数。
    unsafe {
        PxRect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

/// 所有显示器（含任务栏区域）的物理像素矩形。
pub fn monitors() -> Vec<PxRect> {
    unsafe extern "system" fn cb(
        monitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut windows::Win32::Foundation::RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: data 由调用方传入指向 Vec<PxRect> 的有效指针，调用期间有效。
        let out = unsafe { &mut *(data.0 as *mut Vec<PxRect>) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: monitor 由系统回调提供，info 为栈上有效结构。
        if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            out.push(PxRect {
                x: info.rcMonitor.left,
                y: info.rcMonitor.top,
                w: info.rcMonitor.right - info.rcMonitor.left,
                h: info.rcMonitor.bottom - info.rcMonitor.top,
            });
        }
        TRUE
    }

    let mut out: Vec<PxRect> = Vec::new();
    let data = LPARAM(&mut out as *mut Vec<PxRect> as isize);
    // SAFETY: 回调在调用期间有效，data 指向栈上 Vec。
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), data);
    }
    if out.is_empty() {
        out.push(virtual_screen());
    }
    out
}

/// 判断某个物理像素点所在显示器的矩形。
pub fn monitor_at(x: i32, y: i32) -> PxRect {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: 查询接口，参数为有效结构指针。
    unsafe {
        let hmon = MonitorFromPoint(
            windows::Win32::Foundation::POINT { x, y },
            MONITOR_DEFAULTTONEAREST,
        );
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            return PxRect {
                x: info.rcMonitor.left,
                y: info.rcMonitor.top,
                w: info.rcMonitor.right - info.rcMonitor.left,
                h: info.rcMonitor.bottom - info.rcMonitor.top,
            };
        }
    }
    virtual_screen()
}

/// 各显示器的工作区（不含任务栏等系统保留区域），物理像素。
pub fn monitor_work_areas() -> Vec<PxRect> {
    unsafe extern "system" fn cb(
        monitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: data 由调用方传入指向 Vec<PxRect> 的有效指针，调用期间有效。
        let out = unsafe { &mut *(data.0 as *mut Vec<PxRect>) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: monitor 由系统回调提供，info 为栈上有效结构。
        if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            let work = info.rcWork;
            out.push(PxRect {
                x: work.left,
                y: work.top,
                w: work.right - work.left,
                h: work.bottom - work.top,
            });
        }
        TRUE
    }

    let mut out: Vec<PxRect> = Vec::new();
    let data = LPARAM(&mut out as *mut Vec<PxRect> as isize);
    // SAFETY: 回调在调用期间有效，data 指向栈上 Vec。
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), data);
    }
    if out.is_empty() {
        out.push(virtual_screen());
    }
    out
}

/// 所有显示器工作区的并集包围盒（单显示器时等于 `rcWork`，即排除任务栏）。
pub fn work_area() -> PxRect {
    let areas = monitor_work_areas();
    let mut left = i32::MAX;
    let mut top = i32::MAX;
    let mut right = i32::MIN;
    let mut bottom = i32::MIN;
    for a in &areas {
        left = left.min(a.x);
        top = top.min(a.y);
        right = right.max(a.right());
        bottom = bottom.max(a.bottom());
    }
    PxRect {
        x: left,
        y: top,
        w: right - left,
        h: bottom - top,
    }
}

/// 高对比度开启时返回系统「窗口文字」色（`COLORREF`），否则 `None`。
///
/// 高对比度下按钮/文字的描边必须换成系统色才能分辨边界（不扩成整套主题）。
pub fn high_contrast_border() -> Option<u32> {
    // SPI_GETHIGHCONTRAST 需要 HIGHCONTRASTW，本 crate 版本没导出该结构，
    // 这里按 ABI 自己声明（cbSize / dwFlags / lpszDefaultScheme）。
    #[repr(C)]
    struct HighContrastW {
        cb_size: u32,
        flags: u32,
        default_scheme: *const u16,
    }
    let mut hc = HighContrastW {
        cb_size: std::mem::size_of::<HighContrastW>() as u32,
        flags: 0,
        default_scheme: std::ptr::null(),
    };
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cb_size,
            Some(&mut hc as *mut _ as *mut core::ffi::c_void),
            Default::default(),
        )
    };
    if ok.is_err() || hc.flags & HCF_HIGHCONTRASTON == 0 {
        return None;
    }
    // SAFETY: GetSysColor 无指针参数。
    Some(unsafe { GetSysColor(COLOR_WINDOWTEXT) })
}

/// 鼠标指针所在显示器的工作区（不含任务栏），物理像素。
/// 新建盒子默认停靠"当前屏"，因此以光标位置判定目标显示器。
pub fn cursor_work_area() -> PxRect {
    let mut pt = windows::Win32::Foundation::POINT::default();
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: 只读查询光标位置与显示器信息，结构均为栈上有效对象。
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            let work = info.rcWork;
            let rect = PxRect {
                x: work.left,
                y: work.top,
                w: work.right - work.left,
                h: work.bottom - work.top,
            };
            if work_area_valid(rect) {
                return rect;
            }
            // 拔屏瞬间 `rcWork` 可能是空矩形（方案 §5）：拿它定位会把岛放到屏外。
            log::warn!("光标所在屏的工作区为空矩形，回退主屏工作区");
        }
    }
    primary_work_area()
}

/// 工作区是否可用于定位（宽高都为正）。
fn work_area_valid(rect: PxRect) -> bool {
    rect.w > 0 && rect.h > 0
}

/// 主显示器的工作区（不含任务栏），物理像素。
pub fn primary_work_area() -> PxRect {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: 查询接口，参数为有效结构指针。
    unsafe {
        let hmon = MonitorFromPoint(
            windows::Win32::Foundation::POINT { x: 0, y: 0 },
            MONITOR_DEFAULTTONEAREST,
        );
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            let work = info.rcWork;
            let rect = PxRect {
                x: work.left,
                y: work.top,
                w: work.right - work.left,
                h: work.bottom - work.top,
            };
            if work_area_valid(rect) {
                return rect;
            }
        }
    }
    work_area()
}

/// 单块显示器的信息：工作区（物理像素）、有效 DPI 缩放、是否主屏。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorInfo {
    pub work: PxRect,
    pub scale: f32,
    pub primary: bool,
}

/// 枚举所有显示器，并读取每块屏幕各自的有效 DPI 缩放（非系统全局缩放）。
pub fn monitor_infos() -> Vec<MonitorInfo> {
    unsafe extern "system" fn cb(
        monitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: data 由调用方传入指向 Vec<MonitorInfo> 的有效指针，调用期间有效。
        let out = unsafe { &mut *(data.0 as *mut Vec<MonitorInfo>) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: monitor 由系统回调提供，info 为栈上有效结构。
        if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            let (mut dx, mut dy) = (0u32, 0u32);
            // SAFETY: 只读查询；失败时回落系统缩放。
            let scale = if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }
                .is_ok()
                && dx > 0
            {
                dx as f32 / 96.0
            } else {
                system_scale().max(1.0)
            };
            let work = info.rcWork;
            out.push(MonitorInfo {
                work: PxRect {
                    x: work.left,
                    y: work.top,
                    w: work.right - work.left,
                    h: work.bottom - work.top,
                },
                scale: scale.max(1.0),
                primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }
        TRUE
    }

    let mut out: Vec<MonitorInfo> = Vec::new();
    let data = LPARAM(&mut out as *mut Vec<MonitorInfo> as isize);
    // SAFETY: 回调在调用期间有效，data 指向栈上 Vec。
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), data);
    }
    if out.is_empty() {
        out.push(MonitorInfo {
            work: work_area(),
            scale: system_scale().max(1.0),
            primary: true,
        });
    }
    out
}

/// 物理点所在显示器的工作区；用于把盒子/图标归属到某块屏幕。
pub fn monitor_at_info(monitors: &[MonitorInfo], x: f32, y: f32) -> Option<MonitorInfo> {
    let inside = |m: &&MonitorInfo| {
        x >= m.work.x as f32
            && x <= m.work.right() as f32
            && y >= m.work.y as f32
            && y <= m.work.bottom() as f32
    };
    if let Some(m) = monitors.iter().find(inside) {
        return Some(*m);
    }
    // 点落在显示器缝隙（L 形工作区）时取最近中心，避免缩放回落到错误值。
    monitors.iter().copied().min_by(|a, b| {
        let da = (a.work.x as f32 + a.work.w as f32 * 0.5 - x).powi(2)
            + (a.work.y as f32 + a.work.h as f32 * 0.5 - y).powi(2);
        let db = (b.work.x as f32 + b.work.w as f32 * 0.5 - x).powi(2)
            + (b.work.y as f32 + b.work.h as f32 * 0.5 - y).powi(2);
        da.total_cmp(&db)
    })
}

/// 物理点所在的显示器缩放；找不到时返回 1.0。
pub fn scale_at(monitors: &[MonitorInfo], x: f32, y: f32) -> f32 {
    monitor_at_info(monitors, x, y)
        .map(|m| m.scale)
        .unwrap_or(1.0)
}

/// 矩形中心点所在的显示器（盒子跨屏时按中心点归属，方案 §5）。
///
/// 盒子几何以物理像素存储，中心点即盒子在桌面上的视觉中心：
/// 一半在左屏、一半在右屏时，取中心落在的那块屏。
pub fn monitor_at_rect(monitors: &[MonitorInfo], rect: PxRect) -> Option<MonitorInfo> {
    let cx = rect.x as f32 + rect.w as f32 * 0.5;
    let cy = rect.y as f32 + rect.h as f32 * 0.5;
    monitor_at_info(monitors, cx, cy)
}

/// 主显示器缩放。
pub fn primary_scale(monitors: &[MonitorInfo]) -> f32 {
    monitors
        .iter()
        .find(|m| m.primary)
        .map(|m| m.scale)
        .unwrap_or_else(|| system_scale().max(1.0))
}

/// 把叠加层窗口的可见区域裁剪为"各显示器工作区的并集"，从而绝不覆盖任务栏。
///
/// 单一窗口矩形无法表示 L 形工作区（多显示器且任务栏只在某块屏上），
/// 因此这里用 `SetWindowRgn`（区域支持多个矩形）。裁剪对 topmost 状态同样生效，
/// `Win+D` 置顶期间任务栏也不会被盖住。
///
/// 返回 `false` 表示窗口尚未移动到预期工作区原点（例如显示器切换后位置命令
/// 还未生效），调用方应稍后重试；此时不会写入基于旧原点的错误区域。
/// 上一次写入的盒子区域签名。`apply_work_region` / `set_empty_region` 会把窗口
/// 区域改成整块工作区或空区域，必须让签名失效，否则 UI 线程会误以为盒子区域
/// 仍在生效而跳过裁剪，造成叠加层整屏挡住点击。
static REGION_SIG: AtomicU64 = AtomicU64::new(u64::MAX);

pub fn apply_work_region() -> bool {
    let Some(hwnd) = overlay_hwnd() else {
        return false;
    };
    let expected = work_area();
    let mut rect = RECT::default();
    // SAFETY: hwnd 来自本进程窗口查询，rect 为栈上有效结构。
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return false;
    }
    if (rect.left - expected.x).abs() > 2 || (rect.top - expected.y).abs() > 2 {
        return false;
    }
    let areas = monitor_work_areas();
    let mut region: Option<HRGN> = None;
    for area in &areas {
        // 窗口无边框，客户区原点即窗口矩形左上角；区域坐标需换算到客户区。
        // SAFETY: CreateRectRgn 为纯创建调用，参数为普通整数。
        let r = unsafe {
            CreateRectRgn(
                area.x - rect.left,
                area.y - rect.top,
                area.right() - rect.left,
                area.bottom() - rect.top,
            )
        };
        if r.is_invalid() {
            continue;
        }
        match region {
            // SAFETY: 两个区域句柄均有效；合并后释放临时区域。
            Some(dst) => {
                let _ = unsafe { CombineRgn(Some(dst), Some(dst), Some(r), RGN_OR) };
                let _ = unsafe { DeleteObject(r.into()) };
            }
            None => region = Some(r),
        }
    }
    let Some(region) = region else {
        log::warn!("无法为叠加层创建任何工作区区域: {}", Error::from_thread());
        return false;
    };
    // SAFETY: hwnd 为本进程窗口；成功后区域所有权移交系统，失败时由本函数释放。
    let ok = unsafe { SetWindowRgn(hwnd, Some(region), true) } != 0;
    if ok {
        REGION_SIG.store(u64::MAX, Ordering::Relaxed);
        log::info!(
            "叠加层已按工作区裁剪（排除任务栏），共 {} 块显示器工作区",
            areas.len()
        );
    } else {
        let _ = unsafe { DeleteObject(region.into()) };
        log::warn!("按工作区裁剪叠加层失败: {}", Error::from_thread());
    }
    ok
}

/// 由工作区矩形与非客户区偏移推算"客户区正好覆盖工作区"时的窗口矩形。
///
/// `dx/dy` 是客户区原点相对窗口矩形左上角的偏移（正常窗口为 0；带 1px 上边框的
/// 窗口为 0/1）。返回值已把窗口反向平移同样的偏移，并补足尺寸。
fn client_aligned_rect(area: &PxRect, dx: i32, dy: i32) -> (i32, i32, i32, i32) {
    (area.x - dx, area.y - dy, area.w + dx, area.h + dy)
}

/// 让叠加层的**客户区**原点与工作区原点重合。
///
/// 根因（实测）：winit 在本机创建的叠加层残留 `WS_CAPTION`（style=0x16CB0000），
/// Windows 因此保留 1px 非客户区上边框并把客户区整体下移 1px：
/// - 屏幕最顶行露出 DWM 边框色（浅色下 #E4E6F3），即"屏幕顶端一条白线"；
/// - egui 内容整体下移 1px，贴顶的盒子边框也落在第 2 行。
///
/// `DwmSetWindowAttribute(DWMWA_BORDER_COLOR)` 与改成 `WS_POPUP` 在本机均无效，
/// 因此改为**测量真实偏移再反向补偿**：把窗口上移 1px、加高 1px，客户区正好从
/// 屏幕顶端开始，边框线被推到屏幕外，工作区区域裁剪也随之排除该行。
///
/// 返回 `false` 表示已经对齐或无法测量（保持原状）。
pub fn align_overlay_client() -> bool {
    let Some(hwnd) = overlay_hwnd() else {
        return false;
    };
    let mut rect = RECT::default();
    // SAFETY: hwnd 为本进程窗口；rect 为栈上有效结构。
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return false;
    }
    let mut origin = POINT { x: 0, y: 0 };
    // SAFETY: 只读坐标换算，point 为栈上有效结构。
    if !unsafe { ClientToScreen(hwnd, &mut origin) }.as_bool() {
        return false;
    }
    let dx = origin.x - rect.left;
    let dy = origin.y - rect.top;
    if dx == 0 && dy == 0 {
        return false;
    }
    let area = work_area();
    let (want_x, want_y, want_w, want_h) = client_aligned_rect(&area, dx, dy);
    if rect.left == want_x
        && rect.top == want_y
        && rect.right - rect.left == want_w
        && rect.bottom - rect.top == want_h
    {
        return false;
    }
    // SAFETY: hwnd 为本进程窗口；只移动/改尺寸，不改变 z 序与激活状态。
    let ok = unsafe {
        SetWindowPos(
            hwnd,
            None,
            want_x,
            want_y,
            want_w,
            want_h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    }
    .is_ok();
    if !ok {
        log::warn!("校正叠加层客户区偏移失败: {}", Error::from_thread());
        return false;
    }
    log::info!(
        "叠加层客户区偏移已校正：非客户区偏移 ({dx},{dy})，窗口改为 ({want_x},{want_y}) {want_w}x{want_h}"
    );
    // 区域坐标相对窗口矩形计算；窗口动了必须重算，否则会露出工作区外的一条。
    let _ = apply_work_region();
    true
}

/// 把叠加层区域设置成若干物理矩形（盒子、时钟、倒计时、拖动残影等）。
///
/// 区域坐标需换算成窗口客户区坐标；矩形列表与上次一致时直接返回，避免每帧
/// 触发 `SetWindowRgn` 造成重绘抖动。
pub fn set_overlay_regions(rects: &[PxRect], origin: (i32, i32)) -> bool {
    let mut sig: u64 = 0xcbf29ce484222325;
    for r in rects {
        for v in [r.x, r.y, r.w, r.h] {
            sig ^= u64::from(v as u32);
            sig = sig.wrapping_mul(0x100000001b3);
        }
    }
    sig ^= u64::from(origin.0 as u32) << 32 ^ u64::from(origin.1 as u32);
    if sig == REGION_SIG.load(Ordering::Relaxed) {
        return true;
    }
    if rects.is_empty() {
        let ok = set_empty_region();
        if ok {
            REGION_SIG.store(sig, Ordering::Relaxed);
        }
        return ok;
    }
    let Some(hwnd) = overlay_hwnd() else {
        return false;
    };
    let mut region: Option<HRGN> = None;
    for r in rects {
        let rr = unsafe {
            CreateRectRgn(
                r.x - origin.0,
                r.y - origin.1,
                r.right() - origin.0,
                r.bottom() - origin.1,
            )
        };
        if rr.is_invalid() {
            continue;
        }
        match region {
            Some(dst) => {
                let _ = unsafe { CombineRgn(Some(dst), Some(dst), Some(rr), RGN_OR) };
                let _ = unsafe { DeleteObject(rr.into()) };
            }
            None => region = Some(rr),
        }
    }
    let Some(region) = region else {
        return false;
    };
    // SAFETY: hwnd 为本进程窗口；成功后区域所有权移交系统，失败时由本函数释放。
    let ok = unsafe { SetWindowRgn(hwnd, Some(region), true) } != 0;
    if ok {
        REGION_SIG.store(sig, Ordering::Relaxed);
    } else {
        let _ = unsafe { DeleteObject(region.into()) };
        log::warn!("裁剪桌面子窗口区域失败: {}", Error::from_thread());
    }
    ok
}

/// 桌面图标列表视图（`SysListView32`）；找不到说明 Explorer 尚未就绪。
pub fn desktop_icon_listview() -> Option<HWND> {
    let def = find_def_view()?;
    unsafe { FindWindowExW(Some(def), None, w!("SysListView32"), PCWSTR::null()).ok() }
}

/// 把叠加层窗口区域裁成空（0×0）：视觉上等同隐藏、不拦截鼠标，但窗口仍处于
/// 可见状态，能继续接收重绘与托盘事件。
///
/// 不能用 `ViewportCommand::Visible(false)`：窗口一旦真正隐藏，winit 往往不再派发
/// 重绘，托盘里的"显示叠加层 / 退出"事件就再也处理不到，表现为点了没反应。
pub fn set_empty_region() -> bool {
    let Some(hwnd) = overlay_hwnd() else {
        return false;
    };
    // SAFETY: CreateRectRgn 为纯创建调用；空区域使窗口不可见且不参与命中测试。
    let region = unsafe { CreateRectRgn(0, 0, 0, 0) };
    if region.is_invalid() {
        log::warn!("创建空区域失败: {}", Error::from_thread());
        return false;
    }
    // SAFETY: hwnd 为本进程窗口；成功后区域所有权移交系统，失败时由本函数释放。
    let ok = unsafe { SetWindowRgn(hwnd, Some(region), true) } != 0;
    if ok {
        REGION_SIG.store(u64::MAX, Ordering::Relaxed);
        log::info!("叠加层已隐藏（区域裁空，窗口仍保留以接收托盘事件）");
    } else {
        let _ = unsafe { DeleteObject(region.into()) };
        log::warn!("清空叠加层区域失败: {}", Error::from_thread());
    }
    ok
}

/// 系统 DPI 缩放比例（1.0 = 96 DPI）。
pub fn system_scale() -> f32 {
    // SAFETY: 只读查询。
    let dpi = unsafe { GetDpiForSystem() };
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

/// 读取系统是否使用深色主题（注册表 AppsUseLightTheme == 0）。
pub fn system_is_dark() -> bool {
    let mut value: u32 = 1;
    let mut size = std::mem::size_of::<u32>() as u32;
    let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let name = w!("AppsUseLightTheme");
    // SAFETY: 输出缓冲区为有效栈上内存，长度正确。
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    ok.is_ok() && value == 0
}

/// 找到承载桌面图标的 `SHELLDLL_DefView` 窗口。
fn find_def_view() -> Option<HWND> {
    unsafe {
        // 1) Progman 直接子窗口（经典布局）
        if let Ok(progman) = FindWindowW(w!("Progman"), PCWSTR::null()) {
            if let Ok(def) =
                FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), PCWSTR::null())
            {
                return Some(def);
            }
        }

        // 2) 遍历所有顶层窗口，查找 WorkerW / Progman 下的 DefView
        struct FindCtx {
            found: Option<HWND>,
        }
        unsafe extern "system" fn cb(hwnd: HWND, data: LPARAM) -> BOOL {
            // SAFETY: data 指向 FindCtx，调用期间有效。
            let ctx = unsafe { &mut *(data.0 as *mut FindCtx) };
            let mut buf = [0u16; 128];
            // SAFETY: buf 长度正确，hwnd 由系统提供。
            let n = unsafe { GetClassNameW(hwnd, &mut buf) };
            if n <= 0 {
                return TRUE;
            }
            let class = String::from_utf16_lossy(&buf[..n as usize]);
            if class == "Progman" || class == "WorkerW" {
                // SAFETY: hwnd 有效。
                if let Ok(def) = unsafe {
                    FindWindowExW(Some(hwnd), None, w!("SHELLDLL_DefView"), PCWSTR::null())
                } {
                    ctx.found = Some(def);
                    return BOOL(0);
                }
            }
            TRUE
        }

        let mut ctx = FindCtx { found: None };
        let data = LPARAM(&mut ctx as *mut FindCtx as isize);
        let _ = EnumWindows(Some(cb), data);
        if ctx.found.is_some() {
            return ctx.found;
        }

        // 3) 退化：全局搜索 DefView 顶层窗口
        FindWindowW(w!("SHELLDLL_DefView"), PCWSTR::null()).ok()
    }
}

/// 真正绘制桌面图标的列表控件类名（`SHELLDLL_DefView` 的子窗口）。
const ICON_VIEW_CLASS: &str = "SysListView32";

/// 是否是可以安全隐藏的图标列表控件。
///
/// **不能**把 `SHELLDLL_DefView` 当图标层隐藏：在部分 Windows 版本（实测 10.0.26300）
/// 壁纸同样由该窗口绘制，隐藏它会让整张壁纸变成纯色（用户看到的是"壁纸变黑"）。
fn is_icon_list_class(class: &str) -> bool {
    class.eq_ignore_ascii_case(ICON_VIEW_CLASS)
}

/// 在 `SHELLDLL_DefView` 的后代窗口里定位图标列表控件。
///
/// 只隐藏这个子窗口，`DefView` 本身保持可见，壁纸不会被一起隐藏。
fn find_icon_view(def: HWND) -> Option<HWND> {
    struct Ctx {
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: data 指向 Ctx，枚举期间有效。
        let ctx = unsafe { &mut *(data.0 as *mut Ctx) };
        let mut buf = [0u16; 128];
        // SAFETY: buf 长度正确，hwnd 由系统提供。
        let n = unsafe { GetClassNameW(hwnd, &mut buf) };
        if n > 0 && is_icon_list_class(&String::from_utf16_lossy(&buf[..n as usize])) {
            ctx.found = Some(hwnd);
            return BOOL(0);
        }
        TRUE
    }

    let mut ctx = Ctx { found: None };
    let data = LPARAM(&mut ctx as *mut Ctx as isize);
    // SAFETY: 回调签名与 EnumChildWindows 约定一致，data 在调用期间有效。
    let _ = unsafe { EnumChildWindows(Some(def), Some(cb), data) };
    ctx.found
}

/// 是否存在指定类名的顶层窗口（Progman / WorkerW / 任务栏）。
fn has_top_level_class(name: &str) -> bool {
    struct Ctx<'a> {
        name: &'a str,
        found: bool,
    }
    unsafe extern "system" fn cb(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: data 指向 Ctx，调用期间有效。
        let ctx = unsafe { &mut *(data.0 as *mut Ctx) };
        let mut buf = [0u16; 128];
        // SAFETY: buf 长度正确，hwnd 由系统提供。
        let n = unsafe { GetClassNameW(hwnd, &mut buf) };
        if n > 0 && String::from_utf16_lossy(&buf[..n as usize]).eq_ignore_ascii_case(ctx.name) {
            ctx.found = true;
            return BOOL(0);
        }
        TRUE
    }
    let mut ctx = Ctx { name, found: false };
    let data = LPARAM(&mut ctx as *mut Ctx as isize);
    // SAFETY: 回调与 ctx 在调用期间有效。
    unsafe {
        let _ = EnumWindows(Some(cb), data);
    }
    ctx.found
}

/// 桌面就绪探测结果：登录早期这些组件会逐个出现。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DesktopReadiness {
    /// shell 窗口（`GetShellWindow`）已创建：资源管理器主进程已就绪。
    pub shell: bool,
    /// Progman 存在（经典桌面宿主）。
    pub progman: bool,
    /// WorkerW 存在（Win10+ 壁纸/图标层宿主）。
    pub workerw: bool,
    /// 承载图标的 `SHELLDLL_DefView` 可定位。
    pub def_view: bool,
    /// 任务栏 `Shell_TrayWnd` 已创建。
    pub taskbar: bool,
}

impl DesktopReadiness {
    /// 是否值得接管桌面：图标层、任务栏、shell 都存在，且 Progman/WorkerW 至少一个。
    pub fn ready(&self) -> bool {
        self.shell && self.def_view && self.taskbar && (self.progman || self.workerw)
    }

    pub fn summary(&self) -> String {
        format!(
            "shell={} progman={} workerw={} defview={} taskbar={}",
            self.shell, self.progman, self.workerw, self.def_view, self.taskbar
        )
    }
}

/// 探测桌面是否已就绪；单次探测只反映瞬时状态，调用方应连续多次采样。
pub fn desktop_ready() -> DesktopReadiness {
    // SAFETY: 全部为只读窗口查询。
    unsafe {
        DesktopReadiness {
            shell: GetShellWindow() != HWND::default(),
            progman: FindWindowW(w!("Progman"), PCWSTR::null()).is_ok(),
            workerw: has_top_level_class("WorkerW"),
            def_view: find_def_view().is_some(),
            taskbar: FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).is_ok(),
        }
    }
}

/// 叠加层窗口标题（`main.rs` 创建视口时使用，层级调整时按标题查找窗口）。
pub const OVERLAY_TITLE: &str = "DeskNeat 桌面整理层";

/// 「未找到叠加层窗口」是否已记录过（避免 100ms 巡检刷屏）。
static OVERLAY_MISSING_LOGGED: AtomicBool = AtomicBool::new(false);

/// 是否正处于「临时接收键盘输入」状态（待办/重命名行内编辑）。
///
/// 叠加层始终是 `WS_EX_NOACTIVATE`，从不激活窗口；编辑开始时与普通点击一样，
/// 通过 [`claim_keyboard_from_click`] 共享前台线程的输入焦点，z 序全程不变。
static TEXT_INPUT_ACTIVE: AtomicBool = AtomicBool::new(false);

/// 叠加层接管键盘时的「前台线程 + 恢复焦点」记录。
struct KeyboardClaim {
    /// 接管时的前台窗口（保持前台，不激活、不改变 z 序）。
    fg: isize,
    fg_tid: u32,
    our_tid: u32,
    /// 是否通过 `AttachThreadInput` 与前台线程共享了输入队列。
    attached: bool,
    /// 前台窗口原来的焦点窗口，归还键盘时恢复。
    restore_focus: Option<isize>,
}

static CLAIM: Mutex<Option<KeyboardClaim>> = Mutex::new(None);
/// 键盘钩子使用的快速判定：叠加层当前是否真的持有键盘焦点。
static CLAIM_ACTIVE: AtomicBool = AtomicBool::new(false);
static CLAIM_OVERLAY: AtomicIsize = AtomicIsize::new(0);
static CLAIM_FG: AtomicIsize = AtomicIsize::new(0);
static CLAIM_FG_TID: AtomicU32 = AtomicU32::new(0);
/// 发起接管的 UI 线程（用于在实际焦点窗口上校验，而不是只信 active 标志）。
static CLAIM_OUR_TID: AtomicU32 = AtomicU32::new(0);

fn lock_claim() -> std::sync::MutexGuard<'static, Option<KeyboardClaim>> {
    CLAIM.lock().unwrap_or_else(|e| e.into_inner())
}

/// 读取某个线程输入队列当前的焦点窗口。
fn gui_focus_of_thread(tid: u32) -> Option<HWND> {
    if tid == 0 {
        return None;
    }
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: info 为栈上有效结构，tid 由系统查询得到。
    if unsafe { GetGUIThreadInfo(tid, &mut info) }.is_ok() && !info.hwndFocus.0.is_null() {
        Some(info.hwndFocus)
    } else {
        None
    }
}

/// 叠加层当前是否真的持有键盘焦点（键盘钩子据此接管空格等按键）。
///
/// 两种成立情形：① 前台已切到叠加层（`SetFocus` 激活了它）；② 前台仍是点击前的
/// 应用，但共享输入队列的焦点已被交接到叠加层。
pub fn overlay_has_keyboard() -> bool {
    if !CLAIM_ACTIVE.load(Ordering::SeqCst) {
        return false;
    }
    // SAFETY: 只读查询前台窗口。
    let fg = unsafe { GetForegroundWindow() };
    let overlay = CLAIM_OVERLAY.load(Ordering::SeqCst);
    if overlay == 0 {
        return false;
    }
    let overlay = HWND(overlay as *mut core::ffi::c_void);
    // 不能只看 `fg == overlay` 就认定键盘可用：WS_EX_NOACTIVATE 叠加层被系统
    // 顺手塞成前台时，输入焦点仍可能停在已销毁的外部窗口上（最后一个窗口关闭
    // 的典型情形）。必须再确认输入队列的焦点确实落在叠加层。
    if unsafe { GetForegroundWindow() } == overlay {
        if focus_is_overlay(overlay) {
            return true;
        }
        // 前台是叠加层但焦点不在：让 refresh 判定失效并触发重新接管。
        return false;
    }
    if fg.0 as isize != CLAIM_FG.load(Ordering::SeqCst) {
        return false;
    }
    gui_focus_of_thread(CLAIM_FG_TID.load(Ordering::SeqCst))
        .map(|h| h == overlay)
        .unwrap_or(false)
}

/// 当前线程输入队列的焦点是否在叠加层上。
fn focus_is_overlay(overlay: HWND) -> bool {
    // SAFETY: GetFocus 只读查询本线程输入队列。
    if unsafe { GetFocus() } == overlay {
        return true;
    }
    let our_tid = CLAIM_OUR_TID.load(Ordering::SeqCst);
    if our_tid != 0 && gui_focus_of_thread(our_tid).is_some_and(|h| h == overlay) {
        return true;
    }
    let fg_tid = CLAIM_FG_TID.load(Ordering::SeqCst);
    fg_tid != 0 && gui_focus_of_thread(fg_tid).is_some_and(|h| h == overlay)
}

/// 点击整理层后接管键盘焦点，并在同一消息内把叠加层放回“桌面之上、普通窗口之下”。
///
/// `SetFocus` 的文档行为是“同时激活接收焦点的窗口”（"It also activates either the
/// window that receives the focus or the parent of the window that receives the focus"），
/// 因此叠加层会被系统抬到普通窗口层最顶并短暂压住其它前台应用。这里在激活后立刻
/// 用 `place_overlay_above_desktop` 把它插回桌面宿主之上——焦点/键盘归属不变，
/// 但视觉层级恢复为“应用之下”，不再遮挡。
pub fn claim_keyboard_from_click() {
    let Some(overlay) = overlay_hwnd() else {
        log::warn!("接管键盘失败：找不到叠加层窗口");
        return;
    };
    // SAFETY: 只读查询前台窗口。
    let fg = unsafe { GetForegroundWindow() };
    let active = CLAIM_ACTIVE.load(Ordering::SeqCst);
    let verified = overlay_has_keyboard();
    log::info!(
        "[claim] 请求接管：前台=0x{:x} active={active} verified={verified} 前台是叠加层={}",
        fg.0 as isize,
        fg == overlay
    );
    if active {
        // 已接管且仍然有效：叠加层就在前台，或共享输入队列的焦点仍在叠加层。
        // 这里必须“原地续期”，绝不能先 release_keyboard_claim()——归还会把焦点
        // 交回应用，而带 WS_EX_NOACTIVATE 的叠加层随后无法把前台抢回来，下一帧
        // refresh 就会判定失效再次归还，表现为“点一次切换一次”的焦点交替。
        if fg == overlay || verified {
            // SAFETY: overlay 为本进程窗口；SetFocus 失败时下面会校验并回退。
            unsafe {
                let _ = SetFocus(Some(overlay));
            }
            CLAIM_OVERLAY.store(overlay.0 as isize, Ordering::SeqCst);
            CLAIM_OUR_TID.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
            if focus_is_overlay(overlay) {
                CLAIM_ACTIVE.store(true, Ordering::SeqCst);
                restore_layer_after_activation(overlay);
                log::info!("[claim] 键盘接管续期成功");
                return;
            }
            // 残留的 active 标志与实际焦点不一致（典型：最后一个外部窗口关闭后，
            // 系统把叠加层塞成前台却没有给它输入焦点）。不能静默续期，必须重建。
            log::warn!("[claim] 接管标志仍在但焦点不在叠加层，释放后重新接管");
            release_keyboard_claim();
        } else {
            release_keyboard_claim();
        }
    }
    if fg.0.is_null() || fg == overlay {
        // 没有前台窗口：直接在自己线程内设焦点即可。
        // SAFETY: overlay 为本进程窗口。
        unsafe {
            let _ = SetFocus(Some(overlay));
        }
        CLAIM_OVERLAY.store(overlay.0 as isize, Ordering::SeqCst);
        CLAIM_FG.store(fg.0 as isize, Ordering::SeqCst);
        // SAFETY: 仅查询当前线程 ID。
        let our_tid = unsafe { GetCurrentThreadId() };
        CLAIM_FG_TID.store(our_tid, Ordering::SeqCst);
        CLAIM_OUR_TID.store(our_tid, Ordering::SeqCst);
        if focus_is_overlay(overlay) {
            CLAIM_ACTIVE.store(true, Ordering::SeqCst);
            restore_layer_after_activation(overlay);
            log::info!("[claim] 接管成功（前台为空/叠加层，直接设焦点）");
        } else {
            log::warn!("[claim] 接管失败：SetFocus 后焦点仍未落到叠加层，保持未接管以便下次重试");
        }
        return;
    }
    // SAFETY: 只读查询前台线程 ID。
    let fg_tid = unsafe { GetWindowThreadProcessId(fg, None) };
    // SAFETY: 仅查询当前线程 ID。
    let our_tid = unsafe { GetCurrentThreadId() };
    let restore_focus = gui_focus_of_thread(fg_tid);
    let mut attached = false;
    if fg_tid != 0 && fg_tid != our_tid {
        // SAFETY: 共享输入队列让 SetFocus 可以作用到前台线程的窗口；是否激活由系统决定。
        attached = unsafe { AttachThreadInput(our_tid, fg_tid, true) }.as_bool();
        if !attached {
            // 退化前台（1×1 截图工具窗口等）通常属于更高完整性级别，UIPI 会拒绝
            // `AttachThreadInput`。绝不能为此临时激活叠加层：那会把它抬到正常应用
            // 之上，且对方若是受保护/更高完整性进程时无法再降回，表现为整层遮挡。
            // 退化前台没有真实文本输入目标，键盘改由 key_hook 的轮询线程兜底。
            if hwnd_is_degenerate(fg) {
                log::info!(
                    "[claim] 退化前台无法共享输入队列，保持前台不变，键盘走轮询兜底（前台=0x{:x}）",
                    fg.0 as isize
                );
            } else {
                log::warn!("接管整理层键盘失败（AttachThreadInput 被拒绝），保持不激活窗口");
            }
            return;
        }
    }
    *lock_claim() = Some(KeyboardClaim {
        fg: fg.0 as isize,
        fg_tid,
        our_tid,
        attached,
        restore_focus: restore_focus.map(|h| h.0 as isize),
    });
    CLAIM_OVERLAY.store(overlay.0 as isize, Ordering::SeqCst);
    CLAIM_FG.store(fg.0 as isize, Ordering::SeqCst);
    CLAIM_FG_TID.store(fg_tid, Ordering::SeqCst);
    CLAIM_OUR_TID.store(our_tid, Ordering::SeqCst);
    // 先设焦点再发布 active：避免钩子读到 active 却还没接上焦点时吞掉一次空格。
    // SAFETY: overlay 属于本线程；输入队列已共享，焦点设置立即生效。
    unsafe {
        let _ = SetFocus(Some(overlay));
    }
    if !focus_is_overlay(overlay) {
        log::warn!("[claim] 接管失败：共享输入队列后焦点仍未落到叠加层，立即归还");
        release_keyboard_claim();
        return;
    }
    CLAIM_ACTIVE.store(true, Ordering::SeqCst);
    restore_layer_after_activation(overlay);
    log::info!("整理层已接管键盘焦点（层级已放回应用之下）");
}

/// `SetFocus` 可能把叠加层激活并抬到普通层最顶；立刻放回“桌面之上、应用之下”。
///
/// 只在确实被激活（前台变成叠加层）时执行；`place_overlay_above_desktop` 在稳态下
/// 是空操作，且不会改变位置/尺寸/焦点。
fn restore_layer_after_activation(overlay: HWND) {
    // SAFETY: 只读查询前台窗口，与 overlay 比较。
    if unsafe { GetForegroundWindow() } == overlay {
        place_overlay_above_desktop();
    }
}

/// 每帧校验键盘接管是否仍然有效；前台或焦点已移走时立即归还。
pub fn refresh_keyboard_claim() {
    if !CLAIM_ACTIVE.load(Ordering::SeqCst) {
        return;
    }
    if !overlay_has_keyboard() {
        release_keyboard_claim();
    }
}

/// 归还键盘焦点并断开共享输入队列（不激活任何窗口、不改变 z 序）。
pub fn release_keyboard_claim() {
    if !CLAIM_ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    CLAIM_OVERLAY.store(0, Ordering::SeqCst);
    let claim = lock_claim().take();
    let Some(claim) = claim else {
        return;
    };
    if claim.attached {
        let valid = |raw: isize| {
            raw != 0 && unsafe { IsWindow(Some(HWND(raw as *mut _))) }.as_bool()
        };
        let target = claim
            .restore_focus
            .filter(|raw| valid(*raw))
            .or(Some(claim.fg))
            .map(|raw| HWND(raw as *mut _));
        if let Some(target) = target {
            // 仍在共享队列内，把焦点还给前台应用原来的焦点窗口。
            // SAFETY: target 为同一输入队列中的有效窗口。
            unsafe {
                let _ = SetFocus(Some(target));
            }
        }
        // SAFETY: 与 claim 时的 AttachThreadInput 配对；重复断开无副作用。
        unsafe {
            let _ = AttachThreadInput(claim.our_tid, claim.fg_tid, false);
        }
    }
    CLAIM_FG.store(0, Ordering::SeqCst);
    CLAIM_FG_TID.store(0, Ordering::SeqCst);
    CLAIM_OUR_TID.store(0, Ordering::SeqCst);
    log::info!("整理层已归还键盘焦点（z 序未变）");
}

/// 进入行内编辑：接管键盘（不激活窗口、不改 z 序），让 egui 能收到键盘事件。
pub fn begin_text_input() -> bool {
    if TEXT_INPUT_ACTIVE.swap(true, Ordering::SeqCst) {
        return true;
    }
    if overlay_hwnd().is_none() {
        TEXT_INPUT_ACTIVE.store(false, Ordering::SeqCst);
        return false;
    }
    claim_keyboard_from_click();
    if overlay_has_keyboard() {
        true
    } else {
        TEXT_INPUT_ACTIVE.store(false, Ordering::SeqCst);
        false
    }
}

/// 结束行内编辑：保留键盘接管（仍停留在整理层）；焦点离开时由每帧校验自动归还。
pub fn end_text_input() {
    TEXT_INPUT_ACTIVE.store(false, Ordering::SeqCst);
}

/// 主叠加层的扩展样式策略：工具窗口 / 不抢焦点 / 不进任务栏（**绝不加 `TOPMOST`**）。
pub fn overlay_ex_style(current: isize) -> isize {
    let add = (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as isize;
    (current | add) & !(WS_EX_APPWINDOW.0 as isize)
}

/// 一轮看门狗巡检之后的叠加层样式：样式策略 + 强制摘掉 `TOPMOST`。
///
/// 真正的降级由 `enforce_not_topmost()` 的 `SetWindowPos(HWND_NOTOPMOST)` 完成
/// （`WS_EX_TOPMOST` 不是可靠可写的样式位），这里只用来**固化契约**并供单测对照。
pub fn overlay_after_watchdog(current: isize) -> isize {
    overlay_ex_style(current) & !(WS_EX_TOPMOST.0 as isize)
}

/// 主叠加层的窗口样式：去掉 winit 残留的标题栏/边框。
///
/// winit 在本机创建的窗口会留下 `WS_CAPTION | WS_THICKFRAME | WS_SYSMENU`
/// （style=0x16CB0000）。平时这些非客户区落在屏幕外或被透明层盖住看不出来，
/// 但 DWM 在「桌面被激活 / 新视口创建」等时机重画窗口框时会把它整条画出来：
/// 4K 宽的叠加层顶部会出现一条约 34px 高的浅色标题栏 + 标题文字，只闪 1~2 帧。
/// 这里与宠物窗口共用同一套瘦身策略（去标题栏、加 `WS_POPUP`），从根上去掉可画的标题栏。
pub fn bare_overlay_style(current: isize) -> isize {
    let remove =
        (WS_CAPTION.0 | WS_SYSMENU.0 | WS_THICKFRAME.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0)
            as isize;
    (current & !remove) | WS_POPUP.0 as isize
}

/// 主叠加层看门狗的作用域：只有这个标题的窗口才会被它接管层级。
pub fn is_overlay_title(title: &str) -> bool {
    title == OVERLAY_TITLE
}

/// 校正叠加层窗口扩展样式：不占任务栏/Alt+Tab（`WS_EX_TOOLWINDOW`），点击不抢焦点
/// （`WS_EX_NOACTIVATE`）。`eframe` 的 `with_taskbar(false)` 在 Windows 上并不保证
/// 清除 `WS_EX_APPWINDOW`，实测仍会出现任务栏按钮，因此这里运行时兜底。
pub fn ensure_overlay_styles() -> bool {
    // 行内编辑期间不能把 NOACTIVATE 加回去，否则正在输入的文本框会立刻失去键盘。
    if TEXT_INPUT_ACTIVE.load(Ordering::SeqCst) {
        return true;
    }
    let Some(overlay) = overlay_hwnd() else {
        // 100ms 巡检会反复调用，这里只记一次，避免刷屏。
        if !OVERLAY_MISSING_LOGGED.swap(true, Ordering::Relaxed) {
            log::warn!(
                "未找到叠加层窗口（标题 \"{OVERLAY_TITLE}\"），跳过样式校正: {}",
                Error::from_thread()
            );
        }
        return false;
    };
    OVERLAY_MISSING_LOGGED.store(false, Ordering::Relaxed);
    // 窗口尚未真正显示（eframe 首帧前、或刚被系统隐藏）时不要改 `GWL_STYLE`：
    // 巡检线程「读样式 → 写回」之间若恰好被 winit 的 ShowWindow 插入，写回会带着
    // 读到的旧值把刚置上的 WS_VISIBLE 又清掉，窗口从此永久不可见。等显示后再校正，
    // 写回时读到的样式一定含 WS_VISIBLE，不会误清。
    // SAFETY: 只读查询窗口可见性。
    if !unsafe { IsWindowVisible(overlay) }.as_bool() {
        return true;
    }
    // 去掉 winit 残留的标题栏/边框：否则 DWM 重画窗口框时会在屏幕顶部
    // 闪出一条 34px 高、整屏宽的浅色标题栏（实测「点宠物→点桌面」会触发）。
    // SAFETY: 只读查询窗口样式。
    let style = unsafe { GetWindowLongPtrW(overlay, GWL_STYLE) };
    let want_style = bare_overlay_style(style);
    if style != want_style {
        // SAFETY: overlay 为本进程窗口；只改样式并让系统重算非客户区，不动位置/尺寸/z 序/焦点。
        unsafe {
            SetWindowLongPtrW(overlay, GWL_STYLE, want_style);
            let _ = SetWindowPos(
                overlay,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        log::info!("叠加层窗口样式已去掉标题栏/边框（style=0x{want_style:X}）");
    }
    // SAFETY: 只读查询扩展样式。
    let current = unsafe { GetWindowLongPtrW(overlay, GWL_EXSTYLE) };
    // 叠加层永远保持 `WS_EX_NOACTIVATE`：点击只接管键盘焦点，不激活窗口，
    // 因此系统/其它程序不会在点击或非点击时刻改变它的 z 序。
    let want = overlay_ex_style(current);
    if want != current {
        // SAFETY: overlay 为本进程窗口，修改样式不会重建窗口。
        unsafe {
            SetWindowLongPtrW(overlay, GWL_EXSTYLE, want);
        }
        if is_topmost(overlay) {
            log::warn!("叠加层出现 topmost 位，交由看门狗强制降级");
        }
        log::info!("叠加层窗口样式已校正：工具窗口 / 不抢焦点 / 不进任务栏（ex=0x{want:X}）");
    }
    true
}

/// 在叠加层窗口上安装消息子类化：
/// - 吞掉 `WM_NCACTIVATE` / `WM_NCPAINT`，避免 `DefWindowProc` 在每次激活时把 33px
///   高的系统标题栏画进窗口表面；
/// - 对 `WM_MOUSEACTIVATE` 始终返回 `MA_NOACTIVATE`：叠加层永不激活，点击只把
///   键盘焦点接到本窗口（见 [`claim_keyboard_from_click`]），z 序保持“桌面之上、
///   所有应用之下”，不会因点击上浮一帧。
///
/// **必须在窗口所属线程（eframe UI 线程）调用**：`SetWindowSubclass` 跨线程会直接
/// 返回 `FALSE`。旧实现在后台巡检线程里调用并忽略返回值，还把「已安装」标记提前
/// 置位，导致首次失败后永远不会重试——点宠物/点桌面触发激活时，顶部仍会闪出
/// 1~2 帧标题栏（y=0..32、整屏宽、带窗口标题）。
pub fn ensure_overlay_nc_subclass() -> bool {
    // 记录已安装的窗口句柄而不是布尔值：窗口若被重建，句柄变化后会自动重装。
    static NC_SUBCLASSED_HWND: std::sync::atomic::AtomicIsize =
        std::sync::atomic::AtomicIsize::new(0);
    let Some(overlay) = overlay_hwnd() else {
        return false;
    };
    if NC_SUBCLASSED_HWND.load(Ordering::Relaxed) == overlay.0 as isize {
        return true;
    }
    // SAFETY: 只读查询窗口所属线程与当前线程；跨线程子类化会失败，先排除。
    let owner = unsafe { GetWindowThreadProcessId(overlay, None) };
    if owner != unsafe { GetCurrentThreadId() } {
        return false;
    }
    use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        MA_NOACTIVATE, WM_MOUSEACTIVATE, WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCPAINT,
    };
    unsafe extern "system" fn overlay_nc_proc(
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        match msg {
            WM_NCACTIVATE => return LRESULT(1),
            WM_NCPAINT => return LRESULT(0),
            WM_NCCALCSIZE if wp.0 != 0 => return LRESULT(0),
            // 点击时禁止系统自动激活：鼠标消息照常送达 egui，窗口保持原 z 序，
            // 不会被抬到应用窗口之上。键盘焦点由 [`claim_keyboard_from_click`]
            // 通过共享输入队列单独接管。
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
    // SAFETY: overlay 为本进程窗口，调用线程即其所属线程；子类化只拦截 NC/激活消息，
    // 不改位置/尺寸/z 序。
    let ok = unsafe { SetWindowSubclass(overlay, Some(overlay_nc_proc), 0xD0C1, 0) }.as_bool();
    if ok {
        NC_SUBCLASSED_HWND.store(overlay.0 as isize, Ordering::Relaxed);
        log::info!("叠加层已安装消息子类化（NC 绘制 + 永不激活，保持 z 序）");
    } else {
        // 只在失败时低频率记录，避免每帧刷日志。
        static FAIL_LOGGED: AtomicBool = AtomicBool::new(false);
        if !FAIL_LOGGED.swap(true, Ordering::Relaxed) {
            log::warn!(
                "叠加层非客户区子类化安装失败（线程 {}），顶部标题栏可能仍会闪",
                std::thread::current().name().unwrap_or("unnamed")
            );
        }
    }
    ok
}

/// 是否为系统桌面宿主窗口（`Progman` / `WorkerW`）。
///
/// 供 WinEvent 的 `EVENT_OBJECT_REORDER` 过滤：只有桌面宿主被重排（Win+D 抬起
/// Progman）时才需要立刻校正叠加层层级，其它窗口的重排一律忽略。
pub fn is_desktop_host_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut buf = [0u16; 32];
    // SAFETY: 只读查询类名；hwnd 由系统事件提供。
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    let class = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
    class == "Progman" || class == "WorkerW"
}

/// 桌面宿主窗口的最小面积（物理像素²）。系统里存在大量 135x37 大小的隐藏
/// `WorkerW` 辅助窗口（缩略图/输入法之类），它们位于 z 序最顶层，不能当作壁纸宿主。
const DESKTOP_HOST_MIN_AREA: i64 = 300_000;

/// z 序中最高（最靠近顶层）的**可见**桌面宿主窗口：`Progman` 或 `WorkerW`。
///
/// `EnumWindows` 按 z 序自上而下枚举，因此第一个命中的大尺寸可见桌面宿主即最高者。
/// 必须用"最高的宿主"作参照：有的机器壁纸由 `WorkerW` 绘制且它位于 `Progman` 之上，
/// 只插到 `Progman` 之上仍会被壁纸窗口盖住。
fn top_desktop_host() -> Option<HWND> {
    #[derive(Default)]
    struct Ctx {
        found: Option<HWND>,
    }

    unsafe extern "system" fn cb(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: data 指向 Ctx，调用期间有效。
        let ctx = unsafe { &mut *(data.0 as *mut Ctx) };
        // 隐藏的 WorkerW 不是壁纸宿主；若误选它们，锚点会落在 topmost 窗口上，
        // 叠加层会被插到普通窗口之上（实测会压住资源管理器/记事本）。
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return TRUE;
        }
        let mut buf = [0u16; 64];
        // SAFETY: buf 长度正确，hwnd 由系统提供。
        let n = unsafe { GetClassNameW(hwnd, &mut buf) };
        if n <= 0 {
            return TRUE;
        }
        let class = String::from_utf16_lossy(&buf[..n as usize]);
        if class != "Progman" && class != "WorkerW" {
            return TRUE;
        }
        let mut rect = RECT::default();
        // SAFETY: rect 为栈上有效结构，hwnd 由系统提供。
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
            return TRUE;
        }
        let area = (rect.right - rect.left) as i64 * (rect.bottom - rect.top) as i64;
        if area < DESKTOP_HOST_MIN_AREA {
            return TRUE;
        }
        ctx.found = Some(hwnd);
        BOOL(0)
    }

    let mut ctx = Ctx::default();
    let data = LPARAM(&mut ctx as *mut Ctx as isize);
    // SAFETY: 回调签名符合 EnumWindows 约定，data 在调用期间有效。
    let _ = unsafe { EnumWindows(Some(cb), data) };
    ctx.found
}

/// 层级调整失败的累计次数与上次记录时间（秒）。
/// 事件校正可能频繁触发，失败时若每次都 `warn!` 会写满日志；
/// 这里只在首次失败、以及距上次记录 ≥60s 时再记一条，恢复时补一条 info。
static PLACE_FAILS: AtomicU32 = AtomicU32::new(0);
static PLACE_FAIL_LOGGED_SECS: AtomicU64 = AtomicU64::new(0);

/// `upper` 是否位于 `lower` 之上（z 序更高）。
///
/// 沿 `GW_HWNDNEXT`（向 z 序更低处）最多走 256 步，找到 `lower` 即返回。
fn window_is_above(upper: HWND, lower: HWND) -> bool {
    let mut w = upper;
    for _ in 0..256 {
        // SAFETY: 只读查询 z 序中的下一个窗口。
        w = match unsafe { GetWindow(w, GW_HWNDNEXT) } {
            Ok(next) if !next.0.is_null() => next,
            _ => return false,
        };
        if w == lower {
            return true;
        }
    }
    false
}

/// 窗口是否被 DWM 隐藏（其他虚拟桌面/挂起的 UWP 窗口仍是 `IsWindowVisible`）。
fn window_is_cloaked(hwnd: HWND) -> bool {
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    let mut cloaked = 0u32;
    // SAFETY: 只读查询 DWM 属性，缓冲区大小与类型匹配。
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        )
    };
    ok.is_ok() && cloaked != 0
}

/// 该窗口是否是"用户看得见、应该压在叠加层之上"的普通窗口。
///
/// 排除不可见/最小化/其他虚拟桌面/cloaked 的窗口，以及 topmost、工具窗口和
/// 被拥有的辅助弹窗（IME 候选、浏览器提示等）——这些被透明叠加层压住时既看不见、
/// 也不影响操作，为它们重插一次会让 DWM 整屏重合成、表现为桌面闪一下。
fn is_coverable_normal_window(hwnd: HWND) -> bool {
    // SAFETY: 均为只读查询。
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return false;
        }
    }
    if is_topmost(hwnd) || window_is_cloaked(hwnd) {
        return false;
    }
    // SAFETY: 只读查询扩展样式与 owner。
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    if ex & WS_EX_TOOLWINDOW.0 != 0 {
        return false;
    }
    let owned = match unsafe { GetWindow(hwnd, GW_OWNER) } {
        Ok(owner) => !owner.0.is_null(),
        Err(_) => false,
    };
    if owned {
        return false;
    }
    let mut rect = RECT::default();
    // SAFETY: rect 为栈上有效结构。
    unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok()
        && rect.right > rect.left
        && rect.bottom > rect.top
}

/// 叠加层与桌面宿主之间是否夹着**用户可见的普通窗口**（即叠加层正把它们挡住）。
///
/// 启动时 winit 把新窗口放到普通窗口层顶部；若之后只有部分窗口来到叠加层之上，
/// 较早打开的窗口就全被压在下面。只检查"头顶有没有普通窗口"发现不了这种情况，
/// 必须逐个检查叠加层与宿主之间的窗口。
fn overlay_covers_normal_window(overlay: HWND, host: HWND) -> bool {
    let mut w = overlay;
    // 上限用于防御异常 z 序（正常两个桌面宿主之间只有几十个窗口）。
    for _ in 0..512 {
        // SAFETY: 只读遍历 z 序中更低的窗口。
        w = match unsafe { GetWindow(w, GW_HWNDNEXT) } {
            Ok(next) if !next.0.is_null() => next,
            _ => return false,
        };
        if w == host {
            return false;
        }
        if is_coverable_normal_window(w) {
            return true;
        }
    }
    false
}

/// 把叠加层窗口放到"原生桌面之上、所有普通窗口之下"。
///
/// `SetWindowPos` 的 `hWndInsertAfter` 表示"排在该窗口之后（z 序更低）"，因此不能直接
/// 传桌面宿主（那样叠加层会落到壁纸之下，实测盒子完全不可见）。正确做法是取桌面宿主
/// 在 z 序中紧邻的上一个窗口作锚点，让叠加层正好贴在宿主之上、其余普通窗口仍在其上。
/// 若宿主上方只剩 topmost 窗口，则退化为插到非 topmost 层最顶（topmost 窗口天然在
/// 非 topmost 层之上，因此仍不会压住普通窗口）。
pub fn place_overlay_above_desktop() -> bool {
    // SAFETY: 按唯一标题查找本进程的顶层窗口，失败时返回 None。
    let Ok(overlay) = (unsafe { FindWindowW(None, &HSTRING::from(OVERLAY_TITLE)) }) else {
        return false;
    };
    ensure_overlay_styles();
    let Some(host) = top_desktop_host() else {
        return false;
    };
    // 罕见异常（系统/外部工具把叠加层置顶）：先降回普通层级，再按普通层规则重插。
    if is_topmost(overlay) {
        // SAFETY: 只改层级，位置/尺寸/焦点都不变。
        unsafe {
            let _ = SetWindowPos(
                overlay,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
    // 判定叠加层是否已在正确位置。注意不能只看"是否仍在宿主之上"：
    //  • 启动/重建后叠加层会落在普通窗口层最顶（压住所有应用），此时也"在宿主之上"，
    //    必须下移，否则整块透明层会挡住应用点击；
    //  • 运行中 IME/浏览器辅助窗口偶尔会瞬时插到宿主与叠加层之间（叠在其下方），
    //    这种情况叠加层的视觉位置不变，若为此重插一次，4K 透明层改 z 序会让 DWM
    //    整屏重合成、表现为桌面闪一下。
    // 因此用"紧贴宿主之上"判断稳态；没紧贴时，若上方压着普通窗口，还要确认
    // 叠加层与宿主之间没有**用户可见的普通窗口**——启动时常见"新窗口在顶部、
    // 较早打开的窗口全在下面"的状态，此时上方只要有一个普通窗口就会误判为稳态。
    // SAFETY: 只读查询 z 序中宿主窗口的上一个窗口。
    let anchor = unsafe { GetWindow(host, GW_HWNDPREV) }
        .ok()
        .filter(|w| !w.0.is_null());
    let directly_above = anchor == Some(overlay);
    let above_host = directly_above || window_is_above(overlay, host);
    let topmost = is_topmost(overlay);
    // 是否真的压住了用户可见的普通窗口。不能只看“上方邻居是不是 topmost”：
    // 隐藏的 topmost 辅助窗口会散布在普通窗口之间，误判会导致每 100ms 重插一次。
    let covers = overlay_covers_normal_window(overlay, host);
    if directly_above && !topmost {
        return true;
    }
    if above_host && !topmost && !covers {
        // 仍在宿主之上，且没有压住任何可见窗口：中间只是辅助窗口插队，不重插。
        return true;
    }
    // 从宿主向上扫描，找“最低的可见普通窗口”，把叠加层插在它与宿主之间。
    //
    // 不能遇到 topmost 就停：隐藏的 topmost 辅助窗口（网盘/输入法/游戏浮层）会散布
    // 在普通窗口之间，提前停下会退化成 HWND_TOP，把叠加层反复抬到普通层最顶——
    // 正是“点一下整理层就闪一下”的来源。这里只认“用户可见的普通窗口”。
    // 兜底锚点用“宿主紧邻上方的窗口”（通常是 Progman 自带的 Default IME）。
    // 实测本环境下 `HWND_TOP` 与 `HWND_NOTOPMOST` 的 SetWindowPos 都返回成功但
    // z 序不变（Win+D 抬起 Progman 后叠加层会一直压在桌面之下）；而插到该锚点
    // 之后能稳定落在宿主正上方。锚点若是 topmost 则不能沿用，否则叠加层会被
    // 一起提到 topmost 层、压住所有应用。
    let mut insert_after = match anchor {
        Some(w) if !is_topmost(w) => w,
        _ => HWND_NOTOPMOST,
    };
    let mut cursor = anchor;
    while let Some(w) = cursor {
        if w == overlay {
            // 叠加层已经紧贴宿主之上（中间只有辅助窗口），无需重复调整。
            return true;
        }
        if is_coverable_normal_window(w) {
            insert_after = w;
            break;
        }
        // SAFETY: 只读遍历 z 序中更高的窗口。
        cursor = unsafe { GetWindow(w, GW_HWNDPREV) }
            .ok()
            .filter(|x| !x.0.is_null());
    }
    // SAFETY: overlay 为本进程窗口；insert_after 为已存在的目标窗口；
    // SWP_NOACTIVATE 保证不抢焦点，NOMOVE/NOSIZE 保持位置与尺寸不变。
    let mut ok = unsafe {
        SetWindowPos(
            overlay,
            Some(insert_after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
    let mut used_fallback = false;
    if ok.is_err() {
        // 插入锚点若是更高完整性级别的窗口（游戏/受保护进程），UIPI 会拒绝
        // SetWindowPos（实测 0x80070005），叠加层就会停留在普通层最顶压住应用。
        // 退化为插到桌面宿主紧邻上方的窗口之后：仍在宿主之上、所有普通窗口之下，
        // 只是中间可能夹着几个不可见的辅助窗口，不会遮挡任何应用。
        if let Some(a) = anchor {
            if a != insert_after && !is_topmost(a) {
                // SAFETY: 同上；锚点已确认不是 topmost，不会把叠加层提到最顶层。
                ok = unsafe {
                    SetWindowPos(
                        overlay,
                        Some(a),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    )
                };
                used_fallback = ok.is_ok();
            }
        }
    }
    if ok.is_err() {
        let fails = PLACE_FAILS.fetch_add(1, Ordering::Relaxed) + 1;
        let now = crate::util::now_secs();
        let last = PLACE_FAIL_LOGGED_SECS.load(Ordering::Relaxed);
        // 首次失败 + 之后每 60s 最多一条，避免巡检循环刷屏（日志写入虽已异步，仍不应制造噪声）
        if fails == 1 || now.saturating_sub(last) >= 60 {
            PLACE_FAIL_LOGGED_SECS.store(now, Ordering::Relaxed);
            // SAFETY: 只读查询诊断信息。
            let diag = unsafe {
                let mut buf = [0u16; 64];
                let n = GetClassNameW(insert_after, &mut buf);
                let cls = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
                let mut pid = 0u32;
                let _ = GetWindowThreadProcessId(insert_after, Some(&mut pid as *mut u32));
                let ins_ex = GetWindowLongPtrW(insert_after, GWL_EXSTYLE) as u32;
                let ov_ex = GetWindowLongPtrW(overlay, GWL_EXSTYLE) as u32;
                format!(
                    "insert_after=0x{:X} <{}> pid={} ins_ex=0x{:X} ins_topmost={} overlay_ex=0x{:X} directly_above={} above_host={} covers={}",
                    insert_after.0 as isize,
                    cls,
                    pid,
                    ins_ex,
                    ins_ex & WS_EX_TOPMOST.0 != 0,
                    ov_ex,
                    directly_above,
                    above_host,
                    covers
                )
            };
            log::warn!(
                "调整叠加层层级失败（累计 {fails} 次）: {} | {diag}",
                windows::core::Error::from_thread()
            );
        }
        return false;
    }
    let recovered = PLACE_FAILS.swap(0, Ordering::Relaxed);
    if used_fallback {
        log::debug!("插入锚点被拒绝，已退化为“桌面宿主上方”插入（仍位于所有普通窗口之下）");
    }
    if recovered > 0 {
        log::info!("叠加层层级已恢复（此前连续失败 {recovered} 次）");
    }
    log::debug!(
        "叠加层已重插：位于桌面宿主之上、普通窗口之下（紧贴={directly_above}, 仍在宿主之上={above_host}, 压住普通窗口={covers}, host=0x{:X} <{}>）",
        host.0 as isize,
        {
            let mut buf = [0u16; 32];
            // SAFETY: 只读查询窗口类名，buf 长度正确。
            let n = unsafe { GetClassNameW(host, &mut buf) };
            String::from_utf16_lossy(&buf[..n.max(0) as usize])
        }
    );
    true
}

/// 是否处于"接管桌面"状态（隐藏系统图标）。守护线程只在接管状态下维护层级。
static TAKEOVER: AtomicBool = AtomicBool::new(false);
/// 上一次轮询时是否处于"显示桌面"状态，用于只在状态切换时写日志。
static PEEK_ACTIVE: AtomicBool = AtomicBool::new(false);
/// 叠加层是否曾经正常显示过。
///
/// 启动阶段 winit 还没执行 `ShowWindow` 时，`IsWindowVisible` 本来就为 false；
/// 只有「显示过又丢失 WS_VISIBLE」才是需要恢复的异常，否则会在首帧前把一张
/// 还没绘制过的窗口提前显示出来（表现为闪白）。
static OVERLAY_WAS_VISIBLE: AtomicBool = AtomicBool::new(false);

/// 请求叠加层立即重绘一帧（等价于 winit `Window::request_redraw`）。
fn force_repaint(hwnd: HWND, reason: &str) {
    log::debug!("叠加层整窗重绘（RedrawWindow）：{reason}");
    // SAFETY: hwnd 为本进程的叠加层窗口；只触发 WM_PAINT，不改变窗口状态。
    unsafe {
        let _ = RedrawWindow(
            Some(hwnd),
            None,
            None,
            RDW_INVALIDATE | RDW_INTERNALPAINT | RDW_ALLCHILDREN,
        );
    }
}
/// 由 App 在启用/停用接管时更新。
pub fn set_takeover_enabled(enabled: bool) {
    TAKEOVER.store(enabled, Ordering::Relaxed);
    if !enabled {
        PEEK_ACTIVE.store(false, Ordering::Relaxed);
    }
}

/// 叠加层窗口的区域是否被裁成空（`set_empty_region` 的"隐藏"状态）。
fn overlay_region_empty(hwnd: HWND) -> bool {
    // SAFETY: CreateRectRgn 为纯创建调用；随后只读查询区域类型并释放。
    unsafe {
        let rgn = CreateRectRgn(0, 0, 0, 0);
        if rgn.is_invalid() {
            return false;
        }
        let kind = GetWindowRgn(hwnd, rgn);
        let _ = DeleteObject(rgn.into());
        kind == NULLREGION
    }
}

/// 叠加层此刻是否真正对用户可见：窗口可见、未最小化、区域未被裁空。
fn overlay_showing(hwnd: HWND) -> bool {
    // SAFETY: 均为只读查询。
    let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    let iconic = unsafe { IsIconic(hwnd) }.as_bool();
    visible && !iconic && !overlay_region_empty(hwnd)
}

fn overlay_hwnd() -> Option<HWND> {
    // SAFETY: 按唯一标题查找本进程窗口，失败返回 Err。
    if let Ok(h) = unsafe { FindWindowW(None, &HSTRING::from(OVERLAY_TITLE)) } {
        return Some(h);
    }
    // 挂到桌面宿主后叠加层是 Progman 的子窗口，而 FindWindowW 只搜顶层窗口，
    // 必须再按子窗口查一次；否则区域裁剪/重绘等调用会全部失效。
    let progman = unsafe { FindWindowW(w!("Progman"), PCWSTR::null()) }.ok()?;
    unsafe {
        FindWindowExW(
            Some(progman),
            None,
            PCWSTR::null(),
            &HSTRING::from(OVERLAY_TITLE),
        )
    }
    .ok()
}

/// 当前前台窗口句柄（原始值，0 表示没有前台窗口）。
pub fn foreground_hwnd() -> isize {
    // SAFETY: 只读查询前台窗口。
    unsafe { GetForegroundWindow().0 as isize }
}

/// 退化前台窗口：宽或高不超过 2px 的“幽灵窗口”（截图/托盘工具的常驻 1×1 窗口）。
fn hwnd_is_degenerate(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut rc = RECT::default();
    // SAFETY: rc 为栈上有效结构。
    if unsafe { GetWindowRect(hwnd, &mut rc) }.is_err() {
        return false;
    }
    (rc.right - rc.left) <= 2 || (rc.bottom - rc.top) <= 2
}

/// 前台是否已经回到“桌面宿主”（Progman/WorkerW/SHELLDLL_DefView/图标列表）
/// 或叠加层本身、或没有前台窗口。
///
/// 刻意**不含任务栏**：任务栏也在接收键盘，自动接管键盘会打断它的输入；
/// 任务栏场景由键盘钩子的 `desktop_has_focus` 负责，不需要重设焦点。
pub fn foreground_is_desktop_host() -> bool {
    let fg = foreground_hwnd();
    if fg == 0 {
        return true;
    }
    let fg = HWND(fg as *mut core::ffi::c_void);
    // 截图/托盘工具的 1×1 顶层窗口会把前台“占住”，但它不会接收文本输入。
    if hwnd_is_degenerate(fg) {
        return true;
    }
    // SAFETY: 只读查询根窗口/叠加层。
    let root = unsafe { GetAncestor(fg, GA_ROOT) };
    if overlay_hwnd().is_some_and(|o| o == fg || o == root) {
        return true;
    }
    is_desktop_host_class(fg) || is_desktop_host_class(root)
}

/// 叠加层当前是否可见且属于用户眼前的桌面（可用于接收键盘）。
pub fn overlay_ready_for_keyboard() -> bool {
    let Some(h) = overlay_hwnd() else {
        return false;
    };
    // SAFETY: 只读查询窗口状态与 DWM 属性。
    unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() && !window_is_cloaked(h) }
}

/// 类名是否为桌面宿主窗口（不含任务栏）。
fn is_desktop_host_class(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut buf = [0u16; 64];
    // SAFETY: buf 为栈上有效缓冲区，长度按元素个数传入。
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 {
        return false;
    }
    let class = String::from_utf16_lossy(&buf[..n as usize]);
    class.eq_ignore_ascii_case("Progman")
        || class.eq_ignore_ascii_case("WorkerW")
        || class.eq_ignore_ascii_case("SHELLDLL_DefView")
        || class.eq_ignore_ascii_case("SysListView32")
}

/// 让叠加层立即重绘一次。
///
/// 后台线程投递事件时只调用 `egui::Context::request_repaint`，空闲状态下
/// winit 循环偶尔不会立刻醒来：外部把文件移走/删除后，图标会一直残留到
/// 下一次鼠标输入才更新。这里顺手把窗口标记为无效区，保证有一帧真正跑起来。
pub fn wake_repaint() {
    let Some(hwnd) = overlay_hwnd() else {
        return;
    };
    // SAFETY: hwnd 为本进程叠加层窗口，只标脏重绘，不触碰其它资源。
    unsafe {
        let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE);
    }
}

fn is_topmost(hwnd: HWND) -> bool {
    // SAFETY: 只读查询窗口扩展样式。
    unsafe { (GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TOPMOST.0 as isize) != 0 }
}

/// 强制叠加层脱离 topmost：任何路径都不允许它压到普通窗口之上。
///
/// 若发现 topmost 位（系统行为或外部工具设置），立即清除并重新插回桌面宿主之后，
/// 保证叠加层始终位于「原生桌面之上、普通窗口之下」。
fn enforce_not_topmost(hwnd: HWND) -> bool {
    if !is_topmost(hwnd) {
        return false;
    }
    // SAFETY: hwnd 为本进程叠加层窗口；HWND_NOTOPMOST 只改层级，不动位置与尺寸。
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_NOTOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
    log::warn!("叠加层被置为 topmost，已强制恢复普通层级");
    place_overlay_above_desktop();
    true
}

/// 供宠物层调用：发现整理层被临时置顶时立即降回普通层级。
///
/// 整理层守护线程本身每 100ms 也会做同样的事；这里让宠物侧当场纠正，
/// 避免宠物"每帧反超整理层"形成持续抢层级（整屏重合成 = 闪屏）。
pub fn demote_overlay_from_topmost() {
    if let Some(hwnd) = overlay_hwnd() {
        enforce_not_topmost(hwnd);
    }
}

/// 强制显示桌面图标列表（退出时兜底）。只操作图标列表，不触碰承载壁纸的 `DefView`。
pub fn show_icon_layer() {
    let Some(def) = find_def_view() else {
        return;
    };
    let Some(view) = find_icon_view(def) else {
        return;
    };
    // SAFETY: view 来自系统枚举；SW_SHOW 合法。
    unsafe {
        let _ = ShowWindow(view, SW_SHOW);
    }
}

/// 维护叠加层层级：仅在系统/用户事件触发时调用一次，不做周期轮询。
///
/// 触发来源：前台窗口切换、最小化/还原、`Win+D` 显示桌面、显示器变化、
/// 系统设置变化、资源管理器重启。校正动作只有一次 `SetWindowPos`（稳态下为
/// 空操作），因此不会出现 10Hz 重插导致的闪屏。
pub fn ensure_overlay_layer() {
    if !TAKEOVER.load(Ordering::Relaxed) {
        return;
    }
    let Some(overlay) = overlay_hwnd() else {
        return;
    };
    // 部分系统在显示桌面/切换顶层时会重新应用创建时的窗口样式，导致
    // WS_EX_APPWINDOW 回归、点击抢焦点；每次轮询都兜底校正（通常无变化，开销可忽略）。
    ensure_overlay_styles();
    // 非客户区上边框会把客户区整体推下 1px，屏幕顶端因此露出 DWM 边框色（白线）。
    // 只在检测到偏移且尚未补偿时移动窗口，稳态下无额外开销。
    align_overlay_client();
    // 每轮巡检都确保叠加层不是 topmost：即使被外部工具或系统行为置顶，
    // 也会立刻退回普通层级，避免压住普通应用窗口。
    enforce_not_topmost(overlay);
    // 每次事件校正都把叠加层插回桌面宿主之上。启动瞬间桌面结构可能尚未稳定
    // （此时锚点落在 topmost 窗口上，叠加层会暂落到普通窗口顶部），或系统重排 z 序，
    // 下一次 shell 事件校正都会把它放回「原生桌面之上、普通窗口之下」。
    place_overlay_above_desktop();
    // SAFETY: 只读查询。
    if !unsafe { IsWindowVisible(overlay) }.as_bool() {
        // 只有「曾经显示过又丢失 WS_VISIBLE」才恢复：首帧前 winit 尚未 ShowWindow，
        // 此时可见性本来就为 false，提前恢复会显示一张没画过的空白窗口。
        if !OVERLAY_WAS_VISIBLE.load(Ordering::Relaxed) {
            return;
        }
        // 启动/唤醒时 winit 偶尔会把窗口留在隐藏态（WS_VISIBLE 丢失）。此时系统图标
        // 已被隐藏、叠加层又不可见，桌面就是空白。能走到这里说明 TAKEOVER 为真
        // （当前应当显示整理层），因此无焦点恢复显示并补齐区域与重绘。
        // SAFETY: overlay 为本进程顶层窗口；SW_SHOWNOACTIVATE 不抢焦点。
        unsafe {
            let _ = ShowWindow(overlay, SW_SHOWNOACTIVATE);
        }
        // SAFETY: 只读查询。
        if !unsafe { IsWindowVisible(overlay) }.as_bool() {
            // 恢复失败时不再重复请求重绘（否则每 100ms 巡检都会空转一次）。
            log::warn!("叠加层不可见且恢复显示失败（系统图标已接管，等待下次巡检）");
            return;
        }
        align_overlay_client();
        let _ = apply_work_region();
        force_repaint(overlay, "叠加层被隐藏，恢复显示");
        // 窗口隐藏期间 GL 表面内容已失效：仅 ShowWindow 会留下空白/白屏，
        // 必须让 egui 在 UI 线程立即重绘一帧。
        crate::platform::message_window::request_ui_repaint();
        log::warn!("叠加层意外不可见（系统图标已接管），已无焦点恢复显示");
        return;
    }
    OVERLAY_WAS_VISIBLE.store(true, Ordering::Relaxed);
    // SAFETY: 只读查询 shell 桌面窗口。
    let shell = unsafe { GetShellWindow() };
    if shell.0.is_null() {
        return;
    }
    let topmost = is_topmost(overlay);
    // SAFETY: 只读查询前台窗口。
    let foreground = unsafe { GetForegroundWindow() };
    // 桌面显示期间：前台是 shell 桌面窗口。叠加层带 WS_EX_NOACTIVATE，点击不会抢焦点，
    // 因此不需要额外判断"前台是否为叠加层自身"。
    let desktop_shown = foreground == shell;
    let was_peek = PEEK_ACTIVE.swap(desktop_shown, Ordering::Relaxed);

    if desktop_shown {
        // 系统显示桌面（Win+D / 显示桌面）时会把 Progman 抬到普通窗口之上，
        // 叠加层随之被盖住。这里只做一次层级校正，绝不隐藏/显示系统图标。
        if overlay_showing(overlay) {
            // 普通点击桌面元素（图标/空白）同样会让前台变成 shell，但桌面宿主
            // 并没有盖住叠加层；只有宿主确实被抬到叠加层之上（Win+D / 显示桌面）
            // 才会出现“盒子被桌面盖住”的可见空档。
            let host_above = top_desktop_host()
                .map(|host| window_is_above(host, overlay))
                .unwrap_or(false);
            place_overlay_above_desktop();
            // 层级补正只改 z 序，窗口内容与区域都没变，不再连发整窗重绘：
            // 多帧 RedrawWindow 会让透明整层在 peek 动画中反复刷新，正是闪屏来源。
            // 仅当此前确实被桌面宿主盖住（表面可能已被 DWM 丢弃）时请求一帧，
            // 由 egui 重绘一次，保证重新露出时不是空表面。
            if host_above {
                crate::platform::message_window::request_ui_repaint();
            }
        }
        if !was_peek {
            log::info!("进入显示桌面：按事件校正叠加层，原生图标保持可见");
        }
    } else if was_peek || topmost {
        // 只有确实处于 topmost 时才需要 SetWindowPos 降级；上面 `enforce_not_topmost`
        // 已处理过，这里再对普通层级窗口调用 `HWND_NOTOPMOST` 是空操作，却会让 DWM
        // 做一次整屏重合成——「点桌面→点设置」来回切换时就是闪屏来源之一。
        if topmost {
            // SAFETY: 同上，恢复普通层级。
            let _ = unsafe {
                SetWindowPos(
                    overlay,
                    Some(HWND_NOTOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
            };
        }
        place_overlay_above_desktop();
        if !overlay_showing(overlay) {
            // 个别桌面/显卡组合会在 peek 中把叠加层最小化或裁空，这里做一次无焦点恢复；
            // 窗口内容已失效，必须请求一帧重绘，否则会留下空白/白屏。
            // SAFETY: overlay 为本进程窗口；SW_SHOWNOACTIVATE 恢复显示且不抢焦点。
            let _ = unsafe { ShowWindow(overlay, SW_SHOWNOACTIVATE) };
            let _ = apply_work_region();
            force_repaint(overlay, "显示桌面退出时叠加层被裁空，恢复显示");
            crate::platform::message_window::request_ui_repaint();
        }
        if was_peek {
            log::info!("退出显示桌面：叠加层恢复桌面层级（原生图标常显）");
        }
    }
}

/// 事件驱动入口：消息线程在 shell 事件后调用（前台切换、显示桌面、显示器变化等）。
/// 只校正一次层级，不做轮询。
pub fn on_shell_layer_event() {
    ensure_overlay_layer();
}

/// 桌面图标层接管句柄（用于恢复）。
#[derive(Debug, Default)]
pub struct DesktopLayer {
    icon_view: Option<HWND>,
    hidden_by_command: bool,
    applied: bool,
}

// SAFETY: HWND 是系统句柄（isize），可跨线程传递；DesktopLayer 只在 UI 线程操作。
unsafe impl Send for DesktopLayer {}

impl DesktopLayer {
    pub fn new() -> Self {
        Self::default()
    }

    /// 隐藏系统桌面图标。返回是否成功（失败时记录原因，不 panic）。
    ///
    /// 只隐藏 `SHELLDLL_DefView` 下的图标列表控件；`DefView` 自身必须保持可见，
    /// 它在部分 Windows 版本上同时绘制壁纸，隐藏会让壁纸变黑。
    pub fn hide(&mut self) -> bool {
        if self.applied {
            return true;
        }
        if let Some(def) = find_def_view() {
            if let Some(view) = find_icon_view(def) {
                // SAFETY: view 为有效 HWND，SW_HIDE 为合法命令。
                let vis = unsafe { IsWindowVisible(view) }.as_bool();
                // SAFETY: 同上。
                unsafe {
                    let _ = ShowWindow(view, SW_HIDE);
                }
                self.icon_view = Some(view);
                self.applied = true;
                log::info!(
                    "已隐藏桌面图标列表 ({ICON_VIEW_CLASS}={view:?}, 之前可见={vis})，壁纸层保持不变"
                );
                return true;
            }
        }

        // 回退方案：向 Progman 发送 0x7402 命令切换图标显示
        // SAFETY: 仅向已知系统窗口发送只读命令消息。
        unsafe {
            if let Ok(progman) = FindWindowW(w!("Progman"), PCWSTR::null()) {
                let _ = SendMessageW(
                    progman,
                    WM_COMMAND,
                    Some(windows::Win32::Foundation::WPARAM(0x7402)),
                    None,
                );
                self.hidden_by_command = true;
                self.applied = true;
                log::warn!("未找到桌面图标列表，改用 Progman 0x7402 命令隐藏桌面图标");
                return true;
            }
        }
        log::warn!("未能定位桌面图标层，跳过隐藏（可能为虚拟桌面/第三方桌面环境）");
        false
    }

    /// 恢复系统桌面图标（退出/崩溃恢复时调用）。
    pub fn restore(&mut self) {
        if !self.applied {
            return;
        }
        if let Some(view) = self.icon_view.take() {
            // SAFETY: 句柄来自系统查询，SW_SHOW 合法。
            unsafe {
                let _ = ShowWindow(view, SW_SHOW);
            }
            log::info!("已恢复桌面图标列表");
        } else if self.hidden_by_command {
            // SAFETY: 同上，再次发送命令切回可见状态。
            unsafe {
                if let Ok(progman) = FindWindowW(w!("Progman"), PCWSTR::null()) {
                    let _ = SendMessageW(
                        progman,
                        WM_COMMAND,
                        Some(windows::Win32::Foundation::WPARAM(0x7402)),
                        None,
                    );
                }
            }
            log::info!("已通过 0x7402 命令恢复桌面图标");
        }
        self.applied = false;
        self.hidden_by_command = false;
    }
}

impl Drop for DesktopLayer {
    fn drop(&mut self) {
        self.restore();
    }
}

/// 记录/读取"接管中"标记文件，用于崩溃后下次启动恢复桌面图标。
pub fn write_session_flag(hidden: bool) {
    let path = crate::util::state_path();
    let res = if hidden {
        std::fs::write(&path, b"hidden")
    } else {
        std::fs::remove_file(&path).or_else(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(e)
            }
        })
    };
    if let Err(e) = res {
        if e.kind() != std::io::ErrorKind::NotFound {
            log::warn!("写入桌面接管标记失败: {e}");
        }
    }
}

pub fn session_was_hidden() -> bool {
    crate::util::state_path().exists()
}

/// 尝试恢复上次异常退出时隐藏的桌面图标（启动早期调用）。
pub fn recover_stale_session() {
    if !session_was_hidden() {
        return;
    }
    log::warn!("检测到上次异常退出，恢复桌面图标层");
    // 原生图标层始终可见：只做恢复，绝不再短暂隐藏。
    let mut layer = DesktopLayer::new();
    layer.restore();
    write_session_flag(false);
}

/// 重绘/刷新桌面（隐藏或恢复图标后让壁纸重绘）。
pub fn refresh_desktop() {
    let desktop = crate::util::user_desktop_dir();
    let wide: Vec<u16> = desktop
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: 仅传只读路径指针并向已知窗口发消息。
    unsafe {
        // 合并成一条「目录已更新」通知：Explorer 会重读整个桌面目录，
        // 比逐文件通知便宜，也比单纯 WM_SETTINGCHANGE 更容易立即处理。
        SHChangeNotify(
            SHCNE_UPDATEDIR,
            SHCNF_PATHW,
            Some(wide.as_ptr() as *const std::ffi::c_void),
            None,
        );
        if let Ok(progman) = FindWindowW(w!("Progman"), PCWSTR::null()) {
            let _ = PostMessageW(
                Some(progman),
                windows::Win32::UI::WindowsAndMessaging::WM_SETTINGCHANGE,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_bare_style_drops_caption_and_frame() {
        // winit 在本机残留的样式；必须去掉标题栏/边框，避免 DWM 重画窗口框时闪出标题栏。
        let want = bare_overlay_style(0x16CB_0000);
        let removed =
            (WS_CAPTION.0 | WS_SYSMENU.0 | WS_THICKFRAME.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0)
                as isize;
        assert_eq!(want & removed, 0);
        assert_ne!(want & WS_POPUP.0 as isize, 0);
    }

    fn px(x: i32, y: i32, w: i32, h: i32) -> PxRect {
        PxRect { x, y, w, h }
    }

    fn mon(x: i32, y: i32, w: i32, h: i32, scale: f32, primary: bool) -> MonitorInfo {
        MonitorInfo {
            work: px(x, y, w, h),
            scale,
            primary,
        }
    }

    #[test]
    fn scale_at_picks_owning_monitor() {
        let mons = vec![
            mon(0, 0, 3840, 2088, 1.5, true),
            mon(3840, 0, 1920, 1080, 1.0, false),
        ];
        assert_eq!(scale_at(&mons, 100.0, 100.0), 1.5);
        assert_eq!(scale_at(&mons, 3900.0, 100.0), 1.0);
        // 缝隙处取最近中心，而不是随意回落到 1.0
        assert_eq!(scale_at(&mons, 3000.0, 2000.0), 1.5);
        assert_eq!(primary_scale(&mons), 1.5);
    }

    #[test]
    fn scale_at_falls_back_when_empty() {
        assert_eq!(scale_at(&[], 0.0, 0.0), 1.0);
        assert_eq!(primary_scale(&[]), system_scale().max(1.0));
    }

    /// 拔屏瞬间 `rcWork` 可能是空矩形（方案 §5）：必须判无效并回退主屏，
    /// 否则岛会按 0×0 工作区居中，落到屏幕外。
    #[test]
    fn empty_work_area_is_rejected() {
        assert!(!work_area_valid(px(0, 0, 0, 0)));
        assert!(!work_area_valid(px(0, 0, 1920, 0)));
        assert!(!work_area_valid(px(0, 0, 0, 1040)));
        assert!(work_area_valid(px(1920, 0, 1920, 1040)));
        // 任务栏在顶部时工作区原点非零，但仍然是有效工作区。
        assert!(work_area_valid(px(0, 72, 3840, 2016)));
    }

    #[test]
    fn icon_list_must_not_be_wallpaper_host() {
        assert!(is_icon_list_class("SysListView32"));
        assert!(is_icon_list_class("syslistview32"));
        // 回归保护：SHELLDLL_DefView 在部分系统上同时绘制壁纸，隐藏它会让壁纸变黑。
        assert!(!is_icon_list_class("SHELLDLL_DefView"));
        assert!(!is_icon_list_class("shelldll_defview"));
        assert!(!is_icon_list_class("WorkerW"));
        assert!(!is_icon_list_class("Progman"));
    }

    #[test]
    fn client_aligned_rect_compensates_top_border() {
        // 正常无边框窗口：窗口矩形就是工作区矩形。
        assert_eq!(
            client_aligned_rect(&px(0, 0, 3840, 2088), 0, 0),
            (0, 0, 3840, 2088)
        );
        // 1px 非客户区上边框：窗口上移 1px、加高 1px，客户区才从工作区顶端开始。
        // 回归保护：不补偿时屏幕第 1 行会露出 DWM 边框色（"顶端白线"）。
        assert_eq!(
            client_aligned_rect(&px(0, 0, 3840, 2088), 0, 1),
            (0, -1, 3840, 2089)
        );
        // 负坐标工作区（多屏在主屏左侧/上方）同样成立。
        assert_eq!(
            client_aligned_rect(&px(-1920, -80, 1920, 1000), 0, 1),
            (-1920, -81, 1920, 1001)
        );
        // 左右边框偏移也一并补偿（罕见，但逻辑一致）。
        assert_eq!(
            client_aligned_rect(&px(0, 0, 100, 100), 1, 1),
            (-1, -1, 101, 101)
        );
    }
}
