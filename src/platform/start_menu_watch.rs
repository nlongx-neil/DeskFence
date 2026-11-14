//! 开始菜单 Programs 目录的变更监听（ReadDirectoryChangesW，递归 + 重叠 I/O）。
//!
//! 两个根：`%ProgramData%` 与 `%APPDATA%` 下的 `Microsoft\Windows\Start Menu\Programs`。
//! 关注 `.lnk` / `.url` 的新增、删除、改名、写入，以及目录本身的变化；合并 800ms
//! 内的连续事件（安装程序批量写快捷方式时只重扫一次），再通知 UI 线程重扫。
//!
//! 线程退出：`StartMenuWatcher` 持有停止事件，`Drop` 里置位并 join，不残留线程。
//! 任何一步失败都只记日志并返回（`spawn` 返回 `None`），启动台仍可按 5 分钟/打开时
//! 的手动刷新节奏工作。

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED,
    FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::events::{BgEvent, EventSink};

/// 防抖窗口：最后一个相关变更之后静默这么久才重扫。
pub const DEBOUNCE: Duration = Duration::from_millis(800);
/// 读取缓冲区（可能压着多条 FILE_NOTIFY_INFORMATION）。
const BUFFER_BYTES: usize = 64 * 1024;
/// 没有待处理变更时的最长等待（用于周期性检查停止事件）。
const IDLE_WAIT_MS: u32 = 1000;

/// 监听句柄：Drop 时停止线程并 join。
pub struct StartMenuWatcher {
    stop: usize,
    join: Option<JoinHandle<()>>,
}

impl StartMenuWatcher {
    pub fn shutdown(&mut self) {
        if let Some(join) = self.join.take() {
            // SAFETY: stop 是本进程创建的事件句柄，线程退出前一直有效。
            unsafe {
                let _ = SetEvent(HANDLE(self.stop as *mut core::ffi::c_void));
            }
            if join.join().is_err() {
                log::warn!("开始菜单监听线程异常退出");
            }
        }
    }
}

impl Drop for StartMenuWatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 启动监听；两个根都打不开时返回 `None`（退化为手动刷新）。
pub fn spawn(sink: EventSink) -> Option<StartMenuWatcher> {
    let roots = crate::ui::launcher::app_roots();
    if roots.is_empty() {
        log::warn!("开始菜单监听：未找到 Programs 目录，退化为手动刷新");
        return None;
    }
    // SAFETY: 创建手动重置、未置位的匿名事件；失败时直接退化。
    let stop = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.ok()?;
    let stop_val = stop.0 as usize;
    let root_count = roots.len();
    let spawned = std::thread::Builder::new()
        .name("start-menu-watch".into())
        .spawn(move || {
            run(&roots, sink, HANDLE(stop_val as *mut core::ffi::c_void));
            // SAFETY: 线程结束前关闭自己创建的停止事件。
            unsafe {
                let _ = CloseHandle(HANDLE(stop_val as *mut core::ffi::c_void));
            }
        });
    match spawned {
        Ok(join) => {
            log::info!(
                "开始菜单监听已启动：{} 个目录，防抖 {}ms",
                root_count,
                DEBOUNCE.as_millis()
            );
            Some(StartMenuWatcher {
                stop: stop_val,
                join: Some(join),
            })
        }
        Err(e) => {
            log::warn!("开始菜单监听线程启动失败（{e}），退化为手动刷新");
            // SAFETY: 句柄未被其它线程接管。
            unsafe {
                let _ = CloseHandle(stop);
            }
            None
        }
    }
}

struct DirWatch {
    root: PathBuf,
    handle: HANDLE,
    event: HANDLE,
    buffer: Vec<u32>,
    overlapped: OVERLAPPED,
}

impl DirWatch {
    fn open(root: &Path) -> Result<Self, windows::core::Error> {
        let wide: Vec<u16> = root
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: 路径缓冲区在调用期间有效；只读目录句柄 + 重叠 I/O。
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
        }?;
        // SAFETY: 每个目录一个自动重置事件（等待后由系统复位），配合重叠 I/O 循环复用。
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }?;
        let overlapped = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        Ok(Self {
            root: root.to_path_buf(),
            handle,
            event,
            buffer: vec![0u32; BUFFER_BYTES / 4],
            overlapped,
        })
    }

    fn issue(&mut self) -> Result<(), windows::core::Error> {
        // SAFETY: 缓冲区与 OVERLAPPED 在本对象存活期间有效；重叠模式下不取字节数。
        unsafe {
            ReadDirectoryChangesW(
                self.handle,
                self.buffer.as_mut_ptr().cast(),
                BUFFER_BYTES as u32,
                true,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_DIR_NAME
                    | FILE_NOTIFY_CHANGE_LAST_WRITE
                    | FILE_NOTIFY_CHANGE_SIZE,
                None,
                Some(&mut self.overlapped),
                None,
            )
        }
    }

    /// 读回本次通知，返回是否存在相关变更（`.lnk`/`.url` 或目录项）。
    fn drain(&mut self) -> bool {
        let mut bytes = 0u32;
        // SAFETY: 事件已置位，读取完成状态并解析缓冲区。
        let completed =
            unsafe { GetOverlappedResult(self.handle, &self.overlapped, &mut bytes, false) };
        if completed.is_err() {
            return false;
        }
        // bytes == 0 表示内核缓冲区溢出/被截断：无法逐条解析，按「有变更」处理。
        if bytes == 0 {
            return true;
        }
        parse_notifications(&self.root, &self.buffer, bytes)
    }
}

impl Drop for DirWatch {
    fn drop(&mut self) {
        // SAFETY: 关闭前取消未完成的读，避免内核继续写已释放的缓冲区。
        unsafe {
            let _ = CancelIoEx(self.handle, Some(&self.overlapped));
            let _ = CloseHandle(self.event);
            let _ = CloseHandle(self.handle);
        }
    }
}

fn parse_notifications(root: &Path, buffer: &[u32], bytes: u32) -> bool {
    let raw = buffer.as_ptr().cast::<u8>();
    let total = (bytes as usize).min(buffer.len() * 4);
    let mut offset = 0usize;
    let mut relevant = false;
    while offset + std::mem::size_of::<FILE_NOTIFY_INFORMATION>() <= total {
        // SAFETY: 缓冲区按 FILE_NOTIFY_INFORMATION 链式布局；offset 由 NextEntryOffset 推进。
        let info = unsafe { &*(raw.add(offset).cast::<FILE_NOTIFY_INFORMATION>()) };
        let chars = info.FileNameLength as usize / 2;
        // SAFETY: FileName 是变长尾部，长度由 FileNameLength 给出，且已被 total 约束。
        let name = unsafe { std::slice::from_raw_parts(info.FileName.as_ptr(), chars) };
        let name = String::from_utf16_lossy(name);
        if is_relevant(info.Action.0, &name, root) {
            relevant = true;
        }
        if info.NextEntryOffset == 0 {
            break;
        }
        offset += info.NextEntryOffset as usize;
    }
    relevant
}

/// 是否值得触发一次重扫。
fn is_relevant(action: u32, name: &str, root: &Path) -> bool {
    let changed = action == FILE_ACTION_ADDED.0
        || action == FILE_ACTION_REMOVED.0
        || action == FILE_ACTION_RENAMED_OLD_NAME.0
        || action == FILE_ACTION_RENAMED_NEW_NAME.0
        || action == FILE_ACTION_MODIFIED.0;
    if !changed {
        return false;
    }
    let is_link = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk") || e.eq_ignore_ascii_case("url"));
    if is_link {
        return true;
    }
    // 目录本身的变化：新增/改名后是目录，删除后已不存在；按「没有扩展名」兜底。
    if root.join(name).is_dir() {
        return true;
    }
    !name.contains('.')
}

fn run(roots: &[PathBuf], sink: EventSink, stop: HANDLE) {
    let mut watches = Vec::new();
    for root in roots {
        match DirWatch::open(root) {
            Ok(mut watch) => match watch.issue() {
                Ok(()) => watches.push(watch),
                Err(e) => log::warn!("开始菜单监听：{} 发起读取失败（{e}）", root.display()),
            },
            Err(e) => log::warn!("开始菜单监听：无法打开 {}（{e}）", root.display()),
        }
    }
    if watches.is_empty() {
        log::warn!("开始菜单监听：没有可用目录，退化为手动刷新");
        return;
    }

    let mut deadline: Option<Instant> = None;
    loop {
        let wait_ms = deadline.map_or(IDLE_WAIT_MS, |d| {
            d.saturating_duration_since(Instant::now())
                .as_millis()
                .min(u128::from(IDLE_WAIT_MS)) as u32
        });
        let mut handles = Vec::with_capacity(watches.len() + 1);
        handles.push(stop);
        handles.extend(watches.iter().map(|w| w.event));
        // SAFETY: 句柄数组在本调用期间有效。
        let result = unsafe { WaitForMultipleObjects(&handles, false, wait_ms) };

        if result == WAIT_TIMEOUT {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                deadline = None;
                let detected_us = crate::platform::icons::timeline_us();
                log::info!(
                    "启动台监听：开始菜单变更（防抖 {}ms）t={detected_us}",
                    DEBOUNCE.as_millis()
                );
                // 用 EventSink 而不是裸 Sender：发送后主动 request_repaint，
                // 否则空闲的叠加层不会开帧，UI 线程要等到下一次交互才处理事件。
                sink.emit(BgEvent::LauncherChanged { detected_us });
            }
            continue;
        }
        if result.0 == WAIT_OBJECT_0.0 {
            break;
        }
        let Some(index) = (result.0.wrapping_sub(WAIT_OBJECT_0.0) as usize).checked_sub(1) else {
            log::warn!("启动台监听：意外的等待结果 {}", result.0);
            break;
        };
        let Some(watch) = watches.get_mut(index) else {
            log::warn!("启动台监听：意外的等待结果 {}", result.0);
            break;
        };
        if watch.drain() {
            deadline = Some(Instant::now() + DEBOUNCE);
        }
        if let Err(e) = watch.issue() {
            log::warn!("启动台监听：重新发起读取失败（{e}）");
            watches.remove(index);
            if watches.is_empty() {
                log::warn!("启动台监听：全部目录失效，退化为手动刷新");
                break;
            }
        }
    }
    log::info!("开始菜单监听线程退出");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_and_directory_changes_are_relevant() {
        let root = Path::new(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs");
        assert!(is_relevant(FILE_ACTION_ADDED.0, "微信.lnk", root));
        assert!(is_relevant(FILE_ACTION_REMOVED.0, "Steam.url", root));
        assert!(is_relevant(FILE_ACTION_MODIFIED.0, "Tool.lnk", root));
        assert!(is_relevant(FILE_ACTION_RENAMED_NEW_NAME.0, "New.lnk", root));
        // 目录本身（无扩展名）也算。
        assert!(is_relevant(FILE_ACTION_ADDED.0, "Tencent", root));
        // 无关文件/动作不触发重扫。
        assert!(!is_relevant(FILE_ACTION_ADDED.0, "desktop.ini", root));
        assert!(!is_relevant(FILE_ACTION_ADDED.0, "readme.txt", root));
    }

    #[test]
    fn notification_parser_walks_the_chain() {
        // 手工构造两条通知：a.lnk 新增、b.txt 新增（第二条约等于不相关）。
        let mut buf = vec![0u32; 64];
        let write = |buf: &mut Vec<u32>, offset: usize, name: &str, next: u32, action: u32| {
            let base = buf.as_mut_ptr().cast::<u8>();
            let info = unsafe { &mut *base.add(offset).cast::<FILE_NOTIFY_INFORMATION>() };
            info.NextEntryOffset = next;
            info.Action.0 = action;
            info.FileNameLength = (name.encode_utf16().count() * 2) as u32;
            let wide: Vec<u16> = name.encode_utf16().collect();
            unsafe {
                std::ptr::copy_nonoverlapping(
                    wide.as_ptr(),
                    info.FileName.as_mut_ptr(),
                    wide.len(),
                );
            }
        };
        let first_len = std::mem::size_of::<FILE_NOTIFY_INFORMATION>() + 6 * 2;
        let aligned = (first_len + 3) & !3;
        write(&mut buf, 0, "a.lnk", aligned as u32, FILE_ACTION_ADDED.0);
        write(&mut buf, aligned, "b.txt", 0, FILE_ACTION_ADDED.0);
        assert!(parse_notifications(
            Path::new(r"C:\Programs"),
            &buf,
            (aligned + std::mem::size_of::<FILE_NOTIFY_INFORMATION>() + 10) as u32
        ));
    }
}
