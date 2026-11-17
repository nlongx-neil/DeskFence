//! 灵动岛（Dynamic Island）的 Win32 侧支持：窗口查找、样式策略、贴顶定位、抑制探测。
//!
//! **关键约束**：岛窗口标题必须与主叠加层 `OVERLAY_TITLE` 不同（见 [`ISLAND_TITLE`]）。
//! 主叠加层的「强制非 topmost」看门狗是按标题查找窗口的（`desktop::overlay_hwnd`），
//! 同名会让看门狗把岛一起降级、或让 `overlay_hwnd()` 取到错误的窗口。

use super::PxRect;
use windows::core::HSTRING;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, GetSysColor, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    SYS_COLOR_INDEX,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_NOT_PRESENT, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, SetWindowLongPtrW, SystemParametersInfoW, GWL_EXSTYLE,
    SPI_GETHIGHCONTRAST, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};

/// `COLOR_WINDOWTEXT`（WM_SYSCOLOR 索引 8）。
const COLOR_WINDOWTEXT: SYS_COLOR_INDEX = SYS_COLOR_INDEX(8);
/// `HCF_HIGHCONTRASTON`。
const HCF_HIGHCONTRASTON: u32 = 0x0000_0001;

/// 岛窗口的 HWND 标题。绝不能等于 `desktop::OVERLAY_TITLE`。
pub const ISLAND_TITLE: &str = "DeskKeeper.Island";

/// 岛贴顶的安全边距（逻辑点，与 `theme::SPACE` 一致）。
pub const EDGE_MARGIN: f32 = 8.0;

/// 一次抑制判定结果；`quns` 为空表示走的是兜底判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Suppression {
    pub quns: Option<i32>,
    pub reason: &'static str,
}

impl Suppression {
    /// 日志用的一行描述，例如 `QUNS=3（D3D 全屏游戏）`。
    pub fn describe(&self) -> String {
        match self.quns {
            Some(code) => format!("QUNS={code}（{}）", self.reason),
            None => self.reason.to_string(),
        }
    }

    /// 抑制源是否属于"全屏/演示"。全屏时托盘气泡会把用户顶出，强提醒也不弹（方案 §4.2）。
    ///
    /// `quns` 为空表示走的是"前台窗口铺满显示器"兜底，本身就属于全屏。
    pub fn is_fullscreen(&self) -> bool {
        match self.quns {
            Some(code) => {
                code == QUNS_RUNNING_D3D_FULL_SCREEN.0
                    || code == QUNS_BUSY.0
                    || code == QUNS_PRESENTATION_MODE.0
            }
            None => true,
        }
    }
}

/// 岛窗口的扩展样式策略：`TOPMOST | TOOLWINDOW | NOACTIVATE`，不进任务栏/Alt+Tab。
///
/// 纯净函数，供单测钉死「岛含 TOPMOST」，见 `app/island.rs` 的样式对照测试。
pub fn island_ex_style(current: isize) -> isize {
    let add = (WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as isize;
    (current | add) & !(WS_EX_APPWINDOW.0 as isize)
}

/// 按标题查找岛窗口；窗口尚未创建时返回 `None`。
pub fn island_hwnd() -> Option<HWND> {
    // SAFETY: 只按唯一标题查找本进程窗口，失败返回 Err。
    unsafe { FindWindowW(None, &HSTRING::from(ISLAND_TITLE)).ok() }
}

/// 校正岛窗口扩展样式，并返回本次是否真的改过。
///
/// `eframe` 的 `with_always_on_top()` 会设置 `HWND_TOPMOST`，但任务栏按钮、
/// 激活行为仍需运行时兜底（与主叠加层同样的做法，见 `desktop::ensure_overlay_styles`）。
pub fn ensure_island_styles() -> bool {
    let Some(hwnd) = island_hwnd() else {
        return false;
    };
    // SAFETY: 只读查询扩展样式。
    let current = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let want = island_ex_style(current);
    if want == current {
        return false;
    }
    // SAFETY: hwnd 为本进程岛窗口，改扩展样式不会重建窗口。
    unsafe {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, want);
    }
    log::info!("岛窗口样式已校正：置顶 / 工具窗口 / 不抢焦点 / 不进任务栏（ex=0x{want:X}）");
    true
}

/// 岛窗口此刻的扩展样式（诊断/证据用）。
pub fn island_ex_style_now() -> Option<isize> {
    let hwnd = island_hwnd()?;
    // SAFETY: 只读查询。
    Some(unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) })
}

/// 扩展样式是否含 `WS_EX_TOPMOST`（纯净判断，便于单测）。
pub fn has_topmost(ex: isize) -> bool {
    ex & (WS_EX_TOPMOST.0 as isize) != 0
}

/// 扩展样式是否含 `WS_EX_NOACTIVATE`。
pub fn has_noactivate(ex: isize) -> bool {
    ex & (WS_EX_NOACTIVATE.0 as isize) != 0
}

/// 高对比度开启时返回系统「窗口文字」色（`COLORREF`），否则 `None`。
///
/// 只给岛卡片描边用：高对比度下白卡/深卡的 1px 8% 白边在纯色桌面上几乎看不见，
/// 换成系统色 2px 描边即可分辨边界（方案不扩成整套主题）。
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

/// 岛在目标工作区顶部居中时的**逻辑**位置（egui 点，用于 `with_position`）。
///
/// `work` 是物理像素工作区（已排除任务栏），`scale` 是该屏的 `pixels_per_point`。
/// 宽度按逻辑点给定，物理宽度四舍五入后再居中，保证左右留白尽量对称。
pub fn top_center(work: PxRect, scale: f32, width_pt: f32) -> (f32, f32) {
    let scale = scale.max(0.1);
    let phys_w = (width_pt * scale).round().max(1.0) as i32;
    let x = work.x + (work.w - phys_w) / 2;
    let y = work.y + (EDGE_MARGIN * scale).round() as i32;
    (x as f32 / scale, y as f32 / scale)
}

/// 光标当前是否落在岛卡片上（用 OS 光标位置 + 窗口矩形判定）。
///
/// 不能用 `WindowFromPoint`：岛是分层窗口，展开/收起那一帧窗口尺寸与 DWM 合成
/// 内容会短暂错位，命中测试会穿过透明像素返回下层窗口，导致悬停抖动。
/// 窗口矩形比卡片大一圈（给投影预留的外扩），因此要按 `inset_px` 收进来再判定，
/// 否则在卡片外围的透明区域也会触发展开。
pub fn cursor_over_island(inset_px: i32) -> bool {
    let Some(island) = island_hwnd() else {
        return false;
    };
    let mut pt = windows::Win32::Foundation::POINT::default();
    // SAFETY: pt 为栈上有效对象。
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return false;
    }
    let mut rect = RECT::default();
    // SAFETY: rect 为栈上有效对象。
    if unsafe { GetWindowRect(island, &mut rect) }.is_err() {
        return false;
    }
    let inset = inset_px.max(0);
    pt.x >= rect.left + inset
        && pt.x < rect.right - inset
        && pt.y >= rect.top + inset
        && pt.y < rect.bottom - inset
}

/// 当前前台窗口句柄（"粘贴到当前窗口"的目标；岛自身不抢焦点，所以它就是目标应用）。
pub fn foreground_hwnd() -> Option<isize> {
    // SAFETY: 只读查询。
    let hwnd = unsafe { GetForegroundWindow() };
    (!hwnd.0.is_null()).then_some(hwnd.0 as isize)
}

/// 当前是否应当抑制灵动岛；`None` 表示可以显示。
///
/// 判定顺序：`SHQueryUserNotificationState` → 锁屏兜底 → 前台窗口铺满显示器兜底。
/// 三次判定都失败时**不抑制**（宁可多显示一次，也不要静默丢提醒），并写日志。
pub fn suppression() -> Option<Suppression> {
    match query_quns() {
        Ok(code) => {
            // `QUNS_NOT_PRESENT` 同时覆盖「锁屏」和「屏保/显示器休眠」。只有输入桌面
            // 真的不可用时才算锁屏；否则（用户只是离开）岛是静默 + 不抢焦点的，
            // 正常提示即可，不必永久压制。
            if code == QUNS_NOT_PRESENT.0 {
                if locked_desktop() {
                    return Some(Suppression {
                        quns: Some(code),
                        reason: "锁屏/用户不在场",
                    });
                }
                log::debug!("QUNS=1 但输入桌面可用（屏保/显示器休眠），按可显示处理");
                return fullscreen_foreground();
            }
            if let Some(reason) = quns_reason(code) {
                return Some(Suppression {
                    quns: Some(code),
                    reason,
                });
            }
            // QUNS 认为可以通知，但浏览器 F11 / 无边框全屏这类场景它常仍返回
            // `ACCEPTS_NOTIFICATIONS`：用「前台窗口铺满显示器」做二级判定。
            fullscreen_foreground()
        }
        Err(e) => {
            log_quns_failure(&e);
            if locked_desktop() {
                return Some(Suppression {
                    quns: None,
                    reason: "输入桌面不可用（锁屏兜底判定）",
                });
            }
            fullscreen_foreground()
        }
    }
}

fn query_quns() -> windows::core::Result<i32> {
    // SAFETY: 只读查询系统通知状态。
    unsafe { SHQueryUserNotificationState() }.map(|state| state.0)
}

/// 把 QUNS 枚举值翻译成抑制原因；`None` 表示不抑制。
fn quns_reason(code: i32) -> Option<&'static str> {
    if code == QUNS_RUNNING_D3D_FULL_SCREEN.0 {
        Some("D3D 全屏游戏")
    } else if code == QUNS_BUSY.0 {
        Some("全屏独占/忙碌")
    } else if code == QUNS_PRESENTATION_MODE.0 {
        Some("演示模式")
    } else if code == QUNS_NOT_PRESENT.0 {
        Some("锁屏/用户不在场")
    } else {
        None
    }
}

/// `SHQueryUserNotificationState` 失败只记一次，避免每秒刷日志。
fn log_quns_failure(err: &windows::core::Error) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        log::warn!("SHQueryUserNotificationState 不可用（{err}），抑制判定改用兜底：锁屏/前台全屏");
    }
}

/// 拿不到输入桌面即视为锁屏（`OpenInputDesktop` 失败）。
fn locked_desktop() -> bool {
    // SAFETY: 打开的是当前输入桌面句柄，成功时立刻关闭。
    match unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) } {
        Ok(desk) => {
            let _ = unsafe { CloseDesktop(desk) };
            false
        }
        Err(_) => true,
    }
}

/// 前台窗口的客户区外框与所在显示器矩形一致（±2px）时视为全屏应用。
fn fullscreen_foreground() -> Option<Suppression> {
    // SAFETY: 只读查询前台窗口。
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return None;
    }
    if is_desktop_class(fg) {
        // 桌面/任务栏本身就是"铺满屏幕"的窗口，不能当成全屏应用。
        return None;
    }
    let mut wr = RECT::default();
    // SAFETY: wr 为栈上有效对象。
    if unsafe { GetWindowRect(fg, &mut wr) }.is_err() {
        return None;
    }
    let hmon = unsafe { MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: info 为栈上有效对象。
    if !unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
        return None;
    }
    const TOL: i32 = 2;
    let m = info.rcMonitor;
    let covers = (wr.left - m.left).abs() <= TOL
        && (wr.top - m.top).abs() <= TOL
        && (wr.right - m.right).abs() <= TOL
        && (wr.bottom - m.bottom).abs() <= TOL;
    covers.then(|| {
        log::debug!("全屏兜底判定命中：{}", describe_window(fg));
        Suppression {
            quns: None,
            reason: "前台窗口铺满显示器（兜底判定）",
        }
    })
}

/// 诊断用：`pid / 类名 / 窗口矩形`，全屏兜底命中时写进日志，便于排查误判。
fn describe_window(hwnd: HWND) -> String {
    let mut pid = 0u32;
    // SAFETY: pid 为栈上有效对象。
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let mut buf = [0u16; 64];
    // SAFETY: buf 长度正确。
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    let class = if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        "?".into()
    };
    format!("pid={pid} class={class}")
}

/// 前台窗口是否属于 shell 桌面/本进程（这些窗口铺满屏幕也不该触发抑制）。
fn is_desktop_class(hwnd: HWND) -> bool {
    // 本进程的窗口（叠加层/启动台/设置/岛）在 eframe 下类名是 winit 的默认
    // "Window Class"，只能按进程号排除；否则叠加层自己就会把岛永久抑制掉。
    let mut pid = 0u32;
    // SAFETY: pid 为栈上有效对象。
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == unsafe { GetCurrentProcessId() } {
        return true;
    }
    let mut buf = [0u16; 64];
    // SAFETY: buf 长度正确，hwnd 由系统提供。
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 {
        return false;
    }
    is_desktop_class_name(&String::from_utf16_lossy(&buf[..n as usize]))
}

/// 类名判定（纯净函数，便于单测）：桌面壳、任务栏与本进程窗口都不算"全屏应用"。
fn is_desktop_class_name(class: &str) -> bool {
    matches!(
        class,
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    ) || class.starts_with("DeskKeeper")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::desktop;

    /// 钉死样式对照：岛必须含 TOPMOST，主叠加层必须不含。
    ///
    /// 两者由同一个看门狗（按标题匹配窗口）维护层级，一旦岛被误当成叠加层降级，
    /// 或叠加层被误置顶，都是用户可见的"压住别人窗口"故障。
    #[test]
    fn island_topmost_overlay_not() {
        let island = island_ex_style(0);
        assert!(has_topmost(island), "岛必须带 WS_EX_TOPMOST");
        assert!(has_noactivate(island), "岛必须带 WS_EX_NOACTIVATE");
        assert!(
            island & (WS_EX_TOOLWINDOW.0 as isize) != 0,
            "岛必须带 WS_EX_TOOLWINDOW"
        );
        assert_eq!(
            island & (WS_EX_APPWINDOW.0 as isize),
            0,
            "岛不能带 WS_EX_APPWINDOW（不进任务栏/Alt+Tab）"
        );

        // 即使外部把 topmost 位塞给主叠加层，一轮看门狗巡检后也必须变回非 topmost。
        let overlay_in = island | (WS_EX_APPWINDOW.0 as isize);
        let overlay = desktop::overlay_after_watchdog(overlay_in);
        assert!(!has_topmost(overlay), "主叠加层必须保持非 topmost");
        assert!(has_noactivate(overlay), "主叠加层必须带 WS_EX_NOACTIVATE");
        assert!(
            overlay & (WS_EX_TOOLWINDOW.0 as isize) != 0,
            "主叠加层必须带 WS_EX_TOOLWINDOW"
        );
        assert_eq!(
            overlay & (WS_EX_APPWINDOW.0 as isize),
            0,
            "主叠加层不能带 WS_EX_APPWINDOW"
        );
    }

    /// 看门狗按标题匹配窗口：岛标题绝不能落进主叠加层的作用域。
    #[test]
    fn watchdog_scope_excludes_island() {
        assert_ne!(ISLAND_TITLE, desktop::OVERLAY_TITLE);
        assert!(
            !desktop::is_overlay_title(ISLAND_TITLE),
            "看门狗不能把岛当成主叠加层"
        );
        assert!(desktop::is_overlay_title(desktop::OVERLAY_TITLE));
    }

    /// 贴顶居中：工作区原点非零、混合 DPI 时都按物理像素居中。
    #[test]
    fn top_center_matches_work_area() {
        let work = PxRect {
            x: 1920,
            y: 0,
            w: 1920,
            h: 1040,
        };
        let (x, y) = top_center(work, 1.0, 320.0);
        assert_eq!((x, y), (2720.0, 8.0));

        // 150% 缩放：逻辑尺寸不变，返回的仍是逻辑坐标（物理 = 逻辑 × 1.5）。
        let hi = PxRect {
            x: 0,
            y: 0,
            w: 2880,
            h: 1560,
        };
        let (x, y) = top_center(hi, 1.5, 320.0);
        assert_eq!(x, 800.0);
        assert_eq!(y, 8.0);
        assert_eq!((x * 1.5) as i32, 1200, "物理像素仍居中");
        assert_eq!((y * 1.5) as i32, 12, "贴顶边距按 DPI 放大");

        // 任务栏在顶部：工作区原点非零，岛必须落在工作区顶端 + 8pt（§5）。
        let top_bar = PxRect {
            x: 0,
            y: 72,
            w: 3840,
            h: 2016,
        };
        let (_, y) = top_center(top_bar, 1.5, 368.0);
        assert_eq!(
            (y * 1.5) as i32,
            84,
            "任务栏在顶部时下移 8pt（12 物理像素）"
        );
    }

    /// 兜底判定必须放过桌面/任务栏，否则点一下桌面就会永久抑制岛。
    #[test]
    fn desktop_classes_are_not_fullscreen_apps() {
        for class in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "DeskKeeper.Island",
            "DeskKeeper 桌面整理层",
        ] {
            assert!(is_desktop_class_name(class), "{class} 不应算全屏应用");
        }
        for class in ["Chrome_WidgetWin_1", "ApplicationFrameWindow", "Notepad"] {
            assert!(!is_desktop_class_name(class), "{class} 应参与全屏判定");
        }
    }

    #[test]
    fn suppress_reasons_cover_required_sources() {
        assert!(quns_reason(QUNS_RUNNING_D3D_FULL_SCREEN.0).is_some());
        assert!(quns_reason(QUNS_BUSY.0).is_some());
        assert!(quns_reason(QUNS_PRESENTATION_MODE.0).is_some());
        assert!(quns_reason(QUNS_NOT_PRESENT.0).is_some());
        assert!(
            quns_reason(5).is_none(),
            "QUNS_ACCEPTS_NOTIFICATIONS 不抑制"
        );
    }

    /// 「全屏」判定决定强提醒要不要压掉气泡（方案 §4.2）。
    #[test]
    fn fullscreen_suppression_excludes_non_fullscreen_sources() {
        for code in [
            QUNS_BUSY.0,
            QUNS_RUNNING_D3D_FULL_SCREEN.0,
            QUNS_PRESENTATION_MODE.0,
        ] {
            assert!(
                Suppression {
                    quns: Some(code),
                    reason: "x"
                }
                .is_fullscreen(),
                "QUNS={code} 应算全屏"
            );
        }
        // 锁屏 / 屏保不是全屏，按原逻辑允许气泡（本就不可见）。
        assert!(!Suppression {
            quns: Some(QUNS_NOT_PRESENT.0),
            reason: "x"
        }
        .is_fullscreen());
        // 兜底判定本身就是"前台窗口铺满显示器"。
        assert!(Suppression {
            quns: None,
            reason: "前台窗口铺满显示器"
        }
        .is_fullscreen());
    }
}
