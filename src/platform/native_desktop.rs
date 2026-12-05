//! 原生桌面图标列表（`SysListView32`）的跨进程读取/定位。
//!
//! 级别很低，但只做四件事：
//! - 读取项数、文本、屏幕矩形（跨进程消息需要把结构体写到 Explorer 进程）；
//! - 读取/设置项位置（`LVM_SETITEMPOSITION` 只传打包坐标，不需要远程内存）；
//! - 读取当前唯一的选中项索引。
//!
//! 所有调用都只发只读消息或设置图标位置，不碰文件内容。

use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, IServiceProvider, CLSCTX_ALL,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IFolderView, IShellBrowser, IShellWindows, SHParseDisplayName, SID_STopLevelBrowser,
    SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows, SVGIO_ALLVIEW,
};
use std::os::windows::ffi::OsStrExt;
use std::collections::HashMap;
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_OPERATION, PROCESS_VM_READ,
    PROCESS_VM_WRITE,
};
use windows::Win32::UI::Controls::{
    LVIF_TEXT, LVITEMW, LVNI_SELECTED, LVM_GETITEMCOUNT, LVM_GETITEMRECT, LVM_GETITEMTEXTW,
    LVM_GETNEXTITEM, LVM_SETITEMPOSITION,
};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, SendMessageW};

use crate::platform::PxRect;

/// 跨进程临时缓冲区大小：文本缓冲区 1024 字节 + 结构体区。
const REMOTE_BUF: usize = 4096;
const TEXT_CAP: usize = 260;

pub fn item_count(lv: HWND) -> usize {
    // SAFETY: 只读消息，无指针参数。
    let n = unsafe { SendMessageW(lv, LVM_GETITEMCOUNT, Some(WPARAM(0)), Some(LPARAM(0))) };
    n.0.max(0) as usize
}

/// 当前第一个选中项的索引；没有选中返回 `None`。
pub fn first_selected(lv: HWND) -> Option<usize> {
    // SAFETY: 只读消息；-1 表示从头查找。
    let r = unsafe {
        SendMessageW(
            lv,
            LVM_GETNEXTITEM,
            Some(WPARAM(usize::MAX)),
            Some(LPARAM(LVNI_SELECTED as isize)),
        )
    };
    (r.0 >= 0).then_some(r.0 as usize)
}

pub fn selected_count(lv: HWND) -> u32 {
    // SAFETY: 只读消息。
    let r = unsafe { SendMessageW(lv, 0x1032, Some(WPARAM(0)), Some(LPARAM(0))) }; // LVM_GETSELECTEDCOUNT
    r.0.max(0) as u32
}

/// 项文本（Explorer 显示名，可能已省略扩展名）。
pub fn item_text(lv: HWND, index: usize) -> Option<String> {
    let remote = Remote::open(lv)?;
    let text_remote = remote.base as *mut u16;
    let item_remote = unsafe { (remote.base as *mut u8).add(1024) } as *mut LVITEMW;
    let mut item = LVITEMW::default();
    item.mask = LVIF_TEXT;
    item.iItem = index as i32;
    item.pszText = PWSTR(text_remote);
    item.cchTextMax = TEXT_CAP as i32;
    remote.write(item_remote as *const _, &item)?;
    // SAFETY: item_remote 指向 Explorer 进程内的有效 LVITEMW。
    let n = unsafe {
        SendMessageW(
            lv,
            LVM_GETITEMTEXTW,
            Some(WPARAM(index)),
            Some(LPARAM(item_remote as isize)),
        )
    };
    if n.0 <= 0 {
        return None;
    }
    let mut buf = [0u16; TEXT_CAP + 1];
    remote.read_into(text_remote as *const u16, &mut buf[..n.0 as usize])?;
    Some(String::from_utf16_lossy(&buf[..n.0 as usize]))
}

/// 项的屏幕矩形（图标 + 标签，物理像素）。
pub fn item_rect(lv: HWND, index: usize) -> Option<PxRect> {
    let remote = Remote::open(lv)?;
    let rect_remote = remote.base as *mut RECT;
    // LVM_GETITEMRECT 要求 rc.left 预置 LVIR_BOUNDS(0)。
    let seed = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    remote.write(rect_remote as *const _, &seed)?;
    // SAFETY: rect_remote 指向 Explorer 进程内的 RECT。
    let ok = unsafe {
        SendMessageW(
            lv,
            LVM_GETITEMRECT,
            Some(WPARAM(index)),
            Some(LPARAM(rect_remote as isize)),
        )
    };
    if ok.0 == 0 {
        return None;
    }
    let mut rect = RECT::default();
    remote.read_into(rect_remote as *const RECT, std::slice::from_mut(&mut rect))?;
    let mut origin = POINT { x: 0, y: 0 };
    // SAFETY: lv 有效；只做客户区→屏幕换算。
    if !unsafe { ClientToScreen(lv, &mut origin) }.as_bool() {
        return None;
    }
    Some(PxRect {
        x: origin.x + rect.left,
        y: origin.y + rect.top,
        w: (rect.right - rect.left).max(1),
        h: (rect.bottom - rect.top).max(1),
    })
}

/// 批量读取所有项的屏幕矩形（共享一次远程内存分配，避免逐项 OpenProcess）。
pub fn item_rects(lv: HWND) -> Vec<Option<PxRect>> {
    let count = item_count(lv);
    if count == 0 {
        return Vec::new();
    }
    let Some(remote) = Remote::open(lv) else {
        return vec![None; count];
    };
    let mut origin = POINT { x: 0, y: 0 };
    // SAFETY: lv 有效；只做客户区→屏幕换算。
    if !unsafe { ClientToScreen(lv, &mut origin) }.as_bool() {
        return vec![None; count];
    }
    let rect_remote = remote.base as *mut RECT;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let seed = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let mut rect = RECT::default();
        let ok = remote.write(rect_remote as *const _, &seed).is_some()
            && {
                // SAFETY: rect_remote 指向 Explorer 进程内的 RECT。
                let r = unsafe {
                    SendMessageW(
                        lv,
                        LVM_GETITEMRECT,
                        Some(WPARAM(i)),
                        Some(LPARAM(rect_remote as isize)),
                    )
                };
                r.0 != 0
            }
            && remote
                .read_into(rect_remote as *const RECT, std::slice::from_mut(&mut rect))
                .is_some();
        out.push(ok.then(|| PxRect {
            x: origin.x + rect.left,
            y: origin.y + rect.top,
            w: (rect.right - rect.left).max(1),
            h: (rect.bottom - rect.top).max(1),
        }));
    }
    out
}

/// 取真实桌面 `IFolderView`（支持虚拟列表视图的定位接口）。
fn desktop_folder_view() -> Option<IFolderView> {
    // SAFETY: 全部为同线程 COM 调用，返回对象在本函数作用域内使用。
    unsafe {
        let sw: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
        let loc = VARIANT::default();
        let mut hwnd = 0i32;
        let disp = sw
            .FindWindowSW(&loc, &loc, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)
            .ok()?;
        let sp: IServiceProvider = disp.cast().ok()?;
        let browser: IShellBrowser = sp.QueryService(&SID_STopLevelBrowser).ok()?;
        let view = browser.QueryActiveShellView().ok()?;
        view.cast().ok()
    }
}

/// 读取桌面图标的位置（`IFolderView` 客户区坐标），系统项也包含在内。
///
/// 桌面列表视图是 `LVS_OWNERDATA` 虚拟列表，`LVM_SETITEMPOSITION` 不生效；
/// 定位/读取位置必须走 Shell 视图接口。
pub fn view_positions() -> Option<Vec<(String, i32, i32)>> {
    let lv = crate::platform::desktop::desktop_icon_listview()?;
    let fv = desktop_folder_view()?;
    // SAFETY: 视图对象有效；PIDL 由 Item 分配，读取后立即释放。
    unsafe {
        let count = fv.ItemCount(SVGIO_ALLVIEW).ok()?.max(0);
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let Ok(pidl) = fv.Item(i) else {
                continue;
            };
            let pos = fv.GetItemPosition(pidl).ok();
            let text = item_text(lv, i as usize);
            CoTaskMemFree(Some(pidl as *const _));
            if let (Some(text), Some(pos)) = (text, pos) {
                out.push((text, pos.x, pos.y));
            }
        }
        Some(out)
    }
}

/// 按显示文本匹配并把图标放到指定客户区坐标；返回 (成功, 失败)。
pub fn apply_view_positions(targets: &[(String, i32, i32)]) -> (usize, usize) {
    let Some(lv) = crate::platform::desktop::desktop_icon_listview() else {
        return (0, targets.len());
    };
    let Some(fv) = desktop_folder_view() else {
        return (0, targets.len());
    };
    // SAFETY: 视图对象有效；每个 PIDL 使用后立即释放。
    unsafe {
        let Ok(count) = fv.ItemCount(SVGIO_ALLVIEW) else {
            return (0, targets.len());
        };
        let mut map: HashMap<String, Vec<*const windows::Win32::UI::Shell::Common::ITEMIDLIST>> =
            HashMap::new();
        for i in 0..count.max(0) {
            let Ok(pidl) = fv.Item(i) else {
                continue;
            };
            if let Some(text) = item_text(lv, i as usize) {
                map.entry(text.to_lowercase()).or_default().push(pidl);
            } else {
                CoTaskMemFree(Some(pidl as *const _));
            }
        }
        let mut ok = 0usize;
        let mut fail = 0usize;
        for (text, x, y) in targets {
            let key = text.to_lowercase();
            let Some(list) = map.get_mut(&key) else {
                fail += 1;
                continue;
            };
            if list.is_empty() {
                fail += 1;
                continue;
            }
            let pidl = list.remove(0);
            let pt = POINT { x: *x, y: *y };
            let arr = [pidl];
            // SVGIO_POSITION = 0x2：只定位，不改变选择。
            let r = fv.SelectAndPositionItems(1, arr.as_ptr(), Some(&pt), 0x2);
            if r.is_ok() {
                ok += 1;
            } else {
                fail += 1;
            }
            CoTaskMemFree(Some(pidl as *const _));
        }
        for (_, list) in map {
            for pidl in list {
                CoTaskMemFree(Some(pidl as *const _));
            }
        }
        (ok, fail)
    }
}

/// 按「路径 + 已知坐标」直接定位：不等待 Explorer 全量枚举，也不回读 view_positions。
///
/// 有真实路径的项用 `SHParseDisplayName` 解析 PIDL 后直接 `SelectAndPositionItems`；
/// 系统项（此电脑/回收站）没有路径，才退回按显示名枚举匹配（通常只有 2 项）。
///
/// 文件还没搬回桌面时路径解析会失败，调用方应短间隔重试；文件一出现即可落位，
/// 不必等列表视图把 70 项全部枚举完。
pub fn apply_view_positions_direct(items: &[(Option<String>, String, i32, i32)]) -> (usize, usize) {
    let Some(lv) = crate::platform::desktop::desktop_icon_listview() else {
        return (0, items.len());
    };
    let Some(fv) = desktop_folder_view() else {
        return (0, items.len());
    };
    let mut map: Option<HashMap<String, Vec<*const ITEMIDLIST>>> = None;
    let mut ok = 0usize;
    let mut fail = 0usize;
    // SAFETY: 视图/PIDL 均在同线程使用，PIDL 用完立即释放。
    unsafe {
        let placed_by_path = |path: &str, pt: &POINT| -> bool {
            let wide: Vec<u16> = std::ffi::OsStr::new(path)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            if SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None).is_err() {
                return false;
            }
            let arr = [pidl as *const ITEMIDLIST];
            let placed = fv
                .SelectAndPositionItems(1, arr.as_ptr(), Some(pt), 0x2)
                .is_ok();
            CoTaskMemFree(Some(pidl as *const _));
            placed
        };
        for (path, text, x, y) in items {
            let pt = POINT { x: *x, y: *y };
            if let Some(path) = path {
                if placed_by_path(path, &pt) {
                    ok += 1;
                } else {
                    fail += 1;
                }
                continue;
            }
            // 系统项没有路径：按显示名在视图里找（视图项很少，开销可忽略）。
            let m = map.get_or_insert_with(|| build_text_map(lv, &fv));
            let key = text.to_lowercase();
            let Some(list) = m.get_mut(&key) else {
                fail += 1;
                continue;
            };
            if list.is_empty() {
                fail += 1;
                continue;
            }
            let pidl = list.remove(0);
            let arr = [pidl];
            if fv
                .SelectAndPositionItems(1, arr.as_ptr(), Some(&pt), 0x2)
                .is_ok()
            {
                ok += 1;
            } else {
                fail += 1;
            }
            CoTaskMemFree(Some(pidl as *const _));
        }
        if let Some(m) = map {
            for (_, list) in m {
                for pidl in list {
                    CoTaskMemFree(Some(pidl as *const _));
                }
            }
        }
    }
    (ok, fail)
}

fn build_text_map(lv: HWND, fv: &IFolderView) -> HashMap<String, Vec<*const ITEMIDLIST>> {
    let mut map: HashMap<String, Vec<*const ITEMIDLIST>> = HashMap::new();
    // SAFETY: 枚举视图项，PIDL 交给调用方释放。
    unsafe {
        let count = fv.ItemCount(SVGIO_ALLVIEW).unwrap_or(0).max(0);
        for i in 0..count {
            let Ok(pidl) = fv.Item(i) else {
                continue;
            };
            if let Some(text) = item_text(lv, i as usize) {
                map.entry(text.to_lowercase()).or_default().push(pidl);
            } else {
                CoTaskMemFree(Some(pidl as *const _));
            }
        }
    }
    map
}

/// 把项移动到列表视图客户区坐标 `(x, y)`（图标左上角）。
pub fn set_item_position(lv: HWND, index: usize, x: i32, y: i32) -> bool {
    let packed = ((y & 0xFFFF) << 16) | (x & 0xFFFF);
    // SAFETY: 只写图标位置，不涉及指针。
    let r = unsafe {
        SendMessageW(
            lv,
            LVM_SETITEMPOSITION,
            Some(WPARAM(index)),
            Some(LPARAM(packed as isize)),
        )
    };
    r.0 != 0
}

/// 列表视图客户区原点对应的屏幕坐标。
pub fn client_origin(lv: HWND) -> Option<(i32, i32)> {
    let mut p = POINT { x: 0, y: 0 };
    // SAFETY: lv 有效。
    unsafe { ClientToScreen(lv, &mut p) }
        .as_bool()
        .then_some((p.x, p.y))
}

struct Remote {
    process: HANDLE,
    base: *mut core::ffi::c_void,
}

impl Remote {
    fn open(lv: HWND) -> Option<Self> {
        let mut pid = 0u32;
        // SAFETY: lv 为有效窗口句柄。
        unsafe { GetWindowThreadProcessId(lv, Some(&mut pid)) };
        if pid == 0 {
            return None;
        }
        // SAFETY: 只申请读写/操作内存的权限，操作为同用户普通进程。
        let process = unsafe {
            OpenProcess(
                PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_VM_WRITE | PROCESS_QUERY_INFORMATION,
                false,
                pid,
            )
        }
        .ok()?;
        // SAFETY: 在目标进程分配一块临时缓冲区。
        let base = unsafe {
            VirtualAllocEx(
                process,
                None,
                REMOTE_BUF,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        if base.is_null() {
            let _ = unsafe { CloseHandle(process) };
            return None;
        }
        Some(Self { process, base })
    }

    fn write<T>(&self, dst: *const T, value: &T) -> Option<()> {
        // SAFETY: dst 位于目标进程缓冲区，大小由调用方保证。
        let mut written = 0usize;
        unsafe {
            WriteProcessMemory(
                self.process,
                dst as *const _,
                value as *const T as *const _,
                std::mem::size_of::<T>(),
                Some(&mut written),
            )
        }
        .ok()
        .filter(|_| written == std::mem::size_of::<T>())?;
        Some(())
    }

    fn read_into<T>(&self, src: *const T, out: &mut [T]) -> Option<()> {
        if out.is_empty() {
            return Some(());
        }
        let bytes = out.len() * std::mem::size_of::<T>();
        let mut read = 0usize;
        unsafe {
            ReadProcessMemory(
                self.process,
                src as *const _,
                out.as_mut_ptr() as *mut _,
                bytes,
                Some(&mut read),
            )
        }
        .ok()
        .filter(|_| read == bytes)?;
        Some(())
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        // SAFETY: base 由 VirtualAllocEx 分配，process 仍有效。
        unsafe {
            let _ = VirtualFreeEx(self.process, self.base, 0, MEM_RELEASE);
            let _ = CloseHandle(self.process);
        }
    }
}
