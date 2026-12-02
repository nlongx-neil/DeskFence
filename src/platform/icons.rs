//! Shell 图标提取与图片缩略图生成（全部在后台线程完成）。
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use windows::core::HSTRING;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDIBits, GetObjectW,
    SelectObject, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC,
    HGDIOBJ,
};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHDefExtractIconW, SHGetFileInfoW,
    SHGetImageList, SHGetStockIconInfo, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON,
    SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGSI_ICON, SHGSI_ICONLOCATION, SHGSI_LARGEICON,
    SHGSI_SMALLICON, SHGSI_SYSICONINDEX, SHIL_EXTRALARGE, SHIL_JUMBO, SHIL_LARGE, SHIL_SMALL,
    SHSTOCKICONID, SHSTOCKICONINFO, SIID_DESKTOPPC, SIID_RECYCLER, SIID_RECYCLERFULL, SIIGBF,
};

use crate::model::SystemItem;
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, DrawIconEx, DI_NORMAL, HICON};

/// 图标链路的统一时间轴：所有计时日志都用同一进程内基准，方便算端到端耗时。
static EPOCH: OnceLock<Instant> = OnceLock::new();

/// 进程内时间轴当前微秒数（图标链路计时日志共用）。
pub fn timeline_us() -> u128 {
    EPOCH.get_or_init(Instant::now).elapsed().as_micros()
}

/// 图标任务分段耗时的进程级累计（仅做无锁计数，单任务开销约几次原子加）。
///
/// 启动台加载诊断会在预取开始时重置、在全部图标就位时读取一次；平时不影响行为。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JobStats {
    pub jobs: u64,
    /// 请求入队 → 工作线程取到任务的等待时间。
    pub queue_sum_us: u64,
    pub queue_max_us: u64,
    /// shell 提取（SHGetFileInfoW / 图像列表 GetIcon）。
    pub extract_sum_us: u64,
    pub extract_max_us: u64,
    /// 解码归一化（HICON→RGBA + alpha 裁边 + Lanczos 缩放）。
    pub decode_sum_us: u64,
    pub decode_max_us: u64,
    /// 单任务总耗时（取到任务 → 结果写完）。
    pub total_sum_us: u64,
    pub total_max_us: u64,
}

static JOB_COUNT: AtomicU64 = AtomicU64::new(0);
static QUEUE_SUM: AtomicU64 = AtomicU64::new(0);
static QUEUE_MAX: AtomicU64 = AtomicU64::new(0);
static EXTRACT_SUM: AtomicU64 = AtomicU64::new(0);
static EXTRACT_MAX: AtomicU64 = AtomicU64::new(0);
static DECODE_SUM: AtomicU64 = AtomicU64::new(0);
static DECODE_MAX: AtomicU64 = AtomicU64::new(0);
static TOTAL_SUM: AtomicU64 = AtomicU64::new(0);
static TOTAL_MAX: AtomicU64 = AtomicU64::new(0);

fn record_job(queue_us: u64, extract_us: u64, decode_us: u64, total_us: u64) {
    JOB_COUNT.fetch_add(1, Ordering::Relaxed);
    QUEUE_SUM.fetch_add(queue_us, Ordering::Relaxed);
    QUEUE_MAX.fetch_max(queue_us, Ordering::Relaxed);
    EXTRACT_SUM.fetch_add(extract_us, Ordering::Relaxed);
    EXTRACT_MAX.fetch_max(extract_us, Ordering::Relaxed);
    DECODE_SUM.fetch_add(decode_us, Ordering::Relaxed);
    DECODE_MAX.fetch_max(decode_us, Ordering::Relaxed);
    TOTAL_SUM.fetch_add(total_us, Ordering::Relaxed);
    TOTAL_MAX.fetch_max(total_us, Ordering::Relaxed);
}

/// 读取累计统计（不清零）。
pub fn job_stats() -> JobStats {
    JobStats {
        jobs: JOB_COUNT.load(Ordering::Relaxed),
        queue_sum_us: QUEUE_SUM.load(Ordering::Relaxed),
        queue_max_us: QUEUE_MAX.load(Ordering::Relaxed),
        extract_sum_us: EXTRACT_SUM.load(Ordering::Relaxed),
        extract_max_us: EXTRACT_MAX.load(Ordering::Relaxed),
        decode_sum_us: DECODE_SUM.load(Ordering::Relaxed),
        decode_max_us: DECODE_MAX.load(Ordering::Relaxed),
        total_sum_us: TOTAL_SUM.load(Ordering::Relaxed),
        total_max_us: TOTAL_MAX.load(Ordering::Relaxed),
    }
}

/// 清零累计统计（预取开始时调用，避免把桌面缩略图的历史算进来）。
pub fn reset_job_stats() {
    for counter in [
        &JOB_COUNT,
        &QUEUE_SUM,
        &QUEUE_MAX,
        &EXTRACT_SUM,
        &EXTRACT_MAX,
        &DECODE_SUM,
        &DECODE_MAX,
        &TOTAL_SUM,
        &TOTAL_MAX,
    ] {
        counter.store(0, Ordering::Relaxed);
    }
}

thread_local! {
    /// 当前任务在 shell 提取 / 解码归一化分别消耗的微秒数。
    static TASK_ACC: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

fn acc_reset() {
    TASK_ACC.with(|c| c.set((0, 0)));
}

fn acc_extract(d: Duration) {
    TASK_ACC.with(|c| {
        let (e, de) = c.get();
        c.set((e.saturating_add(d.as_micros() as u64), de));
    });
}

fn acc_decode(d: Duration) {
    TASK_ACC.with(|c| {
        let (e, de) = c.get();
        c.set((e, de.saturating_add(d.as_micros() as u64)));
    });
}

fn acc_take() -> (u64, u64) {
    TASK_ACC.with(|c| c.replace((0, 0)))
}

/// 一个图标任务连同入队时间，用于统计排队等待（请求→开始处理）。
#[derive(Clone, Debug)]
pub struct IconJob {
    pub queued_us: u128,
    pub task: IconTask,
    /// 启动台预取任务：分段统计只累计这类任务，避免混入桌面缩略图。
    pub launcher: bool,
}

impl IconJob {
    pub fn new(task: IconTask) -> Self {
        Self {
            queued_us: timeline_us(),
            task,
            launcher: false,
        }
    }

    pub fn new_launcher(task: IconTask) -> Self {
        Self {
            queued_us: timeline_us(),
            task,
            launcher: true,
        }
    }
}

/// 启动台走磁盘缓存所需的额外键输入（桌面图标不传，行为不变）。
#[derive(Clone, Debug)]
pub struct ShellCache {
    /// `.lnk` 解析出的目标。
    pub target: Option<PathBuf>,
    /// `.lnk` 覆盖的图标位置。
    pub icon: Option<(PathBuf, i32)>,
    /// DPI 缩放档（千分比）。
    pub dpi_permille: u32,
}

#[derive(Clone, Debug)]
pub enum IconTask {
    /// 提取文件/文件夹的 Shell 图标
    Shell {
        key: String,
        path: PathBuf,
        is_dir: bool,
        /// 目标栅格尺寸（物理像素），按 DPI 请求可避免放大模糊。
        size: u32,
        /// 程序合成的系统项（此电脑/回收站）：用 `SHGetStockIconInfo` 取系统真实图标。
        system: Option<SystemItem>,
        /// 启动台条目：先查磁盘缓存，未命中再提取并回写。
        cache: Option<Box<ShellCache>>,
    },
    /// 生成图片缩略图（用于剪贴板图片列表）
    Thumbnail {
        key: String,
        path: PathBuf,
        max_size: u32,
    },
    /// 系统缩略图（IShellItemImageFactory）：图片/PDF/Office 等，走系统缩略图缓存
    ShellThumb {
        key: String,
        path: PathBuf,
        /// 目标边长（物理像素）
        size: u32,
    },
}

#[derive(Clone, Debug, Default)]
pub struct IconResponse {
    pub key: String,
    pub width: u32,
    pub height: u32,
    /// RGBA8；空表示加载失败
    pub rgba: Vec<u8>,
    /// 提取+解码完成的时间轴时刻（启动台逐帧诊断用）。
    pub done_us: u128,
}

pub struct IconService {
    pub tx: IconSender,
}

/// 图标任务发送端：把任务轮询分给多个工作线程。
///
/// 单个 shell 提取动辄 10~100ms（大量快捷方式还要解析图标覆盖、网络路径），
/// 单线程会让后面的图标排队等上秒级；这里按线程各建一条通道分发。
#[derive(Clone)]
pub struct IconSender {
    senders: Arc<Vec<Sender<IconJob>>>,
    next: Arc<AtomicUsize>,
}

impl IconSender {
    pub fn send(&self, job: IconJob) -> Result<(), mpsc::SendError<IconJob>> {
        let i = self.next.fetch_add(1, Ordering::Relaxed) % self.senders.len();
        self.senders[i].send(job)
    }
}

/// 图标工作线程数：shell 提取是慢 IO，多线程主要吃等待时间。
///
/// 每逻辑核 1 条，上限 8。实测（本机 16 逻辑核、45 个快捷方式）单次提取均值随
/// 并发升高：1 → 21.7ms，4 → 44.0ms，8 → 78.3ms，说明 shell 图标缓存本身有争用；
/// 但端到端「全部就位」仍从 4.65s 降到 2.36s，因此继续按核数加到 8 路，不再往上加。
fn icon_workers_for(cores: usize) -> usize {
    cores.clamp(2, 8)
}

fn icon_worker_count() -> usize {
    icon_workers_for(
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4),
    )
}

/// 启动后台图标线程池，返回任务发送端与结果接收端。
pub fn spawn_worker() -> (IconSender, Receiver<IconResponse>) {
    let _ = EPOCH.set(Instant::now());
    let (res_tx, res_rx) = mpsc::channel::<IconResponse>();
    let workers = icon_worker_count();
    log::info!("图标工作线程：{workers} 条");
    let mut senders = Vec::with_capacity(workers);
    for i in 0..workers {
        let (task_tx, task_rx) = mpsc::channel::<IconJob>();
        senders.push(task_tx);
        let res_tx = res_tx.clone();
        std::thread::Builder::new()
            .name(format!("icon-worker-{i}"))
            .spawn(move || {
                // SHGetImageList 返回 COM 接口，每个工作线程需初始化自己的 COM 套间。
                // SAFETY: 仅初始化本线程套间，不传递外部指针。
                unsafe {
                    let _ = windows::Win32::System::Com::CoInitializeEx(
                        None,
                        windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                    );
                }
                for job in task_rx {
                    let recv_us = timeline_us();
                    let started = Instant::now();
                    acc_reset();
                    let (key, mut resp) = run_job(job.task);
                    resp.done_us = timeline_us();
                    let (extract_us, decode_us) = acc_take();
                    let total_us = started.elapsed().as_micros() as u64;
                    let queue_us = recv_us.saturating_sub(job.queued_us) as u64;
                    if job.launcher {
                        record_job(queue_us, extract_us, decode_us, total_us);
                    }
                    log::debug!(
                        "ICON_TIMING done t={} recv_wait_us={} total_us={} extract_us={} \
                         decode_us={} ok={} key={}",
                        recv_us,
                        queue_us,
                        total_us,
                        extract_us,
                        decode_us,
                        !resp.rgba.is_empty(),
                        key
                    );
                    if res_tx.send(resp).is_err() {
                        break;
                    }
                }
            })
            .ok();
    }
    (
        IconSender {
            senders: Arc::new(senders),
            next: Arc::new(AtomicUsize::new(0)),
        },
        res_rx,
    )
}

fn run_job(task: IconTask) -> (String, IconResponse) {
    match task {
        IconTask::Shell {
            key,
            path,
            is_dir,
            size,
            system,
            cache,
        } => (
            key.clone(),
            match shell_icon(&path, is_dir, size, system, cache.as_deref()) {
                Some((w, h, rgba)) => IconResponse {
                    key,
                    width: w,
                    height: h,
                    rgba,
                    ..Default::default()
                },
                None => IconResponse {
                    key,
                    ..Default::default()
                },
            },
        ),
        IconTask::Thumbnail {
            key,
            path,
            max_size,
        } => (
            key.clone(),
            match thumbnail(&path, max_size) {
                Some((w, h, rgba)) => IconResponse {
                    key,
                    width: w,
                    height: h,
                    rgba,
                    ..Default::default()
                },
                None => IconResponse {
                    key,
                    ..Default::default()
                },
            },
        ),
        IconTask::ShellThumb { key, path, size } => (
            key.clone(),
            match shell_thumb(&path, size) {
                Some((w, h, rgba)) => IconResponse {
                    key,
                    width: w,
                    height: h,
                    rgba,
                    ..Default::default()
                },
                None => IconResponse {
                    key,
                    ..Default::default()
                },
            },
        ),
    }
}

/// 启动台图标入口：可选的磁盘缓存命中/回写；未命中或缓存不可用时走原提取路径。
fn shell_icon(
    path: &Path,
    is_dir: bool,
    size: u32,
    system: Option<SystemItem>,
    cache: Option<&ShellCache>,
) -> Option<(u32, u32, Vec<u8>)> {
    let Some(spec) = cache else {
        return shell_icon_uncached(path, is_dir, size, system);
    };
    // 只有真实文件系统路径才会走缓存；系统项/命名空间项数量少且状态会变，保持原路径。
    if system.is_some() || path.to_string_lossy().starts_with("::") {
        return shell_icon_uncached(path, is_dir, size, system);
    }
    let Some(store) = crate::platform::icon_cache::cache() else {
        return shell_icon_uncached(path, is_dir, size, system);
    };
    let key = crate::platform::icon_cache::key_for(&crate::platform::icon_cache::CacheInputs {
        shortcut: path.to_path_buf(),
        target: spec.target.clone(),
        icon: spec.icon.clone(),
        px: size,
        dpi_permille: spec.dpi_permille,
    });
    if let Some(hit) = store.lookup(&key) {
        log::debug!("ICON_CACHE hit key={} path={}", key.hash, path.display());
        return Some(hit);
    }
    let out = shell_icon_uncached(path, is_dir, size, system);
    if let Some((w, h, rgba)) = &out {
        store.store(&key, *w, *h, rgba);
    }
    log::debug!("ICON_CACHE miss key={} path={}", key.hash, path.display());
    out
}

fn shell_icon_uncached(
    path: &Path,
    is_dir: bool,
    size: u32,
    system: Option<SystemItem>,
) -> Option<(u32, u32, Vec<u8>)> {
    // 程序合成的系统项（此电脑/回收站）：直接按 StockIcon 取系统真实图标，
    // 不依赖 Shell 命名空间解析（本机上 `SHGetFileInfoW` 对 CLSID 取不到可用索引，
    // 会退回「首字母 + 色块」占位图）。
    if let Some(item) = system {
        return stock_icon(item, size);
    }
    // Shell 命名空间路径（如其它 `::{CLSID}`）：不能按真实文件解析，
    // 直接交给 SHGetFileInfoW 解析 CLSID，取系统图标（含各尺寸图像列表）。
    if path.to_string_lossy().starts_with("::") {
        return namespace_shell_icon(path, size);
    }
    let hpath = HSTRING::from(path.as_os_str());
    let attrs = if is_dir {
        windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY
    } else {
        windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL
    };
    let target = size.clamp(16, 256);

    // `.lnk` 优先解析目标/图标位置，直接从图标资源抽原生大图。
    // 系统图像列表里的快捷方式条目在图标缓存未就绪时会给出「32px 目标图 + 快捷方式箭头」
    // 的合成画面，放大后既糊又带箭头；从目标资源直取可以同时避开这两点。
    if !is_dir && is_lnk(path) {
        if let Some(out) = shortcut_icon(path, target) {
            return Some(out);
        }
    }

    // 先从系统图像列表取不小于目标尺寸的原生帧（Jumbo 256 / ExtraLarge 48 / Large 32），
    // 再高质量缩小到目标物理像素。此前只调用 SHGetFileInfoW 的 LARGEICON（32px），
    // 在 150% DPI 下被 DrawIconEx 放大到 48px 以上，这是图标发糊的根因。
    let mut sys = SHFILEINFOW::default();
    // SAFETY: sys 为有效栈上结构；路径在调用期间有效。
    let t0 = Instant::now();
    let ok = unsafe {
        SHGetFileInfoW(
            &hpath,
            attrs,
            Some(&mut sys),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES,
        )
    };
    acc_extract(t0.elapsed());
    if ok != 0 {
        for (kind, source) in image_list_candidates() {
            if let Some(out) = icon_from_image_list(sys.iIcon, *kind, *source, target) {
                log::debug!(
                    "Shell 图标：{} 从图像列表 {source}px → {target}px",
                    path.display()
                );
                return Some(out);
            }
        }
    }

    // 图像列表不可用时的兜底：沿用 SHGFI_ICON（32/16px），至少保证有图标。
    legacy_shell_icon(&hpath, attrs, target)
}

/// 是否是 `.lnk` 快捷方式。
fn is_lnk(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
}

/// 快捷方式图标：解析目标/图标位置后从资源抽 256px 原生帧。
///
/// 只从真实存在的图标资源取图；解析失败、目标不存在或资源没有图像时返回 `None`。
/// 由调用方回退到通用的 Shell 图标链路。
fn shortcut_icon(path: &Path, target: u32) -> Option<(u32, u32, Vec<u8>)> {
    let info = crate::platform::shortcut::resolve(path)?;
    let (module, index) = match (&info.icon, &info.target) {
        (Some((icon_path, index)), _) => (icon_path.clone(), *index),
        (None, Some(target_path)) => (target_path.clone(), 0),
        _ => return None,
    };
    if !module.is_file() {
        return None;
    }
    icon_from_resource(&module, index, target)
}

/// 从 exe/dll/ico 的图标资源抽 256px 帧，再按统一管线缩到目标尺寸。
fn icon_from_resource(module: &Path, index: i32, target: u32) -> Option<(u32, u32, Vec<u8>)> {
    let module = HSTRING::from(module.as_os_str());
    // 固定抽 256px 再归一化：应用图标资源的 256px 档最清晰，直接请求 48/72 等
    // 非标准档可能被系统放大发虚。
    let extent: u32 = 256;
    let packed = extent | (extent << 16);
    let mut large = HICON::default();
    let mut small = HICON::default();
    // SAFETY: 两个 HICON 输出指针有效；返回的图标句柄由本函数销毁。
    let hr = unsafe {
        SHDefExtractIconW(
            &module,
            index,
            0,
            Some(&mut large),
            Some(&mut small),
            packed,
        )
    };
    // SAFETY: 句柄非空且调用成功时才读取像素。
    let frame = if hr.ok().is_ok() && !large.is_invalid() {
        unsafe { hicon_to_rgba(large, extent) }
    } else {
        None
    };
    // SAFETY: 系统创建的图标句柄需要释放。
    unsafe {
        if !large.is_invalid() {
            let _ = DestroyIcon(large);
        }
        if !small.is_invalid() {
            let _ = DestroyIcon(small);
        }
    }
    let (w, h, rgba) = frame?;
    normalize_shell_frame(w, h, &rgba, target)
}

/// 解析 Shell 命名空间路径（`::{CLSID}`）并取系统图标。
///
/// `SHGetFileInfoW` 对以 `::` 开头的路径会走 Shell 命名空间解析，因此无需
/// 不走 `SHGFI_USEFILEATTRIBUTES`；拿到系统图标索引后再从对应尺寸的图像列表取原生帧。
fn namespace_shell_icon(path: &Path, size: u32) -> Option<(u32, u32, Vec<u8>)> {
    let hpath = HSTRING::from(path.as_os_str());
    let target = size.clamp(16, 256);
    let mut sys = SHFILEINFOW::default();
    // SAFETY: sys 为有效栈上结构；命名空间路径在调用期间有效。
    let t0 = Instant::now();
    let ok = unsafe {
        SHGetFileInfoW(
            &hpath,
            windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
            Some(&mut sys),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX,
        )
    };
    acc_extract(t0.elapsed());
    if ok != 0 {
        for (kind, source) in image_list_candidates() {
            if let Some(out) = icon_from_image_list(sys.iIcon, *kind, *source, target) {
                return Some(out);
            }
        }
    }
    // 图像列表不可用时退回 SHGFI_ICON（16/32px 帧）。
    let mut info = SHFILEINFOW::default();
    let flags = SHGFI_ICON
        | if target <= 24 {
            SHGFI_SMALLICON
        } else {
            SHGFI_LARGEICON
        };
    // SAFETY: info 为有效栈上结构；路径在调用期间有效。
    let ok = unsafe {
        SHGetFileInfoW(
            &hpath,
            windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        )
    };
    if ok == 0 || info.hIcon.is_invalid() {
        return None;
    }
    // SAFETY: hIcon 来自 SHGetFileInfoW，需用 DestroyIcon 释放。
    let out = unsafe { hicon_to_rgba(info.hIcon, target) };
    // SAFETY: 同上。
    unsafe {
        let _ = DestroyIcon(info.hIcon);
    }
    out
}

/// 程序合成系统项的 StockIcon 编号：此电脑 / 回收站（空、非空两种状态）。
fn stock_icon_id(item: SystemItem) -> SHSTOCKICONID {
    match item {
        SystemItem::Computer => SIID_DESKTOPPC,
        SystemItem::RecycleBin { full: true } => SIID_RECYCLERFULL,
        SystemItem::RecycleBin { full: false } => SIID_RECYCLER,
    }
}

/// 取系统 StockIcon 的原生图标帧，并走与文件图标相同的「最大可用档 + alpha 归一化」管线。
///
/// 依次尝试三条路径：
/// 1. `SHGSI_ICONLOCATION` + `SHDefExtractIconW`：按资源位置抽目标像素的原生帧
///    （回收站/此电脑在 imageres.dll 里都有 256px 版本），尺寸和清晰度都最好；
/// 2. `SHGSI_SYSICONINDEX` 命中的系统图像列表（此电脑走这条，可取 256px Jumbo）；
/// 3. `SHGSI_ICON` 的 HICON（16/32px 原生帧）再等比缩放。
///
/// 本机实测 `SIID_RECYCLER` 的 `iSysImageIndex` 恒为 -1（图像列表第一档必然落空），
/// 而 `SHGSI_ICON` 在应用启动并发初始化 shell 时会偶发失败——单次失败且被 UI 永久
/// 记为「失败」，就是桌面回收站长期显示占位图的直接原因。因此第 3 条路径失败后会
/// 短暂退避重试，仍失败才放弃（UI 侧还有更高层的重试，见 `TextureCache`）。
fn stock_icon(item: SystemItem, size: u32) -> Option<(u32, u32, Vec<u8>)> {
    let siid = stock_icon_id(item);
    let target = size.clamp(16, 256);

    if let Some(out) = stock_icon_location(siid, target) {
        log::debug!("系统图标 {item:?} 从资源位置抽取 {target}px");
        return Some(out);
    }

    let mut info = SHSTOCKICONINFO {
        cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: info 为有效栈上结构，cbSize 已按当前架构填充。
    let index = unsafe { SHGetStockIconInfo(siid, SHGSI_SYSICONINDEX, &mut info) }
        .ok()
        .map(|_| info.iSysImageIndex);
    if let Some(index) = index {
        if index >= 0 {
            for (kind, source) in image_list_candidates() {
                if let Some(out) = icon_from_image_list(index, *kind, *source, target) {
                    log::debug!(
                        "系统图标 {item:?} 从图像列表 {source}px → {target}px（索引 {index}）"
                    );
                    return Some(out);
                }
            }
        }
    }

    // 图像列表不可用时退回 StockIcon 直接给出的 HICON（原生 16/32px）。
    let flags = SHGSI_ICON
        | if target <= 24 {
            SHGSI_SMALLICON
        } else {
            SHGSI_LARGEICON
        };
    let native = if target <= 24 { 16 } else { 32 };
    for attempt in 0..STOCK_ICON_ATTEMPTS {
        let mut info = SHSTOCKICONINFO {
            cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: info 为有效栈上结构；HICON 由系统返回，稍后需 DestroyIcon 释放。
        let hr = unsafe { SHGetStockIconInfo(siid, flags, &mut info) };
        if hr.is_ok() && !info.hIcon.is_invalid() {
            // SAFETY: hIcon 来自 SHGetStockIconInfo，绘制后立即销毁。
            let frame = unsafe { hicon_to_rgba(info.hIcon, native) };
            // SAFETY: 同上。
            unsafe {
                let _ = DestroyIcon(info.hIcon);
            }
            if let Some((w, h, rgba)) = frame {
                return normalize_shell_frame(w, h, &rgba, target);
            }
        }
        if attempt + 1 < STOCK_ICON_ATTEMPTS {
            std::thread::sleep(STOCK_ICON_RETRY_DELAY);
        } else {
            log::warn!(
                "系统图标 {item:?} 取 StockIcon 失败 hr={hr:?} hIcon={:?} target={target} 索引={index:?}",
                info.hIcon
            );
        }
    }
    None
}

/// StockIcon 单次取 HICON 的最大尝试次数与退避间隔（仅失败时付出这点等待）。
const STOCK_ICON_ATTEMPTS: u32 = 3;
const STOCK_ICON_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(60);

/// 用 `SHGSI_ICONLOCATION` 拿到图标资源（模块路径 + 序号）后，
/// 用 `SHDefExtractIconW` 抽出 256px 原生帧，再按统一管线缩到目标尺寸。
fn stock_icon_location(siid: SHSTOCKICONID, target: u32) -> Option<(u32, u32, Vec<u8>)> {
    let mut info = SHSTOCKICONINFO {
        cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: info 为有效栈上结构，cbSize 已按当前架构填充。
    unsafe { SHGetStockIconInfo(siid, SHGSI_ICONLOCATION, &mut info) }.ok()?;
    let end = info.szPath.iter().position(|c| *c == 0)?;
    if end == 0 {
        return None;
    }
    let module = HSTRING::from(String::from_utf16_lossy(&info.szPath[..end]));

    // 固定抽 256px 再归一化缩到目标：imageres.dll 里该档最清晰，
    // 而 48/72 这类非标准尺寸档在资源里可能不存在，直接请求会被放大发虚。
    let extent: u32 = 256;
    // SHDefExtractIconW 的 niconsize：低 16 位是大图标尺寸，高 16 位是小图标尺寸。
    let packed = extent | (extent << 16);
    let mut large = HICON::default();
    let mut small = HICON::default();
    // SAFETY: 两个 HICON 输出指针有效；返回值里的图标句柄由本函数销毁。
    let hr = unsafe {
        SHDefExtractIconW(
            &module,
            info.iIcon,
            0,
            Some(&mut large),
            Some(&mut small),
            packed,
        )
    };
    // SAFETY: 句柄非空且调用成功时才读取像素。
    let frame = if hr.ok().is_ok() && !large.is_invalid() {
        unsafe { hicon_to_rgba(large, extent) }
    } else {
        None
    };
    // SAFETY: 系统创建的图标句柄需要释放。
    unsafe {
        if !large.is_invalid() {
            let _ = DestroyIcon(large);
        }
        if !small.is_invalid() {
            let _ = DestroyIcon(small);
        }
    }
    let (w, h, rgba) = frame?;
    normalize_shell_frame(w, h, &rgba, target)
}

/// 系统图像列表取帧顺序：**始终从最高分辨率开始，逐级降级**。
///
/// 以前按目标尺寸挑「刚好不小于目标」的档位（目标 48 就直接取 48），结果同一图标在
/// 盒子里缩小显示时用的是小帧，边缘明显比桌面糊。现在统一先取 256px Jumbo 帧再
/// 归一化缩小：缩小是无损观感，放大才会糊。Jumbo 缺失/返回空帧时依次退到 48/32/16。
fn image_list_candidates() -> &'static [(u32, u32)] {
    &[
        (SHIL_JUMBO, 256),
        (SHIL_EXTRALARGE, 48),
        (SHIL_LARGE, 32),
        (SHIL_SMALL, 16),
    ]
}

fn icon_from_image_list(
    index: i32,
    kind: u32,
    source: u32,
    target: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    // SAFETY: SHGetImageList 返回系统持有的图像列表接口；GetIcon 生成的 HICON 由本函数销毁。
    unsafe {
        let t0 = Instant::now();
        let list: IImageList = SHGetImageList(kind as i32).ok()?;
        if index < 0 {
            return None;
        }
        let hicon = list.GetIcon(index, ILD_TRANSPARENT.0).ok()?;
        acc_extract(t0.elapsed());
        if hicon.is_invalid() {
            return None;
        }
        let t1 = Instant::now();
        let native = hicon_to_rgba(hicon, source);
        let _ = DestroyIcon(hicon);
        let (w, h, rgba) = native?;
        let out = normalize_shell_frame(w, h, &rgba, target);
        acc_decode(t1.elapsed());
        out
    }
}

/// 非透明内容的包围盒（alpha > 0）；整帧全透明时返回 `None`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AlphaBounds {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

fn alpha_bounds(width: u32, height: u32, rgba: &[u8]) -> Option<AlphaBounds> {
    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;
    for y in 0..height {
        for x in 0..width {
            let i = ((y * width + x) * 4) as usize;
            if rgba[i + 3] > 0 {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                found = true;
            }
        }
    }
    found.then(|| AlphaBounds {
        x: min_x,
        y: min_y,
        w: max_x - min_x + 1,
        h: max_y - min_y + 1,
    })
}

/// 系统图像列表返回的帧可能带大片透明边距（个别第三方图标的不透明内容只占画面几个百分点），
/// 直接整帧缩放会让图标视觉尺寸明显偏小。这里先按 alpha 包围盒裁掉透明边距，
/// 再等比缩放到目标方块内并居中（不拉伸宽高比）。
///
/// 内容本身已铺满整帧时与原来的整帧缩放完全等价，因此多数系统图标观感不变。
fn normalize_shell_frame(
    width: u32,
    height: u32,
    rgba: &[u8],
    target: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    let Some(bounds) = alpha_bounds(width, height, rgba) else {
        return resize_rgba(width, height, rgba, target, target);
    };
    if bounds.w >= width && bounds.h >= height {
        return resize_rgba(width, height, rgba, target, target);
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if rgba.len() < expected {
        return None;
    }
    // 裁出非透明内容区域。
    let mut cropped = Vec::with_capacity((bounds.w * bounds.h * 4) as usize);
    for y in bounds.y..bounds.y + bounds.h {
        let start = (((y * width) + bounds.x) * 4) as usize;
        let end = start + (bounds.w * 4) as usize;
        cropped.extend_from_slice(&rgba[start..end]);
    }
    // 等比缩放到目标方块：长边撑满，短边按原比例，居中留透明边。
    let scale = target as f32 / bounds.w.max(bounds.h) as f32;
    let dst_w = ((bounds.w as f32 * scale).round() as u32).clamp(1, target);
    let dst_h = ((bounds.h as f32 * scale).round() as u32).clamp(1, target);
    let (dw, dh, scaled) = resize_rgba(bounds.w, bounds.h, &cropped, dst_w, dst_h)?;
    if dw == target && dh == target {
        return Some((dw, dh, scaled));
    }
    let mut out = vec![0u8; (target * target * 4) as usize];
    let ox = (target - dw) / 2;
    let oy = (target - dh) / 2;
    for y in 0..dh {
        let src = (y * dw * 4) as usize;
        let dst = (((y + oy) * target + ox) * 4) as usize;
        let len = (dw * 4) as usize;
        out[dst..dst + len].copy_from_slice(&scaled[src..src + len]);
    }
    Some((target, target, out))
}

fn legacy_shell_icon(
    hpath: &HSTRING,
    attrs: windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES,
    size: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    let mut info = SHFILEINFOW::default();
    let mut flags = SHGFI_ICON | SHGFI_USEFILEATTRIBUTES;
    flags |= if size <= 24 {
        SHGFI_SMALLICON
    } else {
        SHGFI_LARGEICON
    };
    // SAFETY: info 为有效栈上结构，路径 HSTRING 在调用期间有效。
    let ok = unsafe {
        SHGetFileInfoW(
            hpath,
            attrs,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        )
    };
    if ok == 0 || info.hIcon.is_invalid() {
        return None;
    }
    // SAFETY: hIcon 来自 SHGetFileInfoW，调用后销毁。
    let out = unsafe { hicon_to_rgba(info.hIcon, size) };
    // SAFETY: 图标句柄由本函数创建，需用 DestroyIcon 释放。
    unsafe {
        let _ = DestroyIcon(info.hIcon);
    }
    out
}

/// 高质量缩放 RGBA 图像（先预乘 alpha，避免透明边缘出现黑边/彩边）。
fn resize_rgba(
    width: u32,
    height: u32,
    rgba: &[u8],
    dst_w: u32,
    dst_h: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    if width == dst_w && height == dst_h {
        return Some((width, height, rgba.to_vec()));
    }
    let mut img = image::RgbaImage::from_raw(width, height, rgba.to_vec())?;
    for px in img.pixels_mut() {
        let a = u32::from(px[3]);
        for c in &mut px.0[..3] {
            *c = ((u32::from(*c) * a) / 255) as u8;
        }
    }
    let scaled = image::imageops::resize(&img, dst_w, dst_h, image::imageops::FilterType::Lanczos3);
    let mut raw = scaled.into_raw();
    for px in raw.as_chunks_mut::<4>().0 {
        let a = u32::from(px[3]);
        if a > 0 {
            for c in &mut px[..3] {
                *c = (u32::from(*c) * 255).checked_div(a).unwrap_or(0).min(255) as u8;
            }
        }
    }
    Some((dst_w, dst_h, raw))
}

/// 把 HICON 绘制到 32 位 DIB 并读出 RGBA。
unsafe fn hicon_to_rgba(hicon: HICON, size: u32) -> Option<(u32, u32, Vec<u8>)> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: bmi 为有效结构，bits 输出指针有效。
    let hbmp = unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    if bits.is_null() {
        // SAFETY: 刚创建的位图需要释放。
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
        }
        return None;
    }
    // SAFETY: 创建内存 DC。
    let hdc: HDC = unsafe { CreateCompatibleDC(None) };
    if hdc.is_invalid() {
        // SAFETY: 释放位图。
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
        }
        return None;
    }
    // SAFETY: SelectObject 返回旧对象，需要恢复。
    let old = unsafe { SelectObject(hdc, HGDIOBJ(hbmp.0)) };
    // SAFETY: 绘制图标到 DIB，透明背景保留 alpha。
    let drawn = unsafe {
        DrawIconEx(
            hdc,
            0,
            0,
            hicon,
            size as i32,
            size as i32,
            0,
            None,
            DI_NORMAL,
        )
    };
    let count = (size * size) as usize;
    // 必须在 DeleteObject 之前拷贝像素：DIB 的位图内存随位图对象一起释放，
    // 先释放再读会访问已释放内存。
    // SAFETY: DIB 内存由系统分配，在 DeleteObject 调用前有效，大小为 size*size*4。
    let mut rgba = unsafe {
        let raw = std::slice::from_raw_parts(bits as *const u8, count * 4);
        raw.to_vec()
    };
    // SAFETY: 恢复并释放 GDI 资源。
    unsafe {
        if !old.is_invalid() {
            let _ = SelectObject(hdc, old);
        }
        let _ = DeleteDC(hdc);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
    }
    if drawn.is_err() {
        return None;
    }
    let mut any_alpha = false;
    for px in rgba.as_chunks_mut::<4>().0 {
        // DIB 是 BGRA 排列，转成 RGBA
        px.swap(0, 2);
        if px[3] != 0 {
            any_alpha = true;
        }
    }
    if !any_alpha {
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    Some((size, size, rgba))
}

fn thumbnail(path: &Path, max_size: u32) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::open(path).ok()?;
    let thumb = img.thumbnail(max_size.max(16), max_size.max(16)).to_rgba8();
    let (w, h) = (thumb.width(), thumb.height());
    Some((w, h, thumb.into_raw()))
}

/// 系统缩略图：IShellItemImageFactory（走系统缩略图缓存，支持图片/PDF/Office 等）。
///
/// 上限放宽到 1024：预览窗口会按图片宽高比放大到最大 760×880 逻辑点，
/// 需要足够大的源图才不会明显糊掉；桌面图标缩略图仍按各自配置的小尺寸请求。
fn shell_thumb(path: &Path, size: u32) -> Option<(u32, u32, Vec<u8>)> {
    let size = size.clamp(16, 1024);
    let name = HSTRING::from(path.to_string_lossy().as_ref());
    let factory: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(&name, None) }.ok()?;
    let hbmp = unsafe {
        factory.GetImage(
            windows::Win32::Foundation::SIZE {
                cx: size as i32,
                cy: size as i32,
            },
            SIIGBF(0),
        )
    }
    .ok()?;
    // Shell 缩略图取不到时（例如缩略图缓存被禁用）退回到直接解码图片文件。
    unsafe { hbitmap_rgba(hbmp) }.or_else(|| thumbnail(path, size))
}

/// 把 HBITMAP 转 RGBA（顶行优先），失败返回 `None`；始终释放位图。
unsafe fn hbitmap_rgba(hbmp: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let mut bm = BITMAP::default();
    let got = GetObjectW(
        HGDIOBJ(hbmp.0),
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut bm as *mut _ as *mut std::ffi::c_void),
    );
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight == 0 {
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        return None;
    }
    let (w, h) = (bm.bmWidth as u32, bm.bmHeight.unsigned_abs());
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bm.bmWidth,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = vec![0u8; (w as usize) * (h as usize) * 4];
    let hdc = CreateCompatibleDC(None);
    let old = SelectObject(hdc, HGDIOBJ(hbmp.0));
    let lines = GetDIBits(
        hdc,
        hbmp,
        0,
        h,
        Some(bits.as_mut_ptr().cast()),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    SelectObject(hdc, old);
    let _ = DeleteDC(hdc);
    let _ = DeleteObject(HGDIOBJ(hbmp.0));
    if lines == 0 {
        return None;
    }
    for px in bits.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some((w, h, bits))
}

/// 给 UI 复用：把 RGBA 数据转为 egui 图像。
pub fn rgba_to_color_image(width: u32, height: u32, rgba: &[u8]) -> Option<egui::ColorImage> {
    if width == 0 || height == 0 {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if rgba.len() < expected {
        return None;
    }
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [width as usize, height as usize],
        &rgba[..expected],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_image_requires_matching_buffer() {
        assert!(rgba_to_color_image(0, 0, &[]).is_none());
        assert!(rgba_to_color_image(2, 2, &[0u8; 8]).is_none());
        assert!(rgba_to_color_image(2, 2, &[0u8; 16]).is_some());
    }

    /// `.lnk` 判定不区分大小写，其它扩展名不命中。
    #[test]
    fn lnk_detection_matches_extension_only() {
        assert!(is_lnk(Path::new(r"C:\a\Firefox.lnk")));
        assert!(is_lnk(Path::new(r"C:\a\Firefox.LNK")));
        assert!(!is_lnk(Path::new(r"C:\a\Firefox.url")));
        assert!(!is_lnk(Path::new(r"C:\a\Firefox.exe")));
    }

    /// 直接从图标资源抽帧：256px 原生图缩到目标尺寸，且内容非空。
    /// 这与 `.lnk` 修复走的是同一条路径（避开系统图像列表的 32px 快捷方式合成图）。
    #[test]
    fn icon_from_resource_extracts_sharp_frame() {
        let module = Path::new(r"C:\Windows\System32\shell32.dll");
        let (w, h, rgba) = icon_from_resource(module, 0, 48).expect("shell32 图标可抽取");
        assert_eq!((w, h), (48, 48));
        assert_eq!(rgba.len(), 48 * 48 * 4);
        assert!(
            rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 0),
            "图标应包含不透明像素"
        );
    }

    /// 回收站空/满两档都必须能取到目标尺寸的真实图标，且两档像素不同
    /// （满桶带纸张）。同时验证此电脑没被回收站的修复影响。
    #[test]
    fn stock_icon_covers_recycle_states_and_computer() {
        let empty = stock_icon(SystemItem::RecycleBin { full: false }, 72).expect("空桶图标");
        let full = stock_icon(SystemItem::RecycleBin { full: true }, 72).expect("满桶图标");
        let computer = stock_icon(SystemItem::Computer, 72).expect("此电脑图标");

        for (name, (w, h, rgba)) in [("empty", &empty), ("full", &full), ("computer", &computer)] {
            assert_eq!((*w, *h), (72, 72), "{name} 尺寸应为目标像素");
            assert_eq!(rgba.len(), 72 * 72 * 4, "{name} 缓冲长度");
            assert!(
                rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 0),
                "{name} 应包含不透明像素"
            );
        }

        let differing = empty
            .2
            .iter()
            .zip(full.2.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            differing > 72 * 72,
            "空桶与满桶应是两张不同图标（差异字节 {differing}）",
        );
    }

    /// `SHGSI_ICONLOCATION` 应能定位到图标资源并抽出目标像素的帧。
    #[test]
    fn stock_icon_location_extracts_requested_size() {
        let (w, h, rgba) =
            stock_icon_location(SIID_RECYCLER, 256).expect("回收站资源位置可抽取 256px");
        assert_eq!((w, h), (256, 256));
        assert_eq!(rgba.len(), 256 * 256 * 4);
    }

    /// 连续多次调用都应稳定成功（对应旧实现「首次偶发失败后被永久记为失败」的回归）。
    #[test]
    fn stock_icon_repeated_calls_stay_available() {
        for round in 0..4 {
            let out = stock_icon(SystemItem::RecycleBin { full: true }, 48);
            assert!(out.is_some(), "第 {round} 次取满桶图标失败");
        }
    }

    #[test]
    fn icon_worker_count_scales_with_cores_and_caps_at_eight() {
        assert_eq!(icon_workers_for(1), 2);
        assert_eq!(icon_workers_for(2), 2);
        assert_eq!(icon_workers_for(4), 4);
        assert_eq!(icon_workers_for(8), 8);
        assert_eq!(icon_workers_for(16), 8);
        assert_eq!(icon_workers_for(64), 8);
    }

    #[test]
    fn resize_uses_requested_size_and_preserves_alpha() {
        let mut rgba = vec![0u8; 64 * 64 * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[200, 40, 40, 255]);
        }
        let (w, h, out) = resize_rgba(64, 64, &rgba, 48, 48).unwrap();
        assert_eq!((w, h), (48, 48));
        assert_eq!(out.len(), 48 * 48 * 4);
        assert!(out.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
    }

    #[test]
    fn image_list_always_tries_highest_resolution_first() {
        // 取图顺序与目标尺寸无关：始终先要 256px，再逐级降级到 48/32/16。
        let order: Vec<u32> = image_list_candidates().iter().map(|(_, px)| *px).collect();
        assert_eq!(order, vec![256, 48, 32, 16]);
    }

    /// 构造 `w×h` 的透明帧，并在 `rect` 区域填充不透明像素。
    fn frame_with_content(w: u32, h: u32, rect: (u32, u32, u32, u32)) -> Vec<u8> {
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        let (rx, ry, rw, rh) = rect;
        for y in ry..(ry + rh).min(h) {
            for x in rx..(rx + rw).min(w) {
                let i = ((y * w + x) * 4) as usize;
                rgba[i..i + 4].copy_from_slice(&[200, 120, 40, 255]);
            }
        }
        rgba
    }

    #[test]
    fn normalize_crops_transparent_margins_and_centers_content() {
        // 64×64 帧里内容只有 20×10（四周都是透明边距）。
        let rgba = frame_with_content(64, 64, (2, 3, 20, 10));
        let (w, h, out) = normalize_shell_frame(64, 64, &rgba, 32).unwrap();
        assert_eq!((w, h), (32, 32));
        let bounds = alpha_bounds(w, h, &out).unwrap();
        // 长边撑满 32，短边等比 16，上下各留 8px 透明。
        assert_eq!((bounds.w, bounds.h), (32, 16));
        assert_eq!((bounds.x, bounds.y), (0, 8));
    }

    #[test]
    fn normalize_keeps_aspect_for_portrait_content() {
        let rgba = frame_with_content(64, 64, (40, 0, 10, 20));
        let (w, h, out) = normalize_shell_frame(64, 64, &rgba, 32).unwrap();
        assert_eq!((w, h), (32, 32));
        let bounds = alpha_bounds(w, h, &out).unwrap();
        assert_eq!((bounds.w, bounds.h), (16, 32));
        assert_eq!((bounds.x, bounds.y), (8, 0));
    }

    #[test]
    fn normalize_full_frame_matches_plain_resize() {
        let mut rgba = vec![0u8; 64 * 64 * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[10, 20, 30, 255]);
        }
        let plain = resize_rgba(64, 64, &rgba, 32, 32).unwrap();
        let normalized = normalize_shell_frame(64, 64, &rgba, 32).unwrap();
        assert_eq!(plain, normalized);
        let bounds = alpha_bounds(32, 32, &normalized.2).unwrap();
        assert_eq!((bounds.w, bounds.h), (32, 32));
    }

    #[test]
    fn normalize_handles_fully_transparent_frame() {
        let rgba = vec![0u8; 64 * 64 * 4];
        let (w, h, out) = normalize_shell_frame(64, 64, &rgba, 32).unwrap();
        assert_eq!((w, h), (32, 32));
        assert!(out.as_chunks::<4>().0.iter().all(|px| px[3] == 0));
    }

    #[test]
    fn thumbnail_decode_png() {
        let dir = std::env::temp_dir().join("deskneat_icon_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.png");
        let img = image::RgbaImage::from_pixel(64, 48, image::Rgba([10, 20, 30, 255]));
        img.save(&path).unwrap();
        let (w, h, rgba) = thumbnail(&path, 16).unwrap();
        assert!(w <= 16 && h <= 16);
        assert_eq!(rgba.len() as u32, w * h * 4);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
