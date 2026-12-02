//! 低级键盘钩子：拦截 `Win+D`，让系统不再切回原生桌面；并在名称文字选区存在时
//! 拦截光标所在名称区域上的 `Ctrl+C`，把复制请求投递给 UI 线程（叠加层不抢焦点，
//! 无法通过普通窗口消息收到键盘事件）。
//!
//! 另外承担空格快速预览的按键链路：仅当 UI 线程把「已选中唯一项、无编辑框、
//! 菜单未打开、叠加层可见」这一组合状态写进 `PREVIEW_ARMED`，且前台仍是系统桌面时，
//! 才吞掉空格的按下/抬起；其余任何情况一律透传。Esc 与预览面板内的 Ctrl+C 同样只在
//! 预览打开且光标位于面板内时拦截。
//!
//! 只在「Win 键按住 + D 键 + 无 Ctrl/Alt/Shift」时吞掉 D 的按下事件，
//! 其余按键（含 D 的抬起、Win+L / Win+G 等组合）全部原样透传。钩子运行在独立线程的
//! 消息循环里，进程退出（或崩溃）时由系统自动回收，不会残留系统级卡键。

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::Duration;

use crate::events::{BgEvent, EventSink, TrayCommand};

use windows::core::{BOOL, HSTRING};
use windows::Win32::Foundation::{
    CloseHandle, HINSTANCE, HWND, LPARAM, LRESULT, POINT, TRUE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};
use windows::Win32::UI::Controls::LVHITTESTINFO;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetDoubleClickTime, VK_A, VK_C, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END,
    VK_ESCAPE, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
    VK_NEXT, VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
    VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EnumChildWindows, EnumWindows, FindWindowW, GetAncestor, GetClassNameW,
    GetCursorPos, GetForegroundWindow, GetLayeredWindowAttributes, GetMessageW, GetShellWindow,
    GetWindowLongPtrW, IsIconic, IsWindowVisible, PostThreadMessageW, SendMessageTimeoutW,
    SetWindowsHookExW, UnhookWindowsHookEx, WindowFromPoint, GA_ROOT, GWL_EXSTYLE, HC_ACTION,
    HHOOK, KBDLLHOOKSTRUCT, LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, MSG, MSLLHOOKSTRUCT,
    SMTO_ABORTIFHUNG, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN,
    WM_MBUTTONDOWN, WM_QUIT, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_SYSKEYUP, WS_EX_LAYERED,
    WS_EX_TRANSPARENT,
};

/// 当前钩子句柄（0 表示未安装）。
static HOOK: AtomicIsize = AtomicIsize::new(0);
/// 鼠标钩子句柄（0 表示未安装）。
static MOUSE_HOOK: AtomicIsize = AtomicIsize::new(0);
/// 整理层是否可见（由 UI 线程写入）。隐藏时鼠标钩子负责「双击桌面空白恢复」。
static OVERLAY_VISIBLE: AtomicBool = AtomicBool::new(true);
/// 窗口身份：除 HWND 外同时记录 PID/TID，避免旧句柄销毁后被系统复用。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct WindowIdentity {
    hwnd: isize,
    pid: u32,
    tid: u32,
}

/// 最近一次真实鼠标按下发生在叠加层时的前台身份。
///
/// 叠加层是 `WS_EX_NOACTIVATE`，点击它不会改变前台窗口。这里由低级鼠标钩子在
/// 实际按下时记录，而不是等 egui 下一帧补记；任何外部窗口上的鼠标按下都会清除。
#[derive(Clone, Copy, Debug)]
struct DesktopInteraction {
    foreground: WindowIdentity,
}
static DESK_INTERACTION: Mutex<Option<DesktopInteraction>> = Mutex::new(None);
/// 当前唯一选中项的名称（由 UI 线程写入，仅用于空格判定日志）。
static PREVIEW_SELECTION: Mutex<Option<String>> = Mutex::new(None);

fn window_identity(hwnd: HWND) -> WindowIdentity {
    if hwnd.0.is_null() {
        return WindowIdentity::default();
    }
    let mut pid = 0u32;
    // SAFETY: 只读查询窗口所属线程和进程。
    let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    WindowIdentity {
        hwnd: hwnd.0 as isize,
        pid,
        tid,
    }
}

/// 当前前台为 NULL 时保留已有的桌面交互：最后一个应用退出会先经过这一过渡态。
/// 非 NULL 时必须仍是同一个窗口身份，防止 Alt+Tab 后抢外部应用的空格。
fn desktop_interaction_matches(interaction: DesktopInteraction, current: WindowIdentity) -> bool {
    current.hwnd == 0 || interaction.foreground == current
}

/// 在真实鼠标按下时建立/撤销桌面键盘上下文。只读命中测试，不吞鼠标消息。
fn note_pointer_target(pt: POINT) {
    let overlay = overlay_window();
    let hit_overlay = overlay.is_some_and(|overlay| {
        if !overlay_accepts_keyboard(overlay) {
            return false;
        }
        // SAFETY: 只读查询指定坐标下的窗口及根窗口。
        unsafe {
            let under = WindowFromPoint(pt);
            if under.0.is_null() {
                return false;
            }
            let under_root = GetAncestor(under, GA_ROOT);
            let overlay_root = GetAncestor(overlay, GA_ROOT);
            under == overlay || under_root == overlay || under_root == overlay_root
        }
    });
    if let Ok(mut slot) = DESK_INTERACTION.lock() {
        if hit_overlay {
            // SAFETY: 只读查询实际鼠标按下时的前台窗口。
            let fg = unsafe { GetForegroundWindow() };
            let foreground = window_identity(fg);
            *slot = Some(DesktopInteraction { foreground });
            log::debug!(
                "[preview-key] 建立桌面键盘上下文 fg=0x{:x} pid={} tid={}",
                foreground.hwnd,
                foreground.pid,
                foreground.tid
            );
        } else {
            // 点回同一个外部应用时前台句柄也不会变化，必须按鼠标目标显式失效。
            if slot.take().is_some() {
                log::debug!("[preview-key] 外部窗口鼠标按下，撤销桌面键盘上下文");
            }
        }
    }
}

/// 在每次键盘事件中观察前台变化，覆盖「Alt+Tab 离开又返回同一窗口」：
/// 仅在空格时比较 fg 会漏掉中间已经发生的所有权切换。
fn observe_desktop_interaction_foreground() {
    // SAFETY: 只读查询前台窗口。
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return;
    }
    let current = window_identity(fg);
    if let Ok(mut slot) = DESK_INTERACTION.lock() {
        if slot.is_some_and(|interaction| interaction.foreground != current) {
            *slot = None;
            log::debug!(
                "[preview-key] 前台切换至 fg=0x{:x}，撤销桌面键盘上下文",
                current.hwnd
            );
        }
    }
}

/// 叠加层交互上下文是否仍然成立。光标位置不参与键盘归属判定；点选后移到
/// 任务栏或预览面板不应使空格失效，点回外部窗口则由鼠标钩子明确清除状态。
fn overlay_context_active(fg: HWND) -> bool {
    let Ok(slot) = DESK_INTERACTION.lock() else {
        return false;
    };
    let Some(interaction) = *slot else {
        return false;
    };
    desktop_interaction_matches(interaction, window_identity(fg))
}

/// 由 UI 线程写入当前预览目标名称，空格判定日志里直接打印。
pub fn set_preview_selection(name: Option<String>) {
    if let Ok(mut slot) = PREVIEW_SELECTION.lock() {
        *slot = name;
    }
}

/// 上一次左键按下（时刻 + 屏幕物理坐标），用于自行判定双击。
static LAST_CLICK: Mutex<Option<(std::time::Instant, i32, i32)>> = Mutex::new(None);
/// 整理层隐藏时桌面上被图标/名称占用的格子（屏幕物理像素 x/y/w/h）。
/// 仅作为命中测试拿不到结果时的兜底估计：首选是让桌面图标列表控件自己做命中测试。
static DESK_ICON_RECTS: Mutex<Vec<(i32, i32, i32, i32)>> = Mutex::new(Vec::new());

/// 由 UI 线程写入：整理层是否可见。
pub fn set_overlay_visible(visible: bool) {
    OVERLAY_VISIBLE.store(visible, Ordering::Relaxed);
    // 隐藏/恢复都使旧的桌面点击失效，避免重新显示后复活过期键盘所有权。
    if let Ok(mut slot) = DESK_INTERACTION.lock() {
        *slot = None;
    }
    if visible {
        // 恢复显示后清掉旧点击，避免隐藏期间的半次点击与下一次单击拼成双击。
        if let Ok(mut slot) = LAST_CLICK.lock() {
            *slot = None;
        }
    }
}

/// 由 UI 线程写入：桌面上被图标占用的格子（屏幕物理像素）。
pub fn set_desktop_icon_rects(rects: Vec<(i32, i32, i32, i32)>) {
    if let Ok(mut slot) = DESK_ICON_RECTS.lock() {
        *slot = rects;
    }
}
/// 钩子线程 ID，用于投递 WM_QUIT。
static THREAD_ID: AtomicU32 = AtomicU32::new(0);
/// Win 键是否按住（由钩子事件维护）。
static WIN_DOWN: AtomicBool = AtomicBool::new(false);

/// 钩子是否处于活动状态（线程退出前置 false）。
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// 当前存在名称文字选区时，选区的屏幕物理矩形（用于限定 Ctrl+C 拦截范围）。
/// `COPY_ARMED` 为 true 表示矩形有效；钩子只会在光标位于该矩形内时吞掉 Ctrl+C，
/// 光标离开后 Ctrl+C 完全透传，不影响其它程序。
static COPY_ARMED: AtomicBool = AtomicBool::new(false);
static COPY_X0: AtomicI32 = AtomicI32::new(0);
static COPY_Y0: AtomicI32 = AtomicI32::new(0);
static COPY_X1: AtomicI32 = AtomicI32::new(0);
static COPY_Y1: AtomicI32 = AtomicI32::new(0);

/// 拦截 Win+D 后把事件投递给 UI 线程的通道。
static SINK: Mutex<Option<EventSink>> = Mutex::new(None);

/// 空格预览是否处于「可以接管空格」的状态（由 UI 线程每帧写入）。
static PREVIEW_ARMED: AtomicBool = AtomicBool::new(false);
/// 叠加层是否允许无条件接管空格（无编辑框 / 无菜单 / 无设置页 / 叠加层可见）。
///
/// 与 [`PREVIEW_ARMED`] 的区别：armed 依赖"已有唯一选中项"，而鼠标点选后的一帧内
/// UI 还没处理点击，armed 必然滞后。允许接管时钩子先把空格转交 UI，由 UI 在
/// 处理完本帧点击后再决定打开/忽略，从根上消除"点选后立刻按空格失效"的竞争。
static SPACE_CAPTURE_ALLOWED: AtomicBool = AtomicBool::new(false);
/// 预览面板是否已打开（决定 Esc / Ctrl+C 是否可拦截）。
static PREVIEW_ACTIVE: AtomicBool = AtomicBool::new(false);
/// 预览面板的屏幕物理矩形（用于限定 Esc / Ctrl+C 的拦截范围）。
static PREVIEW_RECT: Mutex<Option<(i32, i32, i32, i32)>> = Mutex::new(None);
/// 空格按下是否已被本次预览吞掉；用于吞掉对应的抬起，并抑制长按产生的重复按下。
/// 资源管理器链路只用于去重（按键本身透传），桌面链路才是真正的吞键。
static SPACE_CAPTURED: AtomicBool = AtomicBool::new(false);
/// 本次空格按下是否由我们吞掉（仅桌面链路为 true），决定抬起是否也要吞掉。
static SPACE_SWALLOWED: AtomicBool = AtomicBool::new(false);
/// 空格键当前是否处于按下状态（含未被接管的按下）。
///
/// 只用于识别自动重复：如果第一次按下没有被接管，那么在选择/焦点中途变化后
/// 长按产生的重复按下也不能突然开始触发预览。
static SPACE_HELD: AtomicBool = AtomicBool::new(false);

/// 盒子多选键盘是否可接管（UI 线程每帧写入：叠加层可见、无编辑框、无菜单、
/// 已聚焦某个展开的盒子）。只有该状态为 true 且前台仍是桌面时，方向键 /
/// Ctrl+A / Esc 才会被吞掉并转交 UI 线程。
static NAV_ARMED: AtomicBool = AtomicBool::new(false);

/// 桌面多选的键盘是否可接管：叠加层可见、无编辑框、无菜单时置 true。
/// 盒子有焦点时 `NAV_ARMED` 优先；两者都为 false 时按键完全透传。
static DESK_SELECT_ARMED: AtomicBool = AtomicBool::new(false);

/// 全屏启动台是否打开。启动台是独立前台窗口，此时 Win+D 交还系统处理
/// （否则会与「最小化所有普通窗口」的自实现逻辑叠加，导致启动台自己被藏起来）。
static LAUNCHER_OPEN: AtomicBool = AtomicBool::new(false);

/// 启动台热键是否为 `Win+Space`。该组合被系统（输入法切换）保留，
/// `RegisterHotKey` 必然返回 1409，改由本钩子拦截实现。
static LAUNCHER_WIN_SPACE: AtomicBool = AtomicBool::new(false);

/// 设置页是否正在录制快捷键：录制期间吞掉按键并记录组合，供设置页显示。
static CAPTURE_ACTIVE: AtomicBool = AtomicBool::new(false);
/// 最近一次录制到的组合键（如 `Ctrl+Shift+V`）。
static CAPTURED_COMBO: Mutex<Option<String>> = Mutex::new(None);
/// 录制时被吞掉按下的非修饰键（0 = 无），其抬起事件也要吞掉。
static CAPTURE_SWALLOW_VK: AtomicU32 = AtomicU32::new(0);

/// D 键虚拟键码。
const VK_D: u32 = 0x44;

/// 安装 Win+D 拦截钩子。返回是否安装成功（失败仅记录日志）。
pub fn install(sink: EventSink) -> bool {
    if ACTIVE.load(Ordering::Relaxed) {
        return true;
    }
    if let Ok(mut slot) = SINK.lock() {
        *slot = Some(sink);
    }
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("win-d-hook".into())
        .spawn(move || hook_thread(tx));
    if let Err(e) = spawned {
        log::warn!("启动 Win+D 钩子线程失败: {e}");
        return false;
    }
    match rx.recv_timeout(Duration::from_millis(1500)) {
        Ok(ok) => ok,
        Err(e) => {
            log::warn!("等待 Win+D 钩子安装结果超时: {e}");
            false
        }
    }
}

/// 卸载钩子：唤醒钩子线程，由线程自身调用 `UnhookWindowsHookEx`。
pub fn uninstall() {
    COPY_ARMED.store(false, Ordering::Relaxed);
    PREVIEW_ARMED.store(false, Ordering::Relaxed);
    SPACE_CAPTURE_ALLOWED.store(false, Ordering::Relaxed);
    PREVIEW_ACTIVE.store(false, Ordering::Relaxed);
    SPACE_CAPTURED.store(false, Ordering::Relaxed);
    SPACE_SWALLOWED.store(false, Ordering::Relaxed);
    SPACE_HELD.store(false, Ordering::Relaxed);
    NAV_ARMED.store(false, Ordering::Relaxed);
    LAUNCHER_OPEN.store(false, Ordering::Relaxed);
    DESK_SELECT_ARMED.store(false, Ordering::Relaxed);
    if let Ok(mut slot) = DESK_INTERACTION.lock() {
        *slot = None;
    }
    if let Ok(mut rect) = PREVIEW_RECT.lock() {
        *rect = None;
    }
    let tid = THREAD_ID.load(Ordering::Relaxed);
    if tid == 0 {
        return;
    }
    // SAFETY: 向本进程创建的钩子线程投递退出消息，不涉及其它窗口。
    unsafe {
        let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
    }
    // 稍等线程清理，最多 300ms；失败也不阻塞退出（进程终止时系统会移除钩子）。
    for _ in 0..30 {
        if !ACTIVE.load(Ordering::Relaxed) && HOOK.load(Ordering::Relaxed) == 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    log::warn!("Win+D 钩子线程未在 300ms 内退出，交由系统随进程回收");
}

/// 设置名称文字选区的屏幕物理矩形；`None` 表示当前没有选区，Ctrl+C 完全透传。
///
/// 先写坐标再置 armed，避免钩子线程读到半更新状态；清除时先置 false。
pub fn set_copy_region(rect: Option<(i32, i32, i32, i32)>) {
    match rect {
        Some((x0, y0, x1, y1)) => {
            COPY_X0.store(x0, Ordering::Relaxed);
            COPY_Y0.store(y0, Ordering::Relaxed);
            COPY_X1.store(x1, Ordering::Relaxed);
            COPY_Y1.store(y1, Ordering::Relaxed);
            COPY_ARMED.store(true, Ordering::Relaxed);
        }
        None => COPY_ARMED.store(false, Ordering::Relaxed),
    }
}

/// 由 UI 线程每帧写入：当前是否允许空格打开/关闭快速预览。
pub fn set_preview_armed(armed: bool) {
    PREVIEW_ARMED.store(armed, Ordering::Relaxed);
}

/// 由 UI 线程每帧写入：叠加层是否允许无条件接管空格（与是否已有选中项无关）。
pub fn set_space_capture_allowed(allowed: bool) {
    SPACE_CAPTURE_ALLOWED.store(allowed, Ordering::Relaxed);
}

/// 由 UI 线程每帧写入：是否允许接管盒子多选的方向键 / Ctrl+A / Esc。
pub fn set_nav_armed(armed: bool) {
    NAV_ARMED.store(armed, Ordering::Relaxed);
}

/// 由 UI 线程每帧写入：桌面多选是否允许接管 Ctrl+A / Esc（盒子无焦点时生效）。
pub fn set_desk_select_armed(armed: bool) {
    DESK_SELECT_ARMED.store(armed, Ordering::Relaxed);
}

/// 由 UI 线程写入：全屏启动台是否打开（打开时 Win+D 交还系统处理）。
pub fn set_launcher_open(open: bool) {
    LAUNCHER_OPEN.store(open, Ordering::Relaxed);
}

/// 由 UI 线程按配置写入：启动台热键是否为 `Win+Space`（该组合由钩子接管）。
pub fn set_launcher_win_space(enabled: bool) {
    LAUNCHER_WIN_SPACE.store(enabled, Ordering::Relaxed);
}

/// 开始录制快捷键：钩子会吞掉后续按键并记录组合。
pub fn begin_hotkey_capture() {
    if let Ok(mut slot) = CAPTURED_COMBO.lock() {
        *slot = None;
    }
    CAPTURE_SWALLOW_VK.store(0, Ordering::Relaxed);
    CAPTURE_ACTIVE.store(true, Ordering::Relaxed);
}

/// 结束录制（提交或取消都会调用）。
pub fn end_hotkey_capture() {
    CAPTURE_ACTIVE.store(false, Ordering::Relaxed);
    CAPTURE_SWALLOW_VK.store(0, Ordering::Relaxed);
    if let Ok(mut slot) = CAPTURED_COMBO.lock() {
        *slot = None;
    }
}

/// 是否正在录制快捷键（设置窗口据此拦截 Esc 关闭）。
pub fn is_capturing() -> bool {
    CAPTURE_ACTIVE.load(Ordering::Relaxed)
}

/// 取走最近一次录制到的组合键；没有新结果时返回 `None`。
pub fn take_captured_combo() -> Option<String> {
    CAPTURED_COMBO.lock().ok().and_then(|mut slot| slot.take())
}

/// 由 UI 线程每帧写入：预览面板是否已打开。
pub fn set_preview_active(active: bool) {
    PREVIEW_ACTIVE.store(active, Ordering::Relaxed);
    // 预览关闭后解除空格标记，避免下一次空格被误判为「重复按下」。
    // 但按键仍被按住时不能清：空格本身关闭预览后，后续自动重复应继续被吞掉，
    // 直到真正抬起；否则前台会收到一次没有按下的抬起事件。
    if !active && !SPACE_HELD.load(Ordering::Relaxed) {
        SPACE_CAPTURED.store(false, Ordering::Relaxed);
        SPACE_SWALLOWED.store(false, Ordering::Relaxed);
    }
}

/// 由 UI 线程每帧写入：预览面板的屏幕物理矩形，用于限定 Esc / Ctrl+C。
pub fn set_preview_rect(rect: Option<(i32, i32, i32, i32)>) {
    if let Ok(mut slot) = PREVIEW_RECT.lock() {
        *slot = rect;
    }
}

/// 指针下的窗口是否属于系统桌面（Progman / WorkerW / 图标列表）。
fn desktop_window_at(x: i32, y: i32) -> bool {
    // SAFETY: 纯查询调用，不持有任何指针。
    unsafe {
        let hwnd = WindowFromPoint(POINT { x, y });
        if hwnd.0.is_null() {
            return false;
        }
        let mut buf = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut buf);
        let cls = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
        matches!(cls.as_str(), "Progman" | "WorkerW" | "SysListView32")
    }
}

/// 桌面图标列表控件（`SysListView32`，`SHELLDLL_DefView` 的子窗口）。
///
/// 不用 `WindowFromPoint` 找它：桌面在部分 Windows 版本上被 `WorkerW` 覆盖，
/// 空白处命中的是壁纸窗口而非图标列表，那样永远拿不到图标的命中结果。
fn desktop_icon_list() -> Option<HWND> {
    struct Ctx {
        found: Option<HWND>,
    }
    unsafe extern "system" fn child_cb(h: HWND, data: LPARAM) -> BOOL {
        // SAFETY: data 指向调用期间有效的 Ctx。
        let ctx = unsafe { &mut *(data.0 as *mut Ctx) };
        let mut buf = [0u16; 64];
        // SAFETY: buf 长度正确。
        let n = unsafe { GetClassNameW(h, &mut buf) };
        if n > 0
            && String::from_utf16_lossy(&buf[..n as usize]).eq_ignore_ascii_case("SysListView32")
        {
            ctx.found = Some(h);
            return BOOL(0);
        }
        TRUE
    }
    unsafe extern "system" fn top_cb(h: HWND, data: LPARAM) -> BOOL {
        // SAFETY: 同 child_cb。
        let ctx = unsafe { &mut *(data.0 as *mut Ctx) };
        if ctx.found.is_some() {
            return BOOL(0);
        }
        let mut buf = [0u16; 64];
        // SAFETY: buf 长度正确。
        let n = unsafe { GetClassNameW(h, &mut buf) };
        if n <= 0 {
            return TRUE;
        }
        let cls = String::from_utf16_lossy(&buf[..n as usize]);
        if cls.eq_ignore_ascii_case("Progman") || cls.eq_ignore_ascii_case("WorkerW") {
            let mut sub = Ctx { found: None };
            let d = LPARAM(&mut sub as *mut Ctx as isize);
            // SAFETY: 回调签名与 EnumChildWindows 约定一致，d 在调用期间有效。
            let _ = unsafe { EnumChildWindows(Some(h), Some(child_cb), d) };
            if sub.found.is_some() {
                ctx.found = sub.found;
                return BOOL(0);
            }
        }
        TRUE
    }

    let mut ctx = Ctx { found: None };
    let data = LPARAM(&mut ctx as *mut Ctx as isize);
    // SAFETY: 回调签名与 EnumWindows 约定一致，data 在调用期间有效。
    let _ = unsafe { EnumWindows(Some(top_cb), data) };
    ctx.found
}

/// 让桌面图标列表控件自己做命中测试：`Some(-1)` 是空白处，`Some(i)` 压在图标 i 上
/// （图标格包含名称文字），`None` 表示跨进程查询失败。
///
/// 为什么不用布局网格估计：网格只是我们自己的排布，系统桌面图标的实际位置由资源管理器
/// 决定，两者可能错位；错位时双击图标会被误判成「空白处」而错误地切换整理层。
fn desktop_icon_index_at(list: HWND, x: i32, y: i32) -> Option<i32> {
    /// `LVM_HITTEST`（`LVM_FIRST + 18`）：跨进程发送时 `LVHITTESTINFO` 必须在目标进程内存里。
    const LVM_HITTEST: u32 = 0x1012;
    /// 未收到回复的哨兵值（正常回复只会是图标序号或 -1）。
    const HIT_TEST_NO_REPLY: i32 = -2;
    // SAFETY: 只做跨进程查询，句柄与远程内存在返回前全部释放。
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(list, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let proc = OpenProcess(
            PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_VM_WRITE,
            false,
            pid,
        )
        .ok()?;
        let size = std::mem::size_of::<LVHITTESTINFO>();
        let remote = VirtualAllocEx(proc, None, size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        if remote.is_null() {
            let _ = CloseHandle(proc);
            return None;
        }
        let mut client = POINT { x, y };
        let result = if ScreenToClient(list, &mut client).0 == 0 {
            None
        } else {
            // `iItem` 预填哨兵值：超时/失败时列表控件不会写回，据此区别于真正的 -1（空白）。
            let mut info = LVHITTESTINFO {
                pt: client,
                ..Default::default()
            };
            info.iItem = HIT_TEST_NO_REPLY;
            let mut written = 0usize;
            if WriteProcessMemory(
                proc,
                remote,
                &info as *const _ as *const core::ffi::c_void,
                size,
                Some(&mut written),
            )
            .is_err()
            {
                None
            } else {
                // 超时版本：钩子线程上同步等资源管理器会拖慢全局鼠标，超时就退回网格估计。
                let mut reply = 0usize;
                let _ = SendMessageTimeoutW(
                    list,
                    LVM_HITTEST,
                    WPARAM(0),
                    LPARAM(remote as isize),
                    SMTO_ABORTIFHUNG,
                    50,
                    Some(&mut reply),
                );
                let mut out = LVHITTESTINFO::default();
                let mut read = 0usize;
                ReadProcessMemory(
                    proc,
                    remote,
                    &mut out as *mut _ as *mut core::ffi::c_void,
                    size,
                    Some(&mut read),
                )
                .ok()
                .map(|_| out.iItem)
                .filter(|&item| item >= -1)
            }
        };
        let _ = VirtualFreeEx(proc, remote, 0, MEM_RELEASE);
        let _ = CloseHandle(proc);
        result
    }
}

/// 该方法落在「已占用格」里的兜底估计（仅在拿不到列表控件命中结果时使用）。
fn desk_grid_blank_at(x: i32, y: i32) -> bool {
    match DESK_ICON_RECTS.lock() {
        Ok(rects) => !rects.iter().any(|&(rx, ry, rw, rh)| {
            x >= rx && x < rx + rw.max(1) && y >= ry && y < ry + rh.max(1)
        }),
        Err(_) => true,
    }
}

/// 该点是否落在桌面「空白处」：命中系统桌面窗口，且不压在图标（含图标名称）上。
fn desktop_blank_at(x: i32, y: i32) -> bool {
    if !desktop_window_at(x, y) {
        return false;
    }
    match desktop_icon_list() {
        // 交给图标列表控件自己做命中测试，只有真正空白处才算空白。
        Some(list) => desktop_icon_index_at(list, x, y)
            .map_or_else(|| desk_grid_blank_at(x, y), |item| item < 0),
        None => desk_grid_blank_at(x, y),
    }
}

/// 低级鼠标钩子过程：记录桌面键盘上下文，并在整理层隐藏时判定
/// 「双击桌面空白处」。所有事件原样透传，不影响正常鼠标输入。
unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let msg = wparam.0 as u32;
        if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN) {
            // SAFETY: HC_ACTION 的鼠标按下事件中，lparam 指向有效的 MSLLHOOKSTRUCT。
            let ms = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            note_pointer_target(ms.pt);
        }
    }
    if code == HC_ACTION as i32
        && wparam.0 as u32 == WM_LBUTTONDOWN
        && !OVERLAY_VISIBLE.load(Ordering::Relaxed)
    {
        // SAFETY: HC_ACTION 时 lparam 指向有效的 MSLLHOOKSTRUCT。
        let ms = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let (x, y) = (ms.pt.x, ms.pt.y);
        let now = std::time::Instant::now();
        // SAFETY: 纯查询。
        let interval = Duration::from_millis(unsafe { GetDoubleClickTime() } as u64);
        let prev = LAST_CLICK
            .lock()
            .ok()
            .and_then(|mut s| s.replace((now, x, y)));
        if let Some((t0, x0, y0)) = prev {
            if now.saturating_duration_since(t0) <= interval
                && (x - x0).abs() <= 4
                && (y - y0).abs() <= 4
                && desktop_blank_at(x, y)
            {
                if let Ok(mut slot) = LAST_CLICK.lock() {
                    *slot = None;
                }
                if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                    log::info!("双击桌面空白处：请求恢复整理层");
                    sink.emit(BgEvent::DesktopDoubleClicked);
                }
            }
        }
    }
    // SAFETY: 原样透传，参数由系统提供。
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn hook_thread(tx: mpsc::Sender<bool>) {
    // SAFETY: 取本进程模块句柄；失败时以 null 句柄安装低级钩子。
    let module = unsafe { GetModuleHandleW(None) }.ok();
    let hook = unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(hook_proc),
            module.map(|m| HINSTANCE(m.0)),
            0,
        )
    };
    let hook = match hook {
        Ok(h) => h,
        Err(e) => {
            log::warn!("安装 Win+D 键盘钩子失败: {e}");
            let _ = tx.send(false);
            return;
        }
    };
    HOOK.store(hook.0 as isize, Ordering::Relaxed);
    // 鼠标钩子与键盘钩子共用本线程消息循环：整理层隐藏后双击桌面空白处恢复。
    // SAFETY: 同上，低级鼠标钩子全局安装。
    match unsafe {
        SetWindowsHookExW(
            WH_MOUSE_LL,
            Some(mouse_proc),
            module.map(|m| HINSTANCE(m.0)),
            0,
        )
    } {
        Ok(h) => {
            MOUSE_HOOK.store(h.0 as isize, Ordering::Relaxed);
            log::info!("桌面双击钩子已安装（WH_MOUSE_LL）");
        }
        Err(e) => log::warn!("安装桌面双击钩子失败: {e}"),
    }
    // SAFETY: 获取当前钩子线程 ID，仅用于卸载时投递 WM_QUIT。
    THREAD_ID.store(unsafe { GetCurrentThreadId() }, Ordering::Relaxed);
    ACTIVE.store(true, Ordering::Relaxed);
    log::info!("Win+D 拦截钩子已安装（WH_KEYBOARD_LL）");
    let _ = tx.send(true);

    // 钩子线程必须保持消息循环，否则系统不会派发低级键盘事件。
    let mut msg = MSG::default();
    loop {
        // SAFETY: msg 为栈上有效结构；本线程无窗口，仅等待消息。
        let res = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if res.0 == 0 || res.0 == -1 {
            break;
        }
    }

    ACTIVE.store(false, Ordering::Relaxed);
    // SAFETY: hook 由本线程安装且仍然有效，卸载一次即可。
    let _ = unsafe { UnhookWindowsHookEx(hook) };
    let mh = MOUSE_HOOK.swap(0, Ordering::Relaxed);
    if mh != 0 {
        // SAFETY: 鼠标钩子同样由本线程安装，卸载一次即可。
        let _ = unsafe { UnhookWindowsHookEx(HHOOK(mh as *mut core::ffi::c_void)) };
    }
    HOOK.store(0, Ordering::Relaxed);
    THREAD_ID.store(0, Ordering::Relaxed);
    log::info!("Win+D 拦截钩子已卸载");
}

/// 低级键盘钩子过程：只拦截 Win+D，其余一律透传。
unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        observe_desktop_interaction_foreground();
        // SAFETY: HC_ACTION 时 lparam 指向有效的 KBDLLHOOKSTRUCT。
        let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let msg = wparam.0 as u32;
        let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
        let vk = kb.vkCode;
        // 录制快捷键优先：吞掉按键并记录组合，避免同时触发系统快捷键
        // （例如录制 Win+Space 时不能顺手切换输入法或弹出开始菜单）。
        if CAPTURE_ACTIVE.load(Ordering::Relaxed) && capture_key(vk, down, up) {
            return LRESULT(1);
        }
        if vk == VK_LWIN.0 as u32 || vk == VK_RWIN.0 as u32 {
            if down {
                WIN_DOWN.store(true, Ordering::Relaxed);
            } else if up {
                WIN_DOWN.store(false, Ordering::Relaxed);
            }
        } else if vk == VK_D && down {
            // 只吞掉 D 的按下：系统看不到 Win+D 组合，不会进入显示桌面；
            // 抬起事件照常放行，让 shell 认为 Win 键与其它键组合过，避免单按 Win
            // 弹出开始菜单（把抬起也吞掉会触发该副作用）。
            // 不特殊放行 injected：自动化发送的 Win+D 同样应被拦截。
            if !modifiers_down() && win_down() && !LAUNCHER_OPEN.load(Ordering::Relaxed) {
                log::info!("已拦截 Win+D（改为自实现显示桌面：最小化/还原普通窗口）");
                // 不在钩子线程里做窗口枚举（可能较慢且会拖住键盘链）：
                // 只投递事件，由 UI 线程执行真正的最小化/还原。
                if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                    sink.emit(BgEvent::ToggleDesktop);
                }
                return LRESULT(1);
            }
        } else if vk == VK_SPACE.0 as u32 {
            // 只有真正的新按下才算一次触发；自动重复的按下归入 repeat 处理。
            let first_press = down && !SPACE_HELD.swap(true, Ordering::Relaxed);
            if up {
                SPACE_HELD.store(false, Ordering::Relaxed);
            }
            // 启动台热键 Win+Space：该组合被系统输入法切换占用，RegisterHotKey 必然
            // 失败，因此由钩子接管。设置窗口打开时不接管，交还系统处理。
            if down
                && LAUNCHER_WIN_SPACE.load(Ordering::Relaxed)
                && win_down()
                && !modifiers_down()
                && !crate::platform::message_window::settings_open()
            {
                if !SPACE_CAPTURED.swap(true, Ordering::Relaxed) {
                    log::info!("已拦截 Win+Space（打开/关闭启动台）");
                    if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                        sink.emit(BgEvent::Tray(TrayCommand::Launcher));
                    }
                }
                SPACE_SWALLOWED.store(true, Ordering::Relaxed);
                return LRESULT(1);
            }
            // 空格快速预览：桌面（叠加层）与资源管理器窗口两条独立链路。
            // 资源管理器是别的进程，只能按「前台窗口类名 + 焦点控件」判定；
            // COM 查询选中项放到常驻探测线程，钩子只做有上限（30ms）的等待，
            // 绝不在回调里直接执行可能阻塞的 Shell 调用。
            if down {
                let armed = PREVIEW_ARMED.load(Ordering::Relaxed);
                let allowed = SPACE_CAPTURE_ALLOWED.load(Ordering::Relaxed);
                // 只看前台窗口，不看光标位置：光标停在哪里与键盘归属无关。
                // 用光标判定会把「鼠标停在任务栏/预览面板上」误判成桌面不在前台。
                let desktop_fg = desktop_has_focus();
                let explorer_fg = crate::platform::explorer::space_target();
                let own_preview = crate::platform::explorer::preview_window_focused();
                let mods = modifiers_down();
                let win = win_down();
                // 空格预览三条必须同时成立，缺一不可：
                // 1. 桌面/叠加层持有键盘焦点（资源管理器由下面的分支单独判定）；
                // 2. 有唯一选中文件（armed）；
                // 3. 不在输入状态（allowed 已排除行内编辑、输入框、菜单与设置页）。
                // 不再用「只要 armed 就接管」兜底：前台应用（含正在输入的窗口）持有键盘时，
                // 桌面选区已经失效，绝不能抢空格。
                let desktop_branch = !mods && !win && allowed && armed && desktop_fg;
                // 资源管理器链路还要验证规则 2「有文件被选中」：前台是资源管理器窗口
                // 不代表有选中项。COM 查询交给常驻探测线程，钩子最多等待 30ms；
                // 超时/失败按「不满足」处理，直接透传空格。长按重复不再重复探测，
                // 沿用第一次按下的接管结果（SPACE_CAPTURED）。
                let explorer_selected = if !mods && !win && !desktop_branch {
                    match explorer_fg {
                        Some(hwnd) if first_press => {
                            crate::platform::explorer::explorer_space_selected(
                                hwnd,
                                std::time::Duration::from_millis(30),
                            )
                        }
                        Some(_) => SPACE_CAPTURED.load(Ordering::Relaxed),
                        None => false,
                    }
                } else {
                    false
                };
                let explorer_branch =
                    !mods && !win && !desktop_branch && (own_preview || explorer_selected);
                // SAFETY: 只读查询前台窗口。
                let fg_now = unsafe { GetForegroundWindow() };
                let overlay_ctx = overlay_context_active(fg_now);
                let preview_open = PREVIEW_ACTIVE.load(Ordering::Relaxed);
                let sel_name = PREVIEW_SELECTION.lock().ok().and_then(|g| g.clone());
                log::info!(
                    "[preview-key] 空格按下 armed={armed} allowed={allowed} desktop_fg={desktop_fg} overlay_ctx={overlay_ctx} explorer_fg={} explorer_selected={explorer_selected} preview_open={preview_open} own_preview={own_preview} sel={sel_name:?} mods={mods} win={win} captured={} {}",
                    explorer_fg.is_some(),
                    SPACE_CAPTURED.load(Ordering::Relaxed),
                    foreground_diag()
                );
                if !first_press
                    && (desktop_branch || explorer_branch)
                    && !SPACE_CAPTURED.load(Ordering::Relaxed)
                {
                    // 第一次按下没被接管（例如当时没有选中项/前台是输入框），
                    // 之后状态恰好变化也不能让长按重复突然触发预览。
                    log::info!("[preview-key] 空格重复按下（首次未接管），继续透传");
                } else if explorer_branch {
                    // 资源管理器链路已确认「有唯一选中文件」（explorer_selected），
                    // 三条规则全部满足才吞掉空格。长按产生的重复按下仍去重，
                    // 避免反复开关预览。
                    if !SPACE_CAPTURED.swap(true, Ordering::Relaxed) {
                        if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                            if own_preview {
                                log::info!("已拦截空格（关闭资源管理器快速预览）");
                                sink.emit(BgEvent::CloseExplorerPreview);
                            } else if let Some(hwnd) = explorer_fg {
                                log::info!("已拦截空格（打开/关闭资源管理器快速预览）");
                                sink.emit(BgEvent::ToggleExplorerPreview {
                                    hwnd: hwnd.0 as isize,
                                    cursor: crate::platform::explorer::cursor_pos()
                                        .unwrap_or((0, 0)),
                                });
                            }
                        }
                    } else {
                        log::info!("[preview-key] 空格重复按下（长按），已吞掉但不再触发");
                    }
                    SPACE_SWALLOWED.store(true, Ordering::Relaxed);
                    return LRESULT(1);
                } else if desktop_branch {
                    // 桌面链路：前台桌面 + 唯一选中 + 非输入态三条已在上方统一判定。
                    // 长按方块键会持续派发按下事件：只处理第一次，避免反复开关预览。
                    if !SPACE_CAPTURED.swap(true, Ordering::Relaxed) {
                        log::info!("已拦截空格（打开/关闭快速预览）");
                        if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                            sink.emit(BgEvent::TogglePreview);
                        }
                    } else {
                        log::info!("[preview-key] 空格重复按下（长按），已吞掉但不再触发");
                    }
                    SPACE_SWALLOWED.store(true, Ordering::Relaxed);
                    return LRESULT(1);
                } else {
                    // 未接管：把确切原因写进日志，而不是只留下一个“偶发失败”的现象。
                    let reason = if mods {
                        "有 Ctrl/Alt/Shift 修饰键"
                    } else if win {
                        "Win 键按下"
                    } else if !allowed {
                        "space_allowed=false（正在编辑/菜单或设置打开/叠加层不可见）"
                    } else if desktop_fg && !armed {
                        "桌面没有唯一选中项"
                    } else if explorer_fg.is_some() && !explorer_selected {
                        "资源管理器没有唯一选中文件"
                    } else if !armed {
                        "没有唯一选中项"
                    } else {
                        "桌面与资源管理器都不持有键盘焦点"
                    };
                    log::info!("[preview-key] 空格未接管：{reason}");
                }
            } else if up && SPACE_CAPTURED.swap(false, Ordering::Relaxed) {
                // 只有桌面链路吞掉了按下，抬起也必须吞掉，否则前台窗口会收到一次“无按下”的抬起。
                if SPACE_SWALLOWED.swap(false, Ordering::Relaxed) {
                    return LRESULT(1);
                }
            }
        } else if vk == VK_ESCAPE.0 as u32 && down {
            // 菜单 / 设置 / 启动台打开时，Esc 属于它们，不能拿来关预览。
            let esc_owned_by_overlay = !crate::platform::shell_menu::menu_open()
                && !LAUNCHER_OPEN.load(Ordering::Relaxed)
                && !crate::platform::message_window::settings_open();
            let external_preview = crate::platform::explorer::preview_window_exists();
            // 资源管理器正在重命名/搜索/打开菜单时空格都不接管，Esc 同理交还给它。
            let explorer_editing = crate::platform::explorer::foreground_is_explorer()
                && crate::platform::explorer::space_target().is_none();
            let can_close_preview = PREVIEW_ACTIVE.load(Ordering::Relaxed)
                && esc_owned_by_overlay
                && ((SPACE_CAPTURE_ALLOWED.load(Ordering::Relaxed) && desktop_has_focus())
                    || crate::platform::explorer::preview_window_focused()
                    || (external_preview && !explorer_editing));
            if can_close_preview {
                log::info!("已拦截 Esc（关闭快速预览）");
                if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                    sink.emit(BgEvent::ClosePreview);
                }
                return LRESULT(1);
            }
            // 无预览时 Esc = 清空多选（盒子优先，其次桌面）。
            if (NAV_ARMED.load(Ordering::Relaxed) || DESK_SELECT_ARMED.load(Ordering::Relaxed))
                && !alt_down()
                && !win_down()
                && desktop_is_foreground()
            {
                log::debug!("已拦截 Esc（清空多选）");
                if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                    sink.emit(BgEvent::ClearBoxSelection);
                }
                return LRESULT(1);
            }
        } else if vk == VK_A.0 as u32 && down {
            // Ctrl+A：盒子有焦点时选中盒子条目；否则全选桌面图标。
            let armed =
                NAV_ARMED.load(Ordering::Relaxed) || DESK_SELECT_ARMED.load(Ordering::Relaxed);
            if armed
                && ctrl_down()
                && !alt_down()
                && !shift_down()
                && !win_down()
                && desktop_is_foreground()
            {
                let box_focus = NAV_ARMED.load(Ordering::Relaxed);
                log::debug!(
                    "已拦截 Ctrl+A（{}）",
                    if box_focus {
                        "全选盒子条目"
                    } else {
                        "全选桌面图标"
                    }
                );
                if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                    sink.emit(if box_focus {
                        BgEvent::SelectAllBox
                    } else {
                        BgEvent::SelectAllDesktop
                    });
                }
                return LRESULT(1);
            }
        } else if down
            && (vk == VK_LEFT.0 as u32
                || vk == VK_RIGHT.0 as u32
                || vk == VK_UP.0 as u32
                || vk == VK_DOWN.0 as u32)
        {
            // 方向键：只在「已聚焦盒子 + 前台仍是桌面」时接管；Shift 表示扩展选区。
            if NAV_ARMED.load(Ordering::Relaxed)
                && !alt_down()
                && !win_down()
                && desktop_is_foreground()
            {
                let dir = if vk == VK_LEFT.0 as u32 {
                    crate::model::NavDir::Left
                } else if vk == VK_RIGHT.0 as u32 {
                    crate::model::NavDir::Right
                } else if vk == VK_UP.0 as u32 {
                    crate::model::NavDir::Up
                } else {
                    crate::model::NavDir::Down
                };
                let extend = shift_down();
                log::debug!(
                    "已拦截方向键 {:?}（extend={extend} shift={} ctrl={}）",
                    dir,
                    shift_down(),
                    ctrl_down()
                );
                if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                    sink.emit(BgEvent::NavKey { dir, extend });
                }
                return LRESULT(1);
            }
        } else if vk == VK_C.0 as u32 && down {
            // 预览面板内的 Ctrl+C 优先：把整份预览文本写入系统剪贴板。
            if PREVIEW_ACTIVE.load(Ordering::Relaxed)
                && cursor_in_preview()
                && ctrl_down()
                && !alt_or_shift_down()
                && !win_down()
            {
                log::info!("已拦截预览面板上的 Ctrl+C（转交 UI 线程复制全文）");
                if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                    sink.emit(BgEvent::CopyPreviewText);
                }
                return LRESULT(1);
            }
            // 名称文字选区存在、且光标仍停在选区内时才吞 Ctrl+C：
            // 叠加层带 WS_EX_NOACTIVATE，普通键盘消息到不了 egui，只能从这里转交。
            if ctrl_down() && !alt_or_shift_down() && !win_down() && copy_region_hit_cursor() {
                log::info!("已拦截名称选区上的 Ctrl+C（转交 UI 线程复制）");
                if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                    sink.emit(BgEvent::CopySelection);
                }
                return LRESULT(1);
            }
        }
    }
    // SAFETY: 交还给钩子链上的下一个处理者。
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// 光标是否落在预览面板的屏幕物理矩形内。
fn cursor_in_preview() -> bool {
    let Some((x0, y0, x1, y1)) = PREVIEW_RECT.lock().ok().and_then(|g| *g) else {
        return false;
    };
    let mut p = POINT::default();
    // SAFETY: p 为栈上有效结构，仅查询光标位置。
    if unsafe { GetCursorPos(&mut p) }.is_err() {
        return false;
    }
    p.x >= x0 && p.x <= x1 && p.y >= y0 && p.y <= y1
}

/// 窗口是否被 DWM 隐形（典型场景：位于其它虚拟桌面上的窗口仍可见/前台，但用户看不到）。
fn window_is_cloaked(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut cloaked = 0u32;
    // SAFETY: cloaked 为栈上有效 u32，属性长度与类型一致。
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
    };
    ok.is_ok() && cloaked != 0
}

/// 窗口是否“点了会穿透 / 完全透明”——这类窗口在屏幕上不构成真实遮挡，
/// 典型来源：输入法候选、提示气泡、WPF/XAML popup 占位层。
fn window_is_click_through(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    // SAFETY: 只读查询窗口扩展样式与分层属性。
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TRANSPARENT.0 != 0 {
            return true;
        }
        if ex & WS_EX_LAYERED.0 != 0 {
            let mut alpha = 0u8;
            let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
            if GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).is_ok() {
                return flags.0 & LWA_ALPHA.0 != 0 && alpha == 0;
            }
        }
    }
    false
}

/// 叠加层窗口句柄（不存在时返回 None）。
fn overlay_window() -> Option<HWND> {
    // SAFETY: 只读查找窗口。
    unsafe {
        FindWindowW(
            None,
            &HSTRING::from(crate::platform::desktop::OVERLAY_TITLE),
        )
        .ok()
    }
}

/// 光标命中的最顶层根窗口（光标不可用时返回空句柄）。
fn cursor_root_window() -> HWND {
    let mut p = POINT::default();
    // SAFETY: p 为栈上有效结构，只读查询。
    unsafe {
        if GetCursorPos(&mut p).is_err() {
            return HWND::default();
        }
        let h = WindowFromPoint(p);
        if h.0.is_null() {
            HWND::default()
        } else {
            GetAncestor(h, GA_ROOT)
        }
    }
}

/// 叠加层当前是否真的属于用户眼前的桌面。
///
/// 仅 `IsWindowVisible` 不够：切到其它虚拟桌面后窗口仍返回可见，只是被 DWM 隐形。
/// 这时若继续接管，预览会被画到看不见的旧桌面上。
fn overlay_accepts_keyboard(overlay: HWND) -> bool {
    if overlay.0.is_null() {
        return false;
    }
    // SAFETY: 只读查询窗口状态与 DWM 属性。
    if !unsafe { IsWindowVisible(overlay) }.as_bool() || unsafe { IsIconic(overlay) }.as_bool() {
        return false;
    }
    !window_is_cloaked(overlay)
}

/// 空格预览用的「桌面是否持有键盘焦点」判定。
///
/// 只看前台窗口，不看光标位置：光标停在哪里与键盘归属无关。先前用光标命中判定，
/// 鼠标停在任务栏、预览面板或其它可见窗口上时就会误判成「桌面不在前台」，
/// 表现为关闭全部应用后空格失效、必须按 Win+D 才恢复。
///
/// 以下情形视为桌面持有键盘焦点：
/// - 前台是 shell 桌面窗口（Progman / WorkerW / SHELLDLL_DefView / 图标列表）或叠加层；
/// - 前台窗口不可见 / 已最小化 / 在其它虚拟桌面，无法接收当前桌面的真实输入；
/// - 前台虽仍是外部应用，但最近一次真实鼠标按下发生在叠加层，且之后没有点回
///   外部窗口或切换前台。这覆盖 `WS_EX_NOACTIVATE` 造成的“前台没切过去”。
///
/// 没有前台窗口不再单独视为桌面：至少需要一次有效的叠加层交互。可见外部应用
/// 若没有这份交互记录，一律返回 false，保护其正常输入。
pub(crate) fn desktop_has_focus() -> bool {
    let Some(overlay) = overlay_window() else {
        return false;
    };
    // 叠加层不可见 / 最小化 / 被 DWM 隐形（已切到别的虚拟桌面）时绝不接管空格。
    if !overlay_accepts_keyboard(overlay) {
        return false;
    }
    // SAFETY: 只读查询前台窗口。
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        // NULL 也可能是窗口失去激活或锁屏切换的过渡态，不能单独证明桌面持有键盘。
        return overlay_context_active(fg);
    }
    // SAFETY: 只读查询根窗口与 shell 桌面窗口。
    let (root, overlay_root, shell) = unsafe {
        (
            GetAncestor(fg, GA_ROOT),
            GetAncestor(overlay, GA_ROOT),
            GetShellWindow(),
        )
    };
    if fg == overlay || root == overlay || root == overlay_root {
        return true;
    }
    if !shell.0.is_null() && (fg == shell || root == shell) {
        return true;
    }
    if is_desktop_window(fg) || is_desktop_window(root) {
        return true;
    }
    // SAFETY: 只读查询窗口状态与 DWM 属性。
    if !unsafe { IsWindowVisible(fg) }.as_bool()
        || unsafe { IsIconic(fg) }.as_bool()
        || window_is_cloaked(fg)
    {
        return true;
    }
    // 点击穿透只是鼠标命中属性，不代表窗口没有键盘焦点；必须仍有有效的桌面交互。
    if window_is_click_through(fg) {
        return overlay_context_active(fg);
    }
    // 叠加层是 WS_EX_NOACTIVATE：从 Trae/浏览器等应用直接点桌面图标时，前台窗口
    // 仍是那个应用。实际鼠标按下目标已经证明用户正在桌面操作；点回外部窗口或
    // 切换前台会清除该状态，避免把外部应用输入时的空格抢回来。
    overlay_context_active(fg)
}

/// 窗口类名是否属于系统桌面（含桌面图标列表）。
fn is_desktop_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let class = window_class(hwnd);
    class.eq_ignore_ascii_case("Progman")
        || class.eq_ignore_ascii_case("WorkerW")
        || class.eq_ignore_ascii_case("SHELLDLL_DefView")
        || class.eq_ignore_ascii_case("SysListView32")
}

/// 诊断用：前台窗口句柄与类名，写进空格判定日志，便于定位「为什么没接管」。
fn foreground_diag() -> String {
    // SAFETY: 只读查询前台窗口。
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return "fg=<none>".to_string();
    }
    format!("fg=0x{:x} fg_class={}", fg.0 as isize, window_class(fg))
}

/// 空格/Esc/导航键的接管判定：不依赖被我们隐藏的 DefView，而是看
/// 「叠加层可见 + 光标落在叠加层/桌面宿主上 + 光标点没有更高的可见窗口遮挡」。
///
/// 叠加层带 `WS_EX_NOACTIVATE`，点击它不会改变前台窗口，因此不能用前台句柄作为
/// 唯一依据（用户可能停留在其它虚拟桌面留下的 Chrome 等“隐形前台”上）。
/// 一旦光标点被真实可见的外应用窗口覆盖，仍必须完全透传，保护对方输入。
///
/// 注意：空格预览使用更严格的 [`desktop_has_focus`]（只看前台，不看光标），
/// 这里保留光标判定是给 Esc / 方向键 / Ctrl+A 使用：这些键只在用户把鼠标
/// 放回桌面/盒子时才接管，不会在其它应用里误抢。
pub(crate) fn desktop_is_foreground() -> bool {
    let Some(overlay) = overlay_window() else {
        return false;
    };
    // 叠加层不可见 / 最小化 / 在其它虚拟桌面时绝不接管。
    if !overlay_accepts_keyboard(overlay) {
        return false;
    }
    let hit = cursor_root_window();
    let hit_class = window_class(hit);
    let hit_cloaked = window_is_cloaked(hit);
    let hit_click_through = window_is_click_through(hit);
    let hit_is_overlay = !hit.0.is_null() && hit == unsafe { GetAncestor(overlay, GA_ROOT) };
    let hit_is_host =
        hit_class.eq_ignore_ascii_case("Progman") || hit_class.eq_ignore_ascii_case("WorkerW");
    if hit_is_overlay || hit_is_host {
        // 光标就在桌面上，且 WindowFromPoint 没返回更高的窗口：安全接管。
        return true;
    }
    // 光标点被其它窗口覆盖，但该窗口属于其它虚拟桌面/已最小化/不可见/点击穿透：
    // 都不构成遮挡。
    // SAFETY: 只读查询窗口状态。
    if !hit.0.is_null() {
        let hit_visible = unsafe { IsWindowVisible(hit) }.as_bool();
        let hit_iconic = unsafe { IsIconic(hit) }.as_bool();
        if hit_cloaked || !hit_visible || hit_iconic || hit_click_through {
            return true;
        }
        // 可见、非最小化的外应用窗口确实盖住了光标点：不抢空格。
        return false;
    }
    // 光标不可用（极少数远程/锁屏场景）：退回前台判定。
    // SAFETY: 只读查询前台窗口。
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() || fg == overlay || fg == unsafe { GetShellWindow() } {
        return true;
    }
    // SAFETY: 只读查询窗口状态。
    if !unsafe { IsWindowVisible(fg) }.as_bool()
        || unsafe { IsIconic(fg) }.as_bool()
        || window_is_cloaked(fg)
    {
        return true;
    }
    let fg_class = window_class(fg);
    fg_class.eq_ignore_ascii_case("Progman") || fg_class.eq_ignore_ascii_case("WorkerW")
}

/// 读取窗口类名（读不到返回空串）。
fn window_class(hwnd: windows::Win32::Foundation::HWND) -> String {
    let mut buf = [0u16; 64];
    // SAFETY: 只读查询窗口类名。
    unsafe {
        let n = GetClassNameW(hwnd, &mut buf) as usize;
        if n == 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..n])
        }
    }
}

/// Ctrl 是否按住。
fn ctrl_down() -> bool {
    let keys = [VK_CONTROL.0, VK_LCONTROL.0, VK_RCONTROL.0];
    // SAFETY: 只读查询按键状态。
    unsafe { keys.iter().any(|vk| GetAsyncKeyState(*vk as i32) < 0) }
}

/// Alt 是否按住。
fn alt_down() -> bool {
    let keys = [VK_MENU.0, VK_LMENU.0, VK_RMENU.0];
    // SAFETY: 只读查询按键状态。
    unsafe { keys.iter().any(|vk| GetAsyncKeyState(*vk as i32) < 0) }
}

/// Shift 是否按住。
fn shift_down() -> bool {
    let keys = [VK_SHIFT.0, VK_LSHIFT.0, VK_RSHIFT.0];
    // SAFETY: 只读查询按键状态。
    unsafe { keys.iter().any(|vk| GetAsyncKeyState(*vk as i32) < 0) }
}

/// 字母 / 数字 / 功能键的录制键名表。
const KEY_NAMES_LETTER: [&str; 26] = [
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S",
    "T", "U", "V", "W", "X", "Y", "Z",
];
const KEY_NAMES_DIGIT: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
const KEY_NAMES_F: [&str; 24] = [
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "F13", "F14", "F15",
    "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24",
];
/// 其余可录制键的虚拟键码与配置写法。
const SPECIAL_KEY_NAMES: [(u32, &str); 12] = [
    (VK_SPACE.0 as u32, "SPACE"),
    (VK_LEFT.0 as u32, "LEFT"),
    (VK_RIGHT.0 as u32, "RIGHT"),
    (VK_UP.0 as u32, "UP"),
    (VK_DOWN.0 as u32, "DOWN"),
    (VK_RETURN.0 as u32, "ENTER"),
    (VK_TAB.0 as u32, "TAB"),
    (VK_HOME.0 as u32, "HOME"),
    (VK_END.0 as u32, "END"),
    (VK_PRIOR.0 as u32, "PAGEUP"),
    (VK_NEXT.0 as u32, "PAGEDOWN"),
    (VK_DELETE.0 as u32, "DELETE"),
];

/// 虚拟键码 → 配置里的键名；不支持的键返回 `None`。
fn vk_key_name(vk: u32) -> Option<&'static str> {
    if (0x41..=0x5A).contains(&vk) {
        return Some(KEY_NAMES_LETTER[(vk - 0x41) as usize]);
    }
    if (0x30..=0x39).contains(&vk) {
        return Some(KEY_NAMES_DIGIT[(vk - 0x30) as usize]);
    }
    if (0x70..=0x87).contains(&vk) {
        return Some(KEY_NAMES_F[(vk - 0x70) as usize]);
    }
    if vk == VK_INSERT.0 as u32 {
        return Some("INSERT");
    }
    SPECIAL_KEY_NAMES
        .iter()
        .find(|(code, _)| *code == vk)
        .map(|(_, name)| *name)
}

/// 录制模式下处理一个按键事件：返回 true 表示事件已被吞掉。
fn capture_key(vk: u32, down: bool, up: bool) -> bool {
    let win_key = vk == VK_LWIN.0 as u32 || vk == VK_RWIN.0 as u32;
    let modifier = win_key
        || vk == VK_CONTROL.0 as u32
        || vk == VK_LCONTROL.0 as u32
        || vk == VK_RCONTROL.0 as u32
        || vk == VK_MENU.0 as u32
        || vk == VK_LMENU.0 as u32
        || vk == VK_RMENU.0 as u32
        || vk == VK_SHIFT.0 as u32
        || vk == VK_LSHIFT.0 as u32
        || vk == VK_RSHIFT.0 as u32;
    if modifier {
        if win_key {
            if down {
                WIN_DOWN.store(true, Ordering::Relaxed);
            } else if up {
                WIN_DOWN.store(false, Ordering::Relaxed);
            }
            // 吞掉 Win 键，避免录制 Win 组合时弹出开始菜单或切换输入法。
            return true;
        }
        // Ctrl / Alt / Shift 照常透传，录制结果通过按键状态读取。
        return false;
    }
    if down {
        // Enter / Esc 留给设置页当作「保存 / 取消」。
        if vk == VK_RETURN.0 as u32 || vk == VK_ESCAPE.0 as u32 {
            return false;
        }
        if let Some(name) = vk_key_name(vk) {
            let mut parts: Vec<&str> = Vec::with_capacity(5);
            if ctrl_down() {
                parts.push("Ctrl");
            }
            if alt_down() {
                parts.push("Alt");
            }
            if shift_down() {
                parts.push("Shift");
            }
            if win_down() {
                parts.push("Win");
            }
            parts.push(name);
            if let Ok(mut slot) = CAPTURED_COMBO.lock() {
                *slot = Some(parts.join("+"));
            }
            CAPTURE_SWALLOW_VK.store(vk, Ordering::Relaxed);
        }
        // 录制期间所有非修饰键都吞掉，避免漏到其它窗口。
        return true;
    }
    if up && CAPTURE_SWALLOW_VK.load(Ordering::Relaxed) == vk {
        CAPTURE_SWALLOW_VK.store(0, Ordering::Relaxed);
        return true;
    }
    false
}

/// Alt / Shift 是否按住（组合键时放行，避免误伤）。
fn alt_or_shift_down() -> bool {
    let keys = [
        VK_MENU.0,
        VK_LMENU.0,
        VK_RMENU.0,
        VK_SHIFT.0,
        VK_LSHIFT.0,
        VK_RSHIFT.0,
    ];
    // SAFETY: 只读查询按键状态。
    unsafe { keys.iter().any(|vk| GetAsyncKeyState(*vk as i32) < 0) }
}

/// 光标是否落在当前名称选区矩形内（屏幕物理像素）。
fn copy_region_hit_cursor() -> bool {
    if !COPY_ARMED.load(Ordering::Relaxed) {
        return false;
    }
    let mut p = POINT::default();
    // SAFETY: p 为栈上有效结构，仅查询光标位置。
    if unsafe { GetCursorPos(&mut p) }.is_err() {
        return false;
    }
    let (x0, y0, x1, y1) = (
        COPY_X0.load(Ordering::Relaxed),
        COPY_Y0.load(Ordering::Relaxed),
        COPY_X1.load(Ordering::Relaxed),
        COPY_Y1.load(Ordering::Relaxed),
    );
    p.x >= x0 && p.x <= x1 && p.y >= y0 && p.y <= y1
}

/// Win 键是否按住：钩子内维护的状态，并用真实按键状态复核。
fn win_down() -> bool {
    // SAFETY: 只读查询按键状态。
    let async_down =
        unsafe { GetAsyncKeyState(VK_LWIN.0 as i32) < 0 || GetAsyncKeyState(VK_RWIN.0 as i32) < 0 };
    WIN_DOWN.load(Ordering::Relaxed) || async_down
}

/// Ctrl / Alt / Shift 是否任一按住（任一按住就放行，避免误伤其它组合键）。
fn modifiers_down() -> bool {
    let keys = [
        VK_CONTROL.0,
        VK_LCONTROL.0,
        VK_RCONTROL.0,
        VK_MENU.0,
        VK_LMENU.0,
        VK_RMENU.0,
        VK_SHIFT.0,
        VK_LSHIFT.0,
        VK_RSHIFT.0,
    ];
    // SAFETY: 只读查询按键状态。
    unsafe { keys.iter().any(|vk| GetAsyncKeyState(*vk as i32) < 0) }
}

#[cfg(test)]
mod tests {
    use super::{desktop_interaction_matches, vk_key_name, DesktopInteraction, WindowIdentity};

    fn identity(hwnd: isize) -> WindowIdentity {
        WindowIdentity {
            hwnd,
            pid: 42,
            tid: 84,
        }
    }

    #[test]
    fn desktop_interaction_requires_same_live_foreground() {
        let interaction = DesktopInteraction {
            foreground: identity(0x1234),
        };
        assert!(desktop_interaction_matches(interaction, identity(0x1234)));
        assert!(!desktop_interaction_matches(interaction, identity(0x5678)));
    }

    #[test]
    fn desktop_interaction_survives_null_foreground_transition() {
        let interaction = DesktopInteraction {
            foreground: identity(0x1234),
        };
        assert!(desktop_interaction_matches(
            interaction,
            WindowIdentity::default()
        ));
    }

    #[test]
    fn desktop_interaction_rejects_reused_window_handle() {
        let interaction = DesktopInteraction {
            foreground: identity(0x1234),
        };
        let mut reused = identity(0x1234);
        reused.tid = 85;
        assert!(!desktop_interaction_matches(interaction, reused));
    }

    /// 录制用键名映射要覆盖默认的 Win+Space 与常用键。
    #[test]
    fn vk_names_cover_common_hotkey_keys() {
        assert_eq!(vk_key_name(0x20), Some("SPACE"));
        assert_eq!(vk_key_name(0x41), Some("A"));
        assert_eq!(vk_key_name(0x5A), Some("Z"));
        assert_eq!(vk_key_name(0x30), Some("0"));
        assert_eq!(vk_key_name(0x70), Some("F1"));
        assert_eq!(vk_key_name(0x87), Some("F24"));
        assert_eq!(vk_key_name(0x25), Some("LEFT"));
        assert_eq!(vk_key_name(0x0D), Some("ENTER"));
        assert_eq!(vk_key_name(0x08), None);
    }

    /// 跨进程 `LVM_HITTEST` 的连通性冒烟测试：能从资源管理器取回命中结果，
    /// 说明「远程内存 + SendMessage」这条路是通的（返回 `None` 会静默退回网格估计，
    /// 那样双击图标仍会被误判成空白处，而这正是要修的问题）。
    #[test]
    fn desktop_icon_hit_test_reaches_explorer() {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

        let Some(list) = super::desktop_icon_list() else {
            return; // 无交互桌面（服务会话等）：跳过。
        };
        let (cx, cy) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        for i in 1..20 {
            let (x, y) = (cx * i / 20, cy * i / 20);
            assert!(
                super::desktop_icon_index_at(list, x, y).is_some(),
                "跨进程 LVM_HITTEST 应返回命中索引"
            );
        }
    }
}
