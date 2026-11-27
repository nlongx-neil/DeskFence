//! 把桌面条目作为系统拖放源交给 OLE，可直接拖进资源管理器。
//!
//! 实现要点：
//! - 先用 `IPersistIDList` 取每个条目的绝对 PIDL，再交给
//!   `SHCreateShellItemArrayFromIDLists` 生成条目数组，并从条目数组绑定
//!   `BHID_DataObject` 拿到**外壳自己的** IDataObject（内含 CF_HDROP/CFSTR_SHELLIDLIST）。
//!   实测 `SHCreateDataObject(None, ...)` 的这种形态会被资源管理器的放置目标拒绝
//!   （拖放结束返回 effect=0x0），而条目数组绑定的数据对象可正常被接受。
//! - 只实现 `IDropSource`，用于判定 Esc 取消 / 松开左键落下。
//! - `DoDragDrop` 自带模态消息循环，会阻塞调用线程直到拖放结束；调用方在 UI 线程
//!   直接调用即可，拖放期间界面不重绘（用户此时正对着资源管理器操作）。

use std::path::PathBuf;

use windows::core::{implement, Interface, BOOL, HRESULT};
use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, POINT,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, IDataObject, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE,
    DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, IPersistIDList, IShellItem2, IShellItemArray, SHCreateItemFromParsingName,
    SHCreateShellItemArrayFromIDLists,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowThreadProcessId, WindowFromPoint,
};

/// 当前鼠标光标的物理屏幕坐标。
///
/// 外部拖放（资源管理器 → 本程序）的落点位置不能从 egui 拿到，
/// 因此在落下的那一帧直接查询系统光标位置。
pub fn cursor_pos() -> Option<(i32, i32)> {
    // SAFETY: 只读取全局光标位置，不持有任何指针。
    unsafe {
        let mut p = POINT { x: 0, y: 0 };
        GetCursorPos(&mut p).ok()?;
        Some((p.x, p.y))
    }
}

/// 光标所在窗口所属进程；没有窗口时返回 `None`。
pub fn window_pid_at(x: i32, y: i32) -> Option<u32> {
    // SAFETY: 只查询窗口归属进程，不持有任何指针。
    unsafe {
        let hwnd = WindowFromPoint(POINT { x, y });
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        Some(pid)
    }
}

#[implement(IDropSource)]
struct FileDropSource;

impl IDropSource_Impl for FileDropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        if grfkeystate.contains(MK_LBUTTON) {
            HRESULT(0)
        } else {
            DRAGDROP_S_DROP
        }
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// 拖放结果是否包含「移动」（目标已把文件从原位置移走）。
pub fn is_move_effect(effect: DROPEFFECT) -> bool {
    effect.0 & DROPEFFECT_MOVE.0 != 0
}

/// 以系统拖放方式拖出这些文件/文件夹，返回目标最终选择的放置效果。
///
/// `DROPEFFECT_MOVE` 表示目标已把文件移走（桌面上会消失），调用方需要重新扫描。
/// 该函数会阻塞直到拖放结束，必须在 UI 线程上调用。
pub fn drag_out(paths: &[PathBuf]) -> anyhow::Result<DROPEFFECT> {
    if paths.is_empty() {
        return Ok(DROPEFFECT_NONE);
    }
    // SAFETY: 整个函数体只在本线程内使用 OLE；PIDL 由 Shell 分配，返回前统一释放。
    unsafe {
        let hr_init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let need_uninit = hr_init.is_ok();
        let result = drag_out_inner(paths);
        if need_uninit {
            CoUninitialize();
        }
        result
    }
}

unsafe fn drag_out_inner(paths: &[PathBuf]) -> anyhow::Result<DROPEFFECT> {
    // SAFETY: 调用方已初始化 OLE；PIDL 生命周期覆盖整个拖放过程，退出前释放。
    unsafe {
        let mut pidls: Vec<*const ITEMIDLIST> = Vec::new();
        for path in paths {
            let item: IShellItem2 =
                SHCreateItemFromParsingName(&windows::core::HSTRING::from(path.as_os_str()), None)?;
            // IShellItem 本身不导出 PIDL 获取接口，走外壳对象同时实现的 IPersistIDList。
            let persist: IPersistIDList = item.cast()?;
            pidls.push(persist.GetIDList()?);
        }

        let array: IShellItemArray = SHCreateShellItemArrayFromIDLists(&pidls)?;
        let data: IDataObject = array.BindToHandler(None, &BHID_DataObject)?;
        let source: IDropSource = FileDropSource.into();
        let mut effect = DROPEFFECT_NONE;
        let hr = DoDragDrop(
            &data,
            &source,
            DROPEFFECT_MOVE | DROPEFFECT_COPY,
            &mut effect,
        );

        for pidl in &pidls {
            CoTaskMemFree(Some(*pidl as *const core::ffi::c_void));
        }

        if hr.is_err() {
            anyhow::bail!("DoDragDrop 失败: {hr:?}");
        }
        Ok(effect)
    }
}
