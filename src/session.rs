//! 桌面会话记录与退出自动还原。
//!
//! 启动时在迁移盒子成员**之前**记录桌面图标快照（显示名、路径、屏幕位置），
//! 运行期间把桌面根/盒子目录里新出现的条目记入队列；正常退出时把盒子成员
//! 搬回原位、恢复原始位置，并把新条目排在原有图标之后。崩溃后下次启动先
//! 补还原，再进入本次会话。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::boxstore;
use crate::config::AppConfig;
use crate::fileops;
use crate::model;
use crate::platform::{desktop, native_desktop};
use crate::util;

const SESSION_VERSION: u32 = 1;
/// 还原顺序时等待 Explorer 重新枚举的上限。
const RESTORE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapItem {
    /// 启动时列表视图中的显示文本（用于回滚后重新匹配）。
    pub name: String,
    /// 能解析到真实文件时记录绝对路径；系统项（此电脑/回收站）为空。
    #[serde(default)]
    pub path: Option<String>,
    /// 屏幕物理坐标（图标包围盒左上角）。
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MoveEntry {
    pub source: String,
    pub target: String,
    pub box_id: String,
    pub box_name: String,
    pub is_dir: bool,
    /// moved / rolled_back / failed
    pub status: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewItem {
    pub path: String,
    /// root：启动后直接出现在桌面根；box：出现在某个盒子目录里。
    pub location: String,
    #[serde(default)]
    pub box_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Session {
    pub version: u32,
    pub started_at: u64,
    pub finished: bool,
    pub rolled_back: bool,
    pub items: Vec<SnapItem>,
    pub moves: Vec<MoveEntry>,
    pub new_items: Vec<NewItem>,
    pub failures: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RollbackReport {
    pub restored: usize,
    pub failed: usize,
    pub new_moved: usize,
    pub new_failed: usize,
    pub order_restored: usize,
    pub order_failed: usize,
    pub failures: Vec<String>,
}

impl RollbackReport {
    pub fn is_clean(&self) -> bool {
        self.failed == 0 && self.new_failed == 0 && self.failures.is_empty()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LastReport {
    at: u64,
    restored: usize,
    failed: usize,
    failures: Vec<String>,
    notified: bool,
}

fn sessions_dir() -> PathBuf {
    util::data_dir().join("sessions")
}

fn current_path() -> PathBuf {
    sessions_dir().join("current.json")
}

fn report_path() -> PathBuf {
    sessions_dir().join("last-report.json")
}

pub fn load_current() -> Option<Session> {
    let text = fs::read_to_string(current_path()).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn has_pending() -> bool {
    current_path().exists()
}

fn save_pretty<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目录失败（{}）：{e}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|e| format!("序列化失败：{e}"))?;
    fs::write(path, text).map_err(|e| format!("写入失败（{}）：{e}", path.display()))
}

fn save_current(s: &Session) -> Result<(), String> {
    save_pretty(&current_path(), s)
}

fn archive(s: &Session, suffix: &str) {
    let name = if suffix.is_empty() {
        format!("session-{}.json", s.started_at)
    } else {
        format!("session-{}-{suffix}.json", s.started_at)
    };
    let _ = save_pretty(&sessions_dir().join(name), s);
    let _ = fs::remove_file(current_path());
}

/// 退出还原完成后落盘报告并归档会话。
pub fn finish(s: &Session, rep: &RollbackReport) {
    write_report(s, rep);
    archive(s, if rep.is_clean() { "" } else { "failed" });
}

fn write_report(s: &Session, rep: &RollbackReport) {
    let report = LastReport {
        at: util::now_secs(),
        restored: rep.restored,
        failed: rep.failed + rep.new_failed + rep.order_failed,
        failures: rep.failures.clone(),
        notified: false,
    };
    let _ = save_pretty(&report_path(), &report);
    let _ = s.started_at;
}

/// 启动时取走上一次失败提示（只提示一次）。
pub fn take_notice() -> Option<String> {
    let text = fs::read_to_string(report_path()).ok()?;
    let mut report: LastReport = serde_json::from_str(&text).ok()?;
    if report.notified || report.failures.is_empty() {
        return None;
    }
    report.notified = true;
    let _ = save_pretty(&report_path(), &report);
    let head = report
        .failures
        .iter()
        .take(3)
        .cloned()
        .collect::<Vec<_>>()
        .join("；");
    Some(format!(
        "上次自动还原有 {} 项未完成，仍保留在盒子目录：{}",
        report.failures.len(),
        head
    ))
}

/// 启动时调用：若存在未回滚会话，先补还原。返回回滚结果。
pub fn recover_pending(cfg: &mut AppConfig, desktop_dir: &Path) -> RollbackReport {
    let Some(mut s) = load_current() else {
        return RollbackReport::default();
    };
    if s.finished || s.rolled_back {
        archive(&s, "");
        return RollbackReport::default();
    }
    log::warn!(
        "[session] 发现上次未回滚的桌面会话（{} 项快照 / {} 项迁移），先补还原",
        s.items.len(),
        s.moves.len()
    );
    let rep = rollback(cfg, desktop_dir, &mut s);
    write_report(&s, &rep);
    let suffix = if rep.is_clean() { "" } else { "failed" };
    archive(&s, suffix);
    log::info!(
        "[session] 补还原完成：搬回 {} 项，新条目 {} 项，顺序恢复 {} 项，失败 {} 项",
        rep.restored,
        rep.new_moved,
        rep.order_restored,
        rep.failed + rep.new_failed
    );
    rep
}

/// 关闭自动还原时丢弃残留会话（不搬文件）。
pub fn discard_pending() {
    if let Some(mut s) = load_current() {
        discard(&mut s);
    }
}

pub fn discard(s: &mut Session) {
    s.finished = true;
    archive(s, "skipped");
}

/// 迁移前记录桌面快照。
pub fn begin(desktop_dir: &Path) -> Session {
    Session {
        version: SESSION_VERSION,
        started_at: util::now_secs(),
        finished: false,
        rolled_back: false,
        items: snapshot(desktop_dir),
        moves: Vec::new(),
        new_items: Vec::new(),
        failures: Vec::new(),
    }
}

/// 记录桌面图标显示顺序与屏幕位置（包含此电脑/回收站）。
fn snapshot(desktop_dir: &Path) -> Vec<SnapItem> {
    struct Cand {
        name: String,
        stem: String,
        path: PathBuf,
    }
    let mut cands: Vec<Cand> = Vec::new();
    if let Ok(entries) = fs::read_dir(desktop_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.eq_ignore_ascii_case("desktop.ini") {
                continue;
            }
            if path.is_dir() && path.join(".deskneat-box").exists() {
                continue;
            }
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_else(|| name.to_lowercase());
            cands.push(Cand {
                name: name.to_lowercase(),
                stem,
                path,
            });
        }
    }

    let Some(lv) = desktop::desktop_icon_listview() else {
        log::warn!("[session] 找不到桌面列表视图，快照为空");
        return Vec::new();
    };
    let positions = native_desktop::view_positions().unwrap_or_default();
    if positions.is_empty() {
        log::warn!("[session] 无法读取桌面视图位置，快照为空");
        return Vec::new();
    }
    let rects = native_desktop::item_rects(lv);
    let mut used: HashSet<usize> = HashSet::new();
    let mut items = Vec::with_capacity(positions.len());
    for (i, (text, x, y)) in positions.into_iter().enumerate() {
        let key = text.to_lowercase();
        let mut matched = None;
        for (ci, c) in cands.iter().enumerate() {
            if used.contains(&ci) {
                continue;
            }
            if c.name == key || c.stem == key {
                matched = Some(ci);
                break;
            }
        }
        if let Some(ci) = matched {
            used.insert(ci);
        }
        let rect = rects.get(i).copied().flatten().unwrap_or(crate::platform::PxRect {
            x: 0,
            y: 0,
            w: 96,
            h: 120,
        });
        items.push(SnapItem {
            name: text,
            path: matched.map(|ci| cands[ci].path.to_string_lossy().to_string()),
            // IFolderView 客户区坐标：还原时直接按同一坐标写回。
            x,
            y,
            w: rect.w,
            h: rect.h,
        });
    }
    items
}

/// 把本次迁移清单里的源/目标并入会话。
pub fn attach_moves(s: &mut Session, manifest: Option<&Path>) {
    let Some(path) = manifest else { return };
    let Some(m) = boxstore::load_manifest(path) else {
        return;
    };
    for e in m.entries {
        if e.status != "moved" {
            continue;
        }
        s.moves.push(MoveEntry {
            source: e.source,
            target: e.target,
            box_id: e.box_id,
            box_name: e.box_name,
            is_dir: e.is_dir,
            status: "moved".into(),
        });
    }
}

pub fn save(s: &Session) {
    if let Err(e) = save_current(s) {
        log::warn!("[session] 保存会话记录失败：{e}");
    }
}

fn known_keys(s: &Session) -> HashSet<String> {
    let mut keys = HashSet::new();
    for it in &s.items {
        if let Some(p) = &it.path {
            keys.insert(model::path_key(Path::new(p)));
        }
    }
    for m in &s.moves {
        keys.insert(model::path_key(Path::new(&m.source)));
        keys.insert(model::path_key(Path::new(&m.target)));
    }
    for n in &s.new_items {
        keys.insert(model::path_key(Path::new(&n.path)));
    }
    keys
}

fn is_box_dir(path: &Path) -> bool {
    path.is_dir() && path.join(".deskneat-box").exists()
}

/// 运行期间刷新新条目队列；有变化时落盘。
pub fn refresh_new(s: &mut Session, cfg: &AppConfig, desktop_dir: &Path) -> bool {
    let mut known = known_keys(s);
    let before = s.new_items.len();
    // 盒子目录里新出现的条目（自动归类/Explorer 新建）。
    for b in &cfg.boxes {
        let dir = boxstore::box_dir(b, desktop_dir);
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .file_name()
                .map(|n| n.eq_ignore_ascii_case(".deskneat-box"))
                .unwrap_or(false)
            {
                continue;
            }
            let key = model::path_key(&path);
            if known.contains(&key) {
                continue;
            }
            known.insert(key);
            s.new_items.push(NewItem {
                path: path.to_string_lossy().to_string(),
                location: "box".into(),
                box_id: Some(b.id.clone()),
            });
        }
    }
    // 桌面根新出现的条目。
    if let Ok(entries) = fs::read_dir(desktop_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.eq_ignore_ascii_case("desktop.ini") || is_box_dir(&path) {
                continue;
            }
            let key = model::path_key(&path);
            if known.contains(&key) {
                continue;
            }
            known.insert(key);
            s.new_items.push(NewItem {
                path: path.to_string_lossy().to_string(),
                location: "root".into(),
                box_id: None,
            });
        }
    }
    let changed = s.new_items.len() != before;
    if changed {
        log::info!("[session] 记录运行期间新增条目：{} 项", s.new_items.len());
        save(s);
    }
    changed
}

/// 正常退出/崩溃补还原时调用：搬回成员、恢复顺序、删除空盒子目录。
///
/// 退出路径可改用 [`rollback_deferred`]：先同步搬回文件，把「等待 Explorer
/// 枚举并写回位置」交给后台进程，避免退出被 Explorer 刷新拖住 1.5-2 秒。
pub fn rollback(cfg: &mut AppConfig, desktop_dir: &Path, s: &mut Session) -> RollbackReport {
    rollback_impl(cfg, desktop_dir, s, true)
}

/// 同 [`rollback`]，但不等待 Explorer 枚举、不写回图标位置。
pub fn rollback_deferred(
    cfg: &mut AppConfig,
    desktop_dir: &Path,
    s: &mut Session,
) -> RollbackReport {
    rollback_impl(cfg, desktop_dir, s, false)
}

fn rollback_impl(
    cfg: &mut AppConfig,
    desktop_dir: &Path,
    s: &mut Session,
    restore_order: bool,
) -> RollbackReport {
    let mut rep = RollbackReport::default();
    s.failures.clear();
    let t_total = Instant::now();
    let t_moves = Instant::now();

    for m in s.moves.iter_mut().rev() {
        if m.status != "moved" {
            continue;
        }
        let src = PathBuf::from(&m.source);
        let tgt = PathBuf::from(&m.target);
        if !tgt.exists() {
            m.status = "rolled_back".into();
            boxstore::replace_member_refs(cfg, &m.target, &m.source);
            continue;
        }
        if src.exists() {
            let msg = format!("源路径已被占用，保留在盒子：{}", tgt.display());
            log::warn!("[session] {msg}");
            rep.failures.push(msg);
            rep.failed += 1;
            m.status = "failed".into();
            continue;
        }
        match fs::rename(&tgt, &src) {
            Ok(()) => {
                if src.exists() && !tgt.exists() {
                    m.status = "rolled_back".into();
                    rep.restored += 1;
                    boxstore::replace_member_refs(cfg, &m.target, &m.source);
                } else {
                    let msg = format!("搬回后校验失败：{}", src.display());
                    log::error!("[session] {msg}");
                    rep.failures.push(msg);
                    rep.failed += 1;
                    m.status = "failed".into();
                }
            }
            Err(e) => {
                let msg = format!(
                    "搬回失败（{} -> {}）：{e}",
                    tgt.display(),
                    src.display()
                );
                log::error!("[session] {msg}");
                rep.failures.push(msg);
                rep.failed += 1;
                m.status = "failed".into();
            }
        }
    }

    let moves_ms = t_moves.elapsed().as_millis();
    // 补齐运行期间未及时记录的新条目（以磁盘为准）。
    let t_collect = Instant::now();
    collect_new_items(s, cfg, desktop_dir);
    let collect_ms = t_collect.elapsed().as_millis();

    // 盒子目录里的新条目跟回桌面根，追加在原有图标之后。
    let t_new = Instant::now();
    for ni in s.new_items.clone() {
        if ni.location != "box" {
            continue;
        }
        let src = PathBuf::from(&ni.path);
        if !src.exists() {
            continue;
        }
        let Some(name) = src.file_name().map(|n| n.to_os_string()) else {
            continue;
        };
        let dst = if desktop_dir.join(&name).exists() {
            fileops::unique_target(desktop_dir, &name)
        } else {
            desktop_dir.join(&name)
        };
        match fs::rename(&src, &dst) {
            Ok(()) => {
                rep.new_moved += 1;
                let src_s = src.to_string_lossy().to_string();
                let dst_s = dst.to_string_lossy().to_string();
                if !boxstore::replace_member_refs(cfg, &src_s, &dst_s) {
                    if let Some(b) = cfg
                        .boxes
                        .iter_mut()
                        .find(|b| Some(&b.id) == ni.box_id.as_ref())
                    {
                        b.members.push(dst_s.clone());
                    }
                }
                if let Some(pos) = s.new_items.iter().position(|n| n.path == ni.path) {
                    s.new_items[pos].path = dst_s;
                    s.new_items[pos].location = "root".into();
                }
            }
            Err(e) => {
                let msg = format!(
                    "新条目搬回桌面失败（{} -> {}）：{e}",
                    src.display(),
                    dst.display()
                );
                log::error!("[session] {msg}");
                rep.failures.push(msg);
                rep.new_failed += 1;
            }
        }
    }

    let new_ms = t_new.elapsed().as_millis();
    // 只剩下标记文件的盒子目录直接删除，桌面回到原状。
    let t_dirs = Instant::now();
    let mut attrs_ms = 0u128;
    let mut remove_ms = 0u128;
    for b in &cfg.boxes {
        let dir = boxstore::box_dir(b, desktop_dir);
        if !is_box_dir(&dir) {
            continue;
        }
        let extra = fs::read_dir(&dir)
            .map(|it| {
                it.flatten()
                    .filter(|e| {
                        !e.file_name()
                            .to_string_lossy()
                            .eq_ignore_ascii_case(".deskneat-box")
                    })
                    .count()
            })
            .unwrap_or(1);
        if extra == 0 {
            // 盒子目录带隐藏/系统属性，删除前先复位，避免 RemoveDirectory 失败。
            let ta = Instant::now();
            boxstore::clear_hidden(&dir);
            attrs_ms += ta.elapsed().as_millis();
            let tr = Instant::now();
            if let Err(e) = fs::remove_dir_all(&dir) {
                log::warn!("[session] 删除空盒子目录失败（{}）：{e}", dir.display());
            }
            remove_ms += tr.elapsed().as_millis();
        }
    }

    let dirs_ms = t_dirs.elapsed().as_millis();
    if dirs_ms > 0 {
        log::info!(
            "[session] 目录清理：属性复位 {attrs_ms} ms，删除目录 {remove_ms} ms，合计 {dirs_ms} ms"
        );
    }
    // 触发 Explorer 重新枚举（异步）；要写回位置时在这里等待枚举完成。
    let t_refresh = Instant::now();
    desktop::refresh_desktop();
    let refresh_ms = t_refresh.elapsed().as_millis();
    let (order_ok, order_fail, restore_ms) = if restore_order {
        let t_restore = Instant::now();
        let (ok, fail) = restore_positions(s);
        (ok, fail, t_restore.elapsed().as_millis())
    } else {
        (0, 0, 0)
    };
    log::info!(
        "[session] 还原耗时：搬回 {moves_ms} ms，收集新增 {collect_ms} ms，搬回新增 {new_ms} ms，清理目录 {dirs_ms} ms，刷新桌面 {refresh_ms} ms，恢复顺序 {restore_ms} ms，合计 {} ms",
        t_total.elapsed().as_millis()
    );
    rep.order_restored = order_ok;
    rep.order_failed = order_fail;

    s.finished = true;
    s.rolled_back = rep.is_clean();
    s.failures = rep.failures.clone();
    log::info!(
        "[session] 自动还原完成：搬回 {}/{} 项，新条目 {} 项，顺序恢复 {}/{} 项，失败 {} 项",
        rep.restored,
        s.moves.len(),
        rep.new_moved,
        rep.order_restored,
        rep.order_restored + rep.order_failed,
        rep.failed + rep.new_failed
    );
    rep
}

fn pending_positions_path() -> PathBuf {
    sessions_dir().join("pending-positions.json")
}

fn ready_marker_path() -> PathBuf {
    sessions_dir().join("positions-ready")
}

/// 父进程搬回文件并发出合并刷新通知后落一个标记：后台进程看到标记后
/// 再做最后一次定位，确保写回的坐标不会被 Explorer 枚举覆盖。
pub fn mark_restore_ready() {
    let _ = fs::write(ready_marker_path(), b"");
}

/// 退出时写一份「待写回位置」快照，供后台进程加载。
pub fn write_pending_positions(s: &Session) -> Result<PathBuf, String> {
    let path = pending_positions_path();
    save_pretty(&path, s)?;
    Ok(path)
}

/// 启动时等待上一次退出遗留的后台写回完成，避免快照读到尚未落位的图标。
///
/// 返回等待毫秒；超时后删除遗留任务并继续启动（等价于后台恢复失败）。
pub fn wait_pending_positions(max_ms: u64) -> u128 {
    let path = pending_positions_path();
    if !path.exists() {
        return 0;
    }
    let t = Instant::now();
    let limit = Duration::from_millis(max_ms);
    while path.exists() && t.elapsed() < limit {
        std::thread::sleep(Duration::from_millis(30));
    }
    if path.exists() {
        let _ = fs::remove_file(&path);
        log::warn!("[session] 后台顺序还原超时（{max_ms} ms），已丢弃遗留任务");
    }
    t.elapsed().as_millis()
}

/// 后台进程入口：加载快照、等待 Explorer 枚举并写回位置。
///
/// 只做 Shell 视图操作，不加载配置、不碰文件；返回 (成功, 失败)。
pub fn restore_positions_from_file(path: &Path) -> (usize, usize) {
    // 独立进程需要自行初始化 COM（ShellWindows/IFolderView 走 STA）。
    #[cfg(windows)]
    let com = unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok()
    };
    let process_ms = crate::startup::since_start_ms();
    let t_restore = Instant::now();
    let (ok, fail) = fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Session>(&text).ok())
        .map(|s| restore_positions(&s))
        .unwrap_or((0, 0));
    let apply_ms = t_restore.elapsed().as_millis();
    let _ = fs::remove_file(path);
    let result = serde_json::json!({
        "at": util::now_secs(),
        "process_ms": process_ms,
        "apply_ms": apply_ms,
        "ok": ok,
        "fail": fail,
    });
    let _ = save_pretty(&sessions_dir().join("positions-last.json"), &result);
    log::info!(
        "[session] 后台恢复图标顺序：进程启动 {process_ms} ms 后开始，写回 {ok} 项，失败 {fail} 项，耗时 {apply_ms} ms"
    );
    #[cfg(windows)]
    if com {
        // SAFETY: 与上面的 CoInitializeEx 成功调用成对。
        unsafe { windows::Win32::System::Com::CoUninitialize() };
    }
    (ok, fail)
}

/// 启动独立后台进程完成位置写回；返回 false 时调用方应同步恢复。
pub fn spawn_background_restore(s: &Session) -> bool {
    // 清掉上一次可能残留的就绪标记，避免后台进程误以为本次已刷新完成。
    let _ = fs::remove_file(ready_marker_path());
    let Ok(path) = write_pending_positions(s) else {
        return false;
    };
    let Ok(exe) = std::env::current_exe() else {
        let _ = fs::remove_file(&path);
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        match std::process::Command::new(exe)
            .arg("--restore-desktop-positions")
            .arg(&path)
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .spawn()
        {
            Ok(_) => {
                log::info!("[session] 已交由后台进程恢复图标顺序");
                true
            }
            Err(e) => {
                log::warn!("[session] 启动后台顺序恢复失败：{e}");
                let _ = fs::remove_file(&path);
                false
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (exe, path);
        false
    }
}

/// 同步版位置恢复（后台进程或回退路径复用）。
pub fn restore_positions_now(s: &Session) -> (usize, usize) {
    restore_positions(s)
}

fn collect_new_items(s: &mut Session, cfg: &AppConfig, desktop_dir: &Path) {
    let mut known = known_keys(s);
    let mut box_items = Vec::new();
    for b in &cfg.boxes {
        let dir = boxstore::box_dir(b, desktop_dir);
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .file_name()
                .map(|n| n.eq_ignore_ascii_case(".deskneat-box"))
                .unwrap_or(false)
            {
                continue;
            }
            let key = model::path_key(&path);
            if known.insert(key) {
                box_items.push(NewItem {
                    path: path.to_string_lossy().to_string(),
                    location: "box".into(),
                    box_id: Some(b.id.clone()),
                });
            }
        }
    }
    s.new_items.extend(box_items);

    // 桌面根：排除原有成员（已搬回）与新记录。
    if let Ok(entries) = fs::read_dir(desktop_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.eq_ignore_ascii_case("desktop.ini") || is_box_dir(&path) {
                continue;
            }
            let key = model::path_key(&path);
            if known.contains(&key) {
                continue;
            }
            known.insert(key);
            s.new_items.push(NewItem {
                path: path.to_string_lossy().to_string(),
                location: "root".into(),
                box_id: None,
            });
        }
    }
}

fn wait_listview(expected: usize) -> Option<windows::Win32::Foundation::HWND> {
    let start = Instant::now();
    loop {
        if let Some(lv) = desktop::desktop_icon_listview() {
            if native_desktop::item_count(lv) >= expected || start.elapsed() >= RESTORE_TIMEOUT {
                return Some(lv);
            }
        } else if start.elapsed() >= RESTORE_TIMEOUT {
            return None;
        }
        // 轮询间隔直接计入退出耗时：Explorer 枚举完成后 40 ms 内即可开始写回。
        std::thread::sleep(Duration::from_millis(40));
    }
}

/// 写回快照位置：按路径直接定位，不等 Explorer 全量枚举。
///
/// 文件搬回后立即按 PIDL 定位；同时轮询父进程的「刷新通知已发出」标记，
/// 看到标记后再补一次定位，避免先写坐标被随后枚举覆盖。全部成功即返回，
/// 完全跳过 `view_positions` 回读和 70 项枚举等待。
fn restore_positions(s: &Session) -> (usize, usize) {
    if s.new_items.is_empty() {
        let items: Vec<(Option<String>, String, i32, i32)> = s
            .items
            .iter()
            .map(|it| (it.path.clone(), it.name.clone(), it.x, it.y))
            .collect();
        let marker = ready_marker_path();
        let start = Instant::now();
        let deadline = Duration::from_millis(2500);
        loop {
            let ready = marker.exists();
            let (ok, fail) = native_desktop::apply_view_positions_direct(&items);
            if ready && fail == 0 {
                let _ = fs::remove_file(&marker);
                log::info!(
                    "[session] 直接定位完成：{} ms，写回 {ok} 项（刷新通知后）",
                    start.elapsed().as_millis()
                );
                return (ok, 0);
            }
            if start.elapsed() >= deadline {
                let _ = fs::remove_file(&marker);
                log::warn!(
                    "[session] 直接定位超时（写回 {ok}，失败 {fail}，{} ms），回退到等待枚举",
                    start.elapsed().as_millis()
                );
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    restore_positions_by_enum(s)
}

/// 用 Shell 视图接口写回快照位置；新条目填入原有图标之后的空位。
///
/// 桌面列表视图是 `LVS_OWNERDATA`，`LVM_SETITEMPOSITION` 会被忽略，
/// 因此这里统一走 `IFolderView::SelectAndPositionItems`。
fn restore_positions_by_enum(s: &Session) -> (usize, usize) {
    let expected = s.items.len();
    let t_wait = Instant::now();
    let Some(_lv) = wait_listview(expected) else {
        log::warn!("[session] Explorer 未就绪，未能恢复图标顺序");
        return (0, s.items.len());
    };
    let wait_ms = t_wait.elapsed().as_millis();
    let t_apply = Instant::now();
    let Some(current) = native_desktop::view_positions() else {
        log::warn!("[session] 无法读取桌面视图，未能恢复图标顺序");
        return (0, s.items.len());
    };
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (text, _, _) in &current {
        *counts.entry(text.to_lowercase()).or_default() += 1;
    }
    let mut fail = 0usize;
    let mut targets: Vec<(String, i32, i32)> = Vec::new();
    for it in &s.items {
        let key = it.name.to_lowercase();
        let available = counts.get_mut(&key).map(|c| {
            if *c > 0 {
                *c -= 1;
                true
            } else {
                false
            }
        });
        if available == Some(true) {
            targets.push((it.name.clone(), it.x, it.y));
        } else {
            fail += 1;
        }
    }

    // 新条目：在原有图标之后的空位按列优先摆放。
    let mut occupied: Vec<(i32, i32, i32, i32)> = s
        .items
        .iter()
        .map(|i| (i.x, i.y, i.w.max(24), i.h.max(24)))
        .collect();
    let cell_w = occupied.iter().map(|o| o.2).max().unwrap_or(96).max(64);
    let cell_h = occupied.iter().map(|o| o.3).max().unwrap_or(120).max(80);
    let x0 = occupied.iter().map(|o| o.0).min().unwrap_or(0);
    let y0 = occupied.iter().map(|o| o.1).min().unwrap_or(0);
    let work = desktop::primary_work_area();
    let mut col = 0i32;
    for ni in s.new_items.iter().filter(|n| n.location == "root") {
        let name = Path::new(&ni.path)
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let stem = Path::new(&ni.path)
            .file_stem()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let mut display = None;
        for key in [name.clone(), stem] {
            let available = counts.get_mut(&key).map(|c| {
                if *c > 0 {
                    *c -= 1;
                    true
                } else {
                    false
                }
            });
            if available == Some(true) {
                // 找回该显示文本的原始大小写。
                if let Some((text, _, _)) = current
                    .iter()
                    .find(|(t, _, _)| t.to_lowercase() == key)
                {
                    display = Some(text.clone());
                }
                break;
            }
        }
        let Some(display) = display else {
            fail += 1;
            continue;
        };
        let mut slot = None;
        'outer: while col < 64 {
            let x = x0 + col * cell_w;
            if x + cell_w > work.w {
                break;
            }
            let mut row = 0i32;
            while row < 128 {
                let y = y0 + row * cell_h;
                if y + cell_h > work.h {
                    break;
                }
                let free = !occupied
                    .iter()
                    .any(|o| x < o.0 + o.2 && x + cell_w > o.0 && y < o.1 + o.3 && y + cell_h > o.1);
                if free {
                    slot = Some((x, y));
                    break 'outer;
                }
                row += 1;
            }
            col += 1;
        }
        let Some((x, y)) = slot else {
            fail += 1;
            continue;
        };
        targets.push((display, x, y));
        occupied.push((x, y, cell_w, cell_h));
    }

    let (ok, apply_fail) = native_desktop::apply_view_positions(&targets);
    log::info!(
        "[session] 恢复顺序耗时：等待 Explorer 枚举 {wait_ms} ms，读取/计算/写回 {} ms（写回 {ok} 项，失败 {} 项）",
        t_apply.elapsed().as_millis(),
        fail + apply_fail
    );
    (ok, fail + apply_fail)
}
