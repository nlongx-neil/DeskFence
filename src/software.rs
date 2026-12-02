//! 软件分类：把快捷方式（`.lnk`）按目标程序归入六类，供快捷方式盒与启动台筛选。
//!
//! 判定顺序：目标 exe 名精确表 → 安装路径特征 → 显示名 / 备注关键词 → 「其他」。
//! `.lnk` 目标解析复用 `platform::shortcut`（`IShellLinkW`），结果按「路径 + mtime」缓存，
//! 扫描线程预热后 UI 线程只做内存查表；缓存失效（快捷方式被替换）会自动重新判定。

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use crate::config::SoftwareFilter;
use crate::model::{natural_cmp, ItemMeta};

/// 单个快捷方式的判定缓存。
struct Cached {
    mtime: u64,
    class: SoftwareFilter,
    /// 手动标签键（优先目标 exe 路径；解析不到目标时用快捷方式自身路径）。
    tag_key: String,
}

/// 缓存键：小写路径 → 判定结果。
type Cache = Mutex<HashMap<String, Cached>>;

fn cache() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 用户手动指定的软件分类（键为 [`tag_key_of`] 的结果）。
fn tags() -> &'static Mutex<HashMap<String, SoftwareFilter>> {
    static TAGS: OnceLock<Mutex<HashMap<String, SoftwareFilter>>> = OnceLock::new();
    TAGS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 用配置里的手动标签整体替换内存映射（启动时调用）。
pub fn set_tags(map: impl IntoIterator<Item = (String, SoftwareFilter)>) {
    if let Ok(mut guard) = tags().lock() {
        guard.clear();
        guard.extend(map);
    }
}

/// 追加/覆盖一个手动标签。
pub fn set_tag(key: String, class: SoftwareFilter) {
    if let Ok(mut guard) = tags().lock() {
        guard.insert(key, class);
    }
}

/// 移除一个手动标签（恢复内置识别）。
pub fn clear_tag(key: &str) {
    if let Ok(mut guard) = tags().lock() {
        guard.remove(key);
    }
}

fn tag_lookup(key: &str) -> Option<SoftwareFilter> {
    tags().lock().ok().and_then(|guard| guard.get(key).copied())
}

/// 手动标签的稳定键：`.lnk` 能解析到目标时用目标 exe 路径，否则用快捷方式路径。
///
/// 这样同一软件在桌面快捷方式、开始菜单快捷方式之间共享同一个标签。
pub fn tag_key_of(path: &Path) -> String {
    if is_shortcut(path) {
        if let Some(info) = crate::platform::shortcut::resolve(path) {
            if let Some(target) = info.target {
                return normalize_path(&target);
            }
        }
    }
    normalize_path(path)
}

fn normalize_path(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// 是否是会被归入快捷方式盒的条目（仅 `.lnk`；`.url` 属于网页大类）。
pub fn is_shortcut(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
}

fn mtime_of(path: &Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// 已缓存且 mtime 未变的判定结果：(标签键, 内置分类)。
fn cached(path: &Path) -> Option<(String, SoftwareFilter)> {
    let key = normalize_path(path);
    let mtime = mtime_of(path);
    let guard = cache().lock().ok()?;
    let entry = guard.get(&key)?;
    (entry.mtime == mtime).then(|| (entry.tag_key.clone(), entry.class))
}

/// 分类某个快捷方式（自行解析 `.lnk` 目标）；结果缓存到「路径 + mtime」，手动标签优先。
pub fn class_of(path: &Path, name: &str) -> SoftwareFilter {
    let key = normalize_path(path);
    // 直接按路径打的标签最先命中。
    if let Some(class) = tag_lookup(&key) {
        return class;
    }
    if let Some((tag_key, builtin)) = cached(path) {
        return tag_lookup(&tag_key).unwrap_or(builtin);
    }
    let resolved = if is_shortcut(path) {
        crate::platform::shortcut::resolve(path)
    } else {
        None
    };
    let (target, hint) = match &resolved {
        Some(info) => (info.target.as_deref(), info.description.as_str()),
        None => (None, ""),
    };
    class_of_with_target(path, name, target, hint)
}

/// 已知 `.lnk` 目标时直接分类，避免重复解析（启动台扫描线程用）。
///
/// 手动标签按「目标 exe 路径」共享，因此桌面快捷方式与开始菜单快捷方式打一次标就一致。
pub fn class_of_with_target(
    path: &Path,
    name: &str,
    target: Option<&Path>,
    hint: &str,
) -> SoftwareFilter {
    let key = normalize_path(path);
    if let Some(class) = tag_lookup(&key) {
        return class;
    }
    if let Some((tag_key, builtin)) = cached(path) {
        return tag_lookup(&tag_key).unwrap_or(builtin);
    }
    let tag_key = target.map(normalize_path).unwrap_or_else(|| key.clone());
    let mtime = mtime_of(path);
    // 缓存里只存「内置识别结果」；手动标签每次读取时叠加，标签被移除后能立刻恢复。
    let builtin = classify(name, target, hint);
    let class = tag_lookup(&tag_key).unwrap_or(builtin);
    if let Ok(mut guard) = cache().lock() {
        guard.insert(
            key,
            Cached {
                mtime,
                class: builtin,
                tag_key,
            },
        );
    }
    class
}

/// 纯分类逻辑：`name` 为显示名，`target` 为 `.lnk` 目标，`hint` 为备注/描述。
pub fn classify(name: &str, target: Option<&Path>, hint: &str) -> SoftwareFilter {
    let stem = target
        .and_then(|p| p.file_stem())
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if let Some(class) = class_from_stem(&stem) {
        return class;
    }
    if let Some(dir) = target.and_then(|p| p.parent()) {
        let dir = dir.to_string_lossy().to_lowercase().replace('/', "\\");
        if let Some(class) = class_from_path(&dir) {
            return class;
        }
    }
    // 目标 exe 名里带版本号/后缀时（如 "photoshop2024"、"wechat"）用关键词兜底。
    let stem_key = compact(&stem);
    if let Some(class) = class_from_keywords(&stem_key) {
        return class;
    }
    let name = compact(name);
    if let Some(class) = class_from_keywords(&name) {
        return class;
    }
    let hint = compact(hint);
    if let Some(class) = class_from_keywords(&hint) {
        return class;
    }
    SoftwareFilter::Other
}

/// 归一化：小写并去掉空格、标点（保留中日韩字符）。
fn compact(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// 目标 exe 名（不含扩展名）精确匹配。
fn class_from_stem(stem: &str) -> Option<SoftwareFilter> {
    use SoftwareFilter::*;
    Some(match stem {
        // 浏览器
        "chrome" | "msedge" | "firefox" | "opera" | "opera_gx" | "brave" | "vivaldi"
        | "iexplore" | "chromium" | "arc" | "librewolf" | "waterfox" | "maxthon" | "360se"
        | "360se6" | "360chrome" | "qqbrowser" | "sogouexplorer" | "ucbrowser" | "thorium"
        | "liebao" | "2345explorer" | "quark" => Browser,
        // 办公 / 通讯
        "winword" | "excel" | "powerpnt" | "msaccess" | "outlook" | "onenote" | "wps" | "et"
        | "wpp" | "wordpad" | "notepad" | "notepad++" | "notion" | "obsidian" | "xmind"
        | "typora" | "acrobat" | "acrord32" | "foxitreader" | "foxitpdfreader" | "sumatrapdf"
        | "pdfexpert" | "libreoffice" | "soffice" | "onlyoffice" | "visio" | "winproj"
        | "mspub" | "wpspdf" | "olk" | "ms-teams" | "wecom" | "youdaonote" | "youdaodict"
        | "eudic" | "edrawmax" | "mindmaster" | "dingtalk" | "feishu" | "lark" | "wxwork"
        | "wework" | "telegram" | "discord" | "slack" | "zoom" | "wemeetapp" | "wemeet"
        | "tencentmeeting" | "teams" | "skype" | "qq" | "wechat" | "weixin" | "tim" | "foxmail" => {
            Office
        }
        // 开发 / 编程
        "code"
        | "devenv"
        | "idea64"
        | "idea"
        | "pycharm64"
        | "clion64"
        | "webstorm64"
        | "goland64"
        | "rubymine64"
        | "datagrip64"
        | "phpstorm64"
        | "rider64"
        | "studio64"
        | "fleet"
        | "dbeaver"
        | "postman"
        | "apifox"
        | "insomnia"
        | "fiddler"
        | "wireshark"
        | "git-bash"
        | "gitk"
        | "sourcetree"
        | "githubdesktop"
        | "fork"
        | "docker desktop"
        | "dockerdesktop"
        | "vmware"
        | "vmplayer"
        | "virtualbox"
        | "xshell"
        | "xftp"
        | "mobaxterm"
        | "putty"
        | "winscp"
        | "finalshell"
        | "termius"
        | "windterm"
        | "navicat"
        | "navicatpremium"
        | "sqlyog"
        | "heidisql"
        | "redisdesktopmanager"
        | "anotherredisdesktopmanager"
        | "mongodbcompass"
        | "eclipse"
        | "netbeans"
        | "qtcreator"
        | "cursor"
        | "windsurf"
        | "trae"
        | "zed"
        | "sublime_text"
        | "atom"
        | "hbuilderx"
        | "wechatdevtools"
        | "wechatwebdevtools"
        | "devcpp"
        | "codeblocks"
        | "keil"
        | "stm32cubeide"
        | "arduino"
        | "pwsh"
        | "powershell"
        | "wt"
        | "cmder"
        | "conemu"
        | "windowsterminal"
        | "mintty"
        | "unityhub"
        | "unity"
        | "unrealeditor"
        | "ue4editor"
        | "ue5editor"
        | "android studio" => Dev,
        // 设计 / 影音创作
        "photoshop" | "illustrator" | "indesign" | "afterfx" | "animate" | "audition"
        | "lightroom" | "bridge" | "mediaencoder" | "figma" | "sketch" | "affinitydesigner"
        | "affinityphoto" | "affinitypublisher" | "coreldraw" | "corelpp" | "blender"
        | "cinema 4d" | "maya" | "3dsmax" | "3ds max" | "zbrush" | "substancepainter"
        | "substancedesigner" | "houdini" | "rhino" | "acad" | "autocad" | "sketchup" | "revit"
        | "lumion" | "enscape" | "archicad" | "solidworks" | "resolve" | "streamlabs obs"
        | "obs64" | "obs" | "jianying" | "capcut" | "filmora" | "camtasia" | "snagit"
        | "bandicam" | "audacity" | "fl64" | "cubase" | "reaper" | "foobar2000" | "spotify"
        | "qqmusic" | "cloudmusic" | "kugou" | "kuwo" | "vlc" | "potplayer" | "mpc-hc64"
        | "kmplayer" | "qqlive" | "iqiyi" | "youku" | "bilibili" | "meitu" | "meituxiuxiu" => Media,
        // 游戏 / 游戏平台
        "steam"
        | "epicgameslauncher"
        | "wegame"
        | "battle.net"
        | "origin"
        | "eadesktop"
        | "ealauncher"
        | "uplay"
        | "ubisoftconnect"
        | "goggalaxy"
        | "rockstargameslauncher"
        | "socialclub"
        | "minecraftlauncher"
        | "leagueclient"
        | "valorant"
        | "genshinimpact"
        | "starrail"
        | "zenlesszonezero"
        | "hoyoplay"
        | "cs2"
        | "csgo"
        | "dota2"
        | "mumu"
        | "mumulauncher"
        | "ldplayer"
        | "bluestacks"
        | "nox"
        | "xboxapp" => Game,
        // 系统 / 文件工具
        "7zfm" | "7zg" | "7z" | "winrar" | "rar" | "bandizip" | "peazip" | "haozip" | "360zip"
        | "everything" | "listary" | "utools" | "quicker" | "powertoys" | "ccleaner" | "geek"
        | "iobituninstaller" | "360safe" | "360tray" | "qqpcmgr" | "qqpctray" | "drivergenius"
        | "drivethelife" | "ludashi" | "cpuz" | "gpu-z" | "aida64" | "crystaldiskinfo"
        | "crystaldiskmark" | "diskgenius" | "wiztree" | "treesize" | "processhacker"
        | "systeminformer" | "autoruns" | "rufus" | "ventoy" | "balenaetcher" | "ultraiso"
        | "sunloginclient" | "sunlogin" | "todesk" | "anydesk" | "teamviewer" | "rustdesk"
        | "hwinfo64" | "hwinfo" | "afterburner" | "snipaste" | "pixpin" | "sharex"
        | "sogouinput" | "sogoupy" | "qqpinyin" | "baidupinyin" | "baidunetdisk"
        | "aliyundrive" | "alipan" | "thunder" | "xunlei" | "onedrive" | "dropbox" | "nvcplui"
        | "radeonsoftware" | "msiafterburner" | "calculator" | "calc" | "mspaint"
        | "snippingtool" | "systemsettings" | "control" | "taskmgr" | "regedit" | "services"
        | "diskmgmt" | "devmgmt" | "wsl" | "msinfo32" | "perfmon" | "eventvwr" | "cleanmgr"
        | "odbcad32" | "mstsc" => SystemTool,
        _ => return None,
    })
}

/// 安装路径特征（入参已小写、反斜杠分隔）。
fn class_from_path(path: &str) -> Option<SoftwareFilter> {
    use SoftwareFilter::*;
    const RULES: &[(&str, SoftwareFilter)] = &[
        ("\\steam\\steamapps", Game),
        ("\\epic games\\", Game),
        ("\\wegame\\", Game),
        ("\\battle.net\\", Game),
        ("\\riot games\\", Game),
        ("\\mihoyo\\", Game),
        ("\\hoyoplay\\", Game),
        ("\\ubisoft\\", Game),
        ("\\electronic arts\\", Game),
        ("\\rockstar games\\", Game),
        ("\\google\\chrome\\", Browser),
        ("\\microsoft\\edge\\", Browser),
        ("\\mozilla firefox\\", Browser),
        ("\\tencent\\qqbrowser", Browser),
        ("\\sogou\\sogouexplorer", Browser),
        ("\\jetbrains\\", Dev),
        ("\\microsoft vs code\\", Dev),
        ("\\microsoft\\vscode", Dev),
        ("\\docker\\", Dev),
        ("\\git\\", Dev),
        ("\\nodejs\\", Dev),
        ("\\python", Dev),
        ("\\android\\", Dev),
        ("\\unity hub\\", Dev),
        ("\\sublime text", Dev),
        ("\\adobe\\", Media),
        ("\\autodesk\\", Media),
        ("\\blender foundation\\", Media),
        ("\\blackmagic design\\", Media),
        ("\\corel\\", Media),
        ("\\obs-studio\\", Media),
        ("\\kingsoft\\wps", Office),
        ("\\microsoft office\\", Office),
        ("\\tencent\\wechat", Office),
        ("\\tencent\\qq\\", Office),
        ("\\tencent\\qqnt", Office),
        ("\\dingtalk\\", Office),
        ("\\feishu\\", Office),
        ("\\lark\\", Office),
        ("\\wemeet\\", Office),
        ("\\zoom\\", Office),
        ("\\tencent\\qqmusic", Media),
        ("\\7-zip", SystemTool),
        ("\\winrar", SystemTool),
        ("\\bandizip", SystemTool),
        ("\\everything\\", SystemTool),
        ("\\powertoys", SystemTool),
        ("\\ccleaner", SystemTool),
        ("\\huorong\\", SystemTool),
        ("\\360\\", SystemTool),
        ("\\tencent\\qqpcmgr", SystemTool),
        ("\\baidu\\baidunetdisk", SystemTool),
        ("\\aliyundrive\\", SystemTool),
        ("\\todesk\\", SystemTool),
        ("\\sunlogin\\", SystemTool),
    ];
    RULES
        .iter()
        .find(|(needle, _)| path.contains(needle))
        .map(|(_, class)| *class)
}

/// 显示名 / 备注关键词匹配（入参已 [`compact`]）。
///
/// 顺序有意为之：更具体的类别在前，避免「QQ 浏览器」被当成办公的 QQ。
fn class_from_keywords(text: &str) -> Option<SoftwareFilter> {
    use SoftwareFilter::*;
    const RULES: &[(&str, SoftwareFilter)] = &[
        // 浏览器
        ("浏览器", Browser),
        ("browser", Browser),
        ("chrome", Browser),
        ("microsoftedge", Browser),
        ("msedge", Browser),
        ("firefox", Browser),
        ("火狐", Browser),
        ("360se", Browser),
        ("sogouexplorer", Browser),
        ("opera", Browser),
        ("brave", Browser),
        ("vivaldi", Browser),
        ("谷歌浏览器", Browser),
        ("夸克", Browser),
        ("猎豹", Browser),
        ("傲游", Browser),
        ("世界之窗", Browser),
        // 游戏
        ("steam", Game),
        ("epicgames", Game),
        ("wegame", Game),
        ("battlenet", Game),
        ("origin", Game),
        ("ubisoft", Game),
        ("riot", Game),
        ("minecraft", Game),
        ("我的世界", Game),
        ("英雄联盟", Game),
        ("原神", Game),
        ("崩坏", Game),
        ("星穹铁道", Game),
        ("绝区零", Game),
        ("米哈游", Game),
        ("hoyoplay", Game),
        ("游戏", Game),
        ("鸣潮", Game),
        ("无畏契约", Game),
        ("穿越火线", Game),
        ("地下城与勇士", Game),
        ("逆水寒", Game),
        ("剑网3", Game),
        ("梦幻西游", Game),
        ("模拟器", Game),
        ("战网", Game),
        ("暴雪", Game),
        ("育碧", Game),
        ("steam游戏", Game),
        // 开发
        ("visualstudiocode", Dev),
        ("vscode", Dev),
        ("visualstudio", Dev),
        ("intellijidea", Dev),
        ("jetbrains", Dev),
        ("xshell", Dev),
        ("xftp", Dev),
        ("mobaxterm", Dev),
        ("winscp", Dev),
        ("finalshell", Dev),
        ("sourcetree", Dev),
        ("githubdesktop", Dev),
        ("sublimetext", Dev),
        ("pycharm", Dev),
        ("webstorm", Dev),
        ("goland", Dev),
        ("androidstudio", Dev),
        ("dbeaver", Dev),
        ("navicat", Dev),
        ("postman", Dev),
        ("docker", Dev),
        ("虚拟机", Dev),
        ("数据库", Dev),
        ("开发", Dev),
        ("编程", Dev),
        ("代码", Dev),
        ("接口调试", Dev),
        ("抓包", Dev),
        ("终端", Dev),
        ("命令行", Dev),
        ("容器", Dev),
        ("版本控制", Dev),
        ("git", Dev),
        ("svn", Dev),
        // 设计 / 影音
        ("photoshop", Media),
        ("illustrator", Media),
        ("premiere", Media),
        ("aftereffects", Media),
        ("lightroom", Media),
        ("figma", Media),
        ("blender", Media),
        ("autocad", Media),
        ("剪映", Media),
        ("美图", Media),
        ("剪辑", Media),
        ("录屏", Media),
        ("播放器", Media),
        ("potplayer", Media),
        ("vlc", Media),
        ("spotify", Media),
        ("网易云音乐", Media),
        ("qq音乐", Media),
        ("设计", Media),
        ("腾讯视频", Media),
        ("爱奇艺", Media),
        ("优酷", Media),
        ("哔哩哔哩", Media),
        ("bilibili", Media),
        ("芒果", Media),
        ("酷狗", Media),
        ("酷我", Media),
        ("音乐", Media),
        ("视频", Media),
        ("图片", Media),
        ("绘画", Media),
        ("建模", Media),
        ("渲染", Media),
        ("动画", Media),
        ("直播", Media),
        ("达芬奇", Media),
        ("会声会影", Media),
        ("万兴喵影", Media),
        ("影音", Media),
        ("obsstudio", Media),
        ("格式工厂", Media),
        // 系统工具
        ("7zip", SystemTool),
        ("winrar", SystemTool),
        ("bandizip", SystemTool),
        ("everything", SystemTool),
        ("powertoys", SystemTool),
        ("ccleaner", SystemTool),
        ("压缩", SystemTool),
        ("解压", SystemTool),
        ("驱动", SystemTool),
        ("磁盘", SystemTool),
        ("分区", SystemTool),
        ("备份", SystemTool),
        ("卸载", SystemTool),
        ("清理", SystemTool),
        ("优化", SystemTool),
        ("截图", SystemTool),
        ("电脑管家", SystemTool),
        ("安全卫士", SystemTool),
        ("火绒", SystemTool),
        ("控制面板", SystemTool),
        ("任务管理器", SystemTool),
        ("设备管理器", SystemTool),
        ("注册表", SystemTool),
        ("输入法", SystemTool),
        ("网盘", SystemTool),
        ("云盘", SystemTool),
        ("下载", SystemTool),
        ("远程", SystemTool),
        ("硬件", SystemTool),
        ("检测", SystemTool),
        ("测速", SystemTool),
        ("安全", SystemTool),
        ("杀毒", SystemTool),
        ("卫士", SystemTool),
        ("迅雷", SystemTool),
        ("向日葵", SystemTool),
        ("鲁大师", SystemTool),
        ("todesk", SystemTool),
        ("teamviewer", SystemTool),
        ("anydesk", SystemTool),
        ("rustdesk", SystemTool),
        ("wiztree", SystemTool),
        ("diskgenius", SystemTool),
        ("crystaldiskinfo", SystemTool),
        ("aida64", SystemTool),
        ("hwinfo", SystemTool),
        // 办公 / 通讯
        ("微信", Office),
        ("企业微信", Office),
        ("钉钉", Office),
        ("飞书", Office),
        ("腾讯会议", Office),
        ("qq", Office),
        ("wps", Office),
        ("office", Office),
        ("word", Office),
        ("excel", Office),
        ("powerpoint", Office),
        ("outlook", Office),
        ("印象笔记", Office),
        ("有道云笔记", Office),
        ("腾讯文档", Office),
        ("石墨", Office),
        ("语雀", Office),
        ("notion", Office),
        ("obsidian", Office),
        ("xmind", Office),
        ("typora", Office),
        ("pdf", Office),
        ("阿里旺旺", Office),
        ("网易邮箱", Office),
        ("邮箱大师", Office),
        ("福昕", Office),
        ("极光pdf", Office),
        ("万兴pdf", Office),
        ("思维导图", Office),
        ("办公", Office),
        ("文档", Office),
        ("笔记", Office),
        ("邮箱", Office),
        ("会议", Office),
        ("表格", Office),
        ("幻灯片", Office),
        ("演示", Office),
    ];
    RULES
        .iter()
        .find(|(needle, _)| text.contains(needle))
        .map(|(_, class)| *class)
}

/// 筛选是否命中（`All` 命中全部）。
pub fn matches(filter: SoftwareFilter, class: SoftwareFilter) -> bool {
    filter == SoftwareFilter::All || filter == class
}

/// 快捷方式盒当前筛选下的真实下标（保持已按类别排序的顺序）。
pub fn filtered_indices(items: &[ItemMeta], filter: SoftwareFilter) -> Vec<usize> {
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| matches(filter, class_of(&item.path, &item.name)))
        .map(|(index, _)| index)
        .collect()
}

/// 快捷方式盒排序：固定类别顺序（浏览器 → 办公 → 开发 → 影音 → 游戏 → 系统工具 → 其他），
/// 同类别内按名称自然排序。
pub fn sort_items(items: &mut Vec<ItemMeta>) {
    let mut keyed: Vec<(usize, ItemMeta)> = items
        .drain(..)
        .map(|item| (class_of(&item.path, &item.name).index(), item))
        .collect();
    keyed.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| natural_cmp(&a.1.name, &b.1.name))
    });
    items.extend(keyed.into_iter().map(|(_, item)| item));
}

/// 快捷方式盒底部标签：移除数量为 0 的类别、按数量降序，当前选中项即使为 0 也保留。
pub fn visible_tabs(counts: &[usize; 8], selected: SoftwareFilter) -> Vec<(SoftwareFilter, usize)> {
    let mut tabs = vec![(SoftwareFilter::All, counts[0])];
    let mut rest: Vec<(usize, SoftwareFilter, usize)> = SoftwareFilter::TABS
        .iter()
        .enumerate()
        .skip(1)
        .map(|(i, f)| (i, *f, counts[i]))
        .filter(|(_, f, n)| *n > 0 || *f == selected)
        .collect();
    rest.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    tabs.extend(rest.into_iter().map(|(_, f, n)| (f, n)));
    tabs
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn classify_name(name: &str) -> SoftwareFilter {
        classify(name, None, "")
    }

    #[test]
    fn common_apps_by_name() {
        assert_eq!(classify_name("Google Chrome.lnk"), SoftwareFilter::Browser);
        assert_eq!(classify_name("Microsoft Edge.lnk"), SoftwareFilter::Browser);
        assert_eq!(classify_name("微信.lnk"), SoftwareFilter::Office);
        assert_eq!(classify_name("钉钉.lnk"), SoftwareFilter::Office);
        assert_eq!(classify_name("Visual Studio Code.lnk"), SoftwareFilter::Dev);
        assert_eq!(classify_name("Photoshop 2024.lnk"), SoftwareFilter::Media);
        assert_eq!(classify_name("剪映.lnk"), SoftwareFilter::Media);
        assert_eq!(classify_name("Steam.lnk"), SoftwareFilter::Game);
        assert_eq!(classify_name("原神.lnk"), SoftwareFilter::Game);
        assert_eq!(
            classify_name("7-Zip File Manager.lnk"),
            SoftwareFilter::SystemTool
        );
        assert_eq!(classify_name("火绒安全.lnk"), SoftwareFilter::SystemTool);
        assert_eq!(classify_name("未知工具.lnk"), SoftwareFilter::Other);
    }

    #[test]
    fn target_stem_wins_over_display_name() {
        // 显示名是「QQ 浏览器」，但目标 exe 是 chrome → 浏览器（不能被 QQ 抢到办公）。
        let target = PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe");
        assert_eq!(
            classify("QQ浏览器", Some(target.as_path()), ""),
            SoftwareFilter::Browser
        );
        let target = PathBuf::from(r"C:\Program Files\JetBrains\IntelliJ IDEA\bin\idea64.exe");
        assert_eq!(
            classify("IntelliJ IDEA", Some(target.as_path()), ""),
            SoftwareFilter::Dev
        );
    }

    #[test]
    fn vendor_path_rules() {
        let target = PathBuf::from(r"D:\Steam\steamapps\common\Game\game.exe");
        assert_eq!(
            classify("game", Some(target.as_path()), ""),
            SoftwareFilter::Game
        );
        let target = PathBuf::from(r"C:\Program Files\Adobe\Adobe Photoshop\Photoshop.exe");
        assert_eq!(
            classify("Photoshop", Some(target.as_path()), ""),
            SoftwareFilter::Media
        );
        let target = PathBuf::from(r"C:\Program Files (x86)\Tencent\WeChat\WeChat.exe");
        assert_eq!(
            classify("WeChat", Some(target.as_path()), ""),
            SoftwareFilter::Office
        );
    }

    #[test]
    fn tabs_remove_empty_and_keep_selection() {
        let counts = [5, 2, 0, 0, 0, 1, 0, 2];
        let tabs = visible_tabs(&counts, SoftwareFilter::Dev);
        assert_eq!(tabs[0].0, SoftwareFilter::All);
        // 选中的「开发」(0 项) 保留；「浏览器 2」「游戏 1」「其他 2」按数量降序。
        let order: Vec<SoftwareFilter> = tabs.iter().map(|(f, _)| *f).collect();
        assert!(order.contains(&SoftwareFilter::Dev));
        assert_eq!(order[1], SoftwareFilter::Browser);
        assert!(!order.contains(&SoftwareFilter::Office));
    }

    #[test]
    fn common_software_names_are_classified() {
        use SoftwareFilter::*;
        let cases: &[(&str, SoftwareFilter)] = &[
            ("Google Chrome", Browser),
            ("Microsoft Edge", Browser),
            ("Mozilla Firefox", Browser),
            ("360安全浏览器", Browser),
            ("Word", Office),
            ("Excel", Office),
            ("WPS Office", Office),
            ("微信", Office),
            ("企业微信", Office),
            ("钉钉", Office),
            ("飞书", Office),
            ("腾讯会议", Office),
            ("网易邮箱大师", Office),
            ("福昕阅读器", Office),
            ("Notion", Office),
            ("IntelliJ IDEA", Dev),
            ("PyCharm", Dev),
            ("Visual Studio Code", Dev),
            ("Docker Desktop", Dev),
            ("Navicat Premium", Dev),
            ("Postman", Dev),
            ("Xshell", Dev),
            ("GitHub Desktop", Dev),
            ("Photoshop", Media),
            ("Premiere Pro", Media),
            ("After Effects", Media),
            ("AutoCAD", Media),
            ("Blender", Media),
            ("OBS Studio", Media),
            ("剪映专业版", Media),
            ("网易云音乐", Media),
            ("QQ音乐", Media),
            ("腾讯视频", Media),
            ("VLC media player", Media),
            ("PotPlayer", Media),
            ("Steam", Game),
            ("Epic Games Launcher", Game),
            ("WeGame", Game),
            ("原神", Game),
            ("英雄联盟", Game),
            ("鸣潮", Game),
            ("7-Zip", SystemTool),
            ("WinRAR", SystemTool),
            ("Everything", SystemTool),
            ("WizTree", SystemTool),
            ("DiskGenius", SystemTool),
            ("百度网盘", SystemTool),
            ("迅雷", SystemTool),
            ("向日葵", SystemTool),
            ("ToDesk", SystemTool),
            ("搜狗输入法", SystemTool),
            ("火绒安全软件", SystemTool),
            ("鲁大师", SystemTool),
            ("某个没见过的工具", Other),
        ];
        for (name, expected) in cases {
            assert_eq!(classify_name(name), *expected, "{name} 的分类不正确");
        }
    }

    #[test]
    fn manual_tag_is_shared_between_shortcuts_of_same_target() {
        let target = PathBuf::from(r"C:\Program Files\Demo\demo.exe");
        let key = normalize_path(&target);
        set_tag(key.clone(), SoftwareFilter::Office);
        let desktop = PathBuf::from(r"C:\Users\X\Desktop\Demo.lnk");
        let start_menu = PathBuf::from(
            r"C:\Users\X\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Demo.lnk",
        );
        assert_eq!(
            class_of_with_target(&desktop, "Demo", Some(&target), ""),
            SoftwareFilter::Office
        );
        assert_eq!(
            class_of_with_target(&start_menu, "Demo", Some(&target), ""),
            SoftwareFilter::Office
        );
        clear_tag(&key);
        assert_eq!(
            class_of_with_target(&desktop, "Demo", Some(&target), ""),
            SoftwareFilter::Other
        );
    }

    #[test]
    fn manual_tag_overrides_builtin_and_can_be_cleared() {
        let path = PathBuf::from(r"C:\nonexistent\TagTest.lnk");
        let key = normalize_path(&path);
        // 解析不到目标时标签键回退为快捷方式自身路径。
        assert_eq!(tag_key_of(&path), key);
        set_tag(key.clone(), SoftwareFilter::Game);
        assert_eq!(class_of(&path, "Google Chrome"), SoftwareFilter::Game);
        clear_tag(&key);
        // 标签移除后回落到内置识别，不会被缓存里的旧结果粘住。
        assert_eq!(class_of(&path, "Google Chrome"), SoftwareFilter::Browser);
    }

    #[test]
    fn only_lnk_counts_as_shortcut() {
        assert!(is_shortcut(Path::new(r"C:\x\微信.lnk")));
        assert!(is_shortcut(Path::new(r"C:\x\微信.LNK")));
        assert!(!is_shortcut(Path::new(r"C:\x\微信.url")));
        assert!(!is_shortcut(Path::new(r"C:\x\微信.exe")));
    }
}
