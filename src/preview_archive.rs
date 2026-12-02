//! 压缩包清单预览：识别 zip / tar / 7z / rar 与 gz / bz2 / xz / zst（含 tar 复合后缀），
//! 在后台线程解析出条目树，UI 线程按需绘制可展开、收起的目录结构。
//!
//! 只列清单，不解压任何成员：zip 读中央目录、tar 读头部、7z/rar 读元数据，
//! 因此不存在路径穿越落盘的风险；越界路径仍会被显式标记，避免把恶意条目
//! 伪装成普通文件。全部解码器均为纯 Rust，不引入 C/C++ 依赖。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::ui::theme::Palette;
use crate::util;

/// 单次预览最多列出的压缩包条目数（超过后停止解析并标记截断）。
pub const MAX_ENTRIES: usize = 5000;
/// 树节点上限：自动补齐的父目录也会占节点，避免超长路径把内存撑爆。
pub const MAX_NODES: usize = 12_000;
/// 单个条目允许的最大路径层级，更深的路径折叠为根级条目并标记。
pub const MAX_DEPTH: usize = 32;
/// 解析时间预算：超大 tar 逐头扫描时避免后台线程长时间占用。
pub const TIME_BUDGET: Duration = Duration::from_secs(6);
/// RAR 解码需要整包读入内存，超过该体积不展开清单（UI 会给出明确提示）。
pub const RAR_MEMORY_LIMIT: u64 = 64 * 1024 * 1024;
/// 压缩流最多解出的字节数：只用于列清单，防止压缩炸弹让后台线程长时间工作。
pub const DECOMPRESS_LIMIT: u64 = 256 * 1024 * 1024;
/// 单条路径允许的最大字符数，超出截断并标记（避免恶意超长文件名撑爆内存）。
pub const MAX_NAME_CHARS: usize = 1024;

const F_SUSPICIOUS: u8 = 1 << 0;
const F_ENCRYPTED: u8 = 1 << 1;
const F_LOSSY: u8 = 1 << 2;
const F_LONG: u8 = 1 << 3;

/// 已支持的压缩格式（复合后缀按「一层压缩 + 内层 tar」归并为一种）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
    SevenZ,
    Rar,
    Gz,
    Bz2,
    Xz,
    Zst,
}

impl ArchiveFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::Tar => "TAR",
            Self::TarGz => "TAR.GZ",
            Self::TarBz2 => "TAR.BZ2",
            Self::TarXz => "TAR.XZ",
            Self::TarZst => "TAR.ZST",
            Self::SevenZ => "7Z",
            Self::Rar => "RAR",
            Self::Gz => "GZ",
            Self::Bz2 => "BZ2",
            Self::Xz => "XZ",
            Self::Zst => "ZST",
        }
    }
}

/// 清单中的一个条目（扁平的先序序列，`depth` 表示层级）。
#[derive(Clone, Debug)]
pub struct ArchiveNode {
    /// 路径中的最后一段名称。
    pub name: String,
    /// 归一化后的完整相对路径（`/` 分隔），用于悬停提示与复制。
    pub path: String,
    pub depth: usize,
    pub is_dir: bool,
    pub size: u64,
    /// 直接子项数量（目录显示用）。
    pub children: u32,
    pub suspicious: bool,
    pub encrypted: bool,
    pub lossy_name: bool,
    pub long_path: bool,
}

/// 一份压缩包清单。
#[derive(Clone, Debug)]
pub struct ArchiveListing {
    pub format: ArchiveFormat,
    pub nodes: Vec<ArchiveNode>,
    pub files: usize,
    pub dirs: usize,
    pub total_bytes: u64,
    pub truncated: bool,
    /// 一行附加说明（截断、加密、越界路径、非 UTF-8 等），没有则为空。
    pub note: Option<String>,
}

impl ArchiveListing {
    /// 摘要行：格式 · 文件/目录数 · 合计大小。
    pub fn summary(&self) -> String {
        crate::i18n::trf(
            "{} · {} 个文件 / {} 个目录 · 合计 {}",
            &[
                &self.format.label(),
                &self.files,
                &self.dirs,
                &util::format_size(self.total_bytes),
            ],
        )
    }

    /// 纯文本清单（供面板「复制全文」使用）。
    pub fn to_text(&self) -> String {
        let mut out = String::with_capacity(self.nodes.len() * 48);
        for n in &self.nodes {
            for _ in 0..n.depth {
                out.push_str("  ");
            }
            out.push_str(&n.name);
            if n.is_dir {
                out.push('/');
            } else if n.size > 0 {
                out.push_str("  ");
                out.push_str(&util::format_size(n.size));
            }
            out.push('\n');
        }
        if let Some(note) = &self.note {
            out.push_str("— ");
            out.push_str(note);
            out.push('\n');
        }
        out
    }
}

/// 树形展开状态：只记录展开的节点下标，数量远小于节点总数。
#[derive(Clone, Debug, Default)]
pub struct ArchiveTreeState {
    expanded: HashSet<u32>,
    initialized: bool,
}

impl ArchiveTreeState {
    fn ensure(&mut self, listing: &ArchiveListing) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        // 常见打包结构只有一个顶层目录：自动展开它，避免首屏只有一行。
        let root_count = listing.nodes.iter().take_while(|n| n.depth == 0).count();
        if root_count == 1 {
            if let Some(n) = listing.nodes.first() {
                if n.is_dir && n.children > 0 {
                    self.expanded.insert(0);
                }
            }
        }
    }

    fn is_expanded(&self, idx: usize) -> bool {
        self.expanded.contains(&(idx as u32))
    }

    fn toggle(&mut self, idx: usize) {
        let key = idx as u32;
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
    }
}

/// 判断路径是否应该走压缩包预览（含需要给出「暂不支持」提示的分卷命名）。
pub fn looks_like_archive(path: &Path) -> bool {
    detect(path).is_some() || unsupported_reason(path).is_some()
}

/// 按文件名识别支持的压缩格式；`.tar.gz`/`.tgz` 等复合后缀归并为单一格式。
pub fn detect(path: &Path) -> Option<ArchiveFormat> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    for (suffix, fmt) in [
        (".tar.gz", ArchiveFormat::TarGz),
        (".tgz", ArchiveFormat::TarGz),
        (".tar.bz2", ArchiveFormat::TarBz2),
        (".tbz2", ArchiveFormat::TarBz2),
        (".tbz", ArchiveFormat::TarBz2),
        (".tar.xz", ArchiveFormat::TarXz),
        (".txz", ArchiveFormat::TarXz),
        (".tar.zst", ArchiveFormat::TarZst),
        (".tzst", ArchiveFormat::TarZst),
    ] {
        if name.ends_with(suffix) {
            return Some(fmt);
        }
    }
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        // 与 zip 同容器：清单结构完全一致，直接按 ZIP 列。
        "zip" | "jar" | "war" | "apk" | "xpi" | "whl" | "epub" | "vsix" | "ipa" | "cbz" | "odt"
        | "ods" | "odp" => Some(ArchiveFormat::Zip),
        "tar" => Some(ArchiveFormat::Tar),
        "7z" => Some(ArchiveFormat::SevenZ),
        "rar" => Some(ArchiveFormat::Rar),
        "gz" => Some(ArchiveFormat::Gz),
        "bz2" => Some(ArchiveFormat::Bz2),
        "xz" => Some(ArchiveFormat::Xz),
        "zst" => Some(ArchiveFormat::Zst),
        _ => None,
    }
}

/// 压缩包相关但当前没有纯 Rust 解码器的后缀，返回明确原因而不是静默显示二进制。
pub fn unsupported_reason(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let numeric_split = |prefix: char| {
        ext.len() == 3 && ext.starts_with(prefix) && ext[1..].bytes().all(|b| b.is_ascii_digit())
    };
    if numeric_split('z') {
        return Some(
            crate::i18n::tr(
                "分卷 ZIP（.z01/.z02…）无法单独读取清单，请提供完整的 .zip 主卷或先合并分卷",
            )
            .into(),
        );
    }
    if numeric_split('r') {
        return Some(
            crate::i18n::tr("旧式分卷 RAR（.r00/.r01…）无法单独读取清单，请从 .rar 主卷开始预览")
                .into(),
        );
    }
    if ext == "001" {
        let stem = name.trim_end_matches(".001");
        if stem.ends_with(".7z") {
            return Some(
                crate::i18n::tr("分卷 7z（.7z.001…）需要合并全部分卷后才能列出清单").into(),
            );
        }
        if stem.ends_with(".zip") {
            return Some(
                crate::i18n::tr("分卷 ZIP（.zip.001…）需要合并全部分卷后才能列出清单").into(),
            );
        }
    }
    if name.ends_with(".tar.lzma") || ext == "tlz" || ext == "lzma" {
        return Some(
            crate::i18n::tr("暂不支持 .lzma / .tlz 清单预览（当前只接入 xz 容器解码器）").into(),
        );
    }
    None
}

/// 解析一个压缩包（同步执行，供后台线程与测试调用）。
pub fn build(path: &Path) -> Result<ArchiveListing, String> {
    if let Some(reason) = unsupported_reason(path) {
        return Err(reason);
    }
    let format = detect(path).ok_or_else(|| crate::i18n::tr("未识别的压缩格式").to_string())?;
    let mut b = Builder::new(format);
    match format {
        ArchiveFormat::Zip => read_zip(path, &mut b),
        ArchiveFormat::Tar => read_tar_file(path, &mut b),
        ArchiveFormat::TarGz => {
            read_tar_stream(capped(flate2::read::GzDecoder::new(open(path)?)), &mut b)
        }
        ArchiveFormat::TarBz2 => {
            read_tar_stream(capped(bzip2::read::BzDecoder::new(open(path)?)), &mut b)
        }
        ArchiveFormat::TarXz => read_tar_stream(capped(xz_reader(path)?), &mut b),
        ArchiveFormat::TarZst => read_tar_stream(capped(zstd_reader(path)?), &mut b),
        ArchiveFormat::SevenZ => read_7z(path, &mut b),
        ArchiveFormat::Rar => read_rar(path, &mut b),
        ArchiveFormat::Gz => sniff_single(
            path,
            capped(flate2::read::GzDecoder::new(open(path)?)),
            &mut b,
        ),
        ArchiveFormat::Bz2 => sniff_single(
            path,
            capped(bzip2::read::BzDecoder::new(open(path)?)),
            &mut b,
        ),
        ArchiveFormat::Xz => sniff_single(path, capped(xz_reader(path)?), &mut b),
        ArchiveFormat::Zst => sniff_single(path, capped(zstd_reader(path)?), &mut b),
    }?;
    Ok(b.finish())
}

/// 限制压缩流解出的总字节数，防止压缩炸弹让预览线程长时间解压。
struct CappedReader<R> {
    inner: R,
    remaining: u64,
}

impl<R: Read> Read for CappedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Err(std::io::Error::other(crate::i18n::trf(
                "解压数据超过 {} 的预览上限",
                &[&util::format_size(DECOMPRESS_LIMIT)],
            )));
        }
        let max = buf.len().min(self.remaining as usize);
        let n = self.inner.read(&mut buf[..max])?;
        self.remaining -= n as u64;
        Ok(n)
    }
}

fn capped<R: Read>(inner: R) -> CappedReader<R> {
    CappedReader {
        inner,
        remaining: DECOMPRESS_LIMIT,
    }
}

fn open(path: &Path) -> Result<File, String> {
    File::open(path).map_err(|e| crate::i18n::trf("无法打开文件：{}", &[&e]))
}

fn xz_reader(path: &Path) -> Result<lzma_rust2::XzReader<File>, String> {
    Ok(lzma_rust2::XzReader::new(open(path)?, true))
}

fn zstd_reader(
    path: &Path,
) -> Result<
    ruzstd::decoding::StreamingDecoder<std::io::BufReader<File>, ruzstd::decoding::FrameDecoder>,
    String,
> {
    let reader = std::io::BufReader::new(open(path)?);
    ruzstd::decoding::StreamingDecoder::new(reader)
        .map_err(|e| crate::i18n::trf("ZSTD 解析失败：{}", &[&format!("{e:?}")]))
}

// ---------------------------------------------------------------------------
// 各格式解析（只读元数据，不解压成员）
// ---------------------------------------------------------------------------

fn read_zip(path: &Path, b: &mut Builder) -> Result<(), String> {
    let mut ar = zip::ZipArchive::new(open(path)?).map_err(|e| {
        let extra = if zip_split_sibling(path) {
            crate::i18n::tr("；检测到同级 .z01 分卷，分卷 ZIP 无法只读取主卷清单")
        } else {
            ""
        };
        crate::i18n::trf("ZIP 解析失败：{}{}", &[&e, &extra])
    })?;
    let count = ar.len();
    for i in 0..count {
        if b.should_stop() {
            break;
        }
        let entry = match ar.by_index_raw(i) {
            Ok(entry) => entry,
            Err(e) => {
                b.push_note(crate::i18n::trf("ZIP 条目读取中断：{}", &[&e]));
                break;
            }
        };
        let name = entry.name().to_string();
        let lossy = name.contains('\u{FFFD}');
        b.add_text(
            &name,
            entry.is_dir(),
            entry.size(),
            entry.encrypted(),
            lossy,
        );
    }
    Ok(())
}

fn read_tar_file(path: &Path, b: &mut Builder) -> Result<(), String> {
    let mut ar = tar::Archive::new(open(path)?);
    let entries = ar
        .entries_with_seek()
        .map_err(|e| crate::i18n::trf("TAR 解析失败：{}", &[&e]))?;
    consume_tar(entries, b);
    Ok(())
}

fn read_tar_stream<R: Read>(reader: R, b: &mut Builder) -> Result<(), String> {
    let mut ar = tar::Archive::new(reader);
    match ar.entries() {
        Ok(entries) => {
            consume_tar(entries, b);
            Ok(())
        }
        Err(e) => Err(crate::i18n::trf("解压后的内容不是有效的 TAR：{}", &[&e])),
    }
}

fn consume_tar<R: Read>(entries: tar::Entries<'_, R>, b: &mut Builder) {
    for item in entries {
        if b.should_stop() {
            break;
        }
        match item {
            Ok(entry) => {
                let header = entry.header();
                let is_dir = header.entry_type().is_dir();
                let size = header.size().unwrap_or(0);
                let name = entry.path_bytes().into_owned();
                b.add_bytes(&name, is_dir, if is_dir { 0 } else { size }, false, false);
            }
            Err(e) => {
                b.push_note(crate::i18n::trf("TAR 读取中断：{}", &[&e]));
                break;
            }
        }
    }
}

fn read_7z(path: &Path, b: &mut Builder) -> Result<(), String> {
    let archive = sevenz_rust2::Archive::open(path).map_err(map_7z_error)?;
    for (i, entry) in archive.files.iter().enumerate() {
        if b.should_stop() {
            break;
        }
        let is_dir = entry.is_directory();
        b.add_text(
            &entry.name,
            is_dir,
            if is_dir { 0 } else { entry.size() },
            archive.is_file_encrypted(i),
            false,
        );
    }
    Ok(())
}

fn map_7z_error(e: sevenz_rust2::Error) -> String {
    match e {
        sevenz_rust2::Error::PasswordRequired => {
            crate::i18n::tr("7z 头部已加密，需要密码才能列出内容").into()
        }
        sevenz_rust2::Error::MaybeBadPassword(_) => {
            crate::i18n::tr("7z 已加密，空密码无法列出内容").into()
        }
        sevenz_rust2::Error::BadSignature(_) => {
            crate::i18n::tr("不是有效的 7z 文件（文件签名不匹配）").into()
        }
        sevenz_rust2::Error::UnsupportedVersion { major, minor } => {
            crate::i18n::trf("7z 版本 {}.{} 暂不支持", &[&major, &minor])
        }
        other => crate::i18n::trf("7z 解析失败：{}", &[&other]),
    }
}

fn read_rar(path: &Path, b: &mut Builder) -> Result<(), String> {
    let meta =
        std::fs::metadata(path).map_err(|e| crate::i18n::trf("无法读取文件信息：{}", &[&e]))?;
    if meta.len() > RAR_MEMORY_LIMIT {
        return Err(crate::i18n::trf(
            "RAR 体积 {}，超过清单预览上限 {}（RAR 解码需要整包读入内存），请用解压软件查看",
            &[
                &util::format_size(meta.len()),
                &util::format_size(RAR_MEMORY_LIMIT),
            ],
        ));
    }
    let data = std::fs::read(path).map_err(|e| crate::i18n::trf("读取 RAR 失败：{}", &[&e]))?;
    // 头部 CRC 不匹配但结构完整时仍值得列出清单（open_lenient 兜底）。
    let arc = match rar_codec::Archive::open(&data) {
        Ok(arc) => arc,
        Err(strict) => rar_codec::Archive::open_lenient(&data).map_err(|lenient| {
            let split = if rar_split_sibling(path) {
                crate::i18n::tr("；检测到分卷 RAR，需要全部分卷才能完整解析")
            } else {
                ""
            };
            crate::i18n::trf(
                "RAR 解析失败：{}（严格模式：{}）{}",
                &[&lenient, &strict, &split],
            )
        })?,
    };
    if arc.encrypted {
        return Err(crate::i18n::tr("RAR 头部已加密，需要密码才能列出内容").into());
    }
    for entry in arc.entries() {
        if b.should_stop() {
            break;
        }
        let is_dir = entry.kind == rar_codec::EntryKind::Directory;
        if entry.kind == rar_codec::EntryKind::Service {
            continue;
        }
        b.add_text(
            &entry.name,
            is_dir,
            if is_dir { 0 } else { entry.unpacked_size },
            entry.encrypted,
            false,
        );
    }
    if arc.multivolume {
        b.push_note(match arc.volume_number {
            Some(n) => crate::i18n::trf(
                "分卷 RAR：当前为第 {} 卷，可能缺少其他卷的条目",
                &[&(n + 1)],
            ),
            None => crate::i18n::tr("分卷 RAR：仅列出当前卷可见条目").into(),
        });
    }
    Ok(())
}

/// 单文件压缩（.gz/.bz2/.xz/.zst）：先嗅探解压前缀是否是 tar，是则按树列出，
/// 否则只显示一个单文件条目（名称优先取 gzip 头里的原始文件名）。
fn sniff_single<R: Read>(path: &Path, mut decoder: R, b: &mut Builder) -> Result<(), String> {
    let mut prefix = Vec::with_capacity(512);
    let mut buf = [0u8; 512];
    while prefix.len() < 512 {
        match decoder.read(&mut buf[..512 - prefix.len()]) {
            Ok(0) => break,
            Ok(n) => prefix.extend_from_slice(&buf[..n]),
            Err(e) => return Err(crate::i18n::trf("解压失败：{}", &[&e])),
        }
    }
    if is_tar_prefix(&prefix) {
        let reader = std::io::Cursor::new(prefix).chain(decoder);
        return read_tar_stream(reader, b);
    }
    let name = gzip_original_name(path)
        .or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| path.display().to_string());
    let size = if detect(path) == Some(ArchiveFormat::Gz) {
        gzip_isize(path).unwrap_or(0)
    } else {
        0
    };
    b.add_text(&name, false, size, false, false);
    b.push_note(crate::i18n::tr("单文件压缩，仅含 1 个文件").into());
    Ok(())
}

fn is_tar_prefix(prefix: &[u8]) -> bool {
    prefix.len() >= 262 && &prefix[257..262] == b"ustar"
}

fn gzip_original_name(path: &Path) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let mut head = [0u8; 1024];
    let n = f.read(&mut head).ok()?;
    let head = &head[..n];
    if head.len() < 10 || head[0] != 0x1f || head[1] != 0x8b {
        return None;
    }
    let flags = head[3];
    let mut i = 10usize;
    if flags & 0x04 != 0 {
        let xlen = u16::from_le_bytes([*head.get(i)?, *head.get(i + 1)?]) as usize;
        i = i.checked_add(2 + xlen)?;
    }
    if flags & 0x08 == 0 {
        return None;
    }
    let start = i;
    while *head.get(i)? != 0 {
        i += 1;
    }
    let raw = &head[start..i];
    if raw.is_empty() {
        None
    } else if let Ok(s) = std::str::from_utf8(raw) {
        Some(s.to_string())
    } else {
        Some(String::from_utf8_lossy(raw).into_owned())
    }
}

fn gzip_isize(path: &Path) -> Option<u64> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len < 18 {
        return None;
    }
    f.seek(SeekFrom::End(-4)).ok()?;
    let mut tail = [0u8; 4];
    f.read_exact(&mut tail).ok()?;
    Some(u32::from_le_bytes(tail) as u64)
}

fn zip_split_sibling(path: &Path) -> bool {
    let (Some(parent), Some(stem)) = (path.parent(), path.file_stem()) else {
        return false;
    };
    parent
        .join(format!("{}.z01", stem.to_string_lossy()))
        .exists()
}

fn rar_split_sibling(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if let Some(pos) = name.find(".part") {
        let rest = &name[pos + 5..];
        if let Some(num) = rest.split('.').next() {
            if let Ok(n) = num.parse::<u32>() {
                let next = format!("{}.part{}.rar", &name[..pos], n + 1);
                return parent.join(next).exists() || n > 1;
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// 树构建
// ---------------------------------------------------------------------------

struct RawNode {
    name: String,
    path: String,
    is_dir: bool,
    size: u64,
    flags: u8,
    children: Vec<usize>,
}

struct Builder {
    format: ArchiveFormat,
    started: Instant,
    nodes: Vec<RawNode>,
    roots: Vec<usize>,
    index: HashMap<String, usize>,
    entries: usize,
    files: usize,
    dirs: usize,
    total_bytes: u64,
    truncated: bool,
    encrypted: usize,
    suspicious: usize,
    lossy: usize,
    long_names: usize,
    duplicates: usize,
    notes: Vec<String>,
}

impl Builder {
    fn new(format: ArchiveFormat) -> Self {
        Self {
            format,
            started: Instant::now(),
            nodes: Vec::new(),
            roots: Vec::new(),
            index: HashMap::new(),
            entries: 0,
            files: 0,
            dirs: 0,
            total_bytes: 0,
            truncated: false,
            encrypted: 0,
            suspicious: 0,
            lossy: 0,
            long_names: 0,
            duplicates: 0,
            notes: Vec::new(),
        }
    }

    fn should_stop(&mut self) -> bool {
        if self.entries >= MAX_ENTRIES || self.nodes.len() >= MAX_NODES {
            self.truncated = true;
            return true;
        }
        if self.started.elapsed() > TIME_BUDGET {
            self.truncated = true;
            self.push_note(crate::i18n::tr("解析超过 6 秒，已停止继续读取").into());
            return true;
        }
        false
    }

    fn push_note(&mut self, note: String) {
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }

    fn add_bytes(&mut self, raw: &[u8], is_dir: bool, size: u64, encrypted: bool, lossy: bool) {
        let (text, bad_utf8) = match std::str::from_utf8(raw) {
            Ok(s) => (s.to_string(), false),
            Err(_) => (String::from_utf8_lossy(raw).into_owned(), true),
        };
        self.add_text(&text, is_dir, size, encrypted, lossy || bad_utf8);
    }

    fn add_text(&mut self, raw: &str, is_dir: bool, size: u64, encrypted: bool, lossy: bool) {
        if self.should_stop() {
            return;
        }
        // 某些解码器（如 RAR 的本地 ANSI 名称）在内部已做有损转换，
        // 这里通过替换字符兜底识别，保证「非 UTF-8」提示不会漏掉。
        let lossy = lossy || raw.contains('\u{FFFD}');
        self.entries += 1;
        if encrypted {
            self.encrypted += 1;
        }
        if lossy {
            self.lossy += 1;
        }
        let (raw, long_path) = clamp_name(raw);
        if long_path {
            self.long_names += 1;
        }
        let parsed = parse_name(&raw);
        if parsed.components.is_empty() {
            return;
        }
        let mut flags = 0u8;
        if encrypted {
            flags |= F_ENCRYPTED;
        }
        if lossy {
            flags |= F_LOSSY;
        }
        if long_path {
            flags |= F_LONG;
        }
        if parsed.suspicious || parsed.too_deep {
            flags |= F_SUSPICIOUS;
            self.suspicious += 1;
            // 越界/绝对/过深的路径不参与建树，折叠为根级条目原样展示，
            // 既保留信息又避免伪造出的层级误导用户。
            let display = display_name(&raw);
            if self.nodes.len() >= MAX_NODES {
                self.truncated = true;
                return;
            }
            let idx = self.nodes.len();
            self.nodes.push(RawNode {
                name: display.clone(),
                path: display,
                is_dir,
                size: if is_dir { 0 } else { size },
                flags,
                children: Vec::new(),
            });
            self.roots.push(idx);
            if is_dir {
                self.dirs += 1;
            } else {
                self.files += 1;
                self.total_bytes = self.total_bytes.saturating_add(size);
            }
            return;
        }

        let comps = &parsed.components;
        let mut parent: Option<usize> = None;
        for (i, comp) in comps.iter().enumerate() {
            let last = i + 1 == comps.len();
            let full = comps[..=i].join("/");
            if !last {
                let idx = match self.index.get(&full).copied() {
                    Some(idx) => idx,
                    None => match self.push_node(parent, comp.clone(), full, true, 0, 0) {
                        Some(idx) => idx,
                        None => return,
                    },
                };
                parent = Some(idx);
                continue;
            }
            if let Some(&existing) = self.index.get(&full) {
                // 目录条目在文件之后出现时只是重复声明，不算结构性重复。
                self.nodes[existing].flags |= flags;
                if !(self.nodes[existing].is_dir && is_dir) {
                    self.duplicates += 1;
                }
                return;
            }
            self.push_node(
                parent,
                comp.clone(),
                full,
                is_dir,
                if is_dir { 0 } else { size },
                flags,
            );
        }
    }

    fn push_node(
        &mut self,
        parent: Option<usize>,
        name: String,
        path: String,
        is_dir: bool,
        size: u64,
        flags: u8,
    ) -> Option<usize> {
        if self.nodes.len() >= MAX_NODES {
            self.truncated = true;
            return None;
        }
        let idx = self.nodes.len();
        self.nodes.push(RawNode {
            name,
            path: path.clone(),
            is_dir,
            size,
            flags,
            children: Vec::new(),
        });
        match parent {
            Some(p) => self.nodes[p].children.push(idx),
            None => self.roots.push(idx),
        }
        self.index.insert(path, idx);
        if is_dir {
            self.dirs += 1;
        } else {
            self.files += 1;
            self.total_bytes = self.total_bytes.saturating_add(size);
        }
        Some(idx)
    }

    fn finish(mut self) -> ArchiveListing {
        sort_children(&mut self.nodes, &mut self.roots);
        let mut nodes = Vec::with_capacity(self.nodes.len());
        flatten(&self.nodes, &self.roots, 0, &mut nodes);

        if self.truncated {
            self.push_note(crate::i18n::trf(
                "已截断：仅列出前 {} 项（上限 {} 项 / 单次解析 6 秒）",
                &[&self.entries, &MAX_ENTRIES],
            ));
        }
        if self.suspicious > 0 {
            self.push_note(crate::i18n::trf(
                "{} 个条目包含越界或绝对路径，已折叠为根级条目并标记",
                &[&self.suspicious],
            ));
        }
        if self.lossy > 0 {
            self.push_note(crate::i18n::trf(
                "{} 个文件名不是 UTF-8，已按替换字符显示",
                &[&self.lossy],
            ));
        }
        if self.encrypted > 0 {
            self.push_note(crate::i18n::trf(
                "{} 个条目已加密，只能看到名称",
                &[&self.encrypted],
            ));
        }
        if self.duplicates > 0 {
            self.push_note(crate::i18n::trf(
                "{} 个重复路径条目已跳过",
                &[&self.duplicates],
            ));
        }
        if self.long_names > 0 {
            self.push_note(crate::i18n::trf(
                "{} 个超长路径已截断为 {} 个字符显示",
                &[&self.long_names, &MAX_NAME_CHARS],
            ));
        }
        ArchiveListing {
            format: self.format,
            nodes,
            files: self.files,
            dirs: self.dirs,
            total_bytes: self.total_bytes,
            truncated: self.truncated,
            note: (!self.notes.is_empty()).then(|| self.notes.join("；")),
        }
    }
}

struct ParsedName {
    components: Vec<String>,
    suspicious: bool,
    too_deep: bool,
}

/// 归一化压缩包内路径：统一 `/`、去掉 `.`、识别绝对路径与 `..`。
fn parse_name(raw: &str) -> ParsedName {
    let mut text = raw.replace('\\', "/");
    if let Some(pos) = text.find('\0') {
        text.truncate(pos);
    }
    let mut suspicious = false;
    let bytes = text.as_bytes();
    if text.starts_with('/') || (bytes.len() >= 2 && bytes[1] == b':') {
        suspicious = true;
    }
    let mut components: Vec<String> = Vec::new();
    for part in text.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            suspicious = true;
            components.push(part.to_string());
            continue;
        }
        components.push(part.to_string());
    }
    let too_deep = components.len() > MAX_DEPTH;
    ParsedName {
        components,
        suspicious,
        too_deep,
    }
}

fn display_name(raw: &str) -> String {
    let text = raw.replace('\\', "/");
    match text.find('\0') {
        Some(pos) => crate::i18n::trf("{}（含 NUL 截断）", &[&&text[..pos]]),
        None => text,
    }
}

/// 超长条目名只保留前 `MAX_NAME_CHARS` 个字符，防止恶意文件名撑爆内存。
fn clamp_name(raw: &str) -> (std::borrow::Cow<'_, str>, bool) {
    if raw.chars().count() <= MAX_NAME_CHARS {
        return (std::borrow::Cow::Borrowed(raw), false);
    }
    let mut out: String = raw.chars().take(MAX_NAME_CHARS).collect();
    out.push('…');
    (std::borrow::Cow::Owned(out), true)
}

fn sort_children(nodes: &mut [RawNode], list: &mut [usize]) {
    list.sort_by(|&a, &b| {
        let (a, b) = (&nodes[a], &nodes[b]);
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    for &idx in list.iter() {
        let mut children = std::mem::take(&mut nodes[idx].children);
        sort_children(nodes, &mut children);
        nodes[idx].children = children;
    }
}

fn flatten(nodes: &[RawNode], list: &[usize], depth: usize, out: &mut Vec<ArchiveNode>) {
    for &idx in list {
        let n = &nodes[idx];
        out.push(ArchiveNode {
            name: n.name.clone(),
            path: n.path.clone(),
            depth,
            is_dir: n.is_dir,
            size: n.size,
            children: n.children.len() as u32,
            suspicious: n.flags & F_SUSPICIOUS != 0,
            encrypted: n.flags & F_ENCRYPTED != 0,
            lossy_name: n.flags & F_LOSSY != 0,
            long_path: n.flags & F_LONG != 0,
        });
        flatten(nodes, &n.children, depth + 1, out);
    }
}

// ---------------------------------------------------------------------------
// 树形绘制
// ---------------------------------------------------------------------------

/// 在当前面板里绘制可展开/收起的条目树，超长时在 `max_height` 内滚动。
pub fn draw_tree(
    ui: &mut egui::Ui,
    listing: &ArchiveListing,
    state: &mut ArchiveTreeState,
    k: f32,
    pal: &Palette,
    max_height: f32,
) -> f32 {
    state.ensure(listing);
    let visible = visible_rows(listing, state);
    let row_h = (20.0 * k).max(14.0);
    let indent = 14.0 * k;
    let out = egui::ScrollArea::vertical()
        .auto_shrink([false, true])
        .max_height(max_height)
        .show_rows(ui, row_h, visible.len(), |ui, range| {
            for row in range {
                let idx = visible[row];
                let node = &listing.nodes[idx];
                let mut toggle = false;
                ui.horizontal(|ui| {
                    ui.add_space(node.depth as f32 * indent);
                    if node.is_dir && node.children > 0 {
                        if arrow_button(ui, state.is_expanded(idx), k, pal.text_dim) {
                            toggle = true;
                        }
                    } else {
                        // 占位与箭头同宽（同一布局方式），保证同级文件名与目录名左对齐。
                        let _ = ui
                            .allocate_exact_size(egui::Vec2::splat(14.0 * k), egui::Sense::hover());
                    }
                    let name_color = if node.is_dir {
                        pal.text
                    } else {
                        pal.text_muted
                    };
                    let mut text = node.name.clone();
                    if node.encrypted {
                        text.push_str(crate::i18n::tr("  · 加密"));
                    }
                    if node.suspicious {
                        text.push_str(crate::i18n::tr("  · 越界路径"));
                    }
                    if node.long_path {
                        text.push_str(crate::i18n::tr("  · 超长"));
                    }
                    let label = egui::Label::new(
                        egui::RichText::new(text).size(12.5 * k).color(name_color),
                    )
                    .truncate();
                    let resp = ui.add(label);
                    let resp = resp.on_hover_text(&node.path);
                    if node.is_dir && resp.clicked() {
                        toggle = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let tail = if node.is_dir {
                            crate::i18n::trf("{} 项", &[&node.children])
                        } else {
                            util::format_size(node.size)
                        };
                        ui.label(egui::RichText::new(tail).size(11.0 * k).color(pal.text_dim));
                    });
                });
                if toggle {
                    state.toggle(idx);
                }
            }
        });
    // 清单的自然高度：调用方据此把窗口收缩到贴合内容（受最大高度约束）。
    out.content_size.y
}

/// 目录展开指示三角（自绘：内嵌字体没有 `▾`/`▸` 字形，用文字会显示为空白）。
///
/// 固定占位 14pt，与文件行的空白占位一致，保证同级目录名与文件名左对齐。
fn arrow_button(ui: &mut egui::Ui, expanded: bool, k: f32, color: egui::Color32) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::Vec2::splat(14.0 * k), egui::Sense::click());
    let c = rect.center();
    let r = 3.6 * k;
    let pts = if expanded {
        vec![
            c + egui::vec2(-r, -r * 0.55),
            c + egui::vec2(r, -r * 0.55),
            c + egui::vec2(0.0, r * 0.85),
        ]
    } else {
        vec![
            c + egui::vec2(-r * 0.55, -r),
            c + egui::vec2(-r * 0.55, r),
            c + egui::vec2(r * 0.85, 0.0),
        ]
    };
    ui.painter()
        .add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
    resp.clicked()
}

fn visible_rows(listing: &ArchiveListing, state: &ArchiveTreeState) -> Vec<usize> {
    let mut visible = Vec::with_capacity(listing.nodes.len());
    let mut skip_depth: Option<usize> = None;
    for (idx, node) in listing.nodes.iter().enumerate() {
        if let Some(d) = skip_depth {
            if node.depth > d {
                continue;
            }
            skip_depth = None;
        }
        visible.push(idx);
        if node.is_dir && node.children > 0 && !state.is_expanded(idx) {
            skip_depth = Some(node.depth);
        }
    }
    visible
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;

    fn temp_path(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("deskneat-preview-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        dir.join(name)
    }

    fn zip_fixture(name: &str) -> PathBuf {
        let path = temp_path(name);
        let file = File::create(&path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zw.start_file("docs/a.txt", opts).unwrap();
        zw.write_all(b"hello").unwrap();
        zw.start_file("docs/sub/b.txt", opts).unwrap();
        zw.write_all(b"world").unwrap();
        zw.add_directory("empty/", opts).unwrap();
        zw.start_file("root.txt", opts).unwrap();
        zw.write_all(b"root").unwrap();
        zw.finish().unwrap();
        path
    }

    fn tar_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut out);
            for (name, data) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, name, *data).unwrap();
            }
            builder.finish().unwrap();
        }
        out
    }

    #[test]
    fn detects_formats_and_compound_suffixes() {
        let cases = [
            ("a.zip", ArchiveFormat::Zip),
            ("a.jar", ArchiveFormat::Zip),
            ("a.tar", ArchiveFormat::Tar),
            ("a.tar.gz", ArchiveFormat::TarGz),
            ("a.tgz", ArchiveFormat::TarGz),
            ("a.tar.bz2", ArchiveFormat::TarBz2),
            ("a.tbz2", ArchiveFormat::TarBz2),
            ("a.tar.xz", ArchiveFormat::TarXz),
            ("a.txz", ArchiveFormat::TarXz),
            ("a.tar.zst", ArchiveFormat::TarZst),
            ("a.tzst", ArchiveFormat::TarZst),
            ("a.7z", ArchiveFormat::SevenZ),
            ("a.rar", ArchiveFormat::Rar),
            ("a.gz", ArchiveFormat::Gz),
            ("a.bz2", ArchiveFormat::Bz2),
            ("a.xz", ArchiveFormat::Xz),
            ("a.zst", ArchiveFormat::Zst),
        ];
        for (name, want) in cases {
            assert_eq!(detect(Path::new(name)), Some(want), "{name}");
        }
        assert_eq!(detect(Path::new("a.txt")), None);
        assert!(unsupported_reason(Path::new("a.z01")).is_some());
        assert!(unsupported_reason(Path::new("a.7z.001")).is_some());
        assert!(unsupported_reason(Path::new("a.zip.001")).is_some());
    }

    #[test]
    fn normalizes_hostile_paths() {
        let p = parse_name("../evil.txt");
        assert!(p.suspicious);
        assert_eq!(p.components, vec!["..", "evil.txt"]);
        assert!(parse_name("/abs/x").suspicious);
        assert!(parse_name("C:\\Windows\\x").suspicious);
        let p = parse_name("a\\b//c/./d/");
        assert!(!p.suspicious);
        assert_eq!(p.components, vec!["a", "b", "c", "d"]);
        assert!(parse_name("x\0y").components == vec!["x"]);
        let deep = (0..MAX_DEPTH + 2)
            .map(|i| format!("d{i}"))
            .collect::<Vec<_>>()
            .join("/");
        assert!(parse_name(&deep).too_deep);
    }

    #[test]
    fn builds_sorted_tree_with_implied_dirs() {
        let mut b = Builder::new(ArchiveFormat::Zip);
        b.add_text("docs/sub/b.txt", false, 10, false, false);
        b.add_text("docs/a.txt", false, 5, true, false);
        b.add_text("root.txt", false, 1, false, false);
        b.add_text("docs", true, 0, false, false);
        let listing = b.finish();
        let names: Vec<(&str, usize)> = listing
            .nodes
            .iter()
            .map(|n| (n.name.as_str(), n.depth))
            .collect();
        // 目录优先：docs 在前，其子项按「目录优先 + 名称」排序（sub 在 a.txt 前）。
        assert_eq!(
            names,
            vec![
                ("docs", 0),
                ("sub", 1),
                ("b.txt", 2),
                ("a.txt", 1),
                ("root.txt", 0)
            ]
        );
        assert_eq!(listing.files, 3);
        assert_eq!(listing.dirs, 2);
        assert_eq!(listing.total_bytes, 16);
        assert!(listing
            .nodes
            .iter()
            .any(|n| n.name == "a.txt" && n.encrypted));
        // 显式目录条目在文件之后出现，不应被误报为重复路径。
        assert!(!listing.note.as_deref().unwrap_or("").contains("重复路径"));
        assert!(listing.note.is_some());
    }

    #[test]
    fn caps_entries_and_marks_truncated() {
        let mut b = Builder::new(ArchiveFormat::Zip);
        for i in 0..MAX_ENTRIES + 20 {
            b.add_text(&format!("f{i}.txt"), false, 1, false, false);
        }
        let listing = b.finish();
        assert!(listing.truncated);
        assert!(listing.nodes.len() <= MAX_ENTRIES);
    }

    #[test]
    fn clamps_pathological_long_names() {
        let long = format!("{}.txt", "a".repeat(MAX_NAME_CHARS * 2));
        let mut b = Builder::new(ArchiveFormat::Zip);
        b.add_text(&long, false, 1, false, false);
        let listing = b.finish();
        assert_eq!(listing.nodes.len(), 1);
        assert!(listing.nodes[0].name.chars().count() <= MAX_NAME_CHARS + 1);
        assert!(listing.nodes[0].long_path);
        assert!(listing.note.as_deref().unwrap_or("").contains("超长路径"));
    }

    #[test]
    fn reads_zip_listing() {
        let path = zip_fixture("plain.zip");
        let listing = build(&path).unwrap();
        assert_eq!(listing.format, ArchiveFormat::Zip);
        assert!(listing
            .nodes
            .iter()
            .any(|n| n.name == "a.txt" && n.depth == 1));
        assert!(listing.nodes.iter().any(|n| n.name == "empty" && n.is_dir));
        assert_eq!(listing.files, 3);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn reads_tar_listing_and_sniffs_gzip_tar() {
        let tar = tar_bytes(&[("pkg/x.txt", b"x"), ("pkg/y/z.txt", b"z")]);
        let plain = temp_path("plain.tar");
        std::fs::write(&plain, &tar).unwrap();
        let listing = build(&plain).unwrap();
        assert_eq!(listing.format, ArchiveFormat::Tar);
        assert_eq!(listing.files, 2);
        assert_eq!(listing.dirs, 2);

        let gz_path = temp_path("wrapped.tar.gz");
        {
            let f = File::create(&gz_path).unwrap();
            let mut enc = flate2::write::GzEncoder::new(f, flate2::Compression::fast());
            enc.write_all(&tar).unwrap();
            enc.finish().unwrap();
        }
        let listing = build(&gz_path).unwrap();
        assert_eq!(listing.format, ArchiveFormat::TarGz);
        assert_eq!(listing.files, 2);

        // 普通 .gz（非 tar）：显示单个条目，名称来自 gzip 头。
        let one = temp_path("single.gz");
        {
            let f = File::create(&one).unwrap();
            let mut enc = flate2::GzBuilder::new()
                .filename("inner.txt")
                .write(f, flate2::Compression::fast());
            enc.write_all(b"payload").unwrap();
            enc.finish().unwrap();
        }
        let listing = build(&one).unwrap();
        assert_eq!(listing.format, ArchiveFormat::Gz);
        assert_eq!(listing.nodes.len(), 1);
        assert_eq!(listing.nodes[0].name, "inner.txt");
        assert!(listing.note.as_deref().unwrap_or("").contains("单文件压缩"));

        std::fs::remove_file(plain).ok();
        std::fs::remove_file(gz_path).ok();
        std::fs::remove_file(one).ok();
    }

    #[test]
    fn corrupt_archive_reports_error() {
        let path = temp_path("broken.zip");
        std::fs::write(&path, b"not a zip at all").unwrap();
        let err = build(&path).unwrap_err();
        assert!(err.contains("ZIP 解析失败"), "{err}");
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn replacement_char_names_count_as_lossy() {
        // RAR 的本地 ANSI 名称在解码器内部已被替换为 U+FFFD，同样要给出非 UTF-8 提示。
        let mut b = Builder::new(ArchiveFormat::Rar);
        b.add_text("KAKKA\u{FFFD}0306/a.txt", false, 1, false, false);
        let listing = b.finish();
        assert!(listing.nodes.iter().any(|n| n.lossy_name));
        assert!(listing.note.as_deref().unwrap_or("").contains("不是 UTF-8"));
    }

    #[test]
    fn visibility_skips_collapsed_subtree() {
        let mut b = Builder::new(ArchiveFormat::Zip);
        b.add_text("a/1.txt", false, 1, false, false);
        b.add_text("a/b/2.txt", false, 1, false, false);
        b.add_text("c.txt", false, 1, false, false);
        let listing = b.finish();
        let mut state = ArchiveTreeState::default();
        state.ensure(&listing);
        // 单根目录自动展开；子目录 b 默认收起，2.txt 被隐藏。
        assert_eq!(visible_rows(&listing, &state), vec![0, 1, 3, 4]);
        state.toggle(0);
        assert_eq!(visible_rows(&listing, &state), vec![0, 4]);
    }
}
