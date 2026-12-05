//! 低级键盘钩子：拦截 `Win+D`，让系统不再切回原生桌面；并在名称文字选区存在时
//! 拦截光标所在名称区域上的 `Ctrl+C`，把复制请求投递给 UI 线程（叠加层不抢焦点，
//! 无法通过普通窗口消息收到键盘事件）。
//!
//! 另外承担空格快速预览的按键链路：仅当 UI 线程把「已选中唯一项、无编辑框、
//! 菜单未打开、叠加层可见」这一组合状态写进 `PREVIEW_ARMED`，且前台仍是系统桌面时，
//! 才吞掉空格的按下/抬起；其余任何情况一律透传。Esc 与预览面板内的 Ctrl+C 同样只在
//! 预览打开且光标位于面板内时拦截。
//!
//! `Win+D` 不再拦截：系统照常执行“显示桌面”，钩子只借这次按键通知消息线程
//! 在动画结束后校正叠加层层级。其余按键全部原样透传。钩子运行在独立线程的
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
    GetAsyncKeyState, GetDoubleClickTime, VK_A, VK_C, VK_CONTROL, VK_D, VK_DELETE, VK_DOWN, VK_END,
    VK_ESCAPE, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
    VK_NEXT, VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
    VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EnumChildWindows, EnumWindows, FindWindowW, GetAncestor, GetClassNameW,
    GetCursorPos, GetForegroundWindow, GetLayeredWindowAttributes, GetMessageW, GetShellWindow,
    GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindowVisible, PostThreadMessageW,
    SendMessageTimeoutW, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, WindowFromPoint, GA_ROOT,
    GWL_EXSTYLE, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, MSG,
    MSLLHOOKSTRUCT, SMTO_ABORTIFHUNG, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDOWN, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WS_EX_LAYERED,
    WS_EX_TRANSPARENT,
};

/// 当前钩子句柄（0 表示未安装）。
static HOOK: AtomicIsize = AtomicIsize::new(0);
/// `LVM_GETSELECTEDCOUNT`：读取原生桌面列表的选中项数。
const LVM_GETSELECTEDCOUNT: u32 = 0x1032;
/// 鼠标钩子句柄（0 表示未安装）。
static MOUSE_HOOK: AtomicIsize = AtomicIsize::new(0);
/// 整理层是否可见（由 UI 线程写入）。隐藏时鼠标钩子负责「双击桌面空白恢复」。
static OVERLAY_VISIBLE: AtomicBool = AtomicBool::new(true);
/// 当前唯一选中项的名称（由 UI 线程写入，仅用于空格判定日志）。
static PREVIEW_SELECTION: Mutex<Option<String>> = Mutex::new(None);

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
/// 回车键当前是否处于按下状态：只用于识别自动重复，避免长按连续打开。
static ENTER_HELD: AtomicBool = AtomicBool::new(false);
/// 本次回车是否被我们吞掉，对应的抬起也要吞掉。
static ENTER_SWALLOWED: AtomicBool = AtomicBool::new(false);
/// 钩子最近一次处理空格/回车时看到的前台窗口，用于识别“窗口关闭 → 回到桌面”。
static LAST_KEY_FG: AtomicIsize = AtomicIsize::new(0);
/// 退化前台（1×1 幽灵窗口）下，钩子可能因 UIPI 收不到按键，此时由独立线程
/// 用 `GetAsyncKeyState` 轮询回车/空格。UI 线程按当前状态每帧写入是否启用。
static DEGENERATE_POLL_ARMED: AtomicBool = AtomicBool::new(false);

/// UI 线程每帧写入：当前是否满足「退化前台 + 有选中项/预览 + 不在输入态」。
pub fn set_degenerate_poll_armed(armed: bool) {
    if DEGENERATE_POLL_ARMED.swap(armed, Ordering::Relaxed) != armed {
        log::info!("[keys] 退化前台按键轮询{}", if armed { "开启" } else { "关闭" });
    }
}

/// 前台变化时立刻清掉按键去重与长按标记。
///
/// 必须在判定 `first_press` 之前调用：打开外部程序/关闭最后一个窗口时，按键抬起
/// 可能落在焦点切换的缝隙里，`SPACE_CAPTURED`/`ENTER_HELD` 残留会让下一次按下被
/// 当成“长按重复”直接吞掉，且不会再触发动作。
fn note_key_foreground_change() {
    // SAFETY: 只读查询前台窗口。
    let fg = unsafe { GetForegroundWindow() }.0 as isize;
    let prev = LAST_KEY_FG.swap(fg, Ordering::Relaxed);
    if prev != fg {
        SPACE_CAPTURED.store(false, Ordering::Relaxed);
        SPACE_SWALLOWED.store(false, Ordering::Relaxed);
        SPACE_HELD.store(false, Ordering::Relaxed);
        ENTER_HELD.store(false, Ordering::Relaxed);
        ENTER_SWALLOWED.store(false, Ordering::Relaxed);
        log::info!("[keys] 前台变化 0x{prev:x} -> 0x{fg:x}，已重置空格/回车按键状态");
    }
}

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

/// 安装键盘钩子。返回是否安装成功（失败仅记录日志）。
pub fn install(sink: EventSink) -> bool {
    if ACTIVE.load(Ordering::Relaxed) {
        return true;
    }
    if let Ok(mut slot) = SINK.lock() {
        *slot = Some(sink.clone());
    }
    spawn_degenerate_poll(sink);
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("win-d-hook".into())
        .spawn(move || hook_thread(tx));
    if let Err(e) = spawned {
        log::warn!("启动桌面键盘钩子线程失败: {e}");
        return false;
    }
    match rx.recv_timeout(Duration::from_millis(1500)) {
        Ok(ok) => ok,
        Err(e) => {
            log::warn!("等待桌面键盘钩子安装结果超时: {e}");
            false
        }
    }
}

/// 退化前台轮询线程：钩子收不到按键时（前台是更高完整性级别的 1×1 窗口），
/// 用 `GetAsyncKeyState` 检测回车/空格的上升沿，并通过既有事件通道转交 UI。
///
/// 只做轮询，不抢焦点；UI 线程按「有选中项/预览、无输入态、前台确实退化且叠加层
/// 未持有键盘」写入 `DEGENERATE_POLL_ARMED`。线程侧再复核一次前台状态，
/// 任何一条不满足都只对齐按键状态、绝不触发，避免在真实应用里误开文件。
fn spawn_degenerate_poll(sink: EventSink) {
    let spawned = std::thread::Builder::new()
        .name("desk-key-poll".into())
        .spawn(move || {
            let mut prev_enter = false;
            let mut prev_space = false;
            // 方向键按固定顺序记录上一帧状态：左/右/上/下。
            let arrows = [
                (VK_LEFT.0, crate::model::NavDir::Left),
                (VK_RIGHT.0, crate::model::NavDir::Right),
                (VK_UP.0, crate::model::NavDir::Up),
                (VK_DOWN.0, crate::model::NavDir::Down),
            ];
            let mut prev_arrows = [false; 4];
            loop {
                std::thread::sleep(Duration::from_millis(25));
                if !DEGENERATE_POLL_ARMED.load(Ordering::Relaxed)
                    || !foreground_is_degenerate_now()
                    || super::desktop::overlay_has_keyboard()
                {
                    prev_enter = async_enter_down();
                    prev_space = async_space_down();
                    for (i, (vk, _)) in arrows.iter().enumerate() {
                        prev_arrows[i] = async_key_down(*vk);
                    }
                    continue;
                }
                let enter = async_enter_down();
                let space = async_space_down();
                if enter && !prev_enter {
                    log::info!("[open-key] 退化前台轮询到回车，转交打开选中项");
                    sink.emit(BgEvent::OpenSelected);
                }
                if space && !prev_space {
                    log::info!("[preview-key] 退化前台轮询到空格，转交预览开关");
                    sink.emit(BgEvent::TogglePreview);
                }
                // 方向键只做按下沿，与钩子的「一次按下移动一格」对齐；
                // Shift 状态实时读取，盒子内可继续按区间扩展。
                let extend = shift_down();
                for (i, (vk, dir)) in arrows.iter().enumerate() {
                    let down = async_key_down(*vk);
                    if down && !prev_arrows[i] {
                        log::debug!("[nav-key] 退化前台轮询到方向键 {:?}（extend={extend}）", dir);
                        sink.emit(BgEvent::NavKey {
                            dir: *dir,
                            extend,
                        });
                    }
                    prev_arrows[i] = down;
                }
                prev_enter = enter;
                prev_space = space;
            }
        });
    if let Err(e) = spawned {
        log::warn!("启动退化前台按键轮询线程失败: {e}");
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
    ENTER_HELD.store(false, Ordering::Relaxed);
    ENTER_SWALLOWED.store(false, Ordering::Relaxed);
    LAST_KEY_FG.store(0, Ordering::Relaxed);
    NAV_ARMED.store(false, Ordering::Relaxed);
    LAUNCHER_OPEN.store(false, Ordering::Relaxed);
    DESK_SELECT_ARMED.store(false, Ordering::Relaxed);
    DEGENERATE_POLL_ARMED.store(false, Ordering::Relaxed);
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
    log::warn!("桌面键盘钩子线程未在 300ms 内退出，交由系统随进程回收");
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
pub(crate) fn desktop_blank_at(x: i32, y: i32) -> bool {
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

/// 低级鼠标钩子过程：整理层隐藏时判定「双击桌面空白处」。
/// 所有事件原样透传，不影响正常鼠标输入。
unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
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
                // 只做廉价的窗口命中；「是否压在图标上」需要读 Explorer 进程内存，
                // 必须交给 UI 线程，绝不能在低级鼠标钩子里同步执行，否则一旦超过
                // LowLevelHooksTimeout，系统会把键盘/鼠标钩子静默移除，空格预览随之失效。
                && desktop_window_at(x, y)
            {
                if let Ok(mut slot) = LAST_CLICK.lock() {
                    *slot = None;
                }
                if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                    log::debug!("双击桌面：请求 UI 线程复核空白并恢复整理层");
                    sink.emit(BgEvent::DesktopDoubleClicked { x, y });
                }
            }
        }
    }
    // SAFETY: 原样透传，参数由系统提供。
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// 低级钩子定期重建的定时器 ID。
const HOOK_REFRESH_TIMER: usize = 0x5D4B;
/// 重建间隔。低级钩子被系统静默移除后只能靠重建恢复，5 秒足够及时。
const HOOK_REFRESH_MS: u32 = 5_000;

/// 在钩子线程上重建键盘/鼠标低级钩子。
///
/// 低级钩子回调一旦超过系统阈值（`LowLevelHooksTimeout`），Windows 会**静默移除**
/// 该钩子——之后空格预览、Win+D 拦截全部失效，且没有任何错误通知。这里周期性地
/// 先 `Unhook`（同时检测旧句柄是否已经失效）再重新安装；正常情况下间隙只有几毫秒。
fn refresh_hooks(module: Option<windows::Win32::Foundation::HMODULE>) {
    let old = HOOK.swap(0, Ordering::Relaxed);
    let keyboard_was_gone = if old == 0 {
        true
    } else {
        // SAFETY: 句柄由本线程安装；即使已被系统移除，Unhook 也只会返回错误。
        unsafe { UnhookWindowsHookEx(HHOOK(old as *mut core::ffi::c_void)) }.is_err()
    };
    let old_mouse = MOUSE_HOOK.swap(0, Ordering::Relaxed);
    if old_mouse != 0 {
        // SAFETY: 同上。
        let _ = unsafe { UnhookWindowsHookEx(HHOOK(old_mouse as *mut core::ffi::c_void)) };
    }
    // SAFETY: 与本线程首次安装参数一致。
    match unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(hook_proc),
            module.map(|m| HINSTANCE(m.0)),
            0,
        )
    } {
        Ok(h) => HOOK.store(h.0 as isize, Ordering::Relaxed),
        Err(e) => log::error!("低级键盘钩子重建失败: {e}"),
    }
    // SAFETY: 同上。
    match unsafe {
        SetWindowsHookExW(
            WH_MOUSE_LL,
            Some(mouse_proc),
            module.map(|m| HINSTANCE(m.0)),
            0,
        )
    } {
        Ok(h) => MOUSE_HOOK.store(h.0 as isize, Ordering::Relaxed),
        Err(e) => log::warn!("低级鼠标钩子重建失败: {e}"),
    }
    if keyboard_was_gone {
        log::warn!("检测到低级键盘钩子已被系统移除，已自动重新安装");
    }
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
    log::info!("桌面键盘钩子已安装（WH_KEYBOARD_LL，Win+D 透传）");
    // 线程定时器：定期重建钩子，防止被 Windows 静默移除后永久失效。
    // SAFETY: 本线程拥有消息队列，定时器消息由下面的 GetMessageW 派发。
    let timer = unsafe { SetTimer(None, HOOK_REFRESH_TIMER, HOOK_REFRESH_MS, None) };
    if timer == 0 {
        log::warn!("低级钩子看门狗定时器创建失败，钩子被系统移除后不会自动重建");
    }
    let _ = tx.send(true);

    // 钩子线程必须保持消息循环，否则系统不会派发低级键盘事件。
    let mut msg = MSG::default();
    loop {
        // SAFETY: msg 为栈上有效结构；本线程无窗口，仅等待消息。
        let res = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if res.0 == 0 || res.0 == -1 {
            break;
        }
        if msg.message == WM_TIMER && msg.wParam.0 == HOOK_REFRESH_TIMER {
            refresh_hooks(module);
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
    log::info!("桌面键盘钩子已卸载");
}

/// 低级键盘钩子过程：处理 Win+D 通知、Win+Space、空格预览与 Esc 等，其余透传。
unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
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
        } else if vk == VK_D.0 as u32 {
            // Win+D：不拦截，交还系统执行真正的“显示桌面”；只借这次按键
            // 通知消息线程在动画结束后校正叠加层层级（事件驱动，不轮询）。
            if down && win_down() && !modifiers_down() {
                crate::platform::message_window::request_layer_fix();
            }
        } else if vk == VK_SPACE.0 as u32 {
            // 只有真正的新按下才算一次触发；自动重复的按下归入 repeat 处理。
            // 先检查前台是否变化：外部窗口关闭的瞬间可能有按键抬起丢失，
            // 残留的长按标志会把下一次空格误判成 repeat。
            if down {
                note_key_foreground_change();
            }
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
            // COM 查询选中项放到独立探测线程，钩子只做有上限（30ms）的等待，
            // 绝不在回调里直接执行可能阻塞的 Shell 调用。
            if down {
                let armed = PREVIEW_ARMED.load(Ordering::Relaxed);
                let allowed = SPACE_CAPTURE_ALLOWED.load(Ordering::Relaxed);
                let degenerate = foreground_is_degenerate_now();
                // 只看前台窗口，不看光标位置：光标停在哪里与键盘归属无关。
                // 用光标判定会把「鼠标停在任务栏/预览面板上」误判成桌面不在前台。
                let desktop_fg = !degenerate && desktop_has_focus();
                let explorer_fg = crate::platform::explorer::space_target();
                let own_preview = crate::platform::explorer::preview_window_focused();
                let mods = modifiers_down();
                let win = win_down();
                // 原生图标链路：前台是 shell 桌面，且唯一选中项恰好一个。
                // 这是新的主判据——不再依赖叠加层是否持有键盘。
                let native_selected = !degenerate
                    && shell_desktop_foreground()
                    && native_selection_count() == Some(1);
                // 空格预览三条必须同时成立，缺一不可：
                // 1. 桌面/叠加层持有键盘焦点（资源管理器由下面的分支单独判定）；
                // 2. 有唯一选中文件（armed）；
                // 3. 不在输入状态（allowed 已排除行内编辑、输入框、菜单与设置页）。
                // 不再用「只要 armed 就接管」兜底：前台应用（含正在输入的窗口）持有键盘时，
                // 桌面选区已经失效，绝不能抢空格。
                // armed 可能仍停留在鼠标点击前的旧帧；先安全吞键并转交 UI，
                // 由 UI 在点击处理完后复查唯一选中项。预览打开后选区变成多选时
                // armed 也会变为 false，这里仍须允许同一颗 Space 关闭旧预览。
                let desktop_branch = !mods && !win && allowed && (desktop_fg || native_selected);
                // 资源管理器链路还要验证规则 2「有文件被选中」：前台是资源管理器窗口
                // 不代表有选中项。COM 查询交给独立探测线程，钩子最多等待 30ms；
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
                let preview_open = PREVIEW_ACTIVE.load(Ordering::Relaxed);
                let sel_name = PREVIEW_SELECTION.lock().ok().and_then(|g| g.clone());
                log::info!(
                    "[preview-key] 空格按下 armed={armed} allowed={allowed} desktop_fg={desktop_fg} explorer_fg={} explorer_selected={explorer_selected} preview_open={preview_open} own_preview={own_preview} sel={sel_name:?} mods={mods} win={win} captured={} {}",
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
                    // 首次吞掉按下后，若长按期间焦点/选区变化导致后续按下透传，
                    // 抬起也必须透传，避免外部窗口收到残缺的空格序列。
                    SPACE_CAPTURED.store(false, Ordering::Relaxed);
                    SPACE_SWALLOWED.store(false, Ordering::Relaxed);
                }
            } else if up && SPACE_CAPTURED.swap(false, Ordering::Relaxed) {
                // 只有桌面链路吞掉了按下，抬起也必须吞掉，否则前台窗口会收到一次“无按下”的抬起。
                if SPACE_SWALLOWED.swap(false, Ordering::Relaxed) {
                    return LRESULT(1);
                }
            }
        } else if vk == VK_RETURN.0 as u32 {
            // 回车：与空格共用同一个唯一选中项来源（桌面叠加层选区 / 原生桌面选区），
            // 默认动作交给 Shell（文件=关联程序，文件夹=打开，快捷方式=目标）。
            if down {
                note_key_foreground_change();
            }
            let first_press = down && !ENTER_HELD.swap(true, Ordering::Relaxed);
            if up {
                ENTER_HELD.store(false, Ordering::Relaxed);
            }
            if down {
                let armed = PREVIEW_ARMED.load(Ordering::Relaxed);
                let allowed = SPACE_CAPTURE_ALLOWED.load(Ordering::Relaxed);
                // 退化前台（1×1 幽灵窗口，常见于截图/托盘工具）下钩子可能收不到按键，
                // 改由 UI 线程 `GetAsyncKeyState` 轮询兜底；这里即使收到了也不能再触发，
                // 否则会和轮询重复打开。
                let degenerate = foreground_is_degenerate_now();
                let desktop_fg = !degenerate && desktop_has_focus();
                let native_selected = !degenerate
                    && shell_desktop_foreground()
                    && native_selection_count() == Some(1);
                let mods = modifiers_down();
                let win = win_down();
                let branch =
                    !mods && !win && allowed && ((desktop_fg && armed) || native_selected);
                log::info!(
                    "[open-key] 回车按下 armed={armed} allowed={allowed} degenerate={degenerate} desktop_fg={desktop_fg} native_selected={native_selected} branch={branch} first={first_press} mods={mods} win={win} {}",
                    foreground_diag()
                );
                if branch && first_press {
                    if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                        sink.emit(BgEvent::OpenSelected);
                    }
                    ENTER_SWALLOWED.store(true, Ordering::Relaxed);
                    // 吞掉按下；抬起在下面一并吞掉，避免前台收到残缺的回车序列。
                    return LRESULT(1);
                }
            } else if up && ENTER_SWALLOWED.swap(false, Ordering::Relaxed) {
                return LRESULT(1);
            }
        } else if vk == VK_ESCAPE.0 as u32 && down {
            // 菜单 / 设置 / 启动台打开时，Esc 属于它们，不能拿来关预览。
            let esc_owned_by_overlay = !crate::platform::shell_menu::menu_open()
                && !LAUNCHER_OPEN.load(Ordering::Relaxed)
                && !crate::platform::message_window::settings_open();
            let external_preview = crate::platform::explorer::preview_window_exists();
            // 独立预览可能置顶悬在其它应用上方，但 Esc 始终属于当前输入窗口；
            // 只有桌面上下文、预览自身或焦点正常的资源管理器才允许关闭它。
            let explorer_owns_preview = external_preview
                && crate::platform::explorer::foreground_is_explorer()
                && crate::platform::explorer::space_target().is_some();
            let can_close_preview = PREVIEW_ACTIVE.load(Ordering::Relaxed)
                && esc_owned_by_overlay
                && ((SPACE_CAPTURE_ALLOWED.load(Ordering::Relaxed) && desktop_has_focus())
                    || crate::platform::explorer::preview_window_focused()
                    || explorer_owns_preview);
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
            // 方向键：盒子有焦点时移动盒子选区，否则移动桌面选区；Shift 表示扩展区间。
            let box_nav = NAV_ARMED.load(Ordering::Relaxed);
            let desk_nav = DESK_SELECT_ARMED.load(Ordering::Relaxed);
            if (box_nav || desk_nav) && !alt_down() && !win_down() && desktop_is_foreground() {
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
                    "已拦截方向键 {:?}（container={} extend={extend} shift={} ctrl={}）",
                    dir,
                    if box_nav { "box" } else { "desktop" },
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

/// 前台切换时清理按键去重状态。
///
/// 打开外部程序/关闭最后一个窗口的瞬间，按键抬起可能落在焦点切换过程中而没被
/// 钩子看到；`SPACE_CAPTURED`/`ENTER_HELD` 若残留，后续按键会被一直当作“长按
/// 重复”吞掉，表现为“关掉窗口后回车和空格都没反应”。前台变化是可靠的重置点。
pub fn reset_key_state(reason: &str) {
    SPACE_CAPTURED.store(false, Ordering::Relaxed);
    SPACE_SWALLOWED.store(false, Ordering::Relaxed);
    SPACE_HELD.store(false, Ordering::Relaxed);
    ENTER_HELD.store(false, Ordering::Relaxed);
    ENTER_SWALLOWED.store(false, Ordering::Relaxed);
    log::info!("[keys] 已重置空格/回车按键状态（{reason}）");
}

/// 空格预览用的「桌面是否持有键盘焦点」判定。
///
/// 只看前台窗口，不看光标位置：光标停在哪里与键盘归属无关。先前用光标命中判定，
/// 鼠标停在任务栏、预览面板或其它可见窗口上时就会误判成「桌面不在前台」，
/// 表现为关闭全部应用后空格失效、必须按 Win+D 才恢复。
///
/// 以下情形视为桌面持有键盘焦点：
/// - 前台是 shell 桌面窗口（Progman / WorkerW / SHELLDLL_DefView / 图标列表 /
///   任务栏）或叠加层。点击整理层会显式激活叠加层，因此这里只需看前台；
/// - 没有前台窗口（所有应用都已关闭）；
/// - 前台窗口不可见 / 已最小化 / 在其它虚拟桌面，无法接收当前桌面的真实输入。
///
/// 其余可见且可接收输入的外部应用一律返回 false，保护其正常输入。
pub(crate) fn desktop_has_focus() -> bool {
    let Some(overlay) = overlay_window() else {
        return false;
    };
    // 叠加层不可见 / 最小化 / 被 DWM 隐形（已切到别的虚拟桌面）时绝不接管空格。
    if !overlay_accepts_keyboard(overlay) {
        return false;
    }
    // 点击整理层后叠加层通过共享输入队列持有键盘焦点：此时前台仍是别的应用，
    // 但键盘已归叠加层，空格必须按桌面处理。
    if super::desktop::overlay_has_keyboard() {
        return true;
    }
    // SAFETY: 只读查询前台窗口。
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        // 没有前台窗口：桌面就是唯一的输入目标。
        return true;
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
    if window_is_degenerate(fg) {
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
    false
}

/// 窗口类名是否属于系统桌面/shell（含桌面图标列表与任务栏）。
///
/// 任务栏 `Shell_TrayWnd` 必须算进来：关闭最后一个资源管理器/应用窗口后，
/// Windows 常把前台交给任务栏。它不是会接收文本输入的真实应用，此时桌面
/// 应当继续持有空格预览权，否则表现为「关掉资源管理器后桌面空格失效」。
fn is_shell_desktop_class(class: &str) -> bool {
    class.eq_ignore_ascii_case("Progman")
        || class.eq_ignore_ascii_case("WorkerW")
        || class.eq_ignore_ascii_case("SHELLDLL_DefView")
        || class.eq_ignore_ascii_case("SysListView32")
        || class.eq_ignore_ascii_case("Shell_TrayWnd")
        || class.eq_ignore_ascii_case("Shell_SecondaryTrayWnd")
}

/// 前台窗口是否只是一个 1×1/2×2 的“幽灵窗口”。
///
/// 截图/托盘类工具（例如 PixPin）会常驻一个 1×1 的顶层窗口；关闭最后一个真实
/// 窗口后，系统可能把前台交给它。它不会接收文本输入，却会让桌面键位判定失败，
/// 表现为“关掉窗口后回车/空格都不响应”，因此按“没有前台窗口”处理。
fn window_is_degenerate(hwnd: HWND) -> bool {
    let mut rc = windows::Win32::Foundation::RECT::default();
    // SAFETY: rc 为栈上有效结构。
    if unsafe { GetWindowRect(hwnd, &mut rc) }.is_err() {
        return true;
    }
    (rc.right - rc.left) <= 2 || (rc.bottom - rc.top) <= 2
}

/// 当前前台是否是 1×1/2×2 的幽灵窗口（截图工具常驻窗口等）。
///
/// 这类窗口若属于更高完整性级别，低级键盘钩子可能收不到发往它的按键；
/// UI 线程改用 `GetAsyncKeyState` 轮询兜底（不受 UIPI 限制），钩子不要重复触发。
pub fn foreground_is_degenerate_now() -> bool {
    // SAFETY: 只读查询前台窗口。
    let fg = unsafe { GetForegroundWindow() };
    !fg.0.is_null() && window_is_degenerate(fg)
}

/// 轮询异步按键状态（物理/注入键都可见，不受前台窗口完整性级别影响）。
pub fn async_key_down(vk: u16) -> bool {
    // SAFETY: 只读查询按键状态。
    (unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000) != 0
}

/// 回车/空格当前是否按下（供 UI 线程轮询退化前台时使用）。
pub fn async_enter_down() -> bool {
    async_key_down(VK_RETURN.0)
}

pub fn async_space_down() -> bool {
    async_key_down(VK_SPACE.0)
}

/// 前台是否就是系统桌面（Progman/DefView/图标列表/任务栏，或无前台窗口）。
///
/// 与 [`desktop_has_focus`] 不同：这里完全不看叠加层是否持有键盘——原生图标
/// 层接管后，点击桌面图标的前台就是 shell 桌面，空格判定只依赖这个事实。
fn shell_desktop_foreground() -> bool {
    // SAFETY: 只读查询前台/根窗口与 shell 窗口。
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return true;
    }
    let root = unsafe { GetAncestor(fg, GA_ROOT) };
    if window_is_degenerate(fg) {
        return true;
    }
    if is_desktop_window(fg) || is_desktop_window(root) {
        return true;
    }
    let shell = unsafe { GetShellWindow() };
    !shell.0.is_null() && (fg == shell || root == shell)
}

/// 原生桌面列表当前选中的项数；查询失败返回 `None`。
fn native_selection_count() -> Option<u32> {
    let lv = super::desktop::desktop_icon_listview()?;
    let mut result: usize = 0;
    // SAFETY: 只发只读消息，且带超时避免 Explorer 卡住时拖住键盘钩子。
    let r = unsafe {
        SendMessageTimeoutW(
            lv,
            LVM_GETSELECTEDCOUNT,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            50,
            Some(&mut result),
        )
    };
    (r.0 != 0).then_some(result as u32)
}

/// 窗口类名是否属于系统桌面/shell（含桌面图标列表与任务栏）。
fn is_desktop_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    is_shell_desktop_class(&window_class(hwnd))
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
    use super::{is_shell_desktop_class, vk_key_name};

    #[test]
    fn shell_desktop_classes_include_taskbar() {
        for class in [
            "Progman",
            "WorkerW",
            "SHELLDLL_DefView",
            "SysListView32",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "shell_traywnd",
        ] {
            assert!(is_shell_desktop_class(class), "{class} 应视为桌面/shell");
        }
        for class in [
            "Chrome_WidgetWin_1",
            "CabinetWClass",
            "CASCADIA_HOSTING_WINDOW_CLASS",
            "",
        ] {
            assert!(!is_shell_desktop_class(class), "{class} 不应视为桌面/shell");
        }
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
