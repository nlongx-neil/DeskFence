//! 全屏启动台的数据源：开始菜单里的应用入口。
//!
//! 只做只读扫描并在后台线程调用，结果通过 `BgEvent::LauncherScanned` 回传 UI 线程。
//! 过滤在扫描阶段完成：只保留可启动的应用入口（`.lnk` / `.url` 指向可执行程序或
//! 应用协议），不收录「最近使用」的文件、桌面文件与目录，也不出现在搜索计数里。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use windows::core::{Interface, PCWSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

use crate::config::LaunchUsage;

/// 启动台分组（也是展示顺序）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    /// 常用：按启动次数排序（无数据时该组为空，退回原有名称排序）
    Frequent,
    Apps,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Frequent => "常用",
            Group::Apps => "应用",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub group: Group,
    pub is_dir: bool,
    /// `.lnk` 解析出的目标（UWP/协议入口没有文件系统目标）。
    /// 扫描时已解析过，这里复用给图标磁盘缓存做键，避免预取时再解析一次。
    pub target: Option<PathBuf>,
    /// `.lnk` 里覆盖的图标位置（文件 + 索引），参与缓存键。
    pub icon: Option<(PathBuf, i32)>,
    /// 去重键：目标（小写规范化）+ 规范化参数；`.url` 用最终 URL；
    /// 非文件系统目标用自身路径，保证永不合并。
    pub dedupe_key: String,
    /// 是否来自用户开始菜单（`%APPDATA%`）。保留优先级第一档。
    pub user_menu: bool,
    /// 快捷方式自身 mtime（Unix 纳秒），保留优先级最后一档。
    pub written_ns: u128,
}

const MAX_APPS: usize = 500;
const MAX_DEPTH: usize = 8;

/// 被过滤掉的原因：扫描结束时按类别计数写日志。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Skip {
    /// 非 `.lnk` / `.url`（开始菜单里混入的普通文件）
    PlainFile,
    /// 名称像卸载程序或帮助文档
    NameFiltered,
    /// 快捷方式本身无法读取/解析
    Unresolved,
    /// `.lnk` 指向的目标已不存在
    MissingTarget,
    /// `.lnk` 指向文件夹
    TargetIsDir,
    /// `.lnk` 指向文档等非可执行文件
    TargetNotExecutable,
    /// `.url` 没有可用的网址/协议
    InvalidUrl,
    Duplicate,
}

#[derive(Default)]
struct ScanStats {
    scanned: usize,
    plain_file: usize,
    name_filtered: usize,
    unresolved: usize,
    missing_target: usize,
    target_is_dir: usize,
    target_not_executable: usize,
    invalid_url: usize,
    duplicate: usize,
}

impl ScanStats {
    fn skip(&mut self, reason: Skip) {
        match reason {
            Skip::PlainFile => self.plain_file += 1,
            Skip::NameFiltered => self.name_filtered += 1,
            Skip::Unresolved => self.unresolved += 1,
            Skip::MissingTarget => self.missing_target += 1,
            Skip::TargetIsDir => self.target_is_dir += 1,
            Skip::TargetNotExecutable => self.target_not_executable += 1,
            Skip::InvalidUrl => self.invalid_url += 1,
            Skip::Duplicate => self.duplicate += 1,
        }
    }
}

/// 一次扫描的结果：去重后的条目 + 去重统计（供使用记录合并与日志使用）。
#[derive(Clone, Debug, Default)]
pub struct ScanResult {
    pub entries: Vec<Entry>,
    pub dedupe: DedupeStats,
}

/// 入口过滤统计：按规则分开计数，便于日志与用户区分。
#[derive(Clone, Debug, Default)]
pub struct EntryFilterStats {
    pub name: usize,
    pub sibling: usize,
    pub vs: usize,
    pub manual: usize,
}

/// 名称规则：组件/附属模式（强隐藏）。新增/删除条目只改这里。
pub const COMPONENT_NAME_RULES: &[&str] = &[
    "installer",
    "setup",
    "uninstall",
    "updater",
    "update",
    "repair",
    "settings",
    "设置",
    "安装程序",
    "卸载",
    "更新",
    "修复",
    "help",
    "帮助",
    "readme",
    "license",
    "许可",
    "官网",
    "website",
    "documentation",
    "反馈",
    "feedback",
    "日志",
    "log",
    "service",
    "服务",
    "plugin",
    "插件",
];

/// 仅当同目录另有主条目时才隐藏的名称规则。
pub const COMPONENT_COND_RULES: &[&str] = &["monitor", "agent"];

/// VS 命令行变体标记：按名称判定，不靠目录推断。
pub const VS_VARIANT_MARKERS: &[&str] = &[
    "native tools",
    "cross tools",
    "developer command prompt",
    "developer powershell",
    "arm64",
];

/// 永不按「同目录子功能」隐藏的标记（独立启动模式/独立工具）。
const KEEP_MARKERS: &[&str] = &[
    "隐私浏览",
    "private browsing",
    "inprivate",
    "windows performance analyzer",
    "windows performance recorder",
    "windows performance monitor",
];

/// 位数标记：32/64 位独立可执行不按同目录子功能隐藏。
const BIT_MARKERS: &[&str] = &["(x86)", "(x64)", "wow", "32-bit", "64-bit"];

/// 去重结果：组数、前后条目数、以及 `(保留路径, 被丢弃路径)` 对。
#[derive(Clone, Debug, Default)]
pub struct DedupeStats {
    pub groups: usize,
    pub before: usize,
    pub after: usize,
    pub merged: Vec<(PathBuf, PathBuf)>,
}

/// 扫描启动台条目：只返回开始菜单里的应用入口（按名称排序，可选去重）。
pub fn scan(dedupe: bool) -> ScanResult {
    let (apps, stats, found) = scan_entries();
    log::info!(
        "启动台扫描：候选 {} 项，保留 {} 项{}；过滤 普通文件 {} / 卸载·帮助 {} / 无法解析 {} / \
         目标不存在 {} / 目标是文件夹 {} / 目标非可执行 {} / 无效网址 {} / 重复 {}",
        stats.scanned,
        apps.len(),
        if found > apps.len() {
            format!("（超出上限 {MAX_APPS}，截断 {} 项）", found - apps.len())
        } else {
            String::new()
        },
        stats.plain_file,
        stats.name_filtered,
        stats.unresolved,
        stats.missing_target,
        stats.target_is_dir,
        stats.target_not_executable,
        stats.invalid_url,
        stats.duplicate
    );
    let before = apps.len();
    let (entries, dedupe) = dedupe_entries(apps, dedupe);
    log::info!(
        "启动台去重：合并 {} 组，去重前 {} 项，去重后 {} 项",
        dedupe.groups,
        before,
        entries.len()
    );
    ScanResult { entries, dedupe }
}

/// 只显示应用入口：隐藏应用内组件/子功能与用户手动隐藏的条目。
///
/// 规则顺序：A 名称规则（强隐藏）→ C VS 命令行变体 → B 同目录同族子功能。
/// 手动隐藏单独计数，且开关关闭时依然生效（它是用户的显式动作）。
pub fn filter_entries(
    entries: Vec<Entry>,
    enabled: bool,
    manual_hidden: &[String],
    usage: &[LaunchUsage],
) -> (Vec<Entry>, EntryFilterStats) {
    let mut stats = EntryFilterStats::default();
    let manual: std::collections::HashSet<String> =
        manual_hidden.iter().map(|p| p.to_lowercase()).collect();

    // A + C：纯名称判定，不需要目录信息。
    let dir_has_main = {
        let mut map: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
        for e in &entries {
            let Some(target) = &e.target else { continue };
            let dir = target_dir(target);
            if e_name_rule(&e.name).is_none() {
                map.insert(dir, true);
            }
        }
        map
    };
    let mut visible: Vec<Entry> = Vec::with_capacity(entries.len());
    for entry in &entries {
        let cond_hit = COMPONENT_COND_RULES
            .iter()
            .any(|p| word_match(&entry.name.to_lowercase(), p))
            && entry
                .target
                .as_ref()
                .is_some_and(|t| dir_has_main.get(&target_dir(t)).copied().unwrap_or(false));
        let hidden = if !enabled {
            None
        } else if e_name_rule(&entry.name).is_some() || cond_hit {
            Some('A')
        } else if VS_VARIANT_MARKERS
            .iter()
            .any(|m| entry.name.to_lowercase().contains(m))
        {
            Some('C')
        } else {
            None
        };
        match hidden {
            Some('A') => {
                stats.name += 1;
                log::debug!(
                    "启动台入口过滤：隐藏[A] {} | {}",
                    entry.name,
                    entry.path.display()
                );
            }
            Some('C') => {
                stats.vs += 1;
                log::debug!(
                    "启动台入口过滤：隐藏[C] {} | {}",
                    entry.name,
                    entry.path.display()
                );
            }
            _ => {}
        }
        if hidden.is_none() {
            visible.push(entry.clone());
        }
    }

    // B：同目录同族子功能（跳过 A/C 已隐藏的条目）。
    if enabled {
        let usage_map: std::collections::HashMap<String, u32> =
            usage.iter().map(|u| (u.key.clone(), u.count)).collect();
        let mut by_dir: std::collections::HashMap<String, Vec<Entry>> =
            std::collections::HashMap::new();
        for entry in &visible {
            if entry.target.is_none() || is_keep_marker(&entry.name) {
                continue;
            }
            by_dir
                .entry(target_dir(entry.target.as_ref().unwrap()))
                .or_default()
                .push(entry.clone());
        }
        // 位数标记的条目可以是「主条目」（如 Windows PowerShell (x86)），但默认不隐藏；
        // 仅当同目录存在严格更短的前缀主条目时，才把位数变体当组件处理
        // （例如 Windows PowerShell ISE 5.1 (x86)）。
        let dir_names: std::collections::HashMap<String, Vec<String>> = visible
            .iter()
            .filter_map(|e| e.target.as_ref().map(|t| (target_dir(t), e.name.clone())))
            .fold(std::collections::HashMap::new(), |mut acc, (dir, name)| {
                acc.entry(dir).or_default().push(name);
                acc
            });
        let bit_component = |entry: &Entry| -> bool {
            let Some(target) = &entry.target else {
                return false;
            };
            if !has_bit_marker(&entry.name) {
                return false;
            }
            let low = strip_bits(&entry.name);
            dir_names.get(&target_dir(target)).is_some_and(|names| {
                names.iter().any(|other| {
                    let o = strip_bits(other);
                    !o.is_empty() && low.len() > o.len() && low.starts_with(&o)
                })
            })
        };
        let mut hidden_paths: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        for group in by_dir.values() {
            if group.len() < 2 {
                continue;
            }
            let main = pick_main_entry(group, &usage_map);
            for entry in group {
                if entry.path == main.path || hidden_paths.contains(&entry.path) {
                    continue;
                }
                if has_bit_marker(&entry.name) && !bit_component(entry) {
                    continue;
                }
                if !related_names(&entry.name, &main.name) {
                    continue;
                }
                hidden_paths.insert(entry.path.clone());
                stats.sibling += 1;
                log::debug!(
                    "启动台入口过滤：隐藏[B] {} | {} | 主条目 {}",
                    entry.name,
                    entry.path.display(),
                    main.name
                );
            }
        }
        if !hidden_paths.is_empty() {
            visible.retain(|e| !hidden_paths.contains(&e.path));
        }
    }

    // 手动隐藏最后应用，单独计数（已自动隐藏的不重复计）。
    if !manual.is_empty() {
        let before = visible.len();
        for entry in &visible {
            if manual.contains(&entry.path.to_string_lossy().to_lowercase()) {
                log::debug!(
                    "启动台入口过滤：隐藏[M] {} | {}",
                    entry.name,
                    entry.path.display()
                );
            }
        }
        visible.retain(|e| !manual.contains(&e.path.to_string_lossy().to_lowercase()));
        stats.manual = before - visible.len();
    }
    (visible, stats)
}

fn target_dir(target: &Path) -> String {
    target
        .parent()
        .map(|p| p.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// 明确永不参与「同目录子功能」判定的条目（独立启动模式/独立工具）。
fn is_keep_marker(name: &str) -> bool {
    let low = name.to_lowercase();
    KEEP_MARKERS.iter().any(|m| low.contains(m))
}

fn has_bit_marker(name: &str) -> bool {
    let low = name.to_lowercase();
    BIT_MARKERS.iter().any(|m| low.contains(m))
}

/// 去掉位数标记并压掉空格，用于判断它是不是某个主条目的子功能。
fn strip_bits(name: &str) -> String {
    let mut text = name.to_lowercase();
    for m in BIT_MARKERS {
        text = text.replace(m, "");
    }
    text.replace(' ', "")
}

/// 名称是否命中组件规则；「文档」只在与帮助/使用类词同现时才算，避免误杀「腾讯文档」。
fn e_name_rule(name: &str) -> Option<&'static str> {
    let low = name.to_lowercase();
    for rule in COMPONENT_NAME_RULES {
        if rule.is_ascii() {
            if word_match(&low, rule) {
                return Some(rule);
            }
        } else if low.contains(rule) {
            return Some(rule);
        }
    }
    if low.contains("文档")
        && ["帮助", "使用", "用户", "说明", "文档中心"]
            .iter()
            .any(|k| low.contains(k))
    {
        return Some("文档");
    }
    None
}

/// 英文单词边界匹配：`log` 命中 "×× Log" 但不命中 "Logitech"。
fn word_match(hay: &str, needle: &str) -> bool {
    let bytes = hay.as_bytes();
    let mut start = 0;
    while let Some(pos) = hay[start..].find(needle) {
        let i = start + pos;
        let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        let after = i + needle.len();
        let after_ok = after >= bytes.len() || !bytes[after].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = i + needle.len();
    }
    false
}

/// 同一目标目录内选主条目：与开始菜单文件夹同名 → 最短名 → 使用次数多 → 路径短。
fn pick_main_entry<'a>(
    group: &'a [Entry],
    usage: &std::collections::HashMap<String, u32>,
) -> &'a Entry {
    let folder = group
        .iter()
        .filter_map(|e| e.path.parent())
        .filter_map(|p| p.file_name())
        .map(|n| n.to_string_lossy().replace(' ', "").to_lowercase())
        .next()
        .unwrap_or_default();
    if let Some(exact) = group
        .iter()
        .find(|e| e.name.replace(' ', "").to_lowercase() == folder)
    {
        return exact;
    }
    group
        .iter()
        .min_by_key(|e| {
            (
                e.name.chars().count(),
                std::cmp::Reverse(usage.get(&usage_key(&e.path)).copied().unwrap_or(0)),
                e.path.as_os_str().len(),
            )
        })
        .unwrap_or(&group[0])
}

/// 名称同族：一个包含另一个，或公共前缀 ≥ 4 字符。
fn related_names(a: &str, b: &str) -> bool {
    let x = a.replace(' ', "").to_lowercase();
    let y = b.replace(' ', "").to_lowercase();
    if x.is_empty() || y.is_empty() {
        return false;
    }
    // 只认「前缀关系」，避免把 "Node.js command prompt" 这类仅在末尾相同的独立入口
    // 误判成 "Command Prompt" 的子功能。
    if x.starts_with(&y) || y.starts_with(&x) {
        return true;
    }
    x.chars()
        .zip(y.chars())
        .take_while(|(c1, c2)| c1 == c2)
        .count()
        >= 4
}

/// 按 `dedupe_key` 合并重复条目；`enabled = false` 时原样返回。
///
/// 保留优先级：用户开始菜单 > 机器开始菜单 → 名字含中日韩字符 → 名字更短
/// → `.lnk` mtime 更新。被丢弃的条目以 `(保留, 丢弃)` 形式返回，便于合并使用记录。
pub fn dedupe_entries(entries: Vec<Entry>, enabled: bool) -> (Vec<Entry>, DedupeStats) {
    let before = entries.len();
    if !enabled {
        return (
            entries,
            DedupeStats {
                groups: 0,
                before,
                after: before,
                merged: Vec::new(),
            },
        );
    }
    let mut order: Vec<String> = Vec::with_capacity(entries.len());
    let mut groups: std::collections::HashMap<String, Vec<Entry>> =
        std::collections::HashMap::with_capacity(entries.len());
    for entry in entries {
        groups
            .entry(entry.dedupe_key.clone())
            .or_insert_with(|| {
                order.push(entry.dedupe_key.clone());
                Vec::new()
            })
            .push(entry);
    }
    let mut out = Vec::with_capacity(groups.len());
    let mut merged = Vec::new();
    let mut merged_groups = 0;
    for key in order {
        let Some(mut group) = groups.remove(&key) else {
            continue;
        };
        if group.len() > 1 {
            merged_groups += 1;
        }
        let mut keep = 0usize;
        for (i, entry) in group.iter().enumerate().skip(1) {
            if preferred(entry, &group[keep]) {
                keep = i;
            }
        }
        for (i, entry) in group.iter().enumerate() {
            if i != keep {
                merged.push((group[keep].path.clone(), entry.path.clone()));
            }
        }
        out.push(group.swap_remove(keep));
    }
    let after = out.len();
    (
        out,
        DedupeStats {
            groups: merged_groups,
            before,
            after,
            merged,
        },
    )
}

/// `a` 是否比 `b` 更应保留（严格优先级链）。
fn preferred(a: &Entry, b: &Entry) -> bool {
    if a.user_menu != b.user_menu {
        return a.user_menu;
    }
    let (ca, cb) = (has_cjk(&a.name), has_cjk(&b.name));
    if ca != cb {
        return ca;
    }
    let (la, lb) = (a.name.chars().count(), b.name.chars().count());
    if la != lb {
        return la < lb;
    }
    a.written_ns > b.written_ns
}

/// 名字是否含中日韩字符（规则 2）。
fn has_cjk(name: &str) -> bool {
    name.chars().any(|c| {
        matches!(c as u32,
            0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF)
    })
}

/// 目标路径规范化：小写、正斜杠转反斜杠、去掉末尾分隔符。
fn normalize_target(path: &Path) -> String {
    let mut text = path.to_string_lossy().to_lowercase().replace('/', "\\");
    while text.len() > 3 && text.ends_with('\\') {
        text.pop();
    }
    text
}

/// 参数规范化：按引号切词 → 去引号 → 小写 → 排序 → 空格连接（忽略顺序与引号差异）。
fn normalize_args(args: &str) -> String {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for ch in args.chars() {
        match ch {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens.sort();
    tokens.join(" ").to_lowercase()
}

/// 合并使用记录：被丢弃路径的次数累加到保留路径，`last_launch` 取较晚者，
/// 并删除被丢弃路径的记录。返回是否有改动。
pub fn merge_usage(usage: &mut Vec<LaunchUsage>, merged: &[(PathBuf, PathBuf)]) -> bool {
    if merged.is_empty() {
        return false;
    }
    let mut changed = false;
    for (kept, dropped) in merged {
        let kept_key = usage_key(kept);
        let dropped_key = usage_key(dropped);
        if kept_key == dropped_key {
            continue;
        }
        let Some(dropped_record) = usage.iter().find(|u| u.key == dropped_key).cloned() else {
            continue;
        };
        match usage.iter_mut().find(|u| u.key == kept_key) {
            Some(kept_record) => {
                kept_record.count = kept_record.count.saturating_add(dropped_record.count);
                kept_record.last_launch = kept_record.last_launch.max(dropped_record.last_launch);
            }
            None => usage.push(LaunchUsage {
                key: kept_key,
                count: dropped_record.count,
                last_launch: dropped_record.last_launch,
            }),
        }
        usage.retain(|u| u.key != dropped_key);
        changed = true;
    }
    changed
}

/// 扫描并返回条目、过滤统计与排序后（截断前）的数量。
fn scan_entries() -> (Vec<Entry>, ScanStats, usize) {
    let _com = ComGuard::new();
    let mut stats = ScanStats::default();
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    // 用户开始菜单（%APPDATA%）在去重时优先，扫描时就要把来源记在条目上。
    let user_root = std::env::var_os("APPDATA")
        .map(|dir| PathBuf::from(dir).join("Microsoft\\Windows\\Start Menu\\Programs"));
    for root in app_roots() {
        let user_menu = user_root.as_deref() == Some(root.as_path());
        collect_apps(&root, 0, &mut apps, &mut seen, &mut stats, user_menu);
    }
    apps.sort_by_key(|e| e.name.to_lowercase());
    let found = apps.len();
    apps.truncate(MAX_APPS);
    (apps, stats, found)
}

/// 用默认程序启动条目。
pub fn launch(entry: &Entry) -> anyhow::Result<()> {
    crate::platform::shell::open_path(&entry.path)
}

/// 使用频率的路径稳定键（Windows 路径大小写不敏感）。
pub fn usage_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// 记录一次启动：次数 +1、更新时间戳；同一路径只保留一条。
pub fn record_launch(usage: &mut Vec<LaunchUsage>, path: &Path, now: u64) {
    let key = usage_key(path);
    if let Some(item) = usage.iter_mut().find(|u| u.key == key) {
        item.count = item.count.saturating_add(1);
        item.last_launch = now;
    } else {
        usage.push(LaunchUsage {
            key,
            count: 1,
            last_launch: now,
        });
    }
    // 上限保护：异常场景（大量临时路径）下也不让配置无限膨胀。
    const MAX_USAGE: usize = 2000;
    if usage.len() > MAX_USAGE {
        usage.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then(b.last_launch.cmp(&a.last_launch))
        });
        usage.truncate(MAX_USAGE);
    }
}

/// 加载时的廉价清理（不做 COM 解析）：只保留仍存在的开始菜单快捷方式。
///
/// 「最近使用」的文件、桌面文件与目录都不是入口，其频率记录在这里直接丢弃。
pub fn prune_usage_paths(usage: &mut Vec<LaunchUsage>) {
    usage.retain(|u| {
        let path = Path::new(&u.key);
        is_link_like(path) && path.exists() && is_under_app_roots(path)
    });
}

/// 扫描完成后的精确清理：只保留本次实际保留的应用入口。
pub fn prune_usage(usage: &mut Vec<LaunchUsage>, entries: &[Entry]) {
    let valid: HashSet<String> = entries.iter().map(|e| usage_key(&e.path)).collect();
    usage.retain(|u| valid.contains(&u.key));
}

/// 按「最近打开」重排条目：「常用」组在前（最近启动倒序，同一时间再按次数降序，
/// 再按名称），其余条目保持扫描时的分组与名称顺序。
///
/// 没有任何使用记录时不会生成「常用」组，列表退回原有的按名称排序。
pub fn order_entries(entries: Vec<Entry>, usage: &[LaunchUsage]) -> Vec<Entry> {
    let mut frequent: Vec<(u32, u64, Entry)> = entries
        .iter()
        .filter_map(|entry| {
            let key = usage_key(&entry.path);
            usage
                .iter()
                .find(|u| u.key == key && u.count > 0)
                .map(|u| (u.count, u.last_launch, entry.clone()))
        })
        .collect();
    // 主键是最近打开时间；次数只在同一时间戳时作为次级比较。
    frequent.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.0.cmp(&a.0))
            .then_with(|| a.2.name.to_lowercase().cmp(&b.2.name.to_lowercase()))
    });
    let mut out: Vec<Entry> = Vec::with_capacity(entries.len());
    let mut seen: HashSet<String> = HashSet::new();
    for (_, _, mut entry) in frequent {
        if seen.insert(usage_key(&entry.path)) {
            entry.group = Group::Frequent;
            out.push(entry);
        }
    }
    out.extend(
        entries
            .into_iter()
            .filter(|e| !seen.contains(&usage_key(&e.path))),
    );
    out
}

/// 条目的使用状态：`(是否用过, 最近启动时间, 次数)`。
pub fn usage_state(usage: &[LaunchUsage], entry: &Entry) -> (bool, u64, u32) {
    let key = usage_key(&entry.path);
    match usage.iter().find(|u| u.key == key && u.count > 0) {
        Some(u) => (true, u.last_launch, u.count),
        None => (false, 0, 0),
    }
}

/// 搜索命中排序：最近打开优先。
///
/// 完整优先级链：
/// 1. 用过的排在从未使用的前面；
/// 2. 最近启动时间倒序（越近越前）；
/// 3. 次数降序（只在时间戳相同时生效，不会让"很久以前的高频"压过最近打开）；
/// 4. 命中档位（直含 > 全拼前缀 > 全拼子串 > 首字母前缀 > 首字母子串）；
/// 5. 原有列表顺序（名称，扫描时已排好）。
///
/// 第 4 档实际上只对"两条都从未使用过"起作用——都用过时第 1/2 档已经分出先后，
/// 都未用过时第 2/3 档全相等。
pub fn sort_search_hits(hits: &mut Vec<(MatchTier, usize, &Entry)>, usage: &[LaunchUsage]) {
    let mut decorated: Vec<(bool, u64, u32, MatchTier, usize, &Entry)> = hits
        .drain(..)
        .map(|(tier, order, entry)| {
            let (used, last, count) = usage_state(usage, entry);
            (used, last, count, tier, order, entry)
        })
        .collect();
    decorated.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.4.cmp(&b.4))
    });
    hits.extend(
        decorated
            .into_iter()
            .map(|(_, _, _, tier, order, entry)| (tier, order, entry)),
    );
}

/// 启动台排序 + 搜索的纯函数；缓存与逐帧重算共用同一条实现路径。
///
/// 返回 `(按常用/最近排序的条目, 命中条目在其中的下标)`。`indexes` 缺失时退化为
/// 名称直匹配（与扫描前的旧行为一致）。
pub fn ordered_search(
    entries: &[Entry],
    indexes: &std::collections::HashMap<PathBuf, NameIndex>,
    query: &str,
    usage: &[LaunchUsage],
) -> (Vec<Entry>, Vec<usize>) {
    let query = normalize_query(query);
    let ordered = order_entries(entries.to_vec(), usage);
    let filtered = if query.is_empty() {
        (0..ordered.len()).collect()
    } else {
        let mut hits: Vec<(MatchTier, usize, &Entry)> = ordered
            .iter()
            .enumerate()
            .filter_map(|(order, entry)| {
                let tier = match indexes.get(entry.path.as_path()) {
                    Some(index) => match_tier(index, &query)?,
                    None => {
                        if normalize_query(&entry.name).contains(&query) {
                            MatchTier::Direct
                        } else {
                            return None;
                        }
                    }
                };
                Some((tier, order, entry))
            })
            .collect();
        sort_search_hits(&mut hits, usage);
        hits.into_iter().map(|(_, order, _)| order).collect()
    };
    (ordered, filtered)
}

/// 分页后的每页条目区间（`start..end`，下标针对过滤后的列表）。
pub type PageRanges = Vec<std::ops::Range<usize>>;

/// 常用中文应用的中英别名。
///
/// 拼音只能解决「中文名 → 拼音」；像「腾讯会议」这类条目本身没有英文名，
/// 用 `tencent` 不该搜不到。这里给最常见的桌面应用补一层别名（名称包含左侧
/// 关键词时，右侧英文串也进索引）。表是有意保持很小的人工数据，缺失时只退化为
/// 拼音/直匹配，不影响其它条目。
const APP_ALIASES: &[(&str, &str)] = &[
    ("企业微信", "wecom wechat work"),
    ("腾讯会议", "tencent meeting"),
    ("腾讯文档", "tencent docs"),
    ("腾讯视频", "tencent video"),
    ("微信", "wechat"),
    ("QQ音乐", "qq music"),
    ("QQ", "qq"),
    ("钉钉", "dingtalk"),
    ("飞书", "feishu lark"),
    ("支付宝", "alipay"),
    ("淘宝", "taobao"),
    ("天猫", "tmall"),
    ("京东", "jd"),
    ("拼多多", "pinduoduo"),
    ("百度网盘", "baidu netdisk"),
    ("百度", "baidu"),
    ("网易云音乐", "netease cloud music"),
    ("迅雷", "thunder"),
    ("爱奇艺", "iqiyi"),
    ("优酷", "youku"),
    ("哔哩哔哩", "bilibili"),
    ("抖音", "douyin tiktok"),
    ("快手", "kuaishou"),
    ("小红书", "xiaohongshu rednote"),
    ("美团", "meituan"),
    ("饿了么", "eleme"),
    ("高德地图", "amap gaode"),
    ("向日葵", "sunlogin"),
    ("福昕", "foxit"),
];

/// 单个条目保留的拼音变体上限。
///
/// 多音字按「数据里的常用读音优先、其余读音一并展开」的策略建索引；遇到连续多个
/// 多音字时组合会指数增长，超过上限就只保留已展开的变体，避免极端名字把索引撑大。
const MAX_PINYIN_VARIANTS: usize = 8;

/// 单个条目的搜索索引：归一化名称 + 全拼/首字母变体。扫描完成时一次性构建。
#[derive(Clone, Debug, Default)]
pub struct NameIndex {
    /// 小写、去空白、全角转半角后的名称，用于直接子串命中。
    normalized: String,
    /// 全拼变体（无声调，多音字展开）。
    full: Vec<String>,
    /// 首字母变体（中文取每个字拼音首字母，英文取每个单词首字母）。
    initials: Vec<String>,
}

/// 命中档次，数值越小排序越靠前。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchTier {
    /// 名称（归一化后）直接包含查询。
    Direct = 0,
    /// 全拼前缀。
    FullPrefix = 1,
    /// 全拼子串。
    FullSub = 2,
    /// 首字母前缀。
    InitialsPrefix = 3,
    /// 首字母子串。
    InitialsSub = 4,
}

/// 归一化搜索输入与名称：转小写、去掉空白（含全角空格）、全角 ASCII 转半角。
pub fn normalize_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            ' ' | '\t' | '\u{3000}' => continue,
            '\u{FF01}'..='\u{FF5E}' => {
                let half = char::from_u32(u32::from(ch) - 0xFEE0).unwrap_or(ch);
                out.push(half.to_ascii_lowercase());
            }
            _ => out.push(ch.to_ascii_lowercase()),
        }
    }
    out
}

/// 为一个条目名建立搜索索引。
pub fn build_name_index(name: &str) -> NameIndex {
    use pinyin::ToPinyinMulti;

    let normalized = normalize_query(name);
    // 每个变体同时维护全拼与首字母，保证一次读音选择同时作用于两者。
    let mut variants: Vec<(String, String)> = vec![(String::new(), String::new())];
    let mut prev_is_word = false;

    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            let lower = ch.to_ascii_lowercase();
            for (full, initials) in variants.iter_mut() {
                full.push(lower);
                if !prev_is_word {
                    // 英文单词首字母也进首字母串：Visual Studio Code → vsc。
                    initials.push(lower);
                }
            }
            prev_is_word = true;
            continue;
        }
        prev_is_word = false;
        if ch.is_ascii() {
            // 标点、空白等只作分隔，不参与匹配。
            continue;
        }

        let mut readings: Vec<&'static str> = Vec::new();
        if let Some(multi) = ch.to_pinyin_multi() {
            for py in multi.into_iter() {
                let plain = py.plain();
                if !readings.contains(&plain) {
                    readings.push(plain);
                }
            }
        }
        let Some(primary) = readings.first().copied() else {
            continue;
        };

        if readings.len() > 1 && variants.len() * readings.len() <= MAX_PINYIN_VARIANTS {
            let mut expanded = Vec::with_capacity(variants.len() * readings.len());
            for (full, initials) in &variants {
                for reading in &readings {
                    let mut f = String::with_capacity(full.len() + reading.len());
                    f.push_str(full);
                    f.push_str(reading);
                    let mut i = String::with_capacity(initials.len() + 1);
                    i.push_str(initials);
                    if let Some(c) = reading.chars().next() {
                        i.push(c);
                    }
                    expanded.push((f, i));
                }
            }
            variants = expanded;
        } else {
            for (full, initials) in variants.iter_mut() {
                full.push_str(primary);
                if let Some(c) = primary.chars().next() {
                    initials.push(c);
                }
            }
        }
    }

    let mut full: Vec<String> = Vec::with_capacity(variants.len());
    let mut initials: Vec<String> = Vec::with_capacity(variants.len());
    for (f, i) in variants {
        if !full.contains(&f) {
            full.push(f);
        }
        if !initials.contains(&i) {
            initials.push(i);
        }
    }
    // 中英别名：名称包含关键词时把英文别名并入全拼/首字母集合。
    for (key, alias) in APP_ALIASES {
        if !name.contains(key) {
            continue;
        }
        let joined: String = alias
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        if !joined.is_empty() && !full.contains(&joined) {
            full.push(joined);
        }
        let alias_initials = alias
            .split_whitespace()
            .filter_map(|word| word.chars().next())
            .collect::<String>();
        if !alias_initials.is_empty() && !initials.contains(&alias_initials) {
            initials.push(alias_initials);
        }
    }

    NameIndex {
        normalized,
        full,
        initials,
    }
}

/// 查询命中档次；`None` 表示不命中。`query` 需已归一化且非空。
pub fn match_tier(index: &NameIndex, query: &str) -> Option<MatchTier> {
    if index.normalized.contains(query) {
        return Some(MatchTier::Direct);
    }
    if index.full.iter().any(|full| full.starts_with(query)) {
        return Some(MatchTier::FullPrefix);
    }
    if index.full.iter().any(|full| full.contains(query)) {
        return Some(MatchTier::FullSub);
    }
    if index
        .initials
        .iter()
        .any(|initials| initials.starts_with(query))
    {
        return Some(MatchTier::InitialsPrefix);
    }
    if index
        .initials
        .iter()
        .any(|initials| initials.contains(query))
    {
        return Some(MatchTier::InitialsSub);
    }
    None
}

/// 按可用高度把条目切成若干页。
///
/// 列的排布与纵向用量的计算和实际绘制一致：每页从 `top_pad` 处开始，页首必有一行
/// 分组标题（`title_h`），组切换处再占一行；磁贴行高 `tile_h + gap`。一页放不下
/// 下一项就换页，因此普通页容量 = `cols × rows`（`rows` 由高度算出），只有含组切换
/// 的页少一行；尾页条目不足时保持与前面页相同的网格原点，不拉伸。
pub fn paginate(
    groups: impl Iterator<Item = Group>,
    cols: usize,
    page_h: f32,
    tile_h: f32,
    gap: f32,
    title_h: f32,
    top_pad: f32,
) -> PageRanges {
    let groups: Vec<Group> = groups.collect();
    let n = groups.len();
    let cols = cols.max(1);
    let row_h = tile_h + gap;
    let mut pages = PageRanges::new();
    let mut i = 0;
    while i < n {
        let start = i;
        let mut y = top_pad;
        let mut x = 0usize;
        let mut prev: Option<Group> = None;
        let mut empty = true;
        while i < n {
            let group = groups[i];
            let new_group = prev != Some(group);
            let mut need = 0.0;
            if new_group {
                // 组切换时先把上一组的半行收尾，再占一行标题。
                if !empty && x != 0 {
                    need += row_h;
                }
                need += title_h;
            }
            // 页首无论如何先放一项，避免极小窗口下出现死循环。
            if !empty && y + need + tile_h > page_h {
                break;
            }
            if new_group {
                if !empty && x != 0 {
                    y += row_h;
                    x = 0;
                }
                y += title_h;
                prev = Some(group);
            }
            if x + 1 >= cols {
                x = 0;
                y += row_h;
            } else {
                x += 1;
            }
            i += 1;
            empty = false;
        }
        if i == start {
            i += 1;
        }
        pages.push(start..i);
    }
    pages
}

/// 开始菜单 Programs 根目录（监听线程与扫描共用）。
pub fn app_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(program_data) = std::env::var_os("ProgramData") {
        roots.push(PathBuf::from(program_data).join("Microsoft\\Windows\\Start Menu\\Programs"));
    }
    if let Some(app_data) = std::env::var_os("APPDATA") {
        roots.push(PathBuf::from(app_data).join("Microsoft\\Windows\\Start Menu\\Programs"));
    }
    roots.retain(|p| p.is_dir());
    roots
}

/// 路径是否位于开始菜单 Programs 目录下（大小写不敏感）。
fn is_under_app_roots(path: &Path) -> bool {
    let path = usage_key(path);
    app_roots().iter().any(|root| {
        let root = root.to_string_lossy().to_lowercase();
        path.starts_with(root.trim_end_matches('\\'))
    })
}

fn collect_apps(
    dir: &Path,
    depth: usize,
    out: &mut Vec<Entry>,
    seen: &mut HashSet<String>,
    stats: &mut ScanStats,
    user_menu: bool,
) {
    if depth > MAX_DEPTH || out.len() >= MAX_APPS {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_APPS {
            return;
        }
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_apps(&path, depth + 1, out, seen, stats, user_menu);
            continue;
        }
        stats.scanned += 1;
        if !is_link_like(&path) {
            stats.skip(Skip::PlainFile);
            continue;
        }
        let Some(name) = display_name(&path) else {
            stats.skip(Skip::PlainFile);
            continue;
        };
        if is_uninstaller_or_help(&name) {
            stats.skip(Skip::NameFiltered);
            continue;
        }
        let source = match resolve_entry(&path) {
            Ok(source) => source,
            Err(reason) => {
                stats.skip(reason);
                continue;
            }
        };
        if !seen.insert(path_key(&path)) {
            stats.skip(Skip::Duplicate);
            continue;
        }
        out.push(Entry {
            name,
            path,
            group: Group::Apps,
            is_dir: false,
            target: source.target,
            icon: source.icon,
            dedupe_key: source.dedupe_key,
            user_menu,
            written_ns: source.written_ns,
        });
    }
}

fn is_link_like(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        let e = e.to_ascii_lowercase();
        e == "lnk" || e == "url"
    })
}

/// 展示名：去掉 `.lnk` / `.url` 后缀；普通文件保留完整文件名。
fn display_name(path: &Path) -> Option<String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    let raw = match ext.as_deref() {
        Some("lnk") | Some("url") => path.file_stem()?,
        _ => path.file_name()?,
    };
    let name = raw.to_string_lossy().trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// 名称层面的非入口：卸载程序、安装脚本、帮助/说明文档。
fn is_uninstaller_or_help(name: &str) -> bool {
    const NEEDLES: &[&str] = &[
        "uninstall",
        "卸载",
        "help",
        "帮助",
        "readme",
        "read me",
        "手册",
        "manual",
        "user guide",
        "release notes",
        "更新日志",
        "license",
        "许可协议",
        "modify or remove",
    ];
    const PREFIXES: &[&str] = &["install ", "setup ", "安装"];
    let lower = name.to_lowercase();
    NEEDLES.iter().any(|n| lower.contains(n)) || PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// 条目来源：目标与图标覆盖。扫描时一并解析，后续图标缓存键直接复用。
#[derive(Clone, Debug, Default)]
pub struct EntrySource {
    pub target: Option<PathBuf>,
    pub icon: Option<(PathBuf, i32)>,
    pub dedupe_key: String,
    pub written_ns: u128,
}

/// 快捷方式自身 mtime（Unix 纳秒）；读不到按 0 处理。
fn modified_ns(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos())
}

/// 判断快捷方式是否指向「可启动入口」，同时带回目标/图标位置。
fn resolve_entry(path: &Path) -> Result<EntrySource, Skip> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    let written_ns = modified_ns(path);
    match ext.as_deref() {
        Some("url") => {
            let url = read_url(path).ok_or(Skip::InvalidUrl)?;
            if is_app_protocol(&url) {
                Ok(EntrySource {
                    dedupe_key: format!("url:{}", url.trim()),
                    written_ns,
                    ..EntrySource::default()
                })
            } else {
                Err(Skip::InvalidUrl)
            }
        }
        Some("lnk") => {
            let shortcut = read_shortcut(path)?;
            let icon = shortcut.icon;
            match shortcut.target {
                // 没有文件系统目标：UWP / shell 应用入口（目标存放在 IDList 里），按应用保留，
                // 且用自身路径做键，永不与其它条目合并。
                None => Ok(EntrySource {
                    target: None,
                    icon,
                    dedupe_key: format!("self:{}", normalize_target(path)),
                    written_ns,
                }),
                Some(target) => {
                    if !target.exists() {
                        return Err(Skip::MissingTarget);
                    }
                    if target.is_dir() {
                        return Err(Skip::TargetIsDir);
                    }
                    let target_ext = target
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.to_ascii_lowercase());
                    // MSIX/Store 别名快捷方式常把图标路径当作目标（.ico），仍是可启动应用。
                    if target_ext.as_deref() == Some("ico") {
                        return Ok(EntrySource {
                            dedupe_key: dedupe_key_for(&target, &shortcut.args),
                            target: Some(target),
                            icon,
                            written_ns,
                        });
                    }
                    // `explorer.exe "D:\某目录\"` 是文件夹快捷方式，不是应用入口。
                    if is_explorer(&target) && shortcut_arg_is_dir(&shortcut.args) {
                        return Err(Skip::TargetIsDir);
                    }
                    if is_launchable_ext(target_ext.as_deref()) {
                        Ok(EntrySource {
                            dedupe_key: dedupe_key_for(&target, &shortcut.args),
                            target: Some(target),
                            icon,
                            written_ns,
                        })
                    } else {
                        Err(Skip::TargetNotExecutable)
                    }
                }
            }
        }
        _ => Err(Skip::PlainFile),
    }
}

/// 文件系统目标条目的去重键：目标 + 参数。32/64 位（System32 / SysWOW64）路径不同，
/// 自然不会被合并。
fn dedupe_key_for(target: &Path, args: &str) -> String {
    format!("lnk:{}|{}", normalize_target(target), normalize_args(args))
}

/// `.lnk` 解析结果：目标路径（可能没有）、命令行参数与图标覆盖。
struct Shortcut {
    target: Option<PathBuf>,
    args: String,
    icon: Option<(PathBuf, i32)>,
}

/// 解析 `.lnk`；`Ok(None)` 目标表示没有文件系统目标（UWP/Shell 链接）。
fn read_shortcut(path: &Path) -> Result<Shortcut, Skip> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|_| Skip::Unresolved)?;
        let persist: IPersistFile = link.cast().map_err(|_| Skip::Unresolved)?;
        persist
            .Load(PCWSTR(wide.as_ptr()), STGM_READ)
            .map_err(|_| Skip::Unresolved)?;
        let mut buf = [0u16; 1024];
        // dwFlags = 0：展开环境变量（SLGP_RAWPATH 会返回 `%ProgramFiles%` 原样路径，
        // 导致大量正常快捷方式被误判为「目标不存在」）。
        let target = if link.GetPath(&mut buf, std::ptr::null_mut(), 0).is_ok() {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            (end > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..end])))
        } else {
            None
        };
        let mut args_buf = [0u16; 2048];
        let args = if link.GetArguments(&mut args_buf).is_ok() {
            let end = args_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(args_buf.len());
            String::from_utf16_lossy(&args_buf[..end])
        } else {
            String::new()
        };
        // 图标覆盖：参与磁盘缓存键（同一个目标换图标时缓存必须失效）。
        let mut icon_buf = [0u16; 1024];
        let mut icon_index = 0i32;
        let icon = if link.GetIconLocation(&mut icon_buf, &mut icon_index).is_ok() {
            let end = icon_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(icon_buf.len());
            (end > 0).then(|| {
                (
                    PathBuf::from(String::from_utf16_lossy(&icon_buf[..end])),
                    icon_index,
                )
            })
        } else {
            None
        };
        Ok(Shortcut { target, args, icon })
    }
}

fn is_explorer(target: &Path) -> bool {
    target
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("explorer.exe"))
}

/// 参数里是否是已存在的目录（`explorer.exe "D:\dir\"` 形式的文件夹快捷方式）。
fn shortcut_arg_is_dir(args: &str) -> bool {
    let arg = args.trim().trim_matches('"');
    !arg.is_empty() && Path::new(arg).is_dir()
}

/// 读取 `.url` 里的 `URL=` 字段（兼容 UTF-16 BOM 与 UTF-8/ANSI）。
fn read_url(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let text = if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes))
            .into_owned()
    };
    text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("URL")
            .then(|| value.trim().to_string())
    })
}

/// 网址或应用协议：必须有合法 scheme，且不是本地 `file:` 路径。
fn is_app_protocol(url: &str) -> bool {
    let url = url.trim();
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    if !rest.is_empty()
        && scheme.len() >= 2
        && !rest.starts_with('\\')
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return !scheme.eq_ignore_ascii_case("file");
    }
    false
}

/// 可执行/可启动的目标扩展名（文档、图片等一律不认）。
fn is_launchable_ext(ext: Option<&str>) -> bool {
    matches!(
        ext,
        Some(
            "exe"
                | "com"
                | "bat"
                | "cmd"
                | "msi"
                | "msc"
                | "appref-ms"
                | "application"
                | "jar"
                | "ps1"
                | "vbs"
                | "wsf"
        )
    )
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// 扫描线程的 COM 套间：解析 `.lnk` 需要 `IShellLinkW`。
struct ComGuard(bool);

impl ComGuard {
    fn new() -> Self {
        // RPC_E_CHANGED_MODE（线程已按其它套间初始化）不影响 CoCreateInstance，只是不需要反初始化。
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinyin_full_and_initials() {
        let weixin = build_name_index("微信");
        assert_eq!(match_tier(&weixin, "weixin"), Some(MatchTier::FullPrefix));
        assert_eq!(match_tier(&weixin, "wx"), Some(MatchTier::InitialsPrefix));
        assert_eq!(match_tier(&weixin, "eixin"), Some(MatchTier::FullSub));
        assert_eq!(match_tier(&weixin, "x"), Some(MatchTier::FullSub));
    }

    #[test]
    fn pinyin_mixed_chinese_and_english() {
        let tencent = build_name_index("腾讯会议");
        assert_eq!(
            match_tier(&tencent, "txhy"),
            Some(MatchTier::InitialsPrefix)
        );
        assert_eq!(match_tier(&tencent, "tengxun"), Some(MatchTier::FullPrefix));

        let vsc = build_name_index("Visual Studio Code");
        // 英文名去空格后直接命中（直命中档），无需走拼音档。
        assert_eq!(match_tier(&vsc, "visualstudio"), Some(MatchTier::Direct));
        assert_eq!(match_tier(&vsc, "vsc"), Some(MatchTier::InitialsPrefix));
        assert_eq!(match_tier(&vsc, "studio"), Some(MatchTier::Direct));

        let bili = build_name_index("哔哩哔哩");
        assert_eq!(match_tier(&bili, "bilibili"), Some(MatchTier::FullPrefix));
        assert_eq!(match_tier(&bili, "blbl"), Some(MatchTier::InitialsPrefix));
    }

    #[test]
    fn pinyin_english_alias_for_chinese_only_names() {
        let tencent = build_name_index("腾讯会议");
        assert_eq!(match_tier(&tencent, "tencent"), Some(MatchTier::FullPrefix));
        assert_eq!(
            match_tier(&tencent, "tencentmeeting"),
            Some(MatchTier::FullPrefix)
        );

        let weixin = build_name_index("微信");
        assert_eq!(match_tier(&weixin, "wechat"), Some(MatchTier::FullPrefix));
    }

    #[test]
    fn pinyin_heteronym_indexes_every_reading() {
        let cq = build_name_index("重庆");
        assert_eq!(match_tier(&cq, "chongqing"), Some(MatchTier::FullPrefix));
        assert_eq!(match_tier(&cq, "cq"), Some(MatchTier::InitialsPrefix));
        // 多音字全量建索引的代价：另一种常见读音同样命中（zhongqing 也能搜到重庆）。
        assert_eq!(match_tier(&cq, "zhongqing"), Some(MatchTier::FullPrefix));
    }

    #[test]
    fn pinyin_no_match_and_single_letter() {
        let weixin = build_name_index("微信");
        assert_eq!(match_tier(&weixin, "zzz"), None);
        assert_eq!(match_tier(&weixin, "w"), Some(MatchTier::FullPrefix));
    }

    #[test]
    fn normalize_handles_fullwidth_and_spaces() {
        assert_eq!(normalize_query("Ｗ Ｘ"), "wx");
        assert_eq!(
            normalize_query("  Tencent\u{3000}Meeting "),
            "tencentmeeting"
        );
        assert_eq!(normalize_query("微信"), "微信");
    }

    #[test]
    fn display_name_strips_link_suffix() {
        assert_eq!(
            display_name(Path::new("C:/x/记事本.lnk")).as_deref(),
            Some("记事本")
        );
        assert_eq!(
            display_name(Path::new("C:/x/官网.url")).as_deref(),
            Some("官网")
        );
        assert_eq!(
            display_name(Path::new("C:/x/报告.docx")).as_deref(),
            Some("报告.docx")
        );
    }

    #[test]
    fn uninstaller_and_help_filter() {
        assert!(is_uninstaller_or_help("Uninstall Tool"));
        assert!(is_uninstaller_or_help("卸载 微信"));
        assert!(is_uninstaller_or_help("产品帮助"));
        assert!(is_uninstaller_or_help("Readme"));
        assert!(is_uninstaller_or_help("Modify or Remove MinGW"));
        assert!(is_uninstaller_or_help(
            "Install Additional Tools for Node.js"
        ));
        assert!(!is_uninstaller_or_help("Visual Studio Code"));
        assert!(!is_uninstaller_or_help("WPS Office"));
        assert!(!is_uninstaller_or_help("Visual Studio Installer"));
    }

    #[test]
    fn url_protocol_rules() {
        assert!(is_app_protocol("https://example.com"));
        assert!(is_app_protocol("steam://rungameid/123"));
        assert!(is_app_protocol("mailto:a@b.com"));
        assert!(!is_app_protocol("file:///C:/report.docx"));
        assert!(!is_app_protocol("C:\\Users\\a\\report.docx"));
        assert!(!is_app_protocol(""));
    }

    #[test]
    fn launchable_extensions_exclude_documents() {
        assert!(is_launchable_ext(Some("exe")));
        assert!(is_launchable_ext(Some("appref-ms")));
        assert!(!is_launchable_ext(Some("docx")));
        assert!(!is_launchable_ext(Some("pdf")));
        assert!(!is_launchable_ext(None));
    }

    fn entry(name: &str, path: &str, group: Group) -> Entry {
        Entry {
            name: name.into(),
            path: PathBuf::from(path),
            group,
            is_dir: false,
            target: None,
            icon: None,
            dedupe_key: format!("self:{}", path.to_lowercase()),
            user_menu: false,
            written_ns: 0,
        }
    }

    /// 构造一条「文件系统目标」条目，去重键按真实规则生成。
    fn app_entry(
        name: &str,
        path: &str,
        target: &str,
        args: &str,
        user_menu: bool,
        written_ns: u128,
    ) -> Entry {
        Entry {
            name: name.into(),
            path: PathBuf::from(path),
            group: Group::Apps,
            is_dir: false,
            target: Some(PathBuf::from(target)),
            icon: None,
            dedupe_key: dedupe_key_for(Path::new(target), args),
            user_menu,
            written_ns,
        }
    }

    #[test]
    fn order_entries_prefers_recent_launch_over_count() {
        let entries = vec![
            entry("Bravo", r"C:\apps\b.lnk", Group::Apps),
            entry("Alpha", r"C:\apps\a.lnk", Group::Apps),
            entry("Charlie", r"C:\apps\c.lnk", Group::Apps),
            entry("Echo", r"C:\apps\e.lnk", Group::Apps),
            entry("Delta", r"C:\apps\d.lnk", Group::Apps),
        ];
        let mut usage = Vec::new();
        record_launch(&mut usage, Path::new(r"C:\apps\a.lnk"), 100);
        record_launch(&mut usage, Path::new(r"C:\apps\b.lnk"), 200);
        record_launch(&mut usage, Path::new(r"C:\apps\b.lnk"), 300);
        record_launch(&mut usage, Path::new(r"C:\apps\c.lnk"), 250);
        // Echo 启动过 10 次但很久没打开：按新规则排在最近启动的后面。
        for _ in 0..10 {
            record_launch(&mut usage, Path::new(r"C:\apps\e.lnk"), 50);
        }
        let ordered = order_entries(entries, &usage);
        assert_eq!(
            ordered.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["Bravo", "Charlie", "Alpha", "Echo", "Delta"]
        );
        assert_eq!(ordered[0].group, Group::Frequent);
        assert_eq!(ordered[4].group, Group::Apps);
    }

    #[test]
    fn order_entries_tie_on_time_falls_back_to_count() {
        let entries = vec![
            entry("Alpha", r"C:\apps\a.lnk", Group::Apps),
            entry("Bravo", r"C:\apps\b.lnk", Group::Apps),
        ];
        let mut usage = Vec::new();
        record_launch(&mut usage, Path::new(r"C:\apps\a.lnk"), 200);
        record_launch(&mut usage, Path::new(r"C:\apps\b.lnk"), 200);
        record_launch(&mut usage, Path::new(r"C:\apps\b.lnk"), 200);
        let ordered = order_entries(entries, &usage);
        // 最近时间相同 → 次数多的 Bravo 在前。
        assert_eq!(
            ordered.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["Bravo", "Alpha"]
        );
    }

    #[test]
    fn search_sort_recent_first_and_unused_last() {
        let entries = [
            entry("Alpha", r"C:\apps\a.lnk", Group::Apps),
            entry("Bravo", r"C:\apps\b.lnk", Group::Apps),
            entry("Charlie", r"C:\apps\c.lnk", Group::Apps),
        ];
        let mut usage = Vec::new();
        record_launch(&mut usage, Path::new(r"C:\apps\a.lnk"), 100);
        record_launch(&mut usage, Path::new(r"C:\apps\b.lnk"), 500);
        let mut hits = vec![
            (MatchTier::Direct, 0, &entries[0]),
            (MatchTier::InitialsSub, 1, &entries[1]),
            (MatchTier::Direct, 2, &entries[2]),
        ];
        sort_search_hits(&mut hits, &usage);
        // 最近打开的 Bravo 排第一；Alpha 虽然档位更高但更旧；未使用的 Charlie 最后。
        assert_eq!(
            hits.iter()
                .map(|(_, _, e)| e.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Bravo", "Alpha", "Charlie"]
        );
    }

    #[test]
    fn search_sort_same_time_prefers_more_launches() {
        let entries = [
            entry("Alpha", r"C:\apps\a.lnk", Group::Apps),
            entry("Bravo", r"C:\apps\b.lnk", Group::Apps),
        ];
        let mut usage = Vec::new();
        record_launch(&mut usage, Path::new(r"C:\apps\a.lnk"), 400);
        for _ in 0..5 {
            record_launch(&mut usage, Path::new(r"C:\apps\b.lnk"), 400);
        }
        let mut hits = vec![
            (MatchTier::Direct, 0, &entries[0]),
            (MatchTier::InitialsSub, 1, &entries[1]),
        ];
        sort_search_hits(&mut hits, &usage);
        // 最近时间相同 → 次数多的 Bravo 在前，档位不再起作用。
        assert_eq!(
            hits.iter()
                .map(|(_, _, e)| e.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Bravo", "Alpha"]
        );
    }

    #[test]
    fn search_sort_unused_entries_keep_tier_order() {
        let entries = [
            entry("Alpha", r"C:\apps\a.lnk", Group::Apps),
            entry("Bravo", r"C:\apps\b.lnk", Group::Apps),
            entry("Charlie", r"C:\apps\c.lnk", Group::Apps),
        ];
        let mut hits = vec![
            (MatchTier::InitialsSub, 0, &entries[0]),
            (MatchTier::FullPrefix, 1, &entries[1]),
            (MatchTier::Direct, 2, &entries[2]),
        ];
        sort_search_hits(&mut hits, &[]);
        // 都没启动过 → 按档位：直含 > 全拼前缀 > 首字母子串。
        assert_eq!(
            hits.iter()
                .map(|(_, _, e)| e.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Charlie", "Bravo", "Alpha"]
        );
    }

    #[test]
    fn no_usage_keeps_name_order_without_frequent_group() {
        let entries = vec![
            entry("Alpha", r"C:\apps\a.lnk", Group::Apps),
            entry("Bravo", r"C:\apps\b.lnk", Group::Apps),
        ];
        let ordered = order_entries(entries, &[]);
        assert_eq!(
            ordered.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["Alpha", "Bravo"]
        );
        assert!(ordered.iter().all(|e| e.group == Group::Apps));
    }

    #[test]
    fn usage_record_is_case_insensitive() {
        let dir = std::env::temp_dir().join("deskkeeper_launcher_usage_test");
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("app.lnk");
        std::fs::write(&real, b"x").unwrap();
        let real_str = real.to_string_lossy().to_string();
        let mut usage = Vec::new();
        record_launch(&mut usage, &real, 10);
        record_launch(&mut usage, Path::new(&real_str.to_uppercase()), 20);
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].count, 2);
        assert_eq!(usage[0].last_launch, 20);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_usage_drops_non_entry_records() {
        let dir = std::env::temp_dir().join("deskkeeper_launcher_prune_test");
        std::fs::create_dir_all(&dir).unwrap();
        let kept = dir.join("keep.lnk");
        std::fs::write(&kept, b"x").unwrap();
        let desktop_doc = dir.join("note.txt");
        std::fs::write(&desktop_doc, b"x").unwrap();
        let mut usage = vec![
            LaunchUsage {
                key: usage_key(&kept),
                count: 3,
                last_launch: 9,
            },
            LaunchUsage {
                key: usage_key(&desktop_doc),
                count: 7,
                last_launch: 9,
            },
            LaunchUsage {
                key: r"c:\definitely\missing\path.lnk".into(),
                count: 5,
                last_launch: 1,
            },
        ];
        let entries = vec![entry("Keep", &kept.to_string_lossy(), Group::Apps)];
        prune_usage(&mut usage, &entries);
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].key, usage_key(&kept));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paginate_uses_cols_times_rows_and_keeps_tail_small() {
        // 1000 高、顶部 8、标题 24、行高 116 → 8 行 → 每页 9×8 = 72 项。
        let pages = paginate(
            vec![Group::Apps; 145].into_iter(),
            9,
            1000.0,
            106.0,
            10.0,
            24.0,
            8.0,
        );
        assert_eq!(pages.len(), 3);
        assert_eq!(pages[0], 0..72);
        assert_eq!(pages[1], 72..144);
        assert_eq!(pages[2], 144..145);
    }

    #[test]
    fn paginate_group_title_costs_one_row_on_transition_page() {
        // 4 行容量（每页 36 项）；第 1 页含「常用→应用」切换，少一行 → 27 项。
        let mut groups = vec![Group::Frequent; 5];
        groups.extend(vec![Group::Apps; 40]);
        let pages = paginate(groups.into_iter(), 9, 508.0, 106.0, 10.0, 24.0, 8.0);
        // (508 - 8 - 24) / 116 = 4.1 → 4 行；切换页：标题再占 24 + 收尾半行。
        assert!(pages[0].len() <= 36);
        assert!(pages.iter().all(|p| p.start < p.end));
        assert_eq!(pages.iter().map(|p| p.len()).sum::<usize>(), 45);
        // 区间连续且覆盖全部条目。
        for pair in pages.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
        }
        assert_eq!(pages.last().unwrap().end, 45);
    }

    #[test]
    fn paginate_never_deadloops_on_tiny_height() {
        let pages = paginate(
            vec![Group::Apps; 3].into_iter(),
            9,
            10.0,
            106.0,
            10.0,
            24.0,
            8.0,
        );
        assert_eq!(pages, vec![0..1, 1..2, 2..3]);
    }

    #[test]
    fn prune_usage_paths_keeps_only_existing_start_menu_links() {
        let dir = std::env::temp_dir().join("deskkeeper_launcher_paths_test");
        std::fs::create_dir_all(&dir).unwrap();
        let link = dir.join("app.lnk");
        std::fs::write(&link, b"x").unwrap();
        let mut usage = vec![
            LaunchUsage {
                key: usage_key(&link),
                count: 1,
                last_launch: 1,
            },
            LaunchUsage {
                key: usage_key(&dir),
                count: 2,
                last_launch: 2,
            },
        ];
        prune_usage_paths(&mut usage);
        // 临时目录不在开始菜单根下，两条都会被清掉（验证结构判定生效）。
        assert!(usage.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dedupe_merges_same_target_and_args() {
        let user =
            r"C:\Users\Neil\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Firefox.lnk";
        let machine = r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Firefox.lnk";
        let entries = vec![
            app_entry(
                "Firefox",
                machine,
                r"C:\Program Files\Mozilla Firefox\firefox.exe",
                "",
                false,
                10,
            ),
            app_entry(
                "Firefox",
                user,
                r"C:\Program Files\mozilla firefox\FIREFOX.EXE",
                "",
                true,
                20,
            ),
        ];
        let (out, stats) = dedupe_entries(entries, true);
        assert_eq!(out.len(), 1);
        assert_eq!(stats.groups, 1);
        assert_eq!((stats.before, stats.after), (2, 1));
        assert_eq!(out[0].path, PathBuf::from(user));
        assert_eq!(
            stats.merged,
            vec![(PathBuf::from(user), PathBuf::from(machine))]
        );
    }

    #[test]
    fn dedupe_ignores_arg_order_and_quotes() {
        let a = app_entry(
            "Editor",
            r"C:\m\Editor.lnk",
            r"C:\Apps\editor.exe",
            r#"--profile "C:\Profiles\A" --new"#,
            false,
            1,
        );
        let b = app_entry(
            "Editor",
            r"C:\u\Editor.lnk",
            r"C:\apps\EDITOR.exe",
            r"--new --profile C:\Profiles\A",
            true,
            2,
        );
        let (out, stats) = dedupe_entries(vec![a, b], true);
        assert_eq!(out.len(), 1);
        assert_eq!(stats.groups, 1);
    }

    #[test]
    fn dedupe_keeps_different_args() {
        let normal = app_entry(
            "Firefox",
            r"C:\u\Firefox.lnk",
            r"C:\Program Files\Mozilla Firefox\firefox.exe",
            "",
            true,
            1,
        );
        let private = app_entry(
            "Firefox 隐私浏览",
            r"C:\u\Firefox 隐私浏览.lnk",
            r"C:\Program Files\Mozilla Firefox\firefox.exe",
            "-private-window",
            true,
            2,
        );
        let (out, stats) = dedupe_entries(vec![normal, private], true);
        assert_eq!(out.len(), 2, "参数有实质差异时不能合并");
        assert_eq!(stats.groups, 0);
    }

    #[test]
    fn dedupe_keeps_32_and_64_bit_targets() {
        // 真实路径：ODBC 32/64、Application Verifier WOW/X64。
        let entries = vec![
            app_entry(
                "ODBC Data Sources (32-bit)",
                r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Administrative Tools\ODBC Data Sources (32-bit).lnk",
                r"C:\WINDOWS\syswow64\odbcad32.exe",
                "",
                false,
                1,
            ),
            app_entry(
                "ODBC Data Sources (64-bit)",
                r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Administrative Tools\ODBC Data Sources (64-bit).lnk",
                r"C:\WINDOWS\system32\odbcad32.exe",
                "",
                false,
                2,
            ),
            app_entry(
                "Application Verifier (WOW)",
                r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Windows Kits\Application Verifier (X86)\Application Verifier (WOW).lnk",
                r"C:\Windows\SysWOW64\appverif.exe",
                "",
                false,
                3,
            ),
            app_entry(
                "Application Verifier (X64)",
                r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Windows Kits\Application Verifier (X64)\Application Verifier (X64).lnk",
                r"C:\Windows\System32\appverif.exe",
                "",
                false,
                4,
            ),
        ];
        let (out, stats) = dedupe_entries(entries, true);
        assert_eq!(out.len(), 4, "32/64 位目标不同，必须全部保留");
        assert_eq!(stats.groups, 0);
    }

    #[test]
    fn dedupe_prefers_user_menu_then_cjk_then_short_name_then_newer() {
        let target = r"C:\Apps\same.exe";
        // 规则 1：用户开始菜单优先。
        let (out, _) = dedupe_entries(
            vec![
                app_entry("Same", r"C:\m\a.lnk", target, "", false, 99),
                app_entry("Same", r"C:\u\b.lnk", target, "", true, 1),
            ],
            true,
        );
        assert!(out[0].user_menu);

        // 规则 2：同层级按中日韩字符优先。
        let (out, _) = dedupe_entries(
            vec![
                app_entry("Firefox", r"C:\m\a.lnk", target, "", false, 99),
                app_entry("火狐", r"C:\m\b.lnk", target, "", false, 1),
            ],
            true,
        );
        assert_eq!(out[0].name, "火狐");

        // 规则 3：名字更短优先。
        let (out, _) = dedupe_entries(
            vec![
                app_entry("DBeaver Community", r"C:\m\a.lnk", target, "", false, 99),
                app_entry("DBeaver", r"C:\m\b.lnk", target, "", false, 1),
            ],
            true,
        );
        assert_eq!(out[0].name, "DBeaver");

        // 规则 4：最后按快捷方式 mtime 较新优先。
        let (out, _) = dedupe_entries(
            vec![
                app_entry("DBeaver", r"C:\m\a.lnk", target, "", false, 10),
                app_entry("DBeaver", r"C:\m\b.lnk", target, "", false, 20),
            ],
            true,
        );
        assert_eq!(out[0].path, PathBuf::from(r"C:\m\b.lnk"));
    }

    #[test]
    fn dedupe_disabled_keeps_everything() {
        let target = r"C:\Apps\same.exe";
        let entries = vec![
            app_entry("Same", r"C:\m\a.lnk", target, "", false, 1),
            app_entry("Same", r"C:\m\b.lnk", target, "", false, 2),
        ];
        let (out, stats) = dedupe_entries(entries, false);
        assert_eq!(out.len(), 2);
        assert_eq!(stats.groups, 0);
        assert_eq!((stats.before, stats.after), (2, 2));
        assert!(stats.merged.is_empty());
    }

    #[test]
    fn merge_usage_accumulates_and_drops_removed_paths() {
        let kept = PathBuf::from(r"C:\u\Firefox.lnk");
        let dropped = PathBuf::from(r"C:\m\Firefox.lnk");
        let mut usage = vec![
            LaunchUsage {
                key: usage_key(&kept),
                count: 2,
                last_launch: 5,
            },
            LaunchUsage {
                key: usage_key(&dropped),
                count: 3,
                last_launch: 7,
            },
        ];
        assert!(merge_usage(&mut usage, &[(kept.clone(), dropped.clone())]));
        assert_eq!(usage.len(), 1, "被删路径的记录必须清掉");
        assert_eq!(usage[0].key, usage_key(&kept));
        assert_eq!(usage[0].count, 5, "次数累加");
        assert_eq!(usage[0].last_launch, 7, "取较晚的启动时间");
    }

    const PROGRAMS: &str = r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs";

    #[test]
    fn name_rule_hits_components_but_not_products() {
        for name in [
            "Visual Studio Installer",
            "WSL Settings",
            "火绒日志",
            "TortoiseSVN 设置",
            "Foo Updater",
            "Bar Help",
        ] {
            assert!(e_name_rule(name).is_some(), "{name} 应命中名称规则");
        }
        for name in [
            "腾讯文档",
            "Firefox 隐私浏览",
            "Firefox",
            "Windows PowerShell",
        ] {
            assert!(e_name_rule(name).is_none(), "{name} 不应命中名称规则");
        }
    }

    #[test]
    fn sibling_rule_hides_tortoisesvn_components() {
        let entries = vec![
            app_entry(
                "TortoiseSVN",
                &format!("{PROGRAMS}\\TortoiseSVN\\TortoiseSVN.lnk"),
                r"C:\Program Files\TortoiseSVN\bin\TortoiseProc.exe",
                "",
                false,
                1,
            ),
            app_entry(
                "TortoiseSVN Repository Browser",
                &format!("{PROGRAMS}\\TortoiseSVN\\Repository Browser.lnk"),
                r"C:\Program Files\TortoiseSVN\bin\TortoiseProc.exe",
                "/command:repobrowser",
                false,
                1,
            ),
            app_entry(
                "TortoiseIDiff",
                &format!("{PROGRAMS}\\TortoiseSVN\\TortoiseIDiff.lnk"),
                r"C:\Program Files\TortoiseSVN\bin\TortoiseIDiff.exe",
                "",
                false,
                1,
            ),
            app_entry(
                "TortoiseMerge",
                &format!("{PROGRAMS}\\TortoiseSVN\\TortoiseMerge.lnk"),
                r"C:\Program Files\TortoiseSVN\bin\TortoiseMerge.exe",
                "",
                false,
                1,
            ),
            app_entry(
                "Settings",
                &format!("{PROGRAMS}\\TortoiseSVN\\Settings.lnk"),
                r"C:\Program Files\TortoiseSVN\bin\TortoiseProc.exe",
                "/command:settings",
                false,
                1,
            ),
        ];
        let (out, stats) = filter_entries(entries, true, &[], &[]);
        assert_eq!(out.len(), 1, "只应保留 TortoiseSVN 主入口");
        assert_eq!(out[0].name, "TortoiseSVN");
        assert_eq!((stats.name, stats.sibling, stats.vs), (1, 3, 0));
    }

    #[test]
    fn sibling_rule_keeps_office_and_windows_tools() {
        let entries = vec![
            app_entry(
                "Word",
                &format!("{PROGRAMS}\\Word.lnk"),
                r"C:\Program Files\Microsoft Office\root\Office16\WINWORD.EXE",
                "",
                false,
                1,
            ),
            app_entry(
                "Excel",
                &format!("{PROGRAMS}\\Excel.lnk"),
                r"C:\Program Files\Microsoft Office\root\Office16\EXCEL.EXE",
                "",
                false,
                1,
            ),
            app_entry(
                "PowerPoint",
                &format!("{PROGRAMS}\\PowerPoint.lnk"),
                r"C:\Program Files\Microsoft Office\root\Office16\POWERPNT.EXE",
                "",
                false,
                1,
            ),
            app_entry(
                "Command Prompt",
                &format!("{PROGRAMS}\\System Tools\\Command Prompt.lnk"),
                r"C:\Windows\System32\cmd.exe",
                "",
                false,
                1,
            ),
            app_entry(
                "Task Manager",
                &format!("{PROGRAMS}\\System Tools\\Task Manager.lnk"),
                r"C:\Windows\System32\Taskmgr.exe",
                "",
                false,
                1,
            ),
            app_entry(
                "Event Viewer",
                &format!("{PROGRAMS}\\System Tools\\Event Viewer.lnk"),
                r"C:\Windows\System32\eventvwr.exe",
                "",
                false,
                1,
            ),
        ];
        let (out, stats) = filter_entries(entries, true, &[], &[]);
        assert_eq!(out.len(), 6, "Office 与系统工具不能互相折叠");
        assert_eq!((stats.name, stats.sibling, stats.vs), (0, 0, 0));
    }

    #[test]
    fn vs_variants_hidden_but_node_and_mingw_kept() {
        let entries = vec![
            app_entry(
                "x64 Native Tools Command Prompt for VS 2022",
                "C:\\a.lnk",
                r"C:\Windows\System32\cmd.exe",
                "/k VsDevCmd",
                false,
                1,
            ),
            app_entry(
                "x86 Native Tools Command Prompt for VS 2022",
                "C:\\b.lnk",
                r"C:\Windows\System32\cmd.exe",
                "/k VsDevCmd -arch=x86",
                false,
                1,
            ),
            app_entry(
                "Developer Command Prompt for VS 2022",
                "C:\\c.lnk",
                r"C:\Windows\System32\cmd.exe",
                "/k VsDevCmd",
                false,
                1,
            ),
            app_entry(
                "Developer PowerShell for VS 2022",
                "C:\\d.lnk",
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                "-NoExit",
                false,
                1,
            ),
            app_entry(
                "Command Prompt",
                "C:\\e.lnk",
                r"C:\Windows\System32\cmd.exe",
                "",
                false,
                1,
            ),
            app_entry(
                "Windows PowerShell",
                "C:\\f.lnk",
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                "",
                false,
                1,
            ),
            app_entry(
                "Node.js command prompt",
                "C:\\g.lnk",
                r"C:\Windows\System32\cmd.exe",
                "/k nodevars.bat",
                false,
                1,
            ),
            app_entry(
                "MinGW Command Prompt",
                "C:\\h.lnk",
                r"C:\Windows\System32\cmd.exe",
                "/k mingwvars.bat",
                false,
                1,
            ),
        ];
        let (out, stats) = filter_entries(entries, true, &[], &[]);
        let names: Vec<&str> = out.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(stats.vs, 4);
        assert!(names.contains(&"Command Prompt"));
        assert!(names.contains(&"Windows PowerShell"));
        assert!(names.contains(&"Node.js command prompt"));
        assert!(names.contains(&"MinGW Command Prompt"));
    }

    #[test]
    fn bit_variants_and_private_browsing_are_kept() {
        let entries = vec![
            app_entry(
                "ODBC Data Sources (32-bit)",
                &format!("{PROGRAMS}\\Administrative Tools\\odbc32.lnk"),
                r"C:\WINDOWS\syswow64\odbcad32.exe",
                "",
                false,
                1,
            ),
            app_entry(
                "ODBC Data Sources (64-bit)",
                &format!("{PROGRAMS}\\Administrative Tools\\odbc64.lnk"),
                r"C:\WINDOWS\system32\odbcad32.exe",
                "",
                false,
                1,
            ),
            app_entry(
                "Firefox",
                &format!("{PROGRAMS}\\Firefox.lnk"),
                r"C:\Program Files\Mozilla Firefox\firefox.exe",
                "",
                true,
                1,
            ),
            app_entry(
                "Firefox 隐私浏览",
                &format!("{PROGRAMS}\\Firefox 隐私浏览.lnk"),
                r"C:\Program Files\Mozilla Firefox\private_browsing.exe",
                "",
                true,
                1,
            ),
        ];
        let (out, stats) = filter_entries(entries, true, &[], &[]);
        assert_eq!(out.len(), 4);
        assert_eq!(stats.sibling + stats.name + stats.vs, 0);
    }

    #[test]
    fn ise_bit_variant_is_component_but_odbc_pair_is_not() {
        let dir = r"C:\Windows\System32\WindowsPowerShell\v1.0";
        let entries = vec![
            app_entry(
                "Windows PowerShell",
                "C:\\p1.lnk",
                &format!("{dir}\\powershell.exe"),
                "",
                false,
                1,
            ),
            app_entry(
                "Windows PowerShell ISE 5.1",
                "C:\\p2.lnk",
                &format!("{dir}\\powershell_ise.exe"),
                "",
                false,
                1,
            ),
            app_entry(
                "Windows PowerShell ISE 5.1 (x86)",
                "C:\\p3.lnk",
                &format!("{dir}\\powershell_ise.exe"),
                "",
                false,
                2,
            ),
            app_entry(
                "ODBC Data Sources (32-bit)",
                &format!("{PROGRAMS}\\Administrative Tools\\odbc32.lnk"),
                r"C:\WINDOWS\syswow64\odbcad32.exe",
                "",
                false,
                1,
            ),
            app_entry(
                "ODBC Data Sources (64-bit)",
                &format!("{PROGRAMS}\\Administrative Tools\\odbc64.lnk"),
                r"C:\WINDOWS\system32\odbcad32.exe",
                "",
                false,
                1,
            ),
        ];
        let (out, _) = filter_entries(entries, true, &[], &[]);
        let names: Vec<&str> = out.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(out.len(), 3);
        assert!(names.contains(&"Windows PowerShell"));
        assert!(!names.iter().any(|n| n.contains("ISE")), "ISE 变体应被隐藏");
        assert!(names
            .iter()
            .any(|n| n.contains("ODBC Data Sources (32-bit)")));
        assert!(names
            .iter()
            .any(|n| n.contains("ODBC Data Sources (64-bit)")));
    }

    #[test]
    fn ise_x86_real_shape_is_hidden() {
        let prog = format!("{PROGRAMS}\\Windows PowerShell");
        let entries = vec![
            app_entry(
                "Windows PowerShell (x86)",
                &format!("{prog}\\Windows PowerShell (x86).lnk"),
                r"C:\Windows\SysWOW64\WindowsPowerShell\v1.0\powershell.exe",
                "",
                false,
                1,
            ),
            app_entry(
                "Windows PowerShell ISE 5.1 (x86)",
                &format!("{prog}\\Windows PowerShell ISE 5.1 (x86).lnk"),
                r"C:\WINDOWS\syswow64\WindowsPowerShell\v1.0\PowerShell_ISE.exe",
                "",
                false,
                1,
            ),
        ];
        let (out, stats) = filter_entries(entries, true, &[], &[]);
        assert_eq!(out.len(), 1, "ISE (x86) 应被同目录主条目折叠");
        assert_eq!(stats.sibling, 1);
    }

    #[test]
    fn manual_hide_and_restore() {
        let keep = format!("{PROGRAMS}\\Keep.lnk");
        let gone = format!("{PROGRAMS}\\Gone.lnk");
        let entries = vec![
            app_entry("Keep", &keep, r"C:\Apps\keep.exe", "", false, 1),
            app_entry("Gone", &gone, r"C:\Apps\gone.exe", "", false, 1),
        ];
        let (out, stats) = filter_entries(entries.clone(), true, std::slice::from_ref(&gone), &[]);
        assert_eq!(out.len(), 1);
        assert_eq!(stats.manual, 1);

        let (out, stats) = filter_entries(entries, true, &[], &[]);
        assert_eq!(out.len(), 2, "恢复后条目应重新出现");
        assert_eq!(stats.manual, 0);
    }

    #[test]
    fn filter_disabled_shows_everything() {
        let entries = vec![
            app_entry("Foo Updater", "C:\\a.lnk", r"C:\Apps\foo.exe", "", false, 1),
            app_entry("Foo", "C:\\b.lnk", r"C:\Apps\foo.exe", "", false, 1),
        ];
        let (out, stats) = filter_entries(entries, false, &[], &[]);
        assert_eq!(out.len(), 2);
        assert_eq!(stats.name + stats.sibling + stats.vs + stats.manual, 0);
    }

    #[test]
    fn hidden_entry_usage_is_not_pruned() {
        // 过滤在 prune 之后：被隐藏条目的使用记录必须仍在。
        let hidden = format!("{PROGRAMS}\\火绒日志.lnk");
        let mut usage = vec![LaunchUsage {
            key: usage_key(Path::new(&hidden)),
            count: 4,
            last_launch: 9,
        }];
        let entries = vec![
            app_entry(
                "火绒日志",
                &hidden,
                r"C:\Program Files\Huorong\Sysdiag\HipsLog.exe",
                "",
                false,
                1,
            ),
            app_entry(
                "火绒安全软件",
                &format!("{PROGRAMS}\\火绒安全软件.lnk"),
                r"C:\Program Files\Huorong\Sysdiag\HipsTray.exe",
                "",
                false,
                1,
            ),
        ];
        prune_usage(&mut usage, &entries);
        assert_eq!(usage.len(), 1);
        let (out, _) = filter_entries(entries, true, &[], &[]);
        assert!(out.iter().all(|e| e.name != "火绒日志"));
        assert_eq!(usage.len(), 1, "隐藏条目的使用记录不能被清除");
    }

    fn build_indexes(entries: &[Entry]) -> std::collections::HashMap<PathBuf, NameIndex> {
        entries
            .iter()
            .map(|e| (e.path.clone(), build_name_index(&e.name)))
            .collect()
    }

    /// 迁移前的逐帧实现（作为对照基准，不参与生产代码）。
    fn reference_search(
        entries: &[Entry],
        indexes: &std::collections::HashMap<PathBuf, NameIndex>,
        query: &str,
        usage: &[LaunchUsage],
    ) -> (Vec<Entry>, Vec<usize>) {
        let query = normalize_query(query);
        let ordered = order_entries(entries.to_vec(), usage);
        let filtered = if query.is_empty() {
            (0..ordered.len()).collect()
        } else {
            let mut hits: Vec<(MatchTier, usize, &Entry)> = ordered
                .iter()
                .enumerate()
                .filter_map(|(order, entry)| {
                    let tier = match indexes.get(entry.path.as_path()) {
                        Some(index) => match_tier(index, &query)?,
                        None => {
                            if normalize_query(&entry.name).contains(&query) {
                                MatchTier::Direct
                            } else {
                                return None;
                            }
                        }
                    };
                    Some((tier, order, entry))
                })
                .collect();
            sort_search_hits(&mut hits, usage);
            hits.into_iter().map(|(_, order, _)| order).collect()
        };
        (ordered, filtered)
    }

    fn names(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn ordered_search_matches_per_frame_reference_for_every_input_change() {
        let mut entries = vec![
            entry("微信", r"C:\apps\wechat.lnk", Group::Apps),
            entry("哔哩哔哩", r"C:\apps\bili.lnk", Group::Apps),
            entry("腾讯会议", r"C:\apps\tencent.lnk", Group::Apps),
            entry("无线网络配置工具", r"C:\apps\wlan.lnk", Group::Apps),
            entry("Google Chrome", r"C:\apps\chrome.lnk", Group::Apps),
            entry("Excel", r"C:\apps\excel.lnk", Group::Apps),
        ];
        let mut usage = vec![
            LaunchUsage {
                key: usage_key(Path::new(r"C:\apps\wechat.lnk")),
                count: 1,
                last_launch: 500,
            },
            LaunchUsage {
                key: usage_key(Path::new(r"C:\apps\bili.lnk")),
                count: 1,
                last_launch: 600,
            },
            LaunchUsage {
                key: usage_key(Path::new(r"C:\apps\wlan.lnk")),
                count: 9,
                last_launch: 100,
            },
        ];
        // 查询词变化：逐条对照基准实现（空查询、拼音全拼/首字母、英文、单字母）。
        for query in [
            "", "wx", "weixin", "bi", "bilibili", "tencent", "chrome", "e",
        ] {
            let indexes = build_indexes(&entries);
            let (ordered, filtered) = ordered_search(&entries, &indexes, query, &usage);
            let (ref_ordered, ref_filtered) = reference_search(&entries, &indexes, query, &usage);
            assert_eq!(names(&ordered), names(&ref_ordered), "query={query}");
            assert_eq!(filtered, ref_filtered, "query={query}");
            // 下标必须唯一且指向命中条目。
            let mut unique = filtered.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), filtered.len(), "query={query} 下标重复");
        }

        // 空查询：常用组按最近打开倒序；count=9 但最旧的「无线网络配置工具」垫底。
        let indexes = build_indexes(&entries);
        let (ordered, _) = ordered_search(&entries, &indexes, "", &usage);
        assert_eq!(
            names(&ordered)[..4],
            ["哔哩哔哩", "微信", "无线网络配置工具", "腾讯会议"],
            "常用组顺序"
        );

        // wx：最近打开的微信排在 count=9 的无线前面。
        let (_, filtered) = ordered_search(&entries, &indexes, "wx", &usage);
        let names_wx: Vec<&str> = filtered.iter().map(|&i| ordered[i].name.as_str()).collect();
        assert_eq!(names_wx, ["微信", "无线网络配置工具"]);

        // usage 变化：无线刚启动过 → 排到微信之前；基准结果同步变化。
        usage[2].last_launch = 700;
        let (ordered, filtered) = ordered_search(&entries, &indexes, "wx", &usage);
        let (ref_ordered, ref_filtered) = reference_search(&entries, &indexes, "wx", &usage);
        assert_eq!(names(&ordered), names(&ref_ordered));
        assert_eq!(filtered, ref_filtered);
        assert_eq!(
            filtered
                .iter()
                .map(|&i| ordered[i].name.as_str())
                .collect::<Vec<_>>(),
            ["无线网络配置工具", "微信"]
        );

        // 条目增删：新增一个 wx 条目后索引重建，结果与基准一致且自动进结果。
        entries.push(entry("微信输入法", r"C:\apps\wechat_ime.lnk", Group::Apps));
        let indexes = build_indexes(&entries);
        let (ordered, filtered) = ordered_search(&entries, &indexes, "wx", &usage);
        let (ref_ordered, ref_filtered) = reference_search(&entries, &indexes, "wx", &usage);
        assert_eq!(names(&ordered), names(&ref_ordered));
        assert_eq!(filtered, ref_filtered);
        assert_eq!(filtered.len(), 3);
        entries.pop();
        let indexes = build_indexes(&entries);
        assert_eq!(
            ordered_search(&entries, &indexes, "wx", &usage).1.len(),
            2,
            "条目删除后结果同步收缩"
        );
    }
}
