//! 配置数据模型、TOML 读写与节流保存线程。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Auto,
    Light,
    Dark,
}

impl ThemeMode {
    pub const ALL: [ThemeMode; 3] = [ThemeMode::Auto, ThemeMode::Light, ThemeMode::Dark];
    pub fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            ThemeMode::Auto => "跟随系统",
            ThemeMode::Light => "浅色",
            ThemeMode::Dark => "深色",
        })
    }
}

/// 界面语言设置；`Auto` 跟随 Windows 显示语言。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LanguageMode {
    #[default]
    Auto,
    Zh,
    En,
    Ja,
    Ko,
    Fr,
    Ru,
}

impl LanguageMode {
    pub const ALL: [LanguageMode; 7] = [
        LanguageMode::Auto,
        LanguageMode::Zh,
        LanguageMode::En,
        LanguageMode::Ja,
        LanguageMode::Ko,
        LanguageMode::Fr,
        LanguageMode::Ru,
    ];

    pub fn label(self) -> &'static str {
        match self {
            LanguageMode::Auto => crate::i18n::tr("跟随系统"),
            LanguageMode::Zh => crate::i18n::Lang::Zh.native_name(),
            LanguageMode::En => crate::i18n::Lang::En.native_name(),
            LanguageMode::Ja => crate::i18n::Lang::Ja.native_name(),
            LanguageMode::Ko => crate::i18n::Lang::Ko.native_name(),
            LanguageMode::Fr => crate::i18n::Lang::Fr.native_name(),
            LanguageMode::Ru => crate::i18n::Lang::Ru.native_name(),
        }
    }

    /// 解析成实际使用的界面语言。
    pub fn resolve(self) -> crate::i18n::Lang {
        match self {
            LanguageMode::Auto => crate::i18n::Lang::detect_system(),
            LanguageMode::Zh => crate::i18n::Lang::Zh,
            LanguageMode::En => crate::i18n::Lang::En,
            LanguageMode::Ja => crate::i18n::Lang::Ja,
            LanguageMode::Ko => crate::i18n::Lang::Ko,
            LanguageMode::Fr => crate::i18n::Lang::Fr,
            LanguageMode::Ru => crate::i18n::Lang::Ru,
        }
    }
}

/// 盒子类型：普通 / 自动归类文件 / 自动归类目录 / 快捷方式 / 剪贴板 / 待办。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BoxKind {
    #[default]
    Normal,
    /// 自动归类盒子：普通文件（按扩展名族分组连续排列）
    Files,
    /// 自动归类盒子：文件夹
    Dirs,
    /// 自动归类盒子：快捷方式（.lnk，按软件类型分组）
    Shortcuts,
    /// 剪贴板历史（数据来自剪贴板 store，不落盘为目录）
    Clipboard,
    /// 待办清单（数据保存在配置中）
    Todo,
}

impl BoxKind {
    pub fn is_group(&self) -> bool {
        matches!(self, BoxKind::Files | BoxKind::Dirs | BoxKind::Shortcuts)
    }

    /// 是否使用磁盘目录承载内容（剪贴板/待办为虚拟盒子）。
    pub fn uses_dir(&self) -> bool {
        matches!(
            self,
            BoxKind::Normal | BoxKind::Files | BoxKind::Dirs | BoxKind::Shortcuts
        )
    }
}

/// 单个文件大类在自动归类时的去向。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GroupTarget {
    /// 文件夹 → 目录盒子，文件 → 文件盒子
    #[default]
    Auto,
    Files,
    Dirs,
    /// 不自动归类
    Off,
}

impl GroupTarget {
    pub const ALL: [GroupTarget; 4] = [
        GroupTarget::Auto,
        GroupTarget::Files,
        GroupTarget::Dirs,
        GroupTarget::Off,
    ];

    pub fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            GroupTarget::Auto => "自动",
            GroupTarget::Files => "文件盒子",
            GroupTarget::Dirs => "目录盒子",
            GroupTarget::Off => "不归类",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SortMode {
    #[default]
    Name,
    Type,
    Modified,
    Size,
}

impl SortMode {
    pub const ALL: [SortMode; 4] = [
        SortMode::Name,
        SortMode::Type,
        SortMode::Modified,
        SortMode::Size,
    ];
    pub fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            SortMode::Name => "名称",
            SortMode::Type => "类型",
            SortMode::Modified => "修改时间",
            SortMode::Size => "大小",
        })
    }
}

/// 拖到已被占用的格子时的处理方式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OccupiedDropMode {
    /// 两项互换格子（默认）
    #[default]
    Swap,
    /// 在落点新建盒子并收纳两项
    NewBox,
}

impl OccupiedDropMode {
    pub fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            OccupiedDropMode::Swap => "交换位置",
            OccupiedDropMode::NewBox => "生成新盒子",
        })
    }
}

/// 桌面图标的棋盘占位：路径键 → 固定占用的格子（显示器序号 + 列/行）。
///
/// 存格子坐标而不是屏幕像素：绘制时由桌面网格按 `monitor + col + row` 换算，
/// DPI/分辨率变化不需要改数据。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopSlot {
    /// 图标路径稳定键（[`crate::model::path_key`] 形式）
    pub key: String,
    /// 显示器序号（`DeskApp::monitors` 的枚举下标）
    pub monitor: usize,
    /// 网格列（自左向右）
    pub col: usize,
    /// 网格行（自上而下）
    pub row: usize,
}

/// 整理层自己记录的桌面图标位置（原生视图坐标）。
///
/// 与 [`DesktopSlot`] 的网格行列分开：棋盘槽位用于网格语义，本记录保存用户最后
/// 摆放的精确坐标，启动时按原值重放，避免网格换算带来的漂移。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayPosition {
    /// 图标路径稳定键（[`crate::model::path_key`] 形式）
    pub key: String,
    /// 原生桌面视图坐标（`IFolderView::GetItemPosition` 的返回值）
    pub x: i32,
    pub y: i32,
}

/// 上次运行时的单块显示器配置（物理像素）。用于重启后沿用上次布局。
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MonitorRecord {
    /// 工作区左上角与尺寸（物理像素，不含任务栏）
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// 该屏有效 DPI 缩放（1.0 = 96 DPI）
    pub scale: f32,
    /// 是否主屏
    pub primary: bool,
}

/// 桌面网格间距下限（物理像素，主屏基准）。
///
/// 桌面图标选中时会放大 12%（每侧 6%），间距必须为这圈外扩留出余量，
/// 否则放大后的选中框会贴到相邻图标或名称。默认值取该下限。
pub const DESKTOP_SPACING_MIN: u32 = 28;
/// 桌面网格间距上限（物理像素，主屏基准）。
pub const DESKTOP_SPACING_MAX: u32 = 48;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopConfig {
    /// 图标像素尺寸（物理像素）
    pub icon_size: u32,
    /// 网格间距（物理像素）
    pub spacing: u32,
    /// 图标与名称之间的间距（逻辑点，按屏 DPI 缩放）
    pub label_gap: f32,
    pub show_labels: bool,
    pub hide_system_icons: bool,
    pub animations: bool,
    /// 盒子背景不透明度（0-255 的 alpha，仅影响背景填充）
    pub box_opacity: u8,
    /// 盒子拖动磁吸开关
    pub snap_enabled: bool,
    /// 盒子磁吸阈值（物理像素）
    pub snap_threshold: u32,
    /// 桌面散落图标的默认排序
    pub sort: SortMode,
    /// 新建盒子的默认尺寸（逻辑点）与配色
    pub box_defaults: BoxDefaults,
    /// 新建盒子的默认内容视图
    pub default_box_view: BoxView,
    /// 新出现的桌面图标自动归类到文件/目录盒子
    pub auto_group: bool,
    /// 首次启动是否已创建过默认分类盒子（用户删除后不再重建）
    pub group_boxes_created: bool,
    /// 各文件大类的去向，下标见 [`crate::model::category_of`]；缺省视为「自动」
    pub category_targets: Vec<GroupTarget>,
    /// 用户手动移出盒子后记录路径，自动归类不再拉回
    pub manual_overrides: Vec<String>,
    /// 桌面图标的用户手动顺序（[`crate::model::path_key`] 形式）。
    ///
    /// **已废弃，仅作一次性迁移输入**：启用棋盘摆放时，程序按此顺序生成
    /// [`Self::slots`] 快照后即清空该字段。之后位置唯一来源是 [`Self::slots`]，
    /// 不再叠加任何排序压缩，避免两套顺序来源互相覆盖。
    pub manual_order: Vec<String>,
    /// 是否启用棋盘占位摆放（拖到任意格固定位置）。
    ///
    /// `false` 且 [`Self::slots`] 为空时按 [`Self::sort`] 紧凑排列；
    /// `true` 时位置唯一来源是 [`Self::slots`]。
    pub board_placement: bool,
    /// 每个图标固定占用的格子（[`DesktopSlot`] 形式）。
    pub slots: Vec<DesktopSlot>,
    /// 整理层桌面图标的精确位置记录（启动重放用，与原生桌面快照互不影响）。
    pub overlay_positions: Vec<OverlayPosition>,
    /// 拖到已占格时的处理方式。
    pub drop_on_occupied: OccupiedDropMode,
    /// 上次运行结束时的显示器配置；重启后先按它校验，避免枚举未稳定时洗掉布局。
    pub last_monitors: Vec<MonitorRecord>,
}

/// 新建盒子的默认外观。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoxDefaults {
    /// 逻辑点（乘以 DPI 缩放后为物理像素）
    pub w: f32,
    pub h: f32,
    pub color: [u8; 3],
    pub alpha: u8,
}

impl Default for BoxDefaults {
    fn default() -> Self {
        Self {
            w: 420.0,
            h: 320.0,
            color: [58, 78, 120],
            alpha: 16,
        }
    }
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            icon_size: 48,
            spacing: DESKTOP_SPACING_MIN,
            label_gap: 4.0,
            show_labels: true,
            hide_system_icons: true,
            animations: true,
            box_opacity: 16,
            snap_enabled: true,
            snap_threshold: 12,
            sort: SortMode::Name,
            box_defaults: BoxDefaults::default(),
            default_box_view: BoxView::default(),
            auto_group: true,
            group_boxes_created: false,
            category_targets: vec![GroupTarget::Auto; crate::model::CATEGORY_COUNT],
            manual_overrides: Vec::new(),
            manual_order: Vec::new(),
            board_placement: false,
            slots: Vec::new(),
            overlay_positions: Vec::new(),
            drop_on_occupied: OccupiedDropMode::default(),
            last_monitors: Vec::new(),
        }
    }
}

/// 待办的重复规则。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RepeatRule {
    /// 只提醒一次
    #[default]
    Once,
    /// 每天同一本地时刻
    Daily,
    /// 工作日（周一至周五）同一本地时刻
    Weekdays,
    /// 固定间隔（每 [`TodoItem::interval_minutes`] 分钟）
    Interval,
}

impl RepeatRule {
    pub const ALL: [RepeatRule; 4] = [
        RepeatRule::Once,
        RepeatRule::Daily,
        RepeatRule::Weekdays,
        RepeatRule::Interval,
    ];

    pub fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            RepeatRule::Once => "一次",
            RepeatRule::Daily => "每天",
            RepeatRule::Weekdays => "工作日",
            RepeatRule::Interval => "周期",
        })
    }

    pub fn is_repeating(self) -> bool {
        !matches!(self, RepeatRule::Once)
    }
}

/// 固定间隔的相位基准（仅在 `repeat = interval` 时生效）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum IntervalBase {
    /// 按到期时刻推进：固定相位，不随完成时间漂移。
    #[default]
    DueTime,
    /// 按完成时刻推进：每次完成后再起算下一个周期。
    CompletionTime,
}

/// 固定间隔的最小粒度（分钟）：低于该值视为噪音，写回时收敛到该值。
pub const MIN_INTERVAL_MIN: u32 = 5;

/// 固定间隔的预设项（分钟）：30 分钟 / 1 小时 / 2 小时 / 4 小时。
pub const INTERVAL_PRESETS_MIN: [u32; 4] = [30, 60, 120, 240];

/// 「只设日期」时的默认提醒时刻（本地分钟，09:00）。
pub const DEFAULT_DAILY_REMINDER_MINUTE: u16 = 9 * 60;

/// 待办项（保存在配置中，不落盘为文件）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TodoItem {
    pub id: String,
    pub text: String,
    pub done: bool,
    /// 当前有效到期点的 UTC epoch 秒；`None` = 无到期时间。
    pub due_at: Option<i64>,
    /// 只设日期：`due_at` 存当天 00:00 本地时间，提醒时刻取全局「每日提醒时刻」。
    pub all_day: bool,
    /// 本地日期（自 1970-01-01 起的天数），日历类重复的锚点。
    pub local_date: Option<i32>,
    /// 本地 0-1439 分钟，日历类重复的锚点。
    pub local_minute: u16,
    /// 重复规则。
    pub repeat: RepeatRule,
    /// 固定间隔的周期长度（分钟，下限 [`MIN_INTERVAL_MIN`]；0 表示未设置）。
    pub interval_min: u32,
    /// 固定间隔的相位基准。
    pub interval_base: IntervalBase,
    /// 提前提醒的分钟数。
    pub lead_min: u16,
    /// 稍后提醒的抑制窗口截止（UTC epoch 秒），不改 `due_at`。
    pub snooze_until: Option<i64>,
    /// 已提醒到的到期点（UTC epoch 秒），用于幂等去重。
    pub last_fired: Option<i64>,
}

impl TodoItem {
    /// 实际生效的周期长度（分钟）；未设置或低于下限时收敛到下限。
    pub fn interval_minutes(&self) -> u32 {
        self.interval_min.max(MIN_INTERVAL_MIN)
    }
}

/// 待办盒排序方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TodoSort {
    /// 手动顺序（新增追加到末尾）
    #[default]
    Manual,
    /// 按名称自然排序
    Name,
    /// 未完成在前，已完成在后（同组保持原顺序）
    Pending,
}

impl TodoSort {
    pub const ALL: [TodoSort; 3] = [TodoSort::Manual, TodoSort::Name, TodoSort::Pending];
    pub fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            TodoSort::Manual => "手动",
            TodoSort::Name => "名称",
            TodoSort::Pending => "未完成优先",
        })
    }
}

/// 盒子内容视图模式（每个盒子独立保存）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoxView {
    /// 大图标网格（原有行为）
    #[default]
    Icon,
    /// 单行一项：小图标 + 名称 + 大小/修改时间
    List,
    /// 缩略图网格：图片/PDF/Office 用系统缩略图，失败回退图标
    Thumb,
}

impl BoxView {
    pub const ALL: [BoxView; 3] = [BoxView::Icon, BoxView::List, BoxView::Thumb];

    pub fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            BoxView::Icon => "图标",
            BoxView::List => "列表",
            BoxView::Thumb => "缩略图",
        })
    }
}

/// 盒子布局（坐标均为虚拟屏幕物理像素）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoxConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: BoxKind,
    /// 剪贴板盒的类型筛选
    #[serde(default)]
    pub clip_filter: ClipFilter,
    /// 文件盒/普通盒的类型 tab 筛选（每盒独立保存）
    #[serde(default)]
    pub file_filter: FileFilter,
    /// 快捷方式盒的软件类型 tab 筛选（每盒独立保存）
    #[serde(default)]
    pub soft_filter: SoftwareFilter,
    /// 待办盒内容
    #[serde(default)]
    pub todos: Vec<TodoItem>,
    /// 待办盒排序方式
    #[serde(default)]
    pub todo_sort: TodoSort,
    /// 盒子内容视图（图标/列表/缩略图），每盒独立持久化
    #[serde(default)]
    pub view: BoxView,
    /// 盒子成员：源文件的绝对路径（虚拟引用，不移动/复制文件）。
    #[serde(default)]
    pub members: Vec<String>,
    /// 用户在盒子内拖动形成的手动顺序（路径 key）；为空时完全按 `sort` 排序。
    #[serde(default)]
    pub manual_order: Vec<String>,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: [u8; 3],
    pub alpha: u8,
    pub collapsed: bool,
    pub locked: bool,
    /// 已关闭：从桌面隐藏，但成员/待办/几何/样式全部保留，可从设置页重新打开。
    #[serde(default)]
    pub closed: bool,
    pub sort: SortMode,
}

impl Default for BoxConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: crate::i18n::tr("新盒子").to_string(),
            kind: BoxKind::Normal,
            clip_filter: ClipFilter::All,
            file_filter: FileFilter::All,
            soft_filter: SoftwareFilter::All,
            todos: Vec::new(),
            todo_sort: TodoSort::Manual,
            view: BoxView::default(),
            members: Vec::new(),
            manual_order: Vec::new(),
            x: 0.0,
            y: 0.0,
            w: 420.0,
            h: 320.0,
            color: [58, 78, 120],
            alpha: 16,
            collapsed: false,
            locked: false,
            closed: false,
            sort: SortMode::Name,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipFilter {
    #[default]
    All,
    Text,
    Image,
    Files,
}

/// 文件盒类型 tab：只做「显示筛选」，不改文件位置，也不参与排序。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileFilter {
    #[default]
    All,
    Docs,
    Sheets,
    Slides,
    Pdf,
    Image,
    Archive,
    /// 音视频、网页、程序、无扩展名与文件夹
    Other,
}

impl FileFilter {
    pub const TABS: [FileFilter; 8] = [
        FileFilter::All,
        FileFilter::Docs,
        FileFilter::Sheets,
        FileFilter::Slides,
        FileFilter::Pdf,
        FileFilter::Image,
        FileFilter::Archive,
        FileFilter::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FileFilter::All => "全部",
            FileFilter::Docs => "文档",
            FileFilter::Sheets => "表格",
            FileFilter::Slides => "演示",
            FileFilter::Pdf => "PDF",
            FileFilter::Image => "图片",
            FileFilter::Archive => "压缩包",
            FileFilter::Other => "其他",
        }
    }
}

/// 快捷方式盒 / 启动台的软件分类筛选。
///
/// 与文件名大类（[`FileFilter`]）独立：软件类型需要解析 `.lnk` 目标才能判断。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SoftwareFilter {
    #[default]
    All,
    /// 浏览器
    Browser,
    /// 办公 / 通讯
    Office,
    /// 开发 / 编程
    Dev,
    /// 影音（设计创作 / 音视频）
    #[serde(rename = "media", alias = "design_media")]
    Media,
    /// 游戏 / 游戏平台
    Game,
    /// 系统 / 文件工具
    SystemTool,
    /// 未识别
    Other,
}

impl SoftwareFilter {
    pub const TABS: [SoftwareFilter; 8] = [
        SoftwareFilter::All,
        SoftwareFilter::Browser,
        SoftwareFilter::Office,
        SoftwareFilter::Dev,
        SoftwareFilter::Media,
        SoftwareFilter::Game,
        SoftwareFilter::SystemTool,
        SoftwareFilter::Other,
    ];

    pub fn index(self) -> usize {
        match self {
            SoftwareFilter::All => 0,
            SoftwareFilter::Browser => 1,
            SoftwareFilter::Office => 2,
            SoftwareFilter::Dev => 3,
            SoftwareFilter::Media => 4,
            SoftwareFilter::Game => 5,
            SoftwareFilter::SystemTool => 6,
            SoftwareFilter::Other => 7,
        }
    }

    pub fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            SoftwareFilter::All => "全部",
            SoftwareFilter::Browser => "浏览器",
            SoftwareFilter::Office => "办公",
            SoftwareFilter::Dev => "开发",
            SoftwareFilter::Media => "影音",
            SoftwareFilter::Game => "游戏",
            SoftwareFilter::SystemTool => "系统工具",
            SoftwareFilter::Other => "其他",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipboardConfig {
    pub enabled: bool,
    pub max_items: usize,
    /// 图片缩略图总容量上限（字节）
    pub max_bytes: u64,
    /// 超过该长度的文本不记录（字符数）
    pub max_text_len: usize,
    pub ignore_password_windows: bool,
    /// 忽略的应用进程名（小写，含 .exe）
    pub ignored_processes: Vec<String>,
    pub auto_paste: bool,
    /// 全局热键描述，如 `Ctrl+Shift+V`
    pub hotkey: String,
    pub capture_images: bool,
    pub capture_files: bool,
}

impl Default for ClipboardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_items: 200,
            max_bytes: 512 * 1024 * 1024,
            max_text_len: 100_000,
            ignore_password_windows: true,
            ignored_processes: vec!["keepass.exe".to_string(), "1password.exe".to_string()],
            auto_paste: true,
            hotkey: "Ctrl+Shift+V".to_string(),
            capture_images: true,
            capture_files: true,
        }
    }
}

/// 截图与文字识别的全局设置。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenshotConfig {
    pub enabled: bool,
    /// 截图全局热键（`Ctrl+Alt+A` 形式）。
    pub hotkey: String,
    /// 恢复历史贴图的全局热键（`Ctrl+Alt+P` 形式）；空字符串表示不注册。
    pub restore_hotkey: String,
    /// 保存目录；空字符串表示使用 `图片\Screenshots`。
    pub save_dir: String,
}

impl Default for ScreenshotConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            hotkey: "Ctrl+Alt+A".to_string(),
            restore_hotkey: "Ctrl+Alt+P".to_string(),
            save_dir: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    /// 界面语言；默认跟随系统。
    pub language: LanguageMode,
    pub autostart: bool,
    /// 开机自启时，等桌面就绪后额外延迟的秒数（0 = 关闭额外延迟）。
    pub startup_delay_secs: u32,
    pub show_overlay: bool,
    /// 退出时自动把盒子成员搬回桌面并恢复启动时的图标顺序（默认开启）。
    pub auto_rollback: bool,
    pub log_debug: bool,
    /// 全屏启动台的全局热键。
    pub launcher_hotkey: String,
    /// 启动台按「目标程序 + 启动参数」合并重复快捷方式（默认开启）。
    /// 目标不同（如 32/64 位）或参数不同（如隐私浏览）的条目不会合并。
    pub launcher_dedupe: bool,
    /// 启动台只显示应用入口：隐藏应用内组件/子功能（默认开启）。
    pub launcher_entries_only: bool,
    /// 用户手动「从启动台隐藏」的快捷方式路径（与自动规则分开记录）。
    #[serde(default)]
    pub launcher_hidden: Vec<String>,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            language: LanguageMode::Auto,
            autostart: false,
            startup_delay_secs: 4,
            show_overlay: true,
            auto_rollback: true,
            log_debug: false,
            // Win+Space 被系统输入法切换占用，RegisterHotKey 会失败，由键盘钩子接管。
            launcher_hotkey: "Win+Space".to_string(),
            launcher_dedupe: true,
            launcher_entries_only: true,
            launcher_hidden: Vec::new(),
        }
    }
}

/// 到期提醒方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BalloonMode {
    /// 到期时弹托盘气泡（多项同时到期合并成一条）。
    #[default]
    Auto,
    /// 与 `Auto` 相同，保留给调试/旧配置。
    Always,
    /// 完全不弹气泡，只保留盒内到期标识。
    Off,
}

impl BalloonMode {
    pub const ALL: [BalloonMode; 3] = [Self::Auto, Self::Always, Self::Off];

    pub fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            Self::Auto => "自动（弹托盘气泡）",
            Self::Always => "总是弹气泡（调试）",
            Self::Off => "不弹气泡",
        })
    }
}

/// 兼容旧配置的 `balloon = true/false`：`true` 视为 `auto`（旧默认就是"有提醒就弹"），
/// `false` 视为 `off`。避免升级后因为类型不匹配整份配置被重置。
fn de_balloon<'de, D>(de: D) -> Result<BalloonMode, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Mode(BalloonMode),
        Bool(bool),
    }
    Ok(match Raw::deserialize(de)? {
        Raw::Mode(m) => m,
        Raw::Bool(true) => BalloonMode::Auto,
        Raw::Bool(false) => BalloonMode::Off,
    })
}

/// 待办到期提醒的全局设置。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReminderConfig {
    /// 提醒总开关（关闭后不扫描、不弹气泡，盒内文案仍显示）。
    pub enabled: bool,
    /// 「只设日期」的提醒时刻（本地分钟，默认 09:00）。
    pub daily_minute: u16,
    /// 新建到期时间时的默认提前量（分钟）。
    pub lead_min: u16,
    /// 稍后提醒的默认时长（分钟）。
    pub snooze_min: u16,
    /// 托盘气泡策略（默认 `auto`：岛优先，气泡兜底）。
    #[serde(deserialize_with = "de_balloon")]
    pub balloon: BalloonMode,
}

impl Default for ReminderConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            daily_minute: DEFAULT_DAILY_REMINDER_MINUTE,
            lead_min: 0,
            snooze_min: 10,
            balloon: BalloonMode::Auto,
        }
    }
}

/// 桌面时钟的显示样式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ClockStyle {
    /// 数字：HH:MM（可选秒与日期）
    #[default]
    Digital,
    /// 指针：圆形表盘 + 时/分针（可选秒针与日期）
    Analog,
    /// 翻页钟：时/分/秒独立圆角卡片，数值变化时上半天翻落
    Flip,
}

impl ClockStyle {
    pub const ALL: [ClockStyle; 3] = [ClockStyle::Digital, ClockStyle::Analog, ClockStyle::Flip];

    pub fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            ClockStyle::Digital => "数字",
            ClockStyle::Analog => "指针",
            ClockStyle::Flip => "翻页钟",
        })
    }
}

/// 指针表盘的材质风格。
///
/// 只影响指针样式的盘面/刻度质感；数字样式的皮肤由 [`DigitalSkin`] 独立控制。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DialStyle {
    /// 极简圆环：暗底 + 细刻度，最省绘制的简约款。
    Classic,
    /// 写实：金属拉丝外圈 + 浅色渐变表盘 + 60 分刻度（默认，显示「经典」）。
    #[default]
    Realistic,
    /// 卡通：奶油厚边盘面 + 圆头粗针。
    Cartoon,
    /// 水墨风：宣纸底 + 远山红日 + 墨线刻度 + 朱印。
    Ink,
    /// 科技风：深色面板 + 发光刻度与指针。
    Tech,
    /// 木质：暖木纹盘面 + 黄铜圈。
    Wood,
    /// 皮革：深棕皮革 + 缝线包边。
    Leather,
    /// 拉丝金属：整块钢质盘面 + 同心抛光纹。
    Metal,
    /// 玻璃：半透明冷色盘面 + 高光与双圈边缘。
    Glass,
    /// 纸质：米色点阵纸 + 页边线。
    Paper,
    /// 霓虹：黑玻璃底 + 双色霓虹灯管。
    Neon,
    /// 阴阳鱼：黑白双鱼盘面，显示秒时按秒缓慢旋转。
    YinYang,
    /// 十二时辰：外圈十二地支，中心显示当前时辰对应的生肖。
    Shichen,
}

impl DialStyle {
    pub const ALL: [DialStyle; 13] = [
        DialStyle::Realistic,
        DialStyle::Cartoon,
        DialStyle::Ink,
        DialStyle::Tech,
        DialStyle::Wood,
        DialStyle::Leather,
        DialStyle::Metal,
        DialStyle::Glass,
        DialStyle::Paper,
        DialStyle::Neon,
        DialStyle::YinYang,
        DialStyle::Shichen,
        DialStyle::Classic,
    ];

    pub fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            DialStyle::Classic => "简约",
            DialStyle::Realistic => "经典",
            DialStyle::Cartoon => "卡通",
            DialStyle::Ink => "水墨风",
            DialStyle::Tech => "科技风",
            DialStyle::Wood => "木质",
            DialStyle::Leather => "皮革",
            DialStyle::Metal => "拉丝金属",
            DialStyle::Glass => "玻璃",
            DialStyle::Paper => "纸质",
            DialStyle::Neon => "霓虹",
            DialStyle::YinYang => "阴阳鱼",
            DialStyle::Shichen => "十二时辰",
        })
    }

    /// 该盘面是否以浅色为主：指针颜色要相应压暗才能看清。
    pub fn is_light_face(self) -> bool {
        matches!(
            self,
            DialStyle::Realistic
                | DialStyle::Cartoon
                | DialStyle::Ink
                | DialStyle::Metal
                | DialStyle::Glass
                | DialStyle::Paper
                | DialStyle::Shichen
        )
    }

    /// 成套预设：与盘面配套的指针材质。
    pub fn matching_hands(self) -> HandStyle {
        match self {
            DialStyle::Classic => HandStyle::Classic,
            DialStyle::Realistic => HandStyle::Realistic,
            DialStyle::Cartoon => HandStyle::Cartoon,
            DialStyle::Ink => HandStyle::Ink,
            DialStyle::Tech => HandStyle::Tech,
            DialStyle::Wood => HandStyle::Leaf,
            DialStyle::Leather => HandStyle::Baton,
            DialStyle::Metal => HandStyle::Skeleton,
            DialStyle::Glass => HandStyle::Classic,
            DialStyle::Paper => HandStyle::Ink,
            DialStyle::Neon => HandStyle::Tech,
            DialStyle::YinYang => HandStyle::Baton,
            DialStyle::Shichen => HandStyle::Ink,
        }
    }
}

/// 表针的材质风格（与表盘独立，可混搭）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HandStyle {
    /// 细直线针（配套「简约」表盘）。
    Classic,
    /// 写实：锥形剑针 + 红色秒针 + 圆心轴帽（默认，配套「经典」表盘）。
    #[default]
    Realistic,
    /// 卡通：圆头厚针。
    Cartoon,
    /// 水墨风：细墨笔锋（「纸质」表盘复用）。
    Ink,
    /// 科技风：发光细针（「霓虹」表盘复用）。
    Tech,
    /// 棒形：圆角夜光条，读数最直观（「皮革」表盘的专属针型）。
    Baton,
    /// 镂空：只描边的剑针，露出表盘（「拉丝金属」表盘的专属针型）。
    Skeleton,
    /// 叶形：宽叶状时针 + 尖叶分针（「木质」表盘的专属针型）。
    Leaf,
}

impl HandStyle {
    /// 按所属表盘排序；借用通用针型的盘面不单独列项。
    pub const ALL: [HandStyle; 8] = [
        HandStyle::Realistic,
        HandStyle::Cartoon,
        HandStyle::Ink,
        HandStyle::Tech,
        HandStyle::Leaf,
        HandStyle::Baton,
        HandStyle::Skeleton,
        HandStyle::Classic,
    ];

    /// 表针显示名 = 所属表盘名（枚举值不变）。
    pub fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            HandStyle::Realistic => "经典",
            HandStyle::Cartoon => "卡通",
            HandStyle::Ink => "水墨风",
            HandStyle::Tech => "科技风",
            HandStyle::Leaf => "木质",
            HandStyle::Baton => "皮革",
            HandStyle::Skeleton => "拉丝金属",
            HandStyle::Classic => "简约",
        })
    }

    /// 与当前表盘成套时显示表盘名，保证两个下拉读到同一个名字。
    pub fn label_for(self, dial: DialStyle) -> &'static str {
        if self == dial.matching_hands() {
            dial.label()
        } else {
            self.label()
        }
    }

    /// 借用通用针型的盘面（没有专属造型，不硬造）。
    pub fn shared_with(self) -> Option<DialStyle> {
        match self {
            HandStyle::Classic => Some(DialStyle::Glass),
            HandStyle::Ink => Some(DialStyle::Paper),
            HandStyle::Tech => Some(DialStyle::Neon),
            HandStyle::Baton => Some(DialStyle::YinYang),
            _ => None,
        }
    }
}

/// 表盘刻度样式（对全部指针材质生效）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TickStyle {
    /// 跟随材质自己的刻度画法（默认，保持各材质原有辨识度）。
    #[default]
    Material,
    /// 12 个罗马数字。
    Roman,
    /// 12 个短刻度。
    Short,
    /// 无刻度（只留盘面）。
    None,
}

impl TickStyle {
    pub const ALL: [TickStyle; 4] = [
        TickStyle::Material,
        TickStyle::Roman,
        TickStyle::Short,
        TickStyle::None,
    ];

    pub fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            TickStyle::Material => "跟随材质",
            TickStyle::Roman => "罗马数字",
            TickStyle::Short => "短刻度",
            TickStyle::None => "无刻度",
        })
    }
}

/// 数字样式的皮肤：字重/描边/发光/底色胶囊。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DigitalSkin {
    /// 现有观感：常规字重 + 轻微暗影。
    #[default]
    Plain,
    /// 粗体：优先使用系统粗体中文字族，缺失时用四向偏移加粗。
    Bold,
    /// 描边：深色外描边，适合浅色壁纸。
    Outline,
    /// 发光：跟随主色的辉光。
    Glow,
    /// 胶囊：深色半透明底 + 主色文字。
    Capsule,
}

impl DigitalSkin {
    pub const ALL: [DigitalSkin; 5] = [
        DigitalSkin::Plain,
        DigitalSkin::Bold,
        DigitalSkin::Outline,
        DigitalSkin::Glow,
        DigitalSkin::Capsule,
    ];

    pub fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            DigitalSkin::Plain => "素面",
            DigitalSkin::Bold => "粗体",
            DigitalSkin::Outline => "描边",
            DigitalSkin::Glow => "发光",
            DigitalSkin::Capsule => "胶囊",
        })
    }
}

/// 桌面时钟组件（常驻桌面叠加层，不抢焦点）。
///
/// 位置与尺寸沿用盒子的坐标语义：物理像素（虚拟屏幕坐标）。这样 DPI/分辨率变化时
/// 只需重新换算逻辑尺寸，不会因为逻辑点存储而在换屏后偏移。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClockConfig {
    pub enabled: bool,
    pub style: ClockStyle,
    /// 表盘材质（仅指针样式下生效）。
    pub dial: DialStyle,
    /// 表针材质（与表盘独立，可混搭）。
    pub hands: HandStyle,
    /// 表盘刻度样式（对全部指针材质生效）。
    pub ticks: TickStyle,
    /// 数字样式的皮肤（仅数字样式下生效）。
    pub digital_skin: DigitalSkin,
    /// 左上角（物理像素）；负值表示尚未放置，启动时放到主屏顶部居中。
    pub x: f32,
    pub y: f32,
    /// 组件外框边长（物理像素），数字与指针统一起点。
    pub size: f32,
    /// 字/表盘/指针颜色（sRGB）
    pub color: [u8; 3],
    /// 整体不透明度（0-255，作用于颜色）
    pub alpha: u8,
    pub show_date: bool,
    pub show_seconds: bool,
}

impl Default for ClockConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            style: ClockStyle::Digital,
            dial: DialStyle::Realistic,
            hands: HandStyle::Realistic,
            ticks: TickStyle::Material,
            digital_skin: DigitalSkin::Plain,
            x: -1.0,
            y: -1.0,
            size: 156.0,
            color: [238, 242, 250],
            alpha: 255,
            show_date: true,
            show_seconds: false,
        }
    }
}

/// 时钟组件允许的边长范围（物理像素）。
pub const CLOCK_SIZE_RANGE: std::ops::RangeInclusive<f32> = 100.0..=400.0;
/// 时钟不透明度下限：再低在壁纸上就完全不可见，失去组件意义。
pub const CLOCK_ALPHA_MIN: u8 = 24;

/// 桌面倒计时最多同时存在的实例数。
pub const COUNTDOWN_MAX: usize = 3;
/// 桌面倒计时的预设时长（分钟），设置页与托盘共用。
pub const COUNTDOWN_PRESETS: [u32; 6] = [5, 10, 15, 25, 45, 60];

/// 桌面倒计时：多个实例共用一套颜色/透明度/尺寸，位置各自记忆。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CountdownConfig {
    pub items: Vec<CountdownItem>,
    /// 单个实例的高度（物理像素），宽度按天/时/分/秒四组自动推导。
    pub size: f32,
    /// 数字与标题颜色（sRGB）
    pub color: [u8; 3],
    /// 整体不透明度（0-255，作用于颜色）
    pub alpha: u8,
}

impl Default for CountdownConfig {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            size: 150.0,
            color: [246, 248, 252],
            alpha: 255,
        }
    }
}

/// 单个桌面倒计时。
///
/// 运行中用 `deadline` 记录截止 UTC 秒，重启后按墙钟继续；暂停时清空 `deadline`
/// 并把剩余秒数存进 `remaining`，因此暂停不会随系统时间前进。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CountdownItem {
    pub title: String,
    /// 总时长（秒），用于「重新开始」。
    pub total: i64,
    /// 运行中的截止 UTC 秒；`None` = 暂停。
    pub deadline: Option<i64>,
    /// 暂停时剩余秒数（运行中忽略）。
    pub remaining: i64,
    /// 左上角（物理像素）；负值表示尚未放置。
    pub x: f32,
    pub y: f32,
    /// 到零提醒是否已发出；重新开始后复位，避免重启或重绘时重复提醒。
    pub notified: bool,
}

impl Default for CountdownItem {
    fn default() -> Self {
        Self {
            title: crate::i18n::tr("倒计时").to_string(),
            total: 0,
            deadline: None,
            remaining: 0,
            x: -1.0,
            y: -1.0,
            notified: false,
        }
    }
}

impl CountdownItem {
    /// 新建一个立即开始运行的倒计时。
    pub fn new(title: impl Into<String>, minutes: u32, now: i64) -> Self {
        let secs = i64::from(minutes.max(1)) * 60;
        Self {
            title: title.into(),
            total: secs,
            deadline: Some(now + secs),
            remaining: secs,
            x: -1.0,
            y: -1.0,
            notified: false,
        }
    }

    /// 当前剩余秒数（运行中按截止时间计算，暂停时用保存值）。
    pub fn remaining_at(&self, now: i64) -> i64 {
        match self.deadline {
            Some(deadline) => (deadline - now).max(0),
            None => self.remaining.max(0),
        }
    }

    pub fn is_running(&self) -> bool {
        self.deadline.is_some()
    }

    pub fn is_finished(&self, now: i64) -> bool {
        self.remaining_at(now) == 0
    }

    /// 暂停：冻结当前剩余秒数；已经结束的项不再改变。
    pub fn pause(&mut self, now: i64) {
        if let Some(deadline) = self.deadline.take() {
            self.remaining = (deadline - now).max(0);
        }
    }

    /// 继续：从冻结的剩余秒数重新挂到墙钟上。
    pub fn resume(&mut self, now: i64) {
        if self.deadline.is_none() && self.remaining > 0 {
            self.deadline = Some(now + self.remaining);
        }
    }

    /// 重新开始：回到总时长并立即运行，同时允许下一轮结束时再次提醒。
    pub fn restart(&mut self, now: i64) {
        self.remaining = self.total.max(0);
        self.deadline = Some(now + self.remaining);
        self.notified = false;
    }

    /// 按秒数调节剩余时间：运行中改截止点，暂停中只改冻结值。
    ///
    /// 人工拨到零视为用户主动归零，不触发结束提醒；拨回正数则重新允许提醒。
    /// `total` 只增不减，保证「重新开始」不会比当前剩余还短。
    pub fn adjust_remaining(&mut self, delta: i64, now: i64) {
        self.remaining = (self.remaining_at(now) + delta).max(0);
        self.total = self.total.max(self.remaining);
        self.notified = self.remaining == 0;
        if self.is_running() {
            self.deadline = Some(now + self.remaining);
        }
    }
}

/// 把剩余秒数拆成「天/时/分/秒」四段，供卡片绘制与设置页文案共用。
pub fn split_countdown(secs: i64) -> (i64, i64, i64, i64) {
    let secs = secs.max(0);
    (
        secs / 86_400,
        secs % 86_400 / 3_600,
        secs % 3_600 / 60,
        secs % 60,
    )
}

/// 启动台条目的使用频率（按条目路径持久化）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LaunchUsage {
    /// 路径稳定键（小写全路径，见 `ui::launcher::usage_key`）。
    pub key: String,
    /// 累计启动次数。
    pub count: u32,
    /// 最近一次启动的 UTC epoch 秒（次数相同时按它倒序）。
    pub last_launch: u64,
}

/// 宠物动效来源：自动按文件是否存在选择，也可手动指定。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PetAnimMode {
    /// 序列帧目录 → sprite sheet → 单图依次尝试。
    #[default]
    Auto,
    /// 只把 `image` 当静态图，叠加呼吸/眨眼/摆动。
    Single,
    /// 读取 `frames_dir` 下的序列帧。
    Frames,
    /// 读取 `sheet` 并按时宽高切帧。
    Sheet,
}

impl PetAnimMode {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Single, Self::Frames, Self::Sheet];

    pub fn label(self) -> &'static str {
        crate::i18n::tr(match self {
            Self::Auto => "自动（序列帧优先）",
            Self::Single => "单图动效",
            Self::Frames => "序列帧目录",
            Self::Sheet => "Sprite Sheet",
        })
    }
}

/// 桌面宠物：独立透明置顶窗口、动效、点击提示与到期提醒。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PetConfig {
    pub enabled: bool,
    /// 单图路径（PNG/JPG）。为空时宠物不显示。
    pub image: String,
    /// 动效来源；`Auto` 时序列帧目录优先，其次 sprite sheet，最后单图。
    pub anim: PetAnimMode,
    /// 序列帧目录（按文件名排序逐帧播放）。
    pub frames_dir: String,
    /// sprite sheet 图片路径。
    pub sheet: String,
    /// 单帧宽高（0 = 自动：两者都为 0 时按正方形帧、整图一行切；只给一个值时另一边取同值）。
    pub frame_w: u32,
    pub frame_h: u32,
    /// 序列帧播放帧率。
    pub fps: u32,
    /// 宠物显示高度（逻辑点）。
    pub height_pt: f32,
    /// 无透明通道时按边缘纯色抠背景。
    pub remove_bg: bool,
    /// 抠图颜色容差（0-255，切比雪夫距离）。
    pub bg_tolerance: u8,
    /// 眨眼总开关。
    pub blink: bool,
    /// 未手动框选时，自动在图片上半部定位眼睛；定位失败则不眨眼。
    pub blink_auto: bool,
    /// 手动框选的眼睛区域（归一化坐标 `[x, y, w, h]`，相对裁边后的图片）。
    /// 为空时使用自动定位。
    pub eye_rect: Option<[f32; 4]>,
    /// 手动分别框选的左右眼（按从左到右排序，最多两只）。
    ///
    /// 非空时优先于 `eye_rect`；`eye_rect` 仍保留给旧配置，按整体框自动拆成左右眼。
    pub eye_rects: Vec<[f32; 4]>,
    /// 点击宠物时随机显示的提示语（每行一条）。
    pub click_lines: Vec<String>,
    /// 空闲漫游：隔一段时间在桌面工作区内缓慢移动。
    pub wander: bool,
    /// 长时间无交互后打瞌睡（闭眼、放慢动作），点击唤醒。
    pub sleep: bool,
    /// 动作脚本（TOML）路径；为空时只用内置点击压扁。
    pub actions: String,
    /// 到期提醒是否由宠物气泡承接。
    pub notify_due: bool,
    /// 上次拖动后的左上角（物理像素）；`None` = 首次使用默认位置。
    pub x: Option<f32>,
    pub y: Option<f32>,
}

impl Default for PetConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            image: String::new(),
            anim: PetAnimMode::Auto,
            frames_dir: String::new(),
            sheet: String::new(),
            frame_w: 0,
            frame_h: 0,
            fps: 12,
            height_pt: 128.0,
            remove_bg: true,
            bg_tolerance: 36,
            blink: true,
            blink_auto: true,
            eye_rect: None,
            eye_rects: Vec::new(),
            click_lines: vec![
                crate::i18n::tr("我在这儿。").to_string(),
                crate::i18n::tr("要不要先处理一件小事？").to_string(),
                crate::i18n::tr("记得喝水。").to_string(),
                crate::i18n::tr("今天也在陪着你。").to_string(),
            ],
            wander: false,
            sleep: true,
            actions: String::new(),
            notify_due: true,
            x: None,
            y: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub version: u32,
    pub theme: ThemeMode,
    pub desktop: DesktopConfig,
    pub boxes: Vec<BoxConfig>,
    pub clipboard: ClipboardConfig,
    /// 截图与文字识别。
    pub screenshot: ScreenshotConfig,
    pub reminder: ReminderConfig,
    /// 桌面时钟组件（位置/样式/颜色/透明度）。
    pub clock: ClockConfig,
    /// 桌面倒计时（多实例，共用外观，各自记忆位置）。
    pub countdown: CountdownConfig,
    /// 桌面宠物。
    pub pet: PetConfig,
    pub general: GeneralConfig,
    /// 启动台使用频率（「常用」分组排序依据，随配置持久化）。
    pub launcher_usage: Vec<LaunchUsage>,
    /// 用户手动指定的软件分类：键为目标 exe 路径（小写；解析不到目标时用快捷方式路径），
    /// 值覆盖内置识别结果。快捷方式盒与启动台共用同一份映射。
    pub software_tags: std::collections::BTreeMap<String, SoftwareFilter>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: 1,
            theme: ThemeMode::Auto,
            desktop: DesktopConfig::default(),
            boxes: Vec::new(),
            clipboard: ClipboardConfig::default(),
            screenshot: ScreenshotConfig::default(),
            reminder: ReminderConfig::default(),
            clock: ClockConfig::default(),
            countdown: CountdownConfig::default(),
            pet: PetConfig::default(),
            general: GeneralConfig::default(),
            launcher_usage: Vec::new(),
            software_tags: std::collections::BTreeMap::new(),
        }
    }
}

impl AppConfig {
    pub fn load(path: &PathBuf) -> (Self, Option<String>) {
        match std::fs::read_to_string(path) {
            Ok(text) => match toml::from_str::<AppConfig>(&text) {
                Ok(cfg) => (cfg, None),
                Err(e) => {
                    log::warn!("配置文件解析失败，使用默认配置: {e}");
                    (
                        AppConfig::default(),
                        Some(crate::i18n::trf("配置文件解析失败：{}", &[&e])),
                    )
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (AppConfig::default(), None),
            Err(e) => {
                log::warn!("读取配置文件失败: {e}");
                (
                    AppConfig::default(),
                    Some(crate::i18n::trf("读取配置文件失败：{}", &[&e])),
                )
            }
        }
    }

    /// 紧凑（非 pretty）TOML 写入，先写临时文件再原子替换。
    pub fn save_now(path: &PathBuf, cfg: &AppConfig) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string(cfg)?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text.as_bytes())?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// 节流保存器：400ms 内的多次请求合并为一次写盘（超时由后台线程 `recv_timeout` 触发）。
pub struct ConfigSaver {
    tx: Sender<AppConfig>,
    path: PathBuf,
}

impl ConfigSaver {
    pub fn new(path: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel();
        let worker_path = path.clone();
        std::thread::Builder::new()
            .name("config-saver".into())
            .spawn(move || run_saver(rx, worker_path))
            .ok();
        Self { tx, path }
    }

    /// 请求保存（非阻塞）。通道断开返回 false。
    pub fn request(&self, cfg: &AppConfig) -> bool {
        self.tx.send(cfg.clone()).is_ok()
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    /// 立即同步保存（退出时使用）。
    pub fn flush_now(&self, cfg: &AppConfig) {
        if let Err(e) = AppConfig::save_now(&self.path, cfg) {
            log::error!("退出时保存配置失败: {e}");
        }
    }
}

fn run_saver(rx: Receiver<AppConfig>, path: PathBuf) {
    let mut pending: Option<AppConfig> = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(400)) {
            Ok(cfg) => pending = Some(cfg),
            Err(RecvTimeoutError::Timeout) => {
                if let Some(cfg) = pending.take() {
                    if let Err(e) = AppConfig::save_now(&path, &cfg) {
                        log::error!("保存配置失败: {e}");
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                if let Some(cfg) = pending.take() {
                    if let Err(e) = AppConfig::save_now(&path, &cfg) {
                        log::error!("保存配置失败: {e}");
                    }
                }
                break;
            }
        }
    }
}

/// 解析 `Ctrl+Shift+V` 形式的快捷键为 (ctrl, alt, shift, win, 键名)。
pub fn parse_hotkey(s: &str) -> Option<(bool, bool, bool, bool, String)> {
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut win = false;
    let mut key = None;
    for part in s.split('+').map(|p| p.trim()) {
        if part.is_empty() {
            continue;
        }
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "alt" => alt = true,
            "shift" => shift = true,
            "win" | "super" | "cmd" => win = true,
            other => {
                if key.is_some() {
                    return None;
                }
                key = Some(other.to_uppercase());
            }
        }
    }
    key.map(|k| (ctrl, alt, shift, win, k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_design_media_value_loads_as_media() {
        // 旧版本写入的 "design_media" 需要能继续读入为「影音」。
        let text = r#"
[software_tags]
'c:\tools\old.exe' = "design_media"
"#;
        let cfg: AppConfig = toml::from_str(text).expect("旧配置解析失败");
        assert_eq!(
            cfg.software_tags.get(r"c:\tools\old.exe"),
            Some(&SoftwareFilter::Media)
        );
    }

    #[test]
    fn software_tags_roundtrip() {
        let mut cfg = AppConfig::default();
        cfg.software_tags
            .insert(r"c:\tools\demo.exe".to_string(), SoftwareFilter::Media);
        let text = toml::to_string_pretty(&cfg).expect("序列化失败");
        let back: AppConfig = toml::from_str(&text).expect("反序列化失败");
        assert_eq!(
            back.software_tags.get(r"c:\tools\demo.exe"),
            Some(&SoftwareFilter::Media)
        );
    }

    #[test]
    fn config_roundtrip() {
        let mut cfg = AppConfig::default();
        cfg.boxes.push(BoxConfig {
            id: "b1".into(),
            name: "工作".into(),
            kind: BoxKind::Normal,
            clip_filter: ClipFilter::All,
            file_filter: FileFilter::All,
            soft_filter: SoftwareFilter::All,
            todos: Vec::new(),
            todo_sort: TodoSort::Manual,
            view: BoxView::default(),
            members: vec![r"C:\Users\Neil\Desktop\a.txt".into()],
            manual_order: Vec::new(),
            x: 10.0,
            y: 20.0,
            w: 300.0,
            h: 200.0,
            color: [20, 40, 80],
            alpha: 180,
            collapsed: true,
            locked: true,
            closed: false,
            sort: SortMode::Modified,
        });
        cfg.clipboard.max_items = 42;
        let text = toml::to_string(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&text).unwrap();
        assert_eq!(back.clipboard.max_items, 42);
        assert_eq!(back.boxes.len(), 1);
        assert_eq!(back.boxes[0].name, "工作");
        assert!(back.boxes[0].locked);
        assert_eq!(back.boxes[0].sort, SortMode::Modified);
        assert_eq!(back.boxes[0].members.len(), 1);
    }

    #[test]
    fn legacy_box_without_members_still_loads() {
        let text = r#"
version = 1

[[boxes]]
id = "box-old"
name = "旧盒子"
kind = "normal"
x = 0.0
y = 0.0
w = 400.0
h = 300.0
color = [58, 78, 120]
alpha = 190
collapsed = false
locked = false
sort = "name"
"#;
        let cfg: AppConfig = toml::from_str(text).unwrap();
        assert_eq!(cfg.boxes.len(), 1);
        assert!(cfg.boxes[0].members.is_empty());
    }

    #[test]
    fn closed_and_multi_todo_boxes_roundtrip() {
        let mut cfg = AppConfig::default();
        cfg.boxes.push(BoxConfig {
            id: "todo-a".into(),
            name: "待办 A".into(),
            kind: BoxKind::Todo,
            clip_filter: ClipFilter::All,
            file_filter: FileFilter::All,
            soft_filter: SoftwareFilter::All,
            todos: vec![
                TodoItem {
                    id: "t1".into(),
                    text: "买牛奶".into(),
                    done: false,
                    ..TodoItem::default()
                },
                TodoItem {
                    id: "t2".into(),
                    text: "写周报".into(),
                    done: true,
                    ..TodoItem::default()
                },
            ],
            todo_sort: TodoSort::Pending,
            view: BoxView::Icon,
            members: Vec::new(),
            manual_order: Vec::new(),
            x: 10.0,
            y: 20.0,
            w: 300.0,
            h: 220.0,
            color: [20, 40, 80],
            alpha: 180,
            collapsed: true,
            locked: false,
            closed: true,
            sort: SortMode::Name,
        });
        cfg.boxes.push(BoxConfig {
            id: "todo-b".into(),
            name: "待办 B".into(),
            kind: BoxKind::Todo,
            clip_filter: ClipFilter::All,
            file_filter: FileFilter::All,
            soft_filter: SoftwareFilter::All,
            todos: vec![TodoItem {
                id: "t3".into(),
                text: "回邮件".into(),
                done: false,
                ..TodoItem::default()
            }],
            todo_sort: TodoSort::Name,
            view: BoxView::Icon,
            members: Vec::new(),
            manual_order: Vec::new(),
            x: 400.0,
            y: 60.0,
            w: 280.0,
            h: 190.0,
            color: [80, 40, 20],
            alpha: 160,
            collapsed: false,
            locked: true,
            closed: false,
            sort: SortMode::Name,
        });

        let text = toml::to_string(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&text).unwrap();
        assert_eq!(back.boxes.len(), 2);
        let a = &back.boxes[0];
        assert_eq!(a.id, "todo-a");
        assert_eq!(a.todos.len(), 2);
        assert_eq!(a.todos[0].text, "买牛奶");
        assert!(a.todos[1].done);
        assert_eq!(a.todo_sort, TodoSort::Pending);
        assert_eq!((a.x, a.y, a.w, a.h), (10.0, 20.0, 300.0, 220.0));
        assert!(a.collapsed);
        assert!(a.closed);
        let b = &back.boxes[1];
        assert_eq!(b.id, "todo-b");
        assert_eq!(b.todos.len(), 1);
        assert_eq!(b.todos[0].text, "回邮件");
        assert_eq!(b.todo_sort, TodoSort::Name);
        assert_eq!((b.x, b.y, b.w, b.h), (400.0, 60.0, 280.0, 190.0));
        assert!(!b.collapsed);
        assert!(!b.closed);
        assert!(b.locked);
    }

    #[test]
    fn legacy_single_todo_box_upgrades_without_losing_data() {
        let text = r#"
version = 1

[[boxes]]
id = "todo-old"
name = "待办"
kind = "todo"
x = 10.0
y = 20.0
w = 300.0
h = 200.0
color = [58, 78, 120]
alpha = 190
collapsed = false
locked = false
sort = "name"

[[boxes.todos]]
id = "t1"
text = "旧条目"
done = false
"#;
        let cfg: AppConfig = toml::from_str(text).unwrap();
        assert_eq!(cfg.boxes.len(), 1);
        let old = &cfg.boxes[0];
        assert_eq!(old.kind, BoxKind::Todo);
        assert_eq!(old.todos.len(), 1);
        assert_eq!(old.todos[0].text, "旧条目");
        assert!(!old.closed);
        assert!(old.members.is_empty());
        assert_eq!(old.todo_sort, TodoSort::Manual);
    }

    #[test]
    fn legacy_todo_without_due_fields_gets_defaults() {
        let text = r#"
[[boxes]]
id = "todo-old"
name = "待办"
kind = "todo"

[[boxes.todos]]
id = "t1"
text = "旧条目"
done = false
"#;
        let cfg: AppConfig = toml::from_str(text).unwrap();
        let t = &cfg.boxes[0].todos[0];
        assert_eq!(t.text, "旧条目");
        assert_eq!(t.due_at, None);
        assert!(!t.all_day);
        assert_eq!(t.local_date, None);
        assert_eq!(t.repeat, RepeatRule::Once);
        assert_eq!(t.interval_min, 0);
        assert_eq!(t.interval_minutes(), MIN_INTERVAL_MIN);
        assert_eq!(t.interval_base, IntervalBase::DueTime);
        assert_eq!(t.lead_min, 0);
        assert_eq!(t.snooze_until, None);
        assert_eq!(t.last_fired, None);
    }

    #[test]
    fn todo_due_fields_roundtrip() {
        let mut cfg = AppConfig::default();
        cfg.boxes.push(BoxConfig {
            id: "todo".into(),
            name: "巡检".into(),
            kind: BoxKind::Todo,
            todos: vec![TodoItem {
                id: "t1".into(),
                text: "巡检".into(),
                due_at: Some(1_718_000_000),
                local_date: Some(19_813),
                local_minute: 540,
                repeat: RepeatRule::Interval,
                interval_min: 120,
                interval_base: IntervalBase::CompletionTime,
                lead_min: 5,
                snooze_until: Some(1_718_000_600),
                last_fired: Some(1_717_999_000),
                ..TodoItem::default()
            }],
            ..BoxConfig::default()
        });
        let text = toml::to_string(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&text).unwrap();
        let t = &back.boxes[0].todos[0];
        assert_eq!(t.due_at, Some(1_718_000_000));
        assert_eq!(t.local_date, Some(19_813));
        assert_eq!(t.local_minute, 540);
        assert_eq!(t.repeat, RepeatRule::Interval);
        assert_eq!(t.interval_min, 120);
        assert_eq!(t.interval_base, IntervalBase::CompletionTime);
        assert_eq!(t.lead_min, 5);
        assert_eq!(t.snooze_until, Some(1_718_000_600));
        assert_eq!(t.last_fired, Some(1_717_999_000));
    }

    #[test]
    fn box_geometry_roundtrip_keeps_physical_pixels() {
        // 盒子几何以物理像素存储，换算可能留下 f32 尾差；保存/加载必须逐位一致，
        // 否则重启后盒子会偏移或缩放 1px。
        let mut cfg = AppConfig::default();
        cfg.boxes.push(BoxConfig {
            id: "b-geo".into(),
            name: "文件盒子".into(),
            kind: BoxKind::Files,
            clip_filter: ClipFilter::All,
            file_filter: FileFilter::All,
            soft_filter: SoftwareFilter::All,
            todos: Vec::new(),
            todo_sort: TodoSort::Manual,
            view: BoxView::default(),
            members: Vec::new(),
            manual_order: Vec::new(),
            x: 3138.9998,
            y: 861.0,
            w: 520.0,
            h: 481.00012,
            color: [20, 40, 80],
            alpha: 180,
            collapsed: false,
            locked: false,
            closed: false,
            sort: SortMode::Name,
        });
        let text = toml::to_string(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&text).unwrap();
        assert_eq!(back.boxes[0].x, 3138.9998);
        assert_eq!(back.boxes[0].y, 861.0);
        assert_eq!(back.boxes[0].w, 520.0);
        assert_eq!(back.boxes[0].h, 481.00012);
    }

    #[test]
    fn startup_state_roundtrip_restores_layout_and_monitors() {
        // 重启后要完整还原：盒子的几何/收起/锁定/视图/排序，棋盘槽位，以及上次显示器配置。
        let mut cfg = AppConfig::default();
        cfg.general.startup_delay_secs = 6;
        cfg.desktop.board_placement = true;
        cfg.desktop.slots.push(DesktopSlot {
            key: "file:///C:/Users/me/Desktop/a.txt".into(),
            monitor: 1,
            col: 4,
            row: 2,
        });
        cfg.desktop.last_monitors.push(MonitorRecord {
            x: 1920,
            y: 0,
            w: 1280,
            h: 1024,
            scale: 1.5,
            primary: false,
        });
        cfg.boxes.push(BoxConfig {
            id: "b-restore".into(),
            name: "恢复用".into(),
            kind: BoxKind::Files,
            clip_filter: ClipFilter::All,
            file_filter: FileFilter::All,
            soft_filter: SoftwareFilter::All,
            todos: Vec::new(),
            todo_sort: TodoSort::Pending,
            view: BoxView::List,
            members: Vec::new(),
            manual_order: Vec::new(),
            x: 120.0,
            y: 240.0,
            w: 360.0,
            h: 480.0,
            color: [10, 20, 30],
            alpha: 200,
            collapsed: true,
            locked: true,
            closed: false,
            sort: SortMode::Modified,
        });

        let text = toml::to_string(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&text).unwrap();
        assert_eq!(back.general.startup_delay_secs, 6);
        assert!(back.desktop.board_placement);
        assert_eq!(back.desktop.slots, cfg.desktop.slots);
        assert_eq!(back.desktop.last_monitors, cfg.desktop.last_monitors);
        let b = &back.boxes[0];
        assert_eq!((b.x, b.y, b.w, b.h), (120.0, 240.0, 360.0, 480.0));
        assert!(b.collapsed && b.locked && !b.closed);
        assert_eq!(b.view, BoxView::List);
        assert_eq!(b.sort, SortMode::Modified);
        assert_eq!(b.todo_sort, TodoSort::Pending);
    }

    #[test]
    fn clock_roundtrip_and_legacy_defaults() {
        let cfg = AppConfig {
            clock: ClockConfig {
                enabled: true,
                style: ClockStyle::Analog,
                dial: DialStyle::Realistic,
                hands: HandStyle::Cartoon,
                ticks: TickStyle::Roman,
                digital_skin: DigitalSkin::Glow,
                x: 1280.0,
                y: 64.0,
                size: 220.0,
                color: [10, 20, 30],
                alpha: 180,
                show_date: false,
                show_seconds: true,
            },
            ..AppConfig::default()
        };
        let text = toml::to_string(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&text).unwrap();
        assert_eq!(back.clock, cfg.clock);

        // 旧配置没有 [clock]：必须落到默认值，而不是整份配置解析失败。
        let legacy: AppConfig = toml::from_str("version = 1\n").unwrap();
        assert!(legacy.clock.enabled);
        assert_eq!(legacy.clock.style, ClockStyle::Digital);
        // 旧配置没有材质字段：落到新默认「经典」（枚举值仍为 realistic）。
        assert_eq!(legacy.clock.dial, DialStyle::Realistic);
        assert_eq!(legacy.clock.dial.label(), "经典");
        assert_eq!(legacy.clock.x, -1.0, "未放置时由启动逻辑决定位置");
        assert_eq!(legacy.clock.size, ClockConfig::default().size);
    }

    #[test]
    fn countdown_defaults_pause_resume_and_restart() {
        // 旧配置没有 [countdown]：落到空列表与默认外观，不影响整份解析。
        let legacy: AppConfig = toml::from_str("version = 1\n").unwrap();
        assert!(legacy.countdown.items.is_empty());
        assert_eq!(legacy.countdown.size, CountdownConfig::default().size);
        assert_eq!(legacy.countdown.alpha, 255);

        // 新建即运行；暂停后剩余秒数冻结，继续后按墙钟重新计算。
        let mut item = CountdownItem::new("泡茶", 5, 1_000);
        assert!(item.is_running());
        assert_eq!(item.remaining_at(1_000), 300);
        assert_eq!(item.remaining_at(1_120), 180);
        item.pause(1_120);
        assert!(!item.is_running());
        assert_eq!(item.remaining_at(9_999), 180, "暂停期间不随时间减少");
        item.resume(2_000);
        assert_eq!(item.remaining_at(2_030), 150);
        // 上一轮结束后已提醒过；重开必须复位提醒标记，下一轮结束才会再次提醒。
        item.notified = true;
        item.restart(3_000);
        assert_eq!(item.remaining_at(3_000), 300);
        assert!(!item.notified);

        // 到零后保持为 0（绘制端据此显示「已结束」），不会变负。
        assert_eq!(item.remaining_at(99_999), 0);
        assert!(item.is_finished(99_999));

        assert_eq!(split_countdown(90_061), (1, 1, 1, 1));
        assert_eq!(split_countdown(-5), (0, 0, 0, 0));
    }

    #[test]
    fn countdown_adjust_remaining_clamps_zero_and_keeps_pause() {
        // 运行中调节：改截止时间，total 只增不减。
        let mut item = CountdownItem::new("泡茶", 5, 1_000);
        item.adjust_remaining(60, 1_100);
        assert_eq!(item.remaining_at(1_100), 260);
        assert_eq!(item.total, 300);
        assert_eq!(item.deadline, Some(1_360));
        // 人工拨到零：视为主动归零，不触发结束提醒。
        item.adjust_remaining(-10_000, 1_100);
        assert_eq!(item.remaining_at(1_100), 0);
        assert!(item.notified);
        // 拨回正数：重新允许提醒。
        item.adjust_remaining(1, 1_100);
        assert_eq!(item.remaining_at(1_100), 1);
        assert!(!item.notified);

        // 暂停中调节只改冻结值，不擅自恢复运行。
        let mut paused = CountdownItem::new("休息", 1, 0);
        paused.pause(10);
        paused.adjust_remaining(3_600, 20);
        assert!(!paused.is_running());
        assert_eq!(paused.remaining_at(9_999), 3_650);
        assert_eq!(paused.total, 3_650);
        paused.adjust_remaining(-60, 20);
        assert_eq!(paused.remaining_at(9_999), 3_590);
        assert_eq!(paused.total, 3_650, "减少时间不缩小重开时长");
    }

    #[test]
    fn countdown_roundtrip_keeps_items() {
        let cfg = AppConfig {
            countdown: CountdownConfig {
                items: vec![CountdownItem {
                    title: "煮面".to_string(),
                    total: 180,
                    deadline: Some(12_345),
                    remaining: 120,
                    x: 40.0,
                    y: 60.0,
                    notified: false,
                }],
                size: 180.0,
                color: [1, 2, 3],
                alpha: 200,
            },
            ..AppConfig::default()
        };
        let text = toml::to_string(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&text).unwrap();
        assert_eq!(back.countdown, cfg.countdown);
    }

    #[test]
    fn dial_names_order_and_defaults_survive_renaming() {
        // 只改显示名与顺序：枚举默认值迁到 Realistic，Classic 排到最后。
        assert_eq!(DialStyle::default(), DialStyle::Realistic);
        assert_eq!(DialStyle::Realistic.label(), "经典");
        assert_eq!(DialStyle::Classic.label(), "简约");
        assert_eq!(DialStyle::ALL.first(), Some(&DialStyle::Realistic));
        assert_eq!(DialStyle::ALL.last(), Some(&DialStyle::Classic));
        // 旧配置写法仍按原枚举值映射，不做迁移覆盖。
        let old_classic: AppConfig =
            toml::from_str("version = 1\n[clock]\ndial = \"classic\"\n").unwrap();
        assert_eq!(old_classic.clock.dial, DialStyle::Classic);
        assert_eq!(old_classic.clock.dial.label(), "简约");
        let old_realistic: AppConfig =
            toml::from_str("version = 1\n[clock]\ndial = \"realistic\"\n").unwrap();
        assert_eq!(old_realistic.clock.dial.label(), "经典");
        // 默认不透明度只影响缺省值，已写入的 alpha 原样保留。
        assert_eq!(ClockConfig::default().alpha, 255);
        let saved: AppConfig = toml::from_str("version = 1\n[clock]\nalpha = 180\n").unwrap();
        assert_eq!(saved.clock.alpha, 180);
    }

    #[test]
    fn shichen_dial_is_listed() {
        let dial = DialStyle::Shichen;
        assert!(DialStyle::ALL.contains(&dial), "十二时辰未进入表盘列表");
        assert_eq!(dial.label(), "十二时辰");
        assert_eq!(DialStyle::ALL.len(), 13);
    }

    #[test]
    fn hand_names_follow_owner_dial_and_default_is_realistic() {
        assert_eq!(HandStyle::default(), HandStyle::Realistic);
        assert_eq!(ClockConfig::default().hands, HandStyle::Realistic);
        // 表针显示名 = 所属表盘名（不再使用棒形/镂空/叶形这类独立叫法）。
        assert_eq!(HandStyle::Realistic.label(), "经典");
        assert_eq!(HandStyle::Classic.label(), "简约");
        assert_eq!(HandStyle::Leaf.label(), "木质");
        assert_eq!(HandStyle::Baton.label(), "皮革");
        assert_eq!(HandStyle::Skeleton.label(), "拉丝金属");
        // 每一套盘面与配套表针的显示名一致。
        for dial in DialStyle::ALL {
            assert_eq!(
                dial.matching_hands().label_for(dial),
                dial.label(),
                "{} 的配套表针应与盘面同名",
                dial.label()
            );
        }
        // 下拉顺序跟随表盘：默认项在最前，简约在最后。
        assert_eq!(HandStyle::ALL.first(), Some(&HandStyle::Realistic));
        assert_eq!(HandStyle::ALL.last(), Some(&HandStyle::Classic));
        // 借用通用针型的盘面被标出共用关系。
        assert_eq!(HandStyle::Classic.shared_with(), Some(DialStyle::Glass));
        assert_eq!(HandStyle::Ink.shared_with(), Some(DialStyle::Paper));
        assert_eq!(HandStyle::Tech.shared_with(), Some(DialStyle::Neon));
        assert_eq!(HandStyle::Realistic.shared_with(), None);
        // 旧配置值原样映射，不做迁移覆盖。
        let legacy: AppConfig =
            toml::from_str("version = 1\n[clock]\nhands = \"classic\"\n").unwrap();
        assert_eq!(legacy.clock.hands, HandStyle::Classic);
        assert_eq!(legacy.clock.hands.label(), "简约");
    }

    #[test]
    fn missing_fields_use_defaults() {
        let cfg: AppConfig = toml::from_str("version = 1\n").unwrap();
        assert_eq!(cfg.clipboard.max_items, 200);
        assert_eq!(cfg.desktop.icon_size, 48);
        assert_eq!(cfg.desktop.spacing, DESKTOP_SPACING_MIN);
        assert!(cfg.general.show_overlay);
        assert_eq!(cfg.general.startup_delay_secs, 4);
        assert!(cfg.desktop.last_monitors.is_empty());
    }

    #[test]
    fn box_view_parses_per_box_and_defaults_to_icon() {
        let text = "[[boxes]]\nid = \"a\"\nview = \"list\"\n[[boxes]]\nid = \"b\"\nview = \"thumb\"\n[[boxes]]\nid = \"c\"\n";
        let cfg: AppConfig = toml::from_str(text).unwrap();
        assert_eq!(cfg.boxes[0].view, BoxView::List);
        assert_eq!(cfg.boxes[1].view, BoxView::Thumb);
        assert_eq!(cfg.boxes[2].view, BoxView::Icon);
        assert_eq!(cfg.desktop.default_box_view, BoxView::Icon);
    }

    #[test]
    fn hotkey_parsing() {
        let hk = parse_hotkey("Ctrl+Shift+V").unwrap();
        assert!(hk.0 && hk.2 && !hk.1);
        assert_eq!(hk.4, "V");
        assert!(parse_hotkey("Ctrl+Shift+A+B").is_none());
        assert!(parse_hotkey("Ctrl").is_none());
    }

    #[test]
    fn throttled_saver_writes_file() {
        let dir = std::env::temp_dir().join("deskneat_test_cfg");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let saver = ConfigSaver::new(path.clone());
        let mut cfg = AppConfig::default();
        cfg.clipboard.max_items = 7;
        assert!(saver.request(&cfg));
        cfg.clipboard.max_items = 9;
        assert!(saver.request(&cfg));
        std::thread::sleep(Duration::from_millis(900));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("max_items = 9"));
        assert!(!text.contains("max_items = 7"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 气泡三态：新写法与旧布尔写法都要能读，避免升级后配置被重置。
    #[test]
    fn balloon_mode_accepts_legacy_bool() {
        let legacy_true: ReminderConfig = toml::from_str("balloon = true").unwrap();
        assert_eq!(legacy_true.balloon, BalloonMode::Auto);
        let legacy_false: ReminderConfig = toml::from_str("balloon = false").unwrap();
        assert_eq!(legacy_false.balloon, BalloonMode::Off);
        let new_off: ReminderConfig = toml::from_str("balloon = \"off\"").unwrap();
        assert_eq!(new_off.balloon, BalloonMode::Off);
        let defaulted: ReminderConfig = toml::from_str("").unwrap();
        assert_eq!(defaulted.balloon, BalloonMode::Auto);
    }
}
