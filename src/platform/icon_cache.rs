//! 启动台图标的磁盘缓存。
//!
//! 目标：冷启动首次打开启动台时不再逐个等 shell 提取。缓存只服务启动台
//! （桌面图标与盒内图标保持原有链路），因为启动台一次要 145 项且是可预取的静态集合。
//!
//! 目录：`%LOCALAPPDATA%\DeskKeeper\icon-cache\`，每项一个 `<sha256>.png`。
//! 文件名是「缓存键」的哈希，键里包含所有会改变最终像素的输入，因此读取时只要
//! 用当前输入重算键就能判断命中；键不匹配就是未命中，绝不会返回过期图标。
//!
//! 键定义（`\n` 连接后做 SHA-256，取完整 64 位十六进制做文件名）：
//!
//! ```text
//! deskkeeper-icon-cache:v1:<crate version>
//! lnk=<快捷方式路径，小写>
//! lnk_mtime_ns=<快捷方式 mtime（Unix 纳秒）>
//! lnk_size=<快捷方式字节数>
//! target=<解析出的目标路径，小写；无目标写 ->
//! target_mtime_ns=<目标 mtime；缺失写 0>
//! target_size=<目标字节数；缺失写 0>
//! icon=<图标位置（含索引），小写；无覆盖写 ->
//! icon_mtime_ns=<图标文件 mtime；缺失写 0>
//! icon_size=<图标文件字节数；缺失写 0>
//! px=<请求的物理像素>
//! dpi_permille=<DPI 缩放档，千分比>
//! ```
//!
//! 写入用「同目录临时文件 + rename」：崩溃只会留下 `.tmp-*`（启动清理时删除），
//! 不会留下半个 PNG。读取解码失败的文件会被静默删除并按未命中重建。
//!
//! 容量：最多 [`MAX_FILES`] 个文件 / [`MAX_BYTES`] 字节，超出按文件 mtime（读取时
//! 刷新，即 LRU）从旧到新清理。目录不可写时 `cache()` 返回 `None`，调用方直接走
//! 原有提取路径。

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

/// 缓存格式/管线版本：图标归一化或键定义变化时必须 +1，让旧缓存整体失效。
pub const PIPELINE_VERSION: u32 = 1;

/// 文件数上限。
pub const MAX_FILES: usize = 4096;
/// 总字节上限（48px/72px PNG 每项约 3–10KB，64MB 足够容纳多种 DPI 档）。
pub const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// 一次图标请求里影响像素的输入。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheInputs {
    /// 快捷方式（`.lnk` / `.url`）路径。
    pub shortcut: PathBuf,
    /// `.lnk` 解析出的目标；UWP/协议入口为 `None`。
    pub target: Option<PathBuf>,
    /// `.lnk` 里覆盖的图标位置（文件 + 索引），没有覆盖时为 `None`。
    pub icon: Option<(PathBuf, i32)>,
    /// 请求的物理像素。
    pub px: u32,
    /// DPI 缩放档（千分比）。
    pub dpi_permille: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheKey {
    /// 缓存文件名（不含 `.png`）。
    pub hash: String,
    /// 可读的键内容（写入清单，便于排查）。
    pub spec: String,
    /// 快捷方式路径（小写），清单用来做失效清理。
    pub shortcut: String,
}

impl CacheKey {
    pub fn file_name(&self) -> String {
        format!("{}.png", self.hash)
    }
}

fn meta_of(path: &Path) -> (u128, u64) {
    match fs::metadata(path) {
        Ok(meta) => {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            (mtime, meta.len())
        }
        Err(_) => (0, 0),
    }
}

fn lower(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// 按当前输入计算缓存键。
pub fn key_for(inputs: &CacheInputs) -> CacheKey {
    let (lnk_mtime, lnk_size) = meta_of(&inputs.shortcut);
    let (target_mtime, target_size) = inputs.target.as_deref().map_or((0, 0), meta_of);
    let (icon_mtime, icon_size) = inputs
        .icon
        .as_ref()
        .map_or((0, 0), |(path, _)| meta_of(path));
    let icon_spec = inputs.icon.as_ref().map_or_else(
        || "-".to_string(),
        |(path, index)| format!("{},{}", lower(path), index),
    );
    let spec = format!(
        "deskkeeper-icon-cache:v{}.{}:{}\n\
         lnk={}\nlnk_mtime_ns={lnk_mtime}\nlnk_size={lnk_size}\n\
         target={}\ntarget_mtime_ns={target_mtime}\ntarget_size={target_size}\n\
         icon={icon_spec}\nicon_mtime_ns={icon_mtime}\nicon_size={icon_size}\n\
         px={}\ndpi_permille={}",
        PIPELINE_VERSION,
        env!("CARGO_PKG_VERSION"),
        env!("CARGO_PKG_VERSION"),
        lower(&inputs.shortcut),
        inputs.target.as_deref().map_or_else(|| "-".into(), lower),
        inputs.px,
        inputs.dpi_permille,
    );
    let mut hasher = Sha256::new();
    hasher.update(spec.as_bytes());
    CacheKey {
        hash: format!("{:x}", hasher.finalize()),
        spec,
        shortcut: lower(&inputs.shortcut),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub writes: u64,
    pub read_sum_us: u64,
    pub read_max_us: u64,
    pub write_sum_us: u64,
    pub write_max_us: u64,
}

static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static WRITES: AtomicU64 = AtomicU64::new(0);
static READ_SUM: AtomicU64 = AtomicU64::new(0);
static READ_MAX: AtomicU64 = AtomicU64::new(0);
static WRITE_SUM: AtomicU64 = AtomicU64::new(0);
static WRITE_MAX: AtomicU64 = AtomicU64::new(0);

pub fn stats() -> CacheStats {
    CacheStats {
        hits: HITS.load(Ordering::Relaxed),
        misses: MISSES.load(Ordering::Relaxed),
        writes: WRITES.load(Ordering::Relaxed),
        read_sum_us: READ_SUM.load(Ordering::Relaxed),
        read_max_us: READ_MAX.load(Ordering::Relaxed),
        write_sum_us: WRITE_SUM.load(Ordering::Relaxed),
        write_max_us: WRITE_MAX.load(Ordering::Relaxed),
    }
}

pub fn reset_stats() {
    for counter in [
        &HITS, &MISSES, &WRITES, &READ_SUM, &READ_MAX, &WRITE_SUM, &WRITE_MAX,
    ] {
        counter.store(0, Ordering::Relaxed);
    }
}

fn record_read(hit: bool, elapsed: Duration) {
    if hit {
        HITS.fetch_add(1, Ordering::Relaxed);
    } else {
        MISSES.fetch_add(1, Ordering::Relaxed);
    }
    let us = elapsed.as_micros() as u64;
    READ_SUM.fetch_add(us, Ordering::Relaxed);
    READ_MAX.fetch_max(us, Ordering::Relaxed);
}

fn record_write(elapsed: Duration) {
    WRITES.fetch_add(1, Ordering::Relaxed);
    let us = elapsed.as_micros() as u64;
    WRITE_SUM.fetch_add(us, Ordering::Relaxed);
    WRITE_MAX.fetch_max(us, Ordering::Relaxed);
}

/// 缓存目录：`%LOCALAPPDATA%\DeskKeeper\icon-cache`。
pub fn default_dir() -> PathBuf {
    crate::util::data_dir().join("icon-cache")
}

/// 进程级缓存实例；目录不可写时返回 `None`（调用方退回原有提取路径）。
pub fn cache() -> Option<&'static IconCache> {
    static CACHE: OnceLock<Option<IconCache>> = OnceLock::new();
    CACHE
        .get_or_init(|| match IconCache::open(default_dir()) {
            Ok(cache) => {
                log::info!("图标磁盘缓存：{}", cache.dir.display());
                Some(cache)
            }
            Err(e) => {
                log::warn!("图标磁盘缓存不可用（{e}），退回逐项提取");
                None
            }
        })
        .as_ref()
}

/// 启动后调用一次：后台做一次清理（临时文件、失效条目、容量）。
pub fn start_maintenance() {
    let Some(cache) = cache() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("icon-cache-maint".into())
        .spawn(move || {
            let t0 = Instant::now();
            let removed = cache.cleanup();
            cache.enforce_limits();
            log::info!(
                "图标磁盘缓存清理完成：删除 {removed} 项，{:.1}ms，{} 个文件 / {}",
                t0.elapsed().as_secs_f64() * 1000.0,
                cache.stats().0,
                crate::util::format_size(cache.stats().1)
            );
        });
}

/// 磁盘缓存。
pub struct IconCache {
    dir: PathBuf,
    manifest: PathBuf,
    max_files: usize,
    max_bytes: u64,
    /// 清单内存副本（哈希 → (快捷方式路径, 键内容)）与写入串行化。
    index: Mutex<HashMap<String, (String, String)>>,
    writes: AtomicU64,
    tmp_seq: AtomicU64,
}

impl IconCache {
    pub fn open(dir: PathBuf) -> std::io::Result<Self> {
        Self::open_with_limits(dir, MAX_FILES, MAX_BYTES)
    }

    pub fn open_with_limits(
        dir: PathBuf,
        max_files: usize,
        max_bytes: u64,
    ) -> std::io::Result<Self> {
        fs::create_dir_all(&dir)?;
        // 显式探测可写性：目录存在但只读/磁盘满时这里就会失败，后续不再尝试写入。
        let probe = dir.join(".write-probe");
        fs::write(&probe, b"ok")?;
        let _ = fs::remove_file(&probe);
        let manifest = dir.join("index.tsv");
        let index = read_manifest(&manifest);
        Ok(Self {
            dir,
            manifest,
            max_files,
            max_bytes,
            index: Mutex::new(index),
            writes: AtomicU64::new(0),
            tmp_seq: AtomicU64::new(0),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 读取缓存；解码失败的文件静默删除并当作未命中。
    pub fn lookup(&self, key: &CacheKey) -> Option<(u32, u32, Vec<u8>)> {
        let started = Instant::now();
        let path = self.dir.join(key.file_name());
        let out = self.read_png(&path);
        record_read(out.is_some(), started.elapsed());
        if out.is_some() {
            // 刷新 mtime，作为 LRU 的「最近使用」时间。
            let _ = fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .and_then(|f| f.set_modified(SystemTime::now()));
        }
        out
    }

    fn read_png(&self, path: &Path) -> Option<(u32, u32, Vec<u8>)> {
        let bytes = fs::read(path).ok()?;
        match image::load_from_memory_with_format(&bytes, image::ImageFormat::Png) {
            Ok(img) => {
                let rgba = img.to_rgba8();
                let (w, h) = (rgba.width(), rgba.height());
                if w == 0 || h == 0 {
                    let _ = fs::remove_file(path);
                    return None;
                }
                Some((w, h, rgba.into_raw()))
            }
            Err(e) => {
                log::debug!("图标缓存损坏，丢弃 {}：{e}", path.display());
                let _ = fs::remove_file(path);
                None
            }
        }
    }

    /// 原子写入：临时文件写完再 rename；失败静默忽略（不影响本次显示）。
    pub fn store(&self, key: &CacheKey, width: u32, height: u32, rgba: &[u8]) {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4));
        if expected.is_none_or(|n| rgba.len() < n) {
            return;
        }
        let started = Instant::now();
        let Some(image) = image::RgbaImage::from_raw(width, height, rgba.to_vec()) else {
            return;
        };
        let dest = self.dir.join(key.file_name());
        let seq = self.tmp_seq.fetch_add(1, Ordering::Relaxed);
        let tmp = self.dir.join(format!(
            ".tmp-{}-{seq}-{}",
            std::process::id(),
            &key.hash[..16]
        ));
        let encoded = (|| -> std::io::Result<()> {
            let mut file = fs::File::create(&tmp)?;
            let encoder = image::codecs::png::PngEncoder::new(&mut file);
            image::ImageEncoder::write_image(
                encoder,
                image.as_raw(),
                width,
                height,
                image::ExtendedColorType::Rgba8,
            )
            .map_err(std::io::Error::other)?;
            file.flush()?;
            Ok(())
        })();
        if encoded.is_err() {
            let _ = fs::remove_file(&tmp);
            return;
        }
        if fs::rename(&tmp, &dest).is_err() {
            // 目标已存在（并发写了同一键）或 rename 失败：删掉临时文件即可。
            let _ = fs::remove_file(&tmp);
        }
        record_write(started.elapsed());
        let spec = key.spec.replace('\n', ";");
        let mut stale = Vec::new();
        if let Ok(mut index) = self.index.lock() {
            // 同一快捷方式、同一尺寸/DPI 档的旧键（图标被替换/快捷方式重建）立即清掉，
            // 不同尺寸/DPI 的缓存保留，避免多显示器来回切换时反复提取。
            for (hash, (shortcut, old_spec)) in index.iter() {
                if hash != &key.hash
                    && shortcut == &key.shortcut
                    && variant(old_spec) == variant(&spec)
                {
                    stale.push(hash.clone());
                }
            }
            for hash in &stale {
                index.remove(hash);
            }
            index.insert(key.hash.clone(), (key.shortcut.clone(), spec));
        }
        for hash in stale {
            let _ = fs::remove_file(self.dir.join(format!("{hash}.png")));
        }
        self.append_manifest(key);
        if self.writes.fetch_add(1, Ordering::Relaxed) % 64 == 63 {
            self.enforce_limits();
        }
    }

    fn append_manifest(&self, key: &CacheKey) {
        let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.manifest)
        else {
            return;
        };
        // 第三列是完整键内容（换行替换为分号），排查「同一快捷方式出现两个键」时用。
        let line = format!(
            "{}\t{}\t{}\n",
            key.hash,
            key.shortcut,
            key.spec.replace('\n', ";")
        );
        let _ = file.write_all(line.as_bytes());
    }

    /// `(文件数, 总字节)`。
    pub fn stats(&self) -> (usize, u64) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return (0, 0);
        };
        let mut files = 0;
        let mut bytes = 0;
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() || !is_cache_file(&entry.path()) {
                continue;
            }
            files += 1;
            bytes += meta.len();
        }
        (files, bytes)
    }

    /// 删除临时文件、清单里已失效的条目（快捷方式不存在或 PNG 丢失）。
    /// 返回删除的 PNG 数。
    pub fn cleanup(&self) -> usize {
        let mut removed = 0;
        if let Ok(entries) = fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with(".tmp-") {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        let mut index = self.index.lock().unwrap_or_else(|e| e.into_inner());
        let mut kept = HashMap::with_capacity(index.len());
        for (hash, (shortcut, spec)) in index.drain() {
            let png = self.dir.join(format!("{hash}.png"));
            if !png.exists() {
                continue;
            }
            if !Path::new(&shortcut).exists() {
                let _ = fs::remove_file(&png);
                removed += 1;
                continue;
            }
            kept.insert(hash, (shortcut, spec));
        }
        *index = kept;
        self.rewrite_manifest(&index);
        removed
    }

    fn rewrite_manifest(&self, index: &HashMap<String, (String, String)>) {
        let tmp = self.dir.join(".tmp-manifest");
        let mut text = String::with_capacity(index.len() * 96);
        for (hash, (shortcut, spec)) in index {
            text.push_str(hash);
            text.push('\t');
            text.push_str(shortcut);
            text.push('\t');
            text.push_str(spec);
            text.push('\n');
        }
        if fs::write(&tmp, text).is_err() {
            return;
        }
        if fs::rename(&tmp, &self.manifest).is_err() {
            let _ = fs::remove_file(&self.manifest);
            let _ = fs::rename(&tmp, &self.manifest);
        }
    }

    /// 按「文件数 + 总字节」双上限清理，从 mtime 最旧的开始删（读取时会刷新 mtime）。
    pub fn enforce_limits(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut files: Vec<(PathBuf, SystemTime, u64)> = Vec::new();
        let mut total = 0u64;
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() || !is_cache_file(&entry.path()) {
                continue;
            }
            total += meta.len();
            files.push((
                entry.path(),
                meta.modified().unwrap_or(UNIX_EPOCH),
                meta.len(),
            ));
        }
        if files.len() <= self.max_files && total <= self.max_bytes {
            return;
        }
        files.sort_by_key(|(_, mtime, _)| *mtime);
        let mut count = files.len();
        for (path, _, len) in files {
            if count <= self.max_files && total <= self.max_bytes {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                count -= 1;
                total = total.saturating_sub(len);
            }
        }
    }
}

/// 键内容里的「尺寸/DPI 档」部分（清单里换行已替换成分号）。
fn variant(spec: &str) -> Option<&str> {
    let mut parts = spec.rsplit(';');
    let dpi = parts.next()?;
    let px = parts.next()?;
    if !dpi.starts_with("dpi_permille=") || !px.starts_with("px=") {
        return None;
    }
    Some(&spec[spec.len() - dpi.len() - px.len() - 1..])
}

fn is_cache_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("png"))
}

fn read_manifest(path: &Path) -> HashMap<String, (String, String)> {
    let Ok(text) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for line in text.lines() {
        let mut fields = line.split('\t');
        let (Some(hash), Some(shortcut)) = (fields.next(), fields.next()) else {
            continue;
        };
        if hash.len() == 64 && !shortcut.is_empty() {
            let spec = fields.next().unwrap_or_default().to_string();
            out.insert(hash.to_string(), (shortcut.to_string(), spec));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    static TEST_DIR_SEQ: AtomicU32 = AtomicU32::new(0);

    fn test_dir(name: &str) -> PathBuf {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "deskkeeper_icon_cache_{name}_{}_{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_file(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    fn png(width: u32, height: u32, red: u8) -> Vec<u8> {
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[red, 0, 0, 255]);
        }
        rgba
    }

    fn inputs(lnk: &Path, target: Option<&Path>, px: u32, dpi: u32) -> CacheInputs {
        CacheInputs {
            shortcut: lnk.to_path_buf(),
            target: target.map(Path::to_path_buf),
            icon: None,
            px,
            dpi_permille: dpi,
        }
    }

    #[test]
    fn key_covers_every_pixel_input() {
        let dir = test_dir("key");
        let lnk = dir.join("a.lnk");
        let target = dir.join("a.exe");
        let icon = dir.join("a.ico");
        write_file(&lnk, b"link");
        write_file(&target, b"target");
        write_file(&icon, b"icon");

        let base = key_for(&inputs(&lnk, Some(&target), 72, 1500));
        // 尺寸、DPI 档、目标、图标覆盖都必须改变键。
        assert_ne!(base, key_for(&inputs(&lnk, Some(&target), 96, 1500)));
        assert_ne!(base, key_for(&inputs(&lnk, Some(&target), 72, 1750)));
        assert_eq!(base, key_for(&inputs(&lnk, Some(&target), 72, 1500)));
        let other = dir.join("b.exe");
        write_file(&other, b"other");
        assert_ne!(base, key_for(&inputs(&lnk, Some(&other), 72, 1500)));
        assert_ne!(
            base,
            key_for(&CacheInputs {
                icon: Some((icon.clone(), 1)),
                ..inputs(&lnk, Some(&target), 72, 1500)
            })
        );
        // 大小写不敏感路径视为同一键。
        let upper = PathBuf::from(lnk.to_string_lossy().to_uppercase());
        assert_eq!(base, key_for(&inputs(&upper, Some(&target), 72, 1500)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shortcut_mtime_change_invalidates() {
        let dir = test_dir("lnk_mtime");
        let lnk = dir.join("a.lnk");
        let target = dir.join("a.exe");
        write_file(&lnk, b"link");
        write_file(&target, b"target");
        let cache = IconCache::open(dir.join("cache")).unwrap();

        let key = key_for(&inputs(&lnk, Some(&target), 72, 1500));
        let rgba = png(8, 8, 10);
        cache.store(&key, 8, 8, &rgba);
        assert!(cache.lookup(&key).is_some());

        // 快捷方式重建：mtime 变化 → 新键未命中，旧键不会作为命中返回给新键。
        write_file(&lnk, b"link rebuilt");
        let rebuilt = key_for(&inputs(&lnk, Some(&target), 72, 1500));
        assert_ne!(key.hash, rebuilt.hash);
        assert!(cache.lookup(&rebuilt).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn target_mtime_change_invalidates() {
        let dir = test_dir("target_mtime");
        let lnk = dir.join("a.lnk");
        let target = dir.join("a.exe");
        write_file(&lnk, b"link");
        write_file(&target, b"v1");
        let cache = IconCache::open(dir.join("cache")).unwrap();

        let key = key_for(&inputs(&lnk, Some(&target), 72, 1500));
        cache.store(&key, 8, 8, &png(8, 8, 20));
        assert!(cache.lookup(&key).is_some());

        // 应用更新（目标文件被替换）：键变 → 未命中，不会返回旧图。
        write_file(&target, b"v2 replaced");
        let after = key_for(&inputs(&lnk, Some(&target), 72, 1500));
        assert_ne!(key.hash, after.hash);
        assert!(cache.lookup(&after).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn replaced_icon_drops_old_file_for_same_size() {
        let dir = test_dir("replace");
        let lnk = dir.join("a.lnk");
        let target = dir.join("a.exe");
        write_file(&lnk, b"link");
        write_file(&target, b"v1");
        let cache = IconCache::open(dir.join("cache")).unwrap();

        let old = key_for(&inputs(&lnk, Some(&target), 72, 1500));
        cache.store(&old, 8, 8, &png(8, 8, 1));
        // 另一 DPI 档：应同时保留。
        let other_size = key_for(&inputs(&lnk, Some(&target), 48, 1000));
        cache.store(&other_size, 8, 8, &png(8, 8, 2));

        // 目标被替换（图标变化）：新键写入后，同尺寸的旧文件立即删除。
        write_file(&target, b"v2");
        let new = key_for(&inputs(&lnk, Some(&target), 72, 1500));
        cache.store(&new, 8, 8, &png(8, 8, 3));
        assert!(!cache.dir.join(old.file_name()).exists());
        assert!(cache.dir.join(new.file_name()).exists());
        assert!(cache.dir.join(other_size.file_name()).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_file_is_dropped_and_rebuilt() {
        let dir = test_dir("corrupt");
        let lnk = dir.join("a.lnk");
        write_file(&lnk, b"link");
        let cache = IconCache::open(dir.join("cache")).unwrap();
        let key = key_for(&inputs(&lnk, None, 72, 1500));
        let file = cache.dir.join(key.file_name());
        // 截断的 PNG 头：解码一定失败。
        write_file(&file, &[0x89, b'P', b'N', b'G', 0x0D, 0x0A]);
        assert!(cache.lookup(&key).is_none());
        assert!(!file.exists(), "损坏文件应被删除");

        // 重新写入后能正常命中。
        cache.store(&key, 8, 8, &png(8, 8, 30));
        let (w, h, data) = cache.lookup(&key).expect("重建后应命中");
        assert_eq!((w, h), (8, 8));
        assert_eq!(data.len(), 8 * 8 * 4);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn capacity_limits_evict_oldest_first() {
        let dir = test_dir("limits");
        let lnk = dir.join("a.lnk");
        write_file(&lnk, b"link");
        // 上限 2 个文件 / 4096 字节。
        let cache = IconCache::open_with_limits(dir.join("cache"), 2, 4096).unwrap();
        let mut keys = Vec::new();
        for i in 0..4u32 {
            let key = key_for(&CacheInputs {
                shortcut: lnk.clone(),
                target: None,
                icon: None,
                px: 8 + i,
                dpi_permille: 1500,
            });
            cache.store(&key, 8, 8, &png(8, 8, (i * 10) as u8));
            // 让 mtime 有可区分的先后。
            std::thread::sleep(std::time::Duration::from_millis(12));
            keys.push(key);
        }
        cache.enforce_limits();
        let (files, _) = cache.stats();
        assert_eq!(files, 2, "文件数应压到上限");
        // 最旧的两个被清理，最新两个保留。
        assert!(!cache.dir.join(keys[0].file_name()).exists());
        assert!(!cache.dir.join(keys[1].file_name()).exists());
        assert!(cache.dir.join(keys[2].file_name()).exists());
        assert!(cache.dir.join(keys[3].file_name()).exists());

        // 字节上限同样生效。
        let big = IconCache::open_with_limits(dir.join("cache-bytes"), 100, 1024).unwrap();
        for i in 0..4u32 {
            let key = key_for(&CacheInputs {
                shortcut: lnk.clone(),
                target: None,
                icon: None,
                px: 64 + i,
                dpi_permille: 1500,
            });
            big.store(&key, 32, 32, &png(32, 32, 1));
        }
        big.enforce_limits();
        assert!(big.stats().1 <= 1024);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_leaves_only_complete_files() {
        let dir = test_dir("atomic");
        let lnk = dir.join("a.lnk");
        write_file(&lnk, b"link");
        let cache = IconCache::open(dir.join("cache")).unwrap();
        let key = key_for(&inputs(&lnk, None, 72, 1500));
        cache.store(&key, 16, 16, &png(16, 16, 40));

        // 目录里只应有完整 PNG，没有临时文件。
        let names: Vec<String> = fs::read_dir(cache.dir())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(names.iter().any(|n| n == &key.file_name()));
        assert!(
            !names.iter().any(|n| n.starts_with(".tmp-")),
            "残留临时文件: {names:?}"
        );
        assert!(cache.lookup(&key).is_some());

        // 清单里记下了快捷方式，删掉快捷方式后 cleanup 会清理 PNG。
        write_file(&lnk, b"link"); // 确保存在
        fs::remove_file(&lnk).unwrap();
        cache.cleanup();
        assert!(!cache.dir.join(key.file_name()).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_only_dir_degrades_to_none() {
        // 用一个文件占住目录名，create_dir_all 必然失败 → cache() 路径会退化。
        let dir = test_dir("readonly");
        let blocked = dir.join("blocked");
        write_file(&blocked, b"file");
        assert!(IconCache::open(blocked).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
