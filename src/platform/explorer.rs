//! Windows 资源管理器窗口支持：空格快速预览的「前台判定 + 唯一选中项查询」。
//!
//! 桌面预览由叠加层自己承担；资源管理器是别人的窗口，我们既不能读取它的选中状态，
//! 也不能把面板画在自己那块 `AlwaysOnBottom` 的叠加层里（会被资源管理器窗口盖住）。
//! 因此这里只做两件事：
//!
//! 1. 在低级键盘钩子里做**极轻量**的判定：前台是不是资源管理器窗口、焦点是否在
//!    文本输入框/菜单里。只有两项都满足时钩子才吞掉空格（COM 查询放到 UI 线程外的
//!    临时线程，钩子回调里绝不做可能阻塞的事情）。
//! 2. 用 `IShellWindows` 找到该窗口对应的视图，读取唯一选中项的真实路径。
//!
//! 另外提供预览窗口（独立顶层窗口）的定位、置顶不激活与句柄登记，
//! 让钩子在预览窗口自身获得焦点时仍能接管空格 / Esc。

use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc;

use windows::core::{Interface, GUID, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMWA_BORDER_COLOR,
    DWMWA_CLOAKED, DWMWA_COLOR_NONE, DWMWA_NCRENDERING_POLICY, DWMWA_TRANSITIONS_FORCEDISABLED,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateRoundRectRgn, GetWindowRgnBox, SetWindowRgn,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IDispatch, IServiceProvider,
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, DISPATCH_PROPERTYGET, DISPPARAMS,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::Variant::{VARIANT, VT_I4, VT_I8};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationSelectionItemPattern, TreeScope_Descendants,
    UIA_ControlTypePropertyId, UIA_ListItemControlTypeId, UIA_SelectionItemPatternId,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, IFolderView, IShellBrowser, IShellItemArray, IShellWindows, SetWindowSubclass,
    SID_STopLevelBrowser, ShellWindows, SIGDN_FILESYSPATH, SVGIO_SELECTION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetClassNameW, GetClientRect, GetCursorPos,
    GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, SendMessageW, SetWindowLongPtrW, GUITHREADINFO, GUI_INMENUMODE,
    GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE, GWL_EXSTYLE, WM_NCCALCSIZE, WM_NCPAINT,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

/// 独立预览窗口标题（也是按标题找回窗口句柄的唯一键）。
pub const PREVIEW_TITLE: &str = "DeskNeat · 文件预览";

/// 预览窗口的 HWND（0 表示预览未打开）。仅用于判断前台是否已经是预览窗口自身。
static PREVIEW_HWND: AtomicIsize = AtomicIsize::new(0);

/// 资源管理器窗口的 class：普通文件夹窗口与旧版「我的电脑」窗口。
pub fn is_explorer_class(class: &str) -> bool {
    class.eq_ignore_ascii_case("CabinetWClass") || class.eq_ignore_ascii_case("ExploreWClass")
}

/// 焦点落在这些控件上时，空格属于「输入」而不是「预览」，必须完全透传。
///
/// 资源管理器里常见的可输入/可选控件：地址栏与重命名框（Edit/RichEdit）、
/// 搜索框（Edit 或 SearchBox）、下拉框（ComboBox*）、导航树（SysTreeView32，
/// 空格用于展开/折叠）以及工具条（按钮/菜单项用空格触发）。
fn blocks_space(class: &str) -> bool {
    let lower = class.to_ascii_lowercase();
    lower.starts_with("edit")
        || lower.starts_with("richedit")
        || lower.starts_with("trichedit")
        || lower.starts_with("combobox")
        || lower.starts_with("searchbox")
        || lower.starts_with("scintilla")
        // Win11 把地址栏/搜索框/重命名框放进 XAML 岛：焦点句柄是 XAML 的输入宿主，
        // 而不是传统 Edit。实测焦点在此控件时空格必须透传（否则无法输入空格）。
        || lower == "inputsitewindowclass"
        || lower == "systreeview32"
        || lower.starts_with("toolbarwindow32")
        || lower == "#32768"
}

/// 前台是否为可接管的资源管理器窗口；是则返回该窗口句柄。
///
/// 只做窗口类名与焦点控件（`GetGUIThreadInfo`）判定，不触碰 COM，可在钩子线程调用。
/// 最小化 / 不可见 / 已被 DWM 隐形（其它虚拟桌面）的资源管理器不接管：
/// Win+D 后前台可能仍停留在最小化的资源管理器上，此时空格不属于它。
pub fn space_target() -> Option<HWND> {
    // SAFETY: 只读查询前台窗口与线程焦点信息。
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null()
            || !IsWindowVisible(fg).as_bool()
            || IsIconic(fg).as_bool()
            || window_is_cloaked(fg)
        {
            return None;
        }
        if !is_explorer_class(&window_class(fg)) {
            return None;
        }
        if !focus_allows_space(fg) {
            return None;
        }
        Some(fg)
    }
}

/// 前台窗口是否是资源管理器窗口（不要求可接管，用于区分 Esc 的归属）。
pub fn foreground_is_explorer() -> bool {
    // SAFETY: 只读查询前台窗口与类名。
    unsafe {
        let fg = GetForegroundWindow();
        !fg.0.is_null() && is_explorer_class(&window_class(fg))
    }
}

/// 窗口是否被 DWM 隐形（典型场景：位于其它虚拟桌面上的窗口仍可见/前台）。
fn window_is_cloaked(hwnd: HWND) -> bool {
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

fn menu_mode_active(flags: u32) -> bool {
    flags & (GUI_INMENUMODE.0 | GUI_POPUPMENUMODE.0 | GUI_SYSTEMMENUMODE.0) != 0
}

/// 焦点是否允许接管空格：菜单打开、或焦点在输入/可选控件上时不允许。
fn focus_allows_space(hwnd: HWND) -> bool {
    let Some(info) = gui_thread_info(hwnd) else {
        // 拿不到焦点信息就无法确认「不在编辑框里」，此时宁可透传。
        return false;
    };
    if menu_mode_active(info.flags.0) {
        return false;
    }
    if info.hwndFocus.0.is_null() {
        return true;
    }
    !blocks_space(&window_class(info.hwndFocus))
}

/// 读取前台线程的 GUI 线程信息（焦点控件、菜单状态）。
fn gui_thread_info(hwnd: HWND) -> Option<GUITHREADINFO> {
    // SAFETY: hwnd 为有效窗口句柄；GUITHREADINFO 为栈上有效结构。
    unsafe {
        let tid = GetWindowThreadProcessId(hwnd, None);
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        GetGUIThreadInfo(tid, &mut info).ok().map(|()| info)
    }
}

/// 诊断用：前台窗口线程的焦点控件类名与句柄（读不到时给出 `<none>`）。
///
/// 资源管理器在 Win11 里把地址栏放进 XAML 岛，`hwndFocus` 未必是传统 `Edit`，
/// 因此把原始类名写进判定日志，便于定位「空格被错误吞掉」的现场。
pub fn focus_diag() -> String {
    // SAFETY: 只读查询前台窗口与焦点信息。
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return "focus_class=<no-fg> focus_hwnd=0".to_string();
    }
    match gui_thread_info(fg) {
        Some(info) if !info.hwndFocus.0.is_null() => format!(
            "focus_class={} focus_hwnd={:#x} menu={}",
            window_class(info.hwndFocus),
            info.hwndFocus.0 as isize,
            menu_mode_active(info.flags.0)
        ),
        Some(info) => format!(
            "focus_class=<none> focus_hwnd=0 menu={}",
            menu_mode_active(info.flags.0)
        ),
        None => "focus_class=<unknown> focus_hwnd=0".to_string(),
    }
}

/// 预览窗口自身是否处于前台（点击过面板、且没能保持「不激活」时）。
///
/// 窗口带 `WS_EX_NOACTIVATE` 时前台始终是资源管理器，这里返回 false；
/// 作为兜底，一旦窗口真的拿到焦点，空格 / Esc 仍然能关闭预览。
pub fn preview_window_focused() -> bool {
    let raw = PREVIEW_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return false;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    // SAFETY: 只读查询窗口状态与前台窗口。
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        GetForegroundWindow() == hwnd
    }
}

/// 独立预览窗口当前是否存在（不要求前台）。
///
/// 独立预览窗口是置顶的，用户切到别的应用后仍可能悬在屏幕上；Esc 应能关掉它。
/// 若窗口已被 DWM 隐形（切到了其它虚拟桌面），则不算眼前可见，不抢 Esc。
pub fn preview_window_exists() -> bool {
    let raw = PREVIEW_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return false;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    // SAFETY: 只读查询窗口状态。
    unsafe {
        IsWindow(Some(hwnd)).as_bool()
            && IsWindowVisible(hwnd).as_bool()
            && !window_is_cloaked(hwnd)
    }
}

/// 登记独立预览窗口句柄（打开后由 UI 线程按标题找到并写入，关闭时清空）。
pub fn set_preview_window(hwnd: Option<isize>) {
    PREVIEW_HWND.store(hwnd.unwrap_or(0), Ordering::Relaxed);
}

/// 按标题查找本进程创建的独立预览窗口。
pub fn find_preview_window() -> Option<HWND> {
    // SAFETY: 只读查找窗口。
    unsafe { FindWindowW(None, &HSTRING::from(PREVIEW_TITLE)).ok() }
}

/// 让预览窗口「可点击但不抢焦点、不进入 Alt+Tab」。
///
/// eframe 的视口没有直接暴露 `WS_EX_NOACTIVATE`，创建后补一次扩展样式；
/// 这样用户点面板里的按钮时资源管理器不会失去焦点，钩子仍能按资源管理器判定空格。
pub fn make_window_passive(hwnd: HWND) {
    // SAFETY: 只读写该窗口的扩展样式。
    unsafe {
        let ex = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let want = ex | WS_EX_NOACTIVATE.0 as isize | WS_EX_TOOLWINDOW.0 as isize;
        if want != ex && SetWindowLongPtrW(hwnd, GWL_EXSTYLE, want) == 0 {
            log::warn!("预览窗口设置 WS_EX_NOACTIVATE 失败");
        }
    }
}

/// 去掉系统窗口自带的边框/投影/圆角，只保留 egui 画的一层描边。
///
/// 同时给窗口设置与 `POPUP_RADIUS` 一致的圆角区域，并裁掉顶部 1px：
/// Win11 会在无边框窗口顶端描一条系统色细线，`DWMWA_BORDER_COLOR` 在本机
/// 并不总能去掉它，直接在窗口区域里把这一行剪掉最可靠（与贴图窗口同一做法）。
/// 函数可重复调用：区域已正确时不会重复 `SetWindowRgn`，避免整窗重绘抖动。
pub fn apply_preview_window_style(hwnd: HWND, radius_px: i32) {
    // SAFETY: 只读写本窗口的 DWM 属性/区域，句柄由本进程创建。
    unsafe {
        ensure_nc_subclass(hwnd);
        let none = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &none as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let pref = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        // 禁止 DWM 绘制非客户区（标题栏/系统边框）；winit 每帧重设视口属性时
        // 可能短暂恢复系统框，仅靠颜色设置挡不住那一帧。
        let ncrp = DWMNCRP_DISABLED;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_NCRENDERING_POLICY,
            &ncrp as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let transitions: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            &transitions as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        clip_top_border_rounded(hwnd, radius_px);
    }
}

/// 给预览窗口安装非客户区子类化，吞掉 `WM_NCPAINT` / `WM_NCCALCSIZE`，
/// 阻止 `DefWindowProc` 在 DWM 重算窗口框时把系统标题栏/边框画进窗口表面。
///
/// `WM_NCACTIVATE` 必须放行：winit 依赖它更新窗口激活状态。
unsafe fn ensure_nc_subclass(hwnd: HWND) {
    use std::sync::Mutex;

    static INSTALLED: Mutex<Vec<isize>> = Mutex::new(Vec::new());

    unsafe extern "system" fn nc_proc(
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        match msg {
            WM_NCPAINT => return LRESULT(0),
            WM_NCCALCSIZE if wp.0 != 0 => return LRESULT(0),
            _ => {}
        }
        // SAFETY: 未拦截的消息交回 winit 的子类链。
        unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
    }

    let mut installed = INSTALLED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // SAFETY: IsWindow 只读查询句柄是否仍有效。
    installed.retain(|&h| unsafe { IsWindow(Some(HWND(h as *mut core::ffi::c_void))).as_bool() });
    let key = hwnd.0 as isize;
    if installed.contains(&key) {
        return;
    }
    // SAFETY: 跨线程子类化会失败，先确认调用线程就是窗口线程。
    if unsafe { GetWindowThreadProcessId(hwnd, None) } != unsafe { GetCurrentThreadId() } {
        return;
    }
    // SAFETY: hwnd 为本进程窗口；子类化只拦截 NC 消息，不改位置/尺寸/层级/焦点。
    if unsafe { SetWindowSubclass(hwnd, Some(nc_proc), 0xD0C3, 0) }.as_bool() {
        installed.push(key);
    }
}

/// 用圆角区域裁掉窗口顶部 1px 系统细线，同时保留四角圆角。
fn clip_top_border_rounded(hwnd: HWND, radius_px: i32) {
    let mut rc = windows::Win32::Foundation::RECT::default();
    // SAFETY: rc 为栈上有效结构。
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
        return;
    }
    let (w, h) = (rc.right, rc.bottom);
    if w <= 0 || h <= 2 {
        return;
    }
    // 区域已是从 y=1 开始的整块客户区就不再重设（GetWindowRgnBox 无区域时返回 0/1）。
    let mut have = windows::Win32::Foundation::RECT::default();
    // SAFETY: have 为栈上有效结构。
    if unsafe { GetWindowRgnBox(hwnd, &mut have) }.0 > 0
        && have.left == 0
        && have.top == 1
        && have.right == w
        && have.bottom == h
    {
        return;
    }
    let r = radius_px.max(2);
    // SAFETY: 纯创建调用；成功后区域所有权移交系统，不再手动删除。
    let rgn = unsafe { CreateRoundRectRgn(0, 1, w, h, r * 2, r * 2) };
    if rgn.is_invalid() {
        return;
    }
    // SAFETY: rgn 所有权转移给窗口；失败时系统不会接管。
    let _ = unsafe { SetWindowRgn(hwnd, Some(rgn), true) };
}

/// 当前光标屏幕物理坐标（取不到时返回 `None`）。
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    // SAFETY: p 为栈上有效结构，只读查询光标位置。
    unsafe { GetCursorPos(&mut p) }.ok().map(|_| (p.x, p.y))
}

/// 计算预览面板的屏幕物理矩形：优先放在光标右侧，越界时翻到左侧，并夹在工作区内。
///
/// `work` 为显示器工作区 `(x, y, w, h)`，`scale` 为该屏 DPI 缩放。
pub fn panel_rect(
    work: (i32, i32, i32, i32),
    cursor: (i32, i32),
    scale: f32,
) -> (i32, i32, i32, i32) {
    let (wx, wy, ww, wh) = work;
    let s = scale.max(1.0);
    let margin = 8.0 * s;
    let gap = 12.0 * s;
    let w = (560.0 * s)
        .min(ww as f32 - margin * 2.0)
        .max(220.0_f32.min(ww as f32 * 0.9));
    let h = (640.0 * s)
        .min(wh as f32 - margin * 2.0)
        .max(140.0_f32.min(wh as f32 * 0.9));
    let mut x = cursor.0 as f32 + gap;
    if x + w > (wx + ww) as f32 - margin {
        x = cursor.0 as f32 - gap - w;
    }
    let x = x.max(wx as f32 + margin).min((wx + ww) as f32 - margin - w);
    let y = (cursor.1 as f32 - 40.0 * s)
        .max(wy as f32 + margin)
        .min((wy + wh) as f32 - margin - h);
    (
        x.round() as i32,
        y.round() as i32,
        w.round() as i32,
        h.round() as i32,
    )
}

/// 预览窗口的自适应尺寸范围（逻辑点）：内容更小时取 MIN，更大时取 MAX。
pub const PREVIEW_MIN_W: f32 = 320.0;
pub const PREVIEW_MIN_H: f32 = 240.0;
pub const PREVIEW_MAX_W: f32 = 760.0;
pub const PREVIEW_MAX_H: f32 = 880.0;

/// 把「内容期望尺寸」（逻辑点）夹进 min/max，并保证不超出工作区可用空间。
pub fn fit_preview_size(desired: (f32, f32), work: (i32, i32, i32, i32), scale: f32) -> (f32, f32) {
    let s = scale.max(1.0);
    // 工作区两侧各留 8pt 边距（与 `panel_rect` 一致）。
    let limit_w = (work.2 as f32 / s - 16.0).max(160.0);
    let limit_h = (work.3 as f32 / s - 16.0).max(120.0);
    let w = desired.0.clamp(PREVIEW_MIN_W, PREVIEW_MAX_W).min(limit_w);
    let h = desired.1.clamp(PREVIEW_MIN_H, PREVIEW_MAX_H).min(limit_h);
    (w.round().max(1.0), h.round().max(1.0))
}

/// 保持左上角、换成新尺寸后的屏幕物理矩形；超出工作区时整体夹回。
pub fn resize_panel_rect(
    pos: (i32, i32),
    size: (f32, f32),
    work: (i32, i32, i32, i32),
    scale: f32,
) -> (i32, i32, i32, i32) {
    let s = scale.max(1.0);
    let margin = (8.0 * s).round() as i32;
    let (wx, wy, ww, wh) = work;
    let w = (size.0 * s).round() as i32;
    let h = (size.1 * s).round() as i32;
    let min_x = wx + margin;
    let min_y = wy + margin;
    let max_x = (wx + ww - margin - w).max(min_x);
    let max_y = (wy + wh - margin - h).max(min_y);
    (pos.0.clamp(min_x, max_x), pos.1.clamp(min_y, max_y), w, h)
}

/// 读取资源管理器窗口当前唯一选中项的路径。
///
/// 返回 `Ok(None)` 表示没有选中项或多选（不预览）；`Err` 表示 COM 查询失败。
/// 纯净的单元测试无法覆盖（依赖真实 Shell 窗口），因此判定逻辑全部下沉到上面的
/// 纯函数里，这里只负责 COM 搬运。
pub fn selected_single_path(hwnd: HWND) -> Result<Option<PathBuf>, String> {
    let _com = ComInit::new()?;
    // SAFETY: 所有 COM 对象只在本线程内使用，生命周期不超出本函数。
    unsafe {
        let sw: IShellWindows =
            CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).map_err(|e| format!("{e}"))?;
        let count = sw.Count().map_err(|e| format!("Count: {e}"))?;
        let target = hwnd.0 as isize as i32;
        log::info!("[preview] ShellWindows 项数={count}，目标 hwnd={target:#x}");
        for i in 0..count {
            let idx = VARIANT::from(i);
            let Ok(disp) = sw.Item(&idx) else {
                log::info!("[preview] ShellWindows[{i}]：取窗口项失败");
                continue;
            };
            let Some(value) = dispatch_prop(&disp, "HWND") else {
                log::info!("[preview] ShellWindows[{i}]：读取 HWND 失败");
                continue;
            };
            // 实测 Win11 的 `HWND` 属性返回 VT_I8（不只是文档里的 long/VT_I4）。
            let window = match value.vt() {
                VT_I4 => value.Anonymous.Anonymous.Anonymous.lVal as i64,
                VT_I8 => value.Anonymous.Anonymous.Anonymous.llVal,
                other => {
                    log::info!("[preview] ShellWindows[{i}]：HWND 类型异常 vt={}", other.0);
                    continue;
                }
            };
            if window != i64::from(target) {
                continue;
            }

            // Win11 多标签会共享顶层 HWND。不能遍历各标签的 Document 后返回
            // 任意一个单选结果；先问顶层 IShellBrowser 当前活动的 IShellView，
            // 再从这个活动视图读取选区，后台标签永远不会被误当成预览目标。
            let sp: IServiceProvider = disp
                .cast()
                .map_err(|e| format!("ShellWindows[{i}] IServiceProvider: {e}"))?;
            let browser: IShellBrowser = sp
                .QueryService(&SID_STopLevelBrowser)
                .map_err(|e| format!("ShellWindows[{i}] QueryService: {e}"))?;
            let view = browser
                .QueryActiveShellView()
                .map_err(|e| format!("ShellWindows[{i}] QueryActiveShellView: {e}"))?;
            let folder_view: IFolderView = view
                .cast()
                .map_err(|e| format!("ShellWindows[{i}] IFolderView: {e}"))?;
            let n = folder_view
                .ItemCount(SVGIO_SELECTION)
                .map_err(|e| format!("ShellWindows[{i}] ItemCount: {e}"))?;
            log::info!("[preview] ShellWindows[{i}] 活动标签选中 {n} 项");
            if n != 1 {
                return Ok(None);
            }
            let items: IShellItemArray = folder_view
                .Items(SVGIO_SELECTION)
                .map_err(|e| format!("ShellWindows[{i}] selected items: {e}"))?;
            if items.GetCount().map_err(|e| format!("GetCount: {e}"))? != 1 {
                return Ok(None);
            }
            let item = items.GetItemAt(0).map_err(|e| format!("GetItemAt: {e}"))?;
            let raw = item
                .GetDisplayName(SIGDN_FILESYSPATH)
                .map_err(|e| format!("GetDisplayName(FILESYSPATH): {e}"))?;
            let path = raw.to_string().map_err(|e| format!("路径 UTF-16: {e}"));
            CoTaskMemFree(Some(raw.0 as *const _));
            let path = path?;
            return Ok((!path.is_empty()).then(|| PathBuf::from(path)));
        }
        Ok(None)
    }
}

/// 选中项的屏幕物理矩形：优先 UI Automation（Win11 DirectUIHWND 也适用），
/// 经典 `SysListView32` 视图再用 `LVM_GETITEMRECT` 兜底。
///
/// 返回 `(x, y, w, h)`；详情/列表视图把整行收缩为左侧图标方块，
/// 图标视图直接取格子矩形，三种视图都能得到稳定的锚点。
pub fn selected_item_rect(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    if let Some(r) = uia_selected_rect(hwnd) {
        return Some(r);
    }
    lvm_selected_rect(hwnd)
}

fn uia_selected_rect(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    let _com = ComInit::new().ok()?;
    // SAFETY: COM 对象只在本线程短生命周期内使用。
    unsafe {
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL).ok()?;
        let root = automation.ElementFromHandle(hwnd).ok()?;
        let cond = automation
            .CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_ListItemControlTypeId.0),
            )
            .ok()?;
        let items = root.FindAll(TreeScope_Descendants, &cond).ok()?;
        let n = items.Length().ok()?;
        for i in 0..n {
            let Ok(el) = items.GetElement(i) else {
                continue;
            };
            let Ok(pat) = el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                UIA_SelectionItemPatternId,
            ) else {
                continue;
            };
            if !pat.CurrentIsSelected().ok()?.as_bool() {
                continue;
            }
            let r = el.CurrentBoundingRectangle().ok()?;
            let w = (r.right - r.left).max(1);
            let h = (r.bottom - r.top).max(1);
            let side = w.min(h).max(16);
            let top = r.top + (h - side) / 2;
            return Some((r.left, top, side, side));
        }
    }
    None
}

fn lvm_selected_rect(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    const LVM_GETNEXTITEM: u32 = 0x1000 + 12;
    const LVM_GETITEMRECT: u32 = 0x1000 + 14;
    const LVNI_SELECTED: usize = 0x0002;
    const LVIR_ICON: i32 = 1;
    // SAFETY: 只向资源管理器自己的子窗口发只读 LVM 消息。
    unsafe {
        let defview =
            FindWindowExW(Some(hwnd), None, windows::core::w!("SHELLDLL_DefView"), None).ok()?;
        let listview =
            FindWindowExW(Some(defview), None, windows::core::w!("SysListView32"), None).ok()?;
        let idx = SendMessageW(
            listview,
            LVM_GETNEXTITEM,
            Some(windows::Win32::Foundation::WPARAM(-1isize as usize)),
            Some(windows::Win32::Foundation::LPARAM(LVNI_SELECTED as isize)),
        )
        .0;
        if idx < 0 {
            return None;
        }
        let mut rect = windows::Win32::Foundation::RECT {
            left: LVIR_ICON,
            ..Default::default()
        };
        let ok = SendMessageW(
            listview,
            LVM_GETITEMRECT,
            Some(windows::Win32::Foundation::WPARAM(idx as usize)),
            Some(windows::Win32::Foundation::LPARAM(
                &mut rect as *mut _ as isize,
            )),
        )
        .0;
        if ok == 0 {
            return None;
        }
        let mut tl = POINT {
            x: rect.left,
            y: rect.top,
        };
        if !ClientToScreen(listview, &mut tl).as_bool() {
            return None;
        }
        let w = (rect.right - rect.left).max(1);
        let h = (rect.bottom - rect.top).max(1);
        Some((tl.x, tl.y, w, h))
    }
}

/// 在键盘钩子线程里判定「资源管理器当前是否有唯一选中文件」。
///
/// 每次新按下使用独立探测线程：慢 COM 调用即使超过钩子等待时间，也不会堵住
/// 后续按键或形成请求积压。超时后线程自然结束，回复通道由接收方主动断开。
/// 超时/线程不可用/查询失败都按 **不满足规则 2** 处理，由调用方透传空格。
pub fn explorer_space_selected(hwnd: HWND, timeout: std::time::Duration) -> bool {
    let (reply_tx, reply_rx) = mpsc::channel();
    let raw = hwnd.0 as isize;
    let spawned = std::thread::Builder::new()
        .name("explorer-preview-probe".into())
        .spawn(move || {
            let hwnd = HWND(raw as *mut core::ffi::c_void);
            // 只有「恰好一个可预览的文件」才算满足规则 2；多选/无选中/非文件系统项都不接管。
            let has = selected_single_path(hwnd).ok().flatten().is_some();
            let _ = reply_tx.send(has);
        });
    if let Err(e) = spawned {
        log::warn!("启动资源管理器选中项探测线程失败: {e}");
        return false;
    }
    matches!(reply_rx.recv_timeout(timeout), Ok(true))
}

/// 读取窗口类名（读不到返回空串）。
fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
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

/// 通过名字读取一个只读属性（`DISPATCH_PROPERTYGET`）。
///
/// SAFETY: 调用方必须保证 COM 已在本线程初始化。
unsafe fn dispatch_prop(disp: &IDispatch, name: &str) -> Option<VARIANT> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut dispid = 0i32;
    // SAFETY: wide 以 NUL 结尾且在本函数内保持有效。
    unsafe {
        disp.GetIDsOfNames(&GUID::zeroed(), &PCWSTR(wide.as_ptr()), 1, 0, &mut dispid)
            .ok()?;
        let params = DISPPARAMS::default();
        let mut result = VARIANT::default();
        disp.Invoke(
            dispid,
            &GUID::zeroed(),
            0,
            DISPATCH_PROPERTYGET,
            &params,
            Some(&mut result),
            None,
            None,
        )
        .ok()?;
        Some(result)
    }
}

/// 让查询线程拥有一个可用的 COM 单元；只在线程内首次初始化时负责反初始化。
struct ComInit(bool);

impl ComInit {
    fn new() -> Result<Self, String> {
        // SAFETY: 在调用线程初始化 COM（STA）。
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            return Ok(Self(true));
        }
        // RPC_E_CHANGED_MODE：线程已被别处以 MTA 初始化；COM 仍可用，只是不归我们释放。
        if hr.0 == 0x8001_0106u32 as i32 {
            return Ok(Self(false));
        }
        Err(format!("CoInitializeEx: 0x{:08x}", hr.0))
    }
}

impl Drop for ComInit {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: 与上面的 CoInitializeEx 成对调用。
            unsafe { CoUninitialize() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_classes() {
        assert!(is_explorer_class("CabinetWClass"));
        assert!(is_explorer_class("ExploreWClass"));
        assert!(is_explorer_class("cabinetwclass"));
        assert!(!is_explorer_class("Progman"));
        assert!(!is_explorer_class("#32770"));
        assert!(!is_explorer_class(""));
    }

    #[test]
    fn every_menu_mode_blocks_space() {
        assert!(menu_mode_active(GUI_INMENUMODE.0));
        assert!(menu_mode_active(GUI_POPUPMENUMODE.0));
        assert!(menu_mode_active(GUI_SYSTEMMENUMODE.0));
        assert!(menu_mode_active(
            GUI_INMENUMODE.0 | GUI_POPUPMENUMODE.0 | GUI_SYSTEMMENUMODE.0
        ));
        assert!(!menu_mode_active(0));
    }

    #[test]
    fn text_inputs_block_space() {
        for class in [
            "Edit",
            "RichEdit20W",
            "RICHEDIT50W",
            "ComboBox",
            "ComboBoxEx32",
            "SearchBox",
            "SysTreeView32",
            "ToolbarWindow32",
            "#32768",
        ] {
            assert!(blocks_space(class), "{class} 应该阻止接管");
        }
        for class in ["DirectUIHWND", "SysListView32", "SHELLDLL_DefView", ""] {
            assert!(!blocks_space(class), "{class} 不应阻止接管");
        }
    }

    #[test]
    fn panel_prefers_right_of_cursor() {
        let work = (0, 0, 1920, 1080);
        let (x, y, w, h) = panel_rect(work, (400, 400), 1.0);
        assert_eq!((w, h), (560, 640));
        assert_eq!(x, 412);
        assert_eq!(y, 360);
    }

    #[test]
    fn panel_flips_to_left_near_right_edge() {
        let work = (0, 0, 1920, 1080);
        let (x, _, w, _) = panel_rect(work, (1800, 400), 1.0);
        assert_eq!(w, 560);
        // 右侧放不下：翻到光标左侧。
        assert!(x + w <= 1800);
        assert!(x >= 0);
    }

    #[test]
    fn panel_is_clamped_inside_work_area() {
        let work = (100, 50, 800, 600);
        let (x, y, w, h) = panel_rect(work, (110, 60), 1.0);
        assert!(x >= 108);
        assert!(y >= 58);
        assert!(x + w <= 892);
        assert!(y + h <= 642);
    }

    #[test]
    fn panel_scales_with_dpi() {
        let work = (0, 0, 3840, 2160);
        let (_, _, w, h) = panel_rect(work, (100, 100), 2.0);
        assert_eq!((w, h), (1120, 1280));
    }

    #[test]
    fn fit_size_clamps_to_min_and_max() {
        let work = (0, 0, 1920, 1080);
        assert_eq!(fit_preview_size((120.0, 80.0), work, 1.0), (320.0, 240.0));
        assert_eq!(
            fit_preview_size((4000.0, 3000.0), work, 1.0),
            (760.0, 880.0)
        );
        // 区间内按内容原样返回（取整）。
        assert_eq!(fit_preview_size((512.4, 431.6), work, 1.0), (512.0, 432.0));
    }

    #[test]
    fn fit_size_never_exceeds_work_area() {
        let work = (0, 0, 640, 480);
        let (w, h) = fit_preview_size((760.0, 880.0), work, 1.0);
        assert_eq!((w, h), (624.0, 464.0));
    }

    #[test]
    fn resize_keeps_origin_and_clamps_inside_work() {
        let work = (0, 0, 1920, 1080);
        // 放大时保持左上角不动。
        assert_eq!(
            resize_panel_rect((100, 100), (500.0, 400.0), work, 1.0),
            (100, 100, 500, 400)
        );
        // 靠近右下角放大时被夹回工作区内。
        let (x, y, w, h) = resize_panel_rect((1500, 900), (760.0, 880.0), work, 1.0);
        assert_eq!((w, h), (760, 880));
        assert_eq!((x, y), (1152, 192));
    }

    #[test]
    fn resize_scales_with_dpi() {
        let work = (0, 0, 3840, 2160);
        let (x, y, w, h) = resize_panel_rect((2000, 300), (400.0, 300.0), work, 2.0);
        assert_eq!((x, y), (2000, 300));
        assert_eq!((w, h), (800, 600));
    }
}
