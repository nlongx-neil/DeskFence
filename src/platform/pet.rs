//! 桌面宠物的 Win32 支撑：窗口样式、物理像素定位、抑制判定、选图对话框。
//!
//! 宠物窗口是独立视口（标题与叠加层不同），因此不会被叠加层看门狗接管层级；
//! 这里只负责把它的扩展样式钉死为「置顶 + 不进任务栏/Alt+Tab + 不抢焦点」，
//! 并在每帧检查层级，防止被整理层或系统行为打回下方。

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_TRANSITIONS_FORCEDISABLED,
};
use windows::Win32::Graphics::Gdi::{
    CreateRectRgn, GetMonitorInfoW, GetWindowRgnBox, MonitorFromWindow, SetWindowRgn, HMONITOR,
    MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_NOT_PRESENT, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetClassNameW, GetClientRect, GetCursorPos, GetForegroundWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, SetWindowLongPtrW, SetWindowPos,
    GWL_EXSTYLE, GWL_STYLE, HWND_NOTOPMOST, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
    WS_THICKFRAME,
};

use super::PxRect;

/// 宠物窗口标题（`ViewportBuilder::with_title` 与样式校正共用）。
pub const PET_TITLE: &str = "DeskKeeper · 桌面宠物";
/// 到期/点击提示气泡窗口标题。
pub const BUBBLE_TITLE: &str = "DeskKeeper · 宠物提示";
/// 右键菜单窗口标题。
pub const MENU_TITLE: &str = "DeskKeeper · 宠物菜单";

/// 宠物窗口扩展样式：`TOPMOST | TOOLWINDOW | NOACTIVATE`，不进任务栏/Alt+Tab。
///
/// 允许置顶在所有普通窗口之上（用户拍板点 6），但仍由定位逻辑夹在工作区内，
/// 因此不会压住任务栏（任务栏不在 `rcWork` 里）。
pub fn pet_ex_style(current: isize) -> isize {
    let add = (WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as isize;
    (current | add) & !(WS_EX_APPWINDOW.0 as isize)
}

/// 气泡/菜单窗口只要「不抢焦点 + 不进任务栏」，层级由视口自身置顶。
pub fn popup_ex_style(current: isize) -> isize {
    let add = (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as isize;
    (current | add) & !(WS_EX_APPWINDOW.0 as isize)
}

/// 按标题查找窗口；窗口尚未创建时返回 `None`。
pub fn hwnd_of(title: &str) -> Option<HWND> {
    // SAFETY: 只读查询指定标题的顶层窗口。
    unsafe { FindWindowW(None, &HSTRING::from(title)).ok() }
}

pub fn pet_hwnd() -> Option<HWND> {
    hwnd_of(PET_TITLE)
}

/// 去掉 winit 残留的标题栏样式。
///
/// 本机 winit 即使请求 `with_decorations(false)` 仍会留下 `WS_CAPTION`
/// （style=0x16CB0000），Windows 11 会在窗口右上角画出关闭按钮。叠加层因为
/// 尺寸远大于工作区、按钮落在屏外而未暴露；宠物窗口小，必须显式清掉。
pub fn bare_style(current: isize) -> isize {
    let remove =
        (WS_CAPTION.0 | WS_SYSMENU.0 | WS_THICKFRAME.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0)
            as isize;
    (current & !remove) | WS_POPUP.0 as isize
}

/// 校正某个视口窗口的样式；返回窗口是否存在。
pub fn ensure_style(title: &str, is_pet: bool) -> bool {
    let Some(hwnd) = hwnd_of(title) else {
        return false;
    };
    // SAFETY: 只读查询窗口样式。
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
    let want_style = bare_style(style);
    if style != want_style {
        // SAFETY: hwnd 为本进程创建的视口窗口；去掉标题栏并让系统重算边框。
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_STYLE, want_style);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            // 去掉 Win11 在无边框窗口顶部描的 1px 系统色细线。
            let none = DWMWA_COLOR_NONE;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&none as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
    // SAFETY: 只读查询扩展样式。
    let current = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let want = if is_pet {
        pet_ex_style(current)
    } else {
        popup_ex_style(current)
    };
    if want != current {
        // SAFETY: hwnd 为本进程创建的视口窗口，修改样式不会重建窗口。
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, want);
        }
    }
    if is_pet {
        disable_dwm_transitions(hwnd);
        ensure_pet_on_top(hwnd);
    }
    clip_top_border(hwnd);
    true
}

/// 最近一次「重新抬升宠物」的日志时间（秒），异常时避免每帧刷日志。
static RAISE_LOGGED_SECS: AtomicU64 = AtomicU64::new(0);
/// 已确认抬升过的宠物窗口句柄：新窗口第一帧无条件钉一次 topmost。
///
/// `WS_EX_TOPMOST` 样式位可以被写入但窗口实际不在 topmost 层，因此不能只凭样式位
/// 判断新建窗口是否已置顶；首帧先真正 `SetWindowPos(HWND_TOPMOST)` 一次最稳妥。
static RAISED_HWND: AtomicIsize = AtomicIsize::new(0);
/// 上一帧是否看到整理层处于 topmost：只在 false→true 的跳变沿处理。
///
/// 若把「整理层是 topmost」当作持续条件，异常状态下会逐帧与整理层抢层级：
/// 4K 透明层每次改 z 序都会让 DWM 整屏重合成，表现为桌面闪一下。
static OVERLAY_TOP_SEEN: AtomicBool = AtomicBool::new(false);
/// 最近一次抬升宠物的时刻（进程内单调毫秒），异常状态下限频。
static LAST_RAISE_MS: AtomicU64 = AtomicU64::new(0);
/// 锁屏期间暂停「钉回 topmost」：让宠物落到锁屏画面之下，不再与锁屏争层级。
static PIN_PAUSED: AtomicBool = AtomicBool::new(false);

/// 进程内单调毫秒时间，用于层级修复限频。
fn now_ms() -> u64 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    EPOCH
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

/// 本次是否需要抬升宠物：新窗口首帧、宠物丢了 topmost、整理层刚被置顶（跳变沿）。
///
/// 稳态（宠物 topmost、整理层不是 topmost）返回 `false`，不做任何 `SetWindowPos`。
fn needs_top_raise(pet_topmost: bool, overlay_edge: bool, first_frame: bool) -> bool {
    first_frame || !pet_topmost || overlay_edge
}

/// 每帧把宠物钉在整理层之上。
///
/// 触发场景：视口刚创建、`Win+D` 显示桌面、外部置顶工具把整理层临时置顶。
/// 稳态只做只读查询；异常时才 `SetWindowPos(HWND_TOPMOST)`，不动位置/尺寸/焦点，
/// 且最多每 800ms 抬一次，避免与整理层形成帧率级的层级争夺（整屏重合成 = 闪屏）。
fn ensure_pet_on_top(hwnd: HWND) {
    // 锁屏期间不抢层级：宠物应老实待在锁屏画面之下。
    if PIN_PAUSED.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: 只读查询扩展样式。
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let pet_topmost = (ex & WS_EX_TOPMOST.0 as isize) != 0;
    // 整理层不存在（未启用、尚未创建）时无需考虑它。
    let overlay_topmost = hwnd_of(super::desktop::OVERLAY_TITLE).map(|overlay| {
        // SAFETY: 只读查询扩展样式。
        let oex = unsafe { GetWindowLongPtrW(overlay, GWL_EXSTYLE) };
        (oex & WS_EX_TOPMOST.0 as isize) != 0
    });
    let key = hwnd.0 as isize;
    let first_frame = RAISED_HWND.load(Ordering::Relaxed) != key;
    let overlay_top = overlay_topmost == Some(true);
    let was_overlay_top = OVERLAY_TOP_SEEN.swap(overlay_top, Ordering::Relaxed);
    let overlay_edge = overlay_top && !was_overlay_top;
    if !needs_top_raise(pet_topmost, overlay_edge, first_frame) {
        return;
    }
    if !first_frame && now_ms().saturating_sub(LAST_RAISE_MS.load(Ordering::Relaxed)) < 800 {
        return;
    }
    LAST_RAISE_MS.store(now_ms(), Ordering::Relaxed);
    // SAFETY: hwnd 为本进程视口；只调整层级，位置/尺寸/焦点都不变。
    let ok = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
    if ok.is_err() {
        let now = crate::util::now_secs();
        if now.saturating_sub(RAISE_LOGGED_SECS.load(Ordering::Relaxed)) >= 60 {
            RAISE_LOGGED_SECS.store(now, Ordering::Relaxed);
            log::warn!(
                "重新抬升宠物窗口失败：{}",
                windows::core::Error::from_thread()
            );
        }
        return;
    }
    RAISED_HWND.store(key, Ordering::Relaxed);
    if overlay_top {
        // 让整理层立刻回到普通层级，避免下一帧继续"反超"它。
        super::desktop::demote_overlay_from_topmost();
    }
    if first_frame {
        log::debug!("宠物窗口首帧已钉到 topmost 层");
        return;
    }
    let now = crate::util::now_secs();
    if now.saturating_sub(RAISE_LOGGED_SECS.load(Ordering::Relaxed)) >= 60 {
        RAISE_LOGGED_SECS.store(now, Ordering::Relaxed);
        log::info!("宠物窗口层级被系统/整理层压制，已重新抬到置顶");
    }
}

/// 关闭 DWM 对宠物窗口的显示/隐藏过渡动画。
///
/// 锁屏切换后系统会重新合成一次窗口，带过渡时会表现为宠物淡入淡出、甚至闪一下；
/// 宠物是常驻悬浮窗，不需要任何 DWM 过渡效果。每个窗口只设置一次。
fn disable_dwm_transitions(hwnd: HWND) {
    static DONE: AtomicIsize = AtomicIsize::new(0);
    let key = hwnd.0 as isize;
    if DONE.load(Ordering::Relaxed) == key {
        return;
    }
    let on: i32 = 1;
    // SAFETY: hwnd 为本进程视口窗口，属性值只读传递。
    let hr = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&on as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        )
    };
    if hr.is_ok() {
        DONE.store(key, Ordering::Relaxed);
    }
}

/// 当前会话是否处于锁屏/输入桌面不可用状态。
pub fn session_locked() -> bool {
    locked_desktop()
}

/// 锁屏开始/结束时暂停或恢复「宠物钉在 topmost 层」。
///
/// 锁屏画面是全屏置顶窗口；宠物若一直置顶，会和锁屏反复争层级，表现为宠物在
/// 锁屏画面上若隐若现。锁屏时把宠物降回普通层级（由锁屏盖住），解锁后再钉回去。
pub fn set_pin_paused(paused: bool) {
    PIN_PAUSED.store(paused, Ordering::Relaxed);
    if !paused {
        return;
    }
    let Some(hwnd) = pet_hwnd() else {
        return;
    };
    RAISED_HWND.store(0, Ordering::Relaxed);
    // SAFETY: hwnd 为本进程视口窗口，仅调整层级，不动位置/尺寸/焦点。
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
}

/// 锁屏/睡眠唤醒后修复宠物窗口：重新钉到 topmost 层并立刻重裁顶部细线。
///
/// 系统在锁屏切换时可能只保留了 `WS_EX_TOPMOST` 样式位，窗口实际层级已落到别的
/// 置顶窗口后面；只读样式位判断不出来，所以这里按「新窗口」重置一次，强制
/// `SetWindowPos(HWND_TOPMOST)`，让宠物回到置顶层顶部。
pub fn recover_pet_window() {
    if pet_hwnd().is_none() {
        return;
    }
    RAISED_HWND.store(0, Ordering::Relaxed);
    ensure_style(PET_TITLE, true);
}

/// 裁掉窗口顶部 1px：Win11 会在无边框窗口顶端描一条系统色细线（客户区比窗口下移 1px）,
/// `DWMWA_BORDER_COLOR` 在本机不生效，因此直接用窗口区域把这一行剪掉。
/// 区域坐标是窗口相对的，窗口移动后仍然有效。
///
/// 必须逐帧自愈：窗口被重新显示/改样式（winit 每帧下发视口属性）时系统会清掉区域，
/// 只看尺寸缓存会漏掉这种重置——气泡窗口正是这样一直带着那条线。
fn clip_top_border(hwnd: HWND) {
    let mut rect = RECT::default();
    // SAFETY: rect 为栈上有效对象。
    if unsafe { GetClientRect(hwnd, &mut rect) }.is_err() {
        return;
    }
    let size = (rect.right, rect.bottom);
    if size.0 <= 0 || size.1 <= 1 {
        return;
    }
    // 已有正确区域就不重复设置（GetWindowRgnBox 无区域时返回 0 或 1）。
    let mut have = RECT::default();
    // SAFETY: have 为栈上有效对象。
    if unsafe { GetWindowRgnBox(hwnd, &mut have) }.0 > 1
        && have.left == 0
        && have.top == 1
        && have.right == size.0
        && have.bottom == size.1
    {
        return;
    }
    // SAFETY: 区域交给系统管理，SetWindowRgn 成功后不要手动删除。
    let rgn = unsafe { CreateRectRgn(0, 1, size.0, size.1) };
    if rgn.is_invalid() {
        return;
    }
    // SAFETY: rgn 所有权转移给窗口；失败时系统不会接管。
    unsafe {
        SetWindowRgn(hwnd, Some(rgn), true);
    }
}

/// 窗口外框（物理像素）。
pub fn outer_rect(hwnd: HWND) -> Option<PxRect> {
    let mut r = RECT::default();
    // SAFETY: r 为栈上有效对象。
    if unsafe { GetWindowRect(hwnd, &mut r) }.is_err() {
        return None;
    }
    Some(PxRect {
        x: r.left,
        y: r.top,
        w: r.right - r.left,
        h: r.bottom - r.top,
    })
}

/// 把窗口左上角移到物理像素坐标（保持尺寸与 z 序，不激活）。
pub fn move_window(hwnd: HWND, x: f32, y: f32) -> bool {
    // SAFETY: hwnd 来自本进程视口；只移动位置，不改变尺寸/z 序/焦点。
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            x.round() as i32,
            y.round() as i32,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
        .is_ok()
    }
}

/// 全局光标位置（物理像素）。
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = windows::Win32::Foundation::POINT::default();
    // SAFETY: p 为栈上有效对象。
    if unsafe { GetCursorPos(&mut p) }.is_err() {
        return None;
    }
    Some((p.x, p.y))
}

/// 鼠标左键当前是否按下（拖动/菜单外点击判定用）。
pub fn left_down() -> bool {
    // SAFETY: GetAsyncKeyState 无指针参数。
    unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 }
}

/// 一次抑制判定结果；`quns` 为空表示走了兜底判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Suppression {
    pub quns: Option<i32>,
    pub reason: &'static str,
}

impl Suppression {
    /// 日志用的一行描述。
    pub fn describe(&self) -> String {
        match self.quns {
            Some(code) => format!("QUNS={code}（{}）", self.reason),
            None => self.reason.to_string(),
        }
    }

    /// 抑制源是否属于全屏/演示：全屏时连托盘气泡也会把用户顶出，因此一律排队。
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

/// 当前是否应抑制宠物提示；`None` 表示可以显示。
///
/// 判定顺序：`SHQueryUserNotificationState` → 锁屏兜底 → 前台窗口铺满显示器兜底。
/// 三次判定都失败时**不抑制**（宁可多显示一次，也不要静默丢提醒）。
pub fn suppression() -> Option<Suppression> {
    match query_quns() {
        Ok(code) => {
            // `QUNS_NOT_PRESENT` 同时覆盖锁屏与屏保/显示器休眠：只有输入桌面不可用
            // 才按锁屏处理；否则宠物不抢焦点，正常提示即可。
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
            // `ACCEPTS_NOTIFICATIONS`，因此再做一次「前台窗口铺满显示器」判定。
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

/// 前台窗口的外框与所在显示器矩形一致（±2px）时视为全屏应用。
fn fullscreen_foreground() -> Option<Suppression> {
    // SAFETY: 只读查询前台窗口。
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return None;
    }
    let class = class_name(fg);
    if is_desktop_class_name(&class) {
        // 桌面/任务栏/我们自己的窗口本身就"铺满屏幕"，不能当成全屏应用。
        return None;
    }
    let mut wr = RECT::default();
    // SAFETY: wr 为栈上有效对象。
    if unsafe { GetWindowRect(fg, &mut wr) }.is_err() {
        return None;
    }
    // SAFETY: 只读查询显示器信息。
    let hmon: HMONITOR = unsafe { MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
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
        log::debug!("全屏兜底判定命中：{class} pid={}", pid_of(fg));
        Suppression {
            quns: None,
            reason: "前台窗口铺满显示器（兜底判定）",
        }
    })
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    // SAFETY: buf 长度正确。
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        String::new()
    }
}

fn pid_of(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: pid 为栈上有效对象。
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// 这些窗口不属于「全屏应用」：桌面、任务栏，以及本项目自己的独立视口。
fn is_desktop_class_name(class: &str) -> bool {
    matches!(
        class,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "DeskKeeper 桌面整理层"
            | "DeskKeeper · 桌面宠物"
            | "DeskKeeper · 宠物提示"
            | "DeskKeeper · 宠物菜单"
    )
}

/// 弹出系统选图对话框；取消时返回 `None`。
///
/// `owner_title` 用于把对话框挂到设置窗口上（设置窗口是置顶的，不设 owner 会被它盖住）。
pub fn pick_image_file(owner_title: &str) -> Option<std::path::PathBuf> {
    let mut buf = [0u16; 1024];
    let filter: Vec<u16> = "图片\0*.png;*.jpg;*.jpeg\0所有文件\0*.*\0\0"
        .encode_utf16()
        .collect();
    let owner = hwnd_of(owner_title).unwrap_or_default();
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: w!("选择宠物图片"),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_EXPLORER,
        ..Default::default()
    };
    // SAFETY: 结构指针与字符串缓冲区在调用期间有效；系统以 NUL 结尾写回路径。
    if !unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    (len > 0).then(|| std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pet_style_is_topmost_toolwindow_noactivate() {
        let style = pet_ex_style(WS_EX_APPWINDOW.0 as isize);
        assert_eq!(style & WS_EX_TOPMOST.0 as isize, WS_EX_TOPMOST.0 as isize);
        assert_eq!(
            style & WS_EX_TOOLWINDOW.0 as isize,
            WS_EX_TOOLWINDOW.0 as isize
        );
        assert_eq!(
            style & WS_EX_NOACTIVATE.0 as isize,
            WS_EX_NOACTIVATE.0 as isize
        );
        assert_eq!(style & WS_EX_APPWINDOW.0 as isize, 0, "不能出现任务栏按钮");
    }

    #[test]
    fn popup_style_does_not_force_topmost() {
        let style = popup_ex_style(0);
        assert_eq!(style & WS_EX_TOPMOST.0 as isize, 0);
        assert_eq!(
            style & WS_EX_NOACTIVATE.0 as isize,
            WS_EX_NOACTIVATE.0 as isize
        );
    }

    #[test]
    fn pet_is_raised_only_when_layer_is_wrong() {
        // 稳态：宠物 topmost、整理层普通层级 → 不做 SetWindowPos（避免抖动）。
        assert!(!needs_top_raise(true, false, false));
        // 新窗口首帧无条件钉一次。
        assert!(needs_top_raise(true, false, true));
        // 宠物丢了 topmost → 必须抬回。
        assert!(needs_top_raise(false, false, false));
        // 整理层刚被置顶（跳变沿）→ 宠物反超一次；之后不再持续争夺。
        assert!(needs_top_raise(true, true, false));
    }

    #[test]
    fn bare_style_strips_caption_buttons() {
        // 本机 winit 实测残留的 style。
        let style = 0x16CB_0000isize;
        let bare = bare_style(style);
        assert_eq!(bare & WS_CAPTION.0 as isize, 0, "不能残留标题栏");
        assert_eq!(bare & WS_SYSMENU.0 as isize, 0, "不能残留关闭按钮");
        assert_eq!(bare & WS_THICKFRAME.0 as isize, 0);
        assert_eq!(bare & WS_POPUP.0 as isize, WS_POPUP.0 as isize);
        assert_eq!(bare & 0x1000_0000, 0x1000_0000, "WS_VISIBLE 必须保留");
    }

    #[test]
    fn desktop_classes_are_not_fullscreen_apps() {
        for class in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "DeskKeeper 桌面整理层",
            "DeskKeeper · 桌面宠物",
            "DeskKeeper · 宠物提示",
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
        assert!(!Suppression {
            quns: Some(QUNS_NOT_PRESENT.0),
            reason: "x"
        }
        .is_fullscreen());
        assert!(Suppression {
            quns: None,
            reason: "前台窗口铺满显示器"
        }
        .is_fullscreen());
    }
}
