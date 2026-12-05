//! 2-A 盒子存储：把桌面上的盒子成员真实搬进 `Desktop\<盒子名>\`。
//!
//! 设计约束（务必保持）：
//! - 移动前先落盘完整清单（源/目标/类型/大小/可选哈希），并生成手工回滚脚本；
//! - 逐个 `rename`（同卷原子），移动后校验；任一失败立即回滚已移动项并停止；
//! - 全程不删除用户文件，跨卷/无法重命名时直接失败而不是复制+删除；
//! - 启动时若发现上次未完成的清单，先把已移动项回滚，保证配置与磁盘一致。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{AppConfig, BoxConfig};
use crate::model;
use crate::util;

const MANIFEST_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub box_id: String,
    pub box_name: String,
    pub source: String,
    pub target: String,
    pub is_dir: bool,
    pub files: usize,
    pub bytes: u64,
    #[serde(default)]
    pub sha256: Option<String>,
    /// pending / moved / rolled_back
    pub status: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub created_at: u64,
    pub completed: bool,
    pub aborted: bool,
    pub entries: Vec<Entry>,
}

#[derive(Default)]
pub struct MigrateReport {
    pub moved: usize,
    pub failed: usize,
    pub manifest: Option<PathBuf>,
    pub error: Option<String>,
    pub warnings: Vec<String>,
}

/// 盒子在桌面上的真实文件夹：`Desktop\<盒子名>\`。
pub fn box_dir(b: &BoxConfig, desktop: &Path) -> PathBuf {
    box_dir_for(&b.name, &b.id, desktop)
}

/// 按盒子名/id 计算盒子文件夹（不创建）。
pub fn box_dir_for(name: &str, id: &str, desktop: &Path) -> PathBuf {
    resolve_box_dir(name, id, desktop, false)
}

/// 盒子文件夹解析规则：
/// - 已存在且带本盒子标记（`.deskneat-box` 内容为盒子 id）→ 直接复用；
/// - 不存在 → 用 `<盒子名>`（必要时创建目录并写标记）；
/// - 已存在但属于用户或其它盒子 → 依次尝试 `<盒子名> 盒子`、`<盒子名> 盒子 2`…
///   绝不把成员塞进用户已有目录。
///
/// 返回前统一给目录打「隐藏 + 系统」属性：盒子目录只是数据载体，不应作为桌面图标出现。
fn resolve_box_dir(name: &str, id: &str, desktop: &Path, create: bool) -> PathBuf {
    let dir = resolve_box_dir_impl(name, id, desktop, create);
    hide_box_dir(&dir);
    dir
}

fn resolve_box_dir_impl(name: &str, id: &str, desktop: &Path, create: bool) -> PathBuf {
    // 先按标记找回本盒子已存在的文件夹：即便用户重命名了盒子，也不会再建一个新目录。
    if let Ok(list) = fs::read_dir(desktop) {
        for item in list.flatten() {
            let path = item.path();
            if !path.is_dir() {
                continue;
            }
            if fs::read_to_string(path.join(".deskneat-box"))
                .map(|s| s.trim() == id)
                .unwrap_or(false)
            {
                return path;
            }
        }
    }
    let mut base = util::sanitize_dir_name(name);
    if base.trim().is_empty() {
        base = format!("盒子 {}", &id[..id.len().min(8)]);
    }
    let mut candidate = base.clone();
    let mut seq = 0u32;
    loop {
        let dir = desktop.join(&candidate);
        let owned = fs::read_to_string(dir.join(".deskneat-box"))
            .ok()
            .map(|s| s.trim().to_string());
        if owned.as_deref() == Some(id) {
            return dir;
        }
        if !dir.exists() {
            if create {
                let _ = fs::create_dir_all(&dir);
                let _ = fs::write(dir.join(".deskneat-box"), id);
            }
            return dir;
        }
        seq += 1;
        candidate = if seq == 1 {
            format!("{base} 盒子")
        } else {
            format!("{base} 盒子 {seq}")
        };
    }
}

/// 给盒子目录打「隐藏 + 系统」属性，避免它作为普通文件夹出现在桌面。
///
/// 本机「显示隐藏文件」为开，单隐藏仍会显示；再加上系统属性后由资源管理器的
/// 「隐藏受保护的操作系统文件」统一隐藏（该开关默认开启）。属性写入失败不致命：
/// 桌面列表还会按 `.deskneat-box` 标记兜底过滤。
pub fn hide_box_dir(dir: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::fs::MetadataExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{
            SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM,
        };
        let Ok(meta) = fs::symlink_metadata(dir) else {
            return;
        };
        if !meta.is_dir() {
            return;
        }
        let attrs = meta.file_attributes() | FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0;
        let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
        wide.push(0);
        // SAFETY: `wide` 以 NUL 结尾且在本调用期间有效。
        let _ = unsafe {
            SetFileAttributesW(
                PCWSTR(wide.as_ptr()),
                windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(attrs),
            )
        };
    }
    #[cfg(not(windows))]
    let _ = dir;
}

/// 删除盒子目录前清掉隐藏/系统属性，避免不可恢复的删除失败。
pub fn clear_hidden(dir: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{
            SetFileAttributesW, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
        };
        let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
        wide.push(0);
        // SAFETY: `wide` 以 NUL 结尾且在本调用期间有效。
        let _ = unsafe {
            SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(FILE_ATTRIBUTE_NORMAL.0))
        };
    }
    #[cfg(not(windows))]
    let _ = dir;
}

/// 启动时确保所有使用目录的盒子文件夹都已隐藏（兼容升级前创建的旧目录）。
pub fn hide_box_dirs(cfg: &AppConfig, desktop: &Path) {
    for b in &cfg.boxes {
        if b.kind.uses_dir() {
            hide_box_dir(&box_dir(b, desktop));
        }
    }
}

fn manifest_dir() -> PathBuf {
    util::data_dir().join("box-moves")
}

/// 读取迁移清单（供会话记录复用源/目标映射）。
pub fn load_manifest(path: &Path) -> Option<Manifest> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// 把配置里所有 `from` 引用改为 `to`（成员、手动顺序、桌面覆盖）。
pub fn replace_member_refs(cfg: &mut AppConfig, from: &str, to: &str) -> bool {
    replace_member(cfg, from, to)
}

fn save_manifest(path: &Path, manifest: &Manifest) -> Result<(), String> {
    let text = serde_json::to_string_pretty(manifest).map_err(|e| format!("序列化迁移清单失败：{e}"))?;
    fs::write(path, text).map_err(|e| format!("写入迁移清单失败（{}）：{e}", path.display()))
}

/// 把单个成员搬进盒子文件夹（已在该文件夹内则原样返回）。
///
/// 只处理桌面根目录下的条目；桌面之外的引用保持原位（不会在桌面重影）。
pub fn move_into_box(name: &str, id: &str, path: &Path, desktop: &Path) -> Result<PathBuf, String> {
    let dir = resolve_box_dir(name, id, desktop, true);
    if model::path_key(path) == model::path_key(&dir) {
        return Err(format!("成员就是盒子文件夹本身，已跳过：{}", path.display()));
    }
    if same_dir(path.parent(), Some(dir.as_path())) {
        return Ok(path.to_path_buf());
    }
    if !same_dir(path.parent(), Some(desktop)) {
        return Ok(path.to_path_buf());
    }
    if !path.exists() {
        return Err(format!("成员不存在：{}", path.display()));
    }
    fs::create_dir_all(&dir).map_err(|e| format!("创建盒子文件夹失败（{}）：{e}", dir.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| format!("无法取得文件名：{}", path.display()))?
        .to_os_string();
    let target = if dir.join(&name).exists() {
        crate::fileops::unique_target(&dir, &name)
    } else {
        dir.join(&name)
    };
    fs::rename(path, &target).map_err(|e| {
        format!(
            "移动失败（{} -> {}）：{e}（不会复制/删除，跨卷或权限不足请手工处理）",
            path.display(),
            target.display()
        )
    })?;
    if !target.exists() {
        return Err(format!("移动后目标不存在：{}", target.display()));
    }
    Ok(target)
}

/// 把成员从盒子文件夹搬回桌面根目录（不在盒子文件夹内则返回 `None`）。
pub fn move_out_of_box(name: &str, id: &str, path: &Path, desktop: &Path) -> Result<Option<PathBuf>, String> {
    let dir = box_dir_for(name, id, desktop);
    if !same_dir(path.parent(), Some(dir.as_path())) {
        return Ok(None);
    }
    let name = path
        .file_name()
        .ok_or_else(|| format!("无法取得文件名：{}", path.display()))?
        .to_os_string();
    let target = if desktop.join(&name).exists() {
        crate::fileops::unique_target(desktop, &name)
    } else {
        desktop.join(&name)
    };
    fs::rename(path, &target)
        .map_err(|e| format!("移回桌面失败（{} -> {}）：{e}", path.display(), target.display()))?;
    Ok(Some(target))
}

/// 迁移所有仍位于桌面根目录的盒子成员。
pub fn migrate(cfg: &mut AppConfig, desktop: &Path) -> MigrateReport {
    let mut report = MigrateReport::default();
    let mut entries: Vec<Entry> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let t_collect = std::time::Instant::now();

    for b in &cfg.boxes {
        // 先收集该盒子仍在桌面根目录的成员；没有成员就不创建盒子文件夹。
        let mut pending: Vec<PathBuf> = Vec::new();
        for member in &b.members {
            let src = PathBuf::from(member);
            if !src.exists() || !same_dir(src.parent(), Some(desktop)) {
                continue;
            }
            if src
                .file_name()
                .map(|n| n.eq_ignore_ascii_case("desktop.ini"))
                .unwrap_or(false)
            {
                continue;
            }
            if !seen.insert(model::path_key(&src)) {
                continue;
            }
            pending.push(src);
        }
        if pending.is_empty() {
            continue;
        }
        let dir = resolve_box_dir(&b.name, &b.id, desktop, true);
        for src in pending {
            if model::path_key(&src) == model::path_key(&dir) {
                report
                    .warnings
                    .push(format!("成员与盒子文件夹同名，已跳过：{}", src.display()));
                continue;
            }
            let name = match src.file_name() {
                Some(n) => n.to_os_string(),
                None => continue,
            };
            let target = if dir.join(&name).exists() {
                crate::fileops::unique_target(&dir, &name)
            } else {
                dir.join(&name)
            };
            let (files, bytes, sha256) = stat_path(&src);
            entries.push(Entry {
                box_id: b.id.clone(),
                box_name: b.name.clone(),
                source: src.to_string_lossy().to_string(),
                target: target.to_string_lossy().to_string(),
                is_dir: src.is_dir(),
                files,
                bytes,
                sha256,
                status: "pending".into(),
            });
        }
    }
    if entries.is_empty() {
        return report;
    }
    let collect_ms = t_collect.elapsed().as_millis();

    let dir = manifest_dir();
    if let Err(e) = fs::create_dir_all(&dir) {
        report.error = Some(format!("创建迁移目录失败（{}）：{e}", dir.display()));
        report.failed = entries.len();
        return report;
    }
    let stamp = util::now_secs();
    let manifest_path = dir.join(format!("boxmove-{stamp}.json"));
    let rollback_script = dir.join(format!("rollback-{stamp}.ps1"));
    let mut manifest = Manifest {
        version: MANIFEST_VERSION,
        created_at: stamp,
        completed: false,
        aborted: false,
        entries,
    };
    let t_manifest = std::time::Instant::now();
    if let Err(e) = save_manifest(&manifest_path, &manifest) {
        report.error = Some(e);
        report.failed = manifest.entries.len();
        return report;
    }
    let manifest_ms = t_manifest.elapsed().as_millis();
    if let Err(e) = write_rollback_script(&rollback_script, &manifest_path) {
        report.warnings.push(format!("生成手工回滚脚本失败：{e}"));
    }
    report.manifest = Some(manifest_path.clone());

    let total = manifest.entries.len();
    let t_move = std::time::Instant::now();
    let mut verify_ms = 0u128;
    let mut save_ms = 0u128;
    let mut index = 0;
    // 逐个 rename：实测并发 rename 在 Windows 上会被安全软件/文件系统过滤驱动
    // 串行化，反而比顺序执行慢 2-4 倍，还会放大「文件被占用」的偶发失败。
    while index < total {
        let src = PathBuf::from(manifest.entries[index].source.clone());
        let tgt = PathBuf::from(manifest.entries[index].target.clone());
        if let Some(parent) = tgt.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                let msg = format!("创建盒子文件夹失败（{}）：{e}", parent.display());
                rollback(&mut manifest, &manifest_path, cfg, &mut report, &msg);
                report.failed = total - report.moved;
                return report;
            }
        }
        match fs::rename(&src, &tgt) {
            Ok(()) => {
                let tv = std::time::Instant::now();
                let verified = verify_entry(&tgt, &manifest.entries[index]);
                verify_ms += tv.elapsed().as_millis();
                if !verified {
                    let _ = fs::rename(&tgt, &src);
                    let msg = format!(
                        "移动校验失败，已回滚：{} -> {}",
                        src.display(),
                        tgt.display()
                    );
                    rollback(&mut manifest, &manifest_path, cfg, &mut report, &msg);
                    report.failed = total - report.moved;
                    return report;
                }
                manifest.entries[index].status = "moved".into();
                replace_member(
                    cfg,
                    &manifest.entries[index].source,
                    &manifest.entries[index].target,
                );
                let ts = std::time::Instant::now();
                let _ = save_manifest(&manifest_path, &manifest);
                save_ms += ts.elapsed().as_millis();
                report.moved += 1;
            }
            Err(e) => {
                let msg = format!(
                    "移动失败（{} -> {}）：{e}，已回滚已移动的项",
                    src.display(),
                    tgt.display()
                );
                rollback(&mut manifest, &manifest_path, cfg, &mut report, &msg);
                report.failed = total - report.moved;
                return report;
            }
        }
        index += 1;
    }
    let move_ms = t_move.elapsed().as_millis();
    log::info!(
        "[迁移] 统计 {collect_ms} ms，初始清单 {manifest_ms} ms，移动 {move_ms} ms（其中校验 {verify_ms} ms，逐项写清单 {save_ms} ms），共 {total} 项"
    );

    manifest.completed = true;
    if let Err(e) = save_manifest(&manifest_path, &manifest) {
        report.warnings.push(format!("标记迁移完成失败：{e}"));
    }
    report
}

/// 启动自检：存在未完成（未标记 completed/aborted）的清单时，先回滚已移动项。
pub fn recover_incomplete() -> usize {
    let dir = manifest_dir();
    let Ok(list) = fs::read_dir(&dir) else {
        return 0;
    };
    let mut restored = 0;
    for item in list.flatten() {
        let path = item.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(mut manifest) = serde_json::from_str::<Manifest>(&text) else {
            continue;
        };
        if manifest.completed || manifest.aborted {
            continue;
        }
        log::warn!("发现未完成的盒子迁移清单：{}，开始回滚", path.display());
        for entry in manifest.entries.iter_mut().rev() {
            if entry.status != "moved" {
                continue;
            }
            let src = PathBuf::from(&entry.source);
            let tgt = PathBuf::from(&entry.target);
            if tgt.exists() && !src.exists() {
                match fs::rename(&tgt, &src) {
                    Ok(()) => {
                        entry.status = "rolled_back".into();
                        restored += 1;
                    }
                    Err(e) => log::error!(
                        "回滚失败（{} -> {}）：{e}",
                        tgt.display(),
                        src.display()
                    ),
                }
            } else if !tgt.exists() {
                entry.status = "rolled_back".into();
            }
        }
        manifest.aborted = true;
        let _ = save_manifest(&path, &manifest);
    }
    restored
}

/// 手工回滚：读取清单，把 `moved` 项搬回源路径，并同步配置成员。
pub fn rollback_manifest(cfg: &mut AppConfig, path: &Path) -> Result<(usize, Vec<String>), String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("读取迁移清单失败（{}）：{e}", path.display()))?;
    let mut manifest: Manifest =
        serde_json::from_str(&text).map_err(|e| format!("解析迁移清单失败：{e}"))?;
    let mut restored = 0;
    let mut warnings = Vec::new();
    for entry in manifest.entries.iter_mut().rev() {
        if entry.status != "moved" {
            continue;
        }
        let src = PathBuf::from(&entry.source);
        let tgt = PathBuf::from(&entry.target);
        if tgt.exists() && !src.exists() {
            match fs::rename(&tgt, &src) {
                Ok(()) => {
                    entry.status = "rolled_back".into();
                    replace_member(cfg, &entry.target, &entry.source);
                    restored += 1;
                }
                Err(e) => warnings.push(format!(
                    "回滚失败（{} -> {}）：{e}",
                    tgt.display(),
                    src.display()
                )),
            }
        } else if !tgt.exists() {
            entry.status = "rolled_back".into();
            replace_member(cfg, &entry.target, &entry.source);
        } else {
            warnings.push(format!(
                "源和目标同时存在，保持不动：{}",
                src.display()
            ));
        }
    }
    manifest.aborted = true;
    save_manifest(path, &manifest)?;
    Ok((restored, warnings))
}

fn rollback(
    manifest: &mut Manifest,
    manifest_path: &Path,
    cfg: &mut AppConfig,
    report: &mut MigrateReport,
    reason: &str,
) {
    log::error!("盒子迁移失败：{reason}");
    report.error = Some(reason.to_string());
    for entry in manifest.entries.iter_mut().rev() {
        if entry.status != "moved" {
            continue;
        }
        let src = PathBuf::from(&entry.source);
        let tgt = PathBuf::from(&entry.target);
        if tgt.exists() && !src.exists() {
            match fs::rename(&tgt, &src) {
                Ok(()) => {
                    entry.status = "rolled_back".into();
                    replace_member(cfg, &entry.target, &entry.source);
                }
                Err(e) => report.warnings.push(format!(
                    "回滚失败（{} -> {}）：{e}，请运行手工回滚脚本",
                    tgt.display(),
                    src.display()
                )),
            }
        } else if !tgt.exists() {
            entry.status = "rolled_back".into();
            replace_member(cfg, &entry.target, &entry.source);
        }
    }
    manifest.aborted = true;
    let _ = save_manifest(manifest_path, manifest);
}

fn write_rollback_script(script: &Path, manifest: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("获取程序路径失败：{e}"))?;
    let content = format!(
        "# DeskNeat 盒子迁移手工回滚\r\n\
         # 作用：把清单中状态为 moved 的成员搬回原路径（不删除任何文件）。\r\n\
         $ErrorActionPreference = 'Stop'\r\n\
         & '{exe}' --rollback-box-moves '{manifest}'\r\n",
        exe = exe.display(),
        manifest = manifest.display()
    );
    fs::write(script, content).map_err(|e| format!("写入回滚脚本失败（{}）：{e}", script.display()))
}

fn replace_member(cfg: &mut AppConfig, from: &str, to: &str) -> bool {
    let from_key = model::path_key(Path::new(from));
    let mut changed = false;
    for b in &mut cfg.boxes {
        for m in &mut b.members {
            if model::path_key(Path::new(m)) == from_key {
                *m = to.to_string();
                changed = true;
            }
        }
        // 盒子内手动顺序同样按路径保存；迁移后不同步会让排序键全部失效。
        for k in &mut b.manual_order {
            if model::path_key(Path::new(k)) == from_key {
                *k = to.to_string();
                changed = true;
            }
        }
    }
    for m in &mut cfg.desktop.manual_overrides {
        if model::path_key(Path::new(m)) == from_key {
            *m = to.to_string();
            changed = true;
        }
    }
    for m in &mut cfg.desktop.manual_order {
        if model::path_key(Path::new(m)) == from_key {
            *m = to.to_string();
            changed = true;
        }
    }
    changed
}

/// 已完成迁移的清单回放：把配置里仍指向旧路径的手动顺序/覆盖记录改到新路径。
///
/// 幂等：第一次替换后源路径不再命中，重复启动无副作用。用于修复旧版本迁移时
/// 只更新了成员列表、没有同步顺序键的数据。
///
/// 先把所有清单收敛成「源路径 → 目标路径」映射，再单遍扫描配置：清单数量会随
/// 每次启动增长，逐条 `replace_member` 是 O(清单 × 条目 × 配置项) 的，实测在
/// 45 份历史清单上已占启动 ~90 ms。
pub fn repair_references(cfg: &mut AppConfig) -> usize {
    let Ok(list) = fs::read_dir(manifest_dir()) else {
        return 0;
    };
    let mut files: Vec<PathBuf> = list
        .flatten()
        .map(|item| item.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();
    let mut renames: HashMap<String, (String, String)> = HashMap::new();
    for path in files {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_str::<Manifest>(&text) else {
            continue;
        };
        if !manifest.completed {
            continue;
        }
        for entry in &manifest.entries {
            if entry.status == "moved" {
                renames.insert(
                    model::path_key(Path::new(&entry.source)),
                    (entry.source.clone(), entry.target.clone()),
                );
            }
        }
    }
    if renames.is_empty() {
        return 0;
    }
    let mut fixed = 0;
    let mut fix = |slot: &mut String| {
        let Some((source, target)) = renames.get(&model::path_key(Path::new(slot))) else {
            return;
        };
        // 只有「源已消失、目标仍在」才是真正落地的迁移。迁移失败并回滚后源仍
        // 存在、目标已被搬回，此时若照搬清单会把有效引用改成不存在的盒子路径
        // （随后成员探测会把这些引用当成失效项清空）。
        if Path::new(source).exists() || !Path::new(target).exists() {
            return;
        }
        if slot != target {
            *slot = target.clone();
            fixed += 1;
        }
    };
    for b in &mut cfg.boxes {
        for m in &mut b.members {
            fix(m);
        }
        for k in &mut b.manual_order {
            fix(k);
        }
    }
    for m in &mut cfg.desktop.manual_overrides {
        fix(m);
    }
    for m in &mut cfg.desktop.manual_order {
        fix(m);
    }
    fixed
}

fn same_dir(a: Option<&Path>, b: Option<&Path>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => model::path_key(a) == model::path_key(b),
        _ => false,
    }
}

fn verify_entry(path: &Path, entry: &Entry) -> bool {
    if !path.exists() {
        return false;
    }
    if entry.is_dir {
        let (files, bytes, _) = stat_path(path);
        return files == entry.files && bytes == entry.bytes;
    }
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if meta.len() != entry.bytes {
        return false;
    }
    match &entry.sha256 {
        Some(want) => hash_file(path).as_deref() == Some(want.as_str()),
        None => true,
    }
}

fn stat_path(path: &Path) -> (usize, u64, Option<String>) {
    let Ok(meta) = fs::metadata(path) else {
        return (0, 0, None);
    };
    if meta.is_file() {
        // 只记录大小，不读文件内容：同卷重命名是元数据操作，大小足以发现异常。
        // 旧实现对每个文件算 SHA-256（移动后再算一次），在冷缓存/云同步目录上
        // 会触发整文件读取，实测把一次 68 项迁移从几百毫秒拖到 15 秒。
        return (1, meta.len(), None);
    }
    // 目录只做一层统计（成员数 + 直接文件字节数）：足够发现移动异常，
    // 又不会因为大目录递归拖慢启动。
    let mut files = 0usize;
    let mut bytes = 0u64;
    let Ok(list) = fs::read_dir(path) else {
        return (0, 0, None);
    };
    for item in list.flatten() {
        let p = item.path();
        let Ok(meta) = fs::metadata(&p) else {
            continue;
        };
        if !meta.is_dir() {
            files += 1;
            bytes += meta.len();
        }
    }
    (files, bytes, None)
}

fn hash_file(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let mut file = fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(format!("{:x}", hasher.finalize()))
}
