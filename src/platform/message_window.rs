//! 隐藏消息窗口线程：托盘图标、全局热键、剪贴板监听、显示器变化、第二实例唤醒。

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU8, Ordering};
use std::sync::Mutex;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconGetRect, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP,
    NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER,
};
use windows::Win32::UI::Accessibility::{
    SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK, WINEVENTPROC,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, KillTimer, LoadIconW, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, SetTimer,
    TrackPopupMenu, TranslateMessage, CS_HREDRAW, CS_VREDRAW, EVENT_OBJECT_REORDER,
    EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, HICON, ICONINFO, IDI_APPLICATION,
    MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE,
    WM_COMMAND, WM_CONTEXTMENU, WM_CREATE, WM_DESTROY, WM_DISPLAYCHANGE, WM_DRAWITEM, WM_HOTKEY,
    WM_INITMENUPOPUP, WM_LBUTTONUP, WM_MEASUREITEM, WM_MENUCHAR, WM_NULL, WM_RBUTTONUP,
    WM_SETTINGCHANGE, WM_TIMER, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WNDCLASSW, WS_POPUP,
};

use crate::events::{BgEvent, EventSink, TrayCommand};

pub const WM_APP_TRAY: u32 = WM_APP + 1;
pub const WM_APP_ACTIVATE: u32 = WM_APP + 2;
pub const WM_APP_RELOAD_HOTKEY: u32 = WM_APP + 3;
/// 重新装载到期提醒定时器（UI 线程刷新调度快照后投递）。
/// 注意避开 `shell_menu` 已占用的 `WM_APP + 4/5`。
pub const WM_APP_REFRESH_TIMER: u32 = WM_APP + 16;
/// 请求 UI 线程立即重绘一帧（叠加层被系统隐藏后恢复显示时使用）。
pub const WM_APP_REPAINT: u32 = WM_APP + 17;
/// 请求校正叠加层层级（低级键盘钩子检测到 Win+D 后投递）。
pub const WM_APP_LAYER_FIX: u32 = WM_APP + 18;

/// 到期提醒定时器 id。
const TIMER_REMINDER: usize = 1;
/// 桌面层级校正定时器 id：shell 事件后延迟校正一次，避开系统自身的 z 序调整。
const TIMER_LAYER: usize = 2;
/// 迟到校正：Win+D 的显示桌面动画结束时系统会最后一次抬高 Progman，
/// 120ms 的校正可能被它覆盖，这里再补一次。
const TIMER_LAYER_LATE: usize = 3;
/// 前台/最小化事件钩子句柄（0 表示未安装）。
static LAYER_HOOK: AtomicIsize = AtomicIsize::new(0);
/// 桌面宿主 z 序重排钩子句柄（0 表示未安装）。
///
/// Win+D 时系统先抬起 Progman、再走 peek 动画；只靠前台事件 + 120ms 定时器校正
/// 会让叠加层被桌面盖住约 100-200ms，表现为整层盒子消失再出现（闪屏）。
/// 这个钩子在前台事件之前捕获 `EVENT_OBJECT_REORDER`，当场把叠加层插回宿主之上。
static LAYER_REORDER_HOOK: AtomicIsize = AtomicIsize::new(0);
/// `TIMER_LAYER` 剩余重试次数。
///
/// Win+D 的前台事件通常早于系统真正把 Progman 抬到叠加层之上（否则不会出现
/// 100-200ms 的整层消失）。单次“立即校正”会打空，原实现只靠 120ms 定时器兜底，
/// 空档仍肉眼可见。这里改成 15ms 连发数次：宿主一被抬起，下一次重试就会把它
/// 插回原位，空档压缩到 1 帧左右。
static LAYER_RETRIES: AtomicU8 = AtomicU8::new(0);
/// 电源状态变化（`WM_POWERBROADCAST`）。
const WM_POWERBROADCAST: u32 = 0x0218;
const PBT_APMRESUMESUSPEND: usize = 0x0007;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;

const HOTKEY_ID: i32 = 1;
const HOTKEY_ID_LAUNCHER: i32 = 2;
const HOTKEY_ID_SCREENSHOT: i32 = 3;
/// 恢复历史贴图热键。
const HOTKEY_ID_RESTORE_PINS: i32 = 4;
const ID_SHOW_CLIPBOARD: usize = 1001;
const ID_TOGGLE_OVERLAY: usize = 1002;
const ID_TOGGLE_PAUSE: usize = 1003;
const ID_NEW_BOX: usize = 1004;
const ID_SETTINGS: usize = 1005;
const ID_EXIT: usize = 1006;
const ID_AUTO_GROUP: usize = 1007;
const ID_RESTORE_AUTO: usize = 1008;
const ID_ENABLE_BOARD: usize = 1009;
const ID_LAUNCHER: usize = 1010;
/// 托盘「截图」项。
const ID_SCREENSHOT: usize = 1020;
/// 托盘「截图并识别文字」项。
const ID_SCREENSHOT_OCR: usize = 1021;
/// 托盘「恢复历史贴图」项。
const ID_RESTORE_PINS: usize = 1022;
/// 托盘「新建倒计时」预设项的起始命令 id，按预设顺序连续编号。
const ID_COUNTDOWN_BASE: usize = 1011;

/// 气泡被用户点击（`WM_USER + 5`，避开 `WM_APP_TRAY` 的鼠标消息区间）。
const NIN_BALLOONUSERCLICK: u32 = 0x0405;

static OVERLAY_VISIBLE: AtomicBool = AtomicBool::new(true);
static PAUSED: AtomicBool = AtomicBool::new(false);
/// 最近一次到期气泡对应的盒子，供点击回跳。
static LAST_BALLOON_BOX: Mutex<Option<String>> = Mutex::new(None);
/// 首次装载定时器时先跑一个短周期，相当于启动时补一次到期提醒。
static REMINDER_TIMER_FIRST: AtomicBool = AtomicBool::new(true);
/// UI 线程是否已进入退出流程（`request_quit` 由 UI 线程的 `shutdown` 调用）。
///
/// 隐藏窗口的 `WM_CLOSE` 有两种来源：
/// - `false`：外部（任务栏、自动化脚本、其它进程）直接关闭隐藏窗口。此时只销毁
///   窗口仅结束消息线程，eframe 的 UI 线程仍在运行，进程不会退出；
/// - `true`：UI 线程已完成清理，只等窗口销毁来结束消息循环。
static UI_EXITING: AtomicBool = AtomicBool::new(false);
/// 消息线程是否已彻底结束（窗口销毁、托盘/热键/剪贴板监听已卸载）。
static MSG_THREAD_EXITED: AtomicBool = AtomicBool::new(false);
/// 退出时等待消息线程完成清理的上限，避免异常线程拖住进程退出。
const EXIT_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct HotkeySpec {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub key: String,
}

impl HotkeySpec {
    pub fn from_config(text: &str) -> Option<Self> {
        let (ctrl, alt, shift, win, key) = crate::config::parse_hotkey(text)?;
        Self::vk_of(&key)?;
        Some(Self {
            ctrl,
            alt,
            shift,
            win,
            key,
        })
    }

    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.win {
            parts.push("Win");
        }
        parts.push(self.key.as_str());
        parts.join("+")
    }

    fn vk_of(key: &str) -> Option<u32> {
        let k = key.to_ascii_uppercase();
        let mapping = match k.as_str() {
            "ENTER" | "RETURN" => 0x0D,
            "TAB" => 0x09,
            "ESC" | "ESCAPE" => 0x1B,
            "SPACE" => 0x20,
            "UP" => 0x26,
            "DOWN" => 0x28,
            "LEFT" => 0x25,
            "RIGHT" => 0x27,
            "HOME" => 0x24,
            "END" => 0x23,
            "PAGEUP" => 0x21,
            "PAGEDOWN" => 0x22,
            "INSERT" => 0x2D,
            "DELETE" | "DEL" => 0x2E,
            _ => {
                if k.len() == 1 {
                    let c = k.chars().next()?;
                    if !c.is_ascii_alphanumeric() {
                        return None;
                    }
                    c as u32
                } else {
                    let num: u32 = k.strip_prefix('F')?.parse().ok()?;
                    if !(1..=24).contains(&num) {
                        return None;
                    }
                    0x70 + (num - 1)
                }
            }
        };
        Some(mapping)
    }

    fn modifiers(&self) -> HOT_KEY_MODIFIERS {
        let mut m = HOT_KEY_MODIFIERS(0);
        if self.ctrl {
            m |= MOD_CONTROL;
        }
        if self.alt {
            m |= MOD_ALT;
        }
        if self.shift {
            m |= MOD_SHIFT;
        }
        if self.win {
            m |= MOD_WIN;
        }
        m
    }
}

/// 全局热键的注册结果（供设置页提示「已被其它程序占用」）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyState {
    /// 尚未装载：消息窗口未就绪，或该项热键为空。
    Unknown,
    /// 已注册，全局可触发。
    Registered,
    /// 注册失败；`code` 为 Win32 错误码（1409 = 已被其它程序占用）。
    Failed { code: i32 },
}

/// 可配置的全局热键种类（与设置页一一对应）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyKind {
    /// 唤出剪贴板盒。
    Clipboard,
    /// 打开/关闭启动台。
    Launcher,
    /// 开始截图。
    Screenshot,
    /// 恢复历史贴图。
    RestorePins,
}

const HOTKEY_STATE_UNKNOWN: u8 = 0;
const HOTKEY_STATE_REGISTERED: u8 = 1;
const HOTKEY_STATE_FAILED: u8 = 2;

struct Ctx {
    hwnd: HWND,
    tray_added: bool,
    /// 当前托盘图标句柄及其所有权。
    tray_icon: Option<TrayIcon>,
    hotkey: Option<HotkeySpec>,
    launcher_hotkey: Option<HotkeySpec>,
    screenshot_hotkey: Option<HotkeySpec>,
    restore_hotkey: Option<HotkeySpec>,
    taskbar_created: u32,
}

/// 托盘图标句柄的所有权标记。
///
/// - `owned = true`：由本进程 `CreateIconIndirect` 新建，替换/退出时必须
///   `DestroyIcon`，否则每次资源管理器重启（托盘重建）都会漏 1 个 USER 句柄。
/// - `owned = false`：共享系统图标（`LoadIconW(IDI_APPLICATION)` 等），由系统持有，
///   **绝不可销毁**——销毁共享图标会影响其它进程。
#[derive(Clone, Copy)]
struct TrayIcon {
    hicon: HICON,
    owned: bool,
}

impl TrayIcon {
    fn owned(hicon: HICON) -> Self {
        Self { hicon, owned: true }
    }

    fn shared(hicon: HICON) -> Self {
        Self {
            hicon,
            owned: false,
        }
    }

    /// 释放句柄：仅自加载图标需要销毁。
    fn release(self) {
        if self.owned && !self.hicon.0.is_null() {
            // SAFETY: 只有 `owned = true` 的 HICON 是本进程新建的。
            unsafe {
                let _ = DestroyIcon(self.hicon);
            }
        }
    }
}

/// `WM_CLIPBOARDUPDATE`（AddClipboardFormatListener 通知）
const WM_CLIPBOARDUPDATE: u32 = 0x031D;

// SAFETY: Ctx 只在消息线程内部使用；HWND 为进程内系统句柄。
unsafe impl Send for Ctx {}

static CTX: Mutex<Option<Ctx>> = Mutex::new(None);
/// 设置窗口是否打开。打开期间屏蔽除截图外的全局热键，避免误触。
static SETTINGS_OPEN: AtomicBool = AtomicBool::new(false);
static NEXT_HOTKEY: Mutex<Option<Option<HotkeySpec>>> = Mutex::new(None);
static NEXT_LAUNCHER_HOTKEY: Mutex<Option<Option<HotkeySpec>>> = Mutex::new(None);
static NEXT_SCREENSHOT_HOTKEY: Mutex<Option<Option<HotkeySpec>>> = Mutex::new(None);
static NEXT_RESTORE_HOTKEY: Mutex<Option<Option<HotkeySpec>>> = Mutex::new(None);
static SINK: Mutex<Option<EventSink>> = Mutex::new(None);

/// 四类全局热键的注册结果（0 未知、1 已注册、2 失败）。
static HOTKEY_STATE: AtomicU8 = AtomicU8::new(HOTKEY_STATE_UNKNOWN);
static HOTKEY_ERR: AtomicI32 = AtomicI32::new(0);
static LAUNCHER_HOTKEY_STATE: AtomicU8 = AtomicU8::new(HOTKEY_STATE_UNKNOWN);
static LAUNCHER_HOTKEY_ERR: AtomicI32 = AtomicI32::new(0);
static SCREENSHOT_HOTKEY_STATE: AtomicU8 = AtomicU8::new(HOTKEY_STATE_UNKNOWN);
static SCREENSHOT_HOTKEY_ERR: AtomicI32 = AtomicI32::new(0);
static RESTORE_HOTKEY_STATE: AtomicU8 = AtomicU8::new(HOTKEY_STATE_UNKNOWN);
static RESTORE_HOTKEY_ERR: AtomicI32 = AtomicI32::new(0);

fn state_slots(kind: HotkeyKind) -> (&'static AtomicU8, &'static AtomicI32) {
    match kind {
        HotkeyKind::Clipboard => (&HOTKEY_STATE, &HOTKEY_ERR),
        HotkeyKind::Launcher => (&LAUNCHER_HOTKEY_STATE, &LAUNCHER_HOTKEY_ERR),
        HotkeyKind::Screenshot => (&SCREENSHOT_HOTKEY_STATE, &SCREENSHOT_HOTKEY_ERR),
        HotkeyKind::RestorePins => (&RESTORE_HOTKEY_STATE, &RESTORE_HOTKEY_ERR),
    }
}

fn store_hotkey_state(kind: HotkeyKind, state: HotkeyState) {
    let (slot, err) = state_slots(kind);
    match state {
        HotkeyState::Unknown => {
            slot.store(HOTKEY_STATE_UNKNOWN, Ordering::Relaxed);
            err.store(0, Ordering::Relaxed);
        }
        HotkeyState::Registered => {
            slot.store(HOTKEY_STATE_REGISTERED, Ordering::Relaxed);
            err.store(0, Ordering::Relaxed);
        }
        HotkeyState::Failed { code } => {
            slot.store(HOTKEY_STATE_FAILED, Ordering::Relaxed);
            err.store(code, Ordering::Relaxed);
        }
    }
}

/// 查询全局热键的实际注册结果。
pub fn hotkey_state(kind: HotkeyKind) -> HotkeyState {
    let (slot, err) = state_slots(kind);
    match slot.load(Ordering::Relaxed) {
        HOTKEY_STATE_REGISTERED => HotkeyState::Registered,
        HOTKEY_STATE_FAILED => HotkeyState::Failed {
            code: err.load(Ordering::Relaxed),
        },
        _ => HotkeyState::Unknown,
    }
}

/// 当前已装载的热键（无论注册是否成功）。
///
/// 设置页用它确认「注册结果」对应的就是配置里的这一版组合，避免配置刚改动、
/// 消息线程还没重装时把上一版的结果误报给用户。
pub fn active_hotkey(kind: HotkeyKind) -> Option<HotkeySpec> {
    let guard = CTX.lock().ok()?;
    let ctx = guard.as_ref()?;
    match kind {
        HotkeyKind::Clipboard => ctx.hotkey.clone(),
        HotkeyKind::Launcher => ctx.launcher_hotkey.clone(),
        HotkeyKind::Screenshot => ctx.screenshot_hotkey.clone(),
        HotkeyKind::RestorePins => ctx.restore_hotkey.clone(),
    }
}

/// 从 windows 错误里取 Win32 错误码（`HRESULT_FROM_WIN32` 的低 16 位）。
fn win32_code(err: &windows::core::Error) -> i32 {
    (err.code().0 as u32 & 0xFFFF) as i32
}

/// 启动消息窗口线程。`hotkey` 为剪贴板盒热键，`launcher_hotkey` 为启动台热键，
/// `screenshot_hotkey` 为截图热键，`restore_hotkey` 为恢复历史贴图热键。
pub fn spawn(
    sink: EventSink,
    hotkey: Option<HotkeySpec>,
    launcher_hotkey: Option<HotkeySpec>,
    screenshot_hotkey: Option<HotkeySpec>,
    restore_hotkey: Option<HotkeySpec>,
) -> bool {
    if let Ok(mut slot) = SINK.lock() {
        *slot = Some(sink.clone());
    }
    let spawned = std::thread::Builder::new()
        .name("msg-window".into())
        .spawn(move || {
            run_message_loop(
                sink,
                hotkey,
                launcher_hotkey,
                screenshot_hotkey,
                restore_hotkey,
            );
            // 覆盖所有提前 return 的分支：线程结束后必须让 `request_quit` 不再空等。
            MSG_THREAD_EXITED.store(true, Ordering::SeqCst);
        });
    match spawned {
        Ok(_) => true,
        Err(e) => {
            log::error!("启动消息窗口线程失败: {e}");
            MSG_THREAD_EXITED.store(true, Ordering::SeqCst);
            false
        }
    }
}

fn run_message_loop(
    _sink: EventSink,
    hotkey: Option<HotkeySpec>,
    launcher_hotkey: Option<HotkeySpec>,
    screenshot_hotkey: Option<HotkeySpec>,
    restore_hotkey: Option<HotkeySpec>,
) {
    // 本线程负责托盘菜单与原生文件右键菜单。若线程为 DPI-unaware，系统会把
    // 物理坐标按缩放比虚拟化，导致菜单弹在点击点之外（实机 150% 下偏到 2/3 处）。
    // eframe 只在自己的线程设置感知级别，因此这里必须显式设置；用运行期探测，
    // 低版本系统缺失该 API 时降级而不是让进程加载失败。
    super::enable_thread_dpi_awareness_v2();
    // SAFETY: 注册窗口类并创建隐藏消息窗口，类名/实例句柄均有效。
    unsafe {
        let Ok(hinstance) = GetModuleHandleW(None) else {
            log::error!(
                "GetModuleHandleW 失败: {}",
                windows::core::Error::from_thread()
            );
            return;
        };
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance.into(),
            lpszClassName: w!("DeskNeat.MsgWindow"),
            ..Default::default()
        };
        let atom = RegisterClassW(&wc);
        if atom == 0 {
            log::error!(
                "RegisterClassW 失败: {}",
                windows::core::Error::from_thread()
            );
        }
        let hwnd = match CreateWindowExW(
            Default::default(),
            w!("DeskNeat.MsgWindow"),
            w!("DeskNeat"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                log::error!("创建消息窗口失败: {e}");
                return;
            }
        };
        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));

        if let Ok(mut slot) = CTX.lock() {
            *slot = Some(Ctx {
                hwnd,
                tray_added: false,
                tray_icon: None,
                hotkey: None,
                launcher_hotkey: None,
                screenshot_hotkey: None,
                restore_hotkey: None,
                taskbar_created,
            });
        }

        add_tray(hwnd);
        apply_hotkey(hotkey);
        apply_launcher_hotkey(launcher_hotkey);
        apply_screenshot_hotkey(screenshot_hotkey);
        apply_restore_hotkey(restore_hotkey);
        arm_reminder_timer(hwnd);
        let _ = windows::Win32::System::DataExchange::AddClipboardFormatListener(hwnd);

        let mut msg = MSG::default();
        loop {
            let res = GetMessageW(&mut msg, None, 0, 0);
            if res.0 == 0 || res.0 == -1 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    log::info!("消息窗口线程退出");
}

fn tray_tip() -> [u16; 128] {
    let mut tip = [0u16; 128];
    let text = crate::i18n::tr("DeskNeat · 桌面整理与剪贴板");
    for (i, ch) in text.encode_utf16().take(127).enumerate() {
        tip[i] = ch;
    }
    tip
}

/// 托盘图标：由 `brand` 在运行期程序化渲染成 32px RGBA，再转成 HICON。
///
/// 不写磁盘、不读 ICO 文件，和窗口图标 / exe 资源共用同一份矢量源。
fn load_tray_icon() -> Option<TrayIcon> {
    use windows::core::BOOL;
    use windows::Win32::Graphics::Gdi::{
        CreateBitmap, CreateDIBSection, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    };
    use windows::Win32::UI::WindowsAndMessaging::CreateIconIndirect;

    let (w, h, rgba) = crate::brand::render(32);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: bmi 为有效结构，bits 输出指针有效。
    let color = unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    if bits.is_null() {
        // SAFETY: 刚创建的位图需要释放。
        unsafe {
            let _ = DeleteObject(HGDIOBJ(color.0));
        }
        return None;
    }
    let pixels = (w * h) as usize;
    // SAFETY: DIB 至少 w*h*4 字节，且调用期间有效。
    unsafe {
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, pixels * 4);
        for i in 0..pixels {
            dst[i * 4] = rgba[i * 4 + 2];
            dst[i * 4 + 1] = rgba[i * 4 + 1];
            dst[i * 4 + 2] = rgba[i * 4];
            dst[i * 4 + 3] = rgba[i * 4 + 3];
        }
    }

    // AND 掩码（1bpp，行按 WORD 对齐）；Windows 主要读 alpha，掩码兼容旧路径。
    let stride = w.div_ceil(16) as usize * 2;
    let mut mask = vec![0u8; stride * h as usize];
    for y in 0..h as usize {
        for x in 0..w as usize {
            if rgba[(y * w as usize + x) * 4 + 3] < 128 {
                mask[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    // SAFETY: mask 长度满足 1bpp + WORD 行对齐要求。
    let mask_bmp = unsafe {
        CreateBitmap(
            w as i32,
            h as i32,
            1,
            1,
            Some(mask.as_ptr() as *const core::ffi::c_void),
        )
    };
    let info = ICONINFO {
        fIcon: BOOL(1),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bmp,
        hbmColor: color,
    };
    // SAFETY: 两个位图均有效；CreateIconIndirect 会复制位图，返回后即可释放。
    let created = unsafe { CreateIconIndirect(&info) };
    // SAFETY: 位图已复制进图标，释放临时位图。
    unsafe {
        let _ = DeleteObject(HGDIOBJ(mask_bmp.0));
        let _ = DeleteObject(HGDIOBJ(color.0));
    }
    match created {
        Ok(hicon) if !hicon.0.is_null() => {
            log::info!("托盘图标已生成：程序化矢量 32px（HICON={hicon:?}）");
            Some(TrayIcon::owned(hicon))
        }
        Ok(_) => {
            log::warn!("托盘图标句柄为空，回退系统图标");
            None
        }
        Err(e) => {
            log::warn!("创建托盘图标失败: {e}，回退系统图标");
            None
        }
    }
}

fn add_tray(hwnd: HWND) {
    // SAFETY: 优先使用项目内嵌图标，失败时回退系统共享图标（绝不销毁）。
    let icon = load_tray_icon()
        .or_else(|| unsafe { LoadIconW(None, IDI_APPLICATION).ok().map(TrayIcon::shared) });
    let Some(icon) = icon else {
        log::warn!("加载托盘图标失败");
        return;
    };
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_APP_TRAY,
        hIcon: icon.hicon,
        szTip: tray_tip(),
        ..Default::default()
    };
    // SAFETY: 托盘图标由本进程注册；句柄在替换前后都有明确所有权。
    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
    let registered = if added {
        true
    } else {
        // 图标可能已在通知区域（资源管理器未真正重建）：改用 MODIFY 覆盖。
        // SAFETY: 同上。
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() }
    };
    if !registered {
        log::warn!("添加托盘图标失败: {}", windows::core::Error::from_thread());
        // 注册失败时新句柄没有被系统持有，必须自行释放。
        icon.release();
        return;
    }
    // 注册成功：把新句柄收进 Ctx，并释放上一版自加载图标（共享图标自动跳过）。
    let old = CTX.lock().ok().and_then(|mut guard| {
        guard.as_mut().map(|ctx| {
            ctx.tray_added = true;
            ctx.tray_icon.replace(icon)
        })
    });
    if let Some(Some(old)) = old {
        old.release();
    }
    // SAFETY: 只读查询通知区域里图标的位置。
    unsafe {
        let ident = NOTIFYICONIDENTIFIER {
            cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: hwnd,
            uID: 1,
            guidItem: windows::core::GUID::zeroed(),
        };
        match Shell_NotifyIconGetRect(&ident) {
            Ok(r) => log::info!(
                "托盘图标已注册到通知区域：位置 {},{} {}x{}",
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top
            ),
            Err(e) => log::info!("托盘图标已注册（当前在折叠区，查询位置: {e}）"),
        }
    }
    let _ = &mut nid;
}

/// 弹一次托盘气泡（`NIM_MODIFY + NIF_INFO`）。
///
/// 返回 false 表示气泡通道不可用（托盘未注册/系统关闭通知），调用方可回退到盒内红点。
/// 气泡由 explorer 绘制，不抢焦点，也不受叠加层 `WS_EX_NOACTIVATE` 影响。
pub fn notify_due(title: &str, body: &str, box_id: &str) -> bool {
    show_balloon(title, body, Some(box_id))
}

/// 弹一次托盘气泡，但不关联任何盒子（点击不触发跳转），用于倒计时结束等非待办提醒。
pub fn notify_status(title: &str, body: &str) -> bool {
    show_balloon(title, body, None)
}

fn show_balloon(title: &str, body: &str, box_id: Option<&str>) -> bool {
    let Some(hwnd) = hwnd() else {
        return false;
    };
    if let Ok(mut guard) = LAST_BALLOON_BOX.lock() {
        *guard = box_id.map(str::to_string);
    }
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_INFO,
        szInfoTitle: wide_fixed(title),
        szInfo: wide_fixed(body),
        dwInfoFlags: NIIF_INFO,
        ..Default::default()
    };
    // SAFETY: 托盘图标由本进程注册，`hwnd` 仍有效；Shell 调用线程无关。
    let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool();
    if ok {
        log::info!("已通过托盘气泡提醒：{title} / {body}");
    } else {
        log::warn!("托盘气泡发送失败: {}", windows::core::Error::from_thread());
    }
    ok
}

fn wide_fixed<const N: usize>(text: &str) -> [u16; N] {
    let mut buf = [0u16; N];
    for (slot, unit) in buf.iter_mut().zip(text.encode_utf16()) {
        *slot = unit;
    }
    buf
}

fn remove_tray(hwnd: HWND) {
    // SAFETY: 删除托盘图标。
    unsafe {
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
    // 退出时释放自加载图标；共享系统图标不会销毁。
    let icon = CTX.lock().ok().and_then(|mut guard| {
        guard.as_mut().and_then(|ctx| {
            ctx.tray_added = false;
            ctx.tray_icon.take()
        })
    });
    if let Some(icon) = icon {
        icon.release();
    }
}

fn apply_hotkey(hotkey: Option<HotkeySpec>) {
    let hwnd = {
        let guard = match CTX.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        match guard.as_ref() {
            Some(ctx) => ctx.hwnd,
            None => return,
        }
    };
    // SAFETY: 注册/注销全局热键，句柄有效。
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
        match hotkey.as_ref() {
            Some(hk) => match HotkeySpec::vk_of(&hk.key) {
                Some(vk) => match RegisterHotKey(Some(hwnd), HOTKEY_ID, hk.modifiers(), vk) {
                    Ok(()) => {
                        log::info!("全局热键已注册: {}", hk.describe());
                        store_hotkey_state(HotkeyKind::Clipboard, HotkeyState::Registered);
                    }
                    Err(e) => {
                        log::warn!("全局热键注册失败（可能被占用）: {} ({e})", hk.describe());
                        store_hotkey_state(
                            HotkeyKind::Clipboard,
                            HotkeyState::Failed {
                                code: win32_code(&e),
                            },
                        );
                    }
                },
                None => {
                    log::warn!("全局热键按键名无效，无法注册: {}", hk.describe());
                    store_hotkey_state(HotkeyKind::Clipboard, HotkeyState::Failed { code: 0 });
                }
            },
            None => store_hotkey_state(HotkeyKind::Clipboard, HotkeyState::Unknown),
        }
    }
    if let Ok(mut guard) = CTX.lock() {
        if let Some(ctx) = guard.as_mut() {
            ctx.hotkey = hotkey;
        }
    }
}

fn apply_launcher_hotkey(hotkey: Option<HotkeySpec>) {
    let hwnd = {
        let guard = match CTX.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        match guard.as_ref() {
            Some(ctx) => ctx.hwnd,
            None => return,
        }
    };
    // SAFETY: 注册/注销全局热键，句柄有效。
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID_LAUNCHER);
        match hotkey.as_ref() {
            Some(hk) => match HotkeySpec::vk_of(&hk.key) {
                Some(vk) => {
                    match RegisterHotKey(Some(hwnd), HOTKEY_ID_LAUNCHER, hk.modifiers(), vk) {
                        Ok(()) => {
                            log::info!("启动台热键已注册: {}", hk.describe());
                            store_hotkey_state(HotkeyKind::Launcher, HotkeyState::Registered);
                        }
                        Err(e) => {
                            log::warn!("启动台热键注册失败（可能被占用）: {} ({e})", hk.describe());
                            store_hotkey_state(
                                HotkeyKind::Launcher,
                                HotkeyState::Failed {
                                    code: win32_code(&e),
                                },
                            );
                        }
                    }
                }
                None => {
                    log::warn!("启动台热键按键名无效，无法注册: {}", hk.describe());
                    store_hotkey_state(HotkeyKind::Launcher, HotkeyState::Failed { code: 0 });
                }
            },
            None => store_hotkey_state(HotkeyKind::Launcher, HotkeyState::Unknown),
        }
    }
    if let Ok(mut guard) = CTX.lock() {
        if let Some(ctx) = guard.as_mut() {
            ctx.launcher_hotkey = hotkey;
        }
    }
}

/// 装载/重装截图全局热键。
fn apply_screenshot_hotkey(hotkey: Option<HotkeySpec>) {
    let hwnd = {
        let guard = match CTX.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        match guard.as_ref() {
            Some(ctx) => ctx.hwnd,
            None => return,
        }
    };
    // SAFETY: 注册/注销全局热键，句柄有效。
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID_SCREENSHOT);
        match hotkey.as_ref() {
            Some(hk) => match HotkeySpec::vk_of(&hk.key) {
                Some(vk) => {
                    match RegisterHotKey(Some(hwnd), HOTKEY_ID_SCREENSHOT, hk.modifiers(), vk) {
                        Ok(()) => {
                            log::info!("截图热键已注册: {}", hk.describe());
                            store_hotkey_state(HotkeyKind::Screenshot, HotkeyState::Registered);
                        }
                        Err(e) => {
                            log::warn!("截图热键注册失败（可能被占用）: {} ({e})", hk.describe());
                            store_hotkey_state(
                                HotkeyKind::Screenshot,
                                HotkeyState::Failed {
                                    code: win32_code(&e),
                                },
                            );
                        }
                    }
                }
                None => {
                    log::warn!("截图热键按键名无效，无法注册: {}", hk.describe());
                    store_hotkey_state(HotkeyKind::Screenshot, HotkeyState::Failed { code: 0 });
                }
            },
            None => store_hotkey_state(HotkeyKind::Screenshot, HotkeyState::Unknown),
        }
    }
    if let Ok(mut guard) = CTX.lock() {
        if let Some(ctx) = guard.as_mut() {
            ctx.screenshot_hotkey = hotkey;
        }
    }
}

/// 装载/重装「恢复历史贴图」全局热键。
fn apply_restore_hotkey(hotkey: Option<HotkeySpec>) {
    let hwnd = {
        let guard = match CTX.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        match guard.as_ref() {
            Some(ctx) => ctx.hwnd,
            None => return,
        }
    };
    // SAFETY: 注册/注销全局热键，句柄有效。
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID_RESTORE_PINS);
        match hotkey.as_ref() {
            Some(hk) => match HotkeySpec::vk_of(&hk.key) {
                Some(vk) => {
                    match RegisterHotKey(Some(hwnd), HOTKEY_ID_RESTORE_PINS, hk.modifiers(), vk) {
                        Ok(()) => {
                            log::info!("恢复贴图热键已注册: {}", hk.describe());
                            store_hotkey_state(HotkeyKind::RestorePins, HotkeyState::Registered);
                        }
                        Err(e) => {
                            log::warn!(
                                "恢复贴图热键注册失败（可能被占用）: {} ({e})",
                                hk.describe()
                            );
                            store_hotkey_state(
                                HotkeyKind::RestorePins,
                                HotkeyState::Failed {
                                    code: win32_code(&e),
                                },
                            );
                        }
                    }
                }
                None => {
                    log::warn!("恢复贴图热键按键名无效，无法注册: {}", hk.describe());
                    store_hotkey_state(HotkeyKind::RestorePins, HotkeyState::Failed { code: 0 });
                }
            },
            None => store_hotkey_state(HotkeyKind::RestorePins, HotkeyState::Unknown),
        }
    }
    if let Ok(mut guard) = CTX.lock() {
        if let Some(ctx) = guard.as_mut() {
            ctx.restore_hotkey = hotkey;
        }
    }
}

/// 装载/重装到期提醒定时器（粒度由调度器按是否存在短周期任务决定）。
fn arm_reminder_timer(hwnd: HWND) {
    let interval = if REMINDER_TIMER_FIRST.swap(false, Ordering::Relaxed) {
        2_000
    } else {
        crate::reminder::scheduler::tick_interval_ms()
    };
    // SAFETY: 句柄属于本线程创建的隐藏窗口，随窗口销毁自动回收。
    unsafe {
        let _ = SetTimer(Some(hwnd), TIMER_REMINDER, interval, None);
    }
}

/// UI 线程请求按新的粒度重装定时器（快照变化后调用）。
pub fn refresh_reminder_timer() {
    let Some(hwnd) = hwnd() else {
        return;
    };
    // SAFETY: 只向消息窗口投递命令，定时器本身仍在消息线程上操作。
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_APP_REFRESH_TIMER, WPARAM(0), LPARAM(0));
    }
}

/// 扫描一次到期提醒并把结果交给 UI 线程（展示与周期推进都在 UI 线程完成）。
fn run_reminder_scan() {
    let now = crate::reminder::scheduler::now_secs();
    // 首次 tick 或时钟跳变（睡眠/改表）时同样走这次扫描，等价于「启动补提醒」。
    let _ = crate::reminder::scheduler::note_tick(now);
    let due = crate::reminder::scheduler::scan(now);
    if due.is_empty() {
        return;
    }
    log::info!(
        "到期提醒：{} 项（最近：{} · {}）",
        due.len(),
        due[0].box_name,
        due[0].text
    );
    if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
        sink.emit(BgEvent::RemindersDue(due));
    }
}

fn show_tray_menu(hwnd: HWND) {
    // SAFETY: 构建并弹出原生托盘菜单。
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            log::warn!("创建托盘菜单失败: {}", windows::core::Error::from_thread());
            return;
        };
        let overlay_label = if OVERLAY_VISIBLE.load(Ordering::Relaxed) {
            "隐藏桌面整理层"
        } else {
            "显示桌面整理层"
        };
        let pause_label = if PAUSED.load(Ordering::Relaxed) {
            "恢复剪贴板记录"
        } else {
            "暂停剪贴板记录"
        };
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_SHOW_CLIPBOARD,
            &windows::core::HSTRING::from(crate::i18n::tr("显示剪贴板盒")),
        );
        let overlay_label = windows::core::HSTRING::from(crate::i18n::tr(overlay_label));
        let pause_label = windows::core::HSTRING::from(crate::i18n::tr(pause_label));
        let _ = AppendMenuW(menu, MF_STRING, ID_TOGGLE_OVERLAY, &overlay_label);
        let _ = AppendMenuW(menu, MF_STRING, ID_TOGGLE_PAUSE, &pause_label);
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_NEW_BOX,
            &windows::core::HSTRING::from(crate::i18n::tr("新建盒子")),
        );
        // 托盘快速新建常用时长：子菜单避免把主菜单撑得太长。
        if let Ok(sub) = CreatePopupMenu() {
            for (i, minutes) in crate::config::COUNTDOWN_PRESETS.iter().enumerate() {
                let label = windows::core::HSTRING::from(crate::i18n::trf("{} 分钟", &[minutes]));
                let _ = AppendMenuW(sub, MF_STRING, ID_COUNTDOWN_BASE + i, &label);
            }
            let _ = AppendMenuW(
                menu,
                MF_POPUP,
                sub.0 as usize,
                &windows::core::HSTRING::from(crate::i18n::tr("新建倒计时")),
            );
        }
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_AUTO_GROUP,
            &windows::core::HSTRING::from(crate::i18n::tr("自动整理")),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_RESTORE_AUTO,
            &windows::core::HSTRING::from(crate::i18n::tr("恢复自动排列")),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_ENABLE_BOARD,
            &windows::core::HSTRING::from(crate::i18n::tr("启用棋盘摆放")),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_SCREENSHOT,
            &windows::core::HSTRING::from(crate::i18n::tr("截图")),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_SCREENSHOT_OCR,
            &windows::core::HSTRING::from(crate::i18n::tr("截图并识别文字")),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_RESTORE_PINS,
            &windows::core::HSTRING::from(crate::i18n::tr("恢复历史贴图")),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_LAUNCHER,
            &windows::core::HSTRING::from(crate::i18n::tr("启动台")),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_SETTINGS,
            &windows::core::HSTRING::from(crate::i18n::tr("设置")),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_EXIT,
            &windows::core::HSTRING::from(crate::i18n::tr("退出 DeskNeat")),
        );

        let mut pt = windows::Win32::Foundation::POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        // TPM_RETURNCMD 不会投递 WM_COMMAND，这里直接处理返回值
        if cmd.0 != 0 {
            handle_menu_command(cmd.0 as usize);
        }
    }
}

fn handle_menu_command(id: usize) {
    let sink = SINK.lock().ok().and_then(|g| g.clone());
    let Some(sink) = sink else {
        return;
    };
    match id {
        ID_SHOW_CLIPBOARD => sink.emit(BgEvent::Tray(TrayCommand::ShowClipboardBox)),
        ID_TOGGLE_OVERLAY => sink.emit(BgEvent::Tray(TrayCommand::ToggleOverlay)),
        ID_TOGGLE_PAUSE => sink.emit(BgEvent::Tray(TrayCommand::TogglePause)),
        ID_NEW_BOX => sink.emit(BgEvent::Tray(TrayCommand::NewBox)),
        _ if (ID_COUNTDOWN_BASE..ID_COUNTDOWN_BASE + crate::config::COUNTDOWN_PRESETS.len())
            .contains(&id) =>
        {
            let minutes = crate::config::COUNTDOWN_PRESETS[id - ID_COUNTDOWN_BASE];
            sink.emit(BgEvent::Tray(TrayCommand::NewCountdown(minutes)));
        }
        ID_AUTO_GROUP => sink.emit(BgEvent::Tray(TrayCommand::AutoGroup)),
        ID_RESTORE_AUTO => sink.emit(BgEvent::Tray(TrayCommand::RestoreAutoArrange)),
        ID_ENABLE_BOARD => sink.emit(BgEvent::Tray(TrayCommand::EnableBoardPlacement)),
        ID_LAUNCHER => sink.emit(BgEvent::Tray(TrayCommand::Launcher)),
        ID_SCREENSHOT => sink.emit(BgEvent::Tray(TrayCommand::Screenshot)),
        ID_SCREENSHOT_OCR => sink.emit(BgEvent::Tray(TrayCommand::ScreenshotOcr)),
        ID_RESTORE_PINS => sink.emit(BgEvent::Tray(TrayCommand::RestorePins)),
        ID_SETTINGS => sink.emit(BgEvent::Tray(TrayCommand::Settings)),
        ID_EXIT => sink.emit(BgEvent::Tray(TrayCommand::Exit)),
        _ => log::debug!("未知托盘命令 {id}"),
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: 从窗口用户数据读取自身上下文；仅在消息线程访问。
    match msg {
        WM_APP_TRAY => {
            let event = (lparam.0 as u32) & 0xFFFF;
            if event == WM_LBUTTONUP {
                // 点击托盘时前台是任务栏/资源管理器，不能作为自动粘贴目标
                if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                    sink.emit(BgEvent::ShowClipboardBox);
                }
            } else if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                show_tray_menu(hwnd);
            } else if event == NIN_BALLOONUSERCLICK {
                // 点击气泡：唤出气泡对应的待办盒（叠加层被隐藏时同样恢复）。
                let box_id = LAST_BALLOON_BOX.lock().ok().and_then(|g| g.clone());
                if let (Some(sink), Some(box_id)) =
                    (SINK.lock().ok().and_then(|g| g.clone()), box_id)
                {
                    sink.emit(BgEvent::ReminderActivated(box_id));
                }
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            // 按热键 id 分发：剪贴板盒热键 vs 启动台热键。
            let id = wparam.0 as i32;
            log::info!(
                "热键[id={}] [t={}] 消息线程收到 WM_HOTKEY",
                id,
                crate::platform::shell_menu::now_ms()
            );
            // 设置窗口打开时只保留截图热键：剪贴板盒、启动台、恢复贴图都不响应，
            // 避免在弹出的设置窗里误触托盘菜单或切换窗口。
            if SETTINGS_OPEN.load(Ordering::Relaxed) && !hotkey_allowed_when_settings_open(id) {
                log::debug!("设置窗口打开中，忽略全局热键 id={id}");
                return LRESULT(0);
            }
            if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                if id == HOTKEY_ID_LAUNCHER {
                    sink.emit(BgEvent::Tray(TrayCommand::Launcher));
                } else if id == HOTKEY_ID_SCREENSHOT {
                    sink.emit(BgEvent::Tray(TrayCommand::Screenshot));
                } else if id == HOTKEY_ID_RESTORE_PINS {
                    sink.emit(BgEvent::Tray(TrayCommand::RestorePins));
                } else {
                    // 双击盒子条目时再取当前前台窗口粘贴。
                    sink.emit(BgEvent::ShowClipboardBox);
                }
            }
            LRESULT(0)
        }
        WM_APP_ACTIVATE => {
            // 来自"第二次启动"的唤醒：即使叠加层此前被隐藏，也要恢复显示剪贴板盒，
            // 让用户能看到明确的唤醒反馈。
            if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                log::info!("收到唤醒请求（第二个进程/外部消息），显示叠加层与剪贴板盒");
                sink.emit(BgEvent::Activate);
            }
            LRESULT(0)
        }
        WM_CLIPBOARDUPDATE => {
            if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                sink.emit(BgEvent::ClipboardChanged);
            }
            LRESULT(0)
        }
        WM_APP_RELOAD_HOTKEY => {
            // 只有真正有待更新的槽位才重装：外层 Some 表示「有变更」，
            // 内层 None 表示「要关闭该热键」。若只用 flatten()，改一个热键会把
            // 另一个没变化的热键当成 None 注销掉。
            let pending = NEXT_HOTKEY.lock().ok().and_then(|mut g| g.take());
            if let Some(spec) = pending {
                apply_hotkey(spec);
            }
            let pending = NEXT_LAUNCHER_HOTKEY.lock().ok().and_then(|mut g| g.take());
            if let Some(spec) = pending {
                apply_launcher_hotkey(spec);
            }
            let pending = NEXT_SCREENSHOT_HOTKEY
                .lock()
                .ok()
                .and_then(|mut g| g.take());
            if let Some(spec) = pending {
                apply_screenshot_hotkey(spec);
            }
            let pending = NEXT_RESTORE_HOTKEY.lock().ok().and_then(|mut g| g.take());
            if let Some(spec) = pending {
                apply_restore_hotkey(spec);
            }
            LRESULT(0)
        }
        WM_APP_REFRESH_TIMER => {
            arm_reminder_timer(hwnd);
            LRESULT(0)
        }
        WM_APP_REPAINT => {
            if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                sink.emit(BgEvent::Repaint);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_LAYER => {
            // 连发重试：不在这里 KillTimer，只递减计数，覆盖系统稍后才完成的
            // “抬起 Progman”动作；计数归零后停表。
            crate::platform::desktop::on_shell_layer_event();
            let left = LAYER_RETRIES.load(Ordering::Relaxed);
            if left <= 1 {
                LAYER_RETRIES.store(0, Ordering::Relaxed);
                // SAFETY: 一次性停止本窗口的定时器。
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_LAYER);
                }
            } else {
                LAYER_RETRIES.store(left - 1, Ordering::Relaxed);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_LAYER_LATE => {
            // SAFETY: 一次性定时器，触发后立即销毁。
            unsafe {
                let _ = KillTimer(Some(hwnd), wparam.0);
            }
            crate::platform::desktop::on_shell_layer_event();
            LRESULT(0)
        }
        WM_APP_LAYER_FIX => {
            schedule_layer_fix();
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_REMINDER => {
            run_reminder_scan();
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            // 睡眠/休眠恢复后立刻补一次扫描，不等下一个定时器周期。
            if wparam.0 == PBT_APMRESUMEAUTOMATIC || wparam.0 == PBT_APMRESUMESUSPEND {
                log::info!("系统从睡眠/休眠恢复，立即补扫到期提醒");
                run_reminder_scan();
                // 恢复后图形上下文可能被重置：让 UI 线程重钉宠物层级并重绘一帧。
                if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                    sink.emit(BgEvent::SystemResumed);
                }
            }
            LRESULT(0)
        }
        crate::platform::shell_menu::WM_APP_SHELL_MENU => {
            let nested = crate::platform::shell_menu::in_modal();
            let req = crate::platform::shell_menu::take_request();
            log::info!(
                "菜单[t={}] 消息线程收到 WM_APP_SHELL_MENU 请求存在={} 模态中={}",
                crate::platform::shell_menu::now_ms(),
                req.is_some(),
                nested
            );
            if nested {
                // 模态循环内的重入消息：丢弃请求，并且不能释放外层菜单的占用标记。
                log::info!("菜单：丢弃模态循环内的嵌套文件菜单请求");
            } else if let Some(req) = req {
                if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                    if let Some((req, reason)) = crate::platform::shell_menu::show(req, hwnd, &sink)
                    {
                        log::warn!("原生右键菜单不可用（{reason}），退回内置菜单");
                        sink.emit(BgEvent::ShellMenuFallback(req));
                    }
                }
            } else {
                crate::platform::shell_menu::release_owned();
            }
            LRESULT(0)
        }
        crate::platform::shell_menu::WM_APP_DESKTOP_MENU => {
            let nested = crate::platform::shell_menu::in_modal();
            let req = crate::platform::shell_menu::take_desktop_request();
            log::info!(
                "菜单[t={}] 消息线程收到 WM_APP_DESKTOP_MENU 请求存在={} 模态中={}",
                crate::platform::shell_menu::now_ms(),
                req.is_some(),
                nested
            );
            if nested {
                // 模态循环内的重入消息：丢弃请求，并且不能释放外层菜单的占用标记。
                log::info!("菜单：丢弃模态循环内的嵌套桌面菜单请求");
            } else if let Some((x, y)) = req {
                if crate::platform::shell_menu::desktop_fallback_forced() {
                    // 测试开关：通过真实的降级事件路径，验证 UI 线程的坐标换算。
                    log::warn!("桌面菜单：测试开关强制降级");
                    if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                        sink.emit(BgEvent::DesktopMenuFallback {
                            x,
                            y,
                            reason: crate::platform::shell_menu::FALLBACK_FORCED_REASON.to_string(),
                        });
                    }
                    crate::platform::shell_menu::release_owned();
                } else if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                    if let Some(reason) =
                        crate::platform::shell_menu::show_desktop(x, y, hwnd, &sink)
                    {
                        log::warn!("桌面原生菜单不可用（{reason}），退回内置菜单");
                        sink.emit(BgEvent::DesktopMenuFallback {
                            x,
                            y,
                            reason: reason.to_string(),
                        });
                    }
                }
            } else {
                crate::platform::shell_menu::release_owned();
            }
            LRESULT(0)
        }
        WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR => {
            if let Some(result) = crate::platform::shell_menu::forward_menu_msg(msg, wparam, lparam)
            {
                result
            } else {
                // SAFETY: 无活动 Shell 菜单时交给默认窗口过程。
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            handle_menu_command(id);
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                sink.emit(BgEvent::DisplayChanged);
            }
            schedule_layer_fix();
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            // 系统设置变化（主题、壁纸、环境变量等）不重排窗口，只刷新主题并让
            // UI 线程按指纹确认是否需要重采壁纸（重复消息不会触发重复解码）。
            if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                sink.emit(BgEvent::SystemThemeChanged);
                sink.emit(BgEvent::WallpaperChanged);
            }
            schedule_layer_fix();
            LRESULT(0)
        }
        WM_CLOSE => {
            // 只有 UI 线程已经发起退出（`request_quit`）时才销毁窗口。
            // 否则这是外部直接关闭隐藏窗口：只销毁窗口会结束消息线程，但 eframe 的
            // UI 线程仍在跑，进程残留且没有托盘图标，用户只能再杀一次进程。
            // 这里把退出请求转交 UI 线程，让它走统一的 `DeskApp::shutdown`。
            if !UI_EXITING.load(Ordering::SeqCst) {
                if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                    log::info!("隐藏消息窗口收到 WM_CLOSE：转交 UI 线程执行完整退出");
                    sink.emit(BgEvent::Tray(TrayCommand::Exit));
                    return LRESULT(0);
                }
                // 事件通道不可用（异常状态）时退化为直接关闭窗口。
                log::warn!("隐藏消息窗口收到 WM_CLOSE 但事件通道不可用，直接关闭窗口");
            }
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            remove_tray(hwnd);
            // SAFETY: 注销热键与剪贴板监听。
            unsafe {
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID_LAUNCHER);
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID_SCREENSHOT);
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID_RESTORE_PINS);
                let _ = windows::Win32::System::DataExchange::RemoveClipboardFormatListener(hwnd);
                let hook = LAYER_HOOK.swap(0, Ordering::Relaxed);
                if hook != 0 {
                    let _ = UnhookWinEvent(HWINEVENTHOOK(hook as *mut core::ffi::c_void));
                }
                let reorder = LAYER_REORDER_HOOK.swap(0, Ordering::Relaxed);
                if reorder != 0 {
                    let _ = UnhookWinEvent(HWINEVENTHOOK(reorder as *mut core::ffi::c_void));
                }
                let _ = KillTimer(Some(hwnd), TIMER_LAYER);
            }
            store_hotkey_state(HotkeyKind::Clipboard, HotkeyState::Unknown);
            store_hotkey_state(HotkeyKind::Launcher, HotkeyState::Unknown);
            store_hotkey_state(HotkeyKind::Screenshot, HotkeyState::Unknown);
            store_hotkey_state(HotkeyKind::RestorePins, HotkeyState::Unknown);
            // SAFETY: 结束消息循环。
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_CREATE => {
            // 事件驱动桌面层级校正：前台切换 / 最小化 / 还原时触发一次。
            // SAFETY: 安装 out-of-context 钩子，回调在本线程消息循环中执行。
            unsafe {
                let hook = SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_MINIMIZEEND,
                    None,
                    Some(layer_event_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
                LAYER_HOOK.store(hook.0 as isize, Ordering::Relaxed);
                if hook.is_invalid() {
                    log::warn!("安装桌面层级事件钩子失败");
                }
                // 桌面宿主 z 序重排：Win+D 抬起 Progman 的瞬间触发，用于把
                // 叠加层立刻插回宿主之上，避免盒子整层消失 100-200ms。
                let reorder = SetWinEventHook(
                    EVENT_OBJECT_REORDER,
                    EVENT_OBJECT_REORDER,
                    None,
                    Some(layer_event_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
                LAYER_REORDER_HOOK.store(reorder.0 as isize, Ordering::Relaxed);
                if reorder.is_invalid() {
                    log::warn!("安装桌面宿主重排事件钩子失败");
                }
            }
            LRESULT(0)
        }
        _ => {
            // 检查任务栏重建消息
            let taskbar_msg = CTX
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|c| c.taskbar_created))
                .unwrap_or(0);
            if taskbar_msg != 0 && msg == taskbar_msg {
                log::info!("检测到资源管理器重启，重建托盘图标");
                add_tray(hwnd);
                if let Some(sink) = SINK.lock().ok().and_then(|g| g.clone()) {
                    sink.emit(BgEvent::DisplayChanged);
                }
                schedule_layer_fix();
                return LRESULT(0);
            }
            // SAFETY: 交给默认窗口过程处理。
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

/// shell 层级事件后：先立即校正一次，再用 15ms 连发覆盖系统稍后的 z 序调整。
fn schedule_layer_fix() {
    crate::platform::desktop::on_shell_layer_event();
    if let Some(hwnd) = hwnd() {
        LAYER_RETRIES.store(8, Ordering::Relaxed);
        // SAFETY: 同一 id 的定时器会被重置；窗口销毁后失败无副作用。
        unsafe {
            let _ = SetTimer(Some(hwnd), TIMER_LAYER, 15, None);
            let _ = SetTimer(Some(hwnd), TIMER_LAYER_LATE, 600, None);
        }
    }
}

/// 供低级键盘钩子调用：检测到 Win+D 后请求一次层级校正。
///
/// WinEvent 的前台事件在部分系统上不会送达 out-of-context 钩子，而 Win+D 一定会
/// 经过 `WH_KEYBOARD_LL`，因此用它作为可靠触发源；只在消息线程做一次校正，
/// 不轮询、不改键盘行为。
pub fn request_layer_fix() {
    if let Some(hwnd) = hwnd() {
        // SAFETY: 只投递自定义消息，窗口销毁后失败无副作用。
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_LAYER_FIX, WPARAM(0), LPARAM(0));
        }
    }
}

/// WinEvent 回调：前台切换、最小化/还原时校正叠加层层级。
unsafe extern "system" fn layer_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    _window: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if event == EVENT_OBJECT_REORDER {
        // z 序重排事件量很大（每次切窗口都会触发），只关心桌面宿主本身；
        // 自己的叠加层（同进程）已被 SKIPOWNPROCESS 过滤，不会自激。
        if crate::platform::desktop::is_desktop_host_window(_window) {
            log::debug!("桌面宿主 z 序重排：立即校正叠加层层级");
            request_layer_fix();
        }
        return;
    }
    if event == EVENT_SYSTEM_FOREGROUND
        || event == EVENT_SYSTEM_MINIMIZESTART
        || event == EVENT_SYSTEM_MINIMIZEEND
    {
        schedule_layer_fix();
        // 唤醒 UI 线程重算前台：关闭最后一个外部窗口后，前台可能变成更高完整性
        // 级别的 1×1 幽灵窗口，低级键盘钩子收不到按键，需要 UI 开启轮询兜底。
        request_ui_repaint();
    }
}

/// 运行时更新全局热键（UI 线程调用）。
pub fn update_hotkey(spec: Option<HotkeySpec>) -> bool {
    if let Ok(mut g) = NEXT_HOTKEY.lock() {
        *g = Some(spec);
    }
    let hwnd = CTX
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|c| c.hwnd.0 as isize))
        .unwrap_or(0);
    if hwnd == 0 {
        return false;
    }
    let hwnd_ref = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: 向消息窗口投递重新注册命令。
    unsafe { PostMessageW(Some(hwnd_ref), WM_APP_RELOAD_HOTKEY, WPARAM(0), LPARAM(0)).is_ok() }
}

/// 运行时更新启动台全局热键（UI 线程调用）。
pub fn update_launcher_hotkey(spec: Option<HotkeySpec>) -> bool {
    if let Ok(mut g) = NEXT_LAUNCHER_HOTKEY.lock() {
        *g = Some(spec);
    }
    let hwnd = CTX
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|c| c.hwnd.0 as isize))
        .unwrap_or(0);
    if hwnd == 0 {
        return false;
    }
    let hwnd_ref = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: 向消息窗口投递重新注册命令。
    unsafe { PostMessageW(Some(hwnd_ref), WM_APP_RELOAD_HOTKEY, WPARAM(0), LPARAM(0)).is_ok() }
}

/// 请求 UI 线程立即重绘一帧（可从任意线程调用）。
pub fn request_ui_repaint() {
    if let Some(hwnd) = hwnd() {
        // SAFETY: 向本进程消息窗口投递自定义消息；窗口销毁后投递失败无副作用。
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_REPAINT, WPARAM(0), LPARAM(0));
        }
    }
}

/// 设置窗口打开/关闭时同步状态：打开期间除截图外的全局热键不响应。
pub fn set_settings_open(open: bool) {
    SETTINGS_OPEN.store(open, Ordering::Relaxed);
}

/// 设置窗口是否打开（键盘钩子据此让出 Win+Space）。
pub fn settings_open() -> bool {
    SETTINGS_OPEN.load(Ordering::Relaxed)
}

/// 设置窗口打开时只有截图热键仍放行。
fn hotkey_allowed_when_settings_open(id: i32) -> bool {
    id == HOTKEY_ID_SCREENSHOT
}

/// 运行时更新「恢复历史贴图」全局热键（UI 线程调用）。
pub fn update_restore_hotkey(spec: Option<HotkeySpec>) -> bool {
    if let Ok(mut g) = NEXT_RESTORE_HOTKEY.lock() {
        *g = Some(spec);
    }
    let hwnd = CTX
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|c| c.hwnd.0 as isize))
        .unwrap_or(0);
    if hwnd == 0 {
        return false;
    }
    let hwnd_ref = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: 向消息窗口投递重新注册命令。
    unsafe { PostMessageW(Some(hwnd_ref), WM_APP_RELOAD_HOTKEY, WPARAM(0), LPARAM(0)).is_ok() }
}

/// 运行时更新截图全局热键（UI 线程调用）。
pub fn update_screenshot_hotkey(spec: Option<HotkeySpec>) -> bool {
    if let Ok(mut g) = NEXT_SCREENSHOT_HOTKEY.lock() {
        *g = Some(spec);
    }
    let hwnd = CTX
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|c| c.hwnd.0 as isize))
        .unwrap_or(0);
    if hwnd == 0 {
        return false;
    }
    let hwnd_ref = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: 向消息窗口投递重新注册命令。
    unsafe { PostMessageW(Some(hwnd_ref), WM_APP_RELOAD_HOTKEY, WPARAM(0), LPARAM(0)).is_ok() }
}

pub fn set_paused(paused: bool) {
    PAUSED.store(paused, Ordering::Relaxed);
}

/// 供其它平台模块（原生右键菜单）向消息窗口线程投递任务。
pub fn hwnd() -> Option<HWND> {
    CTX.lock().ok().and_then(|g| g.as_ref().map(|c| c.hwnd))
}

pub fn set_overlay_visible(visible: bool) {
    OVERLAY_VISIBLE.store(visible, Ordering::Relaxed);
}

/// 请求退出程序（由 UI 线程在清理完成后调用：销毁消息窗口结束消息循环）。
///
/// 会等待消息线程真正处理完 `WM_DESTROY`（删托盘图标、注销热键、移除剪贴板监听），
/// 避免 `std::process::exit` 抢在前面导致残留「幽灵」托盘图标。
pub fn request_quit() {
    UI_EXITING.store(true, Ordering::SeqCst);
    let target = hwnd().or_else(|| {
        // SAFETY: CTX 尚未就绪时按类名/标题查找隐藏窗口。
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::FindWindowW(
                w!("DeskNeat.MsgWindow"),
                w!("DeskNeat"),
            )
            .ok()
        }
    });
    if let Some(hwnd) = target {
        // SAFETY: 向消息窗口投递关闭消息；窗口销毁后投递失败也无副作用。
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    let deadline = std::time::Instant::now() + EXIT_WAIT;
    while !MSG_THREAD_EXITED.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if !MSG_THREAD_EXITED.load(Ordering::SeqCst) {
        log::warn!(
            "等待消息窗口线程退出超时（{} ms），继续结束进程",
            EXIT_WAIT.as_millis()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 托盘图标不再读取 ICO 资源：直接校验程序化渲染结果可用于 HICON。
    #[test]
    fn tray_icon_source_is_procedural_and_visible() {
        let (w, h, rgba) = crate::brand::render(32);
        assert_eq!((w, h), (32, 32));
        assert_eq!(rgba.len(), 32 * 32 * 4);
        assert!(rgba.chunks(4).any(|px| px[3] > 200), "应有不透明像素");
        assert!(rgba.chunks(4).any(|px| px[3] == 0), "圆角外应保留透明");
    }

    /// 设置窗口打开时，只有截图热键放行，其余全局热键被屏蔽。
    #[test]
    fn settings_window_only_lets_screenshot_hotkey_through() {
        assert!(hotkey_allowed_when_settings_open(HOTKEY_ID_SCREENSHOT));
        assert!(!hotkey_allowed_when_settings_open(HOTKEY_ID));
        assert!(!hotkey_allowed_when_settings_open(HOTKEY_ID_LAUNCHER));
        assert!(!hotkey_allowed_when_settings_open(HOTKEY_ID_RESTORE_PINS));
    }

    /// 外部直接向隐藏消息窗口发 `WM_CLOSE` 时，必须转交 UI 线程执行完整退出，
    /// 而不是只销毁窗口（那样只会结束消息线程，进程残留）。
    #[test]
    fn external_wm_close_is_forwarded_to_ui_thread() {
        let (sink, rx) = EventSink::new(egui::Context::default());
        assert!(
            spawn(sink, None, None, None, None),
            "消息窗口线程应启动成功"
        );

        let mut hwnd = None;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if let Some(h) = self::hwnd() {
                hwnd = Some(h);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let hwnd = hwnd.expect("消息窗口应在 3 秒内创建完成");

        // SAFETY: 句柄由本模块的消息线程创建，投递消息是线程安全的。
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }

        // 消息线程可能同时推送定时器扫描等事件，这里只等待转发出来的退出命令。
        let mut forwarded_exit = false;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            match rx.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(BgEvent::Tray(TrayCommand::Exit)) => {
                    forwarded_exit = true;
                    break;
                }
                Ok(_) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(
            forwarded_exit,
            "外部 WM_CLOSE 应转发 TrayCommand::Exit 到 UI 线程"
        );

        // UI 线程清理完成后调用 request_quit：窗口销毁、消息线程结束。
        request_quit();
        // SAFETY: 只读查询窗口是否仍然存在。
        assert!(
            !unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(hwnd)) }.as_bool(),
            "request_quit 之后隐藏窗口应已销毁"
        );
        assert!(
            MSG_THREAD_EXITED.load(Ordering::SeqCst),
            "request_quit 之后消息线程应已结束"
        );
    }
}
