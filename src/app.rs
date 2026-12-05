//! 应用主体：桌面整理覆盖层（盒子 + 桌面图标）与剪贴板盒。
//!
//! 线程边界：UI 线程只做绘制与交互；目录扫描、目录监听、图标/缩略图解码、
//! 文件移动、SQLite 读写、剪贴板采样与粘贴全部在后台线程，
//! 通过 [`BgEvent`] 回传结果（见 `events.rs`）。

mod box_text;
mod clock;
mod countdown;
mod launcher_view;
mod preview_layout;
pub(crate) mod pet;
mod rtmpose;
mod u2net;
mod zoom;

pub(crate) use clock::ClockAnchor;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, RwLock};

use egui::{Align2, Color32, CornerRadius, FontId, Id, Pos2, Rect, Sense, Stroke, Vec2};

use crate::clipboard::service::{paste_record, ClipService};
use crate::clipboard::store::{record_matches, ClipRecord, Store, StoreCmd};
use crate::config::{
    AppConfig, BoxConfig, BoxKind, BoxView, ClipFilter, ConfigSaver, DesktopSlot, FileFilter,
    GroupTarget, OccupiedDropMode, OverlayPosition, RepeatRule, SoftwareFilter, SortMode, TodoSort,
    DESKTOP_SPACING_MAX, DESKTOP_SPACING_MIN,
};
use crate::display;
use crate::events::{BgEvent, DesktopMenuAction, EventSink, ShellMenuAction, TrayCommand};
use crate::fileops::{self, MoveRecord, UndoStack};
use crate::model::{self, ItemMeta};
use crate::platform::clipboard_native::{self, ClipContent};
use crate::platform::icons::{self, IconSender};
use crate::platform::input::WindowRef;
use crate::platform::message_window::{self, HotkeySpec};
use crate::platform::single_instance::SingleInstance;
use crate::platform::{autostart, desktop, key_hook, ole_drag, shell};
use crate::preview::{self, PreviewData};
use crate::preview_archive::ArchiveTreeState;
use crate::reminder::time::LocalZone;
use crate::ui::{self, fit_text, icons as ui_icons, theme, TextureCache};
use crate::util;
use crate::watcher::{self, WatchSpec, WatcherHandle};

const HEADER_H: f32 = 32.0;
const PAD: f32 = 16.0;
const RADIUS: u8 = 14;
const MIN_W: f32 = 220.0;
const MIN_H: f32 = 130.0;
const BTN: f32 = 24.0;
/// 到期提醒的强调色（红点 / 逾期文案），深浅主题共用。
const DUE_DANGER: Color32 = crate::ui::tokens::DANGER;
/// 上一次同步给键盘钩子的预览接管状态，仅用于在状态翻转时打一条判定日志。
static PREVIEW_ARMED_LOGGED: AtomicBool = AtomicBool::new(false);
/// 盒子缩放命中带宽度（逻辑点，随所属屏 DPI 缩放）：三边与四角都用它。
const EDGE_HIT: f32 = 6.0;
const EDGE_LEFT: u8 = 1;
const EDGE_RIGHT: u8 = 2;
const EDGE_TOP: u8 = 4;
const EDGE_BOTTOM: u8 = 8;
/// 独立设置窗口默认尺寸（逻辑点）。
const SETTINGS_W: f32 = 860.0;
const SETTINGS_H: f32 = 660.0;
const UNDO_CAPACITY: usize = 30;
/// 图标尺寸变更的合并窗口：滑杆连续步进时只保留最后一次，避免每一步都全量重解码。
const ICON_RESIZE_DEBOUNCE: f64 = 0.030;
/// 旧尺寸图标纹理在新尺寸就绪后的保留时长（期间作为拉伸占位，避免闪烁）。
const ICON_PRUNE_DELAY: f64 = 1.0;

/// 启动台热键是否为 `Win+Space`。该组合被系统保留，只能由键盘钩子接管。
fn is_win_space_hotkey(text: &str) -> bool {
    crate::config::parse_hotkey(text) == Some((false, false, false, true, "SPACE".to_string()))
}

/// 盒子的运行时状态（布局数据存放在 [`BoxConfig`]）。
struct BoxRuntime {
    /// 已解析的成员（源文件真实路径的元数据）。
    items: Vec<ItemMeta>,
    /// 无法解析的成员引用（路径不存在/不可读）；保留在配置中并给出可见提示。
    invalid: Vec<String>,
    /// 剪贴板盒内的搜索词（仅运行时，不持久化）。
    clip_search: String,
    scroll: f32,
    /// 多选集合：`model::path_key` 键。按路径而不是下标存储，
    /// 排序/重扫/切视图/滚动后都不会错位。
    selected: HashSet<String>,
    /// 键盘当前焦点条目（`path_key`）。
    focus: Option<String>,
    /// Shift 区间选择的锚点（`path_key`）。
    anchor: Option<String>,
    /// 每帧由内容区绘制写入：网格列数（列表视图为 1）。
    nav_cols: usize,
    /// 每帧由内容区绘制写入：列表行高。
    nav_row_h: f32,
    /// 每帧由内容区绘制写入：内容可视区（逻辑点）。
    nav_list: Rect,
    /// 每帧由内容区绘制写入：条目格子尺寸（列表为整行）。
    nav_cell: Vec2,
    /// 每帧由内容区绘制写入：内容区左上角（逻辑点，未滚动）。
    nav_origin: Pos2,
    /// 每帧由内容区绘制写入：当前内容视图（用于方向键换算）。
    nav_view: BoxView,
    /// 类型标签是否处于「…」展开状态（仅运行时，不持久化）。
    tabs_expanded: bool,
    /// 8 个类型 tab 的条目数量缓存（只在成员集合/元数据变化时重算）。
    counts: [usize; 8],
    /// `counts` 对应的成员版本；与 `items_rev` 不一致时重算。
    counts_rev: u64,
    /// 8 个软件类型 tab 的数量缓存（快捷方式盒）。
    soft_counts: [usize; 8],
    /// `soft_counts` 对应的成员版本。
    soft_counts_rev: u64,
    /// 成员集合/元数据版本，`refresh_box` 或原地改名时递增。
    items_rev: u64,
}

impl BoxRuntime {
    fn empty() -> Self {
        Self {
            items: Vec::new(),
            invalid: Vec::new(),
            clip_search: String::new(),
            scroll: 0.0,
            selected: HashSet::new(),
            focus: None,
            anchor: None,
            nav_cols: 1,
            nav_row_h: 1.0,
            nav_list: Rect::NOTHING,
            nav_cell: Vec2::ZERO,
            nav_origin: Pos2::ZERO,
            nav_view: BoxView::Icon,
            tabs_expanded: false,
            counts: [0; 8],
            counts_rev: 0,
            soft_counts: [0; 8],
            soft_counts_rev: 0,
            items_rev: 1,
        }
    }

    /// 8 个类型 tab 的数量；成员未变化时直接复用上一帧结果。
    fn file_counts(&mut self) -> [usize; 8] {
        if self.counts_rev != self.items_rev {
            for (i, filter) in FileFilter::TABS.iter().enumerate() {
                self.counts[i] = self
                    .items
                    .iter()
                    .filter(|item| model::file_filter_matches(*filter, item))
                    .count();
            }
            self.counts_rev = self.items_rev;
        }
        self.counts
    }

    /// 8 个软件类型 tab 的数量；成员未变化时复用上一帧结果。
    fn soft_counts(&mut self) -> [usize; 8] {
        if self.soft_counts_rev != self.items_rev {
            self.soft_counts = [0; 8];
            self.soft_counts[0] = self.items.len();
            for item in &self.items {
                let class = crate::software::class_of(&item.path, &item.name);
                self.soft_counts[class.index()] += 1;
            }
            self.soft_counts_rev = self.items_rev;
        }
        self.soft_counts
    }
}

/// 启动台排序/搜索结果缓存。
///
/// 键 = 归一化查询词 + 条目集合版本 + 使用记录版本；三者任一变化都会整体重算，
/// 因此缓存结果与「每帧重新 order_entries + 搜索排序」逐条一致。
struct LauncherResultCache {
    query: String,
    entries_rev: u64,
    usage_rev: u64,
    /// 本次结果使用的软件类型筛选。
    soft: SoftwareFilter,
    /// 已按「常用 → 最近启动 → 次数 → 名称」排好序的条目。
    ordered: Vec<ui::launcher::Entry>,
    /// 只按搜索词命中的下标（用于类型标签计数）。
    query_hits: Vec<usize>,
    /// 搜索命中 + 软件类型筛选后的下标，已按「最近打开优先」排好。
    filtered: Vec<usize>,
}

impl LauncherResultCache {
    /// 四个键都必须一致才可复用。
    fn matches(&self, query: &str, entries_rev: u64, usage_rev: u64, soft: SoftwareFilter) -> bool {
        self.query == query
            && self.entries_rev == entries_rev
            && self.usage_rev == usage_rev
            && self.soft == soft
    }
}

/// 启动台加载计时（仅 `DESKNEAT_LAUNCHER_PERF=1` 时创建）。
///
/// 记录「打开 → 首帧 → 首屏图标全部就位 → 全部条目图标就位」这三个时刻，
/// 并在全部就位时输出一次分段汇总；不开启时没有任何额外分配。
struct LauncherPerf {
    /// 本次打开的时间轴起点（`icons::timeline_us`）。
    open_us: u128,
    /// 扫描完成时的耗时（毫秒）；扫描可能早于打开发生。
    scan_ms: Option<f64>,
    /// 拼音索引构建耗时（毫秒）。
    index_ms: Option<f64>,
    /// 首屏（第 1 页）条目的纹理键。
    page1_keys: Vec<String>,
    /// 全部条目的纹理键。
    all_keys: Vec<String>,
    first_frame_logged: bool,
    page1_ready_logged: bool,
    all_ready_logged: bool,
    /// 各里程碑相对 `open_us` 的耗时（微秒）。
    first_frame_us: Option<u128>,
    page1_ready_us: Option<u128>,
    all_ready_us: Option<u128>,
    /// 逐图标三时刻：提取完成 / 纹理请求 / 首次绘制。
    done: std::collections::HashMap<String, u128>,
    uploaded: std::collections::HashMap<String, u128>,
    painted: std::collections::HashMap<String, u128>,
    /// 上一帧已绘制的首屏数量，用于输出每帧新增分布。
    last_page1_painted: usize,
    /// 上一帧「不透明度已到 1」的条目数：淡入是逐项错峰的，纹理就位 ≠ 用户看得见。
    last_opaque: usize,
    /// 当前页是否已首次整页完全不透明（用户可感知的「全部出现」）。
    page_visible_logged: bool,
}

enum DragKind {
    None,
    Item {
        path: PathBuf,
        icon: Option<egui::TextureId>,
        /// 源图标边长（逻辑点）：拖影按原尺寸绘制，始终以指针为中心。
        size: f32,
        from_box: Option<usize>,
    },
    /// 整组拖动（多选态）：一次移动多个成员引用。
    Items {
        paths: Vec<PathBuf>,
        icon: Option<egui::TextureId>,
        size: f32,
        from_box: Option<usize>,
        /// 拖动起点所在的条目：桌面整组移动时作为「整组平移」的基准锚点。
        anchor: PathBuf,
    },
    BoxMove {
        idx: usize,
        grab: Vec2,
    },
    BoxResize {
        idx: usize,
        /// 参与缩放的边（`EDGE_LEFT|EDGE_RIGHT|EDGE_TOP|EDGE_BOTTOM` 组合）。
        edges: u8,
        /// 按下瞬间的盒几何（物理像素 x/y/w/h），全程以此为准计算，避免累计误差。
        start: (f32, f32, f32, f32),
        origin: Pos2,
    },
}

/// egui 在 press→move→release 合并到同一帧时不会判定拖动（interaction.rs 明确注释），
/// 这里记下按住图标时的起点，释放帧用它兜底完成落点判定。
struct PendingItemPress {
    pos: Pos2,
    path: PathBuf,
    from_box: Option<usize>,
}

enum Modal {
    None,
    Confirmation(BoxConfirm),
    Color {
        idx: usize,
        color: [u8; 3],
        alpha: u8,
        /// 打开弹窗时的原值：实时预览直接写入盒子，取消时用它回滚。
        orig_color: [u8; 3],
        orig_alpha: u8,
    },
    /// 设置/修改某条待办的到期提醒。
    TodoDue(Box<DueEdit>),
}

/// 「到期提醒」弹窗的编辑态。
struct DueEdit {
    box_idx: usize,
    todo_id: String,
    /// 单行手输（如 `明天 09:00`），与下面的日期/时刻两个框互相回填。
    quick: String,
    /// 单行框最近一次提交失败的原因，显示在框下方。
    quick_error: Option<String>,
    /// 用户最后编辑的是单行框；保存时以它为准。
    quick_dirty: bool,
    /// 打开弹窗后首帧把键盘焦点放到单行框。
    focus: bool,
    /// 本地日期输入（`YYYY-MM-DD`）。
    date: String,
    /// 本地时刻输入（`HH:MM`），`all_day` 时忽略。
    time: String,
    all_day: bool,
    repeat: RepeatRule,
    interval_min: u32,
    error: Option<String>,
}

/// 需要二次确认的盒子操作。关闭（隐藏）不需要确认，这里只有不可撤销的删除。
enum BoxConfirm {
    /// 删除待办盒子：盒子与其全部待办事项一并清空（不涉及文件）。
    DeleteTodo { idx: usize },
    /// 解散盒子：删除盒子与成员引用，绝不删除任何真实文件。
    Dissolve { idx: usize },
}

/// 本帧绘制过程中产生的动作，绘制结束后统一处理，避免借用冲突。
pub(crate) enum UiAction {
    /// 新建指定类型的盒子（普通 / 文件 / 目录）
    NewBoxKind(BoxKind),
    /// 切换盒子类型（仅普通 / 文件 / 目录，且成员需与新类型匹配）
    SetBoxKind(usize, BoxKind),
    RenameBox(usize),
    ColorBox(usize),
    ToggleCollapse(usize),
    ToggleLock(usize),
    /// 关闭盒子：只隐藏并保留全部数据，可从设置页重新打开
    CloseBox(usize),
    ReopenBox(usize),
    /// 解散盒子：删除盒子与成员引用，真实文件保持原位
    DissolveBox(usize),
    /// 删除待办盒子：盒子与其全部事项一并清空（不涉及文件）
    DeleteTodoBox(usize),
    PasteIntoBox(usize),
    /// 在桌面新建文件夹并加入该盒子
    NewFolderInBox(usize),
    /// 在桌面新建文本文档并加入该盒子
    NewTextInBox(usize),
    /// 按盒子运行时的失效引用列表清理成员
    PruneInvalid(usize),
    /// 立即按类型整理桌面图标（只记录引用）
    AutoGroupAll,
    /// 清空剪贴板历史（保留剪贴板盒本身）
    ClearClipboard,
    /// 删除单条剪贴板记录
    ClipDelete(i64),
    /// 置顶/取消置顶单条剪贴板记录
    ClipSetPinned {
        id: i64,
        pinned: bool,
    },
    /// 粘贴单条剪贴板记录到当前前台窗口
    ClipPaste(ClipRecord),
    /// 暂停/继续剪贴板记录
    ClipTogglePause,
    SetBoxSort(usize, SortMode),
    /// 文件盒/普通盒的类型 tab：只改显示筛选，并把滚动位置重置到顶部
    SetFileFilter(usize, FileFilter),
    /// 快捷方式盒的软件类型 tab：只改显示筛选，并把滚动位置重置到顶部
    SetSoftFilter(usize, SoftwareFilter),
    /// 切换盒子内容视图（图标/列表/缩略图），持久化到配置
    SetBoxView(usize, crate::config::BoxView),
    SetDeskSort(SortMode),
    /// 清空棋盘占位，回到按排序紧凑排列
    RestoreAutoArrange,
    /// 把当前紧凑排列快照成棋盘占位，启用「拖到任意格」
    EnableBoardPlacement,
    /// 设置拖到已占格时的处理方式
    SetOccupiedDropMode(OccupiedDropMode),
    Open(PathBuf),
    PasteIntoDesktop,
    Undo,
    OpenSettings,
    /// 选择宠物图片（系统选图对话框，选中后写回配置并重新加载）。
    PetPickImage,
    /// 清除宠物图片（宠物不再显示，配置保留启用状态）。
    PetClearImage,
    /// 把宠物位置恢复为默认（主屏右下角），清除拖动记录。
    PetResetPosition,
    HideOverlay,
    Refresh,
    /// 桌面时钟快速定位到九宫格锚点（按时钟当前所在屏的工作区对齐并落盘）
    ClockSnap(ClockAnchor),
    /// 剪贴板盒条目点击：复制回剪贴板
    CopyClip(ClipRecord),
    /// 进入图标名称行内编辑（桌面图标或盒子内条目）
    BeginRename {
        box_idx: Option<usize>,
        item: usize,
    },
    /// 在屏幕物理坐标处弹出 Windows 原生右键菜单（尾部追加我们的项）
    ShowShellMenu {
        box_idx: Option<usize>,
        item: usize,
        x: i32,
        y: i32,
    },
    /// 直接执行一条菜单动作（内置降级菜单复用原生菜单的处理逻辑）
    ShellMenu(ShellMenuAction),
    /// 新建剪贴板盒
    NewClipBox,
    /// 新建待办盒
    NewTodoBox,
    /// 待办盒：新增一条
    TodoAdd(usize, String),
    /// 待办盒：切换完成状态
    TodoToggle(usize, String),
    /// 待办盒：删除一条
    TodoDelete(usize, String),
    /// 待办盒：提交行内编辑
    TodoCommit(usize, String, String),
    /// 待办盒：把一条事项移到最前并切换为手动排序
    TodoMoveTop(usize, String),
    /// 多选：删除整组到回收站
    GroupDelete(Vec<PathBuf>),
    /// 多选：复制整组路径（每行一个）
    GroupCopyPaths(Vec<PathBuf>),
    /// 多选：从盒子移出引用
    GroupEject {
        box_idx: usize,
        paths: Vec<PathBuf>,
    },
    /// 多选：把整组加入另一个盒子（只移动引用）
    GroupMoveToBox {
        from: usize,
        paths: Vec<PathBuf>,
        to: usize,
    },
    /// 桌面多选：把整组加入某个盒子（系统项自动跳过）
    GroupAddToBox {
        paths: Vec<PathBuf>,
        to: usize,
    },
    /// 多选：把整组路径写入剪贴板盒
    GroupAddClip(Vec<PathBuf>),
}

/// 名称文本选择的唯一目标：桌面图标或某个盒子里的某个条目。
///
/// 用紧凑的下标而不是字符串键，避免每帧为每个图标分配 `format!`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LabelTarget {
    /// `None` = 桌面；`Some(i)` = 第 i 个盒子。
    box_idx: Option<usize>,
    item: usize,
}

impl LabelTarget {
    fn desktop(item: usize) -> Self {
        Self {
            box_idx: None,
            item,
        }
    }

    fn in_box(box_idx: usize, item: usize) -> Self {
        Self {
            box_idx: Some(box_idx),
            item,
        }
    }
}

/// 名称文本选择状态（跨帧保留，供 Ctrl+C 与选区高亮使用）。
#[derive(Default)]
struct TextSelection {
    target: Option<LabelTarget>,
    anchor: usize,
    cursor: usize,
    /// 上一帧该名称的文字交互区域；在区域外按下时清除选中。
    zone: Option<Rect>,
    /// 当前选中的文本（字符区间对应的原文；无选中时为空）。
    selected: String,
    /// 是否处于按住拖动中（松开后保留选区）。
    dragging: bool,
}

/// 待办项行内编辑状态（同一时刻只编辑一项）。
#[derive(Clone, Debug)]
struct TodoEdit {
    box_idx: usize,
    id: String,
    text: String,
    /// 下一帧是否需要把键盘焦点交给文本框
    focus: bool,
}

/// 原生菜单不可用时替代显示的内置菜单（位置为叠加层 egui 点坐标）。
struct FallbackMenu {
    request: crate::platform::shell_menu::ShellMenuRequest,
    pos: Pos2,
}

/// 盒内框选（拖出矩形选择范围内条目）。
struct Marquee {
    box_idx: usize,
    start: Pos2,
    current: Pos2,
    /// Ctrl 框选为追加；否则替换。
    additive: bool,
}

/// 框选命中项：(真实下标, 路径, 名称, 修改时间)。
type MarqueeHit = (usize, PathBuf, String, u64);

/// 桌面空白区框选（拖出矩形选择范围内图标）。
struct DeskMarquee {
    start: Pos2,
    current: Pos2,
    /// Ctrl 框选为追加；否则替换。
    additive: bool,
}

/// 多选右键菜单（纯 egui 自绘）：动作作用于整组。
#[derive(Clone)]
struct GroupMenu {
    /// `Some(i)` = 盒子内多选；`None` = 桌面多选。
    box_idx: Option<usize>,
    paths: Vec<PathBuf>,
    pos: Pos2,
}

/// 当前唯一选中项：空格预览的目标（路径 + 点击时的格子矩形）。
#[derive(Clone, Debug)]
struct Selection {
    path: PathBuf,
    name: String,
    modified: u64,
    /// 叠加层逻辑点坐标里的所属格子，用于预览面板就近弹出。
    anchor: Rect,
}

/// 快速预览面板状态（`data` 为 `None` 表示后台抽取仍在进行）。
struct PreviewView {
    path: PathBuf,
    name: String,
    modified: u64,
    anchor: Rect,
    data: Option<PreviewData>,
    /// 打开时刻（egui 秒），用于耗时与存活时间日志。
    opened_at: f64,
    /// 上一帧面板实际矩形（逻辑点），用于限定 Esc / Ctrl+C 的屏幕物理矩形。
    rect: Option<Rect>,
    /// 上一帧实测尺寸：高度由内容撑开，下一帧据此精确定位，避免预留空高。
    size: Option<Vec2>,
    /// 上一次写定位日志时的矩形，只在落点变化时记录。
    logged_rect: Option<Rect>,
    /// 压缩包树的展开状态（其它预览类型不使用）。
    archive_tree: ArchiveTreeState,
    /// SVG 是否显示源码（false = 显示缩略图）；其它预览类型不使用。
    svg_source: bool,
    /// 资源管理器预览：面板画在独立顶层窗口里，而不是叠加层内。
    external: Option<ExternalPreview>,
}

/// 资源管理器内打开的独立预览窗口（`AlwaysOnTop` + 无边框 + 不进任务栏）。
#[derive(Clone, Debug)]
struct ExternalPreview {
    /// 面板屏幕物理矩形 `(x, y, w, h)`。
    screen: (i32, i32, i32, i32),
    /// 面板所在显示器的工作区（物理像素）：自适应尺寸与夹取都以它为准。
    work: (i32, i32, i32, i32),
    /// 该屏 DPI 缩放：把物理矩形换算成视口逻辑点。
    scale: f32,
    /// 是否已补上「不激活」扩展样式并登记句柄。
    passive: bool,
    /// 是否已按目标显示器的 DPI 把窗口物理矩形校正到位。
    placed: bool,
    /// 已校正的帧数：DPI 反馈异常时最多校正几帧，避免窗口每帧重设造成持续重绘。
    place_frames: u8,
    /// 选中项的屏幕物理矩形 `(x, y, w, h)`；位置与桌面预览共用同一套锚点规则。
    anchor_phys: Option<(i32, i32, i32, i32)>,
}

/// 图标名称行内编辑状态（同一时刻只编辑一个名称）。
#[derive(Clone, Debug)]
struct NameEdit {
    target: LabelTarget,
    /// 编辑前的真实路径（重命名成功后据此更新图标缓存）。
    path: PathBuf,
    /// 编辑中的文本；提交时作为真实文件名。
    text: String,
    /// 下一帧是否需要把键盘焦点交给文本框
    focus: bool,
}

/// 盒子名称行内编辑状态（标题栏双击进入，同一时刻只编辑一个盒子）。
#[derive(Clone, Debug)]
struct BoxNameEdit {
    idx: usize,
    text: String,
    /// 下一帧是否需要把键盘焦点交给文本框
    focus: bool,
}

impl TextSelection {
    fn range(&self) -> (usize, usize) {
        (self.anchor.min(self.cursor), self.anchor.max(self.cursor))
    }

    fn has_selection(&self) -> bool {
        self.target.is_some() && self.anchor != self.cursor
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

pub struct DeskApp {
    ctx: egui::Context,
    cfg: AppConfig,
    saver: ConfigSaver,
    dark: bool,
    pal: theme::Palette,
    sink: EventSink,
    rx: Receiver<BgEvent>,
    icon_tx: IconSender,
    textures: TextureCache,
    /// 纹理请求实际使用的图标尺寸（配置变更经过 30ms 合并后才更新）。
    tex_icon_size: u32,
    /// 图标尺寸变更的合并截止时间（egui 秒）。
    icon_resize_at: Option<f64>,
    /// 旧尺寸纹理的清理截止时间；到期前保留旧纹理作为占位。
    icon_prune_at: Option<f64>,
    /// 图标大小滑杆是否处于按住/拖动状态（跨 viewport，故由设置窗口写入）。
    icon_slider_held: bool,
    overlay_visible: bool,
    /// 上一次写入键盘钩子的 NAV_ARMED 值（仅在变化时记日志，便于真机排查）。
    nav_armed_prev: bool,
    /// 钩子转交来的空格请求：延迟到本帧绘制结束（点击已处理）后再判定打开/忽略。
    pending_toggle_preview: bool,
    /// 钩子转交来的回车请求：与空格同一时机处理，打开唯一选中项。
    pending_open_selected: bool,
    /// 上一帧的前台窗口；用于在外部窗口关闭、焦点回到桌面时自动重新接管键盘。
    last_foreground: isize,
    /// 上一次尝试自动接管键盘的时间（秒，egui 时间轴），用于限频。
    last_claim_try: f64,
    /// 资源管理器预览的请求序号：每次开关递增，用于丢弃过期的 COM 查询结果。
    explorer_preview_seq: u64,
    /// 单帧拖动兜底：按住图标时的起点；仅在手指按住期间存在。
    pending_item_press: Option<PendingItemPress>,
    overlay: crate::platform::PxRect,
    /// 窗口的 pixels_per_point（物理像素 ↔ egui 点的唯一换算基准）
    scale: f32,
    /// 每块显示器的物理工作区与各自 DPI 缩放
    monitors: Vec<desktop::MonitorInfo>,
    boxes: Vec<BoxRuntime>,
    /// 用户桌面的原始扫描结果（未剔除盒子成员，供重建时复用）
    desktop_user: Vec<ItemMeta>,
    /// 合并后的桌面网格（已剔除已归属盒子的条目）
    desktop_items: Vec<ItemMeta>,
    desktop_public: Vec<ItemMeta>,
    /// 回收站是否非空（决定「回收站」系统项使用空桶还是满桶图标）。
    recycle_full: bool,
    /// 桌面目录已见过的路径集合，用于识别「新出现」的图标（首次扫描不搬动）。
    desktop_user_paths: std::collections::HashSet<PathBuf>,
    desktop_public_paths: std::collections::HashSet<PathBuf>,
    desktop_user_ready: bool,
    desktop_public_ready: bool,
    /// 本次启动是否已把整理层保存的桌面网格应用到原生图标层（只做一次）。
    native_layout_applied: bool,
    /// 本次运行的桌面会话（启动快照 + 迁移映射 + 新增队列）。
    session: Option<crate::session::Session>,
    /// 新增条目扫描节流。
    last_session_refresh: std::time::Instant,
    /// 剪贴板盒的基线数据（全部类型、无搜索），盒内再做搜索与类型筛选。
    clip_box_records: Vec<ClipRecord>,
    /// 桌面时钟拖动中的抓取偏移（逻辑点，相对时钟左上角）。
    clock_drag: Option<Vec2>,
    /// 桌面倒计时拖动中的抓取偏移（实例下标 + 逻辑点偏移）。
    countdown_drag: Option<(usize, Vec2)>,
    /// 桌面宠物运行时（独立视口，配置关闭时不创建）。
    pet: pet::PetRuntime,
    /// 桌面 Ctrl+滚轮缩放的滚轮累计器。
    zoom_wheel: zoom::WheelZoom,
    /// 截图 / 文字识别运行时（独立模块，不复用桌面叠加层状态）。
    shot: crate::screenshot::ShotState,
    /// 待办盒新建输入框内容（同一时刻只编辑一个盒子）
    todo_draft: String,
    /// 待办项行内编辑状态
    todo_edit: Option<TodoEdit>,
    /// 图标名称行内编辑状态
    name_edit: Option<NameEdit>,
    /// 盒子标题行内编辑状态
    box_name_edit: Option<BoxNameEdit>,
    /// 桌面原生菜单不可用时的内置菜单位置
    desktop_fallback_menu: Option<egui::Pos2>,
    /// 原生菜单不可用时临时显示的内置菜单
    fallback_menu: Option<FallbackMenu>,
    /// 名称编辑框所在区域（由绘制循环按当前命中区写入）
    name_edit_zone: Option<Rect>,
    /// 名称编辑框字号（跟随图标尺寸联动）
    name_edit_font: f32,
    /// 性能诊断（DESKNEAT_PERF=1）：进程启动时刻与首个缩略图到达时刻
    perf_start: Option<std::time::Instant>,
    perf_first_thumb: Option<std::time::Instant>,
    /// 叠加层是否处于临时接收键盘输入的状态
    text_input_active: bool,
    drag: DragKind,
    /// 拖动落点若命中文件夹，记录该目录（仅用于落点高亮；释放时按实际坐标重新判定）。
    folder_drop: Option<PathBuf>,
    /// 已把当前拖动转成系统 OLE 拖放（拖出到资源管理器），避免重入。
    ole_export_active: bool,
    /// 系统拖放结束后的短暂抑制窗口（egui 时间，秒）：模态拖放期间积压的按键事件
    /// 会在返回后补发，若不忽略会按内部拖动再落一次格。
    export_guard_until: f64,
    /// 系统拖放结束后延后一帧再全量刷新盒子：先让释放帧把拖影清掉并重绘，
    /// 避免盒子成员多时在松手那一帧卡住。
    pending_boxes_refresh: bool,
    modal: Modal,
    /// 当前弹窗的居中点（egui 点，叠加层视口坐标）；打开时按鼠标所在工作区算一次。
    modal_anchor: Option<Pos2>,
    /// 独立设置窗口是否打开
    settings_open: bool,
    settings_needs_focus: bool,
    /// 全屏启动台是否打开（独立 topmost 视口，铺满工作区）。
    launcher_open: bool,
    /// 启动台目标矩形（打开时鼠标所在显示器的工作区，物理像素）。
    launcher_rect: crate::platform::PxRect,
    /// 打开启动台前的前台窗口，关闭时归还焦点。
    launcher_prev_fg: WindowRef,
    /// 启动台条目缓存（后台扫描结果）。
    launcher_entries: Vec<ui::launcher::Entry>,
    /// 最近一次扫描完成时间；超过 5 分钟再次打开时重扫。
    launcher_scanned_at: Option<std::time::Instant>,
    /// 是否已有扫描线程在跑（避免快速反复开关触发重复扫描）。
    launcher_scanning: bool,
    /// 搜索词。
    launcher_query: String,
    /// 启动台软件类型筛选（打开时重置为「全部」）。
    launcher_soft: SoftwareFilter,
    /// 过滤后列表中的键盘选中下标。
    launcher_sel: usize,
    /// 当前页码（0 起）；每次打开启动台回到第一页。
    launcher_page: usize,
    /// 上一帧网格可用高度（分页容量；首帧用估算值）。
    launcher_grid_h: f32,
    /// 滚轮累积量：超过阈值才翻页，避免一次手势连翻多页。
    launcher_wheel_accum: f32,
    /// 拼音搜索索引（路径 → 索引），扫描完成时一次性构建，按键时只查询不重算。
    launcher_search: std::collections::HashMap<std::path::PathBuf, ui::launcher::NameIndex>,
    /// 上一次记录过耗时的查询词，避免同一查询每帧重复写日志。
    launcher_last_query: String,
    /// 排序/搜索结果缓存（查询词 + 条目版本 + 使用记录版本）。
    launcher_cache: Option<LauncherResultCache>,
    /// 条目集合版本：扫描完成/索引重建时递增。
    launcher_entries_rev: u64,
    /// 使用记录版本：启动应用或清理记录时递增。
    launcher_usage_rev: u64,
    /// 是否需要把窗口焦点交给启动台。
    launcher_need_focus: bool,
    /// 是否需要把文本焦点交给搜索框。
    launcher_focus_text: bool,
    /// 启动台背景：预模糊的壁纸快照纹理（与盒子文字判定共用同一份快照）。
    launcher_bg: Option<egui::TextureHandle>,
    /// 壁纸快照（低分辨率预模糊）：盒子文字深浅判定的唯一数据源。
    wallpaper: Option<crate::platform::wallpaper::Snapshot>,
    /// 壁纸快照是否正在后台生成。
    wallpaper_loading: bool,
    /// 生成期间又收到变更：完成后立刻再采一次，避免漏掉最后一次换图。
    wallpaper_reload_pending: bool,
    /// 当前快照对应的壁纸指纹；用于过滤重复的 WM_SETTINGCHANGE。
    wallpaper_fp: Option<String>,
    /// 每盒文字色调（下标与 `cfg.boxes` 对齐）；`None` = 回退主题色。
    box_tones: Vec<Option<box_text::TextTone>>,
    /// 壁纸映射用的显示器物理矩形：随快照刷新一次，绘制标签时不再枚举显示器。
    wallpaper_monitors: Vec<crate::platform::PxRect>,
    /// 上次判定使用的盒子几何/底色签名，未变化时不重复采样。
    tone_sig: Option<u64>,
    /// 是否处于系统高对比度模式：此时一切文字都用系统色，不被壁纸判定覆盖。
    high_contrast: bool,
    /// 壁纸变更轮询监听（幻灯片轮播兜底）。
    wallpaper_watch: Option<crate::platform::wallpaper_watch::WallpaperWatcher>,
    /// 启动台逐项淡入的起始时刻（动画只在短时间内请求重绘）。
    launcher_anim_start: Option<std::time::Instant>,
    /// 启动台翻页淡入的起始时刻（每次页码变化更新）。
    launcher_page_changed_at: Option<std::time::Instant>,
    /// 计时用：首帧是否已记录。
    launcher_perf_frame_logged: bool,
    /// 计时用：已经贴上真实纹理的图标键（避免重复记录）。
    launcher_perf_painted: std::collections::HashSet<String>,
    /// 启动台加载计时（`DESKNEAT_LAUNCHER_PERF=1` 时由打开动作创建）。
    launcher_perf: Option<LauncherPerf>,
    /// 启动台后台扫描的启动时刻（用于记录扫描耗时）。
    launcher_scan_started_at: Option<std::time::Instant>,
    /// 开始菜单变更监听；`None` 表示未启动（退化为打开时/5 分钟手动刷新）。
    launcher_watch: Option<crate::platform::start_menu_watch::StartMenuWatcher>,
    /// 扫描期间又收到变更：本轮完成后立刻补扫一次。
    launcher_rescan_pending: Option<u128>,
    /// 最近一次扫描使用的去重开关值（用于检测设置页改动）。
    launcher_dedupe_active: bool,
    /// 最近一次扫描使用的「只显示应用入口」开关值。
    launcher_entries_only_active: bool,
    /// 最近一次扫描时的手动隐藏列表（用于检测设置页的恢复操作）。
    launcher_hidden_active: Vec<String>,
    /// 盒子拖动的磁吸提示线（物理像素，当前帧有效）
    snap_guides: Vec<model::SnapGuide>,
    store: Store,
    clip: ClipService,
    clip_cfg: Arc<RwLock<crate::config::ClipboardConfig>>,
    clip_paused: Arc<AtomicBool>,
    layer: desktop::DesktopLayer,
    undo: UndoStack,
    pending_moves: usize,
    toast: Option<(String, f64)>,
    _single: Option<SingleInstance>,
    desktop_watcher: WatcherHandle,
    shutting_down: bool,
    /// 需要重排窗口层级（首帧、显示器变化、重新显示叠加层后）
    zorder_pending: bool,
    /// 剩余重试次数：显示器变化后窗口位置命令是异步生效的，区域裁剪需要等窗口到位。
    region_retry: u8,
    /// 盒子/控件区域需要重算。
    region_dirty: bool,
    /// 显示器物理矩形（rcMonitor），用于壁纸 UV 映射。
    monitor_rects: Vec<crate::platform::PxRect>,
    /// 下一次「原生图标避开盒子」的对账时刻（秒，egui 时间轴）。
    native_arrange_at: f64,
    /// debug 重绘计数：(区间起点秒, 帧数)，用于验证"鼠标移动不产生可见重绘"。
    frame_marks: Option<(f64, u32)>,
    /// 帧耗时统计：(区间起点秒, 帧数, 累计毫秒, 最大毫秒)
    frame_cost: Option<(f64, u32, f64, f64)>,
    /// 分项耗时统计：(区间起点秒, 帧数, 叠加层累计 ms, 模态累计 ms, 设置累计 ms)
    frame_split: Option<(f64, u32, f64, f64, f64)>,
    /// 图标名称换行缓存：真实字形测量较贵，按（名称 + 可用宽度 + 字号）缓存命中。
    label_cache: LabelCache,
    /// 名称文本选择状态（同一时刻只支持一个名称的选区）。
    text_sel: TextSelection,
    /// 当前唯一选中项（空格预览目标）；点空白处清除。
    sel_item: Option<Selection>,
    /// 快速预览面板状态。
    preview: Option<PreviewView>,
    /// 预览内容抽取请求通道（后台线程解析，结果经 BgEvent 回传）。
    preview_tx: Sender<preview::PreviewRequest>,
    /// 盒内框选状态。
    marquee: Option<Marquee>,
    /// 桌面框选状态。
    desk_marquee: Option<DeskMarquee>,
    /// 桌面多选集合（`model::path_key`）。
    desk_selected: HashSet<String>,
    /// 桌面 Shift 区间选择的锚点（`model::path_key`）。
    desk_anchor: Option<String>,
    /// 桌面选区变化时是否已记录过「多选不预览」日志（避免每帧刷屏）。
    desk_multi_logged: bool,
    /// 多选右键菜单。
    group_menu: Option<GroupMenu>,
    /// 键盘导航当前聚焦的盒子。
    focus_box: Option<usize>,
    /// 成员存在性监听（文件被删除后自动清理引用）。
    probe: crate::member_probe::ProbeHandle,
    /// 上一次下发给探测线程的成员签名，避免重复下发。
    probe_paths_sig: String,
    /// 已用 egui 实际 pixels_per_point 校正过缩放
    pp_synced: bool,
    /// 启动门控：桌面（Progman/DefView/任务栏）已稳定就绪，才可以接管图标层/提交布局。
    desktop_ready: bool,
    /// 下一次桌面就绪探测的 egui 时间（秒）。
    desktop_probe_at: f64,
    /// 启动期显示器稳定性跟踪；`None` = 已完成校正。
    monitor_stability: Option<display::MonitorStability>,
    /// 下一次显示器拓扑采样的 egui 时间（秒）。
    monitor_probe_at: f64,
    /// 显示器已稳定但桌面还没就绪：等就绪后再做一次性布局校正。
    startup_layout_pending: bool,
    /// 进程启动时刻，用于"启动→首帧"测量
    started_at: std::time::Instant,
    first_frame_logged: bool,
}

impl DeskApp {
    pub fn new(
        ctx: egui::Context,
        mut cfg: AppConfig,
        warning: Option<String>,
        single: Option<SingleInstance>,
        desktop_ready: bool,
    ) -> Self {
        // 构造耗时基线：各启动阶段分别计时，退出前与进程起点一起汇总。
        let t_new = std::time::Instant::now();
        let (sink, rx) = EventSink::new(ctx.clone());
        let (icon_tx, icon_rx) = icons::spawn_worker();
        {
            let sink_icons = sink.clone();
            std::thread::Builder::new()
                .name("icon-bridge".into())
                .spawn(move || {
                    while let Ok(resp) = icon_rx.recv() {
                        sink_icons.emit(BgEvent::IconLoaded(resp));
                    }
                })
                .ok();
        }
        let (preview_tx, preview_rx) = preview::spawn_worker();
        preview::spawn_bridge(sink.clone(), preview_rx);
        // 手动软件标签先同步给分类器：启动台后台扫描与首帧盒子排序都要用上。
        crate::software::set_tags(
            cfg.software_tags
                .iter()
                .map(|(key, class)| (key.clone(), *class)),
        );
        // 启动台预热：应用构造完成就在后台扫描开始菜单（独立线程，不占用首帧）。
        // 首帧前只做扫描，图标仍由扫描完成后的预取统一入队，与原契约一致。
        // 这样首次打开启动台时条目通常已就绪，不再等固定 4s。
        let launcher_dedupe = cfg.general.launcher_dedupe;
        let launcher_hidden_active = cfg.general.launcher_hidden.clone();
        let launcher_entries_only_active = cfg.general.launcher_entries_only;
        let launcher_warmup_started = {
            let sink = sink.clone();
            let spawned = std::thread::Builder::new()
                .name("launcher-scan".into())
                .spawn(move || {
                    sink.emit(BgEvent::LauncherScanned {
                        scan: ui::launcher::scan(launcher_dedupe),
                        detected_us: None,
                    })
                })
                .is_ok();
            if spawned {
                log::info!("启动台预热：启动后立即后台扫描");
            }
            spawned
        };
        // 图标磁盘缓存：后台做一次清理（临时文件/失效条目/容量），不阻塞首帧。
        crate::platform::icon_cache::start_maintenance();
        // 开始菜单变更监听：只影响启动台条目与图标缓存，失败时保持原有手动刷新节奏。
        let launcher_watch = crate::platform::start_menu_watch::spawn(sink.clone());

        // 盒子 id 同时是磁盘目录名，必须保证存在
        for b in cfg.boxes.iter_mut() {
            if b.id.is_empty() {
                b.id = util::gen_id("box-");
            }
        }

        // 旧配置没有全局「盒子背景不透明度」字段，首次升级沿用原默认配色的 alpha，
        // 避免升级瞬间所有盒子外观突变；之后设置页滑杆以全局值为准。
        // 缺省值随默认 alpha 一起从 190 调到 16，哨兵值需同步，否则旧配置永远不会命中。
        if cfg.desktop.box_opacity == 16 && cfg.desktop.box_defaults.alpha != 16 {
            cfg.desktop.box_opacity = cfg.desktop.box_defaults.alpha;
        }

        // 旧版盒子内容在遗留目录里：接管为路径引用（只读，不移动文件）。
        let seeded = crate::migration::seed_legacy_members(&mut cfg, &util::boxes_dir());
        if seeded > 0 {
            log::info!("已从旧盒子目录接管 {seeded} 个成员引用（文件保持原位）");
        }
        let mut boxes: Vec<BoxRuntime> = cfg.boxes.iter().map(|_| BoxRuntime::empty()).collect();

        // 首次运行：默认创建「文件盒子」「目录盒子」，作为自动归类目标。
        // 只在从未创建过时执行一次；用户删除后不再自动重建。
        let mut created_group_boxes = false;
        if cfg.desktop.auto_group && !cfg.desktop.group_boxes_created {
            let scale = desktop::system_scale().max(1.0);
            let area = desktop::primary_work_area();
            let work = (area.x as f32, area.y as f32, area.w as f32, area.h as f32);
            let margin = 18.0 * scale;
            let gap = 14.0 * scale;
            let defaults = cfg.desktop.box_defaults.clone();
            let mut others: Vec<(f32, f32, f32, f32)> =
                cfg.boxes.iter().map(|b| (b.x, b.y, b.w, b.h)).collect();
            for (kind, name) in [
                (BoxKind::Files, crate::i18n::tr("文件盒子")),
                (BoxKind::Dirs, crate::i18n::tr("目录盒子")),
            ] {
                if cfg.boxes.iter().any(|b| b.kind == kind) {
                    continue;
                }
                let w = (defaults.w * scale).clamp(280.0 * scale, (work.2 - 2.0 * margin).max(0.0));
                let h = (defaults.h * scale).clamp(220.0 * scale, (work.3 - 2.0 * margin).max(0.0));
                let (x, y) = model::docked_box_pos(work, w, h, margin, gap, &others);
                let id = util::gen_id("box-");
                others.push((x, y, w, h));
                boxes.push(BoxRuntime::empty());
                cfg.boxes.push(BoxConfig {
                    id,
                    name: name.to_string(),
                    kind,
                    clip_filter: ClipFilter::All,
                    file_filter: FileFilter::All,
                    soft_filter: SoftwareFilter::All,
                    todos: Vec::new(),
                    todo_sort: TodoSort::Manual,
                    view: cfg.desktop.default_box_view,
                    members: Vec::new(),
                    manual_order: Vec::new(),
                    x,
                    y,
                    w,
                    h,
                    color: defaults.color,
                    alpha: defaults.alpha,
                    collapsed: false,
                    locked: false,
                    closed: false,
                    sort: SortMode::Name,
                });
                created_group_boxes = true;
            }
            cfg.desktop.group_boxes_created = true;
        }

        // 会话自动还原：先补还原上次未完成的会话，再记录本次启动快照（必须在迁移前）。
        let desktop_root = util::user_desktop_dir();
        // 上一次退出若把位置写回交给了后台进程，先等它完成，避免本次启动快照
        // 读到尚未落位的图标（仅在「退出后立刻重启」的窗口内会发生）。
        let pending_wait = crate::session::wait_pending_positions(6000);
        if pending_wait > 0 {
            log::info!("[session] 等待后台顺序还原 {pending_wait} ms");
        }
        let t_prepare = std::time::Instant::now();
        // 盒子目录只是数据载体：统一打隐藏+系统属性，避免作为桌面图标出现；
        // 刷新的时机在会话快照之前，快照里不会再包含这三个目录。
        crate::boxstore::hide_box_dirs(&cfg, &desktop_root);
        // 盒子目录不再作为桌面图标：同步移除它们的棋盘槽位，避免留下永远匹配不到的死键。
        let carrier_keys: std::collections::HashSet<String> = cfg
            .boxes
            .iter()
            .filter(|b| b.kind.uses_dir())
            .map(|b| model::path_key(&crate::boxstore::box_dir(b, &desktop_root)))
            .collect();
        cfg.desktop.slots.retain(|s| !carrier_keys.contains(&s.key));
        desktop::refresh_desktop();
        let prepare_ms = t_prepare.elapsed().as_millis();
        let t_recover = std::time::Instant::now();
        let session_recovered = if cfg.general.auto_rollback {
            crate::session::recover_pending(&mut cfg, &desktop_root)
        } else {
            crate::session::discard_pending();
            crate::session::RollbackReport::default()
        };
        let recover_ms = t_recover.elapsed().as_millis();
        if session_recovered.restored > 0 || !session_recovered.is_clean() {
            log::warn!(
                "启动补还原：搬回 {} 项，失败 {} 项",
                session_recovered.restored,
                session_recovered.failed + session_recovered.new_failed
            );
        }
        let t_snapshot = std::time::Instant::now();
        let mut session_rec = if cfg.general.auto_rollback {
            Some(crate::session::begin(&desktop_root))
        } else {
            None
        };
        let snapshot_ms = t_snapshot.elapsed().as_millis();

        // 2-A：盒子成员真实搬进 Desktop\<盒子名>\，桌面不再重影。
        // 先回滚上次未完成的清单，再执行本次迁移；失败自动回滚，不影响启动。
        let t_migrate = std::time::Instant::now();
        let recovered = crate::boxstore::recover_incomplete();
        if recovered > 0 {
            log::warn!("已回滚上次未完成的盒子迁移 {recovered} 项");
        }
        let box_move = crate::boxstore::migrate(&mut cfg, &desktop_root);
        if box_move.moved > 0 {
            log::info!("盒子成员已迁移到盒子文件夹：{} 项", box_move.moved);
        }
        if let Some(s) = &mut session_rec {
            crate::session::attach_moves(s, box_move.manifest.as_deref());
            crate::session::save(s);
        }
        let migrate_ms = t_migrate.elapsed().as_millis();
        // 已完成的迁移清单回放：同步手动顺序/覆盖记录里的旧路径（幂等）。
        let t_repair = std::time::Instant::now();
        let repaired = crate::boxstore::repair_references(&mut cfg);
        let repair_ms = t_repair.elapsed().as_millis();
        if repaired > 0 {
            log::info!("已把 {repaired} 条旧路径引用同步到盒子文件夹");
        }
        log::info!(
            "[启动] 阶段耗时：目录准备 {prepare_ms} ms，补还原 {recover_ms} ms（{} 项），快照 {snapshot_ms} ms（{} 项），迁移 {migrate_ms} ms（{} 项），引用修复 {repair_ms} ms，合计 {} ms",
            session_recovered.restored,
            session_rec.as_ref().map(|s| s.items.len()).unwrap_or(0),
            box_move.moved,
            t_new.elapsed().as_millis()
        );
        if let Some(err) = &box_move.error {
            log::error!("盒子成员迁移失败：{err}");
        }
        for warning in &box_move.warnings {
            log::warn!("{warning}");
        }

        let clip = Arc::new(RwLock::new(cfg.clipboard.clone()));
        let paused = Arc::new(AtomicBool::new(!cfg.clipboard.enabled));
        let store = Store::spawn(sink.clone());
        let service = ClipService::spawn(sink.clone(), store.clone(), clip.clone(), paused.clone());

        // 消息窗口的到期提醒定时器依赖调度快照，必须在 spawn 之前装载。
        crate::reminder::scheduler::sync_from_config(&cfg);
        message_window::spawn(
            sink.clone(),
            HotkeySpec::from_config(&cfg.clipboard.hotkey),
            HotkeySpec::from_config(&cfg.general.launcher_hotkey),
            cfg.screenshot
                .enabled
                .then(|| HotkeySpec::from_config(&cfg.screenshot.hotkey))
                .flatten(),
            cfg.screenshot
                .enabled
                .then(|| HotkeySpec::from_config(&cfg.screenshot.restore_hotkey))
                .flatten(),
        );
        message_window::set_paused(!cfg.clipboard.enabled);
        message_window::set_overlay_visible(cfg.general.show_overlay);
        // 不启动周期守护：叠加层保持顶层透明窗口，由 shell 事件驱动校正 z 序。
        // 回收站不在桌面目录监听范围内：后台线程每 2 秒轻量查询一次，状态变化才唤醒 UI。
        let recycle_full = shell::recycle_bin_has_items().unwrap_or(false);
        shell::spawn_recycle_bin_watcher(sink.clone(), recycle_full);
        crate::platform::key_hook::install(sink.clone());
        // Win+Space 无法通过 RegisterHotKey 注册，交给低级键盘钩子接管。
        crate::platform::key_hook::set_launcher_win_space(is_win_space_hotkey(
            &cfg.general.launcher_hotkey,
        ));
        let probe = crate::member_probe::spawn(sink.clone());

        let desktop_specs = vec![
            WatchSpec {
                dir: util::user_desktop_dir(),
                recursive: false,
            },
            WatchSpec {
                dir: util::public_desktop_dir(),
                recursive: false,
            },
        ];
        watcher::initial_scan(sink.clone(), desktop_specs.clone());
        let desktop_watcher = watcher::spawn(sink.clone(), desktop_specs);

        if autostart::is_enabled() != cfg.general.autostart {
            if let Err(e) = autostart::set_enabled(cfg.general.autostart) {
                log::warn!("同步开机自启设置失败: {e}");
            }
        }

        let dark = theme::is_dark(cfg.theme);
        theme::apply(&ctx, dark);
        let pal = theme::palette(dark);
        let overlay = desktop::work_area();
        let scale = desktop::system_scale().max(1.0);
        let found_monitors = display::sorted_monitors();
        let current_sig = display::signature(&found_monitors);
        // 上次运行结束时记录的显示器配置：重启后先沿用，枚举稳定前不校正布局。
        let last_monitors = cfg.desktop.last_monitors.clone();
        let layout_matches_last =
            !last_monitors.is_empty() && display::same_layout(&last_monitors, &current_sig);
        // 与上次不一致时，先用上次记录的几何渲染（避免临时枚举把图标挤到左上），
        // 等连续采样稳定后再切到真实几何并落盘。
        let monitors = if !last_monitors.is_empty() && !layout_matches_last {
            display::monitors_from_records(&last_monitors)
        } else {
            found_monitors
        };
        // 稳定性基线用「上次记录」：与本次枚举不一致时先判为 Changed，
        // 不立刻校正；连续采到同一套新几何后才落盘。
        let stability_seed = if last_monitors.is_empty() {
            current_sig.clone()
        } else {
            last_monitors.clone()
        };
        let monitor_stability = Some(display::MonitorStability::new(stability_seed, 3, 3.0));
        let overlay_visible = cfg.general.show_overlay;
        // 旧配置/外部改坏的值可能超出缩放范围：夹回可缩放区间，避免 0 尺寸布局。
        cfg.desktop.icon_size = cfg.desktop.icon_size.clamp(zoom::MIN_ICON, zoom::MAX_ICON);
        // 网格间距同样夹到允许区间：旧配置（18）会被抬到下限，为选中放大留出余量；
        // 棋盘槽位在桌面首次就绪后由 `sync_desktop_board` 按新格子重新夹取。
        cfg.desktop.spacing = cfg
            .desktop
            .spacing
            .clamp(DESKTOP_SPACING_MIN, DESKTOP_SPACING_MAX);
        let tex_icon_size = cfg.desktop.icon_size;

        // 启动台只保留应用入口：加载时先清掉指向桌面文件/目录/普通文件的频率记录。
        let usage_before = cfg.launcher_usage.len();
        ui::launcher::prune_usage_paths(&mut cfg.launcher_usage);
        let usage_cleaned = cfg.launcher_usage.len() != usage_before;

        let toast = warning.map(|w| (crate::i18n::trf("配置提示：{}", &[&w]), f64::INFINITY));

        let sink_wallpaper_watch = sink.clone();
        let mut app = Self {
            ctx,
            cfg,
            saver: ConfigSaver::new(util::config_path()),
            dark,
            pal,
            sink,
            rx,
            icon_tx,
            textures: TextureCache::new(),
            tex_icon_size,
            icon_resize_at: None,
            icon_prune_at: None,
            icon_slider_held: false,
            overlay_visible,
            nav_armed_prev: false,
            pending_toggle_preview: false,
            pending_open_selected: false,
            last_foreground: 0,
            last_claim_try: 0.0,
            explorer_preview_seq: 0,
            pending_item_press: None,
            overlay,
            scale,
            monitors,
            boxes,
            desktop_user: Vec::new(),
            desktop_items: Vec::new(),
            desktop_public: Vec::new(),
            recycle_full,
            desktop_user_paths: std::collections::HashSet::new(),
            desktop_public_paths: std::collections::HashSet::new(),
            desktop_user_ready: false,
            desktop_public_ready: false,
            native_layout_applied: false,
            session: session_rec,
            last_session_refresh: std::time::Instant::now(),
            clip_box_records: Vec::new(),
            clock_drag: None,
            countdown_drag: None,
            pet: pet::PetRuntime::default(),
            zoom_wheel: zoom::WheelZoom::default(),
            shot: crate::screenshot::ShotState::default(),
            todo_draft: String::new(),
            todo_edit: None,
            name_edit: None,
            box_name_edit: None,
            desktop_fallback_menu: None,
            fallback_menu: None,
            name_edit_zone: None,
            name_edit_font: 12.0,
            perf_start: std::env::var("DESKNEAT_PERF")
                .is_ok()
                .then(std::time::Instant::now),
            perf_first_thumb: None,
            text_input_active: false,
            drag: DragKind::None,
            folder_drop: None,
            ole_export_active: false,
            export_guard_until: 0.0,
            pending_boxes_refresh: false,
            modal: Modal::None,
            modal_anchor: None,
            settings_open: false,
            settings_needs_focus: false,
            launcher_open: false,
            launcher_rect: desktop::cursor_work_area(),
            launcher_prev_fg: WindowRef::default(),
            launcher_entries: Vec::new(),
            launcher_scanned_at: None,
            launcher_scanning: launcher_warmup_started,
            launcher_watch,
            launcher_rescan_pending: None,
            launcher_dedupe_active: launcher_dedupe,
            launcher_entries_only_active,
            launcher_hidden_active,
            launcher_query: String::new(),
            launcher_soft: SoftwareFilter::All,
            launcher_sel: 0,
            launcher_page: 0,
            launcher_grid_h: 0.0,
            launcher_wheel_accum: 0.0,
            launcher_search: std::collections::HashMap::new(),
            launcher_last_query: String::new(),
            launcher_cache: None,
            launcher_entries_rev: 0,
            launcher_usage_rev: 0,
            launcher_need_focus: false,
            launcher_focus_text: false,
            launcher_bg: None,
            wallpaper: None,
            wallpaper_loading: false,
            wallpaper_reload_pending: false,
            wallpaper_fp: None,
            box_tones: Vec::new(),
            wallpaper_monitors: Vec::new(),
            tone_sig: None,
            high_contrast: desktop::high_contrast_border().is_some(),
            wallpaper_watch: crate::platform::wallpaper_watch::spawn(sink_wallpaper_watch),
            launcher_anim_start: None,
            launcher_page_changed_at: None,
            launcher_perf_frame_logged: false,
            launcher_perf_painted: std::collections::HashSet::new(),
            launcher_perf: None,
            launcher_scan_started_at: launcher_warmup_started.then(std::time::Instant::now),
            snap_guides: Vec::new(),
            store,
            clip: service,
            clip_cfg: clip,
            clip_paused: paused,
            layer: desktop::DesktopLayer::new(),
            undo: UndoStack::new(UNDO_CAPACITY),
            pending_moves: 0,
            toast,
            _single: single,
            desktop_watcher,
            shutting_down: false,
            zorder_pending: true,
            region_retry: 8,
            region_dirty: true,
            monitor_rects: desktop::monitors(),
            native_arrange_at: 0.0,
            frame_marks: None,
            frame_cost: None,
            frame_split: None,
            label_cache: LabelCache::default(),
            text_sel: TextSelection::default(),
            sel_item: None,
            preview: None,
            preview_tx,
            marquee: None,
            desk_marquee: None,
            desk_selected: HashSet::new(),
            desk_anchor: None,
            desk_multi_logged: false,
            group_menu: None,
            focus_box: None,
            probe,
            probe_paths_sig: String::new(),
            pp_synced: false,
            desktop_ready,
            desktop_probe_at: 0.0,
            monitor_stability,
            monitor_probe_at: 0.0,
            startup_layout_pending: false,
            started_at: std::time::Instant::now(),
            first_frame_logged: false,
        };
        if box_move.moved > 0 || repaired > 0 {
            app.persist();
        }
        if let Some(err) = &box_move.error {
            let msg = crate::i18n::trf("盒子成员迁移失败：{}", &[err]);
            app.toast = Some((msg, f64::INFINITY));
        }
        if let Some(msg) = crate::session::take_notice() {
            log::warn!("[session] {msg}");
            match app.toast.take() {
                Some((prev, at)) => app.toast = Some((format!("{prev}；{msg}"), at)),
                None => app.toast = Some((msg, f64::INFINITY)),
            }
        }
        if last_monitors.is_empty() || layout_matches_last {
            app.clamp_boxes_to_work_area();
        } else {
            log::info!(
                "显示器配置与上次记录不一致（上次 {} 屏 / 当前 {} 屏），先按上次布局渲染，稳定后再校正",
                last_monitors.len(),
                current_sig.len()
            );
        }
        app.refresh_all_boxes();
        // 桌面时钟：旧配置/首次启用时放到主屏右上角，并把越界位置夹回工作区。
        app.ensure_clock_placement();
        // 壁纸快照在后台解码：既供启动台做磨砂底图，也供盒子文字深浅判定。
        app.request_wallpaper();
        let invalid: usize = app.boxes.iter().map(|b| b.invalid.len()).sum();
        if invalid > 0 {
            let msg = crate::i18n::trf(
                "{} 个盒子引用已失效（源文件可能已被移动或删除）",
                &[&invalid],
            );
            log::warn!("{msg}");
            match app.toast.take() {
                Some((prev, at)) => app.toast = Some((format!("{prev}；{msg}"), at)),
                None => app.toast = Some((msg, f64::INFINITY)),
            }
        }
        app.apply_desktop_layer();
        // 首帧前 winit 可能还没应用无边框样式；启动后按事件补一次层级/样式校正。
        if app.overlay_visible {
            crate::platform::message_window::request_layer_fix();
        }
        if created_group_boxes {
            app.persist();
            log::info!("已创建默认分类盒子（文件盒子 / 目录盒子）");
        }
        if usage_cleaned {
            log::info!(
                "启动台使用记录清理（加载）：{} → {} 项",
                usage_before,
                app.cfg.launcher_usage.len()
            );
            app.persist();
        }
        if app.box_index_by_kind(BoxKind::Clipboard).is_some() {
            app.query_clip_box();
        }
        if !app.overlay_visible {
            // 配置为不显示时不能留下可见窗口：区域裁空即可，同时保留事件处理能力。
            desktop::set_empty_region();
            app.region_retry = 0;
            app.zorder_pending = false;
        }
        log::info!(
            "[启动] DeskApp::new 完成 {} ms（进程启动至今 {} ms）",
            t_new.elapsed().as_millis(),
            crate::startup::since_start_ms()
        );
        app
    }

    fn persist(&self) {
        crate::reminder::scheduler::sync_from_config(&self.cfg);
        if !self.saver.request(&self.cfg) {
            log::warn!("配置保存通道已关闭，本次修改可能未落盘");
        }
    }

    /// 打开「到期提醒」编辑弹窗，预填当前值；无到期时间时预填 1 小时后。
    fn open_due_editor(&mut self, idx: usize, todo_id: &str) {
        let now = crate::reminder::scheduler::now_secs();
        let zone = crate::reminder::time::SystemZone;
        let Some(t) = self
            .cfg
            .boxes
            .get(idx)
            .and_then(|b| b.todos.iter().find(|t| t.id == todo_id))
        else {
            return;
        };
        let local = t
            .due_at
            .map(|ts| zone.utc_to_local(ts))
            .unwrap_or_else(|| zone.utc_to_local(now + 3_600));
        let (year, month, day) = crate::reminder::time::civil_from_days(local.day);
        let date = format!("{year:04}-{month:02}-{day:02}");
        let quick = if t.all_day {
            date.clone()
        } else {
            format!("{date} {:02}:{:02}", local.minute / 60, local.minute % 60)
        };
        self.modal = Modal::TodoDue(Box::new(DueEdit {
            box_idx: idx,
            todo_id: todo_id.to_string(),
            quick,
            quick_error: None,
            quick_dirty: false,
            focus: true,
            date,
            time: format!("{:02}:{:02}", local.minute / 60, local.minute % 60),
            all_day: t.all_day,
            repeat: t.repeat,
            interval_min: t.interval_min.max(crate::config::MIN_INTERVAL_MIN),
            error: None,
        }));
        // 叠加层默认 `WS_EX_NOACTIVATE`，不临时放开就收不到键入（含 IME 与粘贴）。
        self.begin_text_input();
    }

    /// 写回到期设置（`local` 已由弹窗校验）。
    fn apply_due_edit(&mut self, edit: &DueEdit, local: crate::reminder::time::LocalTime) {
        let zone = crate::reminder::time::SystemZone;
        let lead_min = crate::reminder::scheduler::settings().lead_min;
        let Some(t) = self
            .cfg
            .boxes
            .get_mut(edit.box_idx)
            .and_then(|b| b.todos.iter_mut().find(|t| t.id == edit.todo_id))
        else {
            return;
        };
        crate::reminder::set_due_local(t, local, &zone);
        t.all_day = edit.all_day;
        t.repeat = edit.repeat;
        t.interval_min = edit.interval_min;
        t.lead_min = lead_min;
        // 改期后重新开始：清掉上一轮的提醒/延后状态。
        t.last_fired = None;
        t.snooze_until = None;
        self.toast_msg(crate::i18n::tr("已设置到期时间"));
        self.persist();
    }

    fn clear_due(&mut self, idx: usize, todo_id: &str) {
        let Some(t) = self
            .cfg
            .boxes
            .get_mut(idx)
            .and_then(|b| b.todos.iter_mut().find(|t| t.id == todo_id))
        else {
            return;
        };
        t.due_at = None;
        t.local_date = None;
        t.all_day = false;
        t.repeat = RepeatRule::Once;
        t.snooze_until = None;
        t.last_fired = None;
        self.toast_msg(crate::i18n::tr("已清除到期时间"));
        self.persist();
    }

    /// 稍后提醒：只推迟触发，不改到期点与周期相位。
    fn snooze_todo(&mut self, idx: usize, todo_id: &str) {
        let minutes = crate::reminder::scheduler::settings().snooze_min.max(1) as i64;
        let now = crate::reminder::scheduler::now_secs();
        let Some(t) = self
            .cfg
            .boxes
            .get_mut(idx)
            .and_then(|b| b.todos.iter_mut().find(|t| t.id == todo_id))
        else {
            return;
        };
        t.snooze_until = Some(now + minutes * 60);
        // 清掉本次的已提醒标记，窗口结束后才会真的再响一次；`due_at` 与周期相位不变。
        t.last_fired = None;
        self.toast_msg(crate::i18n::trf("{} 分钟内不再提醒", &[&minutes]));
        self.persist();
    }

    /// 打开某个待办盒并恢复叠加层：托盘气泡点击与宠物气泡「查看待办」共用。
    fn activate_todo_box(&mut self, box_id: &str) {
        if let Some(idx) = self.cfg.boxes.iter().position(|b| b.id == box_id) {
            self.cfg.boxes[idx].closed = false;
            if !self.overlay_visible {
                self.set_overlay_visible(true);
            }
            self.zorder_pending = true;
            self.persist();
            self.ctx.request_repaint();
            log::info!("到期提醒：打开盒子「{}」", self.cfg.boxes[idx].name);
        }
    }

    /// 处理调度器的到期扫描结果：推进周期，再交给宠物（或托盘兜底）展示。
    fn on_reminders_due(&mut self, items: Vec<crate::reminder::scheduler::DueItem>) {
        if items.is_empty() {
            return;
        }
        let now = crate::reminder::scheduler::now_secs();
        let zone = crate::reminder::time::SystemZone;
        // (盒子 id, 待办 id, 展示文本)
        let mut fired: Vec<(String, String, String)> = Vec::new();
        for item in &items {
            let Some(b) = self.cfg.boxes.iter_mut().find(|b| b.id == item.box_id) else {
                continue;
            };
            let Some(t) = b.todos.iter_mut().find(|t| t.id == item.todo_id) else {
                continue;
            };
            if t.done {
                continue;
            }
            crate::reminder::mark_fired(t, item.due_at, now, &zone);
            fired.push((
                item.box_id.clone(),
                item.todo_id.clone(),
                format!("{} · {}", item.box_name, item.text),
            ));
        }
        if fired.is_empty() {
            return;
        }
        let title = if fired.len() == 1 {
            crate::i18n::tr("待办到期").to_string()
        } else {
            crate::i18n::trf("{} 项待办到期", &[&fired.len()])
        };
        // 多条同时到期只弹一个气泡：最多列 3 条，其余合并成总数。
        let lines: Vec<&str> = fired
            .iter()
            .take(3)
            .map(|(_, _, text)| text.as_str())
            .collect();
        let body = if fired.len() > 3 {
            crate::i18n::trf("{}\n…等 {} 项", &[&lines.join("\n"), &fired.len()])
        } else {
            lines.join("\n")
        };
        let box_id = fired[0].0.clone();
        let mode = crate::reminder::scheduler::settings().balloon;
        let pet_on = self.cfg.pet.enabled && self.pet.available() && self.pet.window_exists();
        if mode == crate::config::BalloonMode::Off {
            log::debug!("到期提醒方式为不弹气泡，保留盒内到期标识：{body}");
        } else if pet_on {
            // 宠物开启且可用时完全由宠物承接（用户拍板点 1）；托盘只做异常兜底。
            let instant = std::time::Instant::now();
            if !self.cfg.pet.notify_due {
                log::debug!("宠物到期提醒已关闭，保留盒内到期标识：{body}");
            } else {
                // 锁屏/安静/抑制期间由宠物内部计入未读积压，恢复后补一次汇总。
                if self.pet.blocked(instant) {
                    log::info!("宠物当前不展示气泡，{} 项计入未读积压", fired.len());
                }
                self.pet.push_due_items(&fired, instant);
            }
            // 「总是」是调试档：宠物与托盘都发。
            if mode == crate::config::BalloonMode::Always {
                let _ = crate::platform::message_window::notify_due(&title, &body, &box_id);
            }
        } else if !crate::platform::message_window::notify_due(&title, &body, &box_id) {
            log::warn!("到期气泡不可用，保留盒内到期提示：{body}");
        }
        self.persist();
        self.ctx.request_repaint();
    }

    /// 重新枚举显示器（按左上到右下排序，保证图标填充顺序稳定）。
    /// 返回是否有变化；变化时逐屏打印 DPI 证据。
    fn refresh_monitors(&mut self) -> bool {
        let mut found = desktop::monitor_infos();
        display::sort_monitors(&mut found);
        if found == self.monitors {
            return false;
        }
        self.monitors = found;
        // 壁纸 UV 映射需要物理显示器矩形；显示器变化时同步刷新。
        self.monitor_rects = desktop::monitors();
        self.log_monitors();
        true
    }

    /// 逐屏打印工作区与有效 DPI（启动时与显示器变化后各一次，作为混合 DPI 证据）。
    fn log_monitors(&self) {
        for (i, m) in self.monitors.iter().enumerate() {
            log::info!(
                "显示器 #{i}: 工作区 {},{} {}x{}，有效 DPI 缩放 {:.2}{}",
                m.work.x,
                m.work.y,
                m.work.w,
                m.work.h,
                m.scale,
                if m.primary { "（主屏）" } else { "" }
            );
        }
    }

    /// 物理点所在显示器的 DPI 缩放。
    fn monitor_scale_at(&self, x: f32, y: f32) -> f32 {
        desktop::scale_at(&self.monitors, x, y)
    }

    /// 物理点所在显示器的工作区（物理像素）；找不到时退回叠加层范围。
    fn monitor_work_at(&self, x: f32, y: f32) -> (f32, f32, f32, f32) {
        self.monitors
            .iter()
            .find(|m| {
                (x >= m.work.x as f32)
                    && (x <= (m.work.x + m.work.w) as f32)
                    && (y >= m.work.y as f32)
                    && (y <= (m.work.y + m.work.h) as f32)
            })
            .map(|m| {
                (
                    m.work.x as f32,
                    m.work.y as f32,
                    m.work.w as f32,
                    m.work.h as f32,
                )
            })
            .unwrap_or((
                self.overlay.x as f32,
                self.overlay.y as f32,
                self.overlay.w as f32,
                self.overlay.h as f32,
            ))
    }

    /// 主屏缩放：配置中的图标/间距以主屏物理像素为基准，换算成 DIP 后跨屏一致。
    fn primary_scale(&self) -> f32 {
        desktop::primary_scale(&self.monitors).max(1.0)
    }

    /// 某块屏的 UI 缩放系数 = 该屏 DPI / 窗口 pixels_per_point。
    ///
    /// 150% 主屏且窗口 pp=1.5 时 k=1，所有既有尺寸不变；
    /// 100% 副屏 k≈0.667，文字/控件在该屏上保持同样的逻辑大小。
    fn ui_k_at(&self, x: f32, y: f32) -> f32 {
        (self.monitor_scale_at(x, y) / self.scale.max(1.0)).max(0.1)
    }

    /// 图标在指定屏上的物理像素边长（配置值以主屏物理像素为准）。
    fn icon_px_for(&self, icon_size: u32, scale: f32) -> u32 {
        let dip = icon_size as f32 / self.primary_scale();
        // 上限放宽到 256：设置滑杆最大值在 150% 屏上会超过 96 物理像素，
        // 系统 Jumbo 图标正好是 256，超出后再放大已无意义。
        (dip * scale.max(1.0)).round().clamp(16.0, 256.0) as u32
    }

    fn icon_px_on(&self, scale: f32) -> u32 {
        self.icon_px_for(self.cfg.desktop.icon_size, scale)
    }

    /// 纹理请求用的物理尺寸：跟随已合并的 `tex_icon_size`，而不是滑杆当前值。
    fn tex_icon_px_on(&self, scale: f32) -> u32 {
        self.icon_px_for(self.tex_icon_size, scale)
    }

    /// 已应用（纹理实际使用）的各屏图标物理尺寸。
    fn tex_icon_sizes(&self) -> Vec<u32> {
        let mut sizes: Vec<u32> = self
            .monitors
            .iter()
            .map(|m| self.tex_icon_px_on(m.scale))
            .collect();
        sizes.sort_unstable();
        sizes.dedup();
        sizes
    }

    fn toast_msg(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), f64::INFINITY));
    }

    /// 开始行内编辑：让叠加层临时接收键盘（默认 `WS_EX_NOACTIVATE` 收不到按键）。
    fn begin_text_input(&mut self) {
        if self.text_input_active {
            return;
        }
        self.text_input_active = desktop::begin_text_input();
        if !self.text_input_active {
            self.toast_msg(crate::i18n::tr("当前窗口无法获得键盘焦点，编辑未开始"));
        }
        self.ctx.request_repaint();
    }

    /// 结束行内编辑：恢复叠加层「不抢焦点」并交还前台。
    fn end_text_input(&mut self) {
        if self.text_input_active {
            desktop::end_text_input();
            self.text_input_active = false;
        }
    }

    /// 当前是否有文本输入在编辑：行内编辑框（图标/盒子重命名、待办、搜索）
    /// 或任何获得键盘焦点的 TextEdit。用于区分「文本框复制/粘贴」与「名称选区复制」。
    fn text_editing(&self) -> bool {
        self.text_input_active || self.ctx.memory(|m| m.focused()).is_some()
    }

    /// 把叠加层窗口按当前工作区与缩放重新定位/定尺（显示器变化或 DPI 校正后调用）。
    fn reposition_overlay(&self) {
        let vs = self.overlay;
        let scale = self.scale.max(1.0);
        self.ctx
            .send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                vs.x as f32 / scale,
                vs.y as f32 / scale,
            )));
        self.ctx
            .send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                vs.w as f32 / scale,
                vs.h as f32 / scale,
            )));
    }

    /// 启动/显示器变化后把盒子夹回当前工作区包围盒内。
    ///
    /// 修复场景：上一次运行在双屏/更高分辨率下保存的坐标，本次单屏启动后会落在屏幕外，
    /// 盒子变成"看不见也点不到"。规则见 [`display::clamp_box_to_monitors`]：
    /// 仍有可抓取角落的盒子保持原位（允许用户故意跨屏），完全在屏外才整体移入最近屏。
    fn clamp_boxes_to_work_area(&mut self) {
        let scale = self.scale.max(1.0);
        let min_w = MIN_W * scale;
        let min_h = MIN_H * scale;
        let monitors = self.monitors.clone();
        let mut moved = 0usize;
        for b in self.cfg.boxes.iter_mut() {
            let before = (b.x, b.y, b.w, b.h);
            let (x, y, w, h) =
                display::clamp_box_to_monitors(b.x, b.y, b.w, b.h, &monitors, min_w, min_h);
            b.x = x;
            b.y = y;
            b.w = w;
            b.h = h;
            if (b.x, b.y, b.w, b.h) != before {
                moved += 1;
            }
        }
        // 时钟与盒子共用工作区夹取时机（启动、换屏、改分辨率、启动稳定后）。
        self.clamp_clock_to_work_area();
        if moved > 0 {
            let vs = self.overlay;
            log::info!(
                "已把 {moved} 个越界盒子夹回工作区：{},{} {}x{}（{} 屏）",
                vs.x,
                vs.y,
                vs.w,
                vs.h,
                self.monitors.len()
            );
            self.persist();
        }
    }

    /// 解析单个盒子的成员引用：源文件真实路径 → 元数据；失败项进入 `invalid`。
    fn refresh_box(&mut self, idx: usize) {
        let Some(cfg) = self.cfg.boxes.get(idx) else {
            return;
        };
        let kind = cfg.kind;
        let sort = cfg.sort;
        let recorded = cfg.manual_order.clone();
        let (mut items, invalid) = model::resolve_members(&cfg.members);
        // 先按盒子类型的默认规则排出基线；手动顺序只覆盖已登记项，新项保持基线位置。
        if kind == BoxKind::Files {
            model::sort_items_grouped(&mut items);
        } else if kind == BoxKind::Shortcuts {
            // 快捷方式盒按软件类型分组，组内自然排序。
            crate::software::sort_items(&mut items);
        } else {
            model::sort_items(&mut items, sort);
        }
        // 所有盒子统一重放手动顺序：已存在项按记录还原，新增项追加到末尾，
        // 已删除项不在解析结果中，自然被移出记录、后续项顺延无空洞。
        model::apply_manual_order(&mut items, &recorded);
        // 每次刷新都把当前完整顺序回写为记录，保证跨会话可重放；
        // 顺序未变化时不落盘，避免监听事件频繁写配置。
        let current = model::manual_order_of(&items);
        if current != recorded {
            if let Some(cfg) = self.cfg.boxes.get_mut(idx) {
                cfg.manual_order = current;
            }
            self.persist();
        }
        // 保留运行时状态（滚动、选区、键盘焦点、本帧布局缓存），只替换成员解析结果。
        let next_rev = self.boxes[idx].items_rev.wrapping_add(1);
        let mut rt = std::mem::replace(&mut self.boxes[idx], BoxRuntime::empty());
        rt.items = items;
        rt.items_rev = next_rev;
        rt.invalid = invalid;
        rt.scroll = rt.scroll.max(0.0);
        self.boxes[idx] = rt;
    }

    fn refresh_all_boxes(&mut self) {
        for idx in 0..self.boxes.len() {
            self.refresh_box(idx);
        }
        self.rebuild_desktop();
        self.sync_probe_paths();
    }

    /// 成员集合变化时下发给后台探测线程（去重，避免每帧重复发送）。
    fn sync_probe_paths(&mut self) {
        let mut paths: Vec<PathBuf> = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        for b in &self.cfg.boxes {
            for member in &b.members {
                let path = Path::new(member);
                let key = model::path_key(path);
                if !keys.contains(&key) {
                    keys.push(key);
                    paths.push(path.to_path_buf());
                }
            }
        }
        keys.sort();
        let sig = keys.join("\n");
        if sig != self.probe_paths_sig {
            self.probe_paths_sig = sig;
            log::info!("成员存在性监听更新：{} 项", paths.len());
            self.probe.set_paths(paths);
        }
    }

    /// 所有盒子成员路径的比较键集合（用于桌面排除）。
    fn member_keys(&self) -> std::collections::HashSet<String> {
        self.cfg
            .boxes
            .iter()
            .flat_map(|b| b.members.iter())
            .map(|m| model::path_key(Path::new(m)))
            .collect()
    }

    /// 把成员搬进盒子文件夹并登记（2-A：成员真实存放在 `Desktop\<盒子名>\`）。
    ///
    /// 一个文件只属于一个盒子：加入新盒子时从其它盒子移除。返回是否新增。
    fn add_member(&mut self, idx: usize, path: &Path) -> bool {
        let Some((bname, bid)) = self
            .cfg
            .boxes
            .get(idx)
            .map(|b| (b.name.clone(), b.id.clone()))
        else {
            return false;
        };
        let desktop = util::user_desktop_dir();
        let moved = match crate::boxstore::move_into_box(&bname, &bid, path, &desktop) {
            Ok(p) => p,
            Err(e) => {
                log::warn!("{e}");
                self.toast = Some((e, f64::INFINITY));
                return false;
            }
        };
        let old_key = model::path_key(path);
        let key = model::path_key(&moved);
        let raw = moved.to_string_lossy().to_string();
        let mut added = false;
        for (i, b) in self.cfg.boxes.iter_mut().enumerate() {
            if i == idx {
                if !b
                    .members
                    .iter()
                    .any(|m| model::path_key(Path::new(m)) == key)
                {
                    b.members.push(raw.clone());
                    added = true;
                }
            } else {
                b.members.retain(|m| {
                    let k = model::path_key(Path::new(m));
                    k != key && k != old_key
                });
                b.manual_order.retain(|k| *k != key && *k != old_key);
            }
        }
        if added {
            self.refresh_all_boxes();
        }
        added
    }

    /// 把成员搬回桌面根目录并删除引用。返回是否有改动。
    fn remove_member(&mut self, idx: usize, path: &Path) -> bool {
        let Some((bname, bid)) = self
            .cfg
            .boxes
            .get(idx)
            .map(|b| (b.name.clone(), b.id.clone()))
        else {
            return false;
        };
        let desktop = util::user_desktop_dir();
        if let Err(e) = crate::boxstore::move_out_of_box(&bname, &bid, path, &desktop) {
            log::warn!("{e}");
            self.toast = Some((e, f64::INFINITY));
            return false;
        }
        let key = model::path_key(path);
        let Some(b) = self.cfg.boxes.get_mut(idx) else {
            return false;
        };
        let before = b.members.len();
        b.members.retain(|m| model::path_key(Path::new(m)) != key);
        b.manual_order.retain(|k| *k != key);
        if b.members.len() != before {
            self.refresh_all_boxes();
            true
        } else {
            false
        }
    }

    fn apply_theme(&mut self) {
        self.dark = theme::is_dark(self.cfg.theme);
        self.pal = theme::palette(self.dark);
        theme::apply(&self.ctx, self.dark);
        // 高对比度模式下文字必须用系统色：清掉按壁纸得到的判定，回到主题调色板。
        self.high_contrast = crate::ui::tokens::refresh_high_contrast().is_some();
        if self.high_contrast {
            self.box_tones.clear();
        }
        self.tone_sig = None;
    }

    /// 请求后台生成壁纸快照（解码 + 缩小 + 预模糊）。同一时刻只跑一个任务。
    fn request_wallpaper(&mut self) {
        if self.wallpaper_loading {
            self.wallpaper_reload_pending = true;
            return;
        }
        self.wallpaper_loading = true;
        let sink = self.sink.clone();
        let spawned = std::thread::Builder::new()
            .name("wallpaper-sample".into())
            .spawn(move || {
                if let Some(snapshot) = crate::platform::wallpaper::snapshot(480) {
                    sink.emit(BgEvent::WallpaperSample(snapshot));
                } else {
                    sink.emit(BgEvent::WallpaperUnavailable {
                        fingerprint: crate::platform::wallpaper::fingerprint(),
                    });
                }
            });
        if spawned.is_err() {
            self.wallpaper_loading = false;
            log::warn!("壁纸快照线程启动失败，盒子文字回退主题色");
        }
    }

    fn on_wallpaper_sample(&mut self, snapshot: crate::platform::wallpaper::Snapshot) {
        self.wallpaper_loading = false;
        // 启动台纹理与盒子判定共用同一份快照，不重复解码。
        if let Some(image) = crate::platform::icons::rgba_to_color_image(
            snapshot.width,
            snapshot.height,
            &snapshot.rgba,
        ) {
            self.launcher_bg = Some(self.ctx.load_texture(
                "launcher-wallpaper-blurred",
                image,
                egui::TextureOptions::LINEAR,
            ));
        }
        log::info!(
            "壁纸快照就绪：{}×{}，摆放方式 {:?}，原图 {}×{}",
            snapshot.width,
            snapshot.height,
            snapshot.style,
            snapshot.source_width,
            snapshot.source_height
        );
        self.wallpaper_fp = Some(snapshot.fingerprint.clone());
        self.wallpaper = Some(snapshot);
        self.tone_sig = None;
        if self.wallpaper_reload_pending {
            self.wallpaper_reload_pending = false;
            self.request_wallpaper();
        }
        self.ctx.request_repaint();
    }

    /// `WM_SETTINGCHANGE` / 轮询都汇到这里：指纹相同就不重采，避免无谓解码。
    fn on_wallpaper_changed(&mut self) {
        let fp = crate::platform::wallpaper::fingerprint();
        if self.wallpaper_fp.as_deref() == Some(fp.as_str()) {
            return;
        }
        log::info!("壁纸变更：重新采样盒子文字颜色");
        self.request_wallpaper();
    }

    /// 盒子几何 + 底色的签名：拖动/缩放/改透明度才会改变判定的输入。
    fn tone_geometry_sig(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for b in &self.cfg.boxes {
            b.x.to_bits().hash(&mut hasher);
            b.y.to_bits().hash(&mut hasher);
            b.w.to_bits().hash(&mut hasher);
            b.h.to_bits().hash(&mut hasher);
            b.color.hash(&mut hasher);
            b.alpha.hash(&mut hasher);
            b.closed.hash(&mut hasher);
        }
        hasher.finish()
    }

    /// 按每个盒子自己的矩形重新采样壁纸，判定文字深浅（带滞回）。
    ///
    /// 只在壁纸快照或盒子几何变化时重算；高对比度模式下全部回退主题色。
    fn refresh_box_tones(&mut self) {
        if self.high_contrast {
            self.box_tones.clear();
            self.tone_sig = None;
            return;
        }
        let sig = self.tone_geometry_sig();
        if self.tone_sig == Some(sig) && self.box_tones.len() == self.cfg.boxes.len() {
            return;
        }
        // 盒子标题文字与盒子共用同一批显示器矩形：这里更新一次，采样时不再枚举显示器。
        self.wallpaper_monitors = desktop::monitors();
        let Some(snapshot) = self.wallpaper.as_ref() else {
            self.box_tones.clear();
            self.tone_sig = Some(sig);
            return;
        };
        let monitors = &self.wallpaper_monitors;
        let mut tones = Vec::with_capacity(self.cfg.boxes.len());
        for (idx, b) in self.cfg.boxes.iter().enumerate() {
            if b.closed {
                // 关闭的盒子不绘制：保留上次判定，重开时直接可用。
                tones.push(self.box_tones.get(idx).copied().flatten());
                continue;
            }
            let prev = self.box_tones.get(idx).copied().flatten();
            let rect = crate::platform::PxRect {
                x: b.x.round() as i32,
                y: b.y.round() as i32,
                w: b.w.round().max(1.0) as i32,
                h: b.h.round().max(1.0) as i32,
            };
            let measured =
                box_text::measure(snapshot, rect, monitors, b.color, b.alpha, prev).map(|m| {
                    log::debug!(
                        "盒子「{}」壁纸采样：rgb=({:.2},{:.2},{:.2}) 亮度={:.3} 离散={:.3} → {:?}",
                        b.name,
                        m.sample.rgb[0],
                        m.sample.rgb[1],
                        m.sample.rgb[2],
                        m.sample.luma,
                        m.sample.spread,
                        m.tone
                    );
                    m.tone
                });
            if measured != prev {
                log::info!(
                    "盒子「{}」文字色调：{}（壁纸区域不可用={}）",
                    b.name,
                    match measured {
                        Some(box_text::TextTone::Light) => "浅色",
                        Some(box_text::TextTone::Dark) => "深色",
                        None => "跟随主题",
                    },
                    measured.is_none()
                );
            }
            tones.push(measured);
        }
        self.box_tones = tones;
        self.tone_sig = Some(sig);
    }

    /// 盒子内使用的调色板：有判定结果时整套切换深浅令牌，否则用当前主题色。
    fn box_palette(&self, idx: usize) -> theme::Palette {
        match self.box_tones.get(idx).copied().flatten() {
            Some(tone) => box_text::palette(&self.pal, tone),
            None => self.pal,
        }
    }

    fn apply_desktop_layer(&mut self) {
        // 桌面未就绪时绝不隐藏系统图标层：登录早期 Progman/DefView 可能还没建好，
        // 提前接管会让桌面短暂空白或把布局洗掉；等就绪后由启动门控再次调用。
        if !self.desktop_ready {
            log::info!("桌面未就绪：暂不接管系统图标层（保留现有桌面）");
            desktop::set_takeover_enabled(false);
            return;
        }
        let want = self.cfg.desktop.hide_system_icons && self.overlay_visible;
        desktop::set_takeover_enabled(want);
        if want {
            // 图标改由整理层绘制；原生图标层隐藏，位置保持不动，
            // 退出还原时天然与启动前一致（两套坐标分离）。
            if self.layer.hide() {
                desktop::write_session_flag(true);
            } else {
                desktop::write_session_flag(false);
            }
        } else {
            self.layer.restore();
            desktop::write_session_flag(false);
        }
        desktop::refresh_desktop();
    }

    /// 计算叠加层当前需要“存在”的物理矩形：盒子、时钟、倒计时、拖动残影与菜单。
    ///
    /// 子窗口没有逐像素透明，区域外的桌面必须完全交给原生图标层，因此这里
    /// 只保留真正需要 egui 绘制的矩形；图标区域一律不进入区域。
    fn overlay_region_rects(&self) -> Vec<crate::platform::PxRect> {
        let s = self.scale.max(1.0);
        let margin = (26.0 * s).round() as i32;
        let mut rects = Vec::new();
        if self.launcher_open {
            // 启动台铺满整块工作区，必须把它的矩形并入区域，否则会被裁掉。
            rects.push(self.launcher_rect);
            return rects;
        }
        if self.cfg.desktop.hide_system_icons && self.overlay_visible {
            // 桌面图标由整理层绘制：图标拖动、框选、双击、右键都要落到叠加层，
            // 因此整块工作区必须并入区域（这也是所有浮层天然不会被裁掉的前提）。
            rects.push(self.overlay);
            return rects;
        }
        for b in self.cfg.boxes.iter().filter(|b| !b.closed) {
            let h = if b.collapsed { HEADER_H * s } else { b.h };
            rects.push(crate::platform::PxRect {
                x: b.x.round() as i32 - margin,
                y: b.y.round() as i32 - margin,
                w: b.w.round() as i32 + margin * 2,
                h: h.round() as i32 + margin * 2,
            });
        }
        if let Some(r) = self.clock_region_rect() {
            rects.push(self.logical_rect_to_px(r, margin));
        }
        for r in self.countdown_region_rects() {
            rects.push(self.logical_rect_to_px(r, margin));
        }
        // 空格预览面板通常浮在盒子外侧（空间不足时会翻到选中项左边），必须并入
        // 窗口区域；否则区域裁剪会把面板切成一条，正是“预览显示不全”的根因。
        if let Some(pv) = self.preview.as_ref() {
            if pv.external.is_none() {
                if let Some(r) = pv.rect {
                    rects.push(self.logical_rect_to_px(r, margin));
                }
            }
        }
        // 统一浮层汇总：所有非背景图层（右键菜单、下拉、tooltip、确认弹窗、
        // 子菜单、拖动提示等）的当前矩形全部并入窗口区域，避免逐个菜单硬编码。
        // 背景层就是整块叠加层本身，必须排除，否则区域会退化成全屏。
        let floating: Vec<egui::Rect> = self.ctx.memory(|m| {
            m.areas()
                .visible_layer_ids()
                .into_iter()
                .filter(|layer| layer.order != egui::Order::Background)
                .filter_map(|layer| m.area_rect(layer.id))
                .collect()
        });
        // 统一换算成物理像素后再剔除整屏矩形：egui 的 area 与窗口坐标可能不是
        // 同一单位，直接比较点数会把根视图误判成小菜单，区域退化为全屏。
        let full_w = self.overlay.w as f32 * 0.9;
        let full_h = self.overlay.h as f32 * 0.9;
        for r in floating {
            let px = self.logical_rect_to_px(r, 0);
            if (px.w as f32) < full_w || (px.h as f32) < full_h {
                rects.push(crate::platform::PxRect {
                    x: px.x - margin,
                    y: px.y - margin,
                    w: px.w + margin * 2,
                    h: px.h + margin * 2,
                });
            }
        }
        // 拖动残影/右键菜单可能落到盒子外，临时把指针附近并入区域，否则会被裁掉。
        let transient = matches!(self.drag, DragKind::Item { .. } | DragKind::Items { .. })
            || self.group_menu.is_some()
            || self.fallback_menu.is_some()
            || self.desktop_fallback_menu.is_some();
        if transient {
            if let Some(p) = self.ctx.input(|i| i.pointer.hover_pos()) {
                let half = (260.0 * s).round() as i32;
                let x = (self.overlay.x as f32 + p.x * s).round() as i32;
                let y = (self.overlay.y as f32 + p.y * s).round() as i32;
                rects.push(crate::platform::PxRect {
                    x: x - half,
                    y: y - half,
                    w: half * 2,
                    h: half * 2,
                });
            }
        }
        rects
    }

    fn logical_rect_to_px(&self, r: egui::Rect, margin: i32) -> crate::platform::PxRect {
        let s = self.scale.max(1.0);
        crate::platform::PxRect {
            x: (self.overlay.x as f32 + r.min.x * s).round() as i32 - margin,
            y: (self.overlay.y as f32 + r.min.y * s).round() as i32 - margin,
            w: (r.width() * s).round() as i32 + margin * 2,
            h: (r.height() * s).round() as i32 + margin * 2,
        }
    }

    fn apply_overlay_regions(&self) {
        let rects = self.overlay_region_rects();
        desktop::set_overlay_regions(&rects, (self.overlay.x, self.overlay.y));
    }

    /// 把落在盒子底下的原生桌面图标挪到空闲格位。
    ///
    /// 图标位置由 Explorer 持久化；盒子移动/缩放/展开后必须重新对账，否则图标会
    /// 被盒子层盖住且无法点击。使用 `LVM_SETITEMPOSITION` 写入，不依赖自绘布局。
    fn arrange_native_icons_avoiding_boxes(&mut self) {
        let Some(lv) = desktop::desktop_icon_listview() else {
            return;
        };
        let rects = crate::platform::native_desktop::item_rects(lv);
        if rects.is_empty() {
            return;
        }
        let s = self.scale.max(1.0);
        let boxes: Vec<(f32, f32, f32, f32)> = self
            .cfg
            .boxes
            .iter()
            .filter(|b| !b.closed)
            .map(|b| {
                let h = if b.collapsed { HEADER_H * s } else { b.h };
                (b.x, b.y, b.w, h)
            })
            .collect();
        let overlaps_box = |r: &crate::platform::PxRect| {
            boxes.iter().any(|b| {
                (r.x as f32) < b.0 + b.2
                    && (r.x + r.w) as f32 > b.0
                    && (r.y as f32) < b.1 + b.3
                    && (r.y + r.h) as f32 > b.1
            })
        };
        let rect_overlap = |a: &crate::platform::PxRect, b: &crate::platform::PxRect| {
            a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y
        };
        let cells = self.desktop_cell_layout();
        let mut free: Vec<crate::platform::PxRect> = cells
            .iter()
            .filter_map(|c| {
                let r = desktop_cell_rect(c);
                let px = (self.overlay.x as f32 + r.min.x * s).round() as i32;
                let py = (self.overlay.y as f32 + r.min.y * s).round() as i32;
                let cell = crate::platform::PxRect {
                    x: px,
                    y: py,
                    w: (r.width() * s).round() as i32,
                    h: (r.height() * s).round() as i32,
                };
                (!overlaps_box(&cell)).then_some(cell)
            })
            .collect();
        let mut occupied: Vec<crate::platform::PxRect> = Vec::new();
        let mut moves: Vec<(usize, i32, i32)> = Vec::new();
        for (i, rect) in rects.iter().enumerate() {
            let Some(rect) = rect else { continue };
            if overlaps_box(rect) {
                let Some(pos) = free
                    .iter()
                    .position(|c| !occupied.iter().any(|o| rect_overlap(o, c)))
                else {
                    continue;
                };
                let cell = free.remove(pos);
                let tx = cell.x - self.overlay.x + (cell.w - rect.w).max(0) / 2;
                let ty = cell.y - self.overlay.y + (16.0 * s).round() as i32;
                moves.push((i, tx.max(0), ty.max(0)));
                occupied.push(cell);
            } else {
                occupied.push(*rect);
            }
        }
        for (i, x, y) in &moves {
            crate::platform::native_desktop::set_item_position(lv, *i, *x, *y);
        }
        if !moves.is_empty() {
            log::info!(
                "[native] 已将 {} 个落在盒子区域的原生图标移到空闲格位",
                moves.len()
            );
            self.ctx.request_repaint();
        }
    }

    fn set_overlay_visible(&mut self, visible: bool) {
        self.overlay_visible = visible;
        self.cfg.general.show_overlay = visible;
        key_hook::set_overlay_visible(visible);
        message_window::set_overlay_visible(visible);
        if visible {
            // 隐藏期间区域被裁空；重新显示后按当前盒子/控件重算区域。
            self.region_dirty = true;
        } else {
            // 隐藏整理层时预览没有可见载体（独立预览还会悬在最上层），一并关闭。
            if self.preview.is_some() {
                self.close_preview("整理层隐藏");
            }
            // 不真正隐藏窗口：窗口隐藏后 winit 不再派发重绘，托盘"显示/退出"会失效。
            // 裁成空区域即可达到"看不见、不挡鼠标"，同时保留事件循环。
            desktop::set_empty_region();
            self.region_retry = 0;
            self.zorder_pending = false;
        }
        self.apply_desktop_layer();
        // 叠加层隐藏/恢复会改变空格接管条件，立即同步，避免失效期间仍吞空格。
        self.sync_preview_hook();
        log::info!(
            "叠加层{}（原生图标层始终可见）",
            if visible { "已显示" } else { "已隐藏" }
        );
        self.persist();
    }

    fn watch_specs(&self) -> Vec<WatchSpec> {
        let specs = vec![
            WatchSpec {
                dir: util::user_desktop_dir(),
                recursive: false,
            },
            WatchSpec {
                dir: util::public_desktop_dir(),
                recursive: false,
            },
        ];
        specs
    }

    fn rescan_all(&mut self) {
        watcher::initial_scan(self.sink.clone(), self.watch_specs());
    }

    fn rebuild_desktop(&mut self) {
        let mut items = self.desktop_user.clone();
        let mut seen: std::collections::HashSet<String> =
            items.iter().map(|i| i.name.to_lowercase()).collect();
        for item in &self.desktop_public {
            if seen.insert(item.name.to_lowercase()) {
                items.push(item.clone());
            }
        }
        // 已归属盒子的条目仍在桌面磁盘上，但网格不再重复显示。
        model::retain_non_members(&mut items, &self.member_keys());
        // 盒子目录只是数据载体：即使隐藏属性写入失败，也绝不作为桌面图标显示。
        items.retain(|it| !is_box_carrier(&it.path));
        // 「此电脑」「回收站」是程序合成的系统项：不写盘、不占成员，也不与真实桌面文件重名冲突。
        if !items
            .iter()
            .any(|i| i.name.eq_ignore_ascii_case("此电脑") || ItemMeta::is_computer_path(&i.path))
        {
            items.push(ItemMeta::computer());
        }
        if !items.iter().any(|i| {
            i.name.eq_ignore_ascii_case("回收站") || ItemMeta::is_recycle_bin_path(&i.path)
        }) {
            items.push(ItemMeta::recycle_bin(self.recycle_full));
        }
        model::sort_items(&mut items, self.cfg.desktop.sort);
        // 桌面 manual_order 已废弃：只作为一次性迁移输入（旧顺序 → 棋盘占位快照），
        // 之后位置唯一来源是 `desktop.slots`。
        //
        // 迁移必须等「桌面扫描完成 + 显示器几何就绪」：启动早期 desktop_items 只有
        // 「此电脑/回收站」两项，此时快照会只写入 2 个槽位并清掉旧顺序，随后其余
        // 图标只能按空格回填（曾经导致 84 项挤成 3 行、旧顺序彻底丢失）。
        let ready = self.board_layout_ready();
        let migrating =
            self.cfg.desktop.slots.is_empty() && !self.cfg.desktop.manual_order.is_empty() && ready;
        let legacy_order = if migrating {
            let order = std::mem::take(&mut self.cfg.desktop.manual_order);
            model::apply_manual_order(&mut items, &order);
            order
        } else {
            Vec::new()
        };
        // 系统项固定排最前（此电脑 → 回收站），紧凑排列与棋盘快照都会占住左上角前两格。
        model::system_first(&mut items);
        self.desktop_items = items;
        self.prune_desk_selection();
        if migrating {
            if self.snapshot_current_layout() {
                log::info!("桌面占位：已按旧手动顺序迁移为棋盘占位");
            } else {
                self.cfg.desktop.manual_order = legacy_order;
            }
            return;
        }
        if self.cfg.desktop.board_placement && ready {
            if self.cfg.desktop.slots.is_empty() {
                self.snapshot_current_layout();
            } else {
                self.sync_desktop_board();
            }
        }
    }
}

impl DeskApp {
    fn drain_events(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                BgEvent::ClipboardChanged => self.clip.notify(),
                BgEvent::Tray(cmd) => self.handle_tray(cmd),
                BgEvent::DisplayChanged => self.on_display_changed(),
                BgEvent::SystemResumed => {
                    let ctx = self.ctx.clone();
                    self.pet.recover_after_resume(&ctx);
                }
                BgEvent::Repaint => {
                    self.ctx.request_repaint();
                }
                BgEvent::SystemThemeChanged => {
                    // 只刷新主题，不重排窗口，避免设置变化时叠加层跳一下。
                    self.apply_theme();
                }
                BgEvent::DesktopDoubleClicked { x, y } => {
                    // 双击系统桌面：恢复整理层（仅在隐藏状态、且确实点在空白处时）。
                    // 图标命中测试放在 UI 线程，避免阻塞低级鼠标钩子导致钩子被系统移除。
                    if !self.overlay_visible && key_hook::desktop_blank_at(x, y) {
                        log::info!("双击桌面空白处：恢复整理层");
                        self.set_overlay_visible(true);
                        self.ctx.request_repaint();
                    }
                }
                BgEvent::CopySelection => self.copy_selected_name(),
                BgEvent::ShowClipboardBox => {
                    // 旧面板已移除：热键改为唤出/恢复剪贴板盒子。
                    self.show_clipboard_box();
                }
                BgEvent::Activate => {
                    // 第二次启动唤起：先确保叠加层可见（可能此前被隐藏），再唤出剪贴板盒。
                    if !self.overlay_visible {
                        self.set_overlay_visible(true);
                    }
                    self.show_clipboard_box();
                    self.zorder_pending = true;
                    self.ctx.request_repaint();
                }
                BgEvent::RecycleBinState(full) => {
                    if full != self.recycle_full {
                        self.recycle_full = full;
                        // 空/满切换会使用另一套纹理键；解除该路径此前的失败记录，
                        // 保证状态变化后一定能重新提取（而不是停留在占位图）。
                        self.textures.clear_failures_for_path(std::path::Path::new(
                            model::RECYCLE_BIN_CLSID_PATH,
                        ));
                        self.rebuild_desktop();
                        log::info!("回收站状态变化：{}", if full { "非空" } else { "空" });
                        self.ctx.request_repaint();
                    }
                }
                BgEvent::DirContents { dir, items } => self.on_dir_contents(dir, items),
                BgEvent::IconLoaded(resp) => {
                    if resp.key.starts_with("thumb:")
                        && self.perf_first_thumb.is_none()
                        && !resp.rgba.is_empty()
                    {
                        self.perf_first_thumb = Some(std::time::Instant::now());
                        if let Some(t0) = self.perf_start {
                            log::debug!(
                                "[perf] 首个缩略图就绪：启动后 {:.0} ms（{}）",
                                t0.elapsed().as_secs_f64() * 1000.0,
                                resp.key
                            );
                        }
                    }
                    // 逐图标三时刻诊断：记录响应到达（纹理请求）与提取完成时刻。
                    if let Some(perf) = self.launcher_perf.as_mut() {
                        if resp.key.starts_with("icon:") {
                            let now = crate::platform::icons::timeline_us();
                            perf.uploaded.insert(resp.key.clone(), now);
                            perf.done.insert(resp.key.clone(), resp.done_us);
                        }
                    }
                    let ctx = self.ctx.clone();
                    self.textures.insert_response(&ctx, &resp);
                }
                BgEvent::History { records } => {
                    self.clip_box_records = records;
                }
                BgEvent::HistoryChanged => {
                    if self.box_index_by_kind(BoxKind::Clipboard).is_some() {
                        self.query_clip_box();
                    }
                }
                BgEvent::LauncherScanned { scan, detected_us } => {
                    self.apply_launcher_scan(scan, detected_us)
                }
                BgEvent::LauncherChanged { detected_us } => {
                    log::info!("启动台监听：开始菜单变化，重扫（检测 t={detected_us}）");
                    if self.launcher_scanning {
                        // 上一轮扫描还在跑：记下待办，完成后立刻再扫一次，避免漏掉本次变更。
                        self.launcher_rescan_pending = Some(detected_us);
                    } else {
                        self.start_launcher_scan(Some(detected_us));
                    }
                }
                BgEvent::WallpaperSample(snapshot) => self.on_wallpaper_sample(snapshot),
                BgEvent::WallpaperUnavailable { fingerprint } => {
                    self.wallpaper_loading = false;
                    let solid = fingerprint.starts_with("solid|");
                    // 纯色桌面必须回退主题色；但换图瞬间可能读到写了一半的转码文件，
                    // 这种瞬时失败保留上一份快照与判定，避免文字颜色闪一下。
                    if solid || self.wallpaper.is_none() {
                        self.wallpaper = None;
                        self.box_tones.clear();
                        self.tone_sig = None;
                        log::warn!("壁纸不可用（纯色桌面/文件缺失/解码失败），盒子文字回退主题色");
                    } else {
                        log::warn!("壁纸重新采样失败：沿用上一份判定（等待下次采样）");
                    }
                    self.wallpaper_fp = Some(fingerprint);
                    if self.wallpaper_reload_pending {
                        self.wallpaper_reload_pending = false;
                        self.request_wallpaper();
                    }
                    self.ctx.request_repaint();
                }
                BgEvent::WallpaperChanged => self.on_wallpaper_changed(),
                BgEvent::RemindersDue(items) => self.on_reminders_due(items),
                BgEvent::ReminderActivated(box_id) => self.activate_todo_box(&box_id),
                BgEvent::FileMoved { record, error } => {
                    self.pending_moves = self.pending_moves.saturating_sub(1);
                    match (record, error) {
                        (Some(rec), _) => {
                            let name = rec
                                .to
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default();
                            // 物理移动成功后，盒子里的引用同步改到新位置。
                            self.retarget_members(&rec.from, &rec.to);
                            self.undo.push(rec);
                            self.toast_msg(crate::i18n::trf("已移动 {} · Ctrl+Z 可撤销", &[&name]));
                            // 批量移动结束：强制补扫一次，避免监听事件合并造成的中间态残留。
                            if self.pending_moves == 0 {
                                self.rescan_all();
                            }
                        }
                        (None, Some(err)) => {
                            log::error!("文件操作失败: {err}");
                            self.toast_msg(crate::i18n::trf("文件操作失败：{}", &[&err]));
                        }
                        (None, None) => self.toast_msg(crate::i18n::tr("已撤销上一步")),
                    }
                }
                BgEvent::Status(msg) => self.toast_msg(msg),
                BgEvent::ShellMenu(action) => self.handle_shell_menu(action),
                BgEvent::DesktopMenu(action) => self.handle_desktop_menu(action),
                BgEvent::DesktopMenuFallback { x, y, reason } => {
                    if crate::platform::shell_menu::menu_open() {
                        log::info!("菜单：原生菜单仍在显示，忽略迟到的桌面降级事件");
                    } else {
                        log::warn!("桌面原生菜单不可用（{reason}），显示内置菜单");
                        let pos = self.phys_to_logical(x, y);
                        log::info!(
                            "菜单[t={}] UI 绘制内置桌面菜单 物理@{x},{y} -> 逻辑@{:.1},{:.1}",
                            crate::platform::shell_menu::now_ms(),
                            pos.x,
                            pos.y
                        );
                        self.desktop_fallback_menu = Some(pos);
                    }
                }
                BgEvent::ShellMenuFallback(req) => {
                    if crate::platform::shell_menu::menu_open() {
                        log::info!("菜单：原生菜单仍在显示，忽略迟到的文件降级事件");
                    } else {
                        self.open_fallback_menu(req);
                    }
                }
                BgEvent::TogglePreview => {
                    // 不在 drain 阶段立即处理：同一帧里鼠标点选可能还没被 egui 输入处理，
                    // 立即判定会看到旧的 sel_item=None。延迟到 draw_overlay 之后再判定。
                    self.pending_toggle_preview = true;
                    self.ctx.request_repaint();
                }
                BgEvent::OpenSelected => {
                    // 与空格同样延迟到 draw_overlay 之后，确保读到本帧点击更新后的选中项。
                    self.pending_open_selected = true;
                    self.ctx.request_repaint();
                }
                BgEvent::ToggleExplorerPreview { hwnd, cursor } => {
                    self.toggle_explorer_preview(hwnd, cursor)
                }
                BgEvent::CloseExplorerPreview => {
                    if self.preview.as_ref().is_some_and(|p| p.external.is_some()) {
                        self.close_preview("空格");
                    }
                }
                BgEvent::ExplorerPreviewOpen {
                    path,
                    name,
                    modified,
                    hwnd,
                    seq,
                    cursor,
                    item_rect,
                } => self.open_explorer_preview(path, name, modified, hwnd, seq, cursor, item_rect),
                BgEvent::ClosePreview => self.close_preview("Esc"),
                BgEvent::CopyPreviewText => self.copy_preview_text(),
                BgEvent::PreviewReady(data) => {
                    if let Some(pv) = self.preview.as_mut() {
                        if pv.path == data.path {
                            log::info!(
                                "[preview] 数据就绪 {}（{} 字，{:.1} ms），从请求到显示 {:.1} ms",
                                data.path.display(),
                                data.text.as_ref().map(|t| t.chars().count()).unwrap_or(0),
                                data.elapsed_ms,
                                (self.ctx.input(|i| i.time) - pv.opened_at) * 1000.0
                            );
                            pv.data = Some(data);
                            self.ctx.request_repaint();
                        }
                    }
                }
                BgEvent::NavKey { dir, extend } => self.handle_nav_key(dir, extend),
                BgEvent::SelectAllBox => self.handle_select_all_in_box(),
                BgEvent::SelectAllDesktop => self.handle_select_all_desktop(),
                BgEvent::ClearBoxSelection => {
                    self.clear_box_selection_all();
                    self.sel_item = None;
                    self.group_menu = None;
                    self.clear_desk_selection("Esc 清空");
                    self.sync_preview_hook();
                    self.ctx.request_repaint();
                }
                BgEvent::FileRecycled { paths, ok, error } => {
                    if ok {
                        self.purge_paths(&paths, "本应用删除");
                    } else {
                        let msg = error.unwrap_or_else(|| crate::i18n::tr("未知错误").to_string());
                        log::warn!("回收站删除失败: {msg}");
                        self.toast_msg(crate::i18n::trf("删除失败：{}", &[&msg]));
                    }
                }
                BgEvent::MembersProbed {
                    deleted,
                    unreachable,
                    checked,
                    elapsed_ms,
                } => {
                    if !unreachable.is_empty() {
                        log::info!(
                            "成员探测：{} 条暂时不可达（盘符卸载/网络断开），保留引用",
                            unreachable.len()
                        );
                    }
                    if !deleted.is_empty() {
                        let keys: HashSet<String> = deleted.into_iter().collect();
                        let n = self.purge_keys(&keys, "文件已删除");
                        log::info!(
                            "成员探测：检查 {checked} 项（{elapsed_ms:.1} ms），清理 {n} 条失效引用"
                        );
                    }
                }
            }
        }
    }

    fn handle_desktop_menu(&mut self, action: DesktopMenuAction) {
        match action {
            DesktopMenuAction::AutoGroup => self.auto_group_all(),
            DesktopMenuAction::NewBoxKind(kind) => self.create_box_kind(kind, None),
            DesktopMenuAction::NewClipboardBox => self.create_clip_box(),
            DesktopMenuAction::NewTodoBox => self.create_todo_box(),
            DesktopMenuAction::Settings => self.open_settings(),
            DesktopMenuAction::ReloadDesktop => {
                self.rescan_all();
                self.toast_msg(crate::i18n::tr("已重新加载桌面与盒子内容"));
            }
            DesktopMenuAction::UndoLast => self.undo_last(),
            DesktopMenuAction::RestoreAutoArrange => self.restore_auto_arrange(),
            DesktopMenuAction::EnableBoardPlacement => self.enable_board_placement(),
            DesktopMenuAction::ToggleOverlay => {
                self.set_overlay_visible(!self.overlay_visible);
            }
        }
    }

    /// 原生桌面菜单不可用时，在右键位置绘制内置菜单。
    fn draw_desktop_fallback_menu(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        let Some(pos) = self.desktop_fallback_menu else {
            return;
        };
        // 原生菜单存在期间绝不叠加自绘菜单；迟到的降级状态直接丢弃。
        if crate::platform::shell_menu::menu_open() {
            self.desktop_fallback_menu = None;
            return;
        }
        let mut close = false;
        let area = egui::Area::new(Id::unique("desktop-fallback-menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ui.ctx(), |ui| {
                theme::menu_frame(&self.pal, self.dark).show(ui, |ui| {
                    theme::menu_spacing(ui);
                    ui.set_min_width(200.0);
                    if ui.button(crate::i18n::tr("自动整理")).clicked() {
                        actions.push(UiAction::AutoGroupAll);
                        close = true;
                    }
                    if ui.button(crate::i18n::tr("恢复自动排列")).clicked() {
                        actions.push(UiAction::RestoreAutoArrange);
                        close = true;
                    }
                    if ui
                        .button(crate::i18n::tr("启用棋盘摆放（拖到空格）"))
                        .clicked()
                    {
                        actions.push(UiAction::EnableBoardPlacement);
                        close = true;
                    }
                    ui.menu_button(crate::i18n::tr("拖到已占格"), |ui| {
                        for mode in [OccupiedDropMode::Swap, OccupiedDropMode::NewBox] {
                            let selected = self.cfg.desktop.drop_on_occupied == mode;
                            if ui.radio(selected, mode.label()).clicked() {
                                actions.push(UiAction::SetOccupiedDropMode(mode));
                                ui.close();
                                close = true;
                            }
                        }
                    });
                    ui.separator();
                    ui.menu_button(crate::i18n::tr("新建盒子"), |ui| {
                        for kind in CREATABLE_BOX_KINDS {
                            if ui.button(box_kind_label(kind)).clicked() {
                                actions.push(UiAction::NewBoxKind(kind));
                                ui.close();
                                close = true;
                            }
                        }
                    });
                    if ui.button(crate::i18n::tr("新建剪贴板盒")).clicked() {
                        actions.push(UiAction::NewClipBox);
                        close = true;
                    }
                    if ui.button(crate::i18n::tr("新建待办盒")).clicked() {
                        actions.push(UiAction::NewTodoBox);
                        close = true;
                    }
                    if ui.button(crate::i18n::tr("粘贴文件到桌面")).clicked() {
                        actions.push(UiAction::PasteIntoDesktop);
                        close = true;
                    }
                    ui.menu_button(crate::i18n::tr("桌面图标排序"), |ui| {
                        for mode in SortMode::ALL {
                            let selected = self.cfg.desktop.sort == mode;
                            if ui.radio(selected, mode.label()).clicked() {
                                actions.push(UiAction::SetDeskSort(mode));
                                ui.close();
                                close = true;
                            }
                        }
                    });
                    if ui.button(crate::i18n::tr("刷新内容")).clicked() {
                        actions.push(UiAction::Refresh);
                        close = true;
                    }
                    if ui
                        .button(crate::i18n::tr("撤销上一步移动  Ctrl+Z"))
                        .clicked()
                    {
                        actions.push(UiAction::Undo);
                        close = true;
                    }
                    ui.separator();
                    if ui.button(crate::i18n::tr("设置")).clicked() {
                        actions.push(UiAction::OpenSettings);
                        close = true;
                    }
                    if ui.button(crate::i18n::tr("隐藏整理层")).clicked() {
                        actions.push(UiAction::HideOverlay);
                        close = true;
                    }
                });
            });
        let rect = area.response.rect;
        let pointer = ui.ctx().input(|i| i.pointer.interact_pos());
        let clicked_outside = ui
            .ctx()
            .input(|i| i.pointer.any_click() && pointer.is_some_and(|p| !rect.contains(p)));
        if close || clicked_outside || ui.ctx().input(|i| i.key_pressed(egui::Key::Escape)) {
            self.desktop_fallback_menu = None;
        }
    }

    fn handle_tray(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::ShowClipboardBox => self.show_clipboard_box(),
            TrayCommand::ToggleOverlay => self.set_overlay_visible(!self.overlay_visible),
            TrayCommand::TogglePause => {
                self.cfg.clipboard.enabled = !self.cfg.clipboard.enabled;
                self.apply_clipboard_state();
                self.persist();
                let msg = crate::i18n::tr(if self.cfg.clipboard.enabled {
                    "已开始记录剪贴板"
                } else {
                    "已暂停记录剪贴板"
                });
                self.toast_msg(msg);
            }
            TrayCommand::Settings => self.open_settings(),
            TrayCommand::Launcher => self.toggle_launcher(),
            TrayCommand::Screenshot => self.start_screenshot(),
            TrayCommand::ScreenshotOcr => self.start_screenshot_ocr(),
            TrayCommand::RestorePins => {
                if self.shot.restore_one_history_pin(&self.ctx) {
                    self.toast_msg(crate::i18n::tr("已恢复最近关闭的一张历史贴图"));
                } else {
                    self.toast_msg(crate::i18n::tr("没有可恢复的历史贴图"));
                }
            }
            TrayCommand::NewBox => self.create_box(),
            TrayCommand::NewCountdown(minutes) => self.create_countdown("", minutes),
            TrayCommand::AutoGroup => self.auto_group_all(),
            TrayCommand::RestoreAutoArrange => self.restore_auto_arrange(),
            TrayCommand::EnableBoardPlacement => self.enable_board_placement(),
            TrayCommand::Exit => {
                log::info!("退出请求：恢复桌面图标层并关闭进程");
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn apply_clipboard_state(&mut self) {
        if let Ok(mut guard) = self.clip_cfg.write() {
            *guard = self.cfg.clipboard.clone();
        }
        let paused = !self.cfg.clipboard.enabled;
        self.clip_paused.store(paused, Ordering::Relaxed);
        self.clip.set_paused(paused);
        message_window::set_paused(paused);
        self.store.send(StoreCmd::SetLimits {
            max_items: self.cfg.clipboard.max_items.max(1),
            max_bytes: self.cfg.clipboard.max_bytes,
        });
    }

    fn on_config_changed(&mut self, old: &AppConfig) {
        if old.general.language != self.cfg.general.language {
            // 语言即时生效：重装字体让新语言的字符有对应字形。
            crate::i18n::set_lang(self.cfg.general.language.resolve());
            crate::ui::install_fonts(&self.ctx);
        }
        if old.clipboard != self.cfg.clipboard {
            self.apply_clipboard_state();
            if old.clipboard.hotkey != self.cfg.clipboard.hotkey {
                match HotkeySpec::from_config(&self.cfg.clipboard.hotkey) {
                    Some(spec) => {
                        if !message_window::update_hotkey(Some(spec)) {
                            self.toast_msg(crate::i18n::tr("热键更新失败（消息窗口未就绪）"));
                        }
                    }
                    None => self.toast_msg(crate::i18n::tr("热键格式无效，已保留原热键")),
                }
            }
        }
        if old.general.launcher_hotkey != self.cfg.general.launcher_hotkey {
            // 是否改由键盘钩子接管 Win+Space（系统保留组合）。
            crate::platform::key_hook::set_launcher_win_space(is_win_space_hotkey(
                &self.cfg.general.launcher_hotkey,
            ));
            match HotkeySpec::from_config(&self.cfg.general.launcher_hotkey) {
                Some(spec) => {
                    if !message_window::update_launcher_hotkey(Some(spec)) {
                        self.toast_msg(crate::i18n::tr("启动台热键更新失败（消息窗口未就绪）"));
                    }
                }
                None => self.toast_msg(crate::i18n::tr("启动台热键格式无效，已保留原热键")),
            }
        }
        if old.screenshot.hotkey != self.cfg.screenshot.hotkey
            || old.screenshot.restore_hotkey != self.cfg.screenshot.restore_hotkey
            || old.screenshot.enabled != self.cfg.screenshot.enabled
        {
            // 空字符串表示该项不注册（恢复历史贴图默认可以留空关闭）。
            let parse = |text: &str| {
                if text.trim().is_empty() {
                    None
                } else {
                    HotkeySpec::from_config(text)
                }
            };
            let on = self.cfg.screenshot.enabled;
            let shot = on.then(|| parse(&self.cfg.screenshot.hotkey)).flatten();
            let shot_invalid =
                on && !self.cfg.screenshot.hotkey.trim().is_empty() && shot.is_none();
            if shot_invalid {
                self.toast_msg(crate::i18n::tr("截图热键格式无效，已保留原热键"));
            } else if !message_window::update_screenshot_hotkey(shot) {
                self.toast_msg(crate::i18n::tr("截图热键更新失败（消息窗口未就绪）"));
            }
            let restore = on
                .then(|| parse(&self.cfg.screenshot.restore_hotkey))
                .flatten();
            let restore_invalid =
                on && !self.cfg.screenshot.restore_hotkey.trim().is_empty() && restore.is_none();
            if restore_invalid {
                self.toast_msg(crate::i18n::tr("恢复贴图热键格式无效，已保留原热键"));
            } else if !message_window::update_restore_hotkey(restore) {
                self.toast_msg(crate::i18n::tr("恢复贴图热键更新失败（消息窗口未就绪）"));
            }
        }
        if old.desktop.sort != self.cfg.desktop.sort {
            if self.cfg.desktop.board_placement {
                // 占位布局下排序不改变已占位项，只影响「恢复自动排列」后的顺序。
                self.toast_msg(crate::i18n::tr(
                    "已占位图标位置不变；恢复自动排列后按新排序",
                ));
            } else {
                model::sort_items(&mut self.desktop_items, self.cfg.desktop.sort);
            }
        }
        if old.desktop.icon_size != self.cfg.desktop.icon_size
            || old.desktop.spacing != self.cfg.desktop.spacing
            || old.desktop.label_gap != self.cfg.desktop.label_gap
            || old.desktop.show_labels != self.cfg.desktop.show_labels
        {
            // 网格尺寸变化后夹取旧占位；冲突项回填第一个空格，绝不丢项。
            self.sync_desktop_board();
        }
        if old.desktop.icon_size != self.cfg.desktop.icon_size {
            // 布局立即用新尺寸（绘制读 cfg）；纹理请求延迟 30ms 合并，滑杆连续步进时
            // 只解码最终尺寸。旧尺寸纹理先保留，绘制端会拉伸占位，避免图标消失/闪烁。
            let now = self.ctx.input(|i| i.time);
            self.icon_resize_at = Some(now + ICON_RESIZE_DEBOUNCE);
            // 滑杆松开后可能不再有输入事件，主动安排一帧来应用合并后的尺寸。
            self.ctx
                .request_repaint_after(std::time::Duration::from_millis(35));
        }
        if old.desktop.box_opacity != self.cfg.desktop.box_opacity {
            // 全局不透明度：立即同步到所有盒子的背景填充与新盒子默认值。
            let alpha = self.cfg.desktop.box_opacity;
            self.cfg.desktop.box_defaults.alpha = alpha;
            for b in &mut self.cfg.boxes {
                b.alpha = alpha;
            }
            // 拖动滑杆时叠加层未必有输入事件，主动补一帧让盒子跟手变透明。
            self.ctx.request_repaint();
        }
        if old.clock.size != self.cfg.clock.size || old.clock.enabled != self.cfg.clock.enabled {
            // 尺寸变化后可能压到屏幕外：按当前显示器重新落位。
            self.clamp_clock_to_work_area();
        }
        if old.countdown != self.cfg.countdown {
            // 新建/删除/暂停都会改变绘制内容；尺寸变化后逐个夹回工作区。
            if old.countdown.size != self.cfg.countdown.size {
                self.clamp_countdowns_to_work_area();
            }
            self.ctx.request_repaint();
        }
        if old.theme != self.cfg.theme {
            self.apply_theme();
        }
        if old.general.autostart != self.cfg.general.autostart {
            if let Err(e) = autostart::set_enabled(self.cfg.general.autostart) {
                log::warn!("设置开机自启失败: {e}");
                self.toast_msg(crate::i18n::trf("设置开机自启失败：{}", &[&e]));
            }
        }
        if old.general.log_debug != self.cfg.general.log_debug {
            log::set_max_level(if self.cfg.general.log_debug {
                log::LevelFilter::Debug
            } else {
                log::LevelFilter::Info
            });
        }
        if old.desktop.hide_system_icons != self.cfg.desktop.hide_system_icons {
            self.apply_desktop_layer();
        }
        if old.general.show_overlay != self.cfg.general.show_overlay {
            self.set_overlay_visible(self.cfg.general.show_overlay);
        }
        self.persist();
    }

    fn on_dir_contents(&mut self, dir: PathBuf, items: Vec<ItemMeta>) {
        if dir == util::user_desktop_dir() {
            let prev = std::mem::take(&mut self.desktop_user_paths);
            let ready = self.desktop_user_ready;
            self.desktop_user_paths = items.iter().map(|i| i.path.clone()).collect();
            self.desktop_user_ready = true;
            self.desktop_user = items.clone();
            self.rebuild_desktop();
            // 桌面扫描结果本身就是"文件已不在桌面目录"的证据：旧集合里消失且仍是
            // 盒子成员的路径，直接清理引用（盒子与桌面同帧一致）。
            let disappeared = self.disappeared_member_keys(&prev, &self.desktop_user_paths);
            if !disappeared.is_empty() {
                self.purge_keys(&disappeared, "桌面文件消失");
            }
            if ready {
                self.auto_group_new(items, &prev);
            }
            // 成员仍在桌面磁盘上：借桌面扫描同步大小/修改时间，并按需剔除重复显示。
            self.refresh_all_boxes();
            self.sync_session_new_items();
            // 扫描结果由后台线程投递，到达时界面可能已休眠；主动重绘一次，
            // 否则文件被外部移走后图标会一直残留到下一次无关重绘。
            self.ctx.request_repaint();
            return;
        }
        if dir == util::public_desktop_dir() {
            let prev = std::mem::take(&mut self.desktop_public_paths);
            let ready = self.desktop_public_ready;
            self.desktop_public_paths = items.iter().map(|i| i.path.clone()).collect();
            self.desktop_public_ready = true;
            self.desktop_public = items.clone();
            self.rebuild_desktop();
            let disappeared = self.disappeared_member_keys(&prev, &self.desktop_public_paths);
            if !disappeared.is_empty() {
                self.purge_keys(&disappeared, "桌面文件消失");
            }
            if ready {
                self.auto_group_new(items, &prev);
            }
            self.refresh_all_boxes();
            self.ctx.request_repaint();
        }
    }

    /// 把运行期间新出现的桌面/盒内条目记入会话队列（节流，避免频繁落盘）。
    fn sync_session_new_items(&mut self) {
        if self.last_session_refresh.elapsed() < std::time::Duration::from_millis(700) {
            return;
        }
        self.last_session_refresh = std::time::Instant::now();
        if let Some(s) = &mut self.session {
            crate::session::refresh_new(s, &self.cfg, &util::user_desktop_dir());
        }
    }

    /// 旧扫描集合里消失、且仍然被某个盒子引用的路径键。
    fn disappeared_member_keys(
        &self,
        prev: &std::collections::HashSet<PathBuf>,
        current: &std::collections::HashSet<PathBuf>,
    ) -> HashSet<String> {
        prev.iter()
            .filter(|p| !current.contains(*p))
            // 被本程序加上「隐藏」属性的成员不会出现在扫描结果里，但文件仍在：
            // 只有真正不存在于磁盘的路径才算消失。
            .filter(|p| !p.exists())
            .map(|p| model::path_key(p))
            .filter(|key| {
                self.cfg.boxes.iter().any(|b| {
                    b.members
                        .iter()
                        .any(|m| model::path_key(Path::new(m)) == *key)
                })
            })
            .collect()
    }

    /// 新出现的桌面图标按配置自动归类；首次扫描（`ready == false`）不搬动既有图标。
    fn auto_group_new(&mut self, items: Vec<ItemMeta>, prev: &std::collections::HashSet<PathBuf>) {
        if !self.cfg.desktop.auto_group {
            return;
        }
        let added: Vec<ItemMeta> = items
            .into_iter()
            .filter(|i| !prev.contains(&i.path))
            .collect();
        if !added.is_empty() {
            self.auto_group_items(added, true);
        }
    }

    /// 盒子类型 → 索引。
    fn box_index_by_kind(&self, kind: BoxKind) -> Option<usize> {
        self.cfg.boxes.iter().position(|b| b.kind == kind)
    }

    /// 未关闭的同类型盒子索引；自动归类只投递到用户当前可见的盒子。
    fn open_box_index_by_kind(&self, kind: BoxKind) -> Option<usize> {
        self.cfg
            .boxes
            .iter()
            .position(|b| b.kind == kind && !b.closed)
    }

    /// 某个图标应进入哪种盒子；`None` 表示不归类。
    fn group_kind_for(&self, item: &ItemMeta) -> Option<BoxKind> {
        let rule = self
            .cfg
            .desktop
            .category_targets
            .get(model::category_of(&item.extension()))
            .copied()
            .unwrap_or(GroupTarget::Auto);
        model::auto_group_kind(item, rule)
    }

    /// 按类型把图标登记进分类盒子。
    ///
    /// `respect_overrides == true` 用于后台自动归类：用户手动移出过的项不再拉回；
    /// 显式「立即整理」传 `false`——这是用户主动要求整理全部图标，手动移出的项也应重新归位。
    fn auto_group_items(&mut self, items: Vec<ItemMeta>, respect_overrides: bool) -> usize {
        let overrides: std::collections::HashSet<String> =
            self.cfg.desktop.manual_overrides.iter().cloned().collect();
        let mut grouped = 0;
        for item in items {
            // 合成系统项（此电脑）没有磁盘路径，不进入任何盒子。
            if item.is_system() {
                continue;
            }
            let key = item.path.to_string_lossy().to_string();
            if respect_overrides && overrides.contains(&key) {
                log::info!("自动归类跳过（手动覆盖）: {key}");
                continue;
            }
            let Some(kind) = self.group_kind_for(&item) else {
                log::info!("自动归类跳过（大类去向为不归类）: {key}");
                continue;
            };
            // 分类盒子被删掉后归理会静默失效：按需补建，保证文件能落进对应盒子。
            let idx = match self.open_box_index_by_kind(kind) {
                Some(idx) => idx,
                None => match self.box_index_by_kind(kind) {
                    // 后台归类不碰已关闭的盒子（条目会藏进看不见的盒子）；
                    // 显式整理则把目标盒子重新打开，保证整理结果立即可见。
                    Some(idx) if !respect_overrides => {
                        self.cfg.boxes[idx].closed = false;
                        self.persist();
                        idx
                    }
                    Some(_) => {
                        log::info!(
                            "自动归类跳过（{} 盒子已关闭）: {}",
                            box_kind_label(kind),
                            item.path.display()
                        );
                        continue;
                    }
                    None => {
                        let name = box_kind_label(kind);
                        self.create_box_kind(kind, Some(&name));
                        let Some(idx) = self.open_box_index_by_kind(kind) else {
                            continue;
                        };
                        idx
                    }
                },
            };
            // 纯引用：只在盒子成员里登记路径，绝不移动/复制文件。
            if self.add_member(idx, &item.path) {
                let name = self.cfg.boxes[idx].name.clone();
                log::info!("自动归类（引用）{} -> {}", item.path.display(), name);
                grouped += 1;
            }
        }
        if grouped > 0 {
            // 被收纳的图标已从桌面移除：立即按当前排序重排，补上空出来的格子。
            self.arrange_desktop_after_group();
            self.persist();
        }
        grouped
    }

    /// 自动整理后重排桌面：自动排列模式本来按顺序紧凑铺格，重建即可；
    /// 棋盘模式要先丢掉已收纳条目的槽位，再把剩余图标按当前排序重新铺到最前面的格子。
    fn arrange_desktop_after_group(&mut self) {
        self.rebuild_desktop();
        if !self.cfg.desktop.board_placement {
            return;
        }
        // 扫描/几何未就绪时保留原槽位，等下一次棋盘同步再整理，避免把半成品布局固化。
        if !self.snapshot_current_layout() {
            log::debug!("自动整理后重排延后：桌面布局尚未就绪");
        }
    }

    /// 立即把当前桌面上的图标按类型整理进分类盒子（设置页按钮触发）。
    ///
    /// 这是显式操作：不受「手动移出后不再拉回」限制，已关闭的分类盒子也会重新打开。
    fn auto_group_all(&mut self) {
        let items = self.desktop_items.clone();
        let grouped = self.auto_group_items(items, false);
        if grouped > 0 {
            self.toast_msg(crate::i18n::trf(
                "已整理 {} 项（文件保持原位未被移动）",
                &[&grouped],
            ));
        } else if !self.desktop_items.is_empty() {
            self.toast_msg(crate::i18n::tr(
                "没有可收纳的图标（可能已被大类去向设为「不归类」）",
            ));
        } else {
            self.toast_msg(crate::i18n::tr("桌面上没有可整理的图标"));
        }
    }

    fn record_manual_override(&mut self, path: &Path) {
        let key = path.to_string_lossy().to_string();
        if self.cfg.desktop.manual_overrides.contains(&key) {
            return;
        }
        self.cfg.desktop.manual_overrides.push(key);
        if self.cfg.desktop.manual_overrides.len() > 500 {
            self.cfg.desktop.manual_overrides.drain(0..100);
        }
        self.persist();
    }

    fn clear_manual_override(&mut self, path: &Path) {
        let key = path.to_string_lossy().to_string();
        if let Some(pos) = self
            .cfg
            .desktop
            .manual_overrides
            .iter()
            .position(|k| *k == key)
        {
            self.cfg.desktop.manual_overrides.remove(pos);
            self.persist();
        }
    }

    fn on_display_changed(&mut self) {
        // 以 egui 实际 pixels_per_point 为准：窗口逻辑尺寸/鼠标坐标都按它换算，
        // 若与 GetDpiForSystem 不一致（如混合 DPI），用系统值会导致盒子整体偏移。
        self.scale = self.ctx.pixels_per_point().max(1.0);
        self.overlay = desktop::work_area();
        // 启动台打开时换屏：位置与尺寸跟着鼠标所在显示器的工作区重算。
        if self.launcher_open {
            self.launcher_rect = desktop::cursor_work_area();
            log::info!(
                "显示器变化：启动台目标工作区更新为 {}x{} @{},{}",
                self.launcher_rect.w,
                self.launcher_rect.h,
                self.launcher_rect.x,
                self.launcher_rect.y
            );
            self.ctx.request_repaint();
        }
        log::info!(
            "显示器变化：工作区 {},{} {}x{}，窗口 pixels_per_point {:.2}",
            self.overlay.x,
            self.overlay.y,
            self.overlay.w,
            self.overlay.h,
            self.scale
        );
        self.refresh_monitors();
        // 显示器几何变化后壁纸映射基准也变了：强制下一帧重采盒子文字颜色。
        self.tone_sig = None;
        // 换屏后图标物理尺寸立刻变化：纹理按新尺寸请求；旧尺寸先留作占位，1s 后清理。
        self.tex_icon_size = self.cfg.desktop.icon_size;
        self.icon_resize_at = None;
        self.icon_prune_at = Some(self.ctx.input(|i| i.time) + ICON_PRUNE_DELAY);
        self.reposition_overlay();
        if self.monitor_stability.is_some() {
            // 启动期显示器仍在抖动（登录早期常见）：只按新几何重绘，不夹盒子、不迁移槽位，
            // 并重新开始稳定采样，等拓扑固定后再一次性校正。
            let actual_sig = display::signature(&self.monitors);
            if !self.cfg.desktop.last_monitors.is_empty() {
                // 图标仍按上次记录的几何摆放，避免临时枚举把槽位挤到左上。
                self.monitors = display::monitors_from_records(&self.cfg.desktop.last_monitors);
            }
            self.monitor_stability = Some(display::MonitorStability::new(actual_sig, 3, 3.0));
            self.monitor_probe_at = 0.0;
            self.apply_theme();
            self.apply_desktop_layer();
            if self.overlay_visible {
                self.zorder_pending = true;
                self.region_retry = 8;
            } else {
                desktop::set_empty_region();
                self.zorder_pending = false;
                self.region_retry = 0;
            }
            self.rebuild_desktop();
            self.ctx.request_repaint();
            return;
        }
        self.clamp_boxes_to_work_area();
        // 显示器数量/分辨率变化会改变棋盘容量：先按空间关系重映射屏序号，
        // 对不上的槽位丢弃后由棋盘规则重新落位。
        self.remap_slots_for_monitors();
        self.sync_desktop_board();
        self.apply_theme();
        self.apply_desktop_layer();
        if self.overlay_visible {
            self.zorder_pending = true;
            self.region_retry = 8;
        } else {
            desktop::set_empty_region();
            self.zorder_pending = false;
            self.region_retry = 0;
        }
        self.persist();
    }

    /// 唤出/聚焦剪贴板盒；若盒子被关闭则恢复显示，若不存在则创建。
    /// （旧的独立浮动面板已移除，热键改为唤出桌面盒子。）
    fn show_clipboard_box(&mut self) {
        if !self.overlay_visible {
            self.overlay_visible = true;
            message_window::set_overlay_visible(true);
            self.apply_desktop_layer();
            self.zorder_pending = true;
            self.region_retry = 8;
            self.persist();
        }
        let idx = match self.box_index_by_kind(BoxKind::Clipboard) {
            Some(i) => i,
            None => {
                self.create_clip_box();
                match self.box_index_by_kind(BoxKind::Clipboard) {
                    Some(i) => i,
                    None => return,
                }
            }
        };
        if self.cfg.boxes[idx].closed {
            self.cfg.boxes[idx].closed = false;
            self.persist();
            log::info!("剪贴板盒已从关闭状态恢复显示");
        }
        // 关闭时可能积压了采样事件，重新拉取最新历史。
        self.query_clip_box();
        self.toast_msg(crate::i18n::tr("剪贴板盒已显示"));
    }

    /// 打开独立的设置窗口（托盘菜单与设置入口共用）。
    fn open_settings(&mut self) {
        // 即使面板尚未打开，也要递增查询序号，丢弃仍在途的资源管理器预览结果。
        self.close_preview("打开设置");
        self.settings_open = true;
        self.settings_needs_focus = true;
        // 设置窗口打开期间，除截图热键外的全局热键一律不响应。
        crate::platform::message_window::set_settings_open(true);
        // 清理上次遗留的快捷键录制状态。
        ui::settings::stop_hotkey_capture(&self.ctx);
        log::info!("打开独立设置窗口");
    }

    fn toggle_launcher(&mut self) {
        if self.launcher_open {
            self.close_launcher();
        } else {
            self.open_launcher();
        }
    }

    /// 开始区域截图：抓取光标所在显示器并打开选区 overlay。
    fn start_screenshot(&mut self) {
        if !self.cfg.screenshot.enabled {
            self.toast_msg(crate::i18n::tr("截图功能已关闭"));
            return;
        }
        if let Err(e) = self
            .shot
            .start(&self.ctx, Some(self.cfg.screenshot.save_dir.as_str()))
        {
            log::warn!("启动截图失败: {e}");
            self.toast_msg(crate::i18n::trf("截图失败：{}", &[&e]));
        }
    }

    /// 「截图并识别文字」：选区完成后直接进入文字识别。
    fn start_screenshot_ocr(&mut self) {
        if !self.cfg.screenshot.enabled {
            self.toast_msg(crate::i18n::tr("截图功能已关闭"));
            return;
        }
        if let Err(e) = self
            .shot
            .start_ocr_mode(&self.ctx, Some(self.cfg.screenshot.save_dir.as_str()))
        {
            log::warn!("启动截图识别失败: {e}");
            self.toast_msg(crate::i18n::trf("截图失败：{}", &[&e]));
        }
    }

    /// 启动台后台扫描；已在扫描时忽略，避免反复开关触发多份扫描。
    ///
    /// `detected_us` 只由开始菜单监听传入，用于统计「变更 → 条目更新」的端到端延迟。
    fn start_launcher_scan(&mut self, detected_us: Option<u128>) {
        if self.launcher_scanning {
            return;
        }
        let sink = self.sink.clone();
        let dedupe = self.cfg.general.launcher_dedupe;
        self.launcher_scanning = true;
        self.launcher_scan_started_at = Some(std::time::Instant::now());
        let spawned = std::thread::Builder::new()
            .name("launcher-scan".into())
            .spawn(move || {
                let scan = ui::launcher::scan(dedupe);
                sink.emit(BgEvent::LauncherScanned { scan, detected_us });
                // 变更后的失效缓存清理放在事件之后，不占用检测延迟。
                if detected_us.is_some() {
                    if let Some(cache) = crate::platform::icon_cache::cache() {
                        let removed = cache.cleanup();
                        if removed > 0 {
                            log::info!("图标缓存：开始菜单变更后清理失效条目 {removed} 项");
                        }
                    }
                }
            });
        if let Err(e) = spawned {
            self.launcher_scanning = false;
            self.launcher_scan_started_at = None;
            log::warn!("启动台扫描线程启动失败: {e}");
        }
    }

    /// 应用一次扫描结果。`detected_us` 非空表示由开始菜单监听触发：
    /// 保留当前页码/选中项（条目位置变化由绘制端夹紧），不做「打开时回到第一页」。
    fn apply_launcher_scan(&mut self, scan: ui::launcher::ScanResult, detected_us: Option<u128>) {
        let entries = scan.entries;
        let scan_ms = self
            .launcher_scan_started_at
            .take()
            .map(|t| t.elapsed().as_secs_f64() * 1000.0);
        log::info!(
            "启动台扫描完成：{} 项（{} ms，t={}us）",
            entries.len(),
            scan_ms.unwrap_or(0.0),
            crate::platform::icons::timeline_us()
        );
        if let Some(perf) = self.launcher_perf.as_mut() {
            perf.scan_ms = scan_ms;
        }
        let since_watch_us =
            detected_us.map(|d| crate::platform::icons::timeline_us().saturating_sub(d));
        // 去重丢的是「同一目标程序的另一份快捷方式」：先把它的使用记录并到保留项，
        // 再做失效清理——顺序不能反，否则被删路径的次数会先被 prune 丢掉。
        let merged_usage =
            ui::launcher::merge_usage(&mut self.cfg.launcher_usage, &scan.dedupe.merged);
        if merged_usage {
            self.launcher_usage_rev = self.launcher_usage_rev.wrapping_add(1);
            log::info!("启动台使用记录合并：{} 条", scan.dedupe.merged.len());
        }
        // 只保留本次扫描到的应用入口；「最近使用/桌面文件」等历史记录一并清掉。
        let before = self.cfg.launcher_usage.len();
        ui::launcher::prune_usage(&mut self.cfg.launcher_usage, &entries);
        let pruned = self.cfg.launcher_usage.len() != before;
        if pruned {
            self.launcher_usage_rev = self.launcher_usage_rev.wrapping_add(1);
            log::info!(
                "启动台使用记录清理：{} → {} 项",
                before,
                self.cfg.launcher_usage.len()
            );
        }
        if merged_usage || pruned {
            self.persist();
        }
        // 使用记录已按去重后的全集清理（被隐藏条目的记录保留，恢复显示后仍在）。
        let (entries, filter_stats) = ui::launcher::filter_entries(
            entries,
            self.cfg.general.launcher_entries_only,
            &self.cfg.general.launcher_hidden,
            &self.cfg.launcher_usage,
        );
        log::info!(
            "启动台入口过滤：自动隐藏 {} 项（名称 {} / 同目录 {} / VS 变体 {}），手动隐藏 {} 项，显示 {} 项",
            filter_stats.name + filter_stats.sibling + filter_stats.vs,
            filter_stats.name,
            filter_stats.sibling,
            filter_stats.vs,
            filter_stats.manual,
            entries.len()
        );
        if let Some(since_us) = since_watch_us {
            log::info!(
                "LAUNCHER_WATCH applied t={} since_change_us={since_us} entries={}",
                crate::platform::icons::timeline_us(),
                entries.len()
            );
        }
        // 扫描一完成就按展示顺序把首屏图标排进后台队列，不等第一次绘制。
        self.prefetch_launcher_icons(&entries);
        self.launcher_entries = entries;
        self.launcher_entries_rev = self.launcher_entries_rev.wrapping_add(1);
        // 拼音索引与条目一一对应，同样在扫描完成时一次性建好。
        self.rebuild_launcher_search();
        self.launcher_last_query.clear();
        self.launcher_scanned_at = Some(std::time::Instant::now());
        self.launcher_dedupe_active = self.cfg.general.launcher_dedupe;
        self.launcher_entries_only_active = self.cfg.general.launcher_entries_only;
        self.launcher_hidden_active = self.cfg.general.launcher_hidden.clone();
        self.launcher_scanning = false;
        if detected_us.is_none() {
            self.launcher_sel = 0;
            self.launcher_page = 0;
        }
        if let Some(detected) = self.launcher_rescan_pending.take() {
            self.start_launcher_scan(Some(detected));
        }
        self.ctx.request_repaint();
    }

    /// 扫描完成后按实际展示顺序预取图标：只入队，UI 线程不做提取/解码。
    ///
    /// 分页是按展示顺序切成的连续区间，所以这个顺序同时就是页序（第 1 页 → 第 2 页 …），
    /// 翻页时新页图标已经在队列里或已解码完成，不会重新等待提取。
    fn prefetch_launcher_icons(&mut self, entries: &[ui::launcher::Entry]) {
        let scale = self.scale.max(1.0);
        let size = (48.0 * scale).round() as u32;
        let dpi_permille = (scale * 1000.0).round() as u32;
        let ordered = ui::launcher::order_entries(entries.to_vec(), &self.cfg.launcher_usage);
        let items = ordered
            .iter()
            .map(|entry| {
                let kind = if entry.is_dir { "d" } else { "f" };
                ui::LauncherIconItem {
                    key: format!("icon:{kind}:{size}:{}", entry.path.display()),
                    path: entry.path.clone(),
                    is_dir: entry.is_dir,
                    target: entry.target.clone(),
                    icon: entry.icon.clone(),
                }
            })
            .collect::<Vec<_>>();
        let count = items.len();
        // 预取前清零分段统计：只统计本轮启动台的图标任务。
        if std::env::var("DESKNEAT_LAUNCHER_PERF").is_ok() {
            crate::platform::icons::reset_job_stats();
            ui::reset_upload_stats();
            crate::platform::icon_cache::reset_stats();
            log::info!(
                "LAUNCHER_PERF prefetch t={} count={count} size={size}",
                crate::platform::icons::timeline_us()
            );
        }
        // 条目集合可能因重扫而变化：就位判定目标随之作废，下一帧按新条目重建。
        if let Some(perf) = self.launcher_perf.as_mut() {
            perf.page1_keys.clear();
            perf.all_keys.clear();
            perf.page1_ready_logged = false;
            perf.all_ready_logged = false;
        }
        self.textures
            .prefetch_shell_icons(&self.icon_tx, items, size, dpi_permille);
        log::debug!(
            "ICON_TIMING prefetch t={} count={count} size={size}",
            crate::platform::icons::timeline_us()
        );
    }

    /// 建立/刷新拼音搜索索引。
    ///
    /// 只在扫描完成（或索引与条目数不一致）时调用：单次遍历全部条目，把名称拆成
    /// 归一化名称 + 全拼/首字母变体缓存下来，之后每次按键只做内存比对。
    fn rebuild_launcher_search(&mut self) {
        let started = std::time::Instant::now();
        self.launcher_search = self
            .launcher_entries
            .iter()
            .map(|entry| {
                (
                    entry.path.clone(),
                    ui::launcher::build_name_index(&entry.name),
                )
            })
            .collect();
        log::info!(
            "启动台拼音索引：{} 项，耗时 {:.2}ms",
            self.launcher_search.len(),
            started.elapsed().as_secs_f64() * 1000.0
        );
        if let Some(perf) = self.launcher_perf.as_mut() {
            perf.index_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
        }
        // 索引参与命中档位判定，重建后缓存必须失效。
        self.launcher_entries_rev = self.launcher_entries_rev.wrapping_add(1);
    }

    /// 手动改软件分类后重算启动台条目的分类并让排序缓存失效。
    fn refresh_launcher_categories(&mut self) {
        for entry in &mut self.launcher_entries {
            entry.category = crate::software::class_of(&entry.path, &entry.name);
        }
        self.launcher_entries_rev = self.launcher_entries_rev.wrapping_add(1);
        self.launcher_cache = None;
    }

    /// 重建启动台排序/搜索缓存。
    ///
    /// 缓存键覆盖全部输入：归一化查询词、条目集合版本（含拼音索引重建）、
    /// 使用记录版本（启动/清理）。任一变化都整体重算，保证结果与逐帧重算逐条一致。
    fn refresh_launcher_cache(&mut self) {
        let query = ui::launcher::normalize_query(&self.launcher_query);
        let soft = self.launcher_soft;
        let fresh = self.launcher_cache.as_ref().is_some_and(|cache| {
            cache.matches(
                &query,
                self.launcher_entries_rev,
                self.launcher_usage_rev,
                soft,
            )
        });
        if fresh {
            return;
        }
        let started = std::time::Instant::now();
        let (ordered, query_hits) = ui::launcher::ordered_search(
            &self.launcher_entries,
            &self.launcher_search,
            &query,
            &self.cfg.launcher_usage,
        );
        // 软件类型筛选只影响显示，不改变「搜索命中」本身（标签计数仍用 query_hits）。
        let filtered: Vec<usize> = if soft == SoftwareFilter::All {
            query_hits.clone()
        } else {
            query_hits
                .iter()
                .copied()
                .filter(|&i| ordered[i].category == soft)
                .collect()
        };
        let search_ms = started.elapsed().as_secs_f64() * 1000.0;
        if query != self.launcher_last_query {
            self.launcher_last_query.clone_from(&query);
            if !query.is_empty() {
                log::info!(
                    "启动台搜索：query={} 命中={} 耗时={:.3}ms top={}",
                    query,
                    filtered.len(),
                    search_ms,
                    filtered
                        .iter()
                        .take(5)
                        .filter_map(|&i| ordered.get(i))
                        .map(|e| e.name.as_str())
                        .collect::<Vec<_>>()
                        .join(" / ")
                );
            }
        }
        self.launcher_cache = Some(LauncherResultCache {
            query,
            entries_rev: self.launcher_entries_rev,
            usage_rev: self.launcher_usage_rev,
            soft,
            ordered,
            query_hits,
            filtered,
        });
    }

    /// 打开全屏启动台：记录当前前台窗口用于退出归还焦点，并按需刷新扫描结果。
    fn open_launcher(&mut self) {
        self.launcher_prev_fg = WindowRef::foreground();
        // 独立预览是置顶窗口，会盖在启动台上面，打开前先收起。
        if self.preview.is_some() {
            self.close_preview("打开启动台");
        }
        self.launcher_open = true;
        // 铺开在鼠标所在显示器的工作区（不是固定主屏），不遮挡任务栏。
        self.launcher_rect = desktop::cursor_work_area();
        self.launcher_query.clear();
        self.launcher_soft = SoftwareFilter::All;
        self.launcher_sel = 0;
        self.launcher_page = 0;
        self.launcher_wheel_accum = 0.0;
        self.launcher_last_query.clear();
        // 正常路径下索引已随扫描建好；这里只兜底（例如条目来自配置恢复后的首帧）。
        if self.launcher_search.len() != self.launcher_entries.len() {
            self.rebuild_launcher_search();
        }
        self.launcher_need_focus = true;
        self.launcher_focus_text = true;
        self.launcher_anim_start = Some(std::time::Instant::now());
        self.launcher_page_changed_at = None;
        self.launcher_perf_frame_logged = false;
        self.launcher_perf_painted.clear();
        // 加载计时：打开时刻是「首帧/首屏就位」的统一零点。
        // 汇总行始终输出（每次打开一行），逐帧明细才由 DESKNEAT_LAUNCHER_PERF 打开。
        self.launcher_perf = Some({
            let perf = LauncherPerf {
                open_us: crate::platform::icons::timeline_us(),
                scan_ms: None,
                index_ms: None,
                page1_keys: Vec::new(),
                all_keys: Vec::new(),
                first_frame_logged: false,
                page1_ready_logged: false,
                all_ready_logged: false,
                first_frame_us: None,
                page1_ready_us: None,
                all_ready_us: None,
                done: std::collections::HashMap::new(),
                uploaded: std::collections::HashMap::new(),
                painted: std::collections::HashMap::new(),
                last_page1_painted: 0,
                last_opaque: 0,
                page_visible_logged: false,
            };
            let cache = crate::platform::icon_cache::stats();
            log::info!(
                "LAUNCHER_OPEN entries={} icon_textures={} cache_hits={} cache_misses={} cache_writes={}",
                self.launcher_entries.len(),
                self.textures.icon_count(),
                cache.hits,
                cache.misses,
                cache.writes
            );
            log::info!(
                "LAUNCHER_PERF open t={} entries={} scanned={}",
                perf.open_us,
                self.launcher_entries.len(),
                self.launcher_scanned_at.is_some()
            );
            perf
        });
        log::debug!(
            "ICON_TIMING open t={} entries={}",
            crate::platform::icons::timeline_us(),
            self.launcher_entries.len()
        );
        key_hook::set_launcher_open(true);
        // 启动台背景与盒子文字判定共用同一份壁纸快照：启动时已请求，这里只在
        // 尚未就绪（例如启动期解码失败后又恢复）时补一次。
        if self.wallpaper.is_none() && !self.wallpaper_loading {
            self.request_wallpaper();
        }
        // 去重/入口过滤开关变化后，下一次打开立即重扫，不用等 5 分钟。
        let dedupe_changed = self.launcher_dedupe_active != self.cfg.general.launcher_dedupe
            || self.launcher_entries_only_active != self.cfg.general.launcher_entries_only
            || self.launcher_hidden_active != self.cfg.general.launcher_hidden;
        let stale = dedupe_changed
            || self
                .launcher_scanned_at
                .is_none_or(|t| t.elapsed().as_secs() >= 300);
        if stale {
            self.start_launcher_scan(None);
        }
        log::info!("打开全屏启动台");
        self.ctx.request_repaint();
    }

    fn close_launcher(&mut self) {
        if !self.launcher_open {
            return;
        }
        self.launcher_open = false;
        self.launcher_need_focus = false;
        self.launcher_focus_text = false;
        key_hook::set_launcher_open(false);
        // 启动台是临时前台窗口：关闭后把焦点还给打开前的窗口。
        self.launcher_prev_fg.restore();
        log::info!("关闭全屏启动台");
        self.ctx.request_repaint();
    }

    /// 设置窗口默认居中到主显示器工作区。
    fn settings_center(&self) -> Pos2 {
        let area = desktop::primary_work_area();
        let scale = self.scale.max(1.0);
        let (w, h) = (SETTINGS_W, SETTINGS_H);
        let x = area.x as f32 / scale + ((area.w as f32 / scale - w) * 0.5).max(8.0);
        let y = area.y as f32 / scale + ((area.h as f32 / scale - h) * 0.45).max(8.0);
        egui::pos2(x, y)
    }

    fn create_clip_box(&mut self) {
        if self.box_index_by_kind(BoxKind::Clipboard).is_some() {
            self.toast_msg(crate::i18n::tr("剪贴板盒已存在"));
            return;
        }
        self.create_box_kind(BoxKind::Clipboard, Some(crate::i18n::tr("剪贴板盒")));
        self.query_clip_box();
    }

    /// 待办盒支持多开：每次创建都是独立盒子（条目、排序、几何、收起互不影响）。
    fn create_todo_box(&mut self) {
        let mut n = self
            .cfg
            .boxes
            .iter()
            .filter(|b| b.kind == BoxKind::Todo)
            .count()
            + 1;
        let name = loop {
            let candidate = crate::i18n::trf("待办盒 {}", &[&n]);
            if !self.cfg.boxes.iter().any(|b| b.name == candidate) {
                break candidate;
            }
            n += 1;
        };
        self.create_box_kind(BoxKind::Todo, Some(&name));
        self.toast_msg(crate::i18n::tr("已新建待办盒，点击顶部输入框添加待办"));
    }

    /// 盒子内容计数（折叠时显示）。
    fn box_count(&self, idx: usize) -> usize {
        match self.cfg.boxes.get(idx).map(|b| b.kind) {
            Some(BoxKind::Clipboard) => {
                let filter = self.cfg.boxes[idx].clip_filter;
                self.clip_box_records
                    .iter()
                    .filter(|r| record_matches(r, filter, ""))
                    .count()
            }
            Some(BoxKind::Todo) => self.cfg.boxes[idx].todos.len(),
            _ => self.boxes.get(idx).map(|b| b.items.len()).unwrap_or(0),
        }
    }

    /// 桌面剪贴板盒的基线查询：全部类型、无搜索，盒内再做筛选。
    fn query_clip_box(&mut self) {
        let _ = self.store.send(StoreCmd::List { limit: 500 });
    }

    /// 点击剪贴板盒条目：把内容写回剪贴板（不模拟粘贴）。
    fn copy_record_back(&mut self, rec: ClipRecord) {
        let sink = self.sink.clone();
        let spawned = std::thread::Builder::new()
            .name("clip-box-copy".into())
            .spawn(move || match paste_record(&rec, false, WindowRef(0)) {
                Ok(()) => sink.emit(BgEvent::Status(crate::i18n::tr("已复制到剪贴板").into())),
                Err(e) => sink.emit(BgEvent::Status(crate::i18n::trf("复制失败：{}", &[&e]))),
            });
        if let Err(e) = spawned {
            log::error!("启动剪贴板盒复制线程失败: {e}");
        }
    }

    /// 双击剪贴板盒条目：写回剪贴板并（按配置）粘贴到当前前台窗口。
    fn start_paste(&mut self, rec: ClipRecord, previous: WindowRef) {
        let auto_paste = self.cfg.clipboard.auto_paste;
        let sink = self.sink.clone();
        let spawned = std::thread::Builder::new()
            .name("clip-paste".into())
            .spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(120));
                match paste_record(&rec, auto_paste, previous) {
                    Ok(()) => {
                        sink.emit(BgEvent::Status(crate::i18n::tr("已粘贴到目标窗口").into()))
                    }
                    Err(e) => sink.emit(BgEvent::Status(crate::i18n::trf("粘贴失败：{}", &[&e]))),
                }
            });
        if let Err(e) = spawned {
            log::error!("启动粘贴线程失败: {e}");
        }
    }

    fn spawn_move(&mut self, path: PathBuf, dest: PathBuf) {
        self.pending_moves += 1;
        let sink = self.sink.clone();
        let spawned = std::thread::Builder::new()
            .name("file-move".into())
            .spawn(move || match fileops::move_into(&path, &dest) {
                Ok(to) => sink.emit(BgEvent::FileMoved {
                    record: Some(MoveRecord { from: path, to }),
                    error: None,
                }),
                Err(e) => sink.emit(BgEvent::FileMoved {
                    record: None,
                    error: Some(e.to_string()),
                }),
            });
        if let Err(e) = spawned {
            self.pending_moves = self.pending_moves.saturating_sub(1);
            log::error!("启动移动线程失败: {e}");
            self.toast_msg(crate::i18n::trf("无法启动后台移动：{}", &[&e]));
        }
    }

    fn undo_last(&mut self) {
        if self.pending_moves > 0 {
            self.toast_msg(crate::i18n::tr("还有文件操作未完成，请稍后再撤销"));
            return;
        }
        let Some(record) = self.undo.pop() else {
            self.toast_msg(crate::i18n::tr("没有可撤销的操作"));
            return;
        };
        // 撤销后如果回到桌面，视为用户手动放回，避免又被自动归类拉进盒子。
        if let Some(parent) = record.from.parent() {
            if parent == util::user_desktop_dir() || parent == util::public_desktop_dir() {
                self.record_manual_override(&record.from);
            }
        }
        // 撤销会把文件移回原位：盒子引用同步改回去，避免仍指向已被撤销的新路径。
        if let (Some(parent), Some(name)) = (record.from.parent(), record.from.file_name()) {
            let restored = fileops::unique_target(parent, name);
            self.retarget_members(&record.to, &restored);
        }
        self.pending_moves += 1;
        let sink = self.sink.clone();
        let spawned = std::thread::Builder::new()
            .name("file-undo".into())
            .spawn(move || match fileops::undo_record(&record) {
                Ok(_) => sink.emit(BgEvent::FileMoved {
                    record: None,
                    error: None,
                }),
                Err(e) => sink.emit(BgEvent::FileMoved {
                    record: None,
                    error: Some(crate::i18n::trf("撤销失败：{}", &[&e])),
                }),
            });
        if let Err(e) = spawned {
            self.pending_moves = self.pending_moves.saturating_sub(1);
            log::error!("启动撤销线程失败: {e}");
            self.toast_msg(crate::i18n::trf("无法启动后台撤销：{}", &[&e]));
        }
    }

    fn paste_into(&mut self, box_idx: Option<usize>) {
        let Some(ClipContent::Files(paths)) = clipboard_native::read_clipboard() else {
            self.toast_msg(crate::i18n::tr("剪贴板里没有文件列表"));
            return;
        };
        if paths.is_empty() {
            self.toast_msg(crate::i18n::tr("剪贴板里没有文件"));
            return;
        }
        match box_idx {
            Some(idx) => {
                // 粘贴进盒子 = 记录引用，不移动文件。
                let mut added = 0;
                for path in paths {
                    if self.add_member(idx, &path) {
                        added += 1;
                    }
                }
                if added > 0 {
                    self.persist();
                }
                self.toast_msg(crate::i18n::trf(
                    "已向盒子添加 {} 个引用（文件保持原位）",
                    &[&added],
                ));
            }
            None => {
                let dest = util::user_desktop_dir();
                for path in paths {
                    self.spawn_move(path, dest.clone());
                }
            }
        }
    }

    /// 复制当前名称选区文本（由键盘钩子转交，或叠加层恰好有焦点时的 Ctrl+C 走这里）。
    fn copy_selected_name(&mut self) {
        if !self.text_sel.has_selection() {
            return;
        }
        let text = self.text_sel.selected.clone();
        if text.is_empty() {
            return;
        }
        let chars = text.chars().count();
        // 名称选区复制仍走项目自己的原生剪贴板写入：叠加层通常没有前台焦点，
        // egui 的平台复制输出依赖窗口聚焦，直接写系统剪贴板更可靠。
        let ok = crate::platform::clipboard_native::write_text(&text, None);
        if ok {
            self.toast_msg(crate::i18n::trf("已复制名称选中文本（{} 字）", &[&chars]));
        } else {
            self.toast_msg(crate::i18n::tr("写入剪贴板失败"));
        }
    }

    /// 请求在消息窗口线程弹出 Windows 原生菜单；「在盒子内移动」列出可移动目标。
    fn open_shell_menu(&mut self, box_idx: Option<usize>, item: usize, x: i32, y: i32) {
        let meta = match box_idx {
            None => self.desktop_items.get(item),
            Some(i) => self.boxes.get(i).and_then(|b| b.items.get(item)),
        };
        let Some(meta) = meta else {
            return;
        };
        // 系统项（此电脑）只弹系统菜单，不追加文件类动作，也不列「在盒子内移动」。
        let system = meta.is_system();
        let boxes = if system {
            Vec::new()
        } else {
            self.cfg
                .boxes
                .iter()
                .enumerate()
                .filter(|(i, b)| {
                    Some(*i) != box_idx
                        && matches!(b.kind, BoxKind::Normal | BoxKind::Files | BoxKind::Dirs)
                })
                .map(|(i, b)| (i, b.name.clone()))
                .collect()
        };
        let request = crate::platform::shell_menu::ShellMenuRequest {
            path: meta.path.clone(),
            screen_x: x,
            screen_y: y,
            from_box: box_idx,
            item,
            boxes,
            system,
        };
        // 原生菜单不可用（消息窗口不存在 / 入队或投递失败）时退回内置菜单；
        // 原生菜单在线程内建立失败则由 BgEvent::ShellMenuFallback 走同一入口。
        if let Err(err) = crate::platform::shell_menu::request(request) {
            log::warn!("原生右键菜单不可用（{}），退回内置菜单", err.reason);
            self.open_fallback_menu(err.request);
        }
    }

    /// 物理屏幕坐标 → 叠加层逻辑点：先减去叠加层原点，再按 DPI 缩放换算。
    fn phys_to_logical(&self, x: i32, y: i32) -> egui::Pos2 {
        let s = self.scale.max(1.0);
        egui::pos2(
            (x - self.overlay.x) as f32 / s,
            (y - self.overlay.y) as f32 / s,
        )
    }

    /// 在点击位置显示内置菜单（原生菜单降级路径）。
    fn open_fallback_menu(&mut self, req: crate::platform::shell_menu::ShellMenuRequest) {
        log::info!(
            "菜单[t={}] UI 绘制内置文件菜单 menu_open={}",
            crate::platform::shell_menu::now_ms(),
            crate::platform::shell_menu::menu_open()
        );
        let pos = self.phys_to_logical(req.screen_x, req.screen_y);
        self.fallback_menu = Some(FallbackMenu { request: req, pos });
    }

    /// 处理原生菜单里我们追加项的选择结果。
    fn handle_shell_menu(&mut self, action: ShellMenuAction) {
        match action {
            ShellMenuAction::Rename { box_idx, item } => {
                self.begin_rename(box_idx, item);
            }
            ShellMenuAction::CopyPath(path) => {
                let text = path.to_string_lossy().to_string();
                if crate::platform::clipboard_native::write_text(&text, None) {
                    self.toast_msg(crate::i18n::tr("已复制文件路径"));
                } else {
                    self.toast_msg(crate::i18n::tr("写入剪贴板失败"));
                }
            }
            ShellMenuAction::AddToClipboard(path) => {
                let text = path.to_string_lossy().to_string();
                if crate::platform::clipboard_native::write_text(&text, None) {
                    self.toast_msg(crate::i18n::tr("已加入剪贴板盒"));
                } else {
                    self.toast_msg(crate::i18n::tr("写入剪贴板失败"));
                }
            }
            ShellMenuAction::MoveToBox { from, item, to } => {
                let path = match from {
                    None => self.desktop_items.get(item).map(|i| i.path.clone()),
                    Some(b) => self
                        .boxes
                        .get(b)
                        .and_then(|rt| rt.items.get(item))
                        .map(|i| i.path.clone()),
                };
                let Some(path) = path else {
                    return;
                };
                if to >= self.cfg.boxes.len() {
                    return;
                }
                if self.add_member(to, &path) {
                    self.persist();
                    self.toast_msg(crate::i18n::tr("已加入目标盒子（文件保持原位）"));
                } else {
                    self.toast_msg(crate::i18n::tr("该文件已在目标盒子中"));
                }
            }
            ShellMenuAction::Eject { box_idx, item } => {
                let Some(path) = self
                    .boxes
                    .get(box_idx)
                    .and_then(|rt| rt.items.get(item))
                    .map(|i| i.path.clone())
                else {
                    return;
                };
                // 移出只删引用，文件从未离开原位。
                if let Some(name) = path.file_name() {
                    self.record_manual_override(&path.with_file_name(name));
                }
                if self.remove_member(box_idx, &path) {
                    self.persist();
                    self.toast_msg(crate::i18n::tr("已移出盒子（文件仍在原位置）"));
                }
            }
            ShellMenuAction::SystemVerb { verb, path } => {
                let zh = crate::i18n::tr(if verb == "cut" { "剪切" } else { "删除" });
                log::info!("系统{zh}已执行，转入后台存在性确认: {}", path.display());
                // 不在这里用 Path::exists()：网络路径/卸载盘符会阻塞且会误判。
                // 交给探测线程确认「卷可用且路径不存在」后再清理引用。
                self.probe.confirm_now(vec![path.clone()]);
                self.toast_msg(crate::i18n::trf(
                    "系统{}已执行，文件消失后将自动清理盒子引用",
                    &[&zh],
                ));
            }
            ShellMenuAction::Delete { box_idx, item } => {
                let path = match box_idx {
                    None => self.desktop_items.get(item).map(|i| i.path.clone()),
                    Some(b) => self
                        .boxes
                        .get(b)
                        .and_then(|rt| rt.items.get(item))
                        .map(|i| i.path.clone()),
                };
                let Some(path) = path else {
                    return;
                };
                crate::platform::recycle::spawn_recycle(vec![path], self.sink.clone());
            }
            ShellMenuAction::Reveal(path) => {
                if let Err(e) = shell::reveal_in_explorer(&path) {
                    self.toast_msg(crate::i18n::trf("定位失败：{}", &[&e]));
                }
            }
            ShellMenuAction::SetSoftwareTag(path, filter) => {
                let key = crate::software::tag_key_of(&path);
                self.cfg.software_tags.insert(key.clone(), filter);
                crate::software::set_tag(key, filter);
                self.persist();
                self.refresh_all_boxes();
                self.refresh_launcher_categories();
                let label = filter.label();
                self.toast_msg(crate::i18n::trf("已标记为「{}」", &[&label]));
            }
            ShellMenuAction::ClearSoftwareTag(path) => {
                let key = crate::software::tag_key_of(&path);
                if self.cfg.software_tags.remove(&key).is_some() {
                    crate::software::clear_tag(&key);
                    self.persist();
                    self.refresh_all_boxes();
                    self.refresh_launcher_categories();
                    self.toast_msg(crate::i18n::tr("已恢复自动识别"));
                }
            }
        }
    }

    /// 进入图标名称行内编辑。
    fn begin_rename(&mut self, box_idx: Option<usize>, item: usize) {
        let meta = match box_idx {
            None => self.desktop_items.get(item),
            Some(i) => self.boxes.get(i).and_then(|b| b.items.get(item)),
        };
        let Some(meta) = meta else {
            return;
        };
        // 合成系统项（此电脑/回收站）没有真实文件名可改。
        if meta.is_system() {
            self.toast_msg(crate::i18n::trf(
                "「{}」是系统项，不能重命名",
                &[&meta.name],
            ));
            return;
        }
        self.text_sel.clear();
        self.name_edit = Some(NameEdit {
            target: match box_idx {
                None => LabelTarget::desktop(item),
                Some(i) => LabelTarget::in_box(i, item),
            },
            path: meta.path.clone(),
            text: rename_display_name(&meta.name).to_string(),
            focus: true,
        });
        self.begin_text_input();
    }

    /// 进入盒子标题行内编辑。
    fn begin_box_rename(&mut self, idx: usize) {
        let Some(b) = self.cfg.boxes.get(idx) else {
            return;
        };
        self.box_name_edit = Some(BoxNameEdit {
            idx,
            text: b.name.clone(),
            focus: true,
        });
        self.begin_text_input();
    }

    /// 绘制盒子标题行内编辑框：全选原标题、Enter 提交、Esc 取消、失焦提交。
    fn draw_box_name_editor(&mut self, ui: &mut egui::Ui, idx: usize, rect: Rect, k: f32) {
        let Some(mut edit) = self.box_name_edit.take() else {
            return;
        };
        if edit.idx != idx {
            self.box_name_edit = Some(edit);
            return;
        }
        let id = Id::unique(("box-name-edit", idx));
        // 白底深字：与系统桌面的重命名框观感一致，名字压在图标/壁纸上时更清楚。
        theme::paint_inline_edit_background(ui.painter(), rect);
        // 同文件名编辑：先把焦点写进 egui 内存，创建输入框的当帧就有光标。
        if edit.focus {
            ui.ctx().memory_mut(|m| m.request_focus(id));
        }
        let resp = ui
            .scope(|ui| {
                theme::apply_inline_edit_visuals(ui);
                ui.put(
                    rect,
                    egui::TextEdit::singleline(&mut edit.text)
                        .id(id)
                        .font(FontId::proportional(14.0 * k))
                        .text_color(theme::INLINE_EDIT_TEXT)
                        .frame(egui::Frame::NONE)
                        .desired_width(rect.width())
                        .margin(egui::vec2(2.0, 1.0)),
                )
            })
            .inner;
        if edit.focus {
            resp.request_focus();
            // 进入编辑时全选原标题，直接输入即可整体替换。
            if let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), id) {
                let end = edit.text.chars().count();
                state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(end),
                    )));
                state.store(ui.ctx(), id);
            }
            edit.focus = false;
        }
        if resp.clicked() && !resp.has_focus() {
            self.begin_text_input();
            resp.request_focus();
        }
        // 光标闪烁需要周期性重绘，否则会一直停在「灭」的相位。
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(500));
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if esc {
            self.end_text_input();
            self.toast_msg(crate::i18n::tr("已取消重命名"));
        } else if enter || resp.lost_focus() {
            self.end_text_input();
            self.commit_box_rename(idx, &edit.text);
        } else {
            self.box_name_edit = Some(edit);
        }
    }

    /// 提交盒子改名：只改显示名并立即写配置，绝不触发任何文件系统操作。
    fn commit_box_rename(&mut self, idx: usize, text: &str) {
        let name = match validate_box_name(text) {
            Ok(name) => name,
            Err(msg) => {
                self.toast_msg(crate::i18n::trf("重命名失败：{}", &[&msg]));
                // 保留编辑态，用户可以继续修改，不会无声失败。
                if let Some(b) = self.cfg.boxes.get(idx) {
                    self.box_name_edit = Some(BoxNameEdit {
                        idx,
                        text: text.to_string(),
                        focus: true,
                    });
                    let _ = b;
                }
                return;
            }
        };
        let duplicate = self
            .cfg
            .boxes
            .iter()
            .enumerate()
            .any(|(i, b)| i != idx && b.name == name);
        if let Some(b) = self.cfg.boxes.get_mut(idx) {
            b.name = name.clone();
        }
        self.persist();
        if duplicate {
            self.toast_msg(crate::i18n::trf(
                "已重命名为「{}」（存在同名盒子）",
                &[&name],
            ));
        } else {
            self.toast_msg(crate::i18n::trf("已重命名为「{}」", &[&name]));
        }
    }
    /// 绘制并处理名称行内编辑框（放在盒子绘制之后，保证盖住原标签的命中区）。
    fn draw_name_editor(&mut self, ui: &mut egui::Ui) {
        let Some(mut edit) = self.name_edit.take() else {
            self.name_edit_zone = None;
            return;
        };
        let Some(zone) = self.name_edit_zone else {
            // 目标本帧不可见（滚动出界/被筛选隐藏）：保留编辑状态，等它重新可见。
            self.name_edit = Some(edit);
            return;
        };
        let font = self.name_edit_font.clamp(8.0, 40.0);
        let font_id = FontId::proportional(font);
        let line_height =
            ui.fonts_mut(|f| f.row_height(&font_id)) + ui.spacing().extra_text_line_spacing;
        let width = zone.width().max(40.0);
        // 按当前文本实际换行后的行数决定框高（最多三行）。多行输入框默认按 4 行预留
        // 最小高度，框比它矮时文字会被压到框的下半部分；这里让行数与框高一致，
        // 文字才能在框内水平垂直都居中。
        let rows = ui
            .fonts_mut(|f| {
                f.layout_job(egui::text::LayoutJob::simple(
                    edit.text.clone(),
                    font_id.clone(),
                    theme::INLINE_EDIT_TEXT,
                    (width - 6.0).max(8.0),
                ))
            })
            .rows
            .len()
            .clamp(1, 3);
        let rect =
            Rect::from_min_size(zone.min, egui::vec2(width, line_height * rows as f32 + 2.0));
        // 白底深字：与系统桌面的重命名框观感一致，名字压在图标/壁纸上时更清楚。
        theme::paint_inline_edit_background(ui.painter(), rect);
        // 回车/取消必须在创建输入框之前读取：多行 TextEdit 会消费回车去插入换行。
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let id = Id::unique((
            "name-edit",
            match edit.target.box_idx {
                None => usize::MAX,
                Some(i) => i,
            },
            edit.target.item,
        ));
        // 先写焦点再创建输入框：否则本帧按「无焦点」绘制，插入光标要等下一次重绘才出现；
        // 覆盖层是事件驱动的，进入编辑后可能很久没有新事件，看起来就像没有光标。
        if edit.focus {
            ui.ctx().memory_mut(|m| m.request_focus(id));
        }
        let resp = ui
            .scope(|ui| {
                theme::apply_inline_edit_visuals(ui);
                ui.put(
                    rect,
                    egui::TextEdit::multiline(&mut edit.text)
                        .id(id)
                        .font(font_id)
                        .desired_rows(rows)
                        .text_color(theme::INLINE_EDIT_TEXT)
                        .align(egui::Align2::CENTER_CENTER)
                        .frame(egui::Frame::NONE)
                        .desired_width(rect.width())
                        .margin(egui::vec2(2.0, 1.0)),
                )
            })
            .inner;
        if edit.focus {
            resp.request_focus();
            // 进入编辑先选中文件名主体：文件的扩展名不选中，直接输入即改名而不会误删后缀；
            // 目录（以及没有扩展名的名字）仍整体选中。此前不设选区，光标默认落在末尾，
            // 输入会接在扩展名后面。
            let end = rename_selection_end_chars(&edit.text, edit.path.is_dir());
            if let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), id) {
                state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(end),
                    )));
                state.store(ui.ctx(), id);
            }
            edit.focus = false;
        }
        // 光标闪烁需要周期性重绘；不主动请求的话会一直停在「灭」的相位。
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(500));
        if resp.clicked() && !resp.has_focus() {
            // 程序化 request_focus 在个别环境下不生效，用户点进输入框时再兜底一次。
            self.begin_text_input();
            resp.request_focus();
        }
        // 单行 TextEdit 回车同帧失焦：has_focus / lost_focus 都要判断。
        if enter || (resp.lost_focus() && !esc) {
            self.end_text_input();
            self.commit_rename(edit);
        } else if esc {
            self.end_text_input();
            self.toast_msg(crate::i18n::tr("已取消重命名"));
        } else {
            self.name_edit = Some(edit);
        }
    }

    /// 提交重命名：真实文件/目录走 `fs::rename`，失败必须给出可见 toast。
    fn commit_rename(&mut self, edit: NameEdit) {
        let old_name = edit
            .path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let Some(parent) = edit.path.parent() else {
            self.toast_msg(crate::i18n::tr("重命名失败：无法确定所在目录"));
            return;
        };
        // 同目录兄弟名只用于纯函数判重；读目录失败时退回 fs::rename 的系统错误提示。
        let siblings: Vec<String> = std::fs::read_dir(parent)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| e.file_name().to_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        // 编辑框里隐藏了快捷方式的 .lnk：提交时补回，换行由多行输入框带入也一并去掉。
        let typed = rename_commit_name(&old_name, &edit.text);
        let new = match validate_rename(&old_name, &typed, &siblings) {
            Ok(None) => return,
            Ok(Some(new)) => new,
            Err(msg) => {
                self.toast_msg(crate::i18n::trf("重命名失败：{}", &[&msg]));
                return;
            }
        };
        let target = parent.join(&new);
        match std::fs::rename(&edit.path, &target) {
            Ok(()) => {
                self.after_rename(&edit.path, &target, &new);
                self.toast_msg(crate::i18n::trf("已重命名为「{}」", &[&new]));
            }
            Err(e) => {
                log::warn!(
                    "重命名失败 {} -> {}: {e}",
                    edit.path.display(),
                    target.display()
                );
                self.toast_msg(rename_failure_msg(&e));
            }
        }
    }

    /// 重命名成功后同步内存模型与缓存：路径、标签排版、图标纹理、手动覆盖记录。
    fn after_rename(&mut self, old: &Path, new_path: &Path, new_name: &str) {
        let old_name = old
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let update = |items: &mut Vec<ItemMeta>| {
            if let Some(item) = items.iter_mut().find(|i| i.path == *old) {
                item.path = new_path.to_path_buf();
                item.name = new_name.to_string();
            }
        };
        update(&mut self.desktop_items);
        update(&mut self.desktop_public);
        for rt in &mut self.boxes {
            update(&mut rt.items);
            // 名称变化可能影响扩展名判断，保守起见让筛选计数缓存失效。
            rt.items_rev = rt.items_rev.wrapping_add(1);
        }
        // 文件盒子在重命名后仍保持「类型连续」排序；其它盒子沿用自身排序规则。
        for (i, cfg) in self.cfg.boxes.iter().enumerate() {
            let Some(rt) = self.boxes.get_mut(i) else {
                continue;
            };
            if cfg.kind == BoxKind::Files {
                model::sort_items_grouped(&mut rt.items);
            } else if cfg.kind == BoxKind::Shortcuts {
                crate::software::sort_items(&mut rt.items);
            } else {
                model::sort_items(&mut rt.items, cfg.sort);
            }
            // 改名后成员顺序保持不变（手动记录随后会在下方同步为新路径）。
            model::apply_manual_order(&mut rt.items, &cfg.manual_order);
        }
        // 盒子成员是源路径引用：重命名后必须同步，否则引用会失效。
        let old_path_key = model::path_key(old);
        let new_path_raw = new_path.to_string_lossy().to_string();
        let mut members_changed = false;
        for b in &mut self.cfg.boxes {
            for m in &mut b.members {
                if model::path_key(Path::new(m)) == old_path_key {
                    *m = new_path_raw.clone();
                    members_changed = true;
                }
            }
            // 盒子手动顺序同样按路径保存，改名后同步，避免顺序键失效。
            for k in &mut b.manual_order {
                if model::path_key(Path::new(k)) == old_path_key {
                    *k = new_path_raw.clone();
                    members_changed = true;
                }
            }
        }
        if members_changed {
            self.persist();
        }
        // 旧路径的图标纹理与旧名称的换行测量缓存必须清掉，否则会残留旧名字纹理。
        self.textures.forget_path(old);
        self.label_cache.forget(&old_name);
        // 桌面手动覆盖记录按路径保存：重命名后同步到新路径，否则再次出现会被自动归类拉走。
        let old_key = old.to_string_lossy().to_string();
        if let Some(key) = self
            .cfg
            .desktop
            .manual_overrides
            .iter_mut()
            .find(|k| *k == &old_key)
        {
            *key = new_path.to_string_lossy().to_string();
            self.persist();
        }
        // 棋盘占位按 path_key 保存：重命名后同步键，否则该项会失去原格。
        let old_order_key = model::path_key(old);
        let new_order_key = model::path_key(new_path);
        let mut slot_changed = false;
        for slot in &mut self.cfg.desktop.slots {
            if slot.key == old_order_key {
                slot.key = new_order_key.clone();
                slot_changed = true;
            }
        }
        if slot_changed {
            self.persist();
        }
        // 桌面多选集合同样按 path_key 保存：重命名后同步，避免选区丢项。
        if self.desk_selected.remove(&old_order_key) {
            self.desk_selected.insert(new_order_key.clone());
        }
        if self.desk_anchor.as_deref() == Some(old_order_key.as_str()) {
            self.desk_anchor = Some(new_order_key);
        }
        self.text_sel.clear();
        // 兜底补扫一次，确保监听事件合并时不出现旧名残留。
        self.rescan_all();
    }

    /// 把当前名称选区矩形换算成屏幕物理像素交给键盘钩子，用于限定 Ctrl+C 拦截范围。
    /// 编辑态下不武装：此时 Ctrl+C 必须留给聚焦的文本框，不能走名称选区复制。
    fn sync_copy_region(&self) {
        let region = if !self.text_editing() && self.text_sel.has_selection() {
            self.text_sel.zone.map(|z| {
                let s = self.scale.max(1.0);
                let ox = self.overlay.x as f32;
                let oy = self.overlay.y as f32;
                (
                    (ox + z.min.x * s).floor() as i32,
                    (oy + z.min.y * s).floor() as i32,
                    (ox + z.max.x * s).ceil() as i32,
                    (oy + z.max.y * s).ceil() as i32,
                )
            })
        } else {
            None
        };
        crate::platform::key_hook::set_copy_region(region);
    }

    fn create_box(&mut self) {
        self.create_box_kind(BoxKind::Normal, None);
    }

    /// 切换盒子类型：只在普通 / 文件 / 目录之间切换，且现有成员必须全部符合目标类型，
    /// 否则不匹配的引用会被静默隐藏（看起来像丢文件），因此直接拒绝并提示。
    fn set_box_kind(&mut self, idx: usize, kind: BoxKind) {
        let Some(b) = self.cfg.boxes.get(idx) else {
            return;
        };
        if b.kind == kind
            || !matches!(
                b.kind,
                BoxKind::Normal | BoxKind::Files | BoxKind::Dirs | BoxKind::Shortcuts
            )
            || !matches!(
                kind,
                BoxKind::Normal | BoxKind::Files | BoxKind::Dirs | BoxKind::Shortcuts
            )
        {
            return;
        }
        let mismatch = box_kind_conflict(kind, &b.members);
        if mismatch {
            self.toast_msg(crate::i18n::tr(
                "盒子内有不符目标类型的条目，请先清理后再切换",
            ));
            return;
        }
        if let Some(b) = self.cfg.boxes.get_mut(idx) {
            b.kind = kind;
        }
        self.persist();
        self.toast_msg(crate::i18n::trf(
            "盒子类型已切换为{}",
            &[&box_kind_label(kind)],
        ));
    }

    fn create_box_kind(&mut self, kind: BoxKind, name: Option<&str>) {
        self.create_box_kind_at(kind, name, None);
    }

    /// 新建盒子并返回其下标。
    ///
    /// `anchor_px = Some((cx, cy))` 时把盒子中心对准落点（虚拟屏幕物理像素）并夹回所在屏
    /// 工作区，用于「拖到已占格 → 生成新盒子」；否则沿用光标所在屏右侧停靠。
    fn create_box_kind_at(
        &mut self,
        kind: BoxKind,
        name: Option<&str>,
        anchor_px: Option<(f32, f32)>,
    ) -> usize {
        let n = self.cfg.boxes.len();
        let (work, box_scale) = if let Some((cx, cy)) = anchor_px {
            (
                self.monitor_work_at(cx, cy),
                self.monitor_scale_at(cx, cy).max(1.0),
            )
        } else {
            // 新建盒子默认停靠到光标的当前屏右侧边栏（统一边距，纵向依次排布）。
            let area = desktop::cursor_work_area();
            (
                (area.x as f32, area.y as f32, area.w as f32, area.h as f32),
                self.monitor_scale_at((area.x + area.w / 2) as f32, (area.y + area.h / 2) as f32)
                    .max(1.0),
            )
        };
        let margin = 18.0 * box_scale;
        let gap = 14.0 * box_scale;
        let defaults = self.cfg.desktop.box_defaults.clone();
        let w =
            (defaults.w.max(240.0) * box_scale).min((work.2 - margin * 2.0).max(MIN_W * box_scale));
        let h =
            (defaults.h.max(160.0) * box_scale).min((work.3 - margin * 2.0).max(MIN_H * box_scale));
        let others: Vec<(f32, f32, f32, f32)> = self
            .cfg
            .boxes
            .iter()
            .map(|b| (b.x, b.y, b.w, b.h))
            .collect();
        let (mut x, mut y) = if let Some((cx, cy)) = anchor_px {
            (
                (cx - w * 0.5).clamp(work.0, (work.0 + work.2 - w).max(work.0)),
                (cy - h * 0.5).clamp(work.1, (work.1 + work.3 - h).max(work.1)),
            )
        } else {
            model::docked_box_pos(work, w, h, margin, gap, &others)
        };
        // 复用已有磁吸：让新盒子初始即与右侧边栏/相邻盒子对齐（落点新建不做磁吸，避免偏离落点）。
        if anchor_px.is_none() && self.cfg.desktop.snap_enabled {
            let out = model::snap_rect(
                x,
                y,
                w,
                h,
                work,
                &others,
                self.cfg.desktop.snap_threshold as f32,
            );
            x = out.x;
            y = out.y;
        }
        let id = util::gen_id("box-");
        self.cfg.boxes.push(BoxConfig {
            id,
            name: name
                .map(str::to_string)
                .unwrap_or_else(|| crate::i18n::trf("盒子 {}", &[&(n + 1)])),
            kind,
            x,
            y,
            w,
            h,
            color: defaults.color,
            alpha: defaults.alpha,
            view: self.cfg.desktop.default_box_view,
            ..Default::default()
        });
        self.boxes.push(BoxRuntime::empty());
        self.persist();
        self.toast_msg(crate::i18n::tr(
            "已新建盒子，把桌面图标拖进来即可收纳（文件保持原位）",
        ));
        n
    }

    fn delete_box(&mut self, idx: usize) {
        if idx >= self.cfg.boxes.len() || idx >= self.boxes.len() {
            return;
        }
        // 解散盒子只丢弃引用，文件从未被搬走，因此不做任何文件操作。
        self.boxes.remove(idx);
        self.cfg.boxes.remove(idx);
        self.persist();
        self.refresh_all_boxes();
        self.toast_msg(crate::i18n::tr(
            "盒子已解散（未删除任何文件，桌面已重新显示这些图标）",
        ));
    }

    /// 删除待办盒子：连同其全部待办事项一起清空，与「关闭（可重开）」是两条路径。
    fn delete_todo_box(&mut self, idx: usize) {
        if idx >= self.cfg.boxes.len() || idx >= self.boxes.len() {
            return;
        }
        let count = self.cfg.boxes.get(idx).map(|b| b.todos.len()).unwrap_or(0);
        self.boxes.remove(idx);
        self.cfg.boxes.remove(idx);
        self.persist();
        self.refresh_all_boxes();
        self.toast_msg(crate::i18n::trf(
            "待办盒子已删除，清空 {} 条事项",
            &[&count],
        ));
    }

    fn apply_actions(&mut self, actions: Vec<UiAction>) {
        // 打开动作在后台线程执行（见 [`spawn_open`]），失败信息在这里统一提示。
        let failures: Vec<String> = {
            let mut guard = OPEN_FAILURES.lock().unwrap_or_else(|p| p.into_inner());
            std::mem::take(&mut *guard)
        };
        for e in failures {
            self.toast_msg(crate::i18n::trf("打开失败：{}", &[&e]));
        }
        for action in actions {
            match action {
                UiAction::NewBoxKind(kind) => self.create_box_kind(kind, None),
                UiAction::SetBoxKind(idx, kind) => self.set_box_kind(idx, kind),
                UiAction::RenameBox(idx) => self.begin_box_rename(idx),
                UiAction::ColorBox(idx) => {
                    if let Some(b) = self.cfg.boxes.get(idx) {
                        self.modal = Modal::Color {
                            idx,
                            color: b.color,
                            alpha: b.alpha,
                            orig_color: b.color,
                            orig_alpha: b.alpha,
                        };
                    }
                }
                UiAction::ToggleCollapse(idx) => {
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        b.collapsed = !b.collapsed;
                    }
                    self.persist();
                }
                UiAction::ToggleLock(idx) => {
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        b.locked = !b.locked;
                    }
                    self.persist();
                }
                UiAction::CloseBox(idx) => {
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        b.closed = true;
                    }
                    self.persist();
                    self.rebuild_desktop();
                    self.toast_msg(crate::i18n::tr(
                        "盒子已关闭（内容与几何保留，可在设置页重新打开）",
                    ));
                }
                UiAction::ReopenBox(idx) => {
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        b.closed = false;
                    }
                    self.persist();
                    self.refresh_all_boxes();
                    self.toast_msg(crate::i18n::tr("盒子已重新打开"));
                }
                UiAction::AutoGroupAll => self.auto_group_all(),
                UiAction::ClearClipboard => {
                    let _ = self.store.send(StoreCmd::Clear);
                    self.query_clip_box();
                    self.toast_msg(crate::i18n::tr("剪贴板历史已清空"));
                }
                UiAction::ClipDelete(id) => {
                    let _ = self.store.send(StoreCmd::Delete(id));
                    self.query_clip_box();
                }
                UiAction::ClipSetPinned { id, pinned } => {
                    let _ = self.store.send(StoreCmd::SetPinned { id, pinned });
                    self.query_clip_box();
                }
                UiAction::ClipPaste(rec) => {
                    self.start_paste(rec, WindowRef::foreground_if_other());
                }
                UiAction::ClipTogglePause => {
                    let enabled = self.cfg.clipboard.enabled;
                    self.cfg.clipboard.enabled = !enabled;
                    self.apply_clipboard_state();
                    self.persist();
                    self.toast_msg(crate::i18n::tr(if enabled {
                        "已暂停剪贴板记录"
                    } else {
                        "已恢复剪贴板记录"
                    }));
                }
                UiAction::SetFileFilter(idx, filter) => {
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        if b.file_filter != filter {
                            b.file_filter = filter;
                            // 切换 tab 后回到顶部：旧偏移可能超出新分类的内容高度。
                            if let Some(rt) = self.boxes.get_mut(idx) {
                                rt.scroll = 0.0;
                            }
                            self.persist();
                        }
                    }
                }
                UiAction::SetSoftFilter(idx, filter) => {
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        if b.soft_filter != filter {
                            b.soft_filter = filter;
                            if let Some(rt) = self.boxes.get_mut(idx) {
                                rt.scroll = 0.0;
                            }
                            self.persist();
                        }
                    }
                }
                UiAction::SetBoxView(idx, view) => {
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        if b.view != view {
                            b.view = view;
                            if let Some(rt) = self.boxes.get_mut(idx) {
                                rt.scroll = 0.0;
                            }
                            self.persist();
                        }
                    }
                }
                UiAction::DissolveBox(idx) => {
                    if self.cfg.boxes.get(idx).is_some() {
                        self.modal = Modal::Confirmation(BoxConfirm::Dissolve { idx });
                    }
                }
                UiAction::DeleteTodoBox(idx) => {
                    let is_todo = self
                        .cfg
                        .boxes
                        .get(idx)
                        .is_some_and(|b| b.kind == BoxKind::Todo);
                    if is_todo {
                        self.modal = Modal::Confirmation(BoxConfirm::DeleteTodo { idx });
                    }
                }
                UiAction::PasteIntoBox(idx) => self.paste_into(Some(idx)),
                UiAction::NewFolderInBox(idx) => {
                    match crate::platform::shell_menu::create_new_folder() {
                        Ok(path) => {
                            let added = self.add_members(idx, std::slice::from_ref(&path));
                            log::info!(
                                "盒子菜单：新建文件夹 {} 加入盒子 #{idx} added={added}",
                                path.display()
                            );
                            self.ctx.request_repaint();
                        }
                        Err(e) => {
                            log::warn!("盒子菜单：新建文件夹失败: {e}");
                            self.toast_msg(crate::i18n::trf("新建文件夹失败：{}", &[&e]));
                        }
                    }
                }
                UiAction::NewTextInBox(idx) => {
                    match crate::platform::shell_menu::create_new_text_document() {
                        Ok(path) => {
                            let added = self.add_members(idx, std::slice::from_ref(&path));
                            log::info!(
                                "盒子菜单：新建文本文档 {} 加入盒子 #{idx} added={added}",
                                path.display()
                            );
                            self.ctx.request_repaint();
                        }
                        Err(e) => {
                            log::warn!("盒子菜单：新建文本文档失败: {e}");
                            self.toast_msg(crate::i18n::trf("新建文本文档失败：{}", &[&e]));
                        }
                    }
                }
                UiAction::PruneInvalid(idx) => {
                    let invalid = self
                        .boxes
                        .get(idx)
                        .map(|rt| rt.invalid.clone())
                        .unwrap_or_default();
                    if !invalid.is_empty() {
                        let keys: Vec<String> = invalid
                            .iter()
                            .map(|s| model::path_key(Path::new(s)))
                            .collect();
                        let mut removed = 0usize;
                        if let Some(b) = self.cfg.boxes.get_mut(idx) {
                            let before = b.members.len();
                            b.members.retain(|m| {
                                !keys.iter().any(|k| *k == model::path_key(Path::new(m)))
                            });
                            removed = before.saturating_sub(b.members.len());
                        }
                        log::info!("清理失效引用：盒子 {idx} 移除 {removed} 条成员");
                        self.persist();
                        self.refresh_all_boxes();
                        self.toast_msg(crate::i18n::trf("已清理 {} 条失效引用", &[&removed]));
                    }
                }
                UiAction::SetBoxSort(idx, mode) => {
                    let grouped = self
                        .cfg
                        .boxes
                        .get(idx)
                        .is_some_and(|b| b.kind == BoxKind::Files);
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        b.sort = mode;
                        // 切换排序即视为放弃手动顺序，避免旧键把新排序结果拉回原位。
                        b.manual_order.clear();
                    }
                    if let Some(rt) = self.boxes.get_mut(idx) {
                        if grouped {
                            model::sort_items_grouped(&mut rt.items);
                        } else {
                            model::sort_items(&mut rt.items, mode);
                        }
                    }
                    self.persist();
                }
                UiAction::SetDeskSort(mode) => {
                    self.cfg.desktop.sort = mode;
                    if self.cfg.desktop.board_placement {
                        // 占位是位置唯一来源：排序只影响「恢复自动排列」后的顺序。
                        self.toast_msg(crate::i18n::tr(
                            "已占位图标位置不变；恢复自动排列后按新排序",
                        ));
                    } else {
                        model::sort_items(&mut self.desktop_items, mode);
                    }
                    self.persist();
                }
                UiAction::RestoreAutoArrange => self.restore_auto_arrange(),
                UiAction::EnableBoardPlacement => self.enable_board_placement(),
                UiAction::SetOccupiedDropMode(mode) => {
                    self.cfg.desktop.drop_on_occupied = mode;
                    self.persist();
                    self.toast_msg(crate::i18n::trf("拖到已占格：{}", &[&mode.label()]));
                }
                UiAction::Open(path) => spawn_open(path),
                UiAction::PasteIntoDesktop => self.paste_into(None),
                UiAction::CopyClip(rec) => self.copy_record_back(rec),
                UiAction::BeginRename { box_idx, item } => {
                    // 多选态下不做单条行内重命名（与资源管理器一致）。
                    let blocked = match box_idx {
                        Some(idx) => self
                            .boxes
                            .get(idx)
                            .and_then(|rt| rt.items.get(item))
                            .map(|it| self.box_multi_selected(idx, &it.path))
                            .unwrap_or(false),
                        None => self
                            .desktop_items
                            .get(item)
                            .is_some_and(|it| self.desk_multi_selected(&it.path)),
                    };
                    if blocked {
                        self.toast_msg(crate::i18n::tr("多选状态下不支持行内重命名").to_string());
                    } else {
                        self.begin_rename(box_idx, item);
                    }
                }
                UiAction::ShowShellMenu {
                    box_idx,
                    item,
                    x,
                    y,
                } => self.open_shell_menu(box_idx, item, x, y),
                UiAction::ShellMenu(action) => self.handle_shell_menu(action),
                UiAction::NewClipBox => self.create_clip_box(),
                UiAction::NewTodoBox => self.create_todo_box(),
                UiAction::TodoAdd(idx, text) => {
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        b.todos.push(crate::config::TodoItem {
                            id: util::gen_id("todo-"),
                            text,
                            done: false,
                            ..Default::default()
                        });
                        self.persist();
                    }
                }
                UiAction::TodoToggle(idx, id) => {
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        if let Some(t) = b.todos.iter_mut().find(|t| t.id == id) {
                            t.done = !t.done;
                        }
                        self.persist();
                    }
                }
                UiAction::TodoMoveTop(idx, id) => {
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        if let Some(pos) = b.todos.iter().position(|t| t.id == id) {
                            let item = b.todos.remove(pos);
                            b.todos.insert(0, item);
                            b.todo_sort = TodoSort::Manual;
                        }
                        self.persist();
                    }
                }
                UiAction::TodoDelete(idx, id) => {
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        b.todos.retain(|t| t.id != id);
                        self.persist();
                    }
                }
                UiAction::TodoCommit(idx, id, text) => {
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        if let Some(t) = b.todos.iter_mut().find(|t| t.id == id) {
                            if text.trim().is_empty() {
                                b.todos.retain(|t| t.id != id);
                            } else {
                                t.text = text;
                            }
                        }
                        self.persist();
                    }
                }
                UiAction::GroupDelete(paths) => {
                    self.group_menu = None;
                    // 系统项（此电脑/回收站）是合成项，没有可回收的真实路径。
                    let movable: Vec<PathBuf> = paths
                        .iter()
                        .filter(|p| !ItemMeta::is_system_path(p))
                        .cloned()
                        .collect();
                    let skipped = paths.len() - movable.len();
                    if skipped > 0 {
                        self.toast_msg(crate::i18n::trf(
                            "{} 个系统项不能删除，已跳过",
                            &[&skipped],
                        ));
                    }
                    if !movable.is_empty() {
                        crate::platform::recycle::spawn_recycle(movable, self.sink.clone());
                    }
                }
                UiAction::GroupAddToBox { paths, to } => {
                    self.group_menu = None;
                    let movable: Vec<PathBuf> = paths
                        .iter()
                        .filter(|p| !ItemMeta::is_system_path(p))
                        .cloned()
                        .collect();
                    let skipped = paths.len() - movable.len();
                    let n = self.add_members(to, &movable);
                    if skipped > 0 {
                        self.toast_msg(crate::i18n::trf(
                            "已加入 {} 项；{} 个系统项未移动（文件保持原位）",
                            &[&n, &skipped],
                        ));
                    } else if n > 0 {
                        self.toast_msg(crate::i18n::trf(
                            "已加入 {} 项到目标盒子（文件保持原位）",
                            &[&n],
                        ));
                    }
                    if n > 0 {
                        self.clear_desk_selection("整组加入盒子");
                    }
                }
                UiAction::GroupCopyPaths(paths) => {
                    self.group_menu = None;
                    let text = paths
                        .iter()
                        .map(|p| p.to_string_lossy().to_string())
                        .collect::<Vec<_>>()
                        .join("\r\n");
                    if crate::platform::clipboard_native::write_text(&text, None) {
                        self.toast_msg(crate::i18n::trf("已复制 {} 条路径", &[&paths.len()]));
                    } else {
                        self.toast_msg(crate::i18n::tr("写入剪贴板失败").to_string());
                    }
                }
                UiAction::GroupEject { box_idx, paths } => {
                    self.group_menu = None;
                    let n = self.remove_members(box_idx, &paths);
                    if n > 0 {
                        self.toast_msg(crate::i18n::trf("已移出 {} 项（文件仍在原位置）", &[&n]));
                    }
                }
                UiAction::GroupMoveToBox { from, paths, to } => {
                    self.group_menu = None;
                    let n = self.add_members(to, &paths);
                    if n > 0 {
                        self.boxes[from].selected.clear();
                        self.boxes[from].focus = None;
                        self.boxes[from].anchor = None;
                        self.toast_msg(crate::i18n::trf(
                            "已移动 {} 项到目标盒子（文件保持原位）",
                            &[&n],
                        ));
                    }
                }
                UiAction::GroupAddClip(paths) => {
                    self.group_menu = None;
                    let text = paths
                        .iter()
                        .map(|p| p.to_string_lossy().to_string())
                        .collect::<Vec<_>>()
                        .join("\r\n");
                    if crate::platform::clipboard_native::write_text(&text, None) {
                        self.toast_msg(crate::i18n::trf(
                            "已加入 {} 条路径到剪贴板",
                            &[&paths.len()],
                        ));
                    } else {
                        self.toast_msg(crate::i18n::tr("写入剪贴板失败").to_string());
                    }
                }
                UiAction::Undo => self.undo_last(),
                UiAction::OpenSettings => self.open_settings(),
                UiAction::PetPickImage => {
                    if let Some(path) =
                        crate::platform::pet::pick_image_file(crate::i18n::tr("DeskNeat · 设置"))
                    {
                        self.cfg.pet.image = path.display().to_string();
                        self.pet.reset_load();
                        log::info!("已选择桌面宠物图片：{}", path.display());
                        self.persist();
                    }
                }
                UiAction::PetClearImage => {
                    if !self.cfg.pet.image.is_empty() {
                        self.cfg.pet.image.clear();
                        self.pet.reset_load();
                        self.persist();
                        log::info!("已清除桌面宠物图片");
                    }
                }
                UiAction::PetResetPosition => {
                    self.cfg.pet.x = None;
                    self.cfg.pet.y = None;
                    self.pet.reset_position();
                    self.persist();
                }
                UiAction::HideOverlay => self.set_overlay_visible(false),
                UiAction::Refresh => {
                    self.rescan_all();
                    self.toast_msg(crate::i18n::tr("已刷新桌面与盒子内容"));
                }
                UiAction::ClockSnap(anchor) => self.snap_clock_to(anchor),
            }
        }
    }
}

impl DeskApp {
    /// 点击/轻点一个真实条目：记录唯一选中项；预览已打开时跟随切换到新条目。
    fn select_item(&mut self, path: &Path, name: &str, modified: u64, anchor: Rect) {
        let same = self.sel_item.as_ref().is_some_and(|s| s.path == path);
        log::info!(
            "[preview] 选中 {}（之前同项={same}，格子 {:.0}x{:.0} @ {:.0},{:.0}，指针 {:?}，叠加层 {:?} 缩放 {:.2}）",
            path.display(),
            anchor.width(),
            anchor.height(),
            anchor.min.x,
            anchor.min.y,
            self.ctx.input(|i| i.pointer.interact_pos()),
            (self.overlay.x, self.overlay.y),
            self.scale
        );
        self.sel_item = Some(Selection {
            path: path.to_path_buf(),
            name: name.to_string(),
            modified,
            anchor,
        });
        if !same && self.preview.is_some() {
            log::info!("[preview] 选中项变化，预览跟随切换 {}", path.display());
            self.request_preview(path, name, modified, anchor);
        }
        // 选区变化立即同步给键盘钩子：等到帧末再同步会让「点选后马上按空格」的
        // 第一次按键落在旧 armed=false 上而被放行，表现为"偶发打不开预览"。
        self.sync_preview_hook();
    }

    /// 盒子当前筛选下的显示顺序（显示下标 → 真实下标）。
    fn box_filtered_indices(&self, idx: usize) -> Vec<usize> {
        match self.cfg.boxes.get(idx) {
            Some(b) if b.kind == BoxKind::Shortcuts => {
                crate::software::filtered_indices(&self.boxes[idx].items, b.soft_filter)
            }
            Some(b) => model::filtered_indices(&self.boxes[idx].items, b.file_filter),
            None => Vec::new(),
        }
    }

    /// 显示下标对应的格子矩形（列表为整行，网格为整格），已扣除滚动偏移。
    fn box_cell_rect(&self, idx: usize, display: usize) -> Rect {
        let rt = &self.boxes[idx];
        if rt.nav_view == BoxView::List {
            Rect::from_min_size(
                egui::pos2(
                    rt.nav_origin.x,
                    rt.nav_origin.y + display as f32 * rt.nav_row_h - rt.scroll,
                ),
                egui::vec2(rt.nav_list.width(), rt.nav_row_h),
            )
        } else {
            let cols = rt.nav_cols.max(1);
            let col = (display % cols) as f32;
            let row = (display / cols) as f32;
            Rect::from_min_size(
                egui::pos2(
                    rt.nav_origin.x + col * rt.nav_cell.x,
                    rt.nav_origin.y + row * rt.nav_cell.y - rt.scroll,
                ),
                rt.nav_cell,
            )
        }
    }

    /// 真实下标 → 当前筛选下的显示下标 → 预览锚点矩形。
    ///
    /// 盒子在筛选态/列表/缩略图视图下，格子序都是「显示序」；真实下标不能直接当格子序用。
    fn box_display_anchor(&self, idx: usize, real: usize) -> Option<Rect> {
        let filtered = self.box_filtered_indices(idx);
        let display = filtered.iter().position(|&r| r == real)?;
        Some(self.box_cell_rect(idx, display))
    }

    /// 点击条目：Ctrl 切换、Shift 区间、无修饰单选；并让其它盒子/桌面失去选区。
    fn apply_box_click(&mut self, idx: usize, _real: usize, path: &Path, mods: egui::Modifiers) {
        self.clear_box_selection_except(idx);
        self.focus_box = Some(idx);
        let key = model::path_key(path);
        if mods.shift {
            let filtered = self.box_filtered_indices(idx);
            let target = filtered
                .iter()
                .position(|&r| self.boxes[idx].items[r].path == *path);
            let anchor_key = self.boxes[idx].anchor.clone();
            let anchor_pos = anchor_key.and_then(|a| {
                filtered
                    .iter()
                    .position(|&r| model::path_key(&self.boxes[idx].items[r].path) == a)
            });
            match (target, anchor_pos) {
                (Some(t), Some(a)) => {
                    let (lo, hi) = model::range_endpoints(a, t);
                    let keys: Vec<String> = filtered[lo..=hi]
                        .iter()
                        .map(|&r| model::path_key(&self.boxes[idx].items[r].path))
                        .collect();
                    let rt = &mut self.boxes[idx];
                    rt.selected.clear();
                    rt.selected.extend(keys);
                    rt.focus = Some(key);
                }
                _ => {
                    let rt = &mut self.boxes[idx];
                    rt.selected.clear();
                    rt.selected.insert(key.clone());
                    rt.focus = Some(key.clone());
                    rt.anchor = Some(key);
                }
            }
        } else if mods.command {
            let rt = &mut self.boxes[idx];
            if !rt.selected.remove(&key) {
                rt.selected.insert(key.clone());
            }
            rt.focus = Some(key.clone());
            rt.anchor = Some(key);
        } else {
            let rt = &mut self.boxes[idx];
            rt.selected.clear();
            rt.selected.insert(key.clone());
            rt.focus = Some(key.clone());
            rt.anchor = Some(key);
        }
        // 空格预览只跟随“唯一选中项”：多选时解除接管，单选时同步 sel_item。
        self.sync_box_preview_after_select(idx);
    }

    /// 盒子选区变化后同步空格预览目标。
    ///
    /// 与桌面语义一致：只有「唯一且非系统」的选中项才可预览。不能在 Ctrl 取消某项、
    /// Shift 区间/框选留下多项时继续用“最后点击项”，否则空格会预览一个并未选中的文件。
    fn sync_box_preview_after_select(&mut self, idx: usize) {
        let sole = if idx < self.boxes.len() && self.boxes[idx].selected.len() == 1 {
            let rt = &self.boxes[idx];
            rt.items
                .iter()
                .position(|it| rt.selected.contains(&model::path_key(&it.path)))
        } else {
            None
        };
        if let Some(real) = sole {
            let item = self.boxes[idx].items[real].clone();
            if item.system.is_none() && !item.path.as_os_str().is_empty() {
                let display = self
                    .box_filtered_indices(idx)
                    .iter()
                    .position(|&r| r == real)
                    .unwrap_or(0);
                let anchor = self
                    .box_display_anchor(idx, real)
                    .unwrap_or_else(|| self.box_cell_rect(idx, display));
                self.select_item(&item.path, item.display_name(), item.modified, anchor);
                return;
            }
        }
        self.sel_item = None;
        self.sync_preview_hook();
    }

    /// 右键落在未选中条目：先把选区替换为这一条，再走单条原生菜单。
    fn apply_box_click_plain(&mut self, idx: usize, _real: usize, path: &Path) {
        self.clear_box_selection_except(idx);
        self.focus_box = Some(idx);
        let key = model::path_key(path);
        let rt = &mut self.boxes[idx];
        rt.selected.clear();
        rt.selected.insert(key.clone());
        rt.focus = Some(key.clone());
        rt.anchor = Some(key);
        // 右键同样会改变可见选区；同步预览目标，关闭菜单后空格才能对得上。
        self.sync_box_preview_after_select(idx);
    }

    /// 只清空除 `keep` 之外的盒子选区（点击另一个盒子/桌面时调用）。
    fn clear_box_selection_except(&mut self, keep: usize) {
        for (i, rt) in self.boxes.iter_mut().enumerate() {
            if i == keep {
                continue;
            }
            rt.selected.clear();
            rt.focus = None;
            rt.anchor = None;
        }
        self.marquee = None;
        // 盒子获得点击即退出桌面多选，避免两个选区同时高亮。
        self.clear_desk_selection("点击盒子条目");
    }

    /// 清空全部盒子选区（桌面空白点击、Esc、盒子空白点击）。
    fn clear_box_selection_all(&mut self) {
        for rt in self.boxes.iter_mut() {
            rt.selected.clear();
            rt.focus = None;
            rt.anchor = None;
        }
        self.focus_box = None;
        self.marquee = None;
    }

    /// 该路径是否属于当前多选（≥2 项）且被选中。
    fn box_multi_selected(&self, idx: usize, path: &Path) -> bool {
        let rt = &self.boxes[idx];
        rt.selected.len() > 1 && rt.selected.contains(&model::path_key(path))
    }

    /// 当前筛选内可见的选中项路径（多选菜单/整组拖动的动作范围）。
    fn visible_selected_paths(&self, idx: usize) -> Vec<PathBuf> {
        let filtered = self.box_filtered_indices(idx);
        filtered
            .iter()
            .filter(|&&r| {
                self.boxes[idx]
                    .selected
                    .contains(&model::path_key(&self.boxes[idx].items[r].path))
            })
            .map(|&r| self.boxes[idx].items[r].path.clone())
            .collect()
    }

    /// 方向键导航：移动焦点，Shift 时按锚点扩展区间；滚动只做最小位移。
    fn handle_nav_key(&mut self, dir: model::NavDir, extend: bool) {
        // 盒子有焦点时只动盒子选区，否则动桌面选区；两个容器互不越界。
        if self.focus_box.is_none() {
            self.handle_desk_nav_key(dir, extend);
            return;
        }
        let Some(idx) = self.focus_box else {
            return;
        };
        if idx >= self.boxes.len() {
            return;
        }
        if let Some(b) = self.cfg.boxes.get(idx) {
            if b.closed || b.collapsed {
                return;
            }
        }
        log::debug!(
            "[nav] 方向键 dir={:?} extend={} focus={:?} anchor={:?} sel={}",
            dir,
            extend,
            self.boxes[idx].focus,
            self.boxes[idx].anchor,
            self.boxes[idx].selected.len()
        );
        let filtered = self.box_filtered_indices(idx);
        if filtered.is_empty() {
            return;
        }
        let len = filtered.len();
        let cols = if self.boxes[idx].nav_view == BoxView::List {
            1
        } else {
            self.boxes[idx].nav_cols.max(1)
        };
        let current = self.boxes[idx]
            .focus
            .as_ref()
            .and_then(|k| {
                filtered
                    .iter()
                    .position(|&r| model::path_key(&self.boxes[idx].items[r].path) == *k)
            })
            .unwrap_or(0);
        let target = model::nav_target(dir, cols, len, current);
        let real = filtered[target];
        let key = model::path_key(&self.boxes[idx].items[real].path);
        if extend {
            let anchor = self.boxes[idx]
                .anchor
                .as_ref()
                .and_then(|a| {
                    filtered
                        .iter()
                        .position(|&r| model::path_key(&self.boxes[idx].items[r].path) == *a)
                })
                .unwrap_or(current);
            let (lo, hi) = model::range_endpoints(anchor, target);
            let keys: Vec<String> = filtered[lo..=hi]
                .iter()
                .map(|&r| model::path_key(&self.boxes[idx].items[r].path))
                .collect();
            let rt = &mut self.boxes[idx];
            rt.selected.clear();
            rt.selected.extend(keys);
            rt.focus = Some(key.clone());
            if rt.anchor.is_none() {
                rt.anchor = Some(key);
            }
        } else {
            let rt = &mut self.boxes[idx];
            rt.selected.clear();
            rt.selected.insert(key.clone());
            rt.focus = Some(key.clone());
            rt.anchor = Some(key);
        }
        self.focus_box = Some(idx);
        // 把焦点格子滚进可视区（只移动最小距离，不做居中）。
        let cell = self.box_cell_rect(idx, target);
        let rt = &mut self.boxes[idx];
        if cell.min.y < rt.nav_list.top() {
            rt.scroll = (rt.scroll - (rt.nav_list.top() - cell.min.y)).max(0.0);
        } else if cell.max.y > rt.nav_list.bottom() {
            rt.scroll += cell.max.y - rt.nav_list.bottom();
        }
        // Shift 扩展后可能是多选：交给统一同步，多选时不得保留单一预览目标。
        self.sync_box_preview_after_select(idx);
        self.ctx.request_repaint();
    }

    /// 桌面方向键：按实际格子几何移动单选，只与同一显示器、同一排/同一列的
    /// 最近条目交换位置；到边界或该方向没有邻居时原地不动（夹住，不换行、不跨屏）。
    ///
    /// 没有当前选中项时落到视觉第一项；Shift 不扩展桌面选区（桌面没有独立的
    /// “焦点端”，这里保持单选移动；盒子内仍沿用原有的 Shift 区间扩展）。
    fn handle_desk_nav_key(&mut self, dir: model::NavDir, extend: bool) {
        let (cells, item_cell) = self.desktop_layout();
        // (条目下标, 显示器, 列, 行)
        let mut visible: Vec<(usize, usize, usize, usize)> = Vec::new();
        for (i, ci) in item_cell.iter().enumerate() {
            let Some(c) = ci.and_then(|ci| cells.get(ci)) else {
                continue;
            };
            visible.push((i, c.monitor, c.col, c.row));
        }
        if visible.is_empty() {
            return;
        }
        let current = if self.desk_selected.len() == 1 {
            self.desk_selected
                .iter()
                .next()
                .and_then(|k| {
                    self.desktop_items
                        .iter()
                        .position(|it| model::path_key(&it.path) == *k)
                })
        } else {
            self.desk_anchor.as_ref().and_then(|k| {
                self.desktop_items
                    .iter()
                    .position(|it| model::path_key(&it.path) == *k)
            })
        }
        .or_else(|| {
            self.sel_item.as_ref().and_then(|s| {
                self.desktop_items
                    .iter()
                    .position(|it| it.path == s.path)
            })
        });
        // 无选中项时，任意方向先落到视觉第一项（先显示器，再列，再行），
        // 避免左/右方向在单列桌面上「一开始就判定边界」而选不中任何条目。
        let current_pos = current.and_then(|i| visible.iter().find(|v| v.0 == i).copied());
        let target = match current_pos {
            None => visible
                .iter()
                .copied()
                .min_by_key(|v| (v.1, v.2, v.3))
                .map(|v| v.0),
            Some((_, m, c, r)) => visible
                .iter()
                .copied()
                .filter(|v| v.1 == m)
                .filter(|v| match dir {
                    model::NavDir::Right => v.2 > c && v.3 == r,
                    model::NavDir::Left => v.2 < c && v.3 == r,
                    model::NavDir::Down => v.3 > r && v.2 == c,
                    model::NavDir::Up => v.3 < r && v.2 == c,
                })
                .min_by_key(|v| match dir {
                    model::NavDir::Right => v.2 - c,
                    model::NavDir::Left => c - v.2,
                    model::NavDir::Down => v.3 - r,
                    model::NavDir::Up => r - v.3,
                })
                .map(|v| v.0),
        };
        let Some(target) = target else {
            log::debug!("[nav] 桌面方向键 {dir:?} 已到边界，保持选中（extend={extend}）");
            return;
        };
        let name = self
            .desktop_items
            .get(target)
            .map(|it| it.display_name())
            .unwrap_or("");
        log::info!(
            "[nav] 桌面方向键 {dir:?} → {name}（container=desktop extend={extend}）"
        );
        // 与鼠标单击共用同一条单选路径：更新 desk_selected / anchor / sel_item，
        // 并同步预览目标；不会触发打开或预览。
        self.apply_desk_click(target, egui::Modifiers::default());
    }

    /// Ctrl+A：选中聚焦盒子当前筛选内的全部条目。
    fn handle_select_all_in_box(&mut self) {
        let Some(idx) = self.focus_box else {
            return;
        };
        if idx >= self.boxes.len() {
            return;
        }
        // 盒子上下文的全选：退出桌面多选，避免两个选区同时存在。
        self.clear_desk_selection("盒子 Ctrl+A");
        let filtered = self.box_filtered_indices(idx);
        if filtered.is_empty() {
            return;
        }
        let keys: Vec<String> = filtered
            .iter()
            .map(|&r| model::path_key(&self.boxes[idx].items[r].path))
            .collect();
        let first_key = filtered
            .first()
            .map(|&r| model::path_key(&self.boxes[idx].items[r].path));
        let rt = &mut self.boxes[idx];
        rt.selected.clear();
        rt.selected.extend(keys);
        if rt.focus.is_none() {
            rt.focus = first_key;
        }
        // Ctrl+A 是多选语义：仅剩一条时仍允许预览。
        self.sync_box_preview_after_select(idx);
        self.ctx.request_repaint();
    }

    /// Ctrl+A：桌面上下文全选（盒子无焦点时由键盘钩子转交）。
    fn handle_select_all_desktop(&mut self) {
        if self.desktop_items.is_empty() {
            return;
        }
        self.clear_box_selection_all();
        self.desk_selected = self
            .desktop_items
            .iter()
            .map(|item| model::path_key(&item.path))
            .collect();
        self.desk_anchor = self
            .desktop_items
            .first()
            .map(|item| model::path_key(&item.path));
        self.desk_multi_logged = false;
        self.sel_item = None;
        self.sync_preview_hook();
        let n = self.desk_selected.len();
        log::info!("[select] 桌面 Ctrl+A 全选：{n} 项（多选不预览）");
        self.ctx.request_repaint();
    }

    /// 桌面条目的视觉顺序（列优先：同列自上而下，再自左向右）。
    fn desktop_visual_order(
        &self,
        cells: &[model::DesktopCell],
        item_cell: &[Option<usize>],
    ) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.desktop_items.len())
            .filter(|i| item_cell.get(*i).copied().flatten().is_some())
            .collect();
        order.sort_by_key(|&i| {
            item_cell[i]
                .and_then(|ci| cells.get(ci))
                .map(|c| (c.monitor, c.col, c.row))
                .unwrap_or((usize::MAX, 0, 0))
        });
        order
    }

    /// 清除桌面选区（不触碰盒子选区）。
    fn clear_desk_selection(&mut self, reason: &str) {
        if self.desk_selected.is_empty()
            && self.desk_anchor.is_none()
            && self.desk_marquee.is_none()
        {
            return;
        }
        let n = self.desk_selected.len();
        self.desk_selected.clear();
        self.desk_anchor = None;
        self.desk_marquee = None;
        self.desk_multi_logged = false;
        log::info!("[select] 清空桌面选区（{reason}，原有 {n} 项）");
    }

    /// 条目是否属于「桌面多选」整组（用于整组右键与整组拖动）。
    fn desk_multi_selected(&self, path: &Path) -> bool {
        self.desk_selected.len() > 1 && self.desk_selected.contains(&model::path_key(path))
    }

    /// 当前桌面选区内的真实路径（按视觉顺序排列）。
    fn desktop_selected_paths(&self) -> Vec<PathBuf> {
        let (cells, item_cell) = self.desktop_layout();
        self.desktop_visual_order(&cells, &item_cell)
            .into_iter()
            .filter(|&i| {
                self.desktop_items
                    .get(i)
                    .is_some_and(|it| self.desk_selected.contains(&model::path_key(&it.path)))
            })
            .filter_map(|i| self.desktop_items.get(i).map(|it| it.path.clone()))
            .collect()
    }

    /// 某个桌面条目所在格子的逻辑矩形（预览面板就近弹出用）。
    fn desktop_anchor_rect(&self, index: usize) -> Option<Rect> {
        let (cells, item_cell) = self.desktop_layout();
        let ci = item_cell.get(index).copied().flatten()?;
        cells.get(ci).map(desktop_cell_rect)
    }

    /// 桌面普通单选：清空后只选该条；系统项不设置预览目标。
    fn apply_desk_click_plain(&mut self, index: usize) {
        let Some(item) = self.desktop_items.get(index).cloned() else {
            return;
        };
        let key = model::path_key(&item.path);
        self.desk_selected.clear();
        self.desk_selected.insert(key.clone());
        self.desk_anchor = Some(key);
        self.desk_multi_logged = false;
        if item.is_system() {
            self.sel_item = None;
            self.sync_preview_hook();
            log::info!("[select] 桌面单选（系统项）：{}", item.display_name());
            return;
        }
        let anchor = self.desktop_anchor_rect(index).unwrap_or(Rect::NOTHING);
        self.select_item(&item.path, item.display_name(), item.modified, anchor);
        log::info!("[select] 桌面单选：{}", item.display_name());
    }

    /// 桌面点击 + 修饰键：单选 / Ctrl 切换 / Shift 区间。
    fn apply_desk_click(&mut self, index: usize, mods: egui::Modifiers) {
        let Some(item) = self.desktop_items.get(index).cloned() else {
            return;
        };
        let key = model::path_key(&item.path);
        let (cells, item_cell) = self.desktop_layout();
        let order = self.desktop_visual_order(&cells, &item_cell);
        if mods.shift {
            if let Some(anchor) = self.desk_anchor.clone() {
                let apos = order
                    .iter()
                    .position(|&i| model::path_key(&self.desktop_items[i].path) == anchor);
                let tpos = order.iter().position(|&i| i == index);
                if let (Some(a), Some(t)) = (apos, tpos) {
                    let (lo, hi) = model::range_endpoints(a, t);
                    self.desk_selected.clear();
                    for &i in &order[lo..=hi] {
                        self.desk_selected
                            .insert(model::path_key(&self.desktop_items[i].path));
                    }
                    self.desk_multi_logged = false;
                    log::info!(
                        "[select] 桌面 Shift 区间：锚点 {} ↔ 目标 {}，共 {} 项",
                        anchor,
                        key,
                        self.desk_selected.len()
                    );
                    self.sync_desk_preview_after_select();
                    return;
                }
            }
            // 无有效锚点：退化为普通单选。
        }
        if mods.command {
            let removed = self.desk_selected.remove(&key);
            if !removed {
                self.desk_selected.insert(key.clone());
            }
            self.desk_anchor = Some(key);
            self.desk_multi_logged = false;
            log::info!(
                "[select] 桌面 Ctrl 切换：{} → {} 项",
                if removed { "取消" } else { "选中" },
                self.desk_selected.len()
            );
        } else {
            self.desk_selected.clear();
            self.desk_selected.insert(key.clone());
            self.desk_anchor = Some(key);
            self.desk_multi_logged = false;
            log::info!("[select] 桌面单选：{}", item.display_name());
        }
        self.sync_desk_preview_after_select();
    }

    /// 桌面选区变化后同步空格预览目标：只有「唯一且非系统」的选中项才可预览。
    fn sync_desk_preview_after_select(&mut self) {
        let n = self.desk_selected.len();
        if n == 1 {
            let hit = self
                .desktop_items
                .iter()
                .position(|it| self.desk_selected.contains(&model::path_key(&it.path)));
            if let Some(index) = hit {
                let item = self.desktop_items[index].clone();
                if !item.is_system() {
                    let anchor = self.desktop_anchor_rect(index).unwrap_or(Rect::NOTHING);
                    self.select_item(&item.path, item.display_name(), item.modified, anchor);
                    return;
                }
            }
            self.sel_item = None;
            self.sync_preview_hook();
            log::info!("[preview] 桌面选中系统项，空格不预览");
        } else {
            self.sel_item = None;
            self.sync_preview_hook();
            if n > 1 && !self.desk_multi_logged {
                self.desk_multi_logged = true;
                log::info!("[preview] 桌面多选 {n} 项，空格不预览");
            }
        }
        self.ctx.request_repaint();
    }

    /// 桌面框选提交：命中格子内的图标全部进入选区。
    fn commit_desk_marquee(&mut self, m: DeskMarquee) {
        let rect = Rect::from_two_pos(m.start, m.current);
        let (cells, item_cell) = self.desktop_layout();
        let mut entries: Vec<(usize, model::RectF)> = Vec::new();
        for (i, ci) in item_cell.iter().enumerate() {
            let Some(c) = ci.and_then(|ci| cells.get(ci)) else {
                continue;
            };
            let r = desktop_cell_rect(c);
            entries.push((i, (r.min.x, r.min.y, r.width(), r.height())));
        }
        let hits = model::marquee_hits(
            &entries,
            (rect.min.x, rect.min.y, rect.width(), rect.height()),
        );
        if !m.additive {
            self.desk_selected.clear();
        }
        let before = self.desk_selected.len();
        for &i in &hits {
            if let Some(item) = self.desktop_items.get(i) {
                self.desk_selected.insert(model::path_key(&item.path));
            }
        }
        if let Some(&first) = hits.first() {
            if let Some(item) = self.desktop_items.get(first) {
                self.desk_anchor = Some(model::path_key(&item.path));
            }
        } else if !m.additive {
            self.desk_anchor = None;
        }
        self.desk_multi_logged = false;
        log::info!(
            "[select] 桌面框选完成：additive={} 命中 {} 项，选区 {} 项（原 {before}）",
            m.additive,
            hits.len(),
            self.desk_selected.len()
        );
        if hits.is_empty() && !m.additive {
            self.sel_item = None;
            self.sync_preview_hook();
        } else {
            self.sync_desk_preview_after_select();
        }
    }

    /// 扫描/清理后剔除已消失条目的桌面选区。
    fn prune_desk_selection(&mut self) {
        if self.desk_selected.is_empty() {
            return;
        }
        let keys: HashSet<String> = self
            .desktop_items
            .iter()
            .map(|item| model::path_key(&item.path))
            .collect();
        let before = self.desk_selected.len();
        self.desk_selected.retain(|k| keys.contains(k));
        if self.desk_anchor.as_ref().is_some_and(|k| !keys.contains(k)) {
            self.desk_anchor = None;
        }
        if self.desk_selected.len() != before {
            log::info!(
                "[select] 桌面选区随扫描清理：{} → {} 项",
                before,
                self.desk_selected.len()
            );
            if self.desk_selected.is_empty() {
                self.desk_anchor = None;
            }
        }
    }

    /// 桌面多选整组拖动：以拖动起点为锚点做「整组平移」。
    ///
    /// 选择整组平移而不是「按落点依次填充空位」：用户框选后拖动的是一块图形，
    /// 保持相对位置最符合直觉；目标区域若与未选中的图标冲突，宁可整体取消并提示，
    /// 也不覆盖或挤走别人的位置。系统项也参与平移（它同样有棋盘槽位）。
    fn move_desktop_group(&mut self, pos: Pos2, paths: &[PathBuf], anchor: &Path) {
        if paths.is_empty() {
            return;
        }
        if !self.cfg.desktop.board_placement {
            if !self.snapshot_current_layout() {
                self.toast_msg(crate::i18n::tr("棋盘布局尚未就绪，整组移动已取消"));
                return;
            }
        } else {
            self.sync_desktop_board();
        }
        let cells = self.desktop_cell_layout();
        let Some(target_ci) = cell_index_exact_at(&cells, pos) else {
            self.toast_msg(crate::i18n::tr("未落在桌面格子上，整组移动已取消"));
            log::info!("[drag] 桌面整组移动取消：落点不在格子上");
            return;
        };
        let (_, item_cell) = self.desktop_layout();
        let Some(anchor_item) = self.desktop_items.iter().position(|it| it.path == *anchor) else {
            return;
        };
        let Some(anchor_ci) = item_cell.get(anchor_item).copied().flatten() else {
            return;
        };
        let (Some(from), Some(to)) = (cells.get(anchor_ci), cells.get(target_ci)) else {
            return;
        };
        if from.monitor != to.monitor {
            self.toast_msg(crate::i18n::tr("跨屏整组移动暂不支持"));
            log::info!("[drag] 桌面整组移动取消：跨屏");
            return;
        }
        let dcol = to.col as isize - from.col as isize;
        let drow = to.row as isize - from.row as isize;
        if dcol == 0 && drow == 0 {
            return;
        }
        let sel: Vec<usize> = self
            .desktop_items
            .iter()
            .enumerate()
            .filter(|(_, it)| self.desk_selected.contains(&model::path_key(&it.path)))
            .map(|(i, _)| i)
            .collect();
        if sel.len() < 2 {
            return;
        }
        let mut lookup: HashMap<(usize, usize, usize), usize> = HashMap::new();
        for (ci, c) in cells.iter().enumerate() {
            lookup.insert((c.monitor, c.col, c.row), ci);
        }
        let mut occupied: HashMap<usize, usize> = HashMap::new();
        for (i, ci) in item_cell.iter().enumerate() {
            if let Some(ci) = ci {
                occupied.insert(*ci, i);
            }
        }
        let mut targets: Vec<(usize, usize)> = Vec::with_capacity(sel.len());
        for &i in &sel {
            let Some(ci) = item_cell.get(i).copied().flatten() else {
                continue;
            };
            let c = cells[ci];
            let ncol = c.col as isize + dcol;
            let nrow = c.row as isize + drow;
            let Some(&nci) = lookup.get(&(c.monitor, ncol.max(0) as usize, nrow.max(0) as usize))
            else {
                self.toast_msg(crate::i18n::tr("整组超出棋盘边界，已取消移动"));
                log::info!("[drag] 桌面整组移动取消：越界");
                return;
            };
            if ncol < 0 || nrow < 0 {
                self.toast_msg(crate::i18n::tr("整组超出棋盘边界，已取消移动"));
                log::info!("[drag] 桌面整组移动取消：越界");
                return;
            }
            if let Some(&occ) = occupied.get(&nci) {
                if !sel.contains(&occ) {
                    self.toast_msg(crate::i18n::tr("目标区域已被占用，整组未移动"));
                    log::info!(
                        "[drag] 桌面整组移动取消：目标格被 {} 占用",
                        self.desktop_items[occ].path.display()
                    );
                    return;
                }
            }
            targets.push((i, nci));
        }
        for (i, nci) in &targets {
            let c = cells[*nci];
            let path = self.desktop_items[*i].path.clone();
            self.set_desktop_slot(&path, &c);
        }
        self.persist();
        log::info!(
            "[drag] 桌面整组移动：{} 项，delta=({dcol},{drow})，锚点 {} → 格 {}",
            targets.len(),
            anchor.display(),
            target_ci
        );
        self.toast_msg(crate::i18n::trf("已整体移动 {} 项", &[&targets.len()]));
        self.ctx.request_repaint();
    }

    /// 批量加入盒子：成员真实搬进盒子文件夹（2-A）。
    fn add_members(&mut self, idx: usize, paths: &[PathBuf]) -> usize {
        let Some((bname, bid)) = self
            .cfg
            .boxes
            .get(idx)
            .map(|b| (b.name.clone(), b.id.clone()))
        else {
            return 0;
        };
        let desktop = util::user_desktop_dir();
        let mut moved: Vec<(String, String)> = Vec::new();
        for path in paths {
            match crate::boxstore::move_into_box(&bname, &bid, path, &desktop) {
                Ok(target) => moved.push((
                    model::path_key(path),
                    target.to_string_lossy().to_string(),
                )),
                Err(e) => {
                    log::warn!("{e}");
                    self.toast = Some((e, f64::INFINITY));
                }
            }
        }
        let mut added = 0usize;
        for (i, b) in self.cfg.boxes.iter_mut().enumerate() {
            if i == idx {
                for (_, raw) in &moved {
                    let key = model::path_key(Path::new(raw));
                    if !b
                        .members
                        .iter()
                        .any(|m| model::path_key(Path::new(m)) == key)
                    {
                        b.members.push(raw.clone());
                        added += 1;
                    }
                }
            } else {
                let hit = |k: &str| {
                    moved
                        .iter()
                        .any(|(old, raw)| k == old || k == model::path_key(Path::new(raw)))
                };
                b.members.retain(|m| !hit(&model::path_key(Path::new(m))));
                b.manual_order.retain(|k| !hit(k));
            }
        }
        if added > 0 {
            self.refresh_all_boxes();
            self.persist();
        }
        added
    }

    /// 批量移出盒子：成员搬回桌面根目录（2-A）。
    fn remove_members(&mut self, idx: usize, paths: &[PathBuf]) -> usize {
        let Some((bname, bid)) = self
            .cfg
            .boxes
            .get(idx)
            .map(|b| (b.name.clone(), b.id.clone()))
        else {
            return 0;
        };
        let desktop = util::user_desktop_dir();
        let mut keys: HashSet<String> = HashSet::new();
        for path in paths {
            match crate::boxstore::move_out_of_box(&bname, &bid, path, &desktop) {
                Ok(_) => {
                    keys.insert(model::path_key(path));
                }
                Err(e) => {
                    log::warn!("{e}");
                    self.toast = Some((e, f64::INFINITY));
                }
            }
        }
        let Some(b) = self.cfg.boxes.get_mut(idx) else {
            return 0;
        };
        let before = b.members.len();
        b.members
            .retain(|m| !keys.contains(&model::path_key(Path::new(m))));
        b.manual_order.retain(|k| !keys.contains(k));
        let removed = before.saturating_sub(b.members.len());
        if removed > 0 {
            self.boxes[idx].selected.clear();
            self.boxes[idx].focus = None;
            self.boxes[idx].anchor = None;
            self.persist();
            self.refresh_all_boxes();
        }
        removed
    }

    /// 清理这些路径在所有盒子里的引用，并同步移出桌面网格/扫描缓存。
    /// 返回真正移除的引用条数。
    fn purge_keys(&mut self, keys: &HashSet<String>, reason: &str) -> usize {
        let mut removed = 0usize;
        let mut box_order_changed = false;
        for b in self.cfg.boxes.iter_mut() {
            let before = b.members.len();
            b.members
                .retain(|m| !keys.contains(&model::path_key(Path::new(m))));
            removed += before.saturating_sub(b.members.len());
            let order_before = b.manual_order.len();
            b.manual_order.retain(|k| !keys.contains(k));
            box_order_changed |= order_before != b.manual_order.len();
        }
        // 失效路径同步移出棋盘占位，释放格子；避免留下永远匹配不到的死键。
        let slot_before = self.cfg.desktop.slots.len();
        self.cfg.desktop.slots.retain(|s| !keys.contains(&s.key));
        let order_changed = slot_before != self.cfg.desktop.slots.len() || box_order_changed;
        // 当前选中项若被清理，立即解除预览接管：否则空格会被钩子吞掉却无目标可预览。
        if self
            .sel_item
            .as_ref()
            .is_some_and(|sel| keys.contains(&model::path_key(&sel.path)))
        {
            self.sel_item = None;
            self.close_preview("选中项已失效");
            self.sync_preview_hook();
            log::info!("[preview] 选中项已被清理，已解除预览接管");
        }
        // 桌面多选中被清理的条目同步移出选区，避免整组动作作用到不存在的路径。
        self.desk_selected.retain(|k| !keys.contains(k));
        if self.desk_anchor.as_ref().is_some_and(|k| keys.contains(k)) {
            self.desk_anchor = None;
        }
        if removed == 0 {
            if order_changed {
                self.persist();
            }
            return 0;
        }
        // 桌面网格与扫描缓存同帧移除，避免「盒子没了但桌面还在」。
        self.desktop_user
            .retain(|i| !keys.contains(&model::path_key(&i.path)));
        self.desktop_public
            .retain(|i| !keys.contains(&model::path_key(&i.path)));
        self.desktop_user_paths
            .retain(|p| !keys.contains(&model::path_key(p)));
        self.desktop_public_paths
            .retain(|p| !keys.contains(&model::path_key(p)));
        for rt in self.boxes.iter_mut() {
            rt.selected.retain(|k| !keys.contains(k));
            if rt.focus.as_ref().is_some_and(|k| keys.contains(k)) {
                rt.focus = None;
            }
            if rt.anchor.as_ref().is_some_and(|k| keys.contains(k)) {
                rt.anchor = None;
            }
        }
        log::info!("{reason}：清理 {removed} 条盒子引用（桌面网格同步移除）");
        self.persist();
        self.refresh_all_boxes();
        self.toast_msg(crate::i18n::trf(
            "已清理 {} 条失效引用（{}）",
            &[&removed, &crate::i18n::tr(reason)],
        ));
        removed
    }

    fn purge_paths(&mut self, paths: &[PathBuf], reason: &str) -> usize {
        if paths.is_empty() {
            return 0;
        }
        let keys: HashSet<String> = paths.iter().map(|p| model::path_key(p)).collect();
        self.purge_keys(&keys, reason)
    }

    /// 文件被真正移动后，把盒子成员引用同步到新路径，避免留下失效引用。
    fn retarget_members(&mut self, from: &Path, to: &Path) {
        let from_key = model::path_key(from);
        let to_key = model::path_key(to);
        if from_key == to_key {
            return;
        }
        let to_raw = to.to_string_lossy().to_string();
        let mut changed = false;
        for b in self.cfg.boxes.iter_mut() {
            for member in b.members.iter_mut() {
                if model::path_key(Path::new(member)) == from_key {
                    *member = to_raw.clone();
                    changed = true;
                }
            }
            for key in b.manual_order.iter_mut() {
                if *key == from_key {
                    *key = to_key.clone();
                    changed = true;
                }
            }
        }
        if changed {
            self.refresh_all_boxes();
            self.persist();
        }
    }

    /// 空格：打开当前选中项的预览；已打开则关闭。
    fn toggle_preview(&mut self) {
        let menu_open = self.group_menu.is_some()
            || self.fallback_menu.is_some()
            || self.desktop_fallback_menu.is_some()
            || crate::platform::shell_menu::menu_open();
        // 钩子投递到真正处理之间设置页/菜单可能已经打开；所有输入态都必须在
        // UI 侧再查一次，且关闭旧预览也不能绕过这次检查。
        if !self.overlay_visible || self.text_editing() || self.settings_open || menu_open {
            log::info!(
                "[preview] 空格忽略：overlay_visible={} text_editing={} settings_open={} menu_open={}",
                self.overlay_visible,
                self.text_editing(),
                self.settings_open,
                menu_open
            );
            return;
        }
        if self.preview.is_some() {
            self.close_preview("空格");
            return;
        }
        let Some(sel) = self.sel_item.clone() else {
            // 原生图标层没有 app 侧的 sel_item：改为查询 SysListView32 的唯一选中项。
            self.toggle_native_desktop_preview();
            return;
        };
        // 选中项源文件可能已被删除/重命名：先校验，避免钩子吞掉空格却没有任何可见结果。
        if !sel.path.exists() {
            log::info!("[preview] 空格打开失败：源已不存在 {}", sel.path.display());
            self.sel_item = None;
            self.close_preview("源已不存在");
            self.sync_preview_hook();
            self.toast_msg(crate::i18n::tr("预览源已不存在，已取消选中"));
            return;
        }
        // 光标已不在桌面（点选后移开鼠标，或其它应用回到前台）时，叠加层里的面板
        // 会被前台窗口盖住；改用独立置顶窗口，保证「选中即可预览」真的可见。
        // 注意这里用「前台是否桌面」而不是光标位置：前台仍是桌面时叠加层一定可见。
        if !key_hook::desktop_has_focus() {
            log::info!(
                "[preview] 空格打开（桌面不在前台，使用独立窗口）{}",
                sel.path.display()
            );
            self.open_desktop_external_preview(&sel);
            return;
        }
        log::info!(
            "[preview] 空格打开 {}（锚点 {:.0},{:.0}）",
            sel.path.display(),
            sel.anchor.center().x,
            sel.anchor.center().y
        );
        self.request_preview(&sel.path, &sel.name, sel.modified, sel.anchor);
    }

    /// 回车：打开当前唯一选中项，动作与资源管理器默认动作一致。
    ///
    /// - 与空格预览共用同一个选中项来源：优先 app 侧 `sel_item`，没有时回退原生桌面列表；
    /// - 多选/无选中项时忽略（不吞回车，由前台窗口自行处理）；
    /// - 预览打开时先关闭预览再打开文件，避免两个浮层同时存在；
    /// - 打开前播放与鼠标双击完全相同的图标回弹动效（钩子、egui、退化前台轮询
    ///   三条入口都汇聚到这里，因此轮询触发的回车也有动画）。
    fn open_selected_item(&mut self, ui: &egui::Ui) {
        let menu_open = self.group_menu.is_some()
            || self.fallback_menu.is_some()
            || self.desktop_fallback_menu.is_some()
            || crate::platform::shell_menu::menu_open();
        if !self.overlay_visible
            || self.text_editing()
            || self.settings_open
            || menu_open
            || !matches!(self.modal, Modal::None)
        {
            log::info!(
                "[open] 回车忽略：overlay_visible={} text_editing={} settings_open={} menu_open={} modal={}",
                self.overlay_visible,
                self.text_editing(),
                self.settings_open,
                menu_open,
                !matches!(self.modal, Modal::None)
            );
            return;
        }
        let target = if let Some(sel) = self.sel_item.as_ref() {
            Some((sel.path.clone(), sel.name.clone()))
        } else {
            self.native_selected_desktop_item()
        };
        let Some((path, name)) = target else {
            log::info!("[open] 回车忽略：没有唯一选中项（多选或未选中）");
            return;
        };
        if !path.exists() {
            log::info!("[open] 回车打开失败：源已不存在 {}", path.display());
            self.toast_msg(crate::i18n::tr("预览源已不存在，已取消选中"));
            if self.sel_item.take().is_some() {
                self.clear_desk_selection("回车打开时源已不存在");
            }
            self.sync_preview_hook();
            return;
        }
        if self.preview.is_some() {
            self.close_preview("回车打开选中项");
        }
        // 与鼠标双击同一套动效：只写动画起始标记并请求重绘，不改选区/层级/焦点。
        self.trigger_open_pop(ui, &path);
        log::info!("[open] 回车打开 {}（{name}）", path.display());
        spawn_open(path);
    }

    /// 播放「打开」图标回弹：复用双击使用的同一动画状态与参数。
    ///
    /// 动画 ID 必须与图标实际绘制所在容器一致：桌面网格用路径键，盒子用
    /// `box{idx}:{路径键}`。优先看桌面选区，其次找包含该条目的盒子，
    /// 其余情况按桌面网格处理（例如原生桌面列表选中的项）。
    fn trigger_open_pop(&self, ui: &egui::Ui, path: &Path) {
        if !self.cfg.desktop.animations {
            return;
        }
        let key = model::path_key(path);
        if self.desk_selected.contains(&key) {
            trigger_icon_pop(ui, &key);
            return;
        }
        if let Some(idx) = self
            .focus_box
            .filter(|&i| {
                i < self.boxes.len()
                    && self.boxes[i].items.iter().any(|it| it.path.as_path() == path)
            })
            .or_else(|| {
                self.boxes
                    .iter()
                    .position(|b| b.items.iter().any(|it| it.path.as_path() == path))
            })
        {
            trigger_icon_pop(ui, &format!("box{idx}:{key}"));
        } else {
            trigger_icon_pop(ui, &key);
        }
    }

    /// 原生桌面列表的唯一选中项（显示名解析成真实路径）；不唯一/解析失败时为 `None`。
    fn native_selected_desktop_item(&self) -> Option<(PathBuf, String)> {
        let lv = crate::platform::desktop::desktop_icon_listview()?;
        if crate::platform::native_desktop::selected_count(lv) != 1 {
            return None;
        }
        let index = crate::platform::native_desktop::first_selected(lv)?;
        let text = crate::platform::native_desktop::item_text(lv, index)?;
        let path = self.resolve_desktop_item_path(&text)?;
        let is_dir = path.is_dir();
        let raw = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = model::display_name(&raw, is_dir).to_string();
        Some((path, name))
    }

    /// 叠加层自身持有键盘焦点时（点击桌面后），空格由 winit 直接送到 egui。
    ///
    /// 键盘钩子在这种「前台就是本进程」的归属下可能收不到事件（真机日志里点桌面后
    /// 完全没有 `[preview-key]` 行）。这里用 egui 输入做同一颗空格的兜底入口：
    /// 钩子正常吞键时 egui 根本收不到空格，不会重复触发；钩子收不到时由这里接管。
    fn handle_overlay_space(&mut self) {
        if self.settings_open || !self.overlay_visible {
            return;
        }
        let menu_open = self.group_menu.is_some()
            || self.fallback_menu.is_some()
            || self.desktop_fallback_menu.is_some()
            || crate::platform::shell_menu::menu_open();
        if menu_open {
            return;
        }
        // 预览已打开时直接允许关闭（不受 egui 控件焦点影响）；未打开时避开输入态，
        // 避免把文本框里的空格、按钮的激活键误当成预览快捷键。
        if self.preview.is_none() && (self.text_editing() || self.sel_item.is_none()) {
            return;
        }
        // 消费掉这次空格，防止同一帧内被其它获得焦点的控件再次处理。
        if self
            .ctx
            .input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space))
        {
            log::info!("[preview-key] 叠加层收到空格（egui 输入），转交预览开关");
            // 复用钩子的延迟入口：本帧点击处理完后再判定，避免读到上一帧选中态。
            self.pending_toggle_preview = true;
            self.ctx.request_repaint();
        }
    }

    /// 前台变化时清理按键状态，并在焦点回到桌面后自动重新接管键盘。
    fn watch_foreground(&mut self) {
        let fg = crate::platform::desktop::foreground_hwnd();
        if fg == self.last_foreground {
            return;
        }
        let prev = self.last_foreground;
        self.last_foreground = fg;
        key_hook::reset_key_state("前台变化");
        let host = crate::platform::desktop::foreground_is_desktop_host();
        let ready = crate::platform::desktop::overlay_ready_for_keyboard();
        let claimed = crate::platform::desktop::overlay_has_keyboard();
        log::info!(
            "[focus] 前台变化 0x{prev:x} -> 0x{fg:x} desktop_host={host} overlay_ready={ready} claimed={claimed} sel={} preview={}",
            self.sel_item.is_some(),
            self.preview.is_some()
        );
        if host
            && ready
            && !claimed
            && !key_hook::foreground_is_degenerate_now()
            && self.overlay_visible
            && !self.settings_open
            && !self.text_editing()
            && (self.sel_item.is_some() || self.preview.is_some())
        {
            self.try_claim_keyboard("前台回到桌面");
        }
    }

    /// 桌面空闲自愈：选中项还在、前台也在桌面，但键盘焦点已经不在叠加层时
    /// 限频重试接管。覆盖“最后一个窗口关闭后前台变成叠加层/Progman，但输入
    /// 焦点仍停在已销毁窗口”的坏状态，避免必须再点一次鼠标。
    fn ensure_keyboard_claim(&mut self, ctx: &egui::Context) {
        if !self.overlay_visible || self.settings_open || self.text_editing() {
            return;
        }
        if self.sel_item.is_none() && self.preview.is_none() {
            return;
        }
        if !crate::platform::desktop::foreground_is_desktop_host()
            || crate::platform::desktop::overlay_has_keyboard()
        {
            return;
        }
        // 退化前台（1×1 幽灵窗口）下 SetForegroundWindow 必然被系统拒绝：
        // 键盘由 key_hook 的轮询线程兜底，点击时再由 claim 的强制分支处理，
        // 这里不空转（否则每 0.5s 产生一条失败告警）。
        if key_hook::foreground_is_degenerate_now() {
            return;
        }
        let now = ctx.input(|i| i.time);
        if now - self.last_claim_try < 0.5 {
            return;
        }
        self.last_claim_try = now;
        self.try_claim_keyboard("桌面空闲自愈");
    }

    fn try_claim_keyboard(&mut self, reason: &str) {
        log::info!("[focus] 自动重新接管键盘（{reason}）");
        crate::platform::desktop::claim_keyboard_from_click();
        log::info!(
            "[focus] 自动接管结果 claimed={} fg=0x{:x}",
            crate::platform::desktop::overlay_has_keyboard(),
            crate::platform::desktop::foreground_hwnd()
        );
    }

    /// 叠加层持有键盘焦点时的回车兜底入口（与空格同一套条件与延迟处理）。
    fn handle_overlay_enter(&mut self) {
        if self.settings_open || !self.overlay_visible {
            return;
        }
        let menu_open = self.group_menu.is_some()
            || self.fallback_menu.is_some()
            || self.desktop_fallback_menu.is_some()
            || crate::platform::shell_menu::menu_open();
        if menu_open || !matches!(self.modal, Modal::None) {
            return;
        }
        // 与空格同一口径：有输入控件/没有唯一选中项时不抢回车；
        // 预览已打开时仍允许回车打开选中项（明确规则：回车=打开，Esc/空格=关闭）。
        if self.preview.is_none() && (self.text_editing() || self.sel_item.is_none()) {
            return;
        }
        if self
            .ctx
            .input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
        {
            log::info!("[open-key] 叠加层收到回车（egui 输入），转交打开选中项");
            self.pending_open_selected = true;
            self.ctx.request_repaint();
        }
    }

    /// 叠加层持有键盘焦点时的方向键兜底入口。
    ///
    /// 与空格/回车同一现象：钩子在这种归属下偶尔收不到事件。钩子正常吞键时
    /// egui 根本收不到方向键，因此这里不会重复移动。条件与钩子的接管口径一致。
    fn handle_overlay_arrows(&mut self) {
        if self.settings_open || !self.overlay_visible || self.text_editing() {
            return;
        }
        let menu_open = self.group_menu.is_some()
            || self.fallback_menu.is_some()
            || self.desktop_fallback_menu.is_some()
            || crate::platform::shell_menu::menu_open();
        if menu_open || !matches!(self.modal, Modal::None) {
            return;
        }
        if self.focus_box.is_none() && self.desk_selected.is_empty() && self.sel_item.is_none() {
            return;
        }
        let (dir, shift) = self.ctx.input(|i| {
            let dir = if i.key_pressed(egui::Key::ArrowLeft) {
                Some(model::NavDir::Left)
            } else if i.key_pressed(egui::Key::ArrowRight) {
                Some(model::NavDir::Right)
            } else if i.key_pressed(egui::Key::ArrowUp) {
                Some(model::NavDir::Up)
            } else if i.key_pressed(egui::Key::ArrowDown) {
                Some(model::NavDir::Down)
            } else {
                None
            };
            (dir, i.modifiers.shift)
        });
        if let Some(dir) = dir {
            self.handle_nav_key(dir, shift);
        }
    }

    /// 退化前台兜底：截图/托盘工具常驻的 1×1 顶层窗口可能属于更高完整性级别，
    /// 低级键盘钩子收不到发往它的按键（全部窗口关闭后的典型情形）。此时把「可以
    /// 轮询」告诉钩子模块的独立线程，由它用 `GetAsyncKeyState` 检测回车/空格/
    /// 方向键的上升沿并走既有事件通道转交；UI 自己不维持高频重绘。
    fn poll_degenerate_keys(&mut self) {
        let menu_open = self.group_menu.is_some()
            || self.fallback_menu.is_some()
            || self.desktop_fallback_menu.is_some()
            || crate::platform::shell_menu::menu_open();
        // 盒子有焦点（且展开）或桌面/预览已有选区时，方向键才有合法作用对象。
        let box_open = self
            .focus_box
            .and_then(|i| self.cfg.boxes.get(i))
            .is_some_and(|b| !b.closed && !b.collapsed);
        let nav_context = box_open
            || !self.desk_selected.is_empty()
            || self.sel_item.is_some()
            || self.preview.is_some();
        let armed = self.overlay_visible
            && !self.settings_open
            && !self.text_editing()
            && !menu_open
            && matches!(self.modal, Modal::None)
            && nav_context
            && key_hook::foreground_is_degenerate_now()
            && !crate::platform::desktop::overlay_has_keyboard();
        key_hook::set_degenerate_poll_armed(armed);
    }

    /// 桌面链路的独立窗口预览：面板放到光标所在显示器的工作区，置顶显示。
    fn open_desktop_external_preview(&mut self, sel: &Selection) {
        let cursor = crate::platform::explorer::cursor_pos().unwrap_or((0, 0));
        self.open_desktop_external_preview_at(sel, cursor);
    }

    /// 以给定物理锚点（通常是原生图标的 item rect 右侧）放置独立预览窗口。
    fn open_desktop_external_preview_at(&mut self, sel: &Selection, anchor: (i32, i32)) {
        let scale = self.monitor_scale_at(anchor.0 as f32, anchor.1 as f32);
        let (wx, wy, ww, wh) = self.monitor_work_at(anchor.0 as f32, anchor.1 as f32);
        let work = (
            wx.round() as i32,
            wy.round() as i32,
            ww.round() as i32,
            wh.round() as i32,
        );
        let screen = crate::platform::explorer::panel_rect(work, anchor, scale);
        let _ = self.preview_tx.send(preview::PreviewRequest {
            path: sel.path.clone(),
        });
        self.preview = Some(PreviewView {
            path: sel.path.clone(),
            name: sel.name.clone(),
            modified: sel.modified,
            anchor: sel.anchor,
            data: None,
            opened_at: self.ctx.input(|i| i.time),
            rect: None,
            size: None,
            logged_rect: None,
            archive_tree: ArchiveTreeState::default(),
            svg_source: false,
            external: Some(ExternalPreview {
                screen,
                work,
                scale,
                passive: false,
                placed: false,
                place_frames: 0,
                anchor_phys: Some((anchor.0, anchor.1, 76, 112)),
            }),
        });
        self.ctx.request_repaint();
    }

    /// 原生桌面列表的空格预览：查询 `SysListView32` 的唯一选中项，
    /// 以原生 item rect 作为面板锚点（不再使用自绘图标的格子）。
    fn toggle_native_desktop_preview(&mut self) {
        let Some(lv) = crate::platform::desktop::desktop_icon_listview() else {
            log::info!("[preview] 原生桌面空格忽略：找不到 SysListView32");
            return;
        };
        let selected = crate::platform::native_desktop::selected_count(lv);
        if selected != 1 {
            log::info!("[preview] 原生桌面空格忽略：当前选中 {selected} 项（需恰好 1 项）");
            return;
        }
        let Some(index) = crate::platform::native_desktop::first_selected(lv) else {
            log::info!("[preview] 原生桌面空格忽略：无法读取选中索引");
            return;
        };
        let Some(text) = crate::platform::native_desktop::item_text(lv, index) else {
            log::info!("[preview] 原生桌面：读取选中项文本失败（index={index}）");
            return;
        };
        let Some(path) = self.resolve_desktop_item_path(&text) else {
            log::info!("[preview] 原生桌面：显示名 {text:?} 无法解析为桌面文件（可能是系统项）");
            return;
        };
        if !path.exists() {
            log::info!("[preview] 原生桌面：源已不存在 {}", path.display());
            self.toast_msg(crate::i18n::tr("预览源已不存在，已取消选中"));
            return;
        }
        let modified = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let is_dir = path.is_dir();
        let raw_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = model::display_name(&raw_name, is_dir).to_string();
        let s = self.scale.max(1.0);
        let rect = crate::platform::native_desktop::item_rect(lv, index);
        let anchor_px = rect
            .map(|r| (r.right() + (12.0 * s).round() as i32, r.y))
            .or_else(crate::platform::explorer::cursor_pos)
            .unwrap_or((0, 0));
        log::info!(
            "[preview] 原生桌面空格打开 {}（item rect={:?}，锚点={anchor_px:?}）",
            path.display(),
            rect
        );
        let sel = Selection {
            path,
            name,
            modified,
            anchor: Rect::NOTHING,
        };
        self.open_desktop_external_preview_at(&sel, anchor_px);
    }

    /// 把 Explorer 的显示名（可能省略扩展名）解析成桌面上的真实路径。
    fn resolve_desktop_item_path(&self, text: &str) -> Option<PathBuf> {
        let target = text.trim().to_lowercase();
        if target.is_empty() {
            return None;
        }
        for dir in [
            crate::util::user_desktop_dir(),
            crate::util::public_desktop_dir(),
        ] {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let raw = entry.file_name().to_string_lossy().into_owned();
                let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                let display = model::display_name(&raw, is_dir).to_lowercase();
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                if raw.to_lowercase() == target || display == target || stem == target {
                    return Some(path);
                }
            }
        }
        None
    }

    fn request_preview(&mut self, path: &Path, name: &str, modified: u64, anchor: Rect) {
        let _ = self.preview_tx.send(preview::PreviewRequest {
            path: path.to_path_buf(),
        });
        self.preview = Some(PreviewView {
            path: path.to_path_buf(),
            name: name.to_string(),
            modified,
            anchor,
            data: None,
            opened_at: self.ctx.input(|i| i.time),
            rect: None,
            size: None,
            logged_rect: None,
            archive_tree: ArchiveTreeState::default(),
            svg_source: false,
            external: None,
        });
        self.ctx.request_repaint();
    }

    /// 资源管理器窗口内按空格：已打开则关闭；否则在后台查询唯一选中项后打开独立预览。
    fn toggle_explorer_preview(&mut self, hwnd: isize, cursor: (i32, i32)) {
        if self.preview.as_ref().is_some_and(|p| p.external.is_some()) {
            self.close_preview("空格");
            return;
        }
        // 桌面预览面板此时被资源管理器窗口盖住，先关掉，避免两个面板同时存活。
        if self.preview.is_some() {
            self.close_preview("切换到资源管理器预览");
        }
        if hwnd == 0 {
            return;
        }
        self.explorer_preview_seq = self.explorer_preview_seq.wrapping_add(1);
        let seq = self.explorer_preview_seq;
        let sink = self.sink.clone();
        log::info!(
            "[preview] 资源管理器空格：查询选中项（hwnd=0x{hwnd:x}, cursor={cursor:?}, seq={seq}）"
        );
        std::thread::spawn(move || {
            let target = windows::Win32::Foundation::HWND(hwnd as *mut core::ffi::c_void);
            match crate::platform::explorer::selected_single_path(target) {
                Ok(Some(path)) => {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string());
                    let modified = std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let item_rect = crate::platform::explorer::selected_item_rect(target);
                    sink.emit(BgEvent::ExplorerPreviewOpen {
                        path,
                        name,
                        modified,
                        hwnd,
                        seq,
                        cursor,
                        item_rect,
                    });
                }
                Ok(None) => log::info!("[preview] 资源管理器空格：没有唯一选中项，忽略"),
                Err(e) => log::warn!("[preview] 资源管理器选中项查询失败：{e}"),
            }
        });
    }

    /// 收到后台查询结果：在光标所在显示器就近打开独立预览窗口。
    fn open_explorer_preview(
        &mut self,
        path: PathBuf,
        name: String,
        modified: u64,
        hwnd: isize,
        seq: u64,
        cursor: (i32, i32),
        item_rect: Option<(i32, i32, i32, i32)>,
    ) {
        if seq != self.explorer_preview_seq {
            log::info!("[preview] 丢弃过期的资源管理器预览结果 {}", path.display());
            return;
        }
        if !path.exists() {
            log::info!("[preview] 资源管理器预览目标已不存在 {}", path.display());
            return;
        }
        if self.preview.is_some() {
            self.close_preview("新预览");
        }
        let scale = self.monitor_scale_at(cursor.0 as f32, cursor.1 as f32);
        let (wx, wy, ww, wh) = self.monitor_work_at(cursor.0 as f32, cursor.1 as f32);
        let screen = crate::platform::explorer::panel_rect(
            (
                wx.round() as i32,
                wy.round() as i32,
                ww.round() as i32,
                wh.round() as i32,
            ),
            cursor,
            scale,
        );
        log::info!(
            "[preview] 资源管理器打开 {}（hwnd=0x{hwnd:x}，面板 {:?}，缩放 {scale:.2}）",
            path.display(),
            screen
        );
        let _ = self
            .preview_tx
            .send(preview::PreviewRequest { path: path.clone() });
        self.preview = Some(PreviewView {
            path,
            name,
            modified,
            anchor: Rect::NOTHING,
            data: None,
            opened_at: self.ctx.input(|i| i.time),
            rect: None,
            size: None,
            logged_rect: None,
            archive_tree: ArchiveTreeState::default(),
            svg_source: false,
            external: Some(ExternalPreview {
                screen,
                work: (
                    wx.round() as i32,
                    wy.round() as i32,
                    ww.round() as i32,
                    wh.round() as i32,
                ),
                scale,
                passive: false,
                placed: false,
                place_frames: 0,
                anchor_phys: item_rect,
            }),
        });
        self.ctx.request_repaint();
    }

    fn close_preview(&mut self, reason: &str) {
        if let Some(pv) = self.preview.take() {
            let alive = (self.ctx.input(|i| i.time) - pv.opened_at) * 1000.0;
            log::info!(
                "[preview] 关闭（{}）{}，面板存活 {:.0} ms，外部窗口={}",
                reason,
                pv.path.display(),
                alive,
                pv.external.is_some()
            );
        }
        // 外部窗口句柄登记与在途查询一起失效。
        crate::platform::explorer::set_preview_window(None);
        self.explorer_preview_seq = self.explorer_preview_seq.wrapping_add(1);
        key_hook::set_preview_rect(None);
        self.ctx.request_repaint();
    }

    /// 预览面板内的 Ctrl+C：整份预览文本写入系统剪贴板（与名称选区共用同一原生写入）。
    fn copy_preview_text(&mut self) {
        let Some(pv) = self.preview.as_ref() else {
            return;
        };
        let Some(data) = pv.data.as_ref() else {
            self.toast_msg(crate::i18n::tr("预览内容仍在读取，稍后再复制"));
            return;
        };
        let Some(text) = data.text.as_ref() else {
            self.toast_msg(crate::i18n::tr("当前预览没有可复制的文本"));
            return;
        };
        if text.is_empty() {
            self.toast_msg(crate::i18n::tr("预览内容为空"));
            return;
        }
        let chars = text.chars().count();
        if crate::platform::clipboard_native::write_text(text, None) {
            log::info!("[preview] 已复制预览全文（{chars} 字）");
            self.toast_msg(crate::i18n::trf("已复制预览全文（{} 字）", &[&chars]));
        } else {
            self.toast_msg(crate::i18n::tr("写入剪贴板失败"));
        }
    }

    /// 预览面板内的「打开文件所在位置」：在资源管理器里定位并选中目标。
    ///
    /// 快捷方式优先定位到链接目标（文件或目录），其余文件定位到自身；
    /// 目标不存在（失效快捷方式）时退回定位文件自身，仍然失败才提示。
    fn reveal_preview_location(&mut self) {
        let Some(pv) = self.preview.as_ref() else {
            return;
        };
        let linked = pv
            .data
            .as_ref()
            .and_then(|d| d.link_target.as_ref())
            .filter(|p| p.exists())
            .cloned();
        let target = linked.unwrap_or_else(|| pv.path.clone());
        if !target.exists() {
            self.toast_msg(crate::i18n::tr("文件所在位置不可用"));
            return;
        }
        match crate::platform::shell::reveal_in_explorer(&target) {
            Ok(()) => log::info!("[preview] 打开所在位置：{}", target.display()),
            Err(e) => {
                log::warn!("[preview] 打开所在位置失败：{e}");
                self.toast_msg(crate::i18n::tr("无法打开文件所在位置"));
            }
        }
    }

    /// 每帧把预览状态同步给键盘钩子（空格是否接管、Esc/Ctrl+C 的有效矩形）。
    fn sync_preview_hook(&self) {
        let editing = self.text_editing();
        let armed = self.overlay_visible
            && self.sel_item.is_some()
            && !editing
            && !crate::platform::shell_menu::menu_open()
            && !self.settings_open;
        key_hook::set_preview_armed(armed);
        // 空格判定日志里带上当前唯一选中项，便于定位「哪一条为假」。
        key_hook::set_preview_selection(
            self.sel_item
                .as_ref()
                .map(|s| s.path.display().to_string()),
        );
        // 允许接管只排除"会丢失输入"的场景（编辑/菜单/设置/叠加层不可见），
        // 不依赖是否已有选中项，避免钩子读到点选前的旧状态而漏掉这一次空格。
        let allowed = self.overlay_visible
            && !editing
            && !crate::platform::shell_menu::menu_open()
            && self.group_menu.is_none()
            && self.fallback_menu.is_none()
            && self.desktop_fallback_menu.is_none()
            && !self.settings_open;
        key_hook::set_space_capture_allowed(allowed);
        key_hook::set_preview_active(self.preview.is_some());
        let prev = PREVIEW_ARMED_LOGGED.swap(armed, Ordering::Relaxed);
        if prev != armed {
            log::info!(
                "[preview] 键盘接管 {}（overlay={} selected={:?} edit={} menu={} settings={} space_allowed={}）",
                if armed { "开启" } else { "关闭" },
                self.overlay_visible,
                self.sel_item.as_ref().map(|s| s.path.display().to_string()),
                self.text_editing(),
                crate::platform::shell_menu::menu_open()
                    || self.group_menu.is_some()
                    || self.fallback_menu.is_some()
                    || self.desktop_fallback_menu.is_some(),
                self.settings_open,
                allowed
            );
        }
        let rect = match self.preview.as_ref() {
            Some(pv) => match &pv.external {
                // 独立窗口：打开时已按屏幕物理像素算好矩形。
                Some(ext) => Some(ext.screen),
                None => pv.rect.map(|r| {
                    let s = self.scale.max(1.0);
                    (
                        self.overlay.x + (r.min.x * s).round() as i32,
                        self.overlay.y + (r.min.y * s).round() as i32,
                        self.overlay.x + (r.max.x * s).round() as i32,
                        self.overlay.y + (r.max.y * s).round() as i32,
                    )
                }),
            },
            None => None,
        };
        key_hook::set_preview_rect(rect);
    }

    /// 每帧把多选键盘状态同步给低级键盘钩子：只有聚焦盒子展开、无编辑/菜单时接管。
    fn sync_nav_hook(&mut self) {
        let focused_box_open = self
            .focus_box
            .and_then(|idx| self.cfg.boxes.get(idx))
            .is_some_and(|b| !b.closed && !b.collapsed);
        let armed = self.overlay_visible
            && focused_box_open
            && !self.text_editing()
            && !self.settings_open
            && !self.group_menu.is_some()
            && self.fallback_menu.is_none()
            && self.desktop_fallback_menu.is_none()
            && !crate::platform::shell_menu::menu_open();
        if armed != self.nav_armed_prev {
            self.nav_armed_prev = armed;
            log::debug!(
                "[nav] 盒子键盘多选接管 {}（focus={:?} overlay={} edit={} settings={} menu={}）",
                if armed { "开启" } else { "关闭" },
                self.focus_box,
                self.overlay_visible,
                self.text_editing(),
                self.settings_open,
                self.group_menu.is_some() || crate::platform::shell_menu::menu_open()
            );
        }
        key_hook::set_nav_armed(armed);
        // 桌面多选：没有盒子焦点时接管控 Ctrl+A / Esc；盒子有焦点时盒子优先。
        let desk_armed = self.overlay_visible
            && !focused_box_open
            && !self.text_editing()
            && !self.settings_open
            && self.group_menu.is_none()
            && self.fallback_menu.is_none()
            && self.desktop_fallback_menu.is_none()
            && !crate::platform::shell_menu::menu_open();
        key_hook::set_desk_select_armed(desk_armed);
    }

    /// 绘制无边框快速预览面板：贴在选中项旁，按所属屏 DPI 缩放并夹在工作区内。
    fn draw_quick_preview(&mut self, ui: &mut egui::Ui) {
        if self.preview.is_none() {
            self.sync_preview_hook();
            return;
        }
        if self.preview.as_ref().is_some_and(|p| p.external.is_some()) {
            // 资源管理器预览画在独立顶层窗口里，叠加层不再重复绘制。
            self.sync_preview_hook();
            return;
        }
        let pv = self.preview.as_ref().expect("preview 已在上面检查");
        let path = pv.path.clone();
        let name = pv.name.clone();
        let modified = pv.modified;
        let anchor = pv.anchor;
        let data = pv.data.clone();
        // 树展开状态每帧取出、绘制后写回；集合里只有展开的节点，克隆成本很低。
        let mut archive_tree = pv.archive_tree.clone();
        let mut svg_source = pv.svg_source;

        if !path.exists() {
            self.close_preview("源文件已消失");
            // 源消失后选区必须一起清掉，否则空格仍被接管却永远没有可见结果。
            if self.sel_item.take().is_some() {
                log::info!("[preview] 源文件已消失，已清空选区 {}", path.display());
            }
            self.sync_preview_hook();
            return;
        }

        let scale = self.scale.max(1.0);
        let pcx = self.overlay.x as f32 + anchor.center().x * scale;
        let pcy = self.overlay.y as f32 + anchor.center().y * scale;
        // 以锚点中心归属显示器；点落在缝隙时取最近屏，避免退化成整层范围。
        let mon = desktop::monitor_at_info(&self.monitors, pcx, pcy);
        let s = mon.map(|m| m.scale).unwrap_or(1.0);
        let k = (s / scale).max(0.1);
        let (wx, wy, ww, wh) = mon
            .map(|m| {
                (
                    m.work.x as f32,
                    m.work.y as f32,
                    m.work.w as f32,
                    m.work.h as f32,
                )
            })
            .unwrap_or((
                self.overlay.x as f32,
                self.overlay.y as f32,
                self.overlay.w as f32,
                self.overlay.h as f32,
            ));
        let work = Rect::from_min_size(
            egui::pos2(
                (wx - self.overlay.x as f32) / scale,
                (wy - self.overlay.y as f32) / scale,
            ),
            egui::vec2(ww / scale, wh / scale),
        );
        let spec = preview_spec(ui.ctx(), data.as_ref(), k, work.width(), work.height());
        let w = spec.width;
        // 高度用上一帧实测值定位（内容驱动、与面板高度无关，不会形成正反馈）；
        // 首帧没有实测值时用统一规格估算。
        let h = pv
            .size
            .map(|s| s.y)
            .filter(|v| *v > 1.0)
            .unwrap_or(spec.height);
        // 锚点格子里的真实图标矩形：预览贴着图标边缘，而不是贴着整个格子。
        let icon_size = (self.icon_px_on(s) as f32 / scale)
            .min(anchor.width() - 8.0 * k)
            .min(anchor.height() - 8.0 * k)
            .max(8.0);
        let icon_rect = item_icon_rect(anchor, icon_size, scale);
        // 间距按图标尺寸比例（约 14%），跨 DPI 视觉一致；再夹到 4~9 点。
        let gap = (icon_rect.width() * 0.14).clamp(4.0 * k, 9.0 * k);
        let edge = 8.0 * k;
        // 尺寸由统一规格直接给出：首帧就按内容大小落位，不再先大后小。
        let panel_size = egui::vec2(w, h);
        let works: Vec<(Rect, bool)> = self
            .monitors
            .iter()
            .map(|m| {
                (
                    Rect::from_min_size(
                        egui::pos2(
                            (m.work.x as f32 - self.overlay.x as f32) / scale,
                            (m.work.y as f32 - self.overlay.y as f32) / scale,
                        ),
                        egui::vec2(m.work.w as f32 / scale, m.work.h as f32 / scale),
                    ),
                    // 不同 DPI 的屏不放：面板尺寸是按锚点屏算的，放过去会尺寸失真。
                    (m.scale - s).abs() < 0.01,
                )
            })
            .collect();
        let boxes: Vec<Rect> = self
            .cfg
            .boxes
            .iter()
            .filter(|b| !b.closed)
            .map(|b| {
                Rect::from_min_size(
                    egui::pos2(
                        (b.x - self.overlay.x as f32) / scale,
                        (b.y - self.overlay.y as f32) / scale,
                    ),
                    egui::vec2(
                        b.w / scale,
                        if b.collapsed {
                            HEADER_H
                        } else {
                            b.h / scale
                        },
                    ),
                )
            })
            .collect();
        let placement = preview_layout::place_preview(
            icon_rect,
            panel_size,
            gap,
            edge,
            &works,
            &boxes,
        );
        let (x, y) = if let Some(p) = placement {
            (p.rect.left(), p.rect.top())
        } else {
            // 极端情况（工作区比面板还小）：退回夹取，至少保证不越界。
            let mut x = anchor.right() + gap;
            if x + w > work.right() - edge {
                x = anchor.left() - gap - w;
            }
            let x = x.max(work.left() + edge);
            let y = anchor
                .top()
                .min(work.bottom() - edge - h)
                .max(work.top() + edge);
            (x, y)
        };

        let pal = self.pal;
        let dark = self.dark;
        let textures = &mut self.textures;
        let icon_tx = &self.icon_tx;
        let mut close = false;
        let mut copy = false;
        let mut open_location = false;
        let mut measured: Option<(f32, f32, f32)> = None;
        let area = egui::Area::new(Id::unique("quick-preview"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(x, y))
            .show(ui.ctx(), |ui| {
                theme::popup_frame(&pal, dark).show(ui, |ui| {
                    // 宽度按统一规格；高度交给内容自适应，避免短文本底部留白。
                    ui.set_min_width(w - 32.0);
                    let out = draw_preview_content(
                        ui,
                        PreviewRender {
                            name: &name,
                            data: data.as_ref(),
                            path: &path,
                            modified,
                            k,
                            thumb_scale: s,
                            body_max: spec.body_max,
                            width: spec.width - 32.0,
                            fill_height: false,
                            pal: &pal,
                            dark,
                            textures,
                            icon_tx,
                            archive_tree: &mut archive_tree,
                            svg_source: &mut svg_source,
                        },
                    );
                    close = out.close;
                    copy = out.copy;
                    open_location = out.open_location;
                    measured = Some((out.content_h, out.body_h, out.footer_h));
                })
            });
        let panel = area.response.rect;
        if preview_probe() {
            let (content_h, body_h, footer_h) = measured.unwrap_or((0.0, 0.0, 0.0));
            log::info!(
                "[preview-probe][desk] spec=({:.1}x{:.1}) panel=({:.1},{:.1},{:.1},{:.1}) content_h={:.2} body_h={:.2} footer_h={:.2} body_max={:.2}",
                spec.width,
                spec.height,
                panel.left(),
                panel.top(),
                panel.width(),
                panel.height(),
                content_h,
                body_h,
                footer_h,
                spec.body_max
            );
        }
        if close {
            self.close_preview("关闭按钮");
        } else if copy {
            self.copy_preview_text();
        } else if open_location {
            self.reveal_preview_location();
            self.close_preview("打开文件所在位置");
        }
        let mut rect_changed = false;
        if let Some(pv) = self.preview.as_mut() {
            pv.archive_tree = archive_tree;
            pv.svg_source = svg_source;
            rect_changed = pv.rect.map_or(true, |old| {
                (old.min - panel.min).length() > 1.0 || (old.size() - panel.size()).length() > 1.0
            });
            let log_changed = pv.logged_rect.map_or(true, |old| {
                (old.min - panel.min).length() > 1.0 || (old.size() - panel.size()).length() > 1.0
            });
            pv.rect = Some(panel);
            pv.size = Some(panel.size());
            if log_changed {
                pv.logged_rect = Some(panel);
                let (side, overlap, gap_px) = placement
                    .map(|p| (p.side, p.box_overlap, p.gap))
                    .unwrap_or((4, -1.0, (0.0, 0.0)));
                log::info!(
                    "[preview] 定位 锚点=({:.0},{:.0},{:.0},{:.0}) 图标=({:.0},{:.0},{:.0},{:.0}) 面板=({:.0},{:.0},{:.0},{:.0}) 间距=({:.1},{:.1}) 工作区=({:.0},{:.0},{:.0},{:.0}) 屏={:.2} 侧={} 盒子重叠={:.0}",
                    anchor.left(),
                    anchor.top(),
                    anchor.width(),
                    anchor.height(),
                    icon_rect.left(),
                    icon_rect.top(),
                    icon_rect.width(),
                    icon_rect.height(),
                    panel.left(),
                    panel.top(),
                    panel.width(),
                    panel.height(),
                    gap_px.0,
                    gap_px.1,
                    work.left(),
                    work.top(),
                    work.width(),
                    work.height(),
                    s,
                    side,
                    overlap
                );
            }
        }
        if rect_changed {
            // 面板首次出现/改变尺寸时立即把它的矩形并入窗口区域，
            // 否则 SetWindowRgn 会把盒子外的面板裁掉（表现为“预览不显示”）。
            self.apply_overlay_regions();
        }
        self.sync_preview_hook();
    }

    /// 资源管理器里的快速预览：内容画在一个独立的置顶无边框窗口里。
    ///
    /// 叠加层是 `AlwaysOnBottom` 的桌面背景窗口，资源管理器在前台时会被完全盖住，
    /// 因此这里用 `show_viewport_immediate` 开一个只属于预览的顶层窗口：
    /// 贴光标定位、不进任务栏、不抢焦点（`WS_EX_NOACTIVATE`），关闭后下一帧自动销毁。
    fn draw_explorer_preview(&mut self) {
        let Some(mut pv) = self.preview.take() else {
            return;
        };
        let Some(ext) = pv.external.clone() else {
            self.preview = Some(pv);
            return;
        };
        if !pv.path.exists() {
            self.preview = Some(pv);
            self.close_preview("源文件已消失");
            return;
        }
        if pv.data.is_none() {
            // 内容还没到：先不开空窗，等 PreviewReady 后按统一规格一次建窗。
            self.preview = Some(pv);
            self.ctx.request_repaint();
            return;
        }
        let s = ext.scale.max(1.0);
        let (wx, wy, ww, wh) = ext.work;
        let work_logical = Rect::from_min_size(
            egui::pos2(wx as f32 / s, wy as f32 / s),
            egui::vec2(ww as f32 / s, wh as f32 / s),
        );
        let spec = preview_spec(
            &self.ctx,
            pv.data.as_ref(),
            1.0,
            work_logical.width(),
            work_logical.height(),
        );
        let anchor_phys = ext.anchor_phys.unwrap_or_else(|| {
            let aw = (76.0 * s) as i32;
            let ah = (112.0 * s) as i32;
            (wx + ww / 2 - aw / 2, wy + wh / 2 - ah / 2, aw, ah)
        });
        let anchor = Rect::from_min_size(
            egui::pos2(anchor_phys.0 as f32 / s, anchor_phys.1 as f32 / s),
            egui::vec2(anchor_phys.2 as f32 / s, anchor_phys.3 as f32 / s),
        );
        let gap = (anchor.width() * 0.14).clamp(4.0, 9.0);
        let panel = preview_layout::place_preview(
            anchor,
            egui::vec2(spec.width, spec.height),
            gap,
            8.0,
            &[(work_logical, true)],
            &[],
        )
        .map(|p| p.rect)
        .unwrap_or_else(|| {
            Rect::from_min_size(
                work_logical.min + egui::vec2(8.0, 8.0),
                egui::vec2(spec.width, spec.height),
            )
        });
        let (px, py, pw, ph) = (
            (panel.left() * s).round() as i32,
            (panel.top() * s).round() as i32,
            (panel.width() * s).round() as i32,
            (panel.height() * s).round() as i32,
        );
        let w_pts = spec.width;
        let h_pts = spec.height;
        let pal = self.pal;
        let dark = self.dark;
        let mut close = false;
        let mut copy = false;
        let mut open_location = false;
        let mut passive = ext.passive;
        let mut placed = ext.placed;
        let mut place_frames = ext.place_frames;
        let mut svg_source = pv.svg_source;
        let ctx = self.ctx.clone();
        let viewport_id = egui::ViewportId::from_hash_of("deskneat-explorer-preview");
        let builder = ui::viewport_builder(true)
            .with_title(crate::platform::explorer::PREVIEW_TITLE)
            .with_decorations(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_resizable(false)
            .with_active(false)
            .with_inner_size([w_pts, h_pts])
            .with_position([px as f32 / s, py as f32 / s]);
        ctx.show_viewport_immediate(viewport_id, builder, |ui, _class| {
            // 首帧窗口才真正存在：按标题找回句柄，补上「可点击但不激活」样式并登记，
            // 让钩子在预览窗口上仍能接管空格 / Esc。
            if let Some(hwnd) = crate::platform::explorer::find_preview_window() {
                if !passive {
                    crate::platform::explorer::make_window_passive(hwnd);
                    crate::platform::explorer::set_preview_window(Some(hwnd.0 as isize));
                    passive = true;
                    log::info!(
                        "[preview] 资源管理器预览窗口就绪（hwnd=0x{:x}，{w_pts:.0}x{h_pts:.0} 点）",
                        hwnd.0 as isize
                    );
                }
                // 每帧自愈：winit 重新下发视口属性时系统会清掉窗口区域/边框设置，
                // 只做一次会让顶部 1px 系统白线重新出现。
                crate::platform::explorer::apply_preview_window_style(
                    hwnd,
                    (14.0 * ui.ctx().pixels_per_point()) as i32,
                );
            }
            if ui.input(|i| i.viewport().close_requested()) {
                close = true;
            }
            let vp_scale = ui.ctx().pixels_per_point().max(0.5);
            // 固定的是物理矩形：逻辑尺寸必须按视口**当前**DPI 反算，
            // 这样无论窗口最终落在哪块屏，内容都与窗口像素尺寸严格对应。
            let w_now = pw as f32 / vp_scale;
            let h_now = ph as f32 / vp_scale;
            // 视口命令按窗口当前 DPI 换算成物理像素：用屏幕物理矩形反算，
            // 无论窗口最初落在哪块屏、DPI 是否与目标屏一致，最终都能精确落到目标矩形。
            // 面板自适应尺寸不受影响；校正只在 DPI 稳定前进行，稳定后立即停止。
            if !placed {
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                        px as f32 / vp_scale,
                        py as f32 / vp_scale,
                    )));
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                        pw as f32 / vp_scale,
                        ph as f32 / vp_scale,
                    )));
                ui.ctx().request_repaint();
                place_frames = place_frames.saturating_add(1);
                placed = (vp_scale - s).abs() < 0.01 || place_frames >= 4;
            }
            // 窗口区域从物理第 1 行开始（裁掉 Win11 顶部系统细线），内容整体下移 1px，
            // 让 egui 画的那一层描边完整落在可见区域内。
            let top_pad = 1.0 / vp_scale;
            ui.add_space(top_pad);
            theme::popup_frame(&pal, dark).show(ui, |ui| {
                // 固定为统一规格内框，背景铺满窗口，四周不露透明边。
                ui.set_min_size(egui::vec2(
                    (w_now - 32.0).max(40.0),
                    (h_now - top_pad - 32.0).max(40.0),
                ));
                let out = draw_preview_content(
                    ui,
                    PreviewRender {
                        name: &pv.name,
                        data: pv.data.as_ref(),
                        path: &pv.path,
                        modified: pv.modified,
                        // 独立窗口由 egui 按视口 DPI 缩放，逻辑点本身就是统一视觉尺寸。
                        k: 1.0,
                        thumb_scale: vp_scale,
                        body_max: spec.body_max,
                        width: (spec.width - 32.0).max(40.0),
                        fill_height: true,
                        pal: &pal,
                        dark,
                        textures: &mut self.textures,
                        icon_tx: &self.icon_tx,
                        archive_tree: &mut pv.archive_tree,
                        svg_source: &mut svg_source,
                    },
                );
                close |= out.close;
                copy |= out.copy;
                open_location |= out.open_location;
                if preview_probe() {
                    log::info!(
                        "[preview-probe][explorer] spec=({:.1}x{:.1}) target=({:.1}x{:.1}) window=({:.1}x{:.1}) content_h={:.2} body_h={:.2} footer_h={:.2} body_max={:.2}",
                        spec.width,
                        spec.height,
                        w_pts,
                        h_pts,
                        w_now,
                        h_now,
                        out.content_h,
                        out.body_h,
                        out.footer_h,
                        spec.body_max
                    );
                }
            });
        });
        if let Some(e) = pv.external.as_mut() {
            e.passive = passive;
            e.placed = placed;
            e.place_frames = place_frames;
            e.screen = (px, py, pw, ph);
        }
        pv.svg_source = svg_source;
        self.preview = Some(pv);
        if close {
            self.close_preview("关闭按钮");
        } else if copy {
            self.copy_preview_text();
        } else if open_location {
            self.reveal_preview_location();
            self.close_preview("打开文件所在位置");
        }
        self.sync_preview_hook();
    }

    fn draw_overlay(&mut self, ui: &mut egui::Ui) {
        // 非客户区子类化只能在窗口所属（UI）线程安装：后台巡检线程调用会失败，
        // 导致点击激活时顶部闪出 1~2 帧系统标题栏。这里每帧做一次原子检查，
        // 安装成功后只剩一次原子读。
        crate::platform::desktop::ensure_overlay_nc_subclass();
        let mut actions: Vec<UiAction> = Vec::new();
        let full = ui.max_rect();
        let bg = ui.interact(full, Id::unique("desk-background"), Sense::click_and_drag());
        // 点击名称区域之外的任何地方（图标主体、盒子、桌面）即清除上一次的文字选区；
        // 上一帧的交互区域足够判断"这次按下是否还落在这个名称上"。
        if ui.input(|i| i.pointer.any_pressed()) {
            if let (Some(origin), Some(zone)) =
                (ui.input(|i| i.pointer.press_origin()), self.text_sel.zone)
            {
                if !zone.contains(origin) {
                    self.text_sel.clear();
                }
            }
        }
        if ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Z)) {
            self.undo_last();
        }
        // 点击空白处：关闭预览并清除唯一选中项。点在预览面板内的按下不算“空白”。
        if bg.clicked() {
            let origin = ui.input(|i| i.pointer.press_origin());
            let inside_preview = origin.is_some_and(|p| {
                self.preview
                    .as_ref()
                    .and_then(|pv| pv.rect)
                    .is_some_and(|r| r.contains(p))
            });
            if !inside_preview {
                if self.preview.is_some() {
                    self.close_preview("点击空白处");
                }
                self.sel_item = None;
                // 点桌面空白同时取消盒子多选与桌面多选。
                self.clear_box_selection_all();
                self.group_menu = None;
                self.clear_desk_selection("点击桌面空白");
                // 选区清空后立即解除空格接管，别让下一次空格还按旧状态被钩子吞掉。
                self.sync_preview_hook();
            }
        }
        if bg.double_clicked()
            && !ui
                .input(|i| i.pointer.interact_pos())
                .is_some_and(|p| self.clock_contains(p) || self.countdown_contains(p))
        {
            // 双击整理层空白处：隐藏整理层，露出系统桌面；在系统桌面空白处双击可恢复。
            log::info!("双击整理层空白处：隐藏整理层");
            self.set_overlay_visible(false);
        }
        if bg.secondary_clicked() {
            // 时钟/倒计时上的右键不当作桌面空白：避免在组件上调出桌面原生菜单。
            let on_widget = ui
                .input(|i| i.pointer.interact_pos())
                .is_some_and(|p| self.clock_contains(p) || self.countdown_contains(p));
            if let Some(pos) = ui
                .input(|i| i.pointer.interact_pos())
                .filter(|_| !on_widget)
            {
                // 右键空白与左键空白一致：清空所有选区并收起预览，再弹桌面原生菜单。
                // 否则单选目标可能残留成“看不见的选中项”，关闭菜单后空格仍会触发预览。
                if self.preview.is_some() {
                    self.close_preview("右键桌面空白");
                }
                self.sel_item = None;
                self.clear_box_selection_all();
                self.group_menu = None;
                self.clear_desk_selection("右键桌面空白");
                self.sync_preview_hook();
                // 原生菜单已打开或首个请求仍在途：不再发起任何新菜单，避免两套菜单并存。
                if !crate::platform::shell_menu::menu_open() {
                    log::info!(
                        "菜单[t={}] UI 桌面 secondary_clicked @{:.1},{:.1} menu_open=false",
                        crate::platform::shell_menu::now_ms(),
                        pos.x,
                        pos.y
                    );
                    // 原生菜单按物理屏幕坐标定位；egui 给的是逻辑点，需换算后再传。
                    let s = self.scale.max(1.0);
                    let x = self.overlay.x + (pos.x * s).round() as i32;
                    let y = self.overlay.y + (pos.y * s).round() as i32;
                    match crate::platform::shell_menu::request_desktop(x, y) {
                        Ok(()) => {}
                        Err(err) => {
                            log::warn!("桌面原生菜单不可用（{}），退回内置菜单", err.reason);
                            self.desktop_fallback_menu = Some(pos);
                        }
                    }
                } else {
                    log::info!(
                        "菜单[t={}] 原生菜单已打开，忽略本次桌面右键 @{:.1},{:.1}",
                        crate::platform::shell_menu::now_ms(),
                        pos.x,
                        pos.y
                    );
                }
            }
        }

        // 桌面空白区拖拽 = 框选。仅当按下的位置不在图标/名称内容区、也不在任何盒子上时开始，
        // 避免与图标拖动、名称文本选择和盒内框选抢事件。
        if bg.drag_started() {
            // 用「按下原点」而不是当前指针：越过拖动阈值时指针已可能滑进图标格，
            // 用当前位置判定会把从图标旁空白起步的框选误判成图标拖动。
            if let Some(pos) = ui.input(|i| i.pointer.press_origin()) {
                let s = self.scale.max(1.0);
                let (px, py) = (pos.x * s, pos.y * s);
                let in_box = self
                    .cfg
                    .boxes
                    .iter()
                    .any(|b| !b.closed && model::point_in_rect(px, py, (b.x, b.y, b.w, b.h)));
                if !in_box
                    && !self.pointer_on_desktop_item(pos)
                    && !self.clock_contains(pos)
                    && !self.countdown_contains(pos)
                {
                    let additive = ui.input(|i| i.modifiers.command);
                    self.desk_marquee = Some(DeskMarquee {
                        start: pos,
                        current: pos,
                        additive,
                    });
                    log::info!(
                        "[select] 桌面框选开始 @{:.1},{:.1} additive={additive}",
                        pos.x,
                        pos.y
                    );
                }
            }
        }
        if let Some(m) = self.desk_marquee.as_mut() {
            if ui.input(|i| i.pointer.any_down()) {
                if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                    m.current = pos;
                }
            }
        }

        self.name_edit_zone = None;
        // 时钟与倒计时先注册交互、后绘制图标/盒子：图标与盒子优先命中，不挡它们。
        self.update_folder_drop();
        self.draw_clock(ui);
        self.draw_countdowns(ui);
        self.draw_desktop(ui, &mut actions);
        self.draw_boxes(ui, &mut actions);
        self.draw_desk_marquee(ui, bg.drag_stopped());
        self.draw_desktop_fallback_menu(ui, &mut actions);
        self.draw_name_editor(ui);
        // 名称选区存在时 Ctrl+C 复制选中文本。叠加层带 WS_EX_NOACTIVATE，键盘事件
        // 通常到不了 egui，真正路径是 key_hook 拦截（见 `set_copy_region`）；这里保留
        // 「叠加层恰好有焦点」时的回退，不会重复触发（钩子会吞掉按键）。
        // 编辑态下必须让位给聚焦的 TextEdit（Ctrl+C 由文本框自己处理）。
        if !self.text_editing()
            && self.text_sel.has_selection()
            && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::C))
        {
            self.copy_selected_name();
        }
        self.sync_copy_region();
        self.draw_snap_guides(ui);
        self.draw_drag(ui);
        self.draw_group_menu(ui, &mut actions);
        self.draw_fallback_menu(ui, &mut actions);
        self.draw_quick_preview(ui);

        if self.cfg.boxes.is_empty() {
            ui.painter().text(
                egui::pos2(full.left() + 24.0, full.bottom() - 28.0),
                Align2::LEFT_BOTTOM,
                crate::i18n::tr("右键桌面可新建盒子 · 把桌面图标拖进盒子即可收纳（文件保持原位）"),
                FontId::proportional(12.5),
                self.pal.text_dim,
            );
        }
        self.apply_actions(actions);
    }

    /// 绘制盒子的降级内置菜单：原生菜单不可用时替代显示，位置与原生菜单一致。
    fn draw_fallback_menu(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        let Some(menu) = self.fallback_menu.as_ref() else {
            return;
        };
        // 原生菜单存在期间绝不叠加自绘菜单。
        if crate::platform::shell_menu::menu_open() {
            self.fallback_menu = None;
            return;
        }
        let pos = menu.pos;
        let request = menu.request.clone();
        let mut picked = false;
        let area = egui::Area::new(Id::unique("fallback-item-menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ui.ctx(), |ui| {
                theme::menu_frame(&self.pal, self.dark)
                    .show(ui, |ui| {
                        theme::menu_spacing(ui);
                        ui.set_min_width(190.0);
                        picked = fallback_item_menu(ui, &request, actions);
                    })
                    .response
                    .rect
            });
        let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let outside = ui.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !area.inner.contains(p))
        });
        if picked || esc || outside {
            self.fallback_menu = None;
        }
    }

    /// 多选右键菜单：所有动作作用于整组（删除/复制路径/移出盒子/换盒/加剪贴板盒）。
    fn draw_group_menu(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        let Some(menu) = self.group_menu.clone() else {
            return;
        };
        if menu.paths.len() < 2 {
            self.group_menu = None;
            return;
        }
        let count = menu.paths.len();
        let mut chosen: Option<UiAction> = None;
        let mut close = false;
        let area = egui::Area::new(Id::unique("group-item-menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(menu.pos)
            .show(ui.ctx(), |ui| {
                theme::menu_frame(&self.pal, self.dark)
                    .show(ui, |ui| {
                        theme::menu_spacing(ui);
                        ui.set_min_width(200.0);
                        ui.label(
                            egui::RichText::new(crate::i18n::trf("已选中 {} 项", &[&count]))
                                .size(11.5)
                                .color(self.pal.text_dim),
                        );
                        ui.separator();
                        if ui
                            .button(theme::danger_menu_text(crate::i18n::tr(
                                "删除（移到回收站）",
                            )))
                            .clicked()
                        {
                            chosen = Some(UiAction::GroupDelete(menu.paths.clone()));
                            close = true;
                        }
                        if ui
                            .button(crate::i18n::trf("复制路径（{} 项）", &[&count]))
                            .clicked()
                        {
                            chosen = Some(UiAction::GroupCopyPaths(menu.paths.clone()));
                            close = true;
                        }
                        if let Some(from) = menu.box_idx {
                            if ui
                                .button(crate::i18n::trf("移出盒子（{} 项）", &[&count]))
                                .clicked()
                            {
                                chosen = Some(UiAction::GroupEject {
                                    box_idx: from,
                                    paths: menu.paths.clone(),
                                });
                                close = true;
                            }
                            ui.menu_button(crate::i18n::tr("在盒子内移动"), |ui| {
                                for (target, b) in self.cfg.boxes.iter().enumerate() {
                                    if target == from || b.closed {
                                        continue;
                                    }
                                    if ui.button(&b.name).clicked() {
                                        chosen = Some(UiAction::GroupMoveToBox {
                                            from,
                                            paths: menu.paths.clone(),
                                            to: target,
                                        });
                                        close = true;
                                        ui.close();
                                    }
                                }
                            });
                        } else {
                            // 桌面多选：与盒内整组菜单一致，可直接把整组收进某个文件盒子。
                            ui.menu_button(crate::i18n::tr("加入盒子"), |ui| {
                                let mut any = false;
                                for (target, b) in self.cfg.boxes.iter().enumerate() {
                                    if b.closed
                                        || matches!(b.kind, BoxKind::Todo | BoxKind::Clipboard)
                                    {
                                        continue;
                                    }
                                    any = true;
                                    if ui.button(&b.name).clicked() {
                                        chosen = Some(UiAction::GroupAddToBox {
                                            paths: menu.paths.clone(),
                                            to: target,
                                        });
                                        close = true;
                                        ui.close();
                                    }
                                }
                                if !any {
                                    ui.label(
                                        egui::RichText::new(crate::i18n::tr("没有可用的文件盒子"))
                                            .size(11.5)
                                            .color(self.pal.text_dim),
                                    );
                                }
                            });
                        }
                        if ui.button(crate::i18n::tr("添加到剪贴板盒")).clicked() {
                            chosen = Some(UiAction::GroupAddClip(menu.paths.clone()));
                            close = true;
                        }
                    })
                    .response
                    .rect
            });
        let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let outside = ui.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !area.inner.contains(p))
        });
        if let Some(action) = chosen {
            actions.push(action);
        }
        if close || esc || outside {
            self.group_menu = None;
        }
    }

    /// 绘制盒子拖动时的磁吸对齐提示线（物理坐标 → 叠加层局部点坐标）。
    fn draw_snap_guides(&self, ui: &mut egui::Ui) {
        if self.snap_guides.is_empty() {
            return;
        }
        let scale = self.scale.max(1.0);
        let ox = self.overlay.x as f32;
        let oy = self.overlay.y as f32;
        let stroke = Stroke::new(2.0, self.pal.accent);
        for g in &self.snap_guides {
            if g.vertical {
                let x = (g.at - ox) / scale;
                let y0 = (g.start - oy) / scale;
                let y1 = (g.end - oy) / scale;
                ui.painter()
                    .line_segment([egui::pos2(x, y0), egui::pos2(x, y1)], stroke);
            } else {
                let y = (g.at - oy) / scale;
                let x0 = (g.start - ox) / scale;
                let x1 = (g.end - ox) / scale;
                ui.painter()
                    .line_segment([egui::pos2(x0, y), egui::pos2(x1, y)], stroke);
            }
        }
    }

    /// 指针是否落在某个桌面条目的图标或名称内容区（含系统项）。
    /// 框选只从真正的空白处开始，避免与图标拖动、名称文本选择抢事件。
    fn pointer_on_desktop_item(&self, pos: Pos2) -> bool {
        let pp = self.scale.max(1.0);
        let (cells, item_cell) = self.desktop_layout();
        for (i, _item) in self.desktop_items.iter().enumerate() {
            let Some(c) = item_cell
                .get(i)
                .copied()
                .flatten()
                .and_then(|ci| cells.get(ci))
                .copied()
            else {
                continue;
            };
            let cell = desktop_cell_rect(&c);
            if !cell.contains(pos) {
                continue;
            }
            let icon_rect = item_icon_rect(cell, c.icon, pp);
            let label_h = if self.cfg.desktop.show_labels {
                let label_font = model::label_font_for_icon(c.icon);
                model::label_block_height(label_font, self.cfg.desktop.label_gap * c.k)
            } else {
                0.0
            };
            let content = Rect::from_min_max(
                cell.min,
                egui::pos2(cell.max.x, icon_rect.bottom() + label_h),
            );
            if content.contains(pos) {
                return true;
            }
        }
        false
    }

    /// 绘制桌面框选矩形；松手时提交命中项。单线描边，避免与选中高亮叠成双线。
    fn draw_desk_marquee(&mut self, ui: &mut egui::Ui, drag_stopped: bool) {
        let Some(m) = self.desk_marquee.as_ref() else {
            return;
        };
        let rect = Rect::from_two_pos(m.start, m.current);
        ui.painter().rect_filled(
            rect,
            CornerRadius::ZERO,
            self.pal.accent.gamma_multiply(0.10),
        );
        ui.painter().rect_stroke(
            rect,
            CornerRadius::ZERO,
            Stroke::new(1.0, self.pal.accent.gamma_multiply(0.85)),
            egui::StrokeKind::Inside,
        );
        let any_down = ui.input(|i| i.pointer.any_down());
        if !(drag_stopped || !any_down) || (rect.width() < 2.0 && rect.height() < 2.0) {
            return;
        }
        let Some(m) = self.desk_marquee.take() else {
            return;
        };
        self.commit_desk_marquee(m);
    }

    fn draw_desktop(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        // Ctrl+滚轮缩放只在这里接管：盒子/时钟区域会被跳过，设置页与启动台是独立视口。
        self.handle_desktop_zoom(ui);
        if self.desktop_items.is_empty() {
            return;
        }
        let pal = self.pal;
        let pp = self.scale.max(1.0);
        let show_labels = self.cfg.desktop.show_labels;
        let primary = self.primary_scale();
        // 纹理按"已合并的图标尺寸"请求；绘制尺寸仍用当前配置，保证滑杆即时响应。
        let tex_px_by_monitor: Vec<u32> = self
            .monitors
            .iter()
            .map(|m| self.tex_icon_px_on(m.scale))
            .collect();
        let fallback_tex_px = self.tex_icon_px_on(primary);
        // 与落点判定共用同一布局函数，保证拖动落点与绘制格子严格一致。
        let (cells, item_cell) = self.desktop_layout();
        if cells.is_empty() {
            return;
        }
        if !self.overlay_visible {
            // 整理层隐藏时把「已占用格」按屏幕物理像素发布给鼠标钩子：
            // 双击桌面空白才恢复整理层，双击图标仍交给系统打开。
            let o = self.overlay;
            key_hook::set_desktop_icon_rects(
                item_cell
                    .iter()
                    .flatten()
                    .filter_map(|&ci| cells.get(ci))
                    .map(|c| {
                        let r = desktop_cell_rect(c);
                        (
                            o.x + (r.min.x * pp).round() as i32,
                            o.y + (r.min.y * pp).round() as i32,
                            (r.width() * pp).round() as i32,
                            (r.height() * pp).round() as i32,
                        )
                    })
                    .collect(),
            );
        }
        // 拖动图标时高亮落点：桌面内拖动只在精确落格时提示；从盒子拖出时高亮
        // 「真正会落位的最近空格」。指针进入盒子内容区后由盒子接收高亮接管。
        let drop_hint = if self.folder_drop.is_some() {
            // 落点是文件夹：由文件夹高亮接管，不再提示落格。
            None
        } else {
            match (&self.drag, ui.ctx().input(|i| i.pointer.interact_pos())) {
                (
                    DragKind::Item {
                        from_box: None,
                        path,
                        ..
                    },
                    Some(pos),
                ) => {
                    let from = self.desktop_items.iter().position(|i| i.path == *path);
                    let px = pos.x * pp;
                    let py = pos.y * pp;
                    if self
                        .cfg
                        .boxes
                        .iter()
                        .any(|b| model::point_in_rect(px, py, self.box_content_px(b)))
                    {
                        None
                    } else {
                        cell_index_exact_at(&cells, pos).and_then(|target| {
                            let from_cell =
                                from.and_then(|i| item_cell.get(i).copied().flatten())?;
                            if from_cell == target {
                                return None;
                            }
                            let occupied = item_cell
                                .iter()
                                .enumerate()
                                .any(|(i, c)| Some(i) != from && *c == Some(target));
                            Some((target, occupied))
                        })
                    }
                }
                (
                    DragKind::Item {
                        from_box: Some(_), ..
                    }
                    | DragKind::Items {
                        from_box: Some(_), ..
                    },
                    Some(pos),
                ) => {
                    let px = pos.x * pp;
                    let py = pos.y * pp;
                    if self
                        .cfg
                        .boxes
                        .iter()
                        .any(|b| model::point_in_rect(px, py, self.box_content_px(b)))
                    {
                        None
                    } else {
                        // 被盒子挡住的格子同样视为「已占用」，从盒子里拖出的图标
                        // 不会被放到盒子下面。
                        let blocked = self.desktop_blocked_cells(&cells);
                        let used: Vec<bool> = (0..cells.len())
                            .map(|i| {
                                item_cell.contains(&Some(i))
                                    || blocked.get(i).copied().unwrap_or(false)
                            })
                            .collect();
                        let monitor = self.monitors.iter().position(|m| {
                            (px >= m.work.x as f32)
                                && (px <= (m.work.x + m.work.w) as f32)
                                && (py >= m.work.y as f32)
                                && (py <= (m.work.y + m.work.h) as f32)
                        });
                        nearest_free_cell_index(&cells, &used, pos, monitor).map(|t| (t, false))
                    }
                }
                _ => None,
            }
        };
        if let Some((target, occupied)) = drop_hint {
            if let Some(c) = cells.get(target) {
                let cell = desktop_cell_rect(c);
                let color = if occupied {
                    match self.cfg.desktop.drop_on_occupied {
                        OccupiedDropMode::Swap => pal.accent,
                        OccupiedDropMode::NewBox => crate::ui::tokens::WARNING,
                    }
                } else {
                    pal.accent
                };
                let icon_rect = item_icon_rect(cell, c.icon, pp);
                // 与静态图标框共用同一套几何：格子仍用上面已经算好的这一份，
                // 只按「图标 + 名称实际行数」收边，不再按整格（预留两行名称）画，
                // 否则落点框会整体下坠、底部空出一大截。
                let label_layout = if show_labels {
                    let name = self.drag_anchor_name().unwrap_or_default().to_owned();
                    let max_w = item_label_max_w(c.w, c.k);
                    let label_font = model::label_font_for_icon(c.icon);
                    let label_family = egui::FontFamily::Name("zh_bold".into());
                    let lines = self
                        .label_cache
                        .lines(&name, true, max_w, label_font, |text| {
                            measure_text_width_in(
                                ui.painter(),
                                text,
                                label_font,
                                label_family.clone(),
                            )
                        });
                    Some(LabelLayout::new(
                        ui.painter(),
                        &lines,
                        cell.center().x,
                        item_label_top(icon_rect, self.cfg.desktop.label_gap, c.k),
                        max_w,
                        label_font,
                        label_family,
                        cell,
                    ))
                } else {
                    None
                };
                let frame =
                    desk_item_frame_rect(cell, icon_rect, c.icon, label_layout.as_ref(), c.k, pp);
                ui.painter().rect_stroke(
                    frame,
                    item_state_radius(c.k),
                    Stroke::new((2.0 * c.k).max(1.5), color),
                    egui::StrokeKind::Inside,
                );
                // 落点预览：把拖影图标以半透明画进目标格的图标位，
                // 否则拖动时目标处只剩一个空框，看起来像图标丢了。
                if let Some(id) = match &self.drag {
                    DragKind::Item { icon, .. } | DragKind::Items { icon, .. } => *icon,
                    _ => None,
                } {
                    ui.painter().image(
                        id,
                        icon_rect,
                        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::from_white_alpha(110),
                    );
                }
            }
        }
        // 落点是文件夹：加粗高亮该格（释放即把文件真正移入目录）。
        if let Some(target) = self.folder_drop.as_deref() {
            let cell = self
                .desktop_items
                .iter()
                .position(|i| model::path_key(&i.path) == model::path_key(target))
                .and_then(|i| item_cell.get(i).copied().flatten())
                .and_then(|ci| cells.get(ci));
            if let Some(c) = cell {
                let rect = desktop_cell_rect(c);
                ui.painter().rect_stroke(
                    rect.shrink(2.0 * c.k),
                    CornerRadius::same((10.0 * c.k).round() as u8),
                    Stroke::new((2.5 * c.k).max(2.0), pal.accent),
                    egui::StrokeKind::Inside,
                );
            }
        }
        let icon_tx = &self.icon_tx;
        let items = &self.desktop_items;
        let mods = ui.input(|i| i.modifiers);
        let animations = self.cfg.desktop.animations;
        let mut clicked_index: Option<usize> = None;
        // (真实下标, 屏幕坐标, 是否整组右键)
        let mut secondary_sel: Option<(usize, Pos2, bool)> = None;
        for (index, item) in items.iter().enumerate() {
            let Some(c) = item_cell
                .get(index)
                .copied()
                .flatten()
                .and_then(|ci| cells.get(ci))
                .copied()
            else {
                continue;
            };
            let cell = desktop_cell_rect(&c);
            if !ui.is_rect_visible(cell) {
                continue;
            }
            let icon_px = tex_px_by_monitor
                .get(c.monitor)
                .copied()
                .unwrap_or(fallback_tex_px);
            let k = c.k;
            let key = icon_key(item, icon_px);
            let tex = self.textures.ensure_shell_icon(
                icon_tx,
                key,
                item.path.clone(),
                item.is_dir,
                icon_px,
                item.system,
            );
            let icon_rect = item_icon_rect(cell, c.icon, pp);
            let sel_key = model::path_key(&item.path);
            let selected = self.desk_selected.contains(&sel_key);
            // 动画 id 用路径而不是下标，避免列表重排后继承到别的图标上。
            let icon_scale = icon_selected_scale(ui, &sel_key, selected, animations)
                * icon_pop_scale(ui, &sel_key, animations);
            // 以图标中心等比缩放，不做任何裁剪；格子留白足够，放大后不会碰到相邻格子。
            let draw_rect = icon_anim_draw_rect(icon_rect, icon_scale);
            let label_top = item_label_top(icon_rect, self.cfg.desktop.label_gap, k);
            let label_font_size = model::label_font_for_icon(c.icon);
            let label_family = egui::FontFamily::Name("zh_bold".into());
            let label_layout = if show_labels {
                let max_w = item_label_max_w(c.w, k);
                let lines = self.label_cache.lines(
                    item.display_name(),
                    true,
                    max_w,
                    label_font_size,
                    |text| {
                        measure_text_width_in(
                            ui.painter(),
                            text,
                            label_font_size,
                            label_family.clone(),
                        )
                    },
                );
                let clip = cell.intersect(ui.painter().clip_rect());
                Some(LabelLayout::new(
                    ui.painter(),
                    &lines,
                    cell.center().x,
                    label_top,
                    max_w,
                    label_font_size,
                    label_family,
                    clip,
                ))
            } else {
                None
            };
            // 选中/悬停框：静态几何，基础尺寸按「未放大图标 + padding」预留放大空间，
            // 框本身不再随动效伸缩。放大后的图标正好占用这段 padding、完整落在框内；
            // 框宽限制在格子内缩范围内，相邻两个同时选中的框之间不会重叠。
            // 名称、命中区和双击判定仍然使用未缩放的矩形。
            let item_rect =
                desk_item_frame_rect(cell, icon_rect, c.icon, label_layout.as_ref(), k, pp);
            // 选中底色与盒子内图标同一份实现。
            paint_item_selected_fill(
                ui.painter(),
                &pal,
                item_rect,
                item_state_radius(k),
                selected,
            );
            draw_icon(ui.painter(), draw_rect, tex, item.is_dir, &item.name, &pal);
            let target = LabelTarget::desktop(index);
            let editing = self.name_edit.as_ref().is_some_and(|e| e.target == target);
            if editing {
                let fallback_w = item_label_max_w(c.w, k);
                let fallback = Rect::from_min_size(
                    egui::pos2(cell.center().x - fallback_w * 0.5, label_top),
                    egui::vec2(
                        fallback_w,
                        label_font_size * model::LABEL_LINE_RATIO * model::LABEL_MAX_LINES as f32,
                    ),
                )
                .intersect(cell);
                self.name_edit_zone =
                    Some(label_layout.as_ref().map(|l| l.zone).unwrap_or(fallback));
                self.name_edit_font = label_font_size;
            }
            // 名称区域内按下进入文本选择模式；图标主体仍走原有的打开/拖拽交互。
            let icon_zone =
                Rect::from_min_max(cell.min, egui::pos2(cell.max.x, label_top.min(cell.max.y)))
                    .intersect(cell);
            let icon_resp = ui.interact(
                icon_zone,
                Id::unique(("desk-item", index)),
                Sense::click_and_drag(),
            );
            // 编辑中把标签交互让给文本框，避免框选/右键与编辑抢事件。
            let label_resp = if editing {
                None
            } else {
                label_layout.as_ref().and_then(|lay| {
                    (lay.zone.width() > 0.5 && lay.zone.height() > 0.5).then(|| {
                        ui.interact(
                            lay.zone,
                            Id::unique(("desk-label", index)),
                            Sense::click_and_drag(),
                        )
                    })
                })
            };
            if !editing {
                if let (Some(layout), Some(lresp)) = (&label_layout, &label_resp) {
                    handle_label_selection(&mut self.text_sel, ui, target, layout, lresp);
                }
            }
            let hovered = item_hovered(&icon_resp, label_resp.as_ref());
            let item_clicked =
                icon_resp.clicked() || label_resp.as_ref().is_some_and(|r| r.clicked());
            if item_clicked {
                clicked_index = Some(index);
            }
            if let (Some(layout), false) = (&label_layout, editing) {
                let sel = self
                    .text_sel
                    .target
                    .filter(|t| *t == target)
                    .map(|_| self.text_sel.range());
                // 桌面名称固定白字 + 黑描边：不再跟随壁纸判定，任何底色上都有清晰轮廓。
                layout.paint_outlined(ui.painter(), sel);
            }
            // 选中项不再叠 hover 描边，避免「选中填充 + hover 边框」看起来像双线。
            paint_item_outline(
                ui.painter(),
                &pal,
                item_rect,
                item_state_radius(k),
                k,
                ItemStates {
                    selected,
                    hovered,
                    focused: false,
                },
            );
            if icon_resp.double_clicked() {
                if animations {
                    trigger_icon_pop(ui, &sel_key);
                }
                actions.push(UiAction::Open(item.path.clone()));
            }
            let secondary = icon_resp.secondary_clicked()
                || label_resp.as_ref().is_some_and(|r| r.secondary_clicked());
            if secondary {
                log::info!(
                    "菜单[t={}] UI 图标 secondary_clicked path={}",
                    crate::platform::shell_menu::now_ms(),
                    item.path.display()
                );
                if let Some(pos) = ui.input(|i| i.pointer.latest_pos()) {
                    let multi = self.desk_selected.contains(&model::path_key(&item.path))
                        && self.desk_selected.len() > 1;
                    secondary_sel = Some((index, pos, multi));
                }
            }
            if let Some(lresp) = &label_resp {
                if lresp.double_clicked() {
                    // 双击名称进入行内重命名；图标主体双击仍是打开。
                    // 系统项（此电脑）没有真实文件名，双击名称按打开处理。
                    if item.is_system() {
                        if animations {
                            trigger_icon_pop(ui, &sel_key);
                        }
                        actions.push(UiAction::Open(item.path.clone()));
                    } else {
                        actions.push(UiAction::BeginRename {
                            box_idx: None,
                            item: index,
                        });
                    }
                } else if lresp.clicked()
                    && selected
                    && self.desk_selected.len() == 1
                    && !item.is_system()
                    && !ui.input(|i| i.modifiers.shift || i.modifiers.command)
                {
                    // 已选中的单项再次点击名称：进入行内重命名（与资源管理器一致）。
                    // `selected` 取自点击前的状态，首次单击只会选中，不会误入编辑态。
                    actions.push(UiAction::BeginRename {
                        box_idx: None,
                        item: index,
                    });
                }
            }
            // 系统项没有磁盘路径，不能进入盒子；但在桌面棋盘内可以拖动换格
            // （位置只写 `desktop.slots`，不涉及文件引用），拖进盒子由落点判定明确拒绝。
            if icon_resp.drag_started() && ui.input(|i| i.pointer.any_down()) {
                let pos = ui
                    .input(|i| i.pointer.interact_pos())
                    .unwrap_or(cell.center());
                let key = model::path_key(&item.path);
                if self.desk_selected.len() > 1 && self.desk_selected.contains(&key) {
                    // 拖动的是多选整组中的一员：整组一起走（保持相对位置）。
                    let paths: Vec<PathBuf> = items
                        .iter()
                        .filter(|it| self.desk_selected.contains(&model::path_key(&it.path)))
                        .map(|it| it.path.clone())
                        .collect();
                    self.drag = DragKind::Items {
                        paths,
                        icon: tex,
                        size: icon_rect.width(),
                        from_box: None,
                        anchor: item.path.clone(),
                    };
                    log::info!(
                        "[drag] 开始桌面整组拖动：{} 项，锚点 {} @{:.1},{:.1}",
                        self.desk_selected.len(),
                        item.path.display(),
                        pos.x,
                        pos.y
                    );
                } else {
                    self.drag = DragKind::Item {
                        path: item.path.clone(),
                        icon: tex,
                        size: icon_rect.width(),
                        from_box: None,
                    };
                    log::info!(
                        "[drag] 开始桌面拖动：{} @{:.1},{:.1}",
                        item.path.display(),
                        pos.x,
                        pos.y
                    );
                }
            }
        }
        if let Some(index) = clicked_index {
            // 点击桌面条目：盒子多选退出（同一时间只有一个选区上下文）。
            self.clear_box_selection_all();
            self.group_menu = None;
            self.apply_desk_click(index, mods);
        } else if let Some((index, pos, multi)) = secondary_sel {
            self.clear_box_selection_all();
            self.group_menu = None;
            if multi {
                let paths = self.desktop_selected_paths();
                self.desk_marquee = None;
                self.group_menu = Some(GroupMenu {
                    box_idx: None,
                    paths: paths.clone(),
                    pos,
                });
                log::info!("[menu] 桌面整组右键：{} 项", paths.len());
            } else {
                // 右键单条：先把选区收敛到该条，再走原生菜单。
                self.apply_desk_click_plain(index);
                let s = self.scale.max(1.0);
                let x = self.overlay.x + (pos.x * s).round() as i32;
                let y = self.overlay.y + (pos.y * s).round() as i32;
                actions.push(UiAction::ShowShellMenu {
                    box_idx: None,
                    item: index,
                    x,
                    y,
                });
            }
        }
    }

    fn draw_boxes(&mut self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        let mut idx = 0;
        while idx < self.cfg.boxes.len() {
            if !self.cfg.boxes[idx].closed {
                self.draw_box(ui, idx, actions);
            }
            idx += 1;
        }
    }

    fn draw_box(&mut self, ui: &mut egui::Ui, idx: usize, actions: &mut Vec<UiAction>) {
        let pal = self.box_palette(idx);
        let scale = self.scale.max(1.0);
        let Some(box_cfg) = self.cfg.boxes.get(idx).cloned() else {
            return;
        };
        // 盒子内容按"所属显示器"的 DPI 渲染：物理几何仍用窗口 pp 换算，
        // 文字/按钮/圆角等逻辑尺寸按该屏缩放系数 k 还原，混合 DPI 下跨屏不模糊、不变形。
        let k = self.ui_k_at(box_cfg.x + box_cfg.w * 0.5, box_cfg.y + box_cfg.h * 0.5);
        let header_h = HEADER_H * k;
        let pad = PAD * k;
        let btn = BTN * k;
        let radius = (RADIUS as f32 * k).round() as u8;
        // 收起时把窗口高度真正压到标题栏；展开高度始终保存在 box_cfg.h 里，
        // 收起/展开都不会改写它，因此恢复后几何与滚动位置都不变。
        let expanded_h = box_cfg.h / scale;
        let collapsed_h = header_h;
        let t = if self.cfg.desktop.animations {
            crate::ui::tokens::animate_bool(
                ui.ctx(),
                Id::unique(("box-fold-anim", idx)),
                !box_cfg.collapsed,
                crate::ui::tokens::M_ENTER,
                crate::ui::tokens::ease_enter,
            )
        } else if box_cfg.collapsed {
            0.0
        } else {
            1.0
        };
        let rect = Rect::from_min_size(
            egui::pos2(box_cfg.x / scale, box_cfg.y / scale),
            egui::vec2(
                box_cfg.w / scale,
                collapsed_h + (expanded_h - collapsed_h) * t,
            ),
        );
        let header = Rect::from_min_size(rect.min, egui::vec2(rect.width(), header_h));
        let body = Rect::from_min_max(
            egui::pos2(rect.left() + pad, rect.top() + header_h),
            egui::pos2(rect.right() - pad, rect.bottom() - pad),
        );
        let fill = Color32::from_rgba_unmultiplied(
            box_cfg.color[0],
            box_cfg.color[1],
            box_cfg.color[2],
            box_cfg.alpha,
        );
        let hovered = ui.rect_contains_pointer(rect);
        // hover 阴影/亮度过渡：只在过渡期间由 egui 请求重绘，静止后不再产生帧。
        let hover_t = if self.cfg.desktop.animations {
            crate::ui::tokens::animate_bool(
                ui.ctx(),
                Id::unique(("box-hover", idx)),
                hovered,
                crate::ui::tokens::M_BASE,
                crate::ui::tokens::ease_standard,
            )
        } else if hovered {
            1.0
        } else {
            0.0
        };
        theme::paint_card_body(ui.painter(), rect, radius, fill, hover_t, &pal);
        if t > 0.01 {
            // 标题栏用顶点色渐变（Mesh），不铺任何整屏纹理。
            // 用「叠白」代替 gamma 提亮：浅色壁纸与低不透明度下不会过曝。
            theme::paint_header_gradient(
                ui.painter(),
                header,
                radius,
                crate::ui::tokens::tint_over(fill, Color32::WHITE, 0.10 + 0.02 * hover_t),
                crate::ui::tokens::tint_over(fill, Color32::WHITE, 0.03),
            );
            // 标题栏底部 1px 发丝线，明确标题与内容的层级。
            let hair = Rect::from_min_max(
                egui::pos2(header.left() + radius as f32, header.bottom() - k),
                egui::pos2(header.right() - radius as f32, header.bottom()),
            );
            ui.painter().rect_filled(hair, 0, pal.border);
        }

        // 拖动条目悬停在「别的」盒子上：提示可接收（蓝）或不可接收（红）。
        // 同盒拖动不显示接收高亮，避免与盒内排序的落点预览混淆。
        let drag_src = self.drag_item_source();
        let dropping = drag_src
            .as_ref()
            .is_some_and(|(_, from)| *from != Some(idx))
            && hovered;
        let reject = if dropping {
            drag_src
                .as_ref()
                .and_then(|(paths, _)| self.box_drop_reject(idx, paths))
        } else {
            None
        };
        let stroke = if dropping {
            let color = if reject.is_some() {
                crate::ui::tokens::DANGER
            } else {
                pal.accent
            };
            Stroke::new((2.0 * k).max(1.0), color)
        } else if hovered && !box_cfg.locked {
            Stroke::new(
                (1.0 * k).max(1.0),
                crate::ui::tokens::with_alpha(pal.accent, 102),
            )
        } else {
            let hc = crate::ui::tokens::high_contrast_text();
            Stroke::new(
                ((if hc.is_some() { 2.0 } else { 1.0 }) * k).max(1.0),
                hc.unwrap_or(pal.border),
            )
        };
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(radius),
            stroke,
            egui::StrokeKind::Inside,
        );

        // 标题栏：拖动、重命名、右键菜单；原生菜单显示期间不挂 egui 菜单，避免两套并存。
        let head = ui.interact(
            header,
            Id::unique(("box-head", idx)),
            Sense::click_and_drag(),
        );
        if head.double_clicked() {
            actions.push(UiAction::RenameBox(idx));
        }
        if !crate::platform::shell_menu::menu_open() {
            let invalid = self.boxes.get(idx).map_or(0, |rt| rt.invalid.len());
            head.context_menu(|ui| box_menu(ui, idx, &box_cfg, invalid, actions));
        }
        if head.drag_started() && !box_cfg.locked {
            let pos = ui
                .input(|i| i.pointer.interact_pos())
                .unwrap_or(header.center());
            self.drag = DragKind::BoxMove {
                idx,
                grab: pos - rect.min,
            };
        }

        // 右上角按钮
        let by = header.center().y;
        let mut bx = rect.right() - pad - btn * 0.5;
        let close_rect = Rect::from_center_size(egui::pos2(bx, by), Vec2::splat(btn));
        bx -= btn + 4.0 * k;
        let lock_rect = Rect::from_center_size(egui::pos2(bx, by), Vec2::splat(btn));
        bx -= btn + 4.0 * k;
        let color_rect = Rect::from_center_size(egui::pos2(bx, by), Vec2::splat(btn));
        bx -= btn + 4.0 * k;
        let collapse_rect = Rect::from_center_size(egui::pos2(bx, by), Vec2::splat(btn));
        let now_ts = crate::reminder::scheduler::now_secs();
        let zone = crate::reminder::time::SystemZone;
        // 标题栏到期提示：仅统计「已到期且未完成」，数字跟着条目自增自减。
        let daily_minute = crate::reminder::scheduler::settings().daily_minute;
        let due_count = box_cfg
            .todos
            .iter()
            .filter(|t| crate::reminder::is_overdue(t, now_ts, &zone, daily_minute))
            .count();
        let due_badge = (due_count > 0).then(|| due_count.to_string());
        let due_badge_w = due_badge.as_ref().map_or(0.0, |text| {
            ui.painter()
                .layout_no_wrap(text.clone(), FontId::proportional(11.0 * k), DUE_DANGER)
                .size()
                .x
                + 14.0 * k
        });
        // 标题只用按钮左侧的剩余宽度：不设最小宽度，窄盒子上宁可少显示几个字，
        // 也不能让标题压到折叠按钮或把它顶出标题栏。
        let title_w = (collapse_rect.left() - rect.left() - pad - 8.0 * k - due_badge_w).max(0.0);
        let title_left = rect.left() + pad;
        let title_rect = Rect::from_min_max(
            egui::pos2(title_left, header.top() + 3.0 * k),
            egui::pos2(title_left + title_w, header.bottom() - 3.0 * k),
        );
        if self.box_name_edit.as_ref().is_some_and(|e| e.idx == idx) {
            self.draw_box_name_editor(ui, idx, title_rect, k);
        } else {
            let title = box_title_display(&box_cfg.name, box_cfg.collapsed, self.box_count(idx));
            let font = FontId::proportional(14.0 * k);
            paint_title(
                ui.painter(),
                egui::pos2(title_left, by),
                &title,
                title_w,
                font,
                pal.text,
            );
            // 名称被截断时，悬停标题栏可看到完整名称。
            ui.interact(title_rect, Id::unique(("box-title", idx)), Sense::hover())
                .on_hover_text(box_cfg.name.clone());
        }
        if let Some(text) = &due_badge {
            let right = collapse_rect.left() - 6.0 * k;
            let galley = ui.painter().layout_no_wrap(
                text.clone(),
                FontId::proportional(11.0 * k),
                DUE_DANGER,
            );
            let text_left = right - galley.size().x;
            ui.painter().galley(
                egui::pos2(text_left, by - galley.size().y * 0.5),
                galley,
                DUE_DANGER,
            );
            ui_icons::paint_dot(
                ui.painter(),
                egui::pos2(text_left - 5.0 * k, by),
                2.0 * k,
                DUE_DANGER,
            );
        }
        if glyph_button(
            ui,
            close_rect,
            ("box-close", idx),
            ui_icons::Icon::Close,
            pal.text_dim,
            &pal,
        ) {
            // 关闭 ≠ 删除：× 只隐藏盒子，内容/几何/样式全部保留。
            actions.push(UiAction::CloseBox(idx));
        }
        if lock_button(ui, lock_rect, ("box-lock", idx), box_cfg.locked, &pal) {
            actions.push(UiAction::ToggleLock(idx));
        }
        if palette_button(ui, color_rect, ("box-color", idx), box_cfg.color, &pal) {
            actions.push(UiAction::ColorBox(idx));
        }
        // 折叠用自绘折线箭头，不再依赖 GB2312 字形，尺寸与线宽和其余按钮一致。
        let collapse_icon = if box_cfg.collapsed {
            ui_icons::Icon::ChevronDown
        } else {
            ui_icons::Icon::ChevronUp
        };
        if glyph_button(
            ui,
            collapse_rect,
            ("box-fold", idx),
            collapse_icon,
            pal.text_dim,
            &pal,
        ) {
            actions.push(UiAction::ToggleCollapse(idx));
        }

        // 盒子空白区右键：与标题栏同一套盒子菜单。
        // 本响应先于条目内容注册，条目自身的右键命中优先级更高，不会抢占条目菜单。
        // `click_and_drag` 同时承载「点空白取消选择」和「框选」。
        let mut body_resp = None;
        if t > 0.01 && body.height() > 8.0 && !crate::platform::shell_menu::menu_open() {
            let invalid = self.boxes.get(idx).map_or(0, |rt| rt.invalid.len());
            let resp = ui.interact(body, Id::unique(("box-body", idx)), Sense::click_and_drag());
            resp.context_menu(|ui| box_menu(ui, idx, &box_cfg, invalid, actions));
            body_resp = Some(resp);
        }

        // 展开/折叠：高度由上面的 t 驱动；内容只在盒子区域还有空间时绘制，
        // 收起后不再布局内容，但 egui 会保留 ScrollArea 的滚动位置，展开即恢复。
        if t > 0.01 && body.height() > 8.0 {
            ui.scope(|ui| {
                ui.multiply_opacity(t);
                match box_cfg.kind {
                    BoxKind::Clipboard => self.draw_clip_box(ui, idx, body, &box_cfg, actions, k),
                    BoxKind::Todo => self.draw_todo_box(ui, idx, body, &box_cfg, actions, k),
                    _ => self.draw_box_items(ui, idx, body, &box_cfg, actions, body_resp.as_ref()),
                }
            });
        }

        // 缩放：左/右/下三边 + 四角。命中带 6 逻辑点、随所属屏 DPI 缩放；
        // 注册在标题栏与图标之后，因此重叠处命中优先级由缩放句柄取得。
        // 收起状态不参与缩放，避免把收起的矮高度写回展开高度。
        if !box_cfg.locked && !box_cfg.collapsed {
            let hit = EDGE_HIT * k;
            let half = hit * 0.5;
            let (left, right, top, bottom) = (rect.left(), rect.right(), rect.top(), rect.bottom());
            let handles: [(u8, Rect, egui::CursorIcon); 8] = [
                (
                    EDGE_LEFT,
                    Rect::from_min_max(
                        egui::pos2(left - half, top + hit),
                        egui::pos2(left + half, bottom - hit),
                    ),
                    egui::CursorIcon::ResizeHorizontal,
                ),
                (
                    EDGE_RIGHT,
                    Rect::from_min_max(
                        egui::pos2(right - half, top + hit),
                        egui::pos2(right + half, bottom - hit),
                    ),
                    egui::CursorIcon::ResizeHorizontal,
                ),
                (
                    EDGE_TOP,
                    Rect::from_min_max(
                        egui::pos2(left + hit, top - half),
                        egui::pos2(right - hit, top + half),
                    ),
                    egui::CursorIcon::ResizeVertical,
                ),
                (
                    EDGE_BOTTOM,
                    Rect::from_min_max(
                        egui::pos2(left + hit, bottom - half),
                        egui::pos2(right - hit, bottom + half),
                    ),
                    egui::CursorIcon::ResizeVertical,
                ),
                (
                    EDGE_LEFT | EDGE_TOP,
                    Rect::from_center_size(egui::pos2(left, top), Vec2::splat(hit)),
                    egui::CursorIcon::ResizeNwSe,
                ),
                (
                    EDGE_RIGHT | EDGE_TOP,
                    Rect::from_center_size(egui::pos2(right, top), Vec2::splat(hit)),
                    egui::CursorIcon::ResizeNeSw,
                ),
                (
                    EDGE_LEFT | EDGE_BOTTOM,
                    Rect::from_center_size(egui::pos2(left, bottom), Vec2::splat(hit)),
                    egui::CursorIcon::ResizeNeSw,
                ),
                (
                    EDGE_RIGHT | EDGE_BOTTOM,
                    Rect::from_center_size(egui::pos2(right, bottom), Vec2::splat(hit)),
                    egui::CursorIcon::ResizeNwSe,
                ),
            ];
            for (tag, hr, cursor) in handles {
                let resp = ui.interact(
                    hr,
                    Id::unique(("box-resize", idx, tag as u16)),
                    Sense::drag(),
                );
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(cursor);
                }
                if resp.drag_started() {
                    let pos = ui
                        .input(|i| i.pointer.interact_pos())
                        .unwrap_or(hr.center());
                    self.drag = DragKind::BoxResize {
                        idx,
                        edges: tag,
                        start: (box_cfg.x, box_cfg.y, box_cfg.w, box_cfg.h),
                        origin: pos,
                    };
                }
            }

            // 右下角的斜纹仅作视觉提示，实际命中由上面的四角/四边负责。
            let active = matches!(self.drag, DragKind::BoxResize { idx: i, .. } if i == idx);
            let color = if active { pal.accent } else { pal.text_dim };
            for line in 0..3 {
                let off = (4.0 + line as f32 * 4.0) * k;
                ui.painter().line_segment(
                    [
                        egui::pos2(rect.right() - off, rect.bottom() - 2.0 * k),
                        egui::pos2(rect.right() - 2.0 * k, rect.bottom() - off),
                    ],
                    Stroke::new((1.0 * k).max(1.0), color),
                );
            }
        }
    }

    fn draw_box_items(
        &mut self,
        ui: &mut egui::Ui,
        idx: usize,
        body: Rect,
        box_cfg: &BoxConfig,
        actions: &mut Vec<UiAction>,
        body_resp: Option<&egui::Response>,
    ) {
        let pal = self.box_palette(idx);
        let scale = self.scale.max(1.0);
        let show_labels = self.cfg.desktop.show_labels;
        let animations = self.cfg.desktop.animations;
        let primary = self.primary_scale();
        let s = self.monitor_scale_at(box_cfg.x + box_cfg.w * 0.5, box_cfg.y + box_cfg.h * 0.5);
        let k = (s / scale).max(0.1);
        // 绘制尺寸跟随当前配置（立即重排）；纹理请求尺寸跟随已合并的 tex_icon_size。
        let icon_cfg = self.icon_px_on(s);
        let tex_icon_cfg = self.tex_icon_px_on(s);
        let icon = icon_cfg as f32 / scale;
        let gap = (self.cfg.desktop.spacing as f32 / primary) * s / scale;
        // 名称字号与标签区高度跟随图标逻辑尺寸联动（与桌面图标同一套换算）。
        let label_font = model::label_font_for_icon(icon);
        let label_h = if show_labels {
            model::label_block_height(label_font, self.cfg.desktop.label_gap * k)
        } else {
            0.0
        };
        let total = self.boxes.get(idx).map(|b| b.items.len()).unwrap_or(0);
        // 类型 tab 只做「显示筛选」：文件/普通盒按文件大类，快捷方式盒按软件类型，
        // 目录盒全是文件夹、剪贴板/待办有各自的标签，故不显示。
        let is_file_tabs = matches!(box_cfg.kind, BoxKind::Files | BoxKind::Normal);
        let is_soft_tabs = box_cfg.kind == BoxKind::Shortcuts;
        let mut list = body;
        if total > 0 && (is_file_tabs || is_soft_tabs) {
            // 只保留真实存在的分类，并按数量从多到少排序；「全部」始终在最前。
            let mut expanded = self.boxes[idx].tabs_expanded;
            let clicked = if is_file_tabs {
                let filter = box_cfg.file_filter;
                let counts = self.boxes[idx].file_counts();
                let tabs = model::visible_file_tabs(&counts, filter);
                let chips: Vec<(String, bool)> = tabs
                    .iter()
                    .map(|(f, n)| {
                        let label = if *n > 0 {
                            format!("{} {}", f.label(), *n)
                        } else {
                            f.label().to_string()
                        };
                        (label, *f == filter)
                    })
                    .collect();
                let (clicked, tabs_h) =
                    draw_type_tabs(ui, body, &pal, k, ("file-tab", idx), &chips, &mut expanded);
                list = Rect::from_min_max(egui::pos2(body.left(), body.top() + tabs_h), body.max);
                clicked.map(|i| UiAction::SetFileFilter(idx, tabs[i].0))
            } else {
                let filter = box_cfg.soft_filter;
                let counts = self.boxes[idx].soft_counts();
                let tabs = crate::software::visible_tabs(&counts, filter);
                let chips: Vec<(String, bool)> = tabs
                    .iter()
                    .map(|(f, n)| {
                        let label = if *n > 0 {
                            format!("{} {}", f.label(), *n)
                        } else {
                            f.label().to_string()
                        };
                        (label, *f == filter)
                    })
                    .collect();
                let (clicked, tabs_h) =
                    draw_type_tabs(ui, body, &pal, k, ("soft-tab", idx), &chips, &mut expanded);
                list = Rect::from_min_max(egui::pos2(body.left(), body.top() + tabs_h), body.max);
                clicked.map(|i| UiAction::SetSoftFilter(idx, tabs[i].0))
            };
            self.boxes[idx].tabs_expanded = expanded;
            if let Some(action) = clicked {
                actions.push(action);
            }
        }
        // 内容区顶部留白：首行选中框会以图标顶部为基准向上外扩
        // `DESK_ITEM_FRAME_PAD`，若不加留白，框的上沿会被内容区裁剪线切掉。
        // 留白只下移条目、不缩小布局可用高度，可容纳行数保持不变（多出的高度进入滚动）。
        let top_pad = (DESK_ITEM_FRAME_PAD * k).max(1.0);
        let filtered = self.box_filtered_indices(idx);
        let count = filtered.len();
        let invalid = self.boxes[idx].invalid.len();
        if total == 0 {
            let msg = if invalid > 0 {
                crate::i18n::trf("{} 个引用已失效（源文件不存在或不可读）", &[&invalid])
            } else {
                crate::i18n::tr("把桌面图标拖进盒子即可收纳（文件保持原位）").into()
            };
            // 空状态提示按列表宽度自动换行并整体居中，长文案不会越出盒子左右边界。
            let wrap_w = (list.width() - 24.0 * k).max(40.0 * k);
            let galley =
                ui.painter()
                    .layout(msg, FontId::proportional(12.5 * k), pal.text_dim, wrap_w);
            let pos = list.center() - galley.size() * 0.5;
            ui.painter().galley(pos, galley, pal.text_dim);
            return;
        }
        if invalid > 0 {
            ui.painter().text(
                egui::pos2(list.left() + 4.0 * k, list.bottom() - 2.0 * k),
                Align2::LEFT_BOTTOM,
                crate::i18n::trf("{} 个引用已失效", &[&invalid]),
                FontId::proportional(11.0 * k),
                crate::ui::tokens::danger_soft(),
            );
        }
        if count == 0 {
            let center = list.center();
            ui.painter().text(
                egui::pos2(center.x, center.y - 8.0 * k),
                Align2::CENTER_CENTER,
                crate::i18n::tr("该分类下暂无项目"),
                FontId::proportional(12.5 * k),
                pal.text_dim,
            );
            ui.painter().text(
                egui::pos2(center.x, center.y + 9.0 * k),
                Align2::CENTER_CENTER,
                crate::i18n::tr("把文件拖进来试试"),
                FontId::proportional(11.5 * k),
                crate::ui::tokens::with_alpha(pal.text_dim, 179),
            );
            self.boxes[idx].scroll = 0.0;
            return;
        }
        let view = box_cfg.view;
        let row_h = (30.0 * k).max(18.0);
        // 缩略图视图用更大的格子；列表视图一行一项，不使用网格。
        let thumb_icon = (icon * 2.0).max(76.0 * k);
        let grid = match view {
            BoxView::Thumb => model::grid_layout(
                list.width(),
                list.height(),
                thumb_icon,
                label_h,
                gap,
                12.0 * k,
                count,
            ),
            _ => model::grid_layout(
                list.width(),
                list.height(),
                icon,
                label_h,
                gap,
                10.0 * k,
                count,
            ),
        };
        let content_h = match view {
            BoxView::List => top_pad + count as f32 * row_h,
            _ => top_pad + grid.cell_h * grid.total_rows_for(count) as f32 + grid.padding,
        };
        let max_scroll = (content_h - list.height()).max(0.0);
        // 筛选切换或条目减少后，旧偏移可能越界：每帧先夹回合法范围。
        self.boxes[idx].scroll = self.boxes[idx].scroll.min(max_scroll);
        if content_h > list.height() {
            let delta = ui.input(|i| i.smooth_scroll_delta.y);
            if ui.rect_contains_pointer(list) && delta.abs() > 0.5 {
                let scroll = self.boxes[idx].scroll;
                self.boxes[idx].scroll = (scroll - delta).clamp(0.0, max_scroll);
            }
        }
        let scroll = self.boxes[idx].scroll;
        // 键盘导航换算所需的布局快照（每帧写入，方向键事件时无需重算布局）。
        {
            let rt = &mut self.boxes[idx];
            rt.nav_cols = if view == BoxView::List {
                1
            } else {
                grid.cols.max(1)
            };
            rt.nav_row_h = row_h;
            rt.nav_list = list;
            rt.nav_cell = if view == BoxView::List {
                egui::vec2(list.width(), row_h)
            } else {
                egui::vec2(grid.cell_w, grid.cell_h)
            };
            rt.nav_origin = list.min + egui::vec2(0.0, top_pad);
            rt.nav_view = view;
        }
        // 空白区点击取消选择；空白区拖动开始框选（条目自身优先获得拖动命中）。
        let mods = ui.input(|i| i.modifiers);
        let body_clicked = body_resp.is_some_and(|r| r.clicked());
        if let Some(resp) = body_resp {
            if resp.drag_started() {
                if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                    self.marquee = Some(Marquee {
                        box_idx: idx,
                        start: pos,
                        current: pos,
                        additive: mods.command,
                    });
                }
            }
        }
        if let Some(m) = self.marquee.as_mut() {
            if m.box_idx == idx {
                if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                    m.current = pos;
                }
            }
        }

        let (first, last) = match view {
            BoxView::List => {
                let scroll_eff = (scroll - top_pad).max(0.0);
                let first = (scroll_eff / row_h).floor() as usize;
                let last =
                    (((scroll_eff + list.height()) / row_h).ceil() as usize + 1).min(count);
                (first.min(count), last)
            }
            _ => {
                let (first_row, last_row) = model::visible_row_range(
                    &grid,
                    (scroll - top_pad).max(0.0),
                    list.height(),
                    count,
                );
                (
                    first_row.saturating_mul(grid.cols),
                    last_row.saturating_mul(grid.cols).min(count),
                )
            }
        };

        let painter = ui.painter().with_clip_rect(list);
        let icon_tx = &self.icon_tx;
        let items = &self.boxes[idx].items;
        let selected_keys = &self.boxes[idx].selected;
        // 同盒拖动时高亮目标格；落点判定与释放共用 box_drop_display_index。
        let same_box_drag = match &self.drag {
            DragKind::Item {
                from_box: Some(from),
                ..
            }
            | DragKind::Items {
                from_box: Some(from),
                ..
            } => *from == idx,
            _ => false,
        };
        // 落点命中文件夹时由文件夹高亮接管，不提示重排格。
        let drop_hint = if same_box_drag && self.folder_drop.is_none() {
            ui.input(|i| i.pointer.interact_pos())
                .and_then(|p| self.box_drop_display_index(idx, p))
        } else {
            None
        };
        let folder_drop_key = self.folder_drop.as_deref().map(model::path_key);
        let mut clicked_sel: Option<(usize, PathBuf, String, u64, Rect)> = None;
        // (真实下标, 路径, 屏幕物理坐标, 是否多选中的一员)
        let mut secondary_sel: Option<(usize, PathBuf, egui::Pos2, bool)> = None;
        // 性能诊断：设置 DESKNEAT_PERF=1 后，对 >=100 项的盒子记录每帧绘制耗时。
        let perf_t0 =
            (count >= 100 && std::env::var("DESKNEAT_PERF").is_ok()).then(std::time::Instant::now);
        for index in first..last {
            // index 是筛选后的显示位次；real 是盒子里的真实下标（id/操作都用它）。
            let Some(&real) = filtered.get(index) else {
                continue;
            };
            let Some(item) = items.get(real) else {
                continue;
            };
            let cell = match view {
                BoxView::List => Rect::from_min_size(
                    egui::pos2(
                        list.left(),
                        list.top() + top_pad + index as f32 * row_h - scroll,
                    ),
                    egui::vec2(list.width(), row_h),
                ),
                _ => {
                    let (cx, cy) = grid.cell_pos(index);
                    Rect::from_min_size(
                        egui::pos2(
                            list.left() + cx,
                            list.top() + top_pad + cy - scroll,
                        ),
                        egui::vec2(grid.cell_w, grid.cell_h),
                    )
                }
            };
            if !ui.is_rect_visible(cell) {
                continue;
            }
            // 命中区域裁到盒子内容区：半格滑出盒子的图标，只有露在盒内的部分可点/可拖。
            let Some(hit) =
                model::intersect_rect(rect_tuple(cell), rect_tuple(list)).map(rect_from_tuple)
            else {
                continue;
            };
            // 落点是这个文件夹：加粗高亮（释放即把文件真正移入目录）。
            if folder_drop_key
                .as_deref()
                .is_some_and(|t| model::path_key(&item.path) == t)
            {
                painter.rect_stroke(
                    cell.shrink((1.0 * k).max(1.0)),
                    CornerRadius::same((8.0 * k).round() as u8),
                    Stroke::new((2.2 * k).max(1.8), pal.accent),
                    egui::StrokeKind::Inside,
                );
            }
            let key = icon_key(item, tex_icon_cfg);
            let tex = self.textures.ensure_shell_icon(
                icon_tx,
                key,
                item.path.clone(),
                item.is_dir,
                tex_icon_cfg,
                item.system,
            );
            let icon_rect = match view {
                BoxView::List => pixel_aligned(
                    Rect::from_center_size(
                        egui::pos2(cell.left() + row_h * 0.5, cell.center().y),
                        Vec2::splat((row_h - 10.0 * k).max(12.0 * k)),
                    ),
                    scale,
                ),
                BoxView::Thumb => item_icon_rect(cell, thumb_icon, scale),
                BoxView::Icon => item_icon_rect(cell, icon, scale),
            };
            // 缩略图：后台线程用 IShellItemImageFactory 取图；未就绪时先画系统图标。
            let thumb_tex = if view == BoxView::Thumb
                && !item.is_dir
                && item.system.is_none()
                && !item.path.to_string_lossy().starts_with("::")
            {
                let px = (thumb_icon * scale).round() as u32;
                let thumb_key = format!("thumb:{px}:{}:{}", item.modified, item.path.display());
                self.textures
                    .ensure_shell_thumb(icon_tx, thumb_key, item.path.clone(), px)
            } else {
                None
            };
            // 名称几何与桌面共用同一来源；先算好才能把选中/hover 框画在内容矩形上。
            let label_top = item_label_top(icon_rect, self.cfg.desktop.label_gap, k);
            // 字重/字体族与桌面图标一致：固定粗体族，名称宽度也按粗体族测量。
            let label_family = egui::FontFamily::Name("zh_bold".into());
            let label_layout = if show_labels && view != BoxView::List {
                let max_w = item_label_max_w(cell.width(), k);
                let lines =
                    self.label_cache
                        .lines(item.display_name(), true, max_w, label_font, |text| {
                            measure_text_width_in(&painter, text, label_font, label_family.clone())
                        });
                Some(LabelLayout::new(
                    &painter,
                    &lines,
                    cell.center().x,
                    label_top,
                    max_w,
                    label_font,
                    label_family,
                    hit,
                ))
            } else {
                None
            };
            let item_key = model::path_key(&item.path);
            let selected = selected_keys.contains(&item_key);
            // 选中放大 / 双击回弹与桌面图标共用同一套动效；动效 ID 带盒子前缀，
            // 避免同一文件同时在桌面与盒子里显示时互相触发动画。
            let anim_key = format!("box{idx}:{item_key}");
            let icon_scale = icon_selected_scale(ui, &anim_key, selected, animations)
                * icon_pop_scale(ui, &anim_key, animations);
            let draw_rect = icon_anim_draw_rect(icon_rect, icon_scale);
            // 列表视图一行一项，选中框仍是整行；图标/缩略图视图用与桌面一致的选中框几何：
            // 单侧留出图标放大的空间，宽度跟随图标/名称，放大后的图标完整落在框内。
            let visual_rect = if view == BoxView::List {
                hit.shrink2(egui::vec2(2.0 * k, 1.0 * k))
            } else {
                let icon_size = if view == BoxView::Thumb {
                    thumb_icon
                } else {
                    icon
                };
                desk_item_frame_rect(cell, icon_rect, icon_size, label_layout.as_ref(), k, scale)
            };
            // 选中底色：与桌面图标同一份实现（同一 alpha、同一圆角）。
            paint_item_selected_fill(&painter, &pal, visual_rect, item_state_radius(k), selected);
            if let Some((tid, natural)) = thumb_tex {
                let fit = fit_image_rect(draw_rect, natural);
                painter.image(
                    tid,
                    fit,
                    Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                draw_icon(&painter, draw_rect, tex, item.is_dir, &item.name, &pal);
            }
            // 列表视图的「名称区」同时用于重命名编辑框定位；名称被截断时悬停显示全名。
            let mut name_rect: Option<Rect> = None;
            let mut full_name: Option<&str> = None;
            if view == BoxView::List {
                let name_x = icon_rect.right() + 8.0 * k;
                let meta = list_meta(item);
                let meta_font = FontId::proportional(11.0 * k);
                let meta_w = measure_text_width(&painter, &meta, 11.0 * k);
                let name_max = (cell.right() - 8.0 * k - meta_w - 8.0 * k - name_x).max(16.0);
                let name = fit_text(item.display_name(), name_max, 12.5 * k);
                if name != item.display_name() {
                    full_name = Some(item.display_name());
                }
                name_rect = Some(Rect::from_min_max(
                    egui::pos2(name_x, cell.top() + 3.0 * k),
                    egui::pos2(
                        cell.right() - 8.0 * k - meta_w - 8.0 * k,
                        cell.bottom() - 3.0 * k,
                    ),
                ));
                painter.text(
                    egui::pos2(name_x, cell.center().y),
                    Align2::LEFT_CENTER,
                    name,
                    FontId::proportional(12.5 * k),
                    pal.text,
                );
                painter.text(
                    egui::pos2(cell.right() - 8.0 * k, cell.center().y),
                    Align2::RIGHT_CENTER,
                    &meta,
                    meta_font,
                    pal.text_dim,
                );
            }
            let icon_zone = if view == BoxView::List {
                hit
            } else {
                Rect::from_min_max(hit.min, egui::pos2(hit.max.x, label_top.min(hit.max.y)))
                    .intersect(hit)
            };
            let target = LabelTarget::in_box(idx, real);
            let editing = self.name_edit.as_ref().is_some_and(|e| e.target == target);
            if editing {
                let fallback = if let Some(r) = name_rect {
                    r
                } else {
                    let fallback_w = item_label_max_w(cell.width(), k);
                    Rect::from_min_size(
                        egui::pos2(cell.center().x - fallback_w * 0.5, label_top),
                        egui::vec2(
                            fallback_w,
                            label_font * model::LABEL_LINE_RATIO * model::LABEL_MAX_LINES as f32,
                        ),
                    )
                    .intersect(hit)
                };
                self.name_edit_zone =
                    Some(label_layout.as_ref().map(|l| l.zone).unwrap_or(fallback));
                self.name_edit_font = if view == BoxView::List {
                    12.5 * k
                } else {
                    label_font
                };
            }
            let icon_resp = ui.interact(
                icon_zone,
                Id::unique(("box-item", idx, real)),
                Sense::click_and_drag(),
            );
            let label_resp = if editing {
                None
            } else {
                label_layout.as_ref().and_then(|lay| {
                    (lay.zone.width() > 0.5 && lay.zone.height() > 0.5).then(|| {
                        ui.interact(
                            lay.zone,
                            Id::unique(("box-label", idx, real)),
                            Sense::click_and_drag(),
                        )
                    })
                })
            };
            if !editing {
                if let (Some(layout), Some(lresp)) = (&label_layout, &label_resp) {
                    handle_label_selection(&mut self.text_sel, ui, target, layout, lresp);
                }
            }
            let hovered = item_hovered(&icon_resp, label_resp.as_ref());
            if icon_resp.clicked() || label_resp.as_ref().is_some_and(|r| r.clicked()) {
                let name = item.display_name().to_string();
                clicked_sel = Some((real, item.path.clone(), name, item.modified, hit));
            }
            if let (Some(full), true) = (full_name, hovered) {
                icon_resp.clone().on_hover_text(full.to_owned());
            }
            if let (Some(layout), false) = (&label_layout, editing) {
                let sel = self
                    .text_sel
                    .target
                    .filter(|t| *t == target)
                    .map(|_| self.text_sel.range());
                // 与桌面图标一致：固定白字黑描边，不随壁纸色调、hover 状态变化。
                layout.paint_outlined(&painter, sel);
            }
            // hover / 选中与桌面共用同一份绘制：hover 层只在未选中时出现。
            paint_item_outline(
                &painter,
                &pal,
                visual_rect,
                item_state_radius(k),
                k,
                ItemStates {
                    selected,
                    hovered,
                    focused: false,
                },
            );
            // 落点框直接复用本条目已经画好的内容框几何（与不拖动的图标一致），
            // 不再另算一份整格矩形，避免拖动中边框下坠、底部多出空白。
            if drop_hint == Some(index) {
                painter.rect_stroke(
                    visual_rect,
                    item_state_radius(k),
                    Stroke::new((1.6 * k).max(1.0), pal.accent),
                    egui::StrokeKind::Inside,
                );
            }
            if icon_resp.double_clicked() {
                if animations {
                    trigger_icon_pop(ui, &anim_key);
                }
                actions.push(UiAction::Open(item.path.clone()));
            }
            let secondary = icon_resp.secondary_clicked()
                || label_resp.as_ref().is_some_and(|r| r.secondary_clicked());
            if secondary {
                log::info!(
                    "菜单[t={}] UI 图标 secondary_clicked path={}",
                    crate::platform::shell_menu::now_ms(),
                    item.path.display()
                );
                if let Some(pos) = ui.input(|i| i.pointer.latest_pos()) {
                    let key = model::path_key(&item.path);
                    let multi = selected_keys.len() > 1 && selected_keys.contains(&key);
                    secondary_sel = Some((real, item.path.clone(), pos, multi));
                }
            }
            if let Some(lresp) = &label_resp {
                if lresp.double_clicked() {
                    // 双击名称进入行内重命名；图标主体双击仍是打开。
                    actions.push(UiAction::BeginRename {
                        box_idx: Some(idx),
                        item: real,
                    });
                } else if lresp.clicked()
                    && selected
                    && selected_keys.len() == 1
                    && !item.is_system()
                    && !ui.input(|i| i.modifiers.shift || i.modifiers.command)
                {
                    // 已选中的单项再次点击名称：进入行内重命名（与资源管理器一致）。
                    // `selected` 取自点击前的状态，首次单击只会选中，不会误入编辑态。
                    actions.push(UiAction::BeginRename {
                        box_idx: Some(idx),
                        item: real,
                    });
                }
            }
            if icon_resp.drag_started() && ui.input(|i| i.pointer.any_down()) {
                let pos = ui
                    .input(|i| i.pointer.interact_pos())
                    .unwrap_or(cell.center());
                let key = model::path_key(&item.path);
                if selected_keys.len() > 1 && selected_keys.contains(&key) {
                    // 多选态：拖动任一选中项 = 整组移动（只移动引用）。
                    let mut paths: Vec<PathBuf> = filtered
                        .iter()
                        .filter(|&&real| {
                            selected_keys.contains(&model::path_key(&items[real].path))
                        })
                        .map(|&real| items[real].path.clone())
                        .collect();
                    if !paths.iter().any(|p| p == &item.path) {
                        paths.push(item.path.clone());
                    }
                    self.drag = DragKind::Items {
                        paths,
                        icon: tex,
                        size: icon_rect.width(),
                        from_box: Some(idx),
                        anchor: item.path.clone(),
                    };
                } else {
                    self.drag = DragKind::Item {
                        path: item.path.clone(),
                        icon: tex,
                        size: icon_rect.width(),
                        from_box: Some(idx),
                    };
                }
                log::info!(
                    "[drag] 开始盒子拖动：{} box={idx} @{:.1},{:.1}",
                    item.path.display(),
                    pos.x,
                    pos.y
                );
            }
        }
        // 框选：先画矩形（在条目之上），再在松手帧提交选区。
        let mut marquee_draw: Option<Rect> = None;
        let mut marquee_commit_now = false;
        if let Some(m) = self.marquee.as_ref() {
            if m.box_idx == idx {
                let sel = Rect::from_two_pos(m.start, m.current).intersect(list);
                marquee_draw = Some(sel);
                if body_resp.is_some_and(|r| r.drag_stopped()) {
                    marquee_commit_now = true;
                }
            }
        }
        let mut marquee_commit: Option<(Marquee, Vec<MarqueeHit>)> = None;
        if marquee_commit_now {
            if let Some(m) = self.marquee.take() {
                let sel = Rect::from_two_pos(m.start, m.current).intersect(list);
                let rectf = (sel.min.x, sel.min.y, sel.width(), sel.height());
                let mut cells: Vec<(usize, model::RectF)> = Vec::with_capacity(filtered.len());
                for (display, real) in filtered.iter().enumerate() {
                    let cell = self.box_cell_rect(idx, display);
                    cells.push((*real, (cell.min.x, cell.min.y, cell.width(), cell.height())));
                }
                let hits = model::marquee_hits(&cells, rectf);
                log::debug!(
                    "[marquee] {:?} rect={:?} cell={:?} cols={} origin={:?} scroll={} cells={} hits={}",
                    view,
                    rectf,
                    self.boxes[idx].nav_cell,
                    self.boxes[idx].nav_cols,
                    self.boxes[idx].nav_origin,
                    self.boxes[idx].scroll,
                    cells.len(),
                    hits.len()
                );
                let hit_meta: Vec<(usize, PathBuf, String, u64)> = hits
                    .iter()
                    .map(|&real| {
                        (
                            real,
                            items[real].path.clone(),
                            items[real].display_name().to_string(),
                            items[real].modified,
                        )
                    })
                    .collect();
                marquee_commit = Some((m, hit_meta));
            }
        }
        if let Some(sel) = marquee_draw {
            painter.rect_filled(
                sel,
                CornerRadius::ZERO,
                Color32::from_rgba_unmultiplied(pal.accent.r(), pal.accent.g(), pal.accent.b(), 40),
            );
            painter.rect_stroke(
                sel,
                CornerRadius::ZERO,
                Stroke::new((1.0 * k).max(1.0), pal.accent),
                egui::StrokeKind::Inside,
            );
        }

        // —— 以下不再借用 items，可以安全修改选区状态 ——
        if body_clicked {
            self.clear_box_selection_all();
            self.sel_item = None;
            self.group_menu = None;
            self.clear_desk_selection("点击盒子空白");
            self.sync_preview_hook();
        }
        if let Some((real, path, ..)) = clicked_sel {
            // 选区/预览目标统一由 apply_box_click 决定：多选时清空 sel_item，
            // 这里再无条件 select_item 会把多选状态覆盖成“最后点击项”。
            self.apply_box_click(idx, real, &path, mods);
        }
        if let Some((real, path, pos, multi)) = secondary_sel {
            if multi && !path.as_os_str().is_empty() {
                let paths = self.visible_selected_paths(idx);
                self.focus_box = Some(idx);
                self.marquee = None;
                self.group_menu = Some(GroupMenu {
                    box_idx: Some(idx),
                    paths,
                    pos,
                });
            } else {
                self.apply_box_click_plain(idx, real, &path);
                let s = self.scale.max(1.0);
                let x = self.overlay.x + (pos.x * s).round() as i32;
                let y = self.overlay.y + (pos.y * s).round() as i32;
                actions.push(UiAction::ShowShellMenu {
                    box_idx: Some(idx),
                    item: real,
                    x,
                    y,
                });
            }
        }
        if let Some((m, hit_meta)) = marquee_commit {
            // 盒内框选生效即退出桌面多选。
            self.clear_desk_selection("盒内框选");
            if !m.additive {
                self.boxes[idx].selected.clear();
            }
            for (_, path, _, _) in &hit_meta {
                self.boxes[idx].selected.insert(model::path_key(path));
            }
            if let Some((_real, path, _, _)) = hit_meta.first() {
                let key = model::path_key(path);
                self.boxes[idx].focus = Some(key.clone());
                self.boxes[idx].anchor = Some(key);
                self.focus_box = Some(idx);
            } else {
                self.focus_box = Some(idx);
            }
            // 框选（尤其 Ctrl 追加）可能选中多项：只有最终仅剩一项时才保留预览目标。
            self.sync_box_preview_after_select(idx);
        }
        if let Some(t0) = perf_t0 {
            log::info!(
                "[perf] 盒 {} 视图 {}：{} 项可见 {}，本帧绘制 {:.2} ms",
                box_cfg.name,
                view.label(),
                count,
                last.saturating_sub(first),
                t0.elapsed().as_secs_f64() * 1000.0
            );
        }
    }

    /// 剪贴板盒：与普通盒子同一套背景/标题/边框，内容来自剪贴板 store。
    fn draw_clip_box(
        &mut self,
        ui: &mut egui::Ui,
        idx: usize,
        body: Rect,
        box_cfg: &BoxConfig,
        actions: &mut Vec<UiAction>,
        k: f32,
    ) {
        let pal = self.box_palette(idx);
        let chip_h = 24.0 * k;
        let mut filter = box_cfg.clip_filter;
        // 与文件盒一致：只显示存在的类型，按数量排序并带数量标识。
        let counts: [usize; 4] = [
            self.clip_box_records.len(),
            self.clip_box_records
                .iter()
                .filter(|r| record_matches(r, ClipFilter::Text, ""))
                .count(),
            self.clip_box_records
                .iter()
                .filter(|r| record_matches(r, ClipFilter::Image, ""))
                .count(),
            self.clip_box_records
                .iter()
                .filter(|r| record_matches(r, ClipFilter::Files, ""))
                .count(),
        ];
        let mut tabs_h = 0.0;
        if counts[0] > 0 {
            let tabs = model::visible_clip_tabs(&counts, filter);
            let chips: Vec<(String, bool)> = tabs
                .iter()
                .map(|(f, n)| {
                    let label = match f {
                        ClipFilter::All => crate::i18n::tr("全部"),
                        ClipFilter::Text => crate::i18n::tr("文本"),
                        ClipFilter::Image => crate::i18n::tr("图片"),
                        ClipFilter::Files => crate::i18n::tr("文件"),
                    };
                    (format!("{label} {n}"), *f == filter)
                })
                .collect();
            let mut expanded = self.boxes[idx].tabs_expanded;
            let (clicked, h) =
                draw_type_tabs(ui, body, &pal, k, ("clip-tab", idx), &chips, &mut expanded);
            self.boxes[idx].tabs_expanded = expanded;
            tabs_h = h;
            if let Some(i) = clicked {
                filter = tabs[i].0;
                if let Some(b) = self.cfg.boxes.get_mut(idx) {
                    b.clip_filter = filter;
                }
                self.persist();
            }
        }
        // 面板移除后补齐能力：暂停/继续、清空、搜索全部搬进盒子。
        // 工具按钮放在搜索行右侧，避免窄盒子时与筛选芯片重叠。
        let tools_w = 100.0 * k;
        let search_rect = Rect::from_min_max(
            egui::pos2(body.left(), body.top() + tabs_h),
            egui::pos2(
                (body.right() - tools_w - 6.0 * k).max(body.left() + 80.0 * k),
                body.top() + tabs_h + chip_h,
            ),
        );
        let mut search = self.boxes[idx].clip_search.clone();
        let search_resp = ui.put(
            search_rect,
            egui::TextEdit::singleline(&mut search)
                .hint_text(crate::i18n::tr("搜索内容或来源"))
                .font(FontId::proportional(12.0 * k)),
        );
        if search_resp.changed() {
            self.boxes[idx].clip_search = search;
        }
        // 搜索框同样需要临时获得键盘焦点，否则叠加层收不到键入与剪贴板快捷键。
        if search_resp.clicked() && !search_resp.has_focus() {
            self.begin_text_input();
            search_resp.request_focus();
        }
        if search_resp.lost_focus() && ui.ctx().memory(|m| m.focused()).is_none() {
            self.end_text_input();
        }
        let paused = !self.cfg.clipboard.enabled;
        let pause_label = crate::i18n::tr(if paused { "继续" } else { "暂停" });
        let pause_rect = Rect::from_min_size(
            egui::pos2(body.right() - tools_w, search_rect.top()),
            egui::vec2(46.0 * k, chip_h),
        );
        let clear_rect = Rect::from_min_size(
            egui::pos2(body.right() - 50.0 * k, search_rect.top()),
            egui::vec2(46.0 * k, chip_h),
        );
        for (rect, label, action, selected) in [
            (pause_rect, pause_label, UiAction::ClipTogglePause, paused),
            (
                clear_rect,
                crate::i18n::tr("清空"),
                UiAction::ClearClipboard,
                false,
            ),
        ] {
            let resp = ui.interact(
                rect,
                Id::unique(("clip-box-tool", idx, label)),
                Sense::click(),
            );
            ui.painter().rect_filled(
                rect,
                CornerRadius::same((6.0 * k).round() as u8),
                if selected {
                    pal.accent
                } else {
                    Color32::from_rgba_unmultiplied(
                        pal.card_bg.r(),
                        pal.card_bg.g(),
                        pal.card_bg.b(),
                        150,
                    )
                },
            );
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(11.5 * k),
                if selected {
                    Color32::WHITE
                } else {
                    pal.text_dim
                },
            );
            if resp.clicked() {
                actions.push(action);
            }
        }

        let list = Rect::from_min_max(
            egui::pos2(body.left(), search_rect.bottom() + 6.0 * k),
            body.max,
        );
        if list.height() < 20.0 * k {
            return;
        }
        let needle = self.boxes[idx].clip_search.trim().to_lowercase();
        let visible: Vec<ClipRecord> = self
            .clip_box_records
            .iter()
            .filter(|r| record_matches(r, filter, &needle))
            .cloned()
            .collect();
        if visible.is_empty() {
            ui.painter().text(
                list.center(),
                Align2::CENTER_CENTER,
                if needle.is_empty() {
                    crate::i18n::tr("剪贴板历史为空，复制内容后自动出现")
                } else {
                    crate::i18n::tr("没有匹配的记录")
                },
                FontId::proportional(12.0 * k),
                pal.text_dim,
            );
            return;
        }
        let row_h = 46.0 * k;
        let row_gap = 6.0 * k;
        let content_h = visible.len() as f32 * (row_h + row_gap) - row_gap;
        let max_scroll = (content_h - list.height()).max(0.0);
        if max_scroll > 0.0 {
            let delta = ui.input(|i| i.smooth_scroll_delta.y);
            if ui.rect_contains_pointer(list) && delta.abs() > 0.1 {
                let scroll = self.boxes[idx].scroll;
                self.boxes[idx].scroll = (scroll - delta).clamp(0.0, max_scroll);
            }
        }
        let scroll = self.boxes[idx].scroll.min(max_scroll);
        let painter = ui.painter().with_clip_rect(list);
        for (i, rec) in visible.iter().enumerate() {
            let top = list.top() + i as f32 * (row_h + row_gap) - scroll;
            if top + row_h < list.top() || top > list.bottom() {
                continue;
            }
            let row = Rect::from_min_size(
                egui::pos2(list.left(), top),
                egui::vec2(list.width(), row_h),
            );
            painter.rect_filled(
                row,
                CornerRadius::same((8.0 * k).round() as u8),
                Color32::from_rgba_unmultiplied(
                    pal.card_bg.r(),
                    pal.card_bg.g(),
                    pal.card_bg.b(),
                    170,
                ),
            );
            let kind_color = match rec.kind.as_str() {
                "image" => Color32::from_rgb(110, 180, 130),
                "files" => Color32::from_rgb(214, 168, 96),
                _ => pal.accent,
            };
            // 图片记录直接用缩略图代替类型角标；缩略图未就绪或缺失时先显示占位块。
            let text_x = if rec.kind == "image" {
                let side = row_h - 8.0 * k;
                let thumb_rect = Rect::from_min_size(
                    egui::pos2(row.left() + 4.0 * k, row.top() + 4.0 * k),
                    Vec2::splat(side),
                );
                let thumb_path = rec.thumb_path.clone().or_else(|| rec.image_path.clone());
                let thumb_tex = if let Some(path) = thumb_path {
                    let px = (side * ui.ctx().pixels_per_point()).round().max(16.0) as u32;
                    // 键格式与 `thumb:<size>:<mtime>:<path>` 兼容，可参与 LRU 淘汰。
                    let key = format!("thumb:{px}:{}:{}", rec.id, path.display());
                    self.textures
                        .ensure_shell_thumb(&self.icon_tx, key, path, px)
                } else {
                    None
                };
                if let Some((tid, natural)) = thumb_tex {
                    painter.image(
                        tid,
                        fit_image_rect(thumb_rect, natural),
                        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                } else {
                    painter.rect_filled(
                        thumb_rect,
                        CornerRadius::same((6.0 * k).round() as u8),
                        Color32::from_rgba_unmultiplied(
                            kind_color.r(),
                            kind_color.g(),
                            kind_color.b(),
                            40,
                        ),
                    );
                    painter.text(
                        thumb_rect.center(),
                        Align2::CENTER_CENTER,
                        rec.kind_label(),
                        FontId::proportional(10.5 * k),
                        kind_color,
                    );
                }
                thumb_rect.right() + 10.0 * k
            } else {
                let badge = Rect::from_min_size(
                    egui::pos2(row.left() + 8.0 * k, row.top() + 8.0 * k),
                    egui::vec2(34.0 * k, 19.0 * k),
                );
                painter.rect_filled(
                    badge,
                    CornerRadius::same((5.0 * k).round() as u8),
                    Color32::from_rgba_unmultiplied(
                        kind_color.r(),
                        kind_color.g(),
                        kind_color.b(),
                        40,
                    ),
                );
                painter.text(
                    badge.center(),
                    Align2::CENTER_CENTER,
                    rec.kind_label(),
                    FontId::proportional(10.5 * k),
                    kind_color,
                );
                badge.right() + 10.0 * k
            };
            let action_w = 24.0 * k;
            let action_h = 24.0 * k;
            let action_gap = 4.0 * k;
            let del_rect = Rect::from_min_size(
                egui::pos2(row.right() - 8.0 * k - action_w, row.top() + 7.0 * k),
                egui::vec2(action_w, action_h),
            );
            let pin_rect = Rect::from_min_size(
                egui::pos2(del_rect.left() - action_gap - action_w, del_rect.top()),
                egui::vec2(action_w, action_h),
            );
            let text_w = (pin_rect.left() - 8.0 * k - text_x).max(30.0 * k);
            if rec.pinned {
                painter.rect_filled(
                    Rect::from_min_size(row.min, egui::vec2(2.0 * k, row.height())),
                    CornerRadius::same((2.0 * k).round() as u8),
                    pal.accent,
                );
            }
            painter.text(
                egui::pos2(text_x, row.top() + 6.0 * k),
                Align2::LEFT_TOP,
                fit_text_width(&painter, &rec.preview(), text_w, 12.0 * k),
                FontId::proportional(12.0 * k),
                pal.text,
            );
            let source = rec
                .source
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let source_line = match source {
                Some(s) => crate::i18n::trf("来源 {}", &[&s]),
                None => crate::i18n::tr("来源未知").to_string(),
            };
            painter.text(
                egui::pos2(text_x, row.top() + 26.0 * k),
                Align2::LEFT_TOP,
                fit_text_width(
                    &painter,
                    &source_line,
                    (text_w - 6.0 * k).max(20.0 * k),
                    10.5 * k,
                ),
                FontId::proportional(10.5 * k),
                pal.text_dim,
            );
            painter.text(
                egui::pos2(row.right() - 8.0 * k, row.top() + 28.0 * k),
                Align2::RIGHT_TOP,
                crate::util::format_time(rec.created_at),
                FontId::proportional(10.0 * k),
                pal.text_dim,
            );
            let pin_resp = ui.interact(
                pin_rect.intersect(list),
                Id::unique(("clip-box-pin", idx, rec.id)),
                Sense::click(),
            );
            let del_resp = ui.interact(
                del_rect.intersect(list),
                Id::unique(("clip-box-del", idx, rec.id)),
                Sense::click(),
            );
            let small_radius = CornerRadius::same((10.0 * k).round() as u8);
            painter.rect_filled(
                pin_rect,
                small_radius,
                if rec.pinned {
                    pal.accent
                } else {
                    Color32::from_rgba_unmultiplied(
                        pal.card_bg.r(),
                        pal.card_bg.g(),
                        pal.card_bg.b(),
                        150,
                    )
                },
            );
            ui_icons::paint(
                &painter,
                Rect::from_center_size(pin_rect.center(), Vec2::splat(14.0 * k)),
                if rec.pinned {
                    ui_icons::Icon::PinFilled
                } else {
                    ui_icons::Icon::Pin
                },
                if rec.pinned {
                    Color32::WHITE
                } else {
                    pal.text_dim
                },
            );
            painter.rect_filled(
                del_rect,
                small_radius,
                Color32::from_rgba_unmultiplied(
                    pal.card_bg.r(),
                    pal.card_bg.g(),
                    pal.card_bg.b(),
                    150,
                ),
            );
            ui_icons::paint(
                &painter,
                Rect::from_center_size(del_rect.center(), Vec2::splat(14.0 * k)),
                ui_icons::Icon::Trash,
                theme::DANGER,
            );
            if pin_resp.clicked() {
                actions.push(UiAction::ClipSetPinned {
                    id: rec.id,
                    pinned: !rec.pinned,
                });
            } else if del_resp.clicked() {
                actions.push(UiAction::ClipDelete(rec.id));
            }
            let click_rect =
                Rect::from_min_max(row.min, egui::pos2(pin_rect.left() - 6.0 * k, row.bottom()));
            let resp = ui.interact(
                click_rect.intersect(list),
                Id::unique(("clip-box-row", idx, rec.id)),
                Sense::click(),
            );
            if resp.hovered() {
                painter.rect_stroke(
                    row,
                    CornerRadius::same((8.0 * k).round() as u8),
                    Stroke::new((1.0 * k).max(1.0), pal.accent),
                    egui::StrokeKind::Inside,
                );
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            } else if pin_resp.hovered() || del_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.double_clicked() {
                actions.push(UiAction::ClipPaste(rec.clone()));
            } else if resp.clicked() {
                actions.push(UiAction::CopyClip(rec.clone()));
            }
            if !crate::platform::shell_menu::menu_open() {
                resp.context_menu(|ui| {
                    if ui.button(crate::i18n::tr("粘贴到前台窗口")).clicked() {
                        actions.push(UiAction::ClipPaste(rec.clone()));
                        ui.close();
                    }
                    let pin_label =
                        crate::i18n::tr(if rec.pinned { "取消置顶" } else { "置顶" });
                    if ui.button(pin_label).clicked() {
                        actions.push(UiAction::ClipSetPinned {
                            id: rec.id,
                            pinned: !rec.pinned,
                        });
                        ui.close();
                    }
                    if ui.button(crate::i18n::tr("复制文本")).clicked() {
                        actions.push(UiAction::CopyClip(rec.clone()));
                        ui.close();
                    }
                    if ui.button(crate::i18n::tr("删除")).clicked() {
                        actions.push(UiAction::ClipDelete(rec.id));
                        ui.close();
                    }
                });
            }
        }
    }

    /// 待办盒：与普通盒子同一套背景/标题/边框，数据保存在配置中。
    fn draw_todo_box(
        &mut self,
        ui: &mut egui::Ui,
        idx: usize,
        body: Rect,
        box_cfg: &BoxConfig,
        actions: &mut Vec<UiAction>,
        k: f32,
    ) {
        let pal = self.box_palette(idx);
        let radius = (8.0 * k).round() as u8;

        // 排序 chips：手动 / 名称 / 未完成优先（与文件盒同一套标签尺寸、间距与顶部留白）。
        let mut sort = box_cfg.todo_sort;
        let chips: Vec<(String, bool)> = TodoSort::ALL
            .iter()
            .map(|s| (s.label().to_string(), *s == sort))
            .collect();
        let mut expanded = self.boxes[idx].tabs_expanded;
        let (clicked, tabs_h) = draw_type_tabs(
            ui,
            body,
            &pal,
            k,
            ("todo-sort-tab", idx),
            &chips,
            &mut expanded,
        );
        self.boxes[idx].tabs_expanded = expanded;
        if let Some(i) = clicked {
            sort = TodoSort::ALL[i];
            if let Some(b) = self.cfg.boxes.get_mut(idx) {
                b.todo_sort = sort;
            }
            self.persist();
        }

        // 新增输入框
        let input_rect = Rect::from_min_size(
            egui::pos2(body.left(), body.top() + tabs_h),
            egui::vec2(body.width(), 30.0 * k),
        );
        ui.painter().rect_filled(
            input_rect,
            CornerRadius::same(radius),
            Color32::from_rgba_unmultiplied(pal.card_bg.r(), pal.card_bg.g(), pal.card_bg.b(), 150),
        );
        let mut draft = std::mem::take(&mut self.todo_draft);
        let add_rect = Rect::from_min_size(
            egui::pos2(input_rect.right() - 58.0 * k, input_rect.top() + 3.0 * k),
            egui::vec2(52.0 * k, input_rect.height() - 6.0 * k),
        );
        let resp = ui.put(
            Rect::from_min_max(
                input_rect.min + egui::vec2(9.0 * k, 3.0 * k),
                egui::pos2(add_rect.left() - 6.0 * k, input_rect.bottom() - 3.0 * k),
            ),
            egui::TextEdit::singleline(&mut draft)
                .id(Id::unique(("todo-draft", idx)))
                .hint_text(crate::i18n::tr("+ 添加待办，回车确认"))
                .font(FontId::proportional(12.5 * k))
                .text_color(pal.text)
                .frame(egui::Frame::NONE)
                .desired_width(input_rect.width() - 18.0 * k - 64.0 * k)
                .align(Align2::LEFT_CENTER),
        );
        self.todo_draft = draft;
        let add_resp = ui.interact(add_rect, Id::unique(("todo-add", idx)), Sense::click());
        ui.painter()
            .rect_filled(add_rect, CornerRadius::same(radius), pal.accent);
        ui.painter().text(
            add_rect.center(),
            Align2::CENTER_CENTER,
            crate::i18n::tr("添加"),
            FontId::proportional(11.5 * k),
            Color32::WHITE,
        );
        if add_resp.clicked() {
            let text = self.todo_draft.trim().to_string();
            if !text.is_empty() {
                actions.push(UiAction::TodoAdd(idx, text));
                self.todo_draft.clear();
            }
            self.end_text_input();
        }
        if resp.clicked() && !resp.has_focus() {
            self.begin_text_input();
            resp.request_focus();
        }
        // 单行 TextEdit 收到回车会在同一帧放弃焦点，因此不能只看 has_focus。
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if (resp.has_focus() || resp.lost_focus()) && enter {
            let text = self.todo_draft.trim().to_string();
            if !text.is_empty() {
                actions.push(UiAction::TodoAdd(idx, text));
                self.todo_draft.clear();
            }
            self.end_text_input();
        } else if resp.has_focus() && esc {
            self.todo_draft.clear();
            self.end_text_input();
        } else if resp.lost_focus() {
            self.end_text_input();
        }

        let list = Rect::from_min_max(
            egui::pos2(body.left(), input_rect.bottom() + 8.0 * k),
            body.max,
        );
        if list.height() < 20.0 * k {
            return;
        }
        // 相对时间文案需要随时间自己走，静态画面下也要定期重绘（30s 粒度足够）。
        if box_cfg.todos.iter().any(|t| !t.done && t.due_at.is_some()) {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs(30));
        }
        let mut todos = box_cfg.todos.clone();
        match sort {
            TodoSort::Manual => {}
            TodoSort::Name => todos.sort_by(|a, b| model::natural_cmp(&a.text, &b.text)),
            // 稳定排序：同组内保持新增顺序
            TodoSort::Pending => todos.sort_by_key(|t| t.done),
        }
        if todos.is_empty() {
            ui.painter().text(
                list.center(),
                Align2::CENTER_CENTER,
                crate::i18n::tr("还没有待办，在上方输入框添加"),
                FontId::proportional(12.0 * k),
                pal.text_dim,
            );
            return;
        }
        let row_h = 32.0 * k;
        let row_gap = 4.0 * k;
        let content_h = todos.len() as f32 * (row_h + row_gap) - row_gap;
        let max_scroll = (content_h - list.height()).max(0.0);
        if max_scroll > 0.0 {
            let delta = ui.input(|i| i.smooth_scroll_delta.y);
            if ui.rect_contains_pointer(list) && delta.abs() > 0.1 {
                let scroll = self.boxes[idx].scroll;
                self.boxes[idx].scroll = (scroll - delta).clamp(0.0, max_scroll);
            }
        }
        let scroll = self.boxes[idx].scroll.min(max_scroll);
        let painter = ui.painter().with_clip_rect(list);
        let font = FontId::proportional(12.5 * k);
        let now_ts = crate::reminder::scheduler::now_secs();
        let zone = crate::reminder::time::SystemZone;
        let daily_minute = crate::reminder::scheduler::settings().daily_minute;
        let meta_font = FontId::proportional(10.5 * k);
        for (i, t) in todos.iter().enumerate() {
            let top = list.top() + i as f32 * (row_h + row_gap) - scroll;
            if top + row_h < list.top() || top > list.bottom() {
                continue;
            }
            let row = Rect::from_min_size(
                egui::pos2(list.left(), top),
                egui::vec2(list.width(), row_h),
            );
            painter.rect_filled(
                row,
                CornerRadius::same(radius),
                Color32::from_rgba_unmultiplied(
                    pal.card_bg.r(),
                    pal.card_bg.g(),
                    pal.card_bg.b(),
                    if t.done { 120 } else { 170 },
                ),
            );
            let check = Rect::from_center_size(
                egui::pos2(row.left() + 16.0 * k, row.center().y),
                Vec2::splat(15.0 * k),
            );
            let check_color = if t.done { pal.accent } else { pal.text_dim };
            painter.rect_stroke(
                check,
                CornerRadius::same((4.0 * k).round() as u8),
                Stroke::new((1.2 * k).max(1.0), check_color),
                egui::StrokeKind::Inside,
            );
            if t.done {
                painter.rect_filled(
                    check.shrink(2.0 * k),
                    CornerRadius::same((3.0 * k).round() as u8),
                    pal.accent,
                );
                ui_icons::paint(
                    &painter,
                    Rect::from_center_size(check.center(), Vec2::splat(11.0 * k)),
                    ui_icons::Icon::Check,
                    Color32::WHITE,
                );
            }
            let check_resp = ui.interact(
                check,
                Id::unique(("todo-check", idx, &t.id)),
                Sense::click(),
            );
            if check_resp.clicked() {
                actions.push(UiAction::TodoToggle(idx, t.id.clone()));
            }

            let del = Rect::from_center_size(
                egui::pos2(row.right() - 16.0 * k, row.center().y),
                Vec2::splat(24.0 * k),
            );
            // 行尾信息：最近到期点的相对时间 + 周期角标；已完成或无到期时间时不占位。
            let due_meta = t.due_at.filter(|_| !t.done).map(|_| {
                let occ =
                    crate::reminder::display_due(t, now_ts, &zone, daily_minute).unwrap_or(now_ts);
                (
                    occ,
                    crate::reminder::relative_label(now_ts, occ),
                    crate::reminder::repeat_badge(t),
                )
            });
            let mut meta_w = 0.0;
            let overdue =
                due_meta.is_some() && crate::reminder::is_overdue(t, now_ts, &zone, daily_minute);
            if let Some((_occ, label, badge)) = &due_meta {
                meta_w = painter
                    .layout_no_wrap(label.clone(), meta_font.clone(), pal.text_dim)
                    .size()
                    .x
                    + 6.0 * k
                    + if overdue { 9.0 * k } else { 0.0 };
                if let Some(badge) = badge {
                    meta_w += painter
                        .layout_no_wrap(badge.clone(), meta_font.clone(), pal.text_dim)
                        .size()
                        .x
                        + 4.0 * k;
                }
                // 极窄盒子下宁可截断标题，也不让行尾信息压到复选框上。
                meta_w = meta_w.min(row.width() * 0.55);
            }
            let text_area = Rect::from_min_max(
                egui::pos2(row.left() + 28.0 * k, row.top()),
                egui::pos2(
                    (del.left() - 4.0 * k - meta_w).max(row.left() + 40.0 * k),
                    row.bottom(),
                ),
            );
            let editing = self
                .todo_edit
                .clone()
                .filter(|e| e.box_idx == idx && e.id == t.id);
            if let Some(mut e) = editing {
                let mut text = std::mem::take(&mut e.text);
                let r = ui.put(
                    text_area.shrink2(egui::vec2(2.0 * k, 2.0 * k)),
                    egui::TextEdit::singleline(&mut text)
                        .id(Id::unique(("todo-edit", idx, &t.id)))
                        .font(font.clone())
                        .text_color(pal.text)
                        .frame(egui::Frame::NONE)
                        .desired_width(text_area.width() - 6.0 * k)
                        .align(Align2::LEFT_CENTER),
                );
                e.text = text;
                if e.focus {
                    r.request_focus();
                    e.focus = false;
                }
                let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
                if enter {
                    actions.push(UiAction::TodoCommit(
                        idx,
                        t.id.clone(),
                        e.text.trim().to_string(),
                    ));
                    self.todo_edit = None;
                    self.end_text_input();
                } else if esc {
                    self.todo_edit = None;
                    self.end_text_input();
                } else if r.lost_focus() {
                    actions.push(UiAction::TodoCommit(
                        idx,
                        t.id.clone(),
                        e.text.trim().to_string(),
                    ));
                    self.todo_edit = None;
                    self.end_text_input();
                } else {
                    self.todo_edit = Some(e);
                }
            } else {
                let color = if t.done { pal.text_dim } else { pal.text };
                let max_w = (text_area.width() - 4.0 * k).max(20.0 * k);
                let shown = fit_text(&t.text, max_w, 12.5 * k);
                let galley = painter.layout_no_wrap(shown, font.clone(), color);
                let pos = egui::pos2(
                    text_area.left() + 2.0 * k,
                    row.center().y - galley.size().y * 0.5,
                );
                let width = galley.size().x;
                painter.galley(pos, galley, color);
                if t.done {
                    painter.line_segment(
                        [
                            egui::pos2(pos.x, row.center().y),
                            egui::pos2(pos.x + width, row.center().y),
                        ],
                        Stroke::new((1.0 * k).max(1.0), pal.text_dim),
                    );
                }
                let text_resp = ui.interact(
                    text_area,
                    Id::unique(("todo-text", idx, &t.id)),
                    Sense::click(),
                );
                if text_resp.double_clicked() {
                    self.todo_edit = Some(TodoEdit {
                        box_idx: idx,
                        id: t.id.clone(),
                        text: t.text.clone(),
                        focus: true,
                    });
                    self.begin_text_input();
                }
                if !crate::platform::shell_menu::menu_open() {
                    let done = t.done;
                    let tid = t.id.clone();
                    let text = t.text.clone();
                    text_resp.context_menu(|ui| {
                        if ui.button(crate::i18n::tr("编辑")).clicked() {
                            self.todo_edit = Some(TodoEdit {
                                box_idx: idx,
                                id: tid.clone(),
                                text: text.clone(),
                                focus: true,
                            });
                            self.begin_text_input();
                            ui.close();
                        }
                        let toggle_label = crate::i18n::tr(if done {
                            "标记未完成"
                        } else {
                            "标记完成"
                        });
                        if ui.button(toggle_label).clicked() {
                            actions.push(UiAction::TodoToggle(idx, tid.clone()));
                            ui.close();
                        }
                        if ui.button(crate::i18n::tr("置顶（手动排序）")).clicked() {
                            actions.push(UiAction::TodoMoveTop(idx, tid.clone()));
                            ui.close();
                        }
                        if ui.button(crate::i18n::tr("设置到期时间…")).clicked() {
                            self.open_due_editor(idx, &tid);
                            ui.close();
                        }
                        if !done && t.due_at.is_some() {
                            let snooze_min =
                                crate::reminder::scheduler::settings().snooze_min.max(1);
                            if ui
                                .button(crate::i18n::trf("稍后提醒 {} 分钟", &[&snooze_min]))
                                .clicked()
                            {
                                self.snooze_todo(idx, &tid);
                                ui.close();
                            }
                        }
                        if t.due_at.is_some()
                            && ui.button(crate::i18n::tr("清除到期时间")).clicked()
                        {
                            self.clear_due(idx, &tid);
                            ui.close();
                        }
                        if ui.button(crate::i18n::tr("删除")).clicked() {
                            if self.todo_edit.as_ref().is_some_and(|e| e.id == tid) {
                                self.todo_edit = None;
                                self.end_text_input();
                            }
                            actions.push(UiAction::TodoDelete(idx, tid.clone()));
                            ui.close();
                        }
                    });
                }
            }

            if let Some((_occ, label, badge)) = &due_meta {
                let color = if overdue { DUE_DANGER } else { pal.text_dim };
                let mut right = del.left() - 8.0 * k;
                if let Some(badge) = badge {
                    let galley =
                        painter.layout_no_wrap(badge.clone(), meta_font.clone(), pal.text_dim);
                    right -= galley.size().x;
                    painter.galley(
                        egui::pos2(right, row.center().y - galley.size().y * 0.5),
                        galley,
                        pal.text_dim,
                    );
                    right -= 4.0 * k;
                }
                let galley = painter.layout_no_wrap(label.clone(), meta_font.clone(), color);
                right -= galley.size().x;
                painter.galley(
                    egui::pos2(right, row.center().y - galley.size().y * 0.5),
                    galley,
                    color,
                );
                if overdue {
                    painter.circle_filled(
                        egui::pos2(right - 5.0 * k, row.center().y),
                        2.4 * k,
                        DUE_DANGER,
                    );
                }
            }

            let del_resp = ui.interact(del, Id::unique(("todo-del", idx, &t.id)), Sense::click());
            if del_resp.hovered() {
                painter.rect_filled(
                    del,
                    CornerRadius::same((10.0 * k).round() as u8),
                    pal.card_hover,
                );
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            ui_icons::paint(
                &painter,
                Rect::from_center_size(del.center(), Vec2::splat(14.0 * k)),
                ui_icons::Icon::Close,
                if del_resp.hovered() {
                    pal.text
                } else {
                    pal.text_dim
                },
            );
            if del_resp.clicked() {
                if self.todo_edit.as_ref().is_some_and(|e| e.id == t.id) {
                    self.todo_edit = None;
                    self.end_text_input();
                }
                actions.push(UiAction::TodoDelete(idx, t.id.clone()));
            }
        }
    }

    fn draw_drag(&mut self, ui: &mut egui::Ui) {
        let Some(pos) = ui.input(|i| i.pointer.interact_pos()) else {
            return;
        };
        if !ui.input(|i| i.pointer.any_down()) {
            return;
        }
        if let Some((icon, size, count)) = match &self.drag {
            DragKind::Item { icon, size, .. } => Some((icon, *size, 1usize)),
            DragKind::Items {
                icon, size, paths, ..
            } => Some((icon, *size, paths.len())),
            _ => None,
        } {
            // 拖影始终以指针为中心，尺寸等于源图标。
            let icon_rect = Rect::from_center_size(pos, Vec2::splat(size.max(8.0)));
            if let Some(id) = icon {
                ui.painter().image(
                    *id,
                    icon_rect,
                    Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    Color32::from_white_alpha(230),
                );
            } else {
                ui.painter().rect_filled(
                    icon_rect,
                    CornerRadius::same(10),
                    Color32::from_black_alpha(90),
                );
            }
            if count > 1 {
                // 整组拖动角标。
                let badge = Rect::from_min_size(
                    icon_rect.right_bottom() - egui::vec2(26.0, 20.0),
                    egui::vec2(26.0, 20.0),
                );
                ui.painter()
                    .rect_filled(badge, CornerRadius::same(6), self.pal.accent);
                ui.painter().text(
                    badge.center(),
                    egui::Align2::CENTER_CENTER,
                    format!("{count}"),
                    egui::FontId::proportional(11.0),
                    Color32::WHITE,
                );
            }
        }
    }

    fn handle_drag(&mut self) {
        let pointer = self.ctx.input(|i| i.pointer.interact_pos());
        let released = self.ctx.input(|i| i.pointer.any_released());
        let down = self.ctx.input(|i| i.pointer.any_down());
        let scale = self.scale.max(1.0);
        let vx = self.overlay.x as f32;
        let vy = self.overlay.y as f32;
        let vw = self.overlay.w as f32;
        let vh = self.overlay.h as f32;
        let drag = std::mem::replace(&mut self.drag, DragKind::None);
        if !down && !released && !matches!(drag, DragKind::None) {
            // 合并帧里 draw_overlay 可能在释放帧之后又置了一次 drag_started，
            // 之后既无按下也无释放：直接丢弃，避免永久 re-arm 后产生幻影落点。
            log::info!("[drag] 丢弃失效拖动状态（无按键且未释放）");
            return;
        }
        match drag {
            DragKind::None => {}
            DragKind::BoxMove { idx, grab } => {
                if let Some(pos) = pointer {
                    self.snap_guides.clear();
                    let (w, h) = self
                        .cfg
                        .boxes
                        .get(idx)
                        .map(|b| (b.w, b.h))
                        .unwrap_or((0.0, 0.0));
                    let mut nx = ((pos.x - grab.x) * scale).clamp(vx, (vx + vw - 80.0).max(vx));
                    let mut ny = ((pos.y - grab.y) * scale).clamp(vy, (vy + vh - 40.0).max(vy));
                    if self.cfg.desktop.snap_enabled && w > 0.0 && h > 0.0 {
                        let (cx, cy) = (nx + w * 0.5, ny + h * 0.5);
                        let work = self.monitor_work_at(cx, cy);
                        let others: Vec<(f32, f32, f32, f32)> = self
                            .cfg
                            .boxes
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| *i != idx)
                            .map(|(_, b)| (b.x, b.y, b.w, b.h))
                            .collect();
                        let out = model::snap_rect(
                            nx,
                            ny,
                            w,
                            h,
                            work,
                            &others,
                            self.cfg.desktop.snap_threshold as f32,
                        );
                        nx = out.x;
                        ny = out.y;
                        self.snap_guides = out.guides;
                    }
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        if !b.locked {
                            b.x = nx;
                            b.y = ny;
                        }
                    }
                }
                if released {
                    self.snap_guides.clear();
                    self.persist();
                } else {
                    self.drag = DragKind::BoxMove { idx, grab };
                }
            }
            DragKind::BoxResize {
                idx,
                edges,
                start,
                origin,
            } => {
                let (sx, sy, sw, sh) = start;
                let min_scale = self.monitor_scale_at(sx + sw * 0.5, sy + sh * 0.5);
                let work = self.monitor_work_at(sx + sw * 0.5, sy + sh * 0.5);
                if let Some(pos) = pointer {
                    let dx = (pos.x - origin.x) * scale;
                    let dy = (pos.y - origin.y) * scale;
                    let min_w = MIN_W * min_scale;
                    let min_h = MIN_H * min_scale;
                    let threshold = if self.cfg.desktop.snap_enabled {
                        self.cfg.desktop.snap_threshold as f32
                    } else {
                        0.0
                    };
                    let others: Vec<(f32, f32, f32, f32)> = self
                        .cfg
                        .boxes
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *i != idx)
                        .map(|(_, b)| (b.x, b.y, b.w, b.h))
                        .collect();
                    let mut guides = Vec::new();
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        if !b.locked {
                            let (mut x, mut y, mut w, mut h) = (sx, sy, sw, sh);
                            if edges & EDGE_LEFT != 0 {
                                // 对边（右边）固定：只移动左边并据此反算宽度。
                                let fixed_right = sx + sw;
                                x = (sx + dx).clamp(work.0, (fixed_right - min_w).max(work.0));
                                w = fixed_right - x;
                            }
                            if edges & EDGE_RIGHT != 0 {
                                w = (sw + dx).max(min_w).min((work.0 + work.2 - x).max(min_w));
                            }
                            if edges & EDGE_TOP != 0 {
                                let fixed_bottom = sy + sh;
                                y = (sy + dy).clamp(work.1, (fixed_bottom - min_h).max(work.1));
                                h = fixed_bottom - y;
                            }
                            if edges & EDGE_BOTTOM != 0 {
                                h = (sh + dy).max(min_h).min((work.1 + work.3 - y).max(min_h));
                            }
                            // 边缘缩放与整体移动共用同一套磁吸：只吸附正在拖动的边。
                            let snapped = model::snap_resize(
                                (x, y, w, h),
                                (
                                    edges & EDGE_LEFT != 0,
                                    edges & EDGE_RIGHT != 0,
                                    edges & EDGE_TOP != 0,
                                    edges & EDGE_BOTTOM != 0,
                                ),
                                work,
                                &others,
                                threshold,
                                min_w,
                                min_h,
                            );
                            guides = snapped.guides;
                            b.x = snapped.x;
                            b.y = snapped.y;
                            b.w = snapped.w;
                            b.h = snapped.h;
                        }
                    }
                    self.snap_guides = guides;
                }
                if released {
                    self.snap_guides.clear();
                    self.persist();
                } else {
                    self.drag = DragKind::BoxResize {
                        idx,
                        edges,
                        start,
                        origin,
                    };
                }
            }
            DragKind::Item {
                path,
                icon,
                size,
                from_box,
            } => {
                if released {
                    // 跨帧拖动已经走到这里，清掉单帧兜底起点，避免释放被处理两次。
                    self.pending_item_press = None;
                    log::info!(
                        "[drag] 释放：{} box={:?} pointer={:?}",
                        path.display(),
                        from_box,
                        pointer
                    );
                    if let Some(pos) = pointer {
                        self.finish_item_drag(pos, &path, from_box);
                    }
                } else {
                    // 指针已移到其它程序的窗口上：转成系统拖放，可直接拖进资源管理器。
                    if self.try_export_drag(std::slice::from_ref(&path)) {
                        return;
                    }
                    // 拖动期间每帧补一帧重绘：叠加层只在有事件时重绘时，落点框会落后于
                    // 指针一两帧，快速拖动时框还停在上一格，松手却按最新的指针位置落格，
                    // 看起来就是「框和实际落点错位」。拖动只持续到松手，代价可控。
                    self.ctx.request_repaint();
                    self.drag = DragKind::Item {
                        path,
                        icon,
                        size,
                        from_box,
                    };
                }
            }
            DragKind::Items {
                paths,
                icon,
                size,
                from_box,
                anchor,
            } => {
                if released {
                    self.pending_item_press = None;
                    log::info!(
                        "[drag] 整组释放：{} 项 box={:?} pointer={:?}",
                        paths.len(),
                        from_box,
                        pointer
                    );
                    if let Some(pos) = pointer {
                        self.finish_items_drag(pos, &paths, from_box, &anchor);
                    }
                } else {
                    // 指针已移到其它程序的窗口上：整组转成系统拖放。
                    if self.try_export_drag(&paths) {
                        return;
                    }
                    self.ctx.request_repaint();
                    self.drag = DragKind::Items {
                        paths,
                        icon,
                        size,
                        from_box,
                        anchor,
                    };
                }
            }
        }
    }

    /// 正在拖动的锚点条目名称（桌面/盒子来源都查）。
    ///
    /// 落点框需要按目标格上将要出现的名称实际行数收边；整组拖动时锚点才是
    /// 跟随落点移动的那一项，所以只看 `anchor`。
    fn drag_anchor_name(&self) -> Option<&str> {
        let path = match &self.drag {
            DragKind::Item { path, .. } => path,
            DragKind::Items { anchor, .. } => anchor,
            _ => return None,
        };
        self.desktop_items
            .iter()
            .find(|i| i.path == *path)
            .map(ItemMeta::display_name)
            .or_else(|| {
                self.boxes
                    .iter()
                    .flat_map(|b| b.items.iter())
                    .find(|i| i.path == *path)
                    .map(ItemMeta::display_name)
            })
    }

    /// 当前正在拖动的条目路径及来源盒子；非条目拖动返回 `None`。
    fn drag_item_source(&self) -> Option<(Vec<PathBuf>, Option<usize>)> {
        match &self.drag {
            DragKind::Item { path, from_box, .. } => Some((vec![path.clone()], *from_box)),
            DragKind::Items {
                paths, from_box, ..
            } => Some((paths.clone(), *from_box)),
            _ => None,
        }
    }

    /// 目标盒子能否接收这些条目；`Some(reason)` 表示拒绝并给出用户可读的原因。
    ///
    /// 剪贴板/待办是虚拟盒子（内容来自各自 store，不落盘为目录）；「文件」「目录」
    /// 自动归类盒子有类型约束。不校验的话条目会被写进引用却不显示，等于静默丢失。
    fn box_drop_reject(&self, target: usize, paths: &[PathBuf]) -> Option<&'static str> {
        let b = self.cfg.boxes.get(target)?;
        if !b.kind.uses_dir() {
            return Some(crate::i18n::tr(match b.kind {
                BoxKind::Clipboard => "剪贴板盒只放剪贴板条目，不收文件",
                BoxKind::Todo => "待办盒只放待办，不收文件",
                _ => "该盒子不收文件",
            }));
        }
        for p in paths {
            if ItemMeta::is_system_path(p) {
                return Some(crate::i18n::tr(
                    "「此电脑」「回收站」是系统项，不能放进盒子",
                ));
            }
            let is_dir = std::fs::metadata(p).map(|m| m.is_dir()).unwrap_or(false);
            match b.kind {
                BoxKind::Files if is_dir => return Some("「文件」盒子只收文件，不收文件夹"),
                BoxKind::Dirs if !is_dir => return Some("「目录」盒子只收文件夹，不收文件"),
                BoxKind::Shortcuts if !crate::software::is_shortcut(p) => {
                    return Some("「快捷方式」盒子只收快捷方式（.lnk），不收其它文件")
                }
                _ => {}
            }
        }
        None
    }

    /// 盒子成员被拖到桌面空白处：解除归属，并按落点最近的空格落成桌面图标。
    ///
    /// 语义仍是虚拟引用：文件本身不动，只是不再归属盒子，重新出现在桌面棋盘上。
    fn drop_members_to_desktop(&mut self, pos: Pos2, paths: &[PathBuf], from: usize) {
        let scale = self.scale.max(1.0);
        let px = pos.x * scale;
        let py = pos.y * scale;
        let o = self.overlay;
        if px < o.x as f32 || py < o.y as f32 || px > (o.x + o.w) as f32 || py > (o.y + o.h) as f32
        {
            self.toast_msg(crate::i18n::tr("已取消：拖到桌面空白处才能移出盒子"));
            return;
        }
        let movable: Vec<PathBuf> = paths
            .iter()
            .filter(|p| !ItemMeta::is_system_path(p))
            .cloned()
            .collect();
        if movable.is_empty() {
            self.toast_msg(crate::i18n::tr("系统项不能从盒子里移出"));
            return;
        }
        if !self.board_layout_ready() {
            self.toast_msg(crate::i18n::tr("桌面尚未就绪，已取消；请稍后再试"));
            return;
        }
        if !self.cfg.desktop.board_placement && !self.snapshot_current_layout() {
            self.toast_msg(crate::i18n::tr("无法读取当前桌面布局，已取消"));
            return;
        }
        // 先解除归属：成员才会重新进入桌面条目列表。
        let removed = self.remove_members(from, &movable);
        if removed == 0 {
            self.toast_msg(crate::i18n::tr("没有可移出的条目"));
            return;
        }
        self.rebuild_desktop();
        self.sync_desktop_board();
        let cells = self.desktop_cell_layout();
        if cells.is_empty() {
            self.persist();
            self.toast_msg(crate::i18n::tr("已移出盒子；当前没有可用桌面格子"));
            return;
        }
        let blocked = self.desktop_blocked_cells(&cells);
        let (map, _) = model::assign_board_slots_avoiding(
            &self.desktop_items,
            &cells,
            &self.cfg.desktop.slots,
            &blocked,
        );
        let moved_keys: std::collections::HashSet<String> =
            movable.iter().map(|p| model::path_key(p)).collect();
        // 被移出的条目先算作不占格，才能把它们自己临时拿到的格子让出来重新分配。
        let mut used = vec![false; cells.len()];
        for (i, c) in map.iter().enumerate() {
            let Some(ci) = *c else { continue };
            if ci >= used.len() {
                continue;
            }
            let key = model::path_key(&self.desktop_items[i].path);
            if !moved_keys.contains(&key) {
                used[ci] = true;
            }
        }
        // 被盒子挡住的格子当成「已占用」，移出的图标不会落到盒子下面。
        for (ci, hit) in self.desktop_blocked_cells(&cells).into_iter().enumerate() {
            if hit && ci < used.len() {
                used[ci] = true;
            }
        }
        let monitor = self.monitors.iter().position(|m| {
            (px >= m.work.x as f32)
                && (px <= (m.work.x + m.work.w) as f32)
                && (py >= m.work.y as f32)
                && (py <= (m.work.y + m.work.h) as f32)
        });
        let mut placed = 0usize;
        for path in &movable {
            let Some(best) = nearest_free_cell_index(&cells, &used, pos, monitor) else {
                break;
            };
            used[best] = true;
            self.set_desktop_slot(path, &cells[best]);
            placed += 1;
        }
        self.persist();
        log::info!(
            "[drag] 从盒子 {from} 移出 {removed} 项到桌面（落格 {placed} 项，文件保持原位）"
        );
        self.toast_msg(crate::i18n::trf(
            "已移出 {} 项到桌面{}（文件保持原位）",
            &[
                &removed,
                &if placed > 0 {
                    crate::i18n::tr("空格")
                } else {
                    ""
                },
            ],
        ));
    }

    /// 整组拖放：落到文件夹上先真正移动文件；否则盒子之间只移动引用。
    fn finish_items_drag(
        &mut self,
        pos: Pos2,
        paths: &[PathBuf],
        from: Option<usize>,
        anchor: &Path,
    ) {
        // 落到文件夹图标上：把能移动的条目真正移进该目录（磁盘移动，可 Ctrl+Z 撤销）。
        if let Some(target) = self.folder_item_at(pos) {
            let movable: Vec<PathBuf> = paths
                .iter()
                .filter(|p| can_move_into_folder(&target, p))
                .cloned()
                .collect();
            if !movable.is_empty() {
                log::info!(
                    "[drag] 整组移入文件夹：{} 项 → {}",
                    movable.len(),
                    target.display()
                );
                for path in movable {
                    self.spawn_move(path, target.clone());
                }
                return;
            }
        }
        let scale = self.scale.max(1.0);
        let px = pos.x * scale;
        let py = pos.y * scale;
        let target = self
            .cfg
            .boxes
            .iter()
            .position(|b| model::point_in_rect(px, py, self.box_content_px(b)));
        match (target, from) {
            (Some(target), Some(from)) if from == target => {
                // 同一盒子内释放：盒内是网格/列表布局，不是自由坐标，按落点重排显示顺序。
                self.reorder_box_items_block(target, pos, paths);
            }
            (Some(target), from) if from != Some(target) => {
                // 先按目标盒子的类型约束判定：剪贴板/待办不收文件，文件/目录盒有类型限制。
                if let Some(reason) = self.box_drop_reject(target, paths) {
                    log::info!("整组拖入盒子被拒绝：box={target} reason={reason}");
                    self.toast_msg(reason);
                    return;
                }
                // 系统项是合成项，只能留在桌面；跳过并给出可见提示。
                let movable: Vec<PathBuf> = paths
                    .iter()
                    .filter(|p| !ItemMeta::is_system_path(p))
                    .cloned()
                    .collect();
                let skipped = paths.len() - movable.len();
                for path in &movable {
                    self.clear_manual_override(path);
                }
                let n = self.add_members(target, &movable);
                if skipped > 0 {
                    self.toast_msg(crate::i18n::trf(
                        "已移动 {} 项到目标盒子；{} 个系统项未移动（文件保持原位）",
                        &[&n, &skipped],
                    ));
                    log::info!("[drag] 整组进入盒子：移动 {n} 项，跳过 {skipped} 个系统项");
                } else if n > 0 {
                    self.toast_msg(crate::i18n::trf(
                        "已移动 {} 项到目标盒子（文件保持原位）",
                        &[&n],
                    ));
                }
            }
            (None, Some(from)) => self.drop_members_to_desktop(pos, paths, from),
            // 桌面整组拖动：保持相对位置整体平移。
            (None, None) => self.move_desktop_group(pos, paths, anchor),
            _ => {}
        }
    }

    /// 指针拖到本程序窗口之外（例如资源管理器）时，把内部拖动转成系统 OLE 拖放。
    ///
    /// 返回 `true` 表示已接管本次拖动（内部拖动状态已清空），调用方不要再按内部拖动处理。
    /// `DoDragDrop` 自带模态消息循环，会阻塞到拖放结束，期间用户正对着目标窗口操作。
    fn try_export_drag(&mut self, paths: &[PathBuf]) -> bool {
        if self.ole_export_active {
            return false;
        }
        let Some(pos) = self.ctx.input(|i| i.pointer.interact_pos()) else {
            return false;
        };
        let scale = self.scale.max(1.0);
        let (px, py) = ((pos.x * scale) as i32, (pos.y * scale) as i32);
        // 仍在本进程的窗口上（叠加层/盒子/设置/预览等）→ 继续内部拖动。
        match ole_drag::window_pid_at(px, py) {
            Some(pid) if pid != std::process::id() => {}
            _ => return false,
        }
        let files: Vec<PathBuf> = paths
            .iter()
            .filter(|p| !ItemMeta::is_system_path(p))
            .cloned()
            .collect();
        if files.is_empty() {
            return false;
        }
        log::info!(
            "[drag] 指针离开本程序窗口，转为系统拖放：{} 项（{}）",
            files.len(),
            files[0].display()
        );
        self.pending_item_press = None;
        self.folder_drop = None;
        self.ole_export_active = true;
        let result = ole_drag::drag_out(&files);
        self.ole_export_active = false;
        // 模态拖放期间积压的按键事件会在返回后补发；忽略紧接着的这一小段，避免二次落点。
        self.export_guard_until = self.ctx.input(|i| i.time) + 0.35;
        match result {
            Ok(effect) => {
                let moved = ole_drag::is_move_effect(effect);
                log::info!(
                    "[drag] 系统拖放结束：effect=0x{:x} 移动={}",
                    effect.0,
                    moved
                );
                // 资源管理器对「延迟移动」会先把文件移走、却把 effect 报成 NONE，
                // 因此不只看 effect：统一重扫并按实际存在性确认，真被移走时立刻清理。
                let gone = files.iter().filter(|p| !p.exists()).count();
                self.rescan_all();
                // 盒子成员解析放到下一帧：释放这一帧先按新落点重绘（拖影消失、提示弹出）。
                self.pending_boxes_refresh = true;
                self.probe.confirm_now(files.clone());
                let done = if gone > 0 {
                    gone
                } else if moved {
                    files.len()
                } else {
                    0
                };
                if done > 0 {
                    self.toast_msg(crate::i18n::trf("已移动 {} 项到目标位置", &[&done]));
                }
            }
            Err(e) => {
                log::warn!("[drag] 系统拖放失败: {e}");
                self.toast_msg(crate::i18n::tr("拖出失败：系统拖放未完成"));
            }
        }
        self.ctx.request_repaint();
        true
    }

    /// 处理从资源管理器拖进本程序窗口的文件（winit 拖放目标 → egui 的 `DroppedFile` 事件）。
    ///
    /// 与内部拖动保持同一套语义：
    /// - 落在盒子内容区：加入该盒子（文件保持原位，桌面网格不再重复显示）；
    /// - 落在桌面文件夹图标上：真正移入该目录；
    /// - 落在桌面空白：移动到用户桌面目录（本来就在桌面则只重扫）。
    fn handle_external_drops(&mut self) {
        let dropped: Vec<PathBuf> = self.ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if dropped.is_empty()
            || !self.overlay_visible
            || self.settings_open
            || !matches!(self.modal, Modal::None)
        {
            return;
        }
        let Some((px, py)) = ole_drag::cursor_pos() else {
            return;
        };
        let paths: Vec<PathBuf> = dropped.into_iter().filter(|p| p.exists()).collect();
        if paths.is_empty() {
            return;
        }
        // 1) 盒子优先：落在哪个盒子的内容区就收进哪个盒子。
        let box_hit = self.cfg.boxes.iter().position(|b| {
            !b.closed && model::point_in_rect(px as f32, py as f32, self.box_content_px(b))
        });
        if let Some(idx) = box_hit {
            if let Some(reason) = self.box_drop_reject(idx, &paths) {
                log::info!("[drop] 资源管理器拖入盒子被拒绝：box={idx} reason={reason}");
                self.toast_msg(reason);
                return;
            }
            let n = self.add_members(idx, &paths);
            self.rebuild_desktop();
            self.ctx.request_repaint();
            log::info!("[drop] 资源管理器拖入盒子：box={idx} 加入 {n} 项");
            self.toast_msg(crate::i18n::trf("已加入盒子 {} 项（文件保持原位）", &[&n]));
            return;
        }
        let scale = self.scale.max(1.0);
        let pos = egui::pos2(
            (px - self.overlay.x) as f32 / scale,
            (py - self.overlay.y) as f32 / scale,
        );
        // 2) 落在桌面文件夹图标上：真正移入该目录。
        if let Some(folder) = self.folder_item_at(pos) {
            let movable: Vec<PathBuf> = paths
                .iter()
                .filter(|p| can_move_into_folder(&folder, p))
                .cloned()
                .collect();
            if !movable.is_empty() {
                log::info!(
                    "[drop] 资源管理器拖入文件夹：{} 项 → {}",
                    movable.len(),
                    folder.display()
                );
                for path in movable {
                    self.spawn_move(path, folder.clone());
                }
                return;
            }
        }
        // 3) 桌面空白：确保文件真正落到桌面目录。
        let desktop = util::user_desktop_dir();
        let mut moved = 0usize;
        let mut already = 0usize;
        for path in &paths {
            let on_desktop = path
                .parent()
                .is_some_and(|p| model::path_key(p) == model::path_key(&desktop));
            if on_desktop || !can_move_into_folder(&desktop, path) {
                already += 1;
            } else {
                self.spawn_move(path.clone(), desktop.clone());
                moved += 1;
            }
        }
        log::info!("[drop] 资源管理器拖入桌面：移动 {moved} 项，已在桌面 {already} 项");
        if moved == 0 {
            // 已经在桌面上：只需重扫让图标出现。
            self.rescan_all();
            self.ctx.request_repaint();
            if already > 0 {
                self.toast_msg(crate::i18n::tr("这些文件已经在桌面上了"));
            }
        }
    }

    fn finish_item_drag(&mut self, pos: Pos2, path: &Path, from: Option<usize>) {
        // 落到文件夹图标上：把文件真正移进该目录（磁盘移动，可 Ctrl+Z 撤销）。
        if let Some(target) = self.folder_item_at(pos) {
            if can_move_into_folder(&target, path) {
                log::info!(
                    "[drag] 移入文件夹：{} → {}",
                    path.display(),
                    target.display()
                );
                self.spawn_move(path.to_path_buf(), target);
                return;
            }
        }
        let scale = self.scale.max(1.0);
        let px = pos.x * scale;
        let py = pos.y * scale;
        // 目标只认盒子内容区：落在标题栏或盒子外都不算命中。
        let target = self
            .cfg
            .boxes
            .iter()
            .position(|b| model::point_in_rect(px, py, self.box_content_px(b)));
        match (target, from) {
            (Some(target), Some(from)) if from == target => {
                self.reorder_box_item(target, pos, path);
            }
            (Some(target), from) if from != Some(target) => {
                // 系统项（此电脑/回收站）没有磁盘路径：放进盒子只会变成失效引用，
                // 这里显式拒绝并说明原因，而不是静默忽略。
                if ItemMeta::is_system_path(path) {
                    log::info!("系统项拖入盒子被拒绝：{} box={target}", path.display());
                    self.toast_msg(crate::i18n::tr(
                        "「此电脑」「回收站」是系统项，不能放进盒子；可拖到桌面空格",
                    ));
                    return;
                }
                let single = [path.to_path_buf()];
                if let Some(reason) = self.box_drop_reject(target, &single) {
                    log::info!(
                        "拖入盒子被拒绝：{} box={target} reason={reason}",
                        path.display()
                    );
                    self.toast_msg(reason);
                    return;
                }
                // 用户手动放进盒子 → 取消该路径的手动覆盖；只改引用，文件不动。
                self.clear_manual_override(path);
                if let Some(from) = from {
                    self.remove_member(from, path);
                }
                if self.add_member(target, path) {
                    self.persist();
                    self.toast_msg(crate::i18n::tr("已加入盒子（文件保持原位）"));
                }
            }
            (None, Some(from)) => {
                let single = [path.to_path_buf()];
                self.drop_members_to_desktop(pos, &single, from);
            }
            (None, None) => {
                // 桌面图标落到桌面上：按棋盘占位固定；已占格按配置交换或生成新盒子。
                self.place_desktop_item(pos, path);
            }
            _ => {}
        }
    }

    /// 当前是否允许从图标开始拖动（与预览/菜单/设置互斥）。
    fn item_drag_ui_ready(&self) -> bool {
        self.overlay_visible
            && !self.text_editing()
            && !self.settings_open
            && matches!(self.modal, Modal::None)
            && self.group_menu.is_none()
            && !crate::platform::shell_menu::menu_open()
            && self.preview.is_none()
    }

    /// 记录本帧主键按下的位置：若落在桌面/盒子的图标上，留作单帧拖动兜底。
    fn note_item_press(&mut self) {
        if self.ctx.input(|i| i.time) < self.export_guard_until {
            return;
        }
        let mut pressed: Option<Pos2> = None;
        self.ctx.input(|i| {
            for ev in &i.events {
                if let egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    ..
                } = ev
                {
                    pressed = Some(*pos);
                }
            }
        });
        let Some(pos) = pressed else {
            return;
        };
        self.pending_item_press = if self.item_drag_ui_ready() {
            self.hit_item_icon_at(pos)
        } else {
            None
        };
        if let Some(p) = &self.pending_item_press {
            log::info!(
                "[drag] 按下图标：{} box={:?} @{:.1},{:.1}",
                p.path.display(),
                p.from_box,
                p.pos.x,
                p.pos.y
            );
        }
    }

    /// 释放帧兜底：egui 把 press→move→release 合并成一帧时不会置 drag_started，
    /// 这里按「按下的图标 + 释放位置 + 位移超过点击阈值」补做一次落点判定。
    fn maybe_finish_pending_press(&mut self) {
        let Some(press) = self.pending_item_press.take() else {
            return;
        };
        let (released, pos) = self.ctx.input(|i| {
            (
                i.pointer.any_released(),
                i.pointer.interact_pos().or(i.pointer.latest_pos()),
            )
        });
        if !released {
            // 仍在按住：保留起点，等释放帧。
            self.pending_item_press = Some(press);
            return;
        }
        if !matches!(self.drag, DragKind::None) {
            return;
        }
        let Some(pos) = pos else {
            return;
        };
        // 位移超过点击容差即视为拖动：egui 把 press→move→release 合并到同一帧时
        // 会按「点击」处理（could_any_button_be_click 仍为真），单靠它无法区分
        // 快速拖动，因此这里只按实际位移判定。
        if pos.distance(press.pos) < 6.0 || !self.item_drag_ui_ready() {
            return;
        }
        log::info!(
            "[drag] 单帧拖动兜底：{} box={:?} 释放 @{:.1},{:.1}",
            press.path.display(),
            press.from_box,
            pos.x,
            pos.y
        );
        self.finish_item_drag(pos, &press.path, press.from_box);
    }

    /// 指针下的文件夹条目（桌面图标或盒子内的文件夹）。
    ///
    /// 拖放到它上面即把拖动的文件真正移入该目录；命中范围用整格（图标 + 名称），
    /// 与资源管理器一致，避免只能精确压在图标上才算命中。
    fn folder_item_at(&self, pos: Pos2) -> Option<PathBuf> {
        let scale = self.scale.max(1.0);
        let (cells, item_cell) = self.desktop_layout();
        if let Some(cell_idx) = cell_index_exact_at(&cells, pos) {
            if let Some(item_idx) = item_cell.iter().position(|c| *c == Some(cell_idx)) {
                if let Some(item) = self.desktop_items.get(item_idx) {
                    if item.is_dir && !item.is_system() {
                        return Some(item.path.clone());
                    }
                }
            }
        }
        let px = pos.x * scale;
        let py = pos.y * scale;
        for (idx, b) in self.cfg.boxes.iter().enumerate() {
            if b.closed || !model::point_in_rect(px, py, self.box_content_px(b)) {
                continue;
            }
            let filtered = self.box_filtered_indices(idx);
            for (display, &real) in filtered.iter().enumerate() {
                if !self.box_cell_rect(idx, display).contains(pos) {
                    continue;
                }
                if let Some(item) = self.boxes[idx].items.get(real) {
                    if item.is_dir && !item.is_system() {
                        return Some(item.path.clone());
                    }
                }
            }
        }
        None
    }

    /// 每帧刷新拖动落点命中的文件夹（只影响高亮；释放时按实际坐标再判一次）。
    ///
    /// 命中没变时沿用上一帧结论：`folder_item_at` 与 `can_move_into_folder`
    /// 都要做目录与元数据判断，拖动持续几十帧时没必要重复做。
    fn update_folder_drop(&mut self) {
        let prev = self.folder_drop.take();
        if !matches!(self.drag, DragKind::Item { .. } | DragKind::Items { .. }) {
            if prev.is_some() {
                self.ctx.request_repaint();
            }
            return;
        }
        let Some(pos) = self.ctx.input(|i| i.pointer.interact_pos()) else {
            self.folder_drop = prev;
            return;
        };
        let Some(target) = self.folder_item_at(pos) else {
            if prev.is_some() {
                self.ctx.request_repaint();
            }
            return;
        };
        if prev.as_deref() == Some(target.as_path()) {
            self.folder_drop = prev;
            return;
        }
        let movable = match &self.drag {
            DragKind::Item { path, .. } => can_move_into_folder(&target, path),
            DragKind::Items { paths, .. } => paths.iter().any(|p| can_move_into_folder(&target, p)),
            _ => false,
        };
        if movable {
            self.folder_drop = Some(target);
            self.ctx.request_repaint();
        } else if prev.is_some() {
            self.ctx.request_repaint();
        }
    }

    /// 指针下的图标（桌面或盒子内）：只认图标矩形，名称区域留给文本选择。
    fn hit_item_icon_at(&self, pos: Pos2) -> Option<PendingItemPress> {
        let pp = self.scale.max(1.0);
        let (cells, item_cell) = self.desktop_layout();
        if let Some(cell_idx) = cell_index_at(&cells, pos) {
            if let Some(item_idx) = item_cell.iter().position(|c| *c == Some(cell_idx)) {
                if let (Some(c), Some(item)) =
                    (cells.get(cell_idx), self.desktop_items.get(item_idx))
                {
                    if !item.is_system() {
                        let cell = desktop_cell_rect(c);
                        if item_icon_rect(cell, c.icon, pp).contains(pos) {
                            return Some(PendingItemPress {
                                pos,
                                path: item.path.clone(),
                                from_box: None,
                            });
                        }
                    }
                }
            }
        }
        let px = pos.x * pp;
        let py = pos.y * pp;
        for (idx, b) in self.cfg.boxes.iter().enumerate() {
            if !model::point_in_rect(px, py, self.box_content_px(b)) {
                continue;
            }
            let filtered = self.box_filtered_indices(idx);
            for (display, &real) in filtered.iter().enumerate() {
                let cell = self.box_cell_rect(idx, display);
                if !cell.contains(pos) {
                    continue;
                }
                if self.box_item_icon_rect(idx, display).contains(pos) {
                    if let Some(item) = self.boxes[idx].items.get(real) {
                        return Some(PendingItemPress {
                            pos,
                            path: item.path.clone(),
                            from_box: Some(idx),
                        });
                    }
                }
            }
        }
        None
    }

    /// 盒子内某显示项的图标矩形（与 draw_box_items 同一套尺寸换算）。
    fn box_item_icon_rect(&self, idx: usize, display: usize) -> Rect {
        let rt = &self.boxes[idx];
        let cell = self.box_cell_rect(idx, display);
        let scale = self.scale.max(1.0);
        match rt.nav_view {
            BoxView::List => {
                let row_h = rt.nav_row_h;
                let icon = (row_h
                    - 10.0
                        * self.ui_k_at(
                            self.cfg.boxes[idx].x + self.cfg.boxes[idx].w * 0.5,
                            self.cfg.boxes[idx].y + self.cfg.boxes[idx].h * 0.5,
                        ))
                .max(
                    12.0 * self.ui_k_at(
                        self.cfg.boxes[idx].x + self.cfg.boxes[idx].w * 0.5,
                        self.cfg.boxes[idx].y + self.cfg.boxes[idx].h * 0.5,
                    ),
                );
                pixel_aligned(
                    Rect::from_center_size(
                        egui::pos2(cell.left() + row_h * 0.5, cell.center().y),
                        Vec2::splat(icon),
                    ),
                    scale,
                )
            }
            view => {
                let s = self.monitor_scale_at(
                    self.cfg.boxes[idx].x + self.cfg.boxes[idx].w * 0.5,
                    self.cfg.boxes[idx].y + self.cfg.boxes[idx].h * 0.5,
                );
                let k = (s / scale).max(0.1);
                let icon = self.icon_px_on(s) as f32 / scale;
                let icon = if view == BoxView::Thumb {
                    (icon * 2.0).max(76.0 * k)
                } else {
                    icon
                };
                item_icon_rect(cell, icon, scale)
            }
        }
    }

    /// 桌面网格当前布局（逻辑点）：绘制、命中、落点判定共用同一套格子几何。
    ///
    /// 返回每屏完整棋盘；自动紧凑排列只是「items 依次占前 N 个格子」。
    fn desktop_cell_layout(&self) -> Vec<model::DesktopCell> {
        if self.monitors.is_empty() || self.desktop_items.is_empty() {
            return Vec::new();
        }
        let pp = self.scale.max(1.0);
        let primary = self.primary_scale();
        // 配置里的图标/间距以主屏物理像素为基准，先换算成 DIP，再按各屏 DPI 还原。
        let icon_dip = self.cfg.desktop.icon_size as f32 / primary;
        let gap_dip = self.cfg.desktop.spacing as f32 / primary;
        let areas: Vec<model::MonitorArea> = self
            .monitors
            .iter()
            .map(|m| model::MonitorArea {
                x: (m.work.x - self.overlay.x) as f32,
                y: (m.work.y - self.overlay.y) as f32,
                w: m.work.w as f32,
                h: m.work.h as f32,
                scale: m.scale,
            })
            .collect();
        model::desktop_board_cells(
            &areas,
            pp,
            icon_dip,
            gap_dip,
            self.cfg.desktop.label_gap,
            self.cfg.desktop.show_labels,
            18.0,
            self.desktop_items.len(),
        )
    }

    /// 当前桌面布局：格子 + 「item→cell」映射。
    ///
    /// 棋盘模式下位置唯一来源是 `desktop.slots`；自动模式按 `desktop_items` 顺序占前 N 格。
    fn desktop_layout(&self) -> (Vec<model::DesktopCell>, Vec<Option<usize>>) {
        let cells = self.desktop_cell_layout();
        let item_cell = if self.cfg.desktop.board_placement {
            let blocked = self.desktop_blocked_cells(&cells);
            model::assign_board_slots_avoiding(
                &self.desktop_items,
                &cells,
                &self.cfg.desktop.slots,
                &blocked,
            )
            .0
        } else {
            // 自动排列：按顺序紧凑占格，但跳过被盒子挡住的格子；
            // 可放格子不够时才把被挡格子接到末尾，保证每个条目都有位置。
            let blocked = self.desktop_blocked_cells(&cells);
            let mut order: Vec<usize> = (0..cells.len())
                .filter(|&ci| !blocked.get(ci).copied().unwrap_or(false))
                .collect();
            order.extend((0..cells.len()).filter(|&ci| blocked.get(ci).copied().unwrap_or(false)));
            (0..self.desktop_items.len())
                .map(|i| order.get(i).copied())
                .collect()
        };
        (cells, item_cell)
    }

    /// 哪些桌面格子被盒子挡住（屏幕物理像素下与盒子矩形求交）。
    ///
    /// 折叠的盒子只算标题栏高度（`HEADER_H`），已关闭的盒子不占位。
    /// 自动排列时这些格子会被跳过，避免新建/自动排列的图标被盒子盖住。
    fn desktop_blocked_cells(&self, cells: &[model::DesktopCell]) -> Vec<bool> {
        if self.cfg.boxes.is_empty() {
            return Vec::new();
        }
        let s = self.scale.max(1.0);
        let rects: Vec<(f32, f32, f32, f32)> = self
            .cfg
            .boxes
            .iter()
            .filter(|b| !b.closed)
            .map(|b| {
                let h = if b.collapsed { HEADER_H * s } else { b.h };
                (b.x, b.y, b.w, h)
            })
            .collect();
        cells
            .iter()
            .map(|c| {
                let r = desktop_cell_rect(c);
                let x = self.overlay.x as f32 + r.min.x * s;
                let y = self.overlay.y as f32 + r.min.y * s;
                let w = r.width() * s;
                let h = r.height() * s;
                rects
                    .iter()
                    .any(|&(bx, by, bw, bh)| x < bx + bw && bx < x + w && y < by + bh && by < y + h)
            })
            .collect()
    }

    /// 棋盘占位的读写前提：显示器几何与桌面首次扫描都已完成。
    ///
    /// 启动早期 `monitors`/`scale` 还是未校正值，且 `desktop_items` 只有两个系统项；
    /// 此时读写 `slots` 会把旧顺序快照成 2 格、并归一化掉尚未扫到的项。
    fn board_layout_ready(&self) -> bool {
        self.desktop_ready
            && self.pp_synced
            && !self.monitors.is_empty()
            && self.desktop_user_ready
            && self.desktop_public_ready
    }

    /// 棋盘模式同步：旧槽位优先，越界/冲突/新项填第一个空格，并把归一化结果写回配置。
    fn sync_desktop_board(&mut self) {
        if !self.cfg.desktop.board_placement {
            if !self.cfg.desktop.slots.is_empty() {
                self.cfg.desktop.slots.clear();
                self.persist();
            }
            return;
        }
        // 就绪门控之外的兜底：空扫描（或只扫到「此电脑/回收站」）绝不提交布局，
        // 否则一次早于资源管理器的扫描就会把几十个槽位归一化成 2 个。
        if !self.board_layout_ready() {
            log::debug!("桌面棋盘同步跳过：扫描/几何/桌面尚未就绪");
            return;
        }
        if self.desktop_items.iter().all(|i| i.is_system()) {
            // 早期空扫描不提交新布局，但仍可安全清掉「图标已删除」的死槽位：
            // 只保留当前仍存在的条目，不做任何新格子分配。
            let keys: std::collections::HashSet<String> = self
                .desktop_items
                .iter()
                .map(|i| model::path_key(&i.path))
                .collect();
            let before = self.cfg.desktop.slots.len();
            self.cfg.desktop.slots.retain(|s| keys.contains(&s.key));
            if self.cfg.desktop.slots.len() != before {
                log::info!(
                    "桌面扫描结果为空（仅系统项）：清理 {} 个已删除图标的槽位",
                    before - self.cfg.desktop.slots.len()
                );
                self.persist();
            } else {
                log::info!("桌面扫描结果为空（仅系统项），跳过布局提交，保留已有槽位");
            }
            return;
        }
        let cells = self.desktop_cell_layout();
        if cells.is_empty() {
            return;
        }
        let blocked = self.desktop_blocked_cells(&cells);
        let (_, normalized) = model::assign_board_slots_avoiding(
            &self.desktop_items,
            &cells,
            &self.cfg.desktop.slots,
            &blocked,
        );
        if !slots_equivalent(&self.cfg.desktop.slots, &normalized) {
            let moved = normalized
                .iter()
                .filter(|n| {
                    self.cfg
                        .desktop
                        .slots
                        .iter()
                        .find(|s| s.key == n.key)
                        .is_none_or(|s| (s.monitor, s.col, s.row) != (n.monitor, n.col, n.row))
                })
                .count();
            log::info!(
                "桌面棋盘同步：{} 项，迁移/新增 {moved} 项",
                normalized.len()
            );
            self.cfg.desktop.slots = normalized;
            self.persist();
        }
    }

    /// 桌面 Ctrl+滚轮缩放：只改图标尺寸，布局/纹理走设置页同一套联动路径。
    ///
    /// 指针停在盒子或时钟上时不接管滚轮（盒子仍按原逻辑滚动）；启动台与设置页
    /// 是独立视口，滚轮事件不会落到这里。
    fn handle_desktop_zoom(&mut self, ui: &egui::Ui) {
        if !matches!(self.drag, DragKind::None) || !matches!(self.modal, Modal::None) {
            self.zoom_wheel.reset();
            return;
        }
        let (ctrl, delta, now, hover) = ui.input(|i| {
            // 直接读原始滚轮事件：`smooth_scroll_delta` 会把一个滚轮格分摊到后续多帧，
            // 累计器可能在冷却结束后再次触发，出现「一格跳两档」。
            let delta = i
                .raw
                .events
                .iter()
                .filter_map(|event| match event {
                    egui::Event::MouseWheel { unit, delta, .. } => Some(match unit {
                        // 与 egui 默认 `line_scroll_speed` 一致：一行 = 40 点。
                        egui::MouseWheelUnit::Line => delta.y * 40.0,
                        egui::MouseWheelUnit::Page => delta.y * 400.0,
                        egui::MouseWheelUnit::Point => delta.y,
                    }),
                    _ => None,
                })
                .sum::<f32>();
            (i.modifiers.ctrl, delta, i.time, i.pointer.hover_pos())
        });
        let Some(pos) = hover.filter(|_| ctrl) else {
            self.zoom_wheel.reset();
            return;
        };
        let s = self.scale.max(1.0);
        let (px, py) = (pos.x * s, pos.y * s);
        let on_box = self
            .cfg
            .boxes
            .iter()
            .any(|b| !b.closed && model::point_in_rect(px, py, (b.x, b.y, b.w, b.h)));
        if on_box || self.clock_contains(pos) {
            self.zoom_wheel.reset();
            return;
        }
        match self.zoom_wheel.feed(delta, now) {
            1 => self.zoom_desktop_icons(true),
            -1 => self.zoom_desktop_icons(false),
            _ => {}
        }
    }

    /// 按一档放大/缩小桌面图标；结果立即落盘，重启后保持。
    fn zoom_desktop_icons(&mut self, up: bool) {
        let current = self.cfg.desktop.icon_size;
        let Some(next) = zoom::step(current, up) else {
            return;
        };
        if next == current {
            return;
        }
        self.cfg.desktop.icon_size = next;
        // 棋盘占位按新格子夹取/回填；紧凑排列在绘制时直接按新尺寸重算行列与间距。
        self.sync_desktop_board();
        let now = self.ctx.input(|i| i.time);
        self.icon_resize_at = Some(now + ICON_RESIZE_DEBOUNCE);
        self.ctx
            .request_repaint_after(std::time::Duration::from_millis(35));
        log::info!("桌面缩放：图标 {current} → {next} px（Ctrl+滚轮）");
        self.persist();
    }

    /// 把 `desktop.slots.monitor` 从「上次运行的显示器下标」重写为「当前枚举下标」。
    ///
    /// 精确匹配工作区/DPI 的屏幕原样保留；接/拔外接屏后，剩余屏幕按空间顺序配对；
    /// 彻底对不上的槽位丢弃，随后由 [`model::assign_board_slots`] 按棋盘规则重新落位。
    fn remap_slots_for_monitors(&mut self) {
        let prev = std::mem::take(&mut self.cfg.desktop.last_monitors);
        // 旧配置（升级前没有 last_monitors）无法判断屏序号语义，保持槽位原样。
        if !prev.is_empty() && !self.cfg.desktop.slots.is_empty() {
            let (remapped, dropped) =
                display::remap_slots(&prev, &self.monitors, &self.cfg.desktop.slots);
            if dropped > 0 {
                log::info!("显示器变化：{dropped} 个槽位所在屏幕已不存在，按棋盘规则重新落位");
            }
            self.cfg.desktop.slots = remapped;
        }
        self.cfg.desktop.last_monitors = display::signature(&self.monitors);
    }

    /// 启动期显示器稳定后一次性校正布局（只执行一次）。
    fn finalize_startup_layout(&mut self) {
        let sampling_done = self.monitor_stability.take().is_some();
        if !sampling_done && !self.startup_layout_pending {
            return;
        }
        // 桌面没就绪就只排队，等就绪后再重映射槽位/夹盒子——在此之前保持上次的布局。
        if !self.desktop_ready {
            self.startup_layout_pending = true;
            return;
        }
        self.startup_layout_pending = false;
        self.remap_slots_for_monitors();
        self.clamp_boxes_to_work_area();
        self.sync_desktop_board();
        self.persist();
        log::info!(
            "启动布局校正完成：{} 屏，{} 个棋盘槽位",
            self.monitors.len(),
            self.cfg.desktop.slots.len()
        );
    }

    /// 启动门控：等桌面就绪后再接管；等显示器拓扑稳定后再校正布局。
    ///
    /// 未就绪期间只渲染（按配置里上次的布局），不隐藏系统图标层、不迁移棋盘、
    /// 不夹取盒子——这些动作都会把布局洗坏。
    fn poll_startup_gate(&mut self, now: f64) {
        if !self.desktop_ready && now >= self.desktop_probe_at {
            self.desktop_probe_at = now + 0.4;
            let state = desktop::desktop_ready();
            if state.ready() {
                self.desktop_ready = true;
                log::info!("桌面已就绪：开始接管（{}）", state.summary());
                desktop::recover_stale_session();
                self.apply_desktop_layer();
                self.rebuild_desktop();
                // 显示器若已经稳定，就补做排队中的布局校正。
                if self.monitor_stability.is_none() {
                    self.finalize_startup_layout();
                }
                self.ctx.request_repaint();
            } else {
                log::debug!("桌面尚未就绪：{}", state.summary());
            }
        }

        if self.monitor_stability.is_none() || now < self.monitor_probe_at {
            return;
        }
        self.monitor_probe_at = now + 0.25;
        let found = display::sorted_monitors();
        let status = self
            .monitor_stability
            .as_mut()
            .map(|s| s.observe(&display::signature(&found), 0.25));
        match status {
            Some(display::MonitorStatus::Changed) => {
                // 启动期先不动渲染基准（仍是上次记录/首个采样），只重置叠加层几何。
                log::info!("启动期显示器拓扑变化，暂不校正布局：{} 屏", found.len());
                self.overlay = desktop::work_area();
                self.reposition_overlay();
                self.region_retry = 8;
                self.zorder_pending = true;
                self.ctx.request_repaint();
            }
            Some(display::MonitorStatus::Settling) => {
                log::debug!("启动期显示器拓扑采样中（{} 屏），等待稳定", found.len());
            }
            Some(display::MonitorStatus::Stable) => {
                self.monitors = found;
                self.log_monitors();
                // 先按空间关系重映射屏序号（保留列/行，图标不会挤到左上），
                // 桌面未就绪时夹盒子/提交棋盘会由 finalize 排队等待。
                self.remap_slots_for_monitors();
                self.finalize_startup_layout();
                self.ctx.request_repaint();
            }
            None => {}
        }
    }

    /// 把当前紧凑排列快照成棋盘占位（启用棋盘/首次拖动时调用）。
    ///
    /// 几何或扫描未就绪时拒绝快照并返回 `false`，由调用方延后重试：
    /// 否则会把不完整的图标集合固化成槽位。
    fn snapshot_current_layout(&mut self) -> bool {
        if !self.board_layout_ready() {
            log::info!("桌面占位：扫描或几何尚未就绪，延后快照");
            return false;
        }
        let cells = self.desktop_cell_layout();
        if cells.is_empty() {
            log::info!("桌面占位：网格为空，延后快照");
            return false;
        }
        // 快照同样复用遮挡表：自动整理/启用棋盘摆放时也把图标放到没被盒子挡住的格子，
        // 只有可放格子用尽才回退到被挡格子（保证每项都有位置）。
        let blocked = self.desktop_blocked_cells(&cells);
        let (map, _) =
            model::assign_board_slots_avoiding(&self.desktop_items, &cells, &[], &blocked);
        let mut slots = Vec::with_capacity(self.desktop_items.len());
        for (i, item) in self.desktop_items.iter().enumerate() {
            let Some(c) = map.get(i).copied().flatten().and_then(|ci| cells.get(ci)) else {
                continue;
            };
            slots.push(DesktopSlot {
                key: model::path_key(&item.path),
                monitor: c.monitor,
                col: c.col,
                row: c.row,
            });
        }
        self.cfg.desktop.slots = slots;
        self.cfg.desktop.board_placement = true;
        self.persist();
        true
    }

    /// 把整理层自己记录的桌面位置应用到原生图标层（启动重放）。
    ///
    /// 坐标原样存放（`IFolderView` 视图坐标），不做网格换算：这样「记录 → 重放」
    /// 是同一个坐标空间里的恒等映射，不会随每次启动漂移。
    /// 本函数不读取、也不回写会话快照；退出时仍由会话还原启动瞬间的原始位置。
    fn apply_overlay_positions_to_native(&mut self) {
        if !self.cfg.desktop.board_placement || self.cfg.desktop.overlay_positions.is_empty() {
            return;
        }
        let Some(current) = crate::platform::native_desktop::view_positions() else {
            log::info!("[layout] 原生桌面列表未就绪，跳过启动重放");
            return;
        };
        let mut name_key: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for it in &self.desktop_items {
            name_key.insert(it.display_name().to_lowercase(), model::path_key(&it.path));
        }
        let pos_of: std::collections::HashMap<&str, (i32, i32)> = self
            .cfg
            .desktop
            .overlay_positions
            .iter()
            .map(|p| (p.key.as_str(), (p.x, p.y)))
            .collect();
        let mut targets: Vec<(String, i32, i32)> = Vec::new();
        for (text, _, _) in &current {
            let Some(key) = name_key.get(&text.to_lowercase()) else {
                continue;
            };
            let Some((x, y)) = pos_of.get(key.as_str()) else {
                continue;
            };
            targets.push((text.clone(), *x, *y));
        }
        if targets.is_empty() {
            return;
        }
        let (ok, fail) = crate::platform::native_desktop::apply_view_positions(&targets);
        log::info!("[layout] 启动重放整理层位置：成功 {ok} 项，失败 {fail} 项");
    }

    /// 退出前把桌面图标当前精确位置记入整理层自己的布局（供下次启动重放）。
    ///
    /// 只写 `desktop.overlay_positions`，不写会话快照：随后 `session::rollback`
    /// 仍按启动时的原始位置还原原生桌面，整理层的拖动结果只留在自己的记录里。
    /// 这里重建整份记录，天然完成「删除项移除、新增项追加」。
    fn record_native_positions_to_overlay(&mut self) {
        if !self.cfg.desktop.board_placement || self.desktop_items.is_empty() {
            return;
        }
        let Some(current) = crate::platform::native_desktop::view_positions() else {
            return;
        };
        let mut name_key: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for it in &self.desktop_items {
            name_key.insert(it.display_name().to_lowercase(), model::path_key(&it.path));
        }
        let mut recorded: Vec<OverlayPosition> = Vec::new();
        for (text, x, y) in &current {
            let Some(key) = name_key.get(&text.to_lowercase()) else {
                continue;
            };
            recorded.push(OverlayPosition {
                key: key.clone(),
                x: *x,
                y: *y,
            });
        }
        if recorded != self.cfg.desktop.overlay_positions {
            log::info!("[layout] 退出前记录整理层桌面位置：{} 项", recorded.len());
            self.cfg.desktop.overlay_positions = recorded;
            self.persist();
        }
    }

    /// 「恢复自动排列」：清空占位，回到按当前排序的紧凑网格。
    fn restore_auto_arrange(&mut self) {
        if !self.cfg.desktop.board_placement && self.cfg.desktop.slots.is_empty() {
            self.toast_msg(crate::i18n::tr("当前已是自动排列"));
            return;
        }
        self.cfg.desktop.board_placement = false;
        self.cfg.desktop.slots.clear();
        self.cfg.desktop.manual_order.clear();
        self.rebuild_desktop();
        self.persist();
        self.toast_msg(crate::i18n::tr("已恢复自动排列：图标按当前排序紧凑排列"));
    }

    /// 重新启用棋盘摆放（明确入口，避免用户以为功能丢失）。
    fn enable_board_placement(&mut self) {
        if self.cfg.desktop.board_placement {
            self.toast_msg(crate::i18n::tr(
                "棋盘摆放已启用：直接拖到任意格即可固定位置",
            ));
            return;
        }
        if !self.snapshot_current_layout() {
            self.toast_msg(crate::i18n::tr("桌面尚未就绪，请稍后再启用棋盘摆放"));
            return;
        }
        self.toast_msg(crate::i18n::tr("已启用棋盘摆放：拖到任意格即可固定位置"));
    }

    /// 桌面拖放落格：空格固定占用；已占格按配置交换或生成新盒子。
    fn place_desktop_item(&mut self, pos: Pos2, path: &Path) {
        if !self.cfg.desktop.board_placement && !self.snapshot_current_layout() {
            self.toast_msg(crate::i18n::tr("桌面尚未就绪，已取消移动"));
            return;
        }
        // 这里刻意不再调用 `sync_desktop_board`：它会把槽位按当前条目重新归一化并落盘，
        // 让「释放时算出的起点格」与「拖动中画落点框用的槽位」出现偏差，表现为
        // 落点框和实际落点对不上。落盘交给下面的 set_desktop_slot 即可。
        let cells = self.desktop_cell_layout();
        let Some(target) = cell_index_exact_at(&cells, pos) else {
            self.toast_msg(crate::i18n::tr("未落在桌面格子上，已取消移动"));
            return;
        };
        let blocked = self.desktop_blocked_cells(&cells);
        let (map, _) = model::assign_board_slots_avoiding(
            &self.desktop_items,
            &cells,
            &self.cfg.desktop.slots,
            &blocked,
        );
        let Some(from_item) = self.desktop_items.iter().position(|i| i.path == *path) else {
            return;
        };
        let Some(from_cell) = map.get(from_item).copied().flatten() else {
            return;
        };
        if from_cell == target {
            return;
        }
        let occupant = map
            .iter()
            .enumerate()
            .find(|(i, c)| *i != from_item && **c == Some(target))
            .map(|(i, _)| i);
        let Some(occ_item) = occupant else {
            let item_path = self.desktop_items[from_item].path.clone();
            self.set_desktop_slot(&item_path, &cells[target]);
            self.persist();
            log::info!(
                "桌面落格：{} → monitor={} col={} row={}",
                path.display(),
                cells[target].monitor,
                cells[target].col,
                cells[target].row
            );
            self.toast_msg(crate::i18n::tr("已移动到空格"));
            return;
        };
        let from_key = model::path_key(&self.desktop_items[from_item].path);
        let occ_key = model::path_key(&self.desktop_items[occ_item].path);
        match self.cfg.desktop.drop_on_occupied {
            OccupiedDropMode::Swap => {
                if model::swap_desktop_slots(&mut self.cfg.desktop.slots, &from_key, &occ_key) {
                    let from_name = self.desktop_items[from_item].name.clone();
                    let occ_name = self.desktop_items[occ_item].name.clone();
                    self.persist();
                    log::info!("桌面落格交换：{from_name} ↔ {occ_name}");
                    self.toast_msg(crate::i18n::trf(
                        "已交换「{}」与「{}」的位置",
                        &[&from_name, &occ_name],
                    ));
                }
            }
            OccupiedDropMode::NewBox => {
                // 系统项不能被收纳进盒子（无磁盘路径）；落点占位者若是系统项则排除，
                // 只收纳被拖项，保持在原格不动。
                if self.desktop_items[from_item].is_system() {
                    log::info!("系统项落格建盒被拒绝：{}", path.display());
                    self.toast_msg(crate::i18n::tr(
                        "「此电脑」「回收站」是系统项，不能收进盒子；可拖到空格或改用交换位置",
                    ));
                    return;
                }
                let cell = cells[target];
                let mut members = vec![self.desktop_items[from_item].path.clone()];
                if !self.desktop_items[occ_item].is_system() {
                    members.push(self.desktop_items[occ_item].path.clone());
                }
                self.create_box_with_members_at(cell, &members);
            }
        }
    }

    fn set_desktop_slot(&mut self, path: &Path, cell: &model::DesktopCell) {
        let key = model::path_key(path);
        if let Some(slot) = self.cfg.desktop.slots.iter_mut().find(|s| s.key == key) {
            slot.monitor = cell.monitor;
            slot.col = cell.col;
            slot.row = cell.row;
        } else {
            self.cfg.desktop.slots.push(DesktopSlot {
                key,
                monitor: cell.monitor,
                col: cell.col,
                row: cell.row,
            });
        }
        self.cfg.desktop.board_placement = true;
    }

    /// 在落点格中心新建盒子并收纳给定成员（文件只移动引用）。
    fn create_box_with_members_at(&mut self, cell: model::DesktopCell, members: &[PathBuf]) {
        let scale = self.scale.max(1.0);
        let cx = self.overlay.x as f32 + (cell.x + cell.w * 0.5) * scale;
        let cy = self.overlay.y as f32 + (cell.y + cell.h * 0.5) * scale;
        let idx = self.create_box_kind_at(BoxKind::Normal, None, Some((cx, cy)));
        for path in members {
            self.clear_manual_override(path);
        }
        let added = self.add_members(idx, members);
        log::info!("桌面落格生成盒子：{added} 项 → box={idx}");
        self.toast_msg(crate::i18n::trf("已在落点新建盒子并收纳 {} 项", &[&added]));
    }

    /// 指针在盒子内的显示下标：命中格子优先，间隙取最近格子中心（半格阈值）。
    fn box_drop_display_index(&self, idx: usize, pos: Pos2) -> Option<usize> {
        let n = self.box_filtered_indices(idx).len();
        let list = self.boxes.get(idx)?.nav_list;
        if n == 0 || !list.contains(pos) {
            return None;
        }
        let mut best: Option<(f32, usize)> = None;
        for display in 0..n {
            let cell = self.box_cell_rect(idx, display).intersect(list);
            if cell.contains(pos) {
                return Some(display);
            }
            let d = cell.center().distance(pos);
            match best {
                Some((best_d, _)) if d >= best_d => {}
                _ => best = Some((d, display)),
            }
        }
        let rt = &self.boxes[idx];
        let max_d = match rt.nav_view {
            BoxView::List => rt.nav_row_h * 0.5,
            _ => rt.nav_cell.x.max(rt.nav_cell.y) * 0.5,
        };
        best.filter(|(d, _)| *d <= max_d).map(|(_, i)| i)
    }

    /// 盒子内单项拖动：在可见序列内重排，写回真实 items 与 manual_order。
    fn reorder_box_item(&mut self, idx: usize, pos: Pos2, path: &Path) {
        let filtered = self.box_filtered_indices(idx);
        let Some(from_disp) = filtered
            .iter()
            .position(|&r| self.boxes[idx].items[r].path == *path)
        else {
            return;
        };
        let Some(target_disp) = self.box_drop_display_index(idx, pos) else {
            return;
        };
        if target_disp == from_disp {
            return;
        }
        let mut display_items: Vec<ItemMeta> = filtered
            .iter()
            .map(|&r| self.boxes[idx].items[r].clone())
            .collect();
        let moved = display_items.remove(from_disp);
        let insert = target_disp.min(display_items.len());
        display_items.insert(insert, moved);
        for (slot, &real) in filtered.iter().enumerate() {
            self.boxes[idx].items[real] = display_items[slot].clone();
        }
        self.cfg.boxes[idx].manual_order = model::manual_order_of(&self.boxes[idx].items);
        self.persist();
        log::info!(
            "盒子拖放：{} 从显示位 {from_disp} 移到 {insert}（box={idx} 手动顺序已保存）",
            path.display()
        );
    }

    /// 盒子内多选整块拖动：保持组内相对顺序，整体插到目标显示位。
    fn reorder_box_items_block(&mut self, idx: usize, pos: Pos2, paths: &[PathBuf]) {
        let Some(target_disp) = self.box_drop_display_index(idx, pos) else {
            return;
        };
        let filtered = self.box_filtered_indices(idx);
        let mut display_items: Vec<ItemMeta> = filtered
            .iter()
            .map(|&r| self.boxes[idx].items[r].clone())
            .collect();
        let mut moved: Vec<ItemMeta> = Vec::new();
        let mut removed_before = 0usize;
        let mut i = 0usize;
        while i < display_items.len() {
            if paths.contains(&display_items[i].path) {
                if i < target_disp {
                    removed_before += 1;
                }
                moved.push(display_items.remove(i));
            } else {
                i += 1;
            }
        }
        if moved.is_empty() {
            return;
        }
        let insert = target_disp
            .saturating_sub(removed_before)
            .min(display_items.len());
        for (off, item) in moved.into_iter().enumerate() {
            display_items.insert(insert + off, item);
        }
        for (slot, &real) in filtered.iter().enumerate() {
            self.boxes[idx].items[real] = display_items[slot].clone();
        }
        self.cfg.boxes[idx].manual_order = model::manual_order_of(&self.boxes[idx].items);
        self.persist();
        log::info!(
            "盒子整组拖放：{n} 项移到显示位 {insert}（box={idx} 手动顺序已保存）",
            n = paths.len()
        );
    }

    /// 盒子内容区（物理像素）：标题栏以下、左右/底部内边距以内，与 `draw_box` 的 `body` 一致。
    ///
    /// 命中测试、拖拽落点、拖动夹取都以它为准，避免在标题栏/圆角外触发图标操作。
    fn box_content_px(&self, b: &BoxConfig) -> model::RectF {
        let scale = self.scale.max(1.0);
        let k = self.ui_k_at(b.x + b.w * 0.5, b.y + b.h * 0.5);
        let pad = PAD * k * scale;
        let header = HEADER_H * k * scale;
        (
            b.x + pad,
            b.y + header,
            (b.w - pad * 2.0).max(0.0),
            (b.h - header - pad).max(0.0),
        )
    }
}

impl DeskApp {
    /// 独立设置窗口：托盘菜单与盒子菜单都能打开。
    fn show_settings(&mut self) {
        if !self.settings_open {
            return;
        }
        let ctx = self.ctx.clone();
        let viewport_id = egui::ViewportId::from_hash_of("deskneat-settings");
        let pal = self.pal;
        let snapshot = self.cfg.clone();
        let mut actions: Vec<UiAction> = Vec::new();
        let mut close_by_viewport = false;
        let request_focus = self.settings_needs_focus;
        let was_slider_held = self.icon_slider_held;
        let settings_title = crate::i18n::tr("DeskNeat · 设置");
        // 设置窗口是普通不透明窗口：必须显式 `transparent = false`。
        // eframe 0.37 会让未显式声明的子视口继承根视口（桌面叠加层）的透明属性；
        // 一旦继承成透明窗口，点击切换前台触发 DWM 重合成时，桌面图标会从窗口里
        // 一闪而过。不要再给这个窗口加 DWM Mica/玻璃：玻璃层同样依赖透明合成，
        // 会在激活/失活瞬间闪出桌面，而底色本来就是近不透明的。
        let builder = ui::viewport_builder(false)
            .with_title(settings_title)
            .with_inner_size([SETTINGS_W, SETTINGS_H])
            .with_min_inner_size([560.0, 420.0])
            .with_position(self.settings_center())
            .with_resizable(true)
            .with_always_on_top();
        {
            let cfg = &mut self.cfg;
            let icon_slider_held = &mut self.icon_slider_held;
            ctx.show_viewport_immediate(viewport_id, builder, |ui, _class| {
                let full = ui.max_rect();
                let bg = pal.window_bg;
                ui.painter().rect_filled(full, egui::CornerRadius::ZERO, bg);
                // 标题栏：顶点色渐变（Mesh），不铺整屏纹理。
                let header = Rect::from_min_max(
                    full.min,
                    egui::pos2(full.right(), full.top() + theme::space(6.5)),
                );
                theme::paint_vertical_gradient(
                    ui.painter(),
                    header,
                    theme::blend(bg, pal.card_bg, 0.9),
                    bg,
                );
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(
                        theme::space(2.0) as i8,
                        theme::space(2.0) as i8,
                    ))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(ui::theme::popup_title(crate::i18n::tr("设置"), &pal));
                            ui.add_space(theme::SPACE);
                            ui.label(ui::theme::popup_hint(crate::i18n::tr("修改即时保存"), &pal));
                        });
                        ui.add_space(theme::SPACE);
                        ui.separator();
                        ui.add_space(theme::SPACE);
                        // 设置页自己管理左右分栏与滚动，这里不再套 ScrollArea。
                        ui::settings::show(ui, cfg, &pal, &mut actions, icon_slider_held);
                    });
                if ui.input(|i| i.viewport().close_requested()) {
                    close_by_viewport = true;
                }
                let escape_pressed = ui.input(|i| i.key_pressed(egui::Key::Escape));
                let hotkey_cancelled = ui::settings::take_hotkey_escape();
                if escape_pressed && !hotkey_cancelled {
                    close_by_viewport = true;
                }
            });
        }
        if request_focus {
            self.settings_needs_focus = false;
            self.ctx
                .send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Focus);
        }
        self.apply_actions(actions);
        if self.cfg != snapshot {
            let old = snapshot;
            self.on_config_changed(&old);
        }
        // 图标尺寸滑杆松开后主动补一帧，让叠加层用最终尺寸发起纹理解码。
        if was_slider_held && !self.icon_slider_held {
            self.ctx.request_repaint();
        }
        if close_by_viewport {
            self.settings_open = false;
            self.icon_slider_held = false;
            crate::platform::message_window::set_settings_open(false);
            // 关闭设置时结束快捷键录制，避免键盘钩子继续吞键。
            ui::settings::stop_hotkey_capture(&self.ctx);
            log::info!("设置窗口已关闭");
        }
    }

    fn show_modals(&mut self) {
        let ctx = self.ctx.clone();
        if !matches!(self.modal, Modal::None) && self.modal_anchor.is_none() {
            // 弹窗居中在「鼠标所在显示器」的工作区，而不是整个叠加层视口。
            // 根因：叠加层窗口横跨全部显示器工作区的并集，`CENTER_CENTER` 的锚点落在
            // 并集中心；双屏并排时正好是两块屏的交界处，弹窗一半压在另一块屏的窗口
            // 下面，看起来"画在这里"，实际只有半块屏上的那部分点得到。
            let work = desktop::cursor_work_area();
            let s = self.scale.max(1.0);
            let cx = (work.x as f32 + work.w as f32 * 0.5 - self.overlay.x as f32) / s;
            let cy = (work.y as f32 + work.h as f32 * 0.5 - self.overlay.y as f32) / s - 60.0;
            self.modal_anchor = Some(egui::pos2(cx, cy));
            log::info!(
                "弹窗定位：鼠标所在工作区 {},{} {}x{}（缩放 {s:.2}）→ 居中点 {cx:.1},{cy:.1}",
                work.x,
                work.y,
                work.w,
                work.h
            );
        }
        let anchor = self
            .modal_anchor
            .unwrap_or_else(|| ctx.content_rect().center());
        match std::mem::replace(&mut self.modal, Modal::None) {
            Modal::None => {}
            Modal::Confirmation(kind) => {
                let (title, detail, danger) = match kind {
                    BoxConfirm::DeleteTodo { idx } => {
                        let name = self
                            .cfg
                            .boxes
                            .get(idx)
                            .map(|b| b.name.clone())
                            .unwrap_or_default();
                        let count = self.cfg.boxes.get(idx).map(|b| b.todos.len()).unwrap_or(0);
                        (
                            crate::i18n::tr("删除待办盒子"),
                            crate::i18n::trf(
                                "将删除「{}」并清空其中 {} 条事项，此操作不可撤销。\n关闭只是隐藏、可在设置页重开；删除不会保留任何内容。",
                                &[&name, &count],
                            ),
                            true,
                        )
                    }
                    BoxConfirm::Dissolve { idx } => {
                        let name = self
                            .cfg
                            .boxes
                            .get(idx)
                            .map(|b| b.name.clone())
                            .unwrap_or_default();
                        let count = self
                            .cfg
                            .boxes
                            .get(idx)
                            .map(|b| b.members.len())
                            .unwrap_or(0);
                        (
                            crate::i18n::tr("解散盒子"),
                            crate::i18n::trf(
                                "将解散「{}」并删除 {} 条成员引用。\n不会删除任何真实文件，这些图标会立即回到桌面。",
                                &[&name, &count],
                            ),
                            false,
                        )
                    }
                };
                let pal = self.pal;
                let dark = self.dark;
                let mut decision: Option<bool> = None;
                let mut ok_rect: Option<Rect> = None;
                let mut ok_hovered = false;
                let resp =
                    theme::popup_window(Id::unique("modal-confirm"), title, &pal, dark, anchor)
                        .show(&ctx, |ui| {
                            ui.label(theme::popup_title(title, &pal));
                            ui.add_space(6.0);
                            ui.separator();
                            ui.add_space(10.0);
                            // 文案异常长时在正文内部滚动，标题与按钮行始终可见、不被裁切。
                            let body_max = (ctx.content_rect().height() * 0.6).max(120.0);
                            egui::ScrollArea::vertical()
                                .max_height(body_max)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::Label::new(theme::popup_body(detail, &pal)).wrap(),
                                    );
                                });
                            ui.add_space(6.0);
                            ui.label(theme::popup_hint(
                                crate::i18n::tr(if danger {
                                    "确认后立即生效，且无法恢复。"
                                } else {
                                    "不会影响磁盘上的任何文件。"
                                }),
                                &pal,
                            ));
                            ui.add_space(14.0);
                            theme::popup_buttons(ui, |ui| {
                                let ok = if danger {
                                    theme::primary_button(
                                        ui,
                                        crate::i18n::tr("确认删除"),
                                        true,
                                        &pal,
                                    )
                                } else {
                                    theme::primary_button(
                                        ui,
                                        crate::i18n::tr("确认解散"),
                                        false,
                                        &pal,
                                    )
                                };
                                ok_rect = Some(ok.rect);
                                ok_hovered = ok.hovered();
                                let ok = ok.clicked();
                                ui.add_space(8.0);
                                let cancel = theme::ghost_button(ui, crate::i18n::tr("取消"), &pal)
                                    .clicked();
                                if ok {
                                    decision = Some(true);
                                }
                                if cancel {
                                    decision = Some(false);
                                }
                            });
                        });
                if let Some(r) = &resp {
                    let pressed = ctx.input(|i| i.pointer.any_pressed());
                    if pressed {
                        log::info!(
                            "确认框几何：window={:?} ok={:?} hovered={ok_hovered} screen={:?} pp={:.3} pointer={:?}",
                            r.response.rect,
                            ok_rect,
                            ctx.content_rect(),
                            ctx.pixels_per_point(),
                            ctx.input(|i| i.pointer.interact_pos())
                        );
                    }
                }
                match decision {
                    Some(true) => match kind {
                        BoxConfirm::DeleteTodo { idx } => self.delete_todo_box(idx),
                        BoxConfirm::Dissolve { idx } => self.delete_box(idx),
                    },
                    Some(false) => {}
                    None => self.modal = Modal::Confirmation(kind),
                }
            }
            Modal::Color {
                idx,
                mut color,
                mut alpha,
                orig_color,
                orig_alpha,
            } => {
                let pal = self.pal;
                let dark = self.dark;
                let mut apply = false;
                let mut cancel = false;
                theme::popup_window(
                    Id::unique("modal-color"),
                    crate::i18n::tr("盒子配色"),
                    &pal,
                    dark,
                    anchor,
                )
                .show(&ctx, |ui| {
                    ui.label(theme::popup_title(crate::i18n::tr("盒子配色"), &pal));
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(10.0);
                    ui.label(theme::popup_body(crate::i18n::tr("底色"), &pal));
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        for preset in ui::BOX_PRESETS {
                            let selected = preset == color;
                            let (rect, resp) =
                                ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
                            let fill = Color32::from_rgb(preset[0], preset[1], preset[2]);
                            ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
                            let ring = if selected {
                                Stroke::new(2.0, Color32::WHITE)
                            } else if resp.hovered() {
                                Stroke::new(2.0, pal.accent)
                            } else {
                                Stroke::new(1.0, pal.border)
                            };
                            ui.painter().rect_stroke(
                                rect,
                                CornerRadius::same(8),
                                ring,
                                egui::StrokeKind::Inside,
                            );
                            if resp.clicked() {
                                color = preset;
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.label(theme::popup_hint(
                        crate::i18n::tr("不透明度越低，弹窗与其上文字越需要更实的底板。"),
                        &pal,
                    ));
                    ui.add_space(8.0);
                    // 与设置面板同一套滑杆：名称在左、轨道铺满本行剩余宽度、数值在右。
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.allocate_ui_with_layout(
                            egui::vec2(72.0, 24.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.label(
                                    egui::RichText::new(crate::i18n::tr("不透明度"))
                                        .size(12.5)
                                        .color(pal.text),
                                );
                            },
                        );
                        let mut value = alpha as u32;
                        if theme::slider_u32_fill(
                            ui,
                            "box_color_alpha",
                            &pal,
                            &mut value,
                            10..=235,
                            true,
                        )
                        .changed()
                        {
                            alpha = value as u8;
                        }
                        ui.allocate_ui_with_layout(
                            egui::vec2(56.0, 18.0),
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{:.0}%",
                                        alpha as f32 / 255.0 * 100.0
                                    ))
                                    .size(11.5)
                                    .color(pal.text_dim),
                                );
                            },
                        );
                    });
                    ui.add_space(2.0);
                    ui.add_space(14.0);
                    theme::popup_buttons(ui, |ui| {
                        if theme::primary_button(ui, crate::i18n::tr("应用更改"), false, &pal)
                            .clicked()
                        {
                            apply = true;
                        }
                        ui.add_space(8.0);
                        if theme::ghost_button(ui, crate::i18n::tr("取消"), &pal).clicked() {
                            cancel = true;
                        }
                    });
                });
                // 实时预览：弹窗里的临时取色/不透明度直接写进盒子，盒子上手即时变色，
                // 不需要先点「应用更改」；只有点「应用更改」才落盘。
                if let Some(b) = self.cfg.boxes.get_mut(idx) {
                    if (b.color, b.alpha) != (color, alpha) {
                        b.color = color;
                        b.alpha = alpha;
                        // 桌面叠加层不在本视口，主动安排一帧让盒子立刻重画。
                        self.ctx.request_repaint();
                    }
                }
                if apply {
                    self.persist();
                }
                if cancel {
                    // 取消：把实时预览写进去的值回滚到打开弹窗时的原值。
                    if let Some(b) = self.cfg.boxes.get_mut(idx) {
                        b.color = orig_color;
                        b.alpha = orig_alpha;
                    }
                    self.ctx.request_repaint();
                }
                if !apply && !cancel {
                    self.modal = Modal::Color {
                        idx,
                        color,
                        alpha,
                        orig_color,
                        orig_alpha,
                    };
                }
            }
            Modal::TodoDue(mut edit) => {
                let pal = self.pal;
                let dark = self.dark;
                let now = crate::reminder::scheduler::now_secs();
                let zone = crate::reminder::time::SystemZone;
                let today = zone.utc_to_local(now);
                let default_minute = crate::reminder::scheduler::settings().daily_minute;
                let quick_id = Id::unique("todo-due-quick");
                let date_id = Id::unique("todo-due-date");
                let time_id = Id::unique("todo-due-time");
                let mut save = false;
                let mut clear = false;
                let mut cancel = false;
                let mut want_keyboard = false;
                // 只在打开后的第一帧抢焦点；之后由用户点击决定。
                let need_focus = edit.focus;
                edit.focus = false;
                theme::popup_window(
                    Id::unique("modal-todo-due"),
                    crate::i18n::tr("到期提醒"),
                    &pal,
                    dark,
                    anchor,
                )
                .show(&ctx, |ui| {
                        // 用「绘制前」的焦点：单行 TextEdit 收到回车会在同一帧放弃焦点。
                        let focused_before = ui.ctx().memory(|m| m.focused());
                        let typing = matches!(
                            focused_before,
                            Some(id) if id == quick_id || id == date_id || id == time_id
                        );
                        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
                        ui.label(theme::popup_title(crate::i18n::tr("到期提醒"), &pal));
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(10.0);
                        ui.label(theme::popup_body(
                            crate::i18n::tr("快捷设置（相对当前时间）"),
                            &pal,
                        ));
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            let presets: [(&str, crate::reminder::time::LocalTime); 6] = [
                                ("30 分钟后", zone.utc_to_local(now + 30 * 60)),
                                ("1 小时后", zone.utc_to_local(now + 60 * 60)),
                                ("3 小时后", zone.utc_to_local(now + 180 * 60)),
                                (
                                    "今天 18:00",
                                    crate::reminder::time::LocalTime::new(today.day, 18 * 60),
                                ),
                                (
                                    "明天 09:00",
                                    crate::reminder::time::LocalTime::new(today.day + 1, 9 * 60),
                                ),
                                (
                                    "下周一 09:00",
                                    crate::reminder::next_weekday_local(now, 1, 9 * 60, &zone),
                                ),
                            ];
                            for (label, local) in presets {
                                if ui.button(crate::i18n::tr(label)).clicked() {
                                    let (year, month, day) =
                                        crate::reminder::time::civil_from_days(local.day);
                                    edit.date = format!("{year:04}-{month:02}-{day:02}");
                                    edit.time = format!(
                                        "{:02}:{:02}",
                                        local.minute / 60,
                                        local.minute % 60
                                    );
                                    edit.quick = format!("{} {}", edit.date, edit.time);
                                    edit.quick_dirty = false;
                                    edit.quick_error = None;
                                    edit.all_day = false;
                                    edit.error = None;
                                }
                            }
                        });
                        ui.add_space(10.0);
                        ui.label(theme::popup_body(crate::i18n::tr("手动输入"), &pal));
                        ui.add_space(6.0);
                        let quick_resp = ui
                            .scope(|ui| {
                                theme::apply_popup_edit_visuals(ui, &pal);
                                ui.add(
                                    egui::TextEdit::singleline(&mut edit.quick)
                                        .id(quick_id)
                                        .desired_width(f32::INFINITY)
                                        .margin(egui::vec2(8.0, 6.0))
                                        .text_color(pal.text)
                                        .hint_text(crate::i18n::tr(
                                            "如 11-20 14:30、明天 09:00、下周一 9点",
                                        )),
                                )
                            })
                            .inner;
                        if quick_resp.has_focus() {
                            ui.painter().rect_stroke(
                                quick_resp.rect.expand(1.0),
                                egui::CornerRadius::same(9),
                                Stroke::new(1.5, pal.accent),
                                egui::StrokeKind::Inside,
                            );
                        }
                        if quick_resp.clicked() && !quick_resp.has_focus() {
                            want_keyboard = true;
                            quick_resp.request_focus();
                        }
                        if need_focus {
                            want_keyboard = true;
                            quick_resp.request_focus();
                        }
                        if quick_resp.changed() {
                            edit.quick_dirty = true;
                            edit.quick_error = None;
                            // 能解析就同步下面两个框；解析不了只提示、绝不改写用户输入。
                            if let Ok(parsed) = crate::reminder::parse_due_text(
                                &edit.quick,
                                now,
                                &zone,
                                default_minute,
                            ) {
                                let (year, month, day) =
                                    crate::reminder::time::civil_from_days(parsed.local.day);
                                edit.date = format!("{year:04}-{month:02}-{day:02}");
                                edit.time = format!(
                                    "{:02}:{:02}",
                                    parsed.local.minute / 60,
                                    parsed.local.minute % 60
                                );
                                edit.all_day = !parsed.has_time;
                                edit.error = None;
                            }
                        } else if quick_resp.lost_focus() && !enter {
                            // 离开输入框时先校验一次：看不懂就给原因，输入原样保留。
                            edit.quick_error = crate::reminder::parse_due_text(
                                &edit.quick,
                                now,
                                &zone,
                                default_minute,
                            )
                            .err();
                        }

                        ui.add_space(6.0);
                        let mut date_changed = false;
                        let mut time_changed = false;
                        let mut all_day_changed = false;
                        ui.horizontal(|ui| {
                            ui.label(theme::popup_hint(crate::i18n::tr("或分开填写"), &pal));
                            let date_resp = ui
                                .scope(|ui| {
                                    theme::apply_popup_edit_visuals(ui, &pal);
                                    ui.add(
                                        egui::TextEdit::singleline(&mut edit.date)
                                            .id(date_id)
                                            .desired_width(104.0)
                                            .margin(egui::vec2(6.0, 4.0))
                                            .text_color(pal.text)
                                            .hint_text("YYYY-MM-DD"),
                                    )
                                })
                                .inner;
                            let time_resp = ui
                                .scope(|ui| {
                                    theme::apply_popup_edit_visuals(ui, &pal);
                                    ui.add_enabled(
                                        !edit.all_day,
                                        egui::TextEdit::singleline(&mut edit.time)
                                            .id(time_id)
                                            .desired_width(62.0)
                                            .margin(egui::vec2(6.0, 4.0))
                                            .text_color(pal.text)
                                            .hint_text("HH:MM"),
                                    )
                                })
                                .inner;
                            for resp in [&date_resp, &time_resp] {
                                if resp.has_focus() {
                                    ui.painter().rect_stroke(
                                        resp.rect.expand(1.0),
                                        egui::CornerRadius::same(9),
                                        Stroke::new(1.5, pal.accent),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                if resp.clicked() && !resp.has_focus() {
                                    want_keyboard = true;
                                    resp.request_focus();
                                }
                            }
                            date_changed = date_resp.changed();
                            time_changed = time_resp.changed();
                            let all_day_resp =
                                ui.checkbox(&mut edit.all_day, crate::i18n::tr("只设日期"));
                            all_day_changed = all_day_resp.changed();
                        });
                        // 分开填写有改动时，用它们回填单行框（保持在同一条数据上改）。
                        if date_changed || time_changed || all_day_changed {
                            edit.quick_dirty = false;
                            edit.quick_error = None;
                            edit.error = None;
                            edit.quick = if edit.all_day {
                                edit.date.trim().to_string()
                            } else {
                                format!("{} {}", edit.date.trim(), edit.time.trim())
                            };
                        }
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.label(crate::i18n::tr("重复"));
                            egui::ComboBox::from_id_salt("todo-due-repeat")
                                .selected_text(edit.repeat.label())
                                .show_ui(ui, |ui| {
                                    for rule in RepeatRule::ALL {
                                        ui.selectable_value(&mut edit.repeat, rule, rule.label());
                                    }
                                });
                        });
                        if edit.repeat == RepeatRule::Interval {
                            ui.horizontal_wrapped(|ui| {
                                for minutes in crate::config::INTERVAL_PRESETS_MIN {
                                    let label = if minutes.is_multiple_of(60) {
                                        crate::i18n::trf("每 {} 小时", &[&(minutes / 60)])
                                    } else {
                                        crate::i18n::trf("每 {} 分钟", &[&minutes])
                                    };
                                    if ui
                                        .selectable_label(edit.interval_min == minutes, label)
                                        .clicked()
                                    {
                                        edit.interval_min = minutes;
                                    }
                                }
                                ui.add(
                                    egui::DragValue::new(&mut edit.interval_min)
                                        .range(crate::config::MIN_INTERVAL_MIN..=10_080)
                                        .suffix(crate::i18n::tr(" 分钟")),
                                );
                            });
                        }
                        ui.add_space(4.0);
                        ui.label(theme::popup_hint(
                            crate::i18n::tr(
                                "手输支持 2026-11-20 14:30 / 11-20 14:30 / 明天 09:00 / 下周一 9点 / 14:30；\
                                 只写日期时按每日提醒时刻提醒。",
                            ),
                            &pal,
                        ));
                        if let Some(err) = &edit.quick_error {
                            ui.add_space(4.0);
                            ui.colored_label(DUE_DANGER, err.clone());
                        }
                        if let Some(err) = &edit.error {
                            ui.add_space(4.0);
                            ui.colored_label(DUE_DANGER, err.clone());
                        }
                        if esc {
                            cancel = true;
                        } else if enter && typing {
                            save = true;
                        }
                        ui.add_space(14.0);
                        theme::popup_buttons(ui, |ui| {
                            if theme::primary_button(ui, crate::i18n::tr("保存"), false, &pal)
                                .clicked()
                            {
                                save = true;
                            }
                            ui.add_space(8.0);
                            if theme::ghost_button(ui, crate::i18n::tr("清除"), &pal).clicked() {
                                clear = true;
                            }
                            ui.add_space(8.0);
                            if theme::ghost_button(ui, crate::i18n::tr("取消"), &pal).clicked() {
                                cancel = true;
                            }
                        });
                    },
                );
                if want_keyboard {
                    self.begin_text_input();
                }
                if cancel {
                    self.end_text_input();
                } else if save {
                    // 单行框是最后编辑的字段就以它为准；否则按分开填写校验。
                    let parsed = if edit.quick_dirty {
                        match crate::reminder::parse_due_text(
                            &edit.quick,
                            now,
                            &zone,
                            default_minute,
                        ) {
                            Ok(parsed) => {
                                edit.all_day = !parsed.has_time;
                                Ok(parsed.local)
                            }
                            Err(msg) => Err(msg),
                        }
                    } else {
                        crate::reminder::parse_local_input(&edit.date, &edit.time, edit.all_day)
                            .ok_or_else(|| {
                                "日期或时刻无效：日期用 YYYY-MM-DD，时刻用 HH:MM".to_string()
                            })
                    };
                    match parsed {
                        Ok(local) => {
                            let local = if edit.all_day {
                                crate::reminder::time::LocalTime::new(local.day, 0)
                            } else {
                                local
                            };
                            self.apply_due_edit(&edit, local);
                            self.end_text_input();
                        }
                        Err(msg) => {
                            if edit.quick_dirty {
                                edit.quick_error = Some(msg);
                            } else {
                                edit.error = Some(msg);
                            }
                            self.modal = Modal::TodoDue(edit);
                        }
                    }
                } else if clear {
                    self.clear_due(edit.box_idx, &edit.todo_id);
                    self.end_text_input();
                } else if !cancel {
                    self.modal = Modal::TodoDue(edit);
                }
            }
        }
        if matches!(self.modal, Modal::None) {
            // 弹窗结束：清掉本次居中点，下次打开按当时的鼠标所在屏重新算。
            self.modal_anchor = None;
        }
    }

    fn draw_status(&mut self, ui: &mut egui::Ui) {
        let Some((text, until)) = self.toast.clone() else {
            return;
        };
        let now = ui.input(|i| i.time);
        let until = if until.is_finite() { until } else { now + 4.0 };
        self.toast = Some((text.clone(), until));
        let full = ui.max_rect();
        let pal = self.pal;
        let dark = self.dark;
        let galley =
            ui.painter()
                .layout_no_wrap(text.clone(), FontId::proportional(12.5), pal.text);
        let width = (galley.size().x + 36.0).clamp(140.0, 560.0);
        let rect = Rect::from_center_size(
            egui::pos2(full.center().x, full.bottom() - 46.0),
            egui::vec2(width, 36.0),
        );
        // 与弹窗同一套语言：浮层底板 + 1px 边框 + E2 投影，始终比半透明盒子更实。
        let radius = CornerRadius::same(theme::MENU_RADIUS);
        ui.painter()
            .add(crate::ui::tokens::shadow_e2(dark).as_shape(rect, radius));
        ui.painter()
            .rect_filled(rect, radius, crate::ui::tokens::overlay_bg(dark));
        ui.painter().rect_stroke(
            rect,
            radius,
            Stroke::new(1.0, pal.border),
            egui::StrokeKind::Inside,
        );
        ui.painter().galley(
            egui::pos2(
                rect.center().x - galley.size().x * 0.5,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            pal.text,
        );
        if now >= until {
            self.toast = None;
        } else {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(220));
        }
    }

    fn tick(&mut self, ui: &mut egui::Ui) {
        let frame_start = std::time::Instant::now();
        if !self.pp_synced {
            self.pp_synced = true;
            let pp = ui.ctx().pixels_per_point().max(1.0);
            let sys = desktop::system_scale().max(1.0);
            log::info!(
                "DPI 一致性检查：egui_pp={pp:.2} system_scale={sys:.2} 工作区 {}x{}",
                self.overlay.w,
                self.overlay.h
            );
            // 首帧再枚举一次：此时窗口已创建，混合 DPI 下各屏缩放才稳定。
            // 启动期若已进入「按上次记录渲染」的临时状态，就不要用当前枚举覆盖它。
            if self.monitor_stability.is_none() {
                self.refresh_monitors();
            }
            self.log_monitors();
            if (pp - sys).abs() > 0.01 {
                log::warn!(
                    "系统 DPI 与窗口缩放不一致，改用 egui pixels_per_point，避免盒子偏移/尺寸失配"
                );
                self.scale = pp;
                self.overlay = desktop::work_area();
                self.reposition_overlay();
                self.region_retry = 8;
                // 启动期显示器尚未稳定时不夹取盒子：临时拓扑会把布局改坏。
                if self.monitor_stability.is_none() {
                    self.clamp_boxes_to_work_area();
                }
            } else {
                self.scale = pp;
            }
            // 首帧就校正非客户区上边框造成的 1px 下移：否则屏幕最顶行会露出
            // DWM 边框色（表现为"屏幕顶端一条白线"），内容也整体偏下 1px。
            desktop::align_overlay_client();
        }
        self.drain_events();
        // 倒计时到零提醒与计时推进不依赖叠加层绘制，隐藏桌面时也要按时触发。
        self.poll_countdown_finish();
        // 壁纸/盒子几何变化后重采文字深浅；几何不变时是空操作。
        self.refresh_box_tones();
        let now = ui.input(|i| i.time);
        // 启动门控：等桌面就绪、显示器拓扑稳定后再接管/校正布局。
        self.poll_startup_gate(now);
        // 图标尺寸变更防抖：滑杆停稳 30ms 后才切换纹理请求尺寸，期间旧纹理拉伸占位。
        // 滑杆仍被按住时尺寸会继续步进，暂不解码；松开后才解码最终尺寸，避免拖动途中
        // 每个档位都全量重解码（设置页在独立 viewport，因此用设置窗口写入的按住状态）。
        if !self.icon_slider_held && self.icon_resize_at.is_some_and(|deadline| now >= deadline) {
            self.icon_resize_at = None;
            if self.tex_icon_size != self.cfg.desktop.icon_size {
                self.tex_icon_size = self.cfg.desktop.icon_size;
                self.icon_prune_at = Some(now + ICON_PRUNE_DELAY);
                self.ctx
                    .request_repaint_after(std::time::Duration::from_secs_f64(
                        ICON_PRUNE_DELAY + 0.05,
                    ));
                log::debug!(
                    "图标纹理尺寸切换：配置 {}px → 各屏物理尺寸 {:?}",
                    self.tex_icon_size,
                    self.tex_icon_sizes()
                );
            }
        }
        // 新尺寸纹理已有 1s 余量，清理旧尺寸，限制显存增长。
        if self.icon_prune_at.is_some_and(|deadline| now >= deadline) {
            self.icon_prune_at = None;
            let sizes = self.tex_icon_sizes();
            self.textures.retain_icon_sizes(&sizes);
            log::debug!("已清理旧图标纹理，仅保留尺寸 {:?}", sizes);
        }
        if self.zorder_pending {
            // 动作驱动的一次校正（首帧、显隐整理层、显示器变化等），不是轮询。
            self.zorder_pending = false;
            if self.overlay_visible {
                desktop::ensure_overlay_layer();
            }
        }
        if self.overlay_visible {
            // A1-event：顶层透明叠加层 + 窗口区域只保留盒子/控件矩形，其余区域透传。
            // 层级由 shell 事件（前台切换/显示桌面/最小化/显示器变化）驱动校正一次。
            self.region_dirty = false;
            self.apply_overlay_regions();
            // 每 3 秒对账一次：图标被拖动、盒子移动/展开后都可能落进盒子区域。
            let now = self.ctx.input(|i| i.time);
            if now >= self.native_arrange_at {
                self.native_arrange_at = now + 3.0;
                self.arrange_native_icons_avoiding_boxes();
            }
        } else {
            self.zorder_pending = false;
            self.region_retry = 0;
        }
        if !self.first_frame_logged {
            self.first_frame_logged = true;
            crate::startup::step("首帧已呈现");
            log::info!(
                "启动→首帧 {} ms（进程启动至今 {} ms）",
                self.started_at.elapsed().as_millis(),
                crate::startup::since_start_ms()
            );
        }
        if log::log_enabled!(log::Level::Debug) {
            self.frame_marks = match self.frame_marks {
                Some((start, n)) if now - start < 1.0 => Some((start, n + 1)),
                Some((_, n)) => {
                    let (avg, max) = self.frame_cost_stats();
                    let split = match self.frame_split {
                        Some((_, n, o, m, s)) if n > 0 => {
                            let n = f64::from(n);
                            format!(
                                "，分项 叠加层 {:.2}/模态 {:.2}/设置 {:.2} ms",
                                o / n,
                                m / n,
                                s / n
                            )
                        }
                        _ => String::new(),
                    };
                    let causes: Vec<String> = ui
                        .ctx()
                        .repaint_causes()
                        .into_iter()
                        .take(3)
                        .map(|c| c.to_string())
                        .collect();
                    log::debug!(
                        "叠加层重绘 {n} 帧/秒，CPU 帧耗时 平均 {avg:.2} ms / 最大 {max:.2} ms{split}，盒子 {}，桌面项 {}，重绘原因 {:?}，screen={:.0}x{:.0}@{:.2} overlay={}x{}",
                        self.cfg.boxes.len(),
                        self.desktop_items.len(),
                        causes,
                        ui.max_rect().width(),
                        ui.max_rect().height(),
                        ui.ctx().pixels_per_point(),
                        self.overlay.w,
                        self.overlay.h
                    );
                    self.frame_cost = None;
                    self.frame_split = None;
                    Some((now, 0))
                }
                None => Some((now, 0)),
            };
        }
        self.handle_external_drops();
        if self.pending_boxes_refresh {
            self.pending_boxes_refresh = false;
            self.refresh_all_boxes();
        }
        self.note_item_press();
        self.handle_drag();
        self.maybe_finish_pending_press();
        if ui.input(|i| i.viewport().close_requested()) {
            self.shutdown();
            return;
        }
        let t_overlay = std::time::Instant::now();
        self.draw_overlay(ui);
        // 空格请求在点击处理完之后判定：这样"点选后立刻按空格"不会读到上一帧的选中状态。
        if self.pending_toggle_preview {
            self.pending_toggle_preview = false;
            self.toggle_preview();
        }
        if self.pending_open_selected {
            self.pending_open_selected = false;
            self.open_selected_item(ui);
        }
        let t_modals = std::time::Instant::now();
        self.show_modals();
        let t_settings = std::time::Instant::now();
        self.show_settings();
        self.show_launcher();
        if let Some(outcome) = self.shot.show(&self.ctx) {
            match outcome {
                crate::screenshot::ShotOutcome::Copied => {
                    self.toast_msg(crate::i18n::tr("截图已复制到剪贴板"))
                }
                crate::screenshot::ShotOutcome::Saved(path) => {
                    self.toast_msg(crate::i18n::trf("截图已保存：{}", &[&path.display()]))
                }
                crate::screenshot::ShotOutcome::OcrStarted => {
                    self.toast_msg(crate::i18n::tr("正在识别文字…"))
                }
                crate::screenshot::ShotOutcome::Pinned => self.toast_msg(crate::i18n::tr(
                    "已贴图：拖动移动 · 滚轮缩放 · 双击或 Esc 关闭",
                )),
                crate::screenshot::ShotOutcome::Error(e) => {
                    self.toast_msg(crate::i18n::trf("截图失败：{}", &[&e]))
                }
            }
        }
        self.show_pet();
        self.draw_explorer_preview();
        self.draw_status(ui);
        self.sync_nav_hook();
        let overlay_ms = (t_modals - t_overlay).as_secs_f64() * 1000.0;
        let modal_ms = (t_settings - t_modals).as_secs_f64() * 1000.0;
        let settings_ms = t_settings.elapsed().as_secs_f64() * 1000.0;
        self.frame_split = match self.frame_split {
            Some((start, n, o, m, s)) if now - start < 1.0 => {
                Some((start, n + 1, o + overlay_ms, m + modal_ms, s + settings_ms))
            }
            _ => Some((now, 1, overlay_ms, modal_ms, settings_ms)),
        };
        let cost = frame_start.elapsed().as_secs_f64() * 1000.0;
        self.frame_cost = match self.frame_cost {
            Some((start, n, total, max)) if now - start < 1.0 => {
                Some((start, n + 1, total + cost, max.max(cost)))
            }
            Some((_, _n, total, max)) => Some((now, 1, total + cost, max.max(cost))),
            None => Some((now, 1, cost, cost)),
        };
    }

    fn frame_cost_stats(&self) -> (f64, f64) {
        match self.frame_cost {
            Some((_, n, total, max)) if n > 0 => (total / f64::from(n), max),
            _ => (0.0, 0.0),
        }
    }

    fn shutdown(&mut self) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        // 退出耗时基线：逐阶段计时，便于对比优化前后。
        let t_shutdown = std::time::Instant::now();
        let mut refresh_ms = 0u128;
        let mut rollback_ms = 0u128;
        let mut finish_ms = 0u128;
        // 先停桌面监听与成员探测：还原过程中成员路径会短暂失效，探测线程若同时
        // 扫到会把它们当成失效引用从配置里删掉（曾造成退出后成员静默丢失）。
        self.desktop_watcher.stop();
        self.probe.stop();
        crate::platform::key_hook::uninstall();
        // 退出自动还原：搬回盒子成员、跟回新增条目、恢复启动时的图标顺序。
        if let Some(mut s) = self.session.take() {
            if self.cfg.general.auto_rollback {
                let desktop_dir = util::user_desktop_dir();
                let t = std::time::Instant::now();
                crate::session::refresh_new(&mut s, &self.cfg, &desktop_dir);
                refresh_ms = t.elapsed().as_millis();
                // 先起后台进程：进程启动/COM 初始化与下面的搬回并行，文件一出现
                // 就能按路径直接落位，不必等 Explorer 枚举完。
                let spawned = crate::session::spawn_background_restore(&s);
                let t = std::time::Instant::now();
                let mut rep =
                    crate::session::rollback_deferred(&mut self.cfg, &desktop_dir, &mut s);
                rollback_ms = t.elapsed().as_millis();
                // 搬回文件并发出合并刷新通知后再置标记：后台进程看到标记会补一次
                // 定位，确保坐标不被 Explorer 枚举覆盖。启动失败则同步恢复兜底。
                if spawned {
                    crate::session::mark_restore_ready();
                } else {
                    let (ok, fail) = crate::session::restore_positions_now(&s);
                    rep.order_restored = ok;
                    rep.order_failed = fail;
                }
                if !rep.is_clean() {
                    log::warn!(
                        "[session] 退出还原失败 {} 项，已写日志并在下次启动提示",
                        rep.failed + rep.new_failed
                    );
                }
                let t = std::time::Instant::now();
                crate::session::finish(&s, &rep);
                finish_ms = t.elapsed().as_millis();
            } else {
                crate::session::discard(&mut s);
            }
        }
        // 记录本次运行最终显示器配置，下次启动先按它校验/渲染。
        self.cfg.desktop.last_monitors = display::signature(&self.monitors);
        let t_flush = std::time::Instant::now();
        self.saver.flush_now(&self.cfg);
        let flush_ms = t_flush.elapsed().as_millis();
        let t_cleanup = std::time::Instant::now();
        // 开始菜单监听线程：置停止事件并 join，进程退出不残留线程。
        if let Some(mut watch) = self.launcher_watch.take() {
            watch.shutdown();
        }
        // 壁纸轮询线程同理：等满一个周期太久，退出时主动唤醒并 join。
        if let Some(mut watch) = self.wallpaper_watch.take() {
            watch.shutdown();
        }
        desktop::set_takeover_enabled(false);
        self.layer.restore();
        if self.cfg.desktop.hide_system_icons {
            desktop::show_icon_layer();
        }
        desktop::write_session_flag(false);
        desktop::refresh_desktop();
        let _ = self.store.send(StoreCmd::Shutdown);
        message_window::request_quit();
        log::info!(
            "[退出] 阶段耗时：刷新新增 {refresh_ms} ms，回滚还原 {rollback_ms} ms，归档 {finish_ms} ms，配置落盘 {flush_ms} ms，清理 {} ms，总计 {} ms",
            t_cleanup.elapsed().as_millis(),
            t_shutdown.elapsed().as_millis()
        );
        log::info!("DeskNeat 已退出");
    }
}

impl eframe::App for DeskApp {
    /// 全透明清底（同 sylva 的 `draw_scene`）：壁纸原样透出，不产生任何底色/遮罩。
    /// eframe 默认清屏色是 `rgba(12,12,12,180)`，在透明窗口上会形成 70% 深灰遮罩。
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // 点击整理层（空白、图标、盒子任一位置）都把键盘焦点交给叠加层。
        // `SetFocus` 会按系统文档激活窗口并把它抬到普通层最顶；claim 内部会立即
        // 放回“桌面之上、应用之下”，这里再排一次事件校正兜底（激活可能在本帧
        // 稍后才反映到 `GetForegroundWindow`）。
        if !self.settings_open && ui.ctx().input(|i| i.pointer.any_pressed()) {
            desktop::claim_keyboard_from_click();
            self.zorder_pending = true;
        }
        // 前台/焦点被用户移到其它窗口时，立刻归还键盘（同样不改变 z 序）。
        desktop::refresh_keyboard_claim();
        // 外部窗口全部关闭 / Alt+Tab 回到桌面：清理残留按键状态并自动重接管，
        // 不要求用户再点一次鼠标。
        self.watch_foreground();
        self.ensure_keyboard_claim(ui.ctx());
        self.poll_degenerate_keys();
        self.handle_overlay_space();
        self.handle_overlay_enter();
        self.handle_overlay_arrows();
        self.tick(ui);
    }
}

impl Drop for DeskApp {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 双击打开的失败信息：由 [`spawn_open`] 的后台线程写入，`apply_actions` 下一帧统一提示。
static OPEN_FAILURES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// 在后台线程执行 Shell 打开。
///
/// 文件/快捷方式/程序首次启动关联程序时，`ShellExecuteW` 会与目标进程协商（DDE），
/// 可能阻塞数百毫秒甚至更久；文件夹通常立即返回。若在 UI 线程同步打开，这一帧会被
/// 整段拖长，双击回弹的首帧就被跳过了——这正是「只有文件夹有回弹」的原因。
/// 放到后台线程后，打开耗时不再影响动画帧。
fn spawn_open(path: PathBuf) {
    std::thread::spawn(move || {
        // Shell 扩展可能要求线程已初始化 COM；RPC_E_CHANGED_MODE 不影响后续调用。
        let _com = crate::platform::shortcut::ComGuard::new();
        if let Err(e) = shell::open_path(&path) {
            let mut guard = OPEN_FAILURES.lock().unwrap_or_else(|p| p.into_inner());
            guard.push(e.to_string());
        }
    });
}

/// 把矩形对齐到物理像素栅格：图标纹理按物理像素生成，若绘制位置落在半像素上，
/// GPU 双线性采样会把边缘"抹"开，看起来发糊。这里提前取整，保证 1 纹理像素 = 1 屏幕像素。
fn pixel_aligned(rect: Rect, pp: f32) -> Rect {
    let pp = pp.max(1.0);
    Rect::from_min_max(
        egui::pos2(
            (rect.min.x * pp).round() / pp,
            (rect.min.y * pp).round() / pp,
        ),
        egui::pos2(
            (rect.max.x * pp).round() / pp,
            (rect.max.y * pp).round() / pp,
        ),
    )
}

/// 是否是 DeskNeat 自己创建的盒子数据目录（带 `.deskneat-box` 标记）。
///
/// 这类目录只承载盒子成员，不应出现在桌面图标网格中。
fn is_box_carrier(path: &Path) -> bool {
    path.is_dir() && path.join(".deskneat-box").exists()
}

/// 桌面格子的逻辑矩形（[`model::DesktopCell`] 几何字段的唯一换算入口）。
fn desktop_cell_rect(c: &model::DesktopCell) -> Rect {
    Rect::from_min_size(egui::pos2(c.x, c.y), egui::vec2(c.w, c.h))
}

/// 指针落在哪个桌面格子：命中格子矩形返回该下标；落在格子间隙时取最近的格子中心，
/// 但超过半个格子则视为无效落点，避免拖到空白处误排。
fn cell_index_at(cells: &[model::DesktopCell], pos: Pos2) -> Option<usize> {
    if cells.is_empty() {
        return None;
    }
    let mut best: Option<(usize, f32)> = None;
    for (i, c) in cells.iter().enumerate() {
        let rect = desktop_cell_rect(c);
        if rect.contains(pos) {
            return Some(i);
        }
        let d = rect.center().distance_sq(pos);
        match best {
            Some((_, best_d)) if d >= best_d => {}
            _ => best = Some((i, d)),
        }
    }
    let (idx, best_d) = best?;
    let c = &cells[idx];
    let limit = (c.w.max(c.h) * 0.5).powi(2);
    (best_d <= limit).then_some(idx)
}

/// 指针严格落在哪个桌面格子矩形内；落在格子外（含右侧空白）返回 None。
///
/// 拖放落格用这个函数：不猜最近格，避免「拖到空白处却落到旁边」的错误占用。
fn cell_index_exact_at(cells: &[model::DesktopCell], pos: Pos2) -> Option<usize> {
    cells
        .iter()
        .position(|c| desktop_cell_rect(c).contains(pos))
}

/// `child` 是否位于 `ancestor` 目录之下（含任意层级）。
///
/// 用于阻止把文件夹拖进它自己或它的子目录（否则会形成无意义的自我移动）。
fn path_is_inside(child: &Path, ancestor: &Path) -> bool {
    let a = model::path_key(ancestor);
    let a = a.trim_end_matches(['\\', '/']);
    let c = model::path_key(child);
    c.len() > a.len()
        && c.starts_with(a)
        && c.as_bytes()
            .get(a.len())
            .is_some_and(|b| *b == b'\\' || *b == b'/')
}

/// 拖动的条目能否真正移动进 `target` 目录。
///
/// 排除系统项、条目自身、已在该目录内的条目，以及把文件夹拖进它自己的子目录。
fn can_move_into_folder(target: &Path, path: &Path) -> bool {
    !ItemMeta::is_system_path(target)
        && !ItemMeta::is_system_path(path)
        && model::path_key(path) != model::path_key(target)
        && !path_is_inside(target, path)
        && path
            .parent()
            .is_none_or(|p| model::path_key(p) != model::path_key(target))
}

/// 在空闲桌面格中挑离 `pos` 最近的一个：优先 `monitor` 指定的屏，再退回全屏范围。
///
/// `used[i] == true` 表示第 i 格已被占用。用于「从盒子里拖出」——落点不必精确命中
/// 某个格子，而是吸附到离落点最近的空格（与提示高亮的格子严格一致）。
fn nearest_free_cell_index(
    cells: &[model::DesktopCell],
    used: &[bool],
    pos: Pos2,
    monitor: Option<usize>,
) -> Option<usize> {
    fn pick(
        cells: &[model::DesktopCell],
        used: &[bool],
        pos: Pos2,
        monitor: Option<usize>,
        restrict_monitor: bool,
    ) -> Option<usize> {
        let mut best: Option<(usize, f32)> = None;
        for (i, c) in cells.iter().enumerate() {
            if used.get(i).copied().unwrap_or(true) {
                continue;
            }
            if restrict_monitor && Some(c.monitor) != monitor {
                continue;
            }
            let d = desktop_cell_rect(c).center().distance_sq(pos);
            if best.is_none_or(|(_, bd)| d < bd) {
                best = Some((i, d));
            }
        }
        best.map(|(i, _)| i)
    }
    pick(cells, used, pos, monitor, true).or_else(|| pick(cells, used, pos, monitor, false))
}

/// 两组棋盘槽位是否等价（忽略顺序）：避免每次 rebuild 都因 items 排序变化而写盘。
fn slots_equivalent(a: &[DesktopSlot], b: &[DesktopSlot]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    fn signature(slots: &[DesktopSlot]) -> Vec<(&str, usize, usize, usize)> {
        let mut v: Vec<(&str, usize, usize, usize)> = slots
            .iter()
            .map(|s| (s.key.as_str(), s.monitor, s.col, s.row))
            .collect();
        v.sort_unstable();
        v
    }
    signature(a) == signature(b)
}

/// 图标在格子内的统一位置：顶部与格子顶部对齐，水平居中，按 pp 对齐物理像素。
///
/// 桌面与盒子 Icon/Thumb 视图共用，避免两条绘制路径各自加顶部偏移导致上下错位。
fn item_icon_rect(cell: Rect, icon: f32, pp: f32) -> Rect {
    pixel_aligned(
        Rect::from_min_size(
            egui::pos2(cell.center().x - icon * 0.5, cell.top()),
            Vec2::splat(icon),
        ),
        pp,
    )
}

/// 名称起点：图标底部 + label_gap * k。桌面与盒子共用。
fn item_label_top(icon_rect: Rect, label_gap: f32, k: f32) -> f32 {
    icon_rect.bottom() + label_gap * k
}

/// 桌面图标动效参数（受「桌面动画」总开关控制）。
const ICON_SELECT_SCALE_SECS: f32 = 0.18;
/// 选中时图标中心的最大放大量（12%）。
const ICON_SELECT_SCALE_MAX: f32 = 0.12;
/// 桌面选中/悬停框的单侧内边距（逻辑像素，按屏 DPI 缩放）。
/// 图标选中放大时占用这段空间，所以它必须大于图标每侧的外扩量。
const DESK_ITEM_FRAME_PAD: f32 = 12.0;
/// 双击弹簧总时长与「压下」阶段占比/深度。
const ICON_POP_SECS: f32 = 0.34;
const ICON_POP_PRESS_SECS: f32 = 0.09;
const ICON_POP_PRESS_DEPTH: f32 = 0.14;

/// 选中放大过渡：选中时从 1.0 平滑放大，取消选中时平滑回落。
///
/// 只在过渡进行期间请求重绘（`animate_bool_with_time` 内部处理），空闲不额外重绘。
fn icon_selected_scale(ui: &egui::Ui, key: &str, selected: bool, animations: bool) -> f32 {
    if !animations {
        return 1.0;
    }
    let t = ui.ctx().animate_bool_with_time(
        Id::unique(("desk-icon-sel", key)),
        selected,
        ICON_SELECT_SCALE_SECS,
    );
    1.0 + ICON_SELECT_SCALE_MAX * t
}

/// 双击弹簧回弹：先压下再带阻尼弹起；双击帧由 [`trigger_icon_pop`] 记录起始时刻。
fn icon_pop_scale(ui: &egui::Ui, key: &str, animations: bool) -> f32 {
    if !animations {
        return 1.0;
    }
    let id = Id::unique(("desk-icon-pop", key));
    let Some(start) = ui.ctx().data(|d| d.get_temp::<f64>(id)) else {
        return 1.0;
    };
    let now = ui.input(|i| i.time);
    // 触发帧只记「待播放」标记（-1）；真正计时从第一帧画到它的帧开始，
    // 这样即使双击打开导致某一帧被拖长，回弹也不会被整段吞掉。
    let start = if start < 0.0 {
        ui.ctx().data_mut(|d| d.insert_temp(id, now));
        now
    } else {
        start
    };
    let t = ((now - start) as f32 / ICON_POP_SECS).clamp(0.0, 1.0);
    if t >= 1.0 {
        return 1.0;
    }
    ui.ctx().request_repaint();
    if t < ICON_POP_PRESS_SECS {
        // 压下：1.0 → 1.0 - depth（smoothstep，避免起手生硬）。
        let p = t / ICON_POP_PRESS_SECS;
        1.0 - ICON_POP_PRESS_DEPTH * (p * p * (3.0 - 2.0 * p))
    } else {
        // 回弹：从压下的深度带两次衰减过冲回到 1.0。
        let p = (t - ICON_POP_PRESS_SECS) / (1.0 - ICON_POP_PRESS_SECS);
        1.0 - ICON_POP_PRESS_DEPTH * (1.0 - p) * (2.5 * std::f32::consts::PI * p).cos()
    }
}

/// 双击打开时触发一次弹簧回弹（动画从下一帧开始，避免先按后放的顺序错位）。
fn trigger_icon_pop(ui: &egui::Ui, key: &str) {
    ui.ctx().data_mut(|d| {
        d.insert_temp(Id::unique(("desk-icon-pop", key)), -1.0f64);
    });
    ui.ctx().request_repaint();
}

/// 动效缩放后的图标绘制矩形。
///
/// 始终以图标中心为锚点等比缩放（选中放大与双击压下共用）：放大时图标上下左右
/// 对称外扩，不做裁剪；选中/悬停框按「未放大图标 + padding」预留空间，不随之伸缩。
fn icon_anim_draw_rect(icon_rect: Rect, scale: f32) -> Rect {
    if (scale - 1.0).abs() <= f32::EPSILON {
        return icon_rect;
    }
    Rect::from_center_size(icon_rect.center(), icon_rect.size() * scale)
}

/// 名称可用的最大宽度。桌面与盒子共用。
fn item_label_max_w(cell_w: f32, k: f32) -> f32 {
    (cell_w - 4.0 * k).max(1.0)
}

/// 桌面与盒子共用的选中/悬停框（静态几何，不随图标动效伸缩）。
///
/// 单侧 padding 固定为 [`DESK_ITEM_FRAME_PAD`]（按屏 DPI 缩放），比图标选中放大的
/// 每侧增量（[`ICON_SELECT_SCALE_MAX`] 的一半）更宽，放大后的图标完整落在框内，框不必再外扩。
/// 宽度至少容纳图标，名称更宽时扩到名称实际宽度，但始终限制在格子内缩范围内，
/// 因此相邻两个同时选中的框之间不会重叠。名称的排版/命中仍用未缩放的矩形。
fn desk_item_frame_rect(
    cell: Rect,
    icon_rect: Rect,
    icon: f32,
    label: Option<&LabelLayout>,
    k: f32,
    pp: f32,
) -> Rect {
    let base_pad = (2.0 * k).round().max(1.0);
    let pad = DESK_ITEM_FRAME_PAD * k;
    let label_w = label.map_or(0.0, LabelLayout::content_width);
    let half_w = (icon * 0.5 + pad)
        .max(label_w * 0.5 + base_pad)
        .min((cell.width() * 0.5 - base_pad).max(1.0));
    let bottom = label.map_or(icon_rect.bottom(), LabelLayout::content_bottom);
    let rect = Rect::from_min_max(
        egui::pos2(cell.center().x - half_w, icon_rect.top() - pad),
        egui::pos2(cell.center().x + half_w, bottom + pad),
    );
    pixel_aligned(rect, pp).intersect(cell.expand2(egui::vec2(0.0, pad + 1.0)))
}

/// 图标缓存键：普通文件用 `d`/`f`；系统项用 `pc` / `rb0`(空桶) / `rb1`(满桶)，
/// 回收站状态变化时自然切换到另一套纹理，不需要手动失效旧缓存。
fn icon_key(item: &ItemMeta, size: u32) -> String {
    let kind = match item.system {
        Some(model::SystemItem::Computer) => "pc",
        Some(model::SystemItem::RecycleBin { full: false }) => "rb0",
        Some(model::SystemItem::RecycleBin { full: true }) => "rb1",
        None => {
            if item.is_dir {
                "d"
            } else {
                "f"
            }
        }
    };
    format!("icon:{kind}:{size}:{}", item.path.display())
}

/// 列表视图右侧的「大小 · 修改时间」说明文字。
fn list_meta(item: &ItemMeta) -> String {
    let size = if item.system.is_some() {
        String::new()
    } else if item.is_dir {
        "文件夹".to_string()
    } else {
        util::format_size(item.size)
    };
    let time = if item.modified == 0 {
        String::new()
    } else {
        util::format_time(item.modified)
    };
    match (size.is_empty(), time.is_empty()) {
        (false, false) => format!("{size}  ·  {time}"),
        (false, true) => size,
        (true, false) => time,
        (true, true) => String::new(),
    }
}

/// 快速预览面板的正文渲染参数（桌面叠加层与资源管理器独立窗口共用同一套画法）。
struct PreviewRender<'a> {
    name: &'a str,
    data: Option<&'a PreviewData>,
    path: &'a Path,
    modified: u64,
    /// 面板所在的 DPI 系数（1.0 = 逻辑点即物理像素的一半等，按屏换算）。
    k: f32,
    /// 缩略图请求使用的缩放（桌面为屏 DPI，独立窗口为视口 DPI）。
    thumb_scale: f32,
    /// 正文最大高度（超出后正文内部滚动）。
    body_max: f32,
    /// 内容宽度（不含面板左右内边距）。
    width: f32,
    /// 面板高度是否固定（独立窗口为 true：底部操作栏固定在面板底边）。
    ///
    /// 桌面叠加层是内容自适应高度，不能把「上一帧的可用高度」当成剩余空间，
    /// 否则面板每帧会长高一点（操作栏实际高度与预留值不等时形成正反馈）。
    fill_height: bool,
    pal: &'a theme::Palette,
    dark: bool,
    textures: &'a mut TextureCache,
    icon_tx: &'a IconSender,
    archive_tree: &'a mut ArchiveTreeState,
    /// SVG 是否显示源码（false = 缩略图）。
    svg_source: &'a mut bool,
}

/// 桌面叠加层与资源管理器独立窗口共用的预览尺寸规格（逻辑点）。
///
/// 由预览数据一次算出宽度、高度、正文上限和固定 chrome/按钮区，
/// 两边只消费这一份结果，避免各自维护 560×640 之类的常量。
#[derive(Clone, Copy, Debug)]
struct PreviewSpec {
    width: f32,
    height: f32,
    body_max: f32,
    chrome: f32,
    button_h: f32,
}

const PREVIEW_W: f32 = 560.0;
const PREVIEW_MIN_W: f32 = 320.0;
const PREVIEW_MIN_H: f32 = 180.0;
const PREVIEW_MAX_H: f32 = 640.0;
/// 标题、meta、分隔线与面板内边距合计；正文高度之外固定保留。
const PREVIEW_CHROME: f32 = 150.0;
/// 底部操作栏固定高度（6pt 间隔 + 1px 分隔线 + 6pt 间隔 + 32pt 按钮行）。
const PREVIEW_BUTTON_H: f32 = 45.0;
const PREVIEW_FOOTER_GAP: f32 = 6.0;
const PREVIEW_FOOTER_LINE: f32 = 1.0;
const PREVIEW_BUTTON_ROW_H: f32 = 32.0;

/// 逐帧尺寸探针：仅在 `DESKNEAT_PREVIEW_PROBE=1` 时输出，用于真机定位尺寸反馈。
fn preview_probe() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DESKNEAT_PREVIEW_PROBE").is_some())
}

/// 按段落量算文本高度：与正文渲染使用同一等宽字体和 12.5 号字。
fn preview_text_height(ctx: &egui::Context, text: &str, width: f32, k: f32) -> f32 {
    let font = FontId::monospace(12.5 * k);
    let row = 12.5 * k * 1.4;
    let mut h = 0.0;
    for para in text.split('\n') {
        let galley = ctx.fonts_mut(|f| {
            f.layout(
                para.to_owned(),
                font.clone(),
                Color32::WHITE,
                width.max(40.0),
            )
        });
        h += galley.size().y.max(row) + 2.0 * k;
    }
    h
}

/// 统一尺寸规格：短内容收紧、长内容到上限后正文滚动、图片按宽高比。
fn preview_spec(
    ctx: &egui::Context,
    data: Option<&preview::PreviewData>,
    k: f32,
    work_w: f32,
    work_h: f32,
) -> PreviewSpec {
    let max_h = (PREVIEW_MAX_H * k).min(work_h * 0.8).max(PREVIEW_MIN_H * k);
    let min_h = (PREVIEW_MIN_H * k).min(max_h);
    let chrome = PREVIEW_CHROME * k;
    let button_h = PREVIEW_BUTTON_H * k;
    let width = (PREVIEW_W * k)
        .min(work_w - 16.0 * k)
        .max(PREVIEW_MIN_W * k);
    let mut width = width;
    let mut body = 38.0 * k;
    if let Some(d) = data {
        match d.kind {
            preview::PreviewKind::Image | preview::PreviewKind::Pdf | preview::PreviewKind::Svg
                if d.text.is_none() =>
            {
                if let Some((pw, ph)) = d.image_size {
                    let ratio = ph as f32 / pw.max(1) as f32;
                    let avail_h = (max_h - chrome - button_h).max(60.0 * k);
                    let img_w = (avail_h / ratio.max(0.01)).min(width - 44.0 * k);
                    width = (img_w + 44.0 * k).clamp(PREVIEW_MIN_W * k, width);
                    body = (width - 44.0 * k) * ratio + 12.0 * k;
                } else {
                    body = 300.0 * k;
                }
            }
            preview::PreviewKind::Archive => {
                let rows = d
                    .archive
                    .as_ref()
                    .map(|a| a.nodes.len().min(24))
                    .unwrap_or(4);
                body = 42.0 * k + rows as f32 * 22.0 * k;
            }
            preview::PreviewKind::Markdown => {
                if let Some(t) = d.text.as_deref() {
                    body = preview_text_height(ctx, t, width - 32.0, k) * 1.05;
                }
            }
            _ => {
                if let Some(t) = d.text.as_deref() {
                    body = preview_text_height(ctx, t, width - 32.0, k);
                } else if d.note.is_some() {
                    body = 54.0 * k;
                }
            }
        }
    }
    let body_max = (max_h - chrome - button_h).max(60.0 * k);
    let height = (chrome + body.min(body_max) + button_h).clamp(min_h, max_h);
    PreviewSpec {
        width,
        height,
        body_max,
        chrome,
        button_h,
    }
}

#[derive(Default)]
struct PreviewOutcome {
    close: bool,
    copy: bool,
    /// 点击了「打开文件所在位置」（仅快捷方式展示）：定位到链接目标。
    open_location: bool,
    /// 面板内容总高度（逻辑点，不含 `popup_frame` 内边距）。
    content_h: f32,
    /// 正文区（标题/meta 之后、底部操作条之前）实际占用的高度。
    body_h: f32,
    /// 底部操作栏实际高度（分隔线 + 按钮行，不含固定面板里的补白）。
    footer_h: f32,
    /// 正文内容的自然高度（不含 `body_max` 裁剪）；无法测量时为 `None`。
    body_natural: Option<f32>,
    /// 图片/PDF 缩略图的原始尺寸（按逻辑点）：存在时窗口按此宽高比贴合。
    image_natural: Option<Vec2>,
}

/// 绘制预览面板内容（标题栏 / 元信息 / 正文 / 底部操作条）。
///
/// 调用方负责外层 `popup_frame` 与面板定位：桌面用叠加层内的 `Area`，
/// 资源管理器用独立顶层视口，保证两边内容与交互完全一致。
fn draw_preview_content(ui: &mut egui::Ui, r: PreviewRender<'_>) -> PreviewOutcome {
    let PreviewRender {
        name,
        data,
        path,
        modified,
        k,
        thumb_scale: s,
        body_max,
        width,
        fill_height,
        pal,
        dark,
        textures,
        icon_tx,
        archive_tree,
        svg_source,
    } = r;
    let mut out = PreviewOutcome {
        close: false,
        copy: false,
        ..Default::default()
    };
    // 内容顶端：用于量出面板内容的自然高度（资源管理器窗口据此自适应尺寸）。
    let content_top = ui.cursor().min.y;
    ui.set_width(width);
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(name)
                .strong()
                .size(15.5 * k)
                .color(pal.text),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::ghost_button(ui, crate::i18n::tr("关闭"), pal).clicked() {
                out.close = true;
            }
            // SVG：在「源码」和「图像」之间切换，按钮文案表示点击后切换到的视图。
            if data.is_some_and(|d| d.kind == preview::PreviewKind::Svg) {
                let label = if *svg_source {
                    crate::i18n::tr("显示图像")
                } else {
                    crate::i18n::tr("显示源码")
                };
                if theme::ghost_button(ui, label, pal).clicked() {
                    *svg_source = !*svg_source;
                }
            }
        });
    });
    ui.add_space(6.0);
    ui.separator();
    ui.add_space(4.0);
    match data {
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    egui::RichText::new(crate::i18n::tr("正在读取…"))
                        .size(12.0 * k)
                        .color(pal.text_dim),
                );
            });
        }
        Some(d) => {
            let meta = if d.kind == preview::PreviewKind::Archive {
                d.archive.as_ref().map(|a| a.summary()).unwrap_or_else(|| {
                    format!(
                        "{} · {}",
                        d.kind.label(),
                        crate::util::format_size(d.total_bytes)
                    )
                })
            } else {
                // 只保留有信息量的字段：图片/PDF 的 “-” 占位与
                // 文件夹的空编码都属于和类型标签重复的噪音。
                let mut parts = vec![
                    d.kind.label().to_string(),
                    crate::util::format_size(d.total_bytes),
                ];
                if !d.encoding.is_empty() && d.encoding != "-" {
                    parts.push(d.encoding.clone());
                }
                if d.truncated {
                    parts.push(crate::i18n::tr("已截断").into());
                }
                parts.join(" · ")
            };
            ui.label(egui::RichText::new(meta).size(11.0 * k).color(pal.text_dim));
            // 正文区起点：正文高度与总高度分开测量，两者之差就是固定 chrome 高度。
            let body_top = ui.cursor().min.y;
            // 固定高度面板：用「当前真实剩余空间 - 操作栏」作为正文上限，
            // 这样无论标题/meta 实际占多少，底部按钮都不会被推出窗口。
            // 自适应面板不能读 available_height（那是上一帧的 Area 高度）。
            let body_cap = if fill_height {
                (ui.available_height() - PREVIEW_BUTTON_H * k).max(60.0 * k)
            } else {
                body_max
            };
            // 正文放进一个「上限为 body_cap」的独立布局区域：
            // egui 的 ScrollArea 视口高度会取 `min(max_height, available_height)`，
            // 而叠加层 Area 的 available_height 是上一帧面板高度——不隔离的话，
            // 长文本每帧都会把面板再撑高一点（正反馈）。这里显式给出 body_cap，
            // 内容短时由 ScrollArea 自行收缩，不会留下空白。
            let body_rect = egui::Rect::from_min_size(
                ui.cursor().min,
                egui::vec2(ui.available_width(), body_cap),
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(body_rect), |ui| {
                ui.set_width(body_rect.width());
                let body_text = if d.kind == preview::PreviewKind::Svg && !*svg_source {
                    None
                } else {
                    d.text.as_deref()
                };
                match (d.kind, body_text) {
                (preview::PreviewKind::Archive, _) => match &d.archive {
                    Some(listing) => {
                        out.body_natural = Some(crate::preview_archive::draw_tree(
                            ui,
                            listing,
                            archive_tree,
                            k,
                            pal,
                            body_cap,
                        ));
                    }
                    None => {
                        let msg = d
                            .note
                            .clone()
                            .unwrap_or_else(|| crate::i18n::tr("压缩包没有可列出的条目").into());
                        ui.add_space(10.0 * k);
                        ui.vertical_centered(|ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(msg).size(12.0 * k).color(pal.text_dim),
                                )
                                .wrap(),
                            );
                        });
                        ui.add_space(10.0 * k);
                    }
                },
                (preview::PreviewKind::Image, None)
                | (preview::PreviewKind::Pdf, None)
                | (preview::PreviewKind::Svg, None) => {
                    let px = (700.0 * s).round() as u32;
                    let key = format!("preview-thumb:{px}:{modified}:{}", path.display());
                    let thumb = textures.ensure_shell_thumb(icon_tx, key, path.to_path_buf(), px);
                    match thumb {
                        Some((tid, natural)) => {
                            // 只占图片实际需要的空间（等比缩放到可用宽/高内），
                            // 不再用固定的正文高度，短内容下方不会留下大块空白。
                            let pad = 6.0 * k;
                            let avail_w = (ui.available_width() - 2.0 * pad).max(1.0);
                            let avail_h = (body_cap - 2.0 * pad).max(1.0);
                            let fit_scale = (avail_w / natural.x).min(avail_h / natural.y);
                            let img_size = egui::vec2(natural.x, natural.y) * fit_scale;
                            let (rect, _) = ui.allocate_exact_size(
                                img_size + egui::vec2(2.0 * pad, 2.0 * pad),
                                Sense::hover(),
                            );
                            let fit = fit_image_rect(rect.shrink(pad), natural);
                            ui.painter().image(
                                tid,
                                fit,
                                Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                Color32::WHITE,
                            );
                            // 供调用方按图片宽高比自适应窗口尺寸。
                            out.image_natural = Some(natural);
                            out.body_natural = Some(img_size.y + 2.0 * pad);
                        }
                        None => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    egui::RichText::new(crate::i18n::tr("正在生成缩略图…"))
                                        .size(11.5 * k)
                                        .color(pal.text_dim),
                                );
                            });
                        }
                    }
                    // PDF 抽不出文字时退回首页缩略图，原因在这里补一行说明。
                    if let Some(note) = d.note.as_deref() {
                        ui.add_space(6.0 * k);
                        ui.label(egui::RichText::new(note).size(10.5 * k).color(pal.text_dim));
                    }
                }
                (preview::PreviewKind::Markdown, Some(text)) => {
                    out.body_natural =
                        Some(crate::preview_markdown::draw(ui, text, k, pal, body_cap));
                }
                (_, Some(text)) => {
                    let lines: Vec<&str> = text.split('\n').collect();
                    let row_h = (12.5 * k * 1.4).round().max(8.0);
                    let font = FontId::monospace(12.5 * k);
                    let scrolled = egui::ScrollArea::both()
                        // 宽度填满面板；高度按内容收缩，超长时在 body_cap 内滚动。
                        .auto_shrink([false, true])
                        .max_height(body_cap)
                        .show_rows(ui, row_h, lines.len(), |ui, range| {
                            for i in range {
                                let job = highlight_job(lines[i], d.lang, &font, pal.text, dark);
                                ui.add(egui::Label::new(job).wrap_mode(egui::TextWrapMode::Extend));
                            }
                        });
                    out.body_natural = Some(scrolled.content_size.y.max(row_h));
                }
                (_, None) => {
                    // 正文区没有内容时，只在确实有可读原因时占一行；
                    // 不再用「暂不支持预览」这类无信息量的占位文案。
                    if let Some(note) = &d.note {
                        ui.add_space(10.0 * k);
                        ui.vertical_centered(|ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(note.as_str())
                                        .size(12.0 * k)
                                        .color(pal.text_dim),
                                )
                                .wrap(),
                            );
                        });
                        ui.add_space(10.0 * k);
                    }
                }
            }
            // 正文已经显示过的原因（text == None）不再在底部重复。
            if d.text.is_some() {
                if let Some(note) = &d.note {
                    ui.label(egui::RichText::new(note).size(10.5 * k).color(pal.text_dim));
                }
            }
            });
            out.body_h = (ui.cursor().min.y - body_top).max(0.0);
        }
    }
    // 底部操作栏总高度固定为 `PREVIEW_BUTTON_H * k`（间隔 + 1px 线 + 间隔 + 32pt 按钮行）。
    // 固定高度面板先吃掉剩余空间，把操作栏压到面板底边；自适应面板直接跟在正文后。
    // 注意不能再用 `ui.available_height()` 反推间隔：Area 的 max_rect 是上一帧的
    // 面板矩形，操作栏实际高度与预留值只要差 1px，就会每帧长高 1px（正反馈）。
    let footer_h = PREVIEW_BUTTON_H * k;
    // 操作栏内部必须关掉隐式纵向 item_spacing：否则「6 + 1 + 6 + 32」会被
    // egui 再加两条 8pt 间距变成 61pt，而规格只预留 45pt，窗口固定高度时
    // 多出的 16pt 正好把底部按钮顶出窗口（资源管理器按钮被裁的直接原因）。
    ui.spacing_mut().item_spacing.y = 0.0;
    if fill_height {
        let spare = (ui.max_rect().bottom() - footer_h - ui.cursor().min.y).max(0.0);
        ui.add_space(spare);
    }
    let gap = PREVIEW_FOOTER_GAP * k;
    let line_h = PREVIEW_FOOTER_LINE * k;
    let footer_top = ui.cursor().min.y;
    ui.add_space(gap);
    let (line_rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), line_h), Sense::hover());
    ui.painter().hline(
        line_rect.x_range(),
        line_rect.center().y,
        Stroke::new(line_h.max(1.0), pal.border),
    );
    ui.add_space(gap);
    let row_h = (footer_h - gap * 2.0 - line_h).max(PREVIEW_BUTTON_ROW_H * k);
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), row_h),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            if theme::ghost_button(ui, crate::i18n::tr("复制全文 (Ctrl+C)"), pal).clicked() {
                out.copy = true;
            }
            // 「打开文件所在位置」只对快捷方式有意义（定位到链接目标）；
            // 其它类型不再展示该入口。
            if data.is_some_and(|d| d.kind == preview::PreviewKind::Shortcut)
                && theme::ghost_button(ui, crate::i18n::tr("打开文件所在位置"), pal).clicked()
            {
                out.open_location = true;
            }
            // 窄面板（自适应收缩到最小时）放不下右侧提示：优先保证操作按钮完整。
            if width >= 350.0 * k {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(crate::i18n::tr("空格 / Esc 关闭"))
                            .size(11.0 * k)
                            .color(pal.text_dim),
                    );
                });
            }
        },
    );
    out.footer_h = (ui.cursor().min.y - footer_top).max(0.0);
    out.content_h = (ui.cursor().min.y - content_top).max(0.0);
    out
}

/// 把图像按原始宽高比内接填充到给定方框（用于缩略图，避免拉伸变形）。
fn fit_image_rect(bounds: Rect, natural: Vec2) -> Rect {
    if natural.x <= 0.0 || natural.y <= 0.0 {
        return bounds;
    }
    let s = (bounds.width() / natural.x).min(bounds.height() / natural.y);
    Rect::from_center_size(bounds.center(), natural * s)
}

/// 把一行文本按轻量分词结果拼成 LayoutJob（不同 TokenKind 用不同颜色）。
fn highlight_job(
    line: &str,
    lang: preview::Lang,
    font: &FontId,
    base: Color32,
    dark: bool,
) -> egui::text::LayoutJob {
    use preview::TokenKind;
    let color = |kind: TokenKind| match (kind, dark) {
        (TokenKind::Keyword, true) => Color32::from_rgb(199, 146, 234),
        (TokenKind::Keyword, false) => Color32::from_rgb(124, 58, 237),
        (TokenKind::Str, true) => Color32::from_rgb(158, 211, 139),
        (TokenKind::Str, false) => Color32::from_rgb(46, 125, 50),
        (TokenKind::Comment, true) => Color32::from_rgb(127, 132, 142),
        (TokenKind::Comment, false) => Color32::from_rgb(138, 143, 152),
        (TokenKind::Number, true) => Color32::from_rgb(229, 192, 123),
        (TokenKind::Number, false) => Color32::from_rgb(178, 106, 0),
    };
    let fmt = |c: Color32| egui::TextFormat {
        font_id: font.clone(),
        color: c,
        ..Default::default()
    };
    let mut job = egui::text::LayoutJob::default();
    let mut cursor = 0usize;
    for (range, kind) in preview::highlight_line(line, lang) {
        if range.start > cursor && range.start <= line.len() {
            job.append(&line[cursor..range.start], 0.0, fmt(base));
        }
        job.append(&line[range.clone()], 0.0, fmt(color(kind)));
        cursor = range.end;
    }
    if cursor < line.len() {
        job.append(&line[cursor..], 0.0, fmt(base));
    }
    job
}

/// 换行缓存键：（显示名, 是否粗体）。
type LabelCacheKey = (String, bool);
/// 换行缓存值：（可用宽度, 字号, 换行结果）。
type LabelCacheEntry = (f32, f32, std::sync::Arc<Vec<String>>);

/// 图标名称换行缓存：用真实字形宽度测量后缓存结果，避免每帧重复排版。
///
/// 键为（显示名, 是否粗体），值为（可用宽度, 字号, 换行结果）；宽度或字号变化
/// （滑杆、DPI）时重算。桌面粗体与非粗体的折行宽度不同，必须分开缓存。
#[derive(Default)]
struct LabelCache {
    entries: std::collections::HashMap<LabelCacheKey, LabelCacheEntry>,
}

impl LabelCache {
    /// 丢弃某个旧名称的排版结果（重命名后避免命中旧字体宽度缓存）。
    fn forget(&mut self, name: &str) {
        self.entries.retain(|(n, _), _| n != name);
    }

    fn lines<F>(
        &mut self,
        name: &str,
        bold: bool,
        max_w: f32,
        font_size: f32,
        measure: F,
    ) -> std::sync::Arc<Vec<String>>
    where
        F: Fn(&str) -> f32,
    {
        let key = (name.to_owned(), bold);
        if let Some((w, f, lines)) = self.entries.get(&key) {
            if (*w - max_w).abs() < 0.5 && (*f - font_size).abs() < 0.01 {
                return std::sync::Arc::clone(lines);
            }
        }
        if self.entries.len() >= 2048 {
            self.entries.clear();
        }
        let lines = std::sync::Arc::new(model::label_lines_measured(name, max_w, measure));
        self.entries
            .insert(key, (max_w, font_size, std::sync::Arc::clone(&lines)));
        lines
    }
}

/// 用 egui 当前字体实际排版测量一段文字的绘制宽度。
/// 盒子顶部的类型标签栏（文件盒 / 剪贴板盒 / 待办盒共用同一套尺寸与间距）。
///
/// 单行优先：放不下时把尾部标签收进「…」，点开后再按宽度折行展开。
/// 返回 `(被点中的标签下标, 标签区总高度)`；点「…」只切换 `expanded`，
/// 点中任意标签会把 `expanded` 收起（本帧仍按展开布局画完，下一帧生效）。
fn draw_type_tabs(
    ui: &egui::Ui,
    area: Rect,
    pal: &theme::Palette,
    k: f32,
    // 标签 id 前缀与盒子下标；同一盒子内多个标签用前缀区分。
    tag: (&'static str, usize),
    chips: &[(String, bool)],
    expanded: &mut bool,
) -> (Option<usize>, f32) {
    let (id_prefix, idx) = tag;
    let font = FontId::proportional(11.5 * k);
    let chip_h = 24.0 * k;
    let gap = 6.0 * k;
    // 标签顶部与标题栏之间留一点空隙。
    let top = area.top() + 6.0 * k;
    let more_w = (measure_text_width(ui.painter(), "…", 11.5 * k) + 16.0 * k).max(30.0 * k);
    let widths: Vec<f32> = chips
        .iter()
        .map(|(label, _)| {
            (measure_text_width(ui.painter(), label, 11.5 * k) + 16.0 * k).max(34.0 * k)
        })
        .collect();
    let total_w: f32 = widths.iter().sum::<f32>() + gap * chips.len().saturating_sub(1) as f32;
    let overflow = total_w > area.width() + 0.01;
    // 盒子变宽到能放下全部标签时自动收起。
    *expanded = *expanded && overflow;
    // 单行放不下时从头开始放，尾部剩余的标签由「…」承载。
    let mut shown = chips.len();
    if !*expanded && overflow {
        let mut used = 0.0;
        shown = 0;
        for (i, w) in widths.iter().enumerate() {
            let prefix = used + w;
            if i == 0 || prefix + gap + more_w <= area.width() + 0.01 {
                shown = i + 1;
                used = prefix + gap;
            } else {
                break;
            }
        }
    }
    let show_more = *expanded || shown < chips.len();
    let chip_fill =
        Color32::from_rgba_unmultiplied(pal.card_bg.r(), pal.card_bg.g(), pal.card_bg.b(), 150);
    let radius = CornerRadius::same((6.0 * k).round() as u8);
    let draw_chip = |r: Rect, label: &str, selected: bool| {
        let painter = ui.painter();
        painter.rect_filled(r, radius, if selected { pal.accent } else { chip_fill });
        painter.text(
            r.center(),
            Align2::CENTER_CENTER,
            label,
            font.clone(),
            if selected {
                Color32::WHITE
            } else {
                pal.text_dim
            },
        );
    };
    let mut x = area.left();
    let mut y = top;
    let mut clicked = None;
    for (i, (label, selected)) in chips.iter().enumerate().take(shown) {
        if *expanded && x + widths[i] > area.right() && x > area.left() {
            x = area.left();
            y += chip_h + gap;
        }
        let r = Rect::from_min_size(egui::pos2(x, y), egui::vec2(widths[i], chip_h));
        let resp = ui.interact(r, Id::unique((id_prefix, idx, i as u16)), Sense::click());
        draw_chip(r, label, *selected);
        if resp.clicked() {
            clicked = Some(i);
        }
        x += widths[i] + gap;
    }
    if show_more {
        if x + more_w > area.right() && x > area.left() {
            x = area.left();
            y += chip_h + gap;
        }
        let r = Rect::from_min_size(egui::pos2(x, y), egui::vec2(more_w, chip_h));
        let resp = ui.interact(r, Id::unique((id_prefix, idx, u16::MAX)), Sense::click());
        draw_chip(r, "…", false);
        if resp.clicked() {
            *expanded = !*expanded;
        }
    }
    if clicked.is_some() {
        *expanded = false;
    }
    (clicked, y - area.top() + chip_h + 8.0 * k)
}

fn measure_text_width(painter: &egui::Painter, text: &str, font_size: f32) -> f32 {
    measure_text_width_in(painter, text, font_size, egui::FontFamily::Proportional)
}

/// 指定字体族的宽度测量：桌面名称用粗体族，折行与截断必须按同一字体量。
fn measure_text_width_in(
    painter: &egui::Painter,
    text: &str,
    font_size: f32,
    family: egui::FontFamily,
) -> f32 {
    painter
        .layout_no_wrap(
            text.to_owned(),
            FontId::new(font_size, family),
            Color32::WHITE,
        )
        .size()
        .x
}

/// 按真实字形宽度截断单行文本。
///
/// `ui::fit_text` 用 0.62em 估算字符宽度，中文整角字形接近 1em，长中文文本会被
/// 少算近一半而溢出到右侧按钮上；这里直接用字体排版宽度做二分截断。
fn fit_text_width(painter: &egui::Painter, text: &str, max_w: f32, font_size: f32) -> String {
    const ELLIPSIS: &str = "…";
    if max_w <= 0.0 {
        return String::new();
    }
    if measure_text_width(painter, text, font_size) <= max_w {
        return text.to_owned();
    }
    if measure_text_width(painter, ELLIPSIS, font_size) >= max_w {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let mut candidate: String = chars[..mid].iter().collect();
        candidate.push_str(ELLIPSIS);
        if measure_text_width(painter, &candidate, font_size) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push_str(ELLIPSIS);
    out
}

/// 一行已排版的名称：galley 用于绘制、命中与选区位置换算。
struct LabelLine {
    galley: std::sync::Arc<egui::Galley>,
    /// 该行左上角（galley 原点）。
    pos: Pos2,
    /// 该行第一个字符在整个名称里的字符下标。
    start: usize,
    /// 该行字符数。
    chars: usize,
}

/// 名称排版结果：可交互区域、每行 galley 与字符映射。
///
/// 绘制、点选、拖选、双击选词、Ctrl+C 都基于同一份布局，避免文字位置与命中区域错位。
struct LabelLayout {
    source: std::sync::Arc<Vec<String>>,
    lines: Vec<LabelLine>,
    /// 名称文字的交互/裁剪区域（已与单元格/盒子内容区求交）。
    zone: Rect,
    top: f32,
    font_size: f32,
    total_chars: usize,
}

impl LabelLayout {
    // 布局参数都是独立语义的标量，聚成结构体反而更绕。
    #[allow(clippy::too_many_arguments)]
    fn new(
        painter: &egui::Painter,
        lines: &std::sync::Arc<Vec<String>>,
        center_x: f32,
        top: f32,
        max_w: f32,
        font_size: f32,
        family: egui::FontFamily,
        clip: Rect,
    ) -> Self {
        let font = FontId::new(font_size, family.clone());
        let line_h = font_size * model::LABEL_LINE_RATIO;
        // 名称可交互区域只覆盖文字本身；与图标的间距由格子预留，不计入选区矩形。
        let label_h = font_size * model::LABEL_LINE_RATIO * model::LABEL_MAX_LINES as f32;
        let zone = Rect::from_min_max(
            egui::pos2(center_x - max_w * 0.5, top),
            egui::pos2(center_x + max_w * 0.5, top + label_h),
        )
        .intersect(clip);
        let mut out = Vec::with_capacity(lines.len());
        let mut start = 0usize;
        for (i, text) in lines.iter().enumerate() {
            let galley = painter.layout_no_wrap(text.clone(), font.clone(), Color32::WHITE);
            let x = center_x - galley.size().x * 0.5;
            let y = top + i as f32 * line_h;
            let chars = text.chars().count();
            out.push(LabelLine {
                galley,
                pos: egui::pos2(x, y),
                start,
                chars,
            });
            start += chars;
        }
        Self {
            source: std::sync::Arc::clone(lines),
            lines: out,
            zone,
            top,
            font_size,
            total_chars: start,
        }
    }

    /// 名称文字实际绘制到的底边（按真实行数，而不是最多两行的预留高度）。
    fn content_bottom(&self) -> f32 {
        self.top + self.lines.len() as f32 * self.font_size * model::LABEL_LINE_RATIO
    }

    /// 名称各行实际绘制宽度的最大值（用于选中框按内容收窄，不按整格铺满）。
    fn content_width(&self) -> f32 {
        self.lines
            .iter()
            .map(|line| line.galley.size().x)
            .fold(0.0, f32::max)
    }

    fn line_index_at(&self, y: f32) -> usize {
        if self.lines.is_empty() {
            return 0;
        }
        // 以每行实际起始 y 为分界：只有越过下一行顶部才切换到下一行。
        // 用行高一半做分界会把长名称第一行的下半段误判到较短的第二行，
        // 导致在该位置拖选时下标恒为第一行末尾、选不出文字。
        let mut idx = 0usize;
        for (i, line) in self.lines.iter().enumerate() {
            if y >= line.pos.y {
                idx = i;
            } else {
                break;
            }
        }
        idx
    }

    /// 鼠标位置 → 整个名称的字符下标（越界自动夹到首/尾）。
    fn cursor_at(&self, pos: Pos2) -> usize {
        let Some(line) = self.lines.get(self.line_index_at(pos.y)) else {
            return 0;
        };
        let local = line
            .galley
            .cursor_from_pos(egui::vec2(pos.x - line.pos.x, pos.y - line.pos.y))
            .index
            .0
            .min(line.chars);
        line.start + local
    }

    /// 字符区间 `[a, b)` 对应的原文（选区跨行时直接拼接，不插入换行）。
    fn selected_text(&self, a: usize, b: usize) -> String {
        let mut out = String::new();
        for (i, line) in self.lines.iter().enumerate() {
            let s = a.max(line.start).min(line.start + line.chars);
            let e = b.max(line.start).min(line.start + line.chars);
            if e > s {
                if let Some(text) = self.source.get(i) {
                    out.extend(text.chars().skip(s - line.start).take(e - s));
                }
            }
        }
        out
    }

    /// 桌面名称：固定白字 + 黑色描边，不跟随壁纸判定。
    ///
    /// 描边直接复用 galley 里已栅格化好的字形网格：把同一份网格按 8 个方向各染黑
    /// 平移一次、合并成一个 mesh 一次画出。不重新排版、不重复栅格化，每个名称只
    /// 多一次绘制调用，几十个图标也不会有额外排版开销。
    fn paint_outlined(&self, painter: &egui::Painter, sel: Option<(usize, usize)>) {
        let painter = painter.with_clip_rect(self.zone);
        self.paint_selection(&painter, sel);
        // 描边半径取 1.2 物理像素：足够压住任意壁纸上的杂色，又不糊住字形笔画。
        let radius = 1.2 / painter.ctx().pixels_per_point();
        // 字形网格里的 uv 是字体图集里的纹素坐标，合并成普通 mesh 前要归一化。
        let uv_scale = {
            let [w, h] = painter.ctx().fonts(|f| f.font_image_size());
            egui::vec2(1.0 / w.max(1) as f32, 1.0 / h.max(1) as f32)
        };
        const DIRS: [(f32, f32); 8] = [
            (-1.0, 0.0),
            (1.0, 0.0),
            (0.0, -1.0),
            (0.0, 1.0),
            (-0.7, -0.7),
            (0.7, -0.7),
            (-0.7, 0.7),
            (0.7, 0.7),
        ];
        let mut outline = egui::Mesh::default();
        for line in &self.lines {
            for row in &line.galley.rows {
                let mesh = &row.visuals.mesh;
                if mesh.is_empty() {
                    continue;
                }
                for (dx, dy) in DIRS {
                    let offset = line.pos.to_vec2() + egui::vec2(dx * radius, dy * radius);
                    append_tinted(&mut outline, mesh, offset, Color32::BLACK, uv_scale);
                }
            }
        }
        if !outline.is_empty() {
            painter.add(egui::Shape::mesh(outline));
        }
        for line in &self.lines {
            painter.galley(line.pos, line.galley.clone(), Color32::WHITE);
        }
    }

    /// 选区高亮：桌面、盒内、启动台共用。
    fn paint_selection(&self, painter: &egui::Painter, sel: Option<(usize, usize)>) {
        let Some((a, b)) = sel.filter(|(a, b)| b > a) else {
            return;
        };
        for line in &self.lines {
            let s = a.max(line.start).min(line.start + line.chars);
            let e = b.max(line.start).min(line.start + line.chars);
            if e <= s {
                continue;
            }
            let r0 = line
                .galley
                .pos_from_cursor(egui::text::CCursor::new(s - line.start));
            let r1 = line
                .galley
                .pos_from_cursor(egui::text::CCursor::new(e - line.start));
            let rect = Rect::from_min_max(
                egui::pos2(line.pos.x + r0.min.x, line.pos.y + r0.min.y),
                egui::pos2(line.pos.x + r1.min.x, line.pos.y + r1.max.y),
            );
            painter.rect_filled(
                rect.expand2(egui::vec2(0.0, 1.0)),
                CornerRadius::same(crate::ui::tokens::R_XS),
                crate::ui::tokens::with_alpha(crate::ui::tokens::ACCENT, 175),
            );
        }
    }
}

/// 把字形网格染成固定颜色、平移后并入 `dst`（描边用，避免逐层重新排版文字）。
///
/// 字体图集的字形网格 uv 是纹素坐标，`uv_scale` 是它的倒数（=1/图集尺寸），
/// 合并进普通 mesh 前必须归一化，否则采样不到字形。
fn append_tinted(
    dst: &mut egui::Mesh,
    src: &egui::Mesh,
    offset: Vec2,
    color: Color32,
    uv_scale: Vec2,
) {
    dst.texture_id = egui::TextureId::default();
    let base = dst.vertices.len() as u32;
    dst.vertices.reserve(src.vertices.len());
    dst.vertices
        .extend(src.vertices.iter().map(|v| egui::epaint::Vertex {
            pos: v.pos + offset,
            uv: egui::pos2(v.uv.x * uv_scale.x, v.uv.y * uv_scale.y),
            color,
        }));
    dst.indices.reserve(src.indices.len());
    dst.indices.extend(src.indices.iter().map(|i| i + base));
}

/// 名称区域的文本选择：按下才进入选择模式，拖动框选、双击选词、松开后保留选区。
fn handle_label_selection(
    sel: &mut TextSelection,
    ui: &egui::Ui,
    target: LabelTarget,
    layout: &LabelLayout,
    resp: &egui::Response,
) {
    let pointer = ui.input(|i| i.pointer.interact_pos());
    let press = ui
        .input(|i| i.pointer.press_origin())
        .or(pointer)
        .unwrap_or(layout.zone.center());

    if resp.drag_started() {
        let idx = layout.cursor_at(press);
        sel.target = Some(target);
        sel.anchor = idx;
        sel.cursor = idx;
        sel.dragging = true;
        sel.zone = Some(layout.zone);
    } else if resp.clicked() {
        // 单击名称：收起选区（保留光标位置），并把选择目标切到当前名称。
        let idx = layout.cursor_at(press);
        sel.target = Some(target);
        sel.anchor = idx;
        sel.cursor = idx;
        sel.dragging = false;
        sel.zone = Some(layout.zone);
    }

    if sel.target == Some(target) {
        if sel.dragging {
            if let Some(p) = pointer {
                sel.cursor = layout.cursor_at(p);
            }
            if resp.drag_stopped() || !ui.input(|i| i.pointer.any_down()) {
                sel.dragging = false;
            }
        }
        sel.anchor = sel.anchor.min(layout.total_chars);
        sel.cursor = sel.cursor.min(layout.total_chars);
        sel.zone = Some(layout.zone);
        let (a, b) = sel.range();
        sel.selected = if b > a {
            layout.selected_text(a, b)
        } else {
            String::new()
        };
    }
}

fn rect_tuple(r: Rect) -> model::RectF {
    (r.min.x, r.min.y, r.width(), r.height())
}

fn rect_from_tuple(r: model::RectF) -> Rect {
    Rect::from_min_size(egui::pos2(r.0, r.1), egui::vec2(r.2, r.3))
}

/// 图标/条目的选中态、hover 态、焦点态。
#[derive(Clone, Copy, Default)]
struct ItemStates {
    selected: bool,
    hovered: bool,
    focused: bool,
}

/// hover/选中框圆角：桌面与盒子共用，保证两处完全一致。
fn item_state_radius(k: f32) -> CornerRadius {
    CornerRadius::same((8.0 * k).round() as u8)
}

/// 命中判定：图标区或名称区悬停即算条目悬停。桌面与盒子共用。
fn item_hovered(icon: &egui::Response, label: Option<&egui::Response>) -> bool {
    icon.hovered() || label.is_some_and(|r| r.hovered())
}

/// 选中底色：桌面图标与盒子内图标共用，只有这一份实现。
fn paint_item_selected_fill(
    painter: &egui::Painter,
    pal: &theme::Palette,
    rect: Rect,
    radius: CornerRadius,
    selected: bool,
) {
    if selected {
        painter.rect_filled(rect, radius, crate::ui::tokens::with_alpha(pal.accent, 31));
    }
}

/// hover / 选中 / 焦点描边：桌面与盒子共用。
///
/// 规则：选中态只画 accent 描边，不再叠加 hover；hover 只在未选中时生效；
/// 焦点环只在「有焦点且未选中/未 hover」时画，避免同一矩形出现双线。
fn paint_item_outline(
    painter: &egui::Painter,
    pal: &theme::Palette,
    rect: Rect,
    radius: CornerRadius,
    k: f32,
    state: ItemStates,
) {
    if state.selected {
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new((2.0 * k).max(1.0), pal.accent),
            egui::StrokeKind::Inside,
        );
        return;
    }
    if state.hovered {
        painter.rect_filled(rect, radius, crate::ui::tokens::hover_layer(pal.dark));
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(
                (1.0 * k).max(1.0),
                crate::ui::tokens::with_alpha(pal.accent, 51),
            ),
            egui::StrokeKind::Inside,
        );
    } else if state.focused {
        painter.rect_stroke(
            rect.expand((2.0 * k).max(2.0)),
            radius,
            Stroke::new((2.0 * k).max(2.0), pal.accent),
            egui::StrokeKind::Inside,
        );
    }
}

fn draw_icon(
    painter: &egui::Painter,
    rect: Rect,
    texture: Option<egui::TextureId>,
    is_dir: bool,
    name: &str,
    pal: &theme::Palette,
) {
    if let Some(id) = texture {
        // 阴影贴合图标自身的 alpha 轮廓：把同一纹理向下偏移 1px、以 8% 黑着色先画一遍。
        // 不再画任何矩形底衬/描边，避免图标外围出现独立方框。
        let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        painter.image(
            id,
            rect.translate(egui::vec2(0.0, 1.0)),
            uv,
            Color32::from_black_alpha(if pal.dark { 22 } else { 18 }),
        );
        painter.image(id, rect, uv, Color32::WHITE);
        return;
    }
    let fill = if is_dir { pal.accent } else { pal.card_bg };
    painter.rect_filled(
        rect.shrink(rect.width() * 0.08),
        CornerRadius::same(8),
        fill,
    );
    let initial = name
        .chars()
        .next()
        .map(|c| c.to_string())
        .unwrap_or_else(|| "?".to_string());
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        initial,
        FontId::proportional((rect.width() * 0.4).max(10.0)),
        pal.text_dim,
    );
}

fn glyph_button(
    ui: &egui::Ui,
    rect: Rect,
    id: (&'static str, usize),
    icon: ui_icons::Icon,
    color: Color32,
    pal: &theme::Palette,
) -> bool {
    ui_icons::control_button(ui, rect, Id::unique(id), icon, color, pal).clicked()
}

/// 配色按钮：环形色卡显示盒子当前颜色，hover 底与其它标题栏按钮一致。
fn palette_button(
    ui: &egui::Ui,
    rect: Rect,
    id: (&'static str, usize),
    color: [u8; 3],
    pal: &theme::Palette,
) -> bool {
    let resp = ui.interact(rect, Id::unique(id), egui::Sense::click());
    ui_icons::paint_button_bg(ui.painter(), &resp, rect, pal);
    let glyph = rect.width() * ui_icons::CTRL_GLYPH / ui_icons::CTRL_HIT;
    ui_icons::paint_swatch(
        ui.painter(),
        Rect::from_center_size(rect.center(), Vec2::splat(glyph)),
        color,
        if resp.hovered() {
            pal.text
        } else {
            pal.text_dim
        },
    );
    resp.on_hover_text(crate::i18n::tr("盒子配色：点击更换颜色与透明度"))
        .clicked()
}

/// 锁定按钮：闭合锁表示已锁定，打开锁表示可拖动/缩放。
fn lock_button(
    ui: &egui::Ui,
    rect: Rect,
    id: (&'static str, usize),
    locked: bool,
    pal: &theme::Palette,
) -> bool {
    let icon = if locked {
        ui_icons::Icon::Lock
    } else {
        ui_icons::Icon::Unlock
    };
    let color = if locked { pal.accent } else { pal.text_dim };
    ui_icons::control_button(ui, rect, Id::unique(id), icon, color, pal)
        .on_hover_text(crate::i18n::tr(if locked {
            "已锁定：拖动与缩放已禁用"
        } else {
            "未锁定：可拖动与缩放"
        }))
        .clicked()
}

/// 盒子名称最大长度（按字符计，中文按 1 个字符）。
const BOX_NAME_MAX_CHARS: usize = 40;
/// 标题栏最多展示的字符数，超出用省略号；完整名称可通过悬停标题查看。
const BOX_TITLE_MAX_CHARS: usize = 24;

/// 盒子改名校验：只改显示名，不涉及文件系统，因此允许空格与多数符号。
fn validate_box_name(input: &str) -> Result<String, &'static str> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(crate::i18n::tr("名称不能为空或纯空白"));
    }
    if trimmed.chars().count() > BOX_NAME_MAX_CHARS {
        return Err(crate::i18n::tr("名称过长（最多 40 个字符）"));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(crate::i18n::tr("名称包含不可见控制字符"));
    }
    Ok(trimmed.to_string())
}

/// 按字符截断名称，超出部分用单个省略号表示。
fn truncate_box_name(name: &str, max_chars: usize) -> String {
    let count = name.chars().count();
    if count <= max_chars {
        return name.to_string();
    }
    let mut out: String = name.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// 标题绘制：单行布局，超出 `max_w` 由文本引擎按真实字形宽度截断并补省略号。
///
/// 不用「按字数 × 平均字宽估算」：中文全角、西文数字宽窄不一，估算偏宽会让标题
/// 压到右侧按钮。也不自己量宽度再二分——量到的宽度和最终绘制所用的字号一旦不一致
/// 就会算出越界的结果，单行 + 溢出字符交给布局器判断最稳。
fn paint_title(
    painter: &egui::Painter,
    pos: egui::Pos2,
    text: &str,
    max_w: f32,
    font: FontId,
    color: Color32,
) {
    if max_w <= 0.0 || text.is_empty() {
        return;
    }
    let mut job = egui::text::LayoutJob::default();
    job.append(
        text,
        0.0,
        egui::TextFormat {
            font_id: font,
            color,
            ..Default::default()
        },
    );
    job.wrap.max_width = max_w;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let galley = painter.layout_job(job);
    let top_left = egui::pos2(pos.x, pos.y - galley.size().y * 0.5);
    painter.galley(top_left, galley, color);
}

/// 标题栏显示文本：截断超长名称，折叠时附加条目数量。
fn box_title_display(name: &str, collapsed: bool, count: usize) -> String {
    let shown = truncate_box_name(name, BOX_TITLE_MAX_CHARS);
    if collapsed {
        format!("{shown} ({count})")
    } else {
        shown
    }
}

/// 重命名输入校验：空名、Windows 非法字符、保留设备名、尾随点/空格都要提前拦下。
///
/// 返回给用户看的中文原因；通过返回 `Ok(())`。
fn validate_rename_name(name: &str) -> Result<(), &'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(crate::i18n::tr("名称不能为空"));
    }
    const ILLEGAL: [char; 9] = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
    if let Some(c) = trimmed
        .chars()
        .find(|c| ILLEGAL.contains(c) || c.is_control())
    {
        return Err(crate::i18n::tr(if c.is_control() {
            "名称包含不可见控制字符"
        } else {
            "名称包含非法字符 < > : \" / \\ | ? *"
        }));
    }
    if trimmed.ends_with('.') || trimmed.ends_with(' ') {
        return Err(crate::i18n::tr("名称不能以点或空格结尾"));
    }
    let stem = trimmed
        .split('.')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem.as_str()) {
        return Err(crate::i18n::tr("该名称是 Windows 保留设备名"));
    }
    Ok(())
}

/// 重命名框里显示的名称：快捷方式不显示 `.lnk` 后缀（系统桌面同样隐藏已知扩展名）。
/// 提交时再补回后缀，避免只是改个名字就把快捷方式变成普通文件。
fn rename_display_name(name: &str) -> &str {
    if name.len() > 4 && name.to_ascii_lowercase().ends_with(".lnk") {
        &name[..name.len() - 4]
    } else {
        name
    }
}

/// 提交时的最终名字：去掉多行输入框带回的换行，原名是快捷方式时补回 `.lnk`。
fn rename_commit_name(old_name: &str, typed: &str) -> String {
    let typed = typed.replace(['\r', '\n'], "");
    let typed = typed.trim();
    if rename_display_name(old_name) != old_name && !typed.to_ascii_lowercase().ends_with(".lnk") {
        format!("{typed}.lnk")
    } else {
        typed.to_string()
    }
}

/// 重命名进入编辑时默认选中的字符数：文件只选文件名主体（不含扩展名），
/// 目录与没有扩展名的名字整体选中。
///
/// 目的是「直接输入就替换名字、后缀保留」：`.lnk`/`.docx` 这类后缀基本不用改，
/// 光标停在末尾再输入会接在扩展名后面，还得手动删。
fn rename_selection_end_chars(name: &str, is_dir: bool) -> usize {
    let total = name.chars().count();
    if is_dir {
        return total;
    }
    match std::path::Path::new(name).file_stem() {
        // `.gitignore`、`a.tar.gz` 这类由 `file_stem` 给出正确主体（无扩展名/最后一个点之前）。
        Some(stem) => {
            let stem = stem.to_string_lossy();
            let stem_chars = stem.chars().count();
            // 全是点（"..."）取不到有意义的主体，整体选中，不留怪异的部分选区。
            if stem_chars == 0 || stem.chars().all(|c| c == '.') {
                total
            } else {
                stem_chars
            }
        }
        None => total,
    }
}

/// 重命名决策（纯函数，不触碰文件系统）：`Ok(None)` 名称未变无需操作，
/// `Ok(Some(name))` 为可执行的新名称，`Err(msg)` 为可直接展示给用户的原因。
///
/// 同目录兄弟名按大小写不敏感比较（Windows 语义）；旧名自身不参与判重，
/// 因此允许仅大小写变化的改名。编辑框预填完整文件名，扩展名不会被自动补全或剥离。
fn validate_rename(
    old_name: &str,
    new_name: &str,
    sibling_names: &[String],
) -> Result<Option<String>, String> {
    if new_name == old_name {
        return Ok(None);
    }
    if new_name.ends_with(' ') {
        return Err(crate::i18n::tr("名称不能以空格结尾").to_string());
    }
    let trimmed = new_name.trim();
    if trimmed == old_name {
        return Ok(None);
    }
    validate_rename_name(trimmed).map_err(str::to_string)?;
    let conflict = sibling_names
        .iter()
        .any(|s| s != old_name && s.to_lowercase() == trimmed.to_lowercase());
    if conflict {
        return Err(crate::i18n::trf("已存在同名项目「{}」", &[&trimmed]));
    }
    Ok(Some(trimmed.to_string()))
}

/// 把 `fs::rename` 的失败翻译成用户能理解的原因，并保留原始系统错误。
fn rename_failure_msg(e: &std::io::Error) -> String {
    let hint = crate::i18n::tr(match e.raw_os_error() {
        Some(5) => "无权限，或文件为只读/正被占用",
        Some(32) => "文件正被其他程序占用",
        Some(183) => "目标名称已存在",
        Some(3) => "路径不存在",
        _ => "",
    });
    if hint.is_empty() {
        crate::i18n::trf("重命名失败：{}", &[&e])
    } else {
        crate::i18n::trf("重命名失败：{}（{}）", &[&hint, &e])
    }
}

/// 原生菜单不可用时使用的内置条目菜单；返回 true 表示已选中某项、应收起菜单。
fn fallback_item_menu(
    ui: &mut egui::Ui,
    req: &crate::platform::shell_menu::ShellMenuRequest,
    actions: &mut Vec<UiAction>,
) -> bool {
    let mut picked = false;
    if req.system {
        // 系统项降级菜单：只保留打开与复制命名空间路径，不提供文件类动作。
        let open_label = crate::i18n::tr(if ItemMeta::is_recycle_bin_path(&req.path) {
            "打开「回收站」"
        } else {
            "打开「此电脑」"
        });
        if ui.button(open_label).clicked() {
            actions.push(UiAction::Open(req.path.clone()));
            picked = true;
        }
        if ui.button(crate::i18n::tr("复制 Shell 路径")).clicked() {
            actions.push(UiAction::ShellMenu(ShellMenuAction::CopyPath(
                req.path.clone(),
            )));
            picked = true;
        }
        return picked;
    }
    if ui.button(crate::i18n::tr("打开")).clicked() {
        actions.push(UiAction::Open(req.path.clone()));
        picked = true;
    }
    if ui.button(crate::i18n::tr("在资源管理器中定位")).clicked() {
        actions.push(UiAction::ShellMenu(ShellMenuAction::Reveal(
            req.path.clone(),
        )));
        picked = true;
    }
    // 与原生菜单保持同层级：自有动作全部收进「DeskNeat」二级子菜单。
    ui.menu_button("DeskNeat", |ui| {
        if ui.button(crate::i18n::tr("重命名")).clicked() {
            actions.push(UiAction::ShellMenu(ShellMenuAction::Rename {
                box_idx: req.from_box,
                item: req.item,
            }));
            picked = true;
        }
        if ui.button(crate::i18n::tr("复制路径")).clicked() {
            actions.push(UiAction::ShellMenu(ShellMenuAction::CopyPath(
                req.path.clone(),
            )));
            picked = true;
        }
        if ui
            .button(theme::danger_menu_text(crate::i18n::tr(
                "删除（移到回收站）",
            )))
            .clicked()
        {
            actions.push(UiAction::ShellMenu(ShellMenuAction::Delete {
                box_idx: req.from_box,
                item: req.item,
            }));
            picked = true;
        }
        if ui.button(crate::i18n::tr("添加到剪贴板盒")).clicked() {
            actions.push(UiAction::ShellMenu(ShellMenuAction::AddToClipboard(
                req.path.clone(),
            )));
            picked = true;
        }
        if req.from_box.is_some() && ui.button(crate::i18n::tr("移出盒子（放回桌面）")).clicked()
        {
            actions.push(UiAction::ShellMenu(ShellMenuAction::Eject {
                box_idx: req.from_box.unwrap_or(0),
                item: req.item,
            }));
            picked = true;
        }
        if !req.boxes.is_empty() {
            ui.menu_button(crate::i18n::tr("在盒子内移动"), |ui| {
                for (to, title) in &req.boxes {
                    if ui.button(title).clicked() {
                        actions.push(UiAction::ShellMenu(ShellMenuAction::MoveToBox {
                            from: req.from_box,
                            item: req.item,
                            to: *to,
                        }));
                        picked = true;
                        ui.close();
                    }
                }
            });
        }
        // 快捷方式：手动指定软件分类（与启动台共用同一份标签）。
        if crate::software::is_shortcut(&req.path) {
            let stem = req
                .path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let current = crate::software::class_of(&req.path, &stem);
            ui.menu_button(crate::i18n::tr("软件分类"), |ui| {
                for filter in SoftwareFilter::TABS {
                    let selected = current == filter;
                    if ui.radio(selected, filter.label()).clicked() && !selected {
                        actions.push(UiAction::ShellMenu(ShellMenuAction::SetSoftwareTag(
                            req.path.clone(),
                            filter,
                        )));
                        picked = true;
                        ui.close();
                    }
                }
                ui.separator();
                if ui.button(crate::i18n::tr("恢复自动识别")).clicked() {
                    actions.push(UiAction::ShellMenu(ShellMenuAction::ClearSoftwareTag(
                        req.path.clone(),
                    )));
                    picked = true;
                    ui.close();
                }
            });
        }
    });
    picked
}

fn box_menu(
    ui: &mut egui::Ui,
    idx: usize,
    box_cfg: &BoxConfig,
    invalid: usize,
    actions: &mut Vec<UiAction>,
) {
    ui.menu_button(crate::i18n::tr("新建盒子"), |ui| {
        for kind in CREATABLE_BOX_KINDS {
            if ui.button(box_kind_label(kind)).clicked() {
                actions.push(UiAction::NewBoxKind(kind));
                ui.close();
            }
        }
    });
    // 普通 / 文件 / 目录 / 快捷方式盒子可互转，但成员必须与目标类型匹配。
    if matches!(
        box_cfg.kind,
        BoxKind::Normal | BoxKind::Files | BoxKind::Dirs | BoxKind::Shortcuts
    ) {
        ui.menu_button(crate::i18n::tr("盒子类型"), |ui| {
            for kind in CREATABLE_BOX_KINDS {
                let selected = box_cfg.kind == kind;
                if ui.radio(selected, box_kind_label(kind)).clicked() && !selected {
                    actions.push(UiAction::SetBoxKind(idx, kind));
                    ui.close();
                }
            }
        });
    }
    if ui.button(crate::i18n::tr("重命名")).clicked() {
        actions.push(UiAction::RenameBox(idx));
        ui.close();
    }
    if ui.button(crate::i18n::tr("配色与透明度")).clicked() {
        actions.push(UiAction::ColorBox(idx));
        ui.close();
    }
    if !matches!(box_cfg.kind, BoxKind::Todo | BoxKind::Clipboard) {
        ui.menu_button(crate::i18n::tr("内容视图"), |ui| {
            for view in BoxView::ALL {
                if ui.radio(box_cfg.view == view, view.label()).clicked() {
                    actions.push(UiAction::SetBoxView(idx, view));
                    ui.close();
                }
            }
        });
    }
    if ui
        .button(crate::i18n::tr(if box_cfg.collapsed {
            "展开"
        } else {
            "折叠"
        }))
        .clicked()
    {
        actions.push(UiAction::ToggleCollapse(idx));
        ui.close();
    }
    if ui
        .button(crate::i18n::tr(if box_cfg.locked {
            "解锁位置"
        } else {
            "锁定位置"
        }))
        .clicked()
    {
        actions.push(UiAction::ToggleLock(idx));
        ui.close();
    }
    ui.menu_button(crate::i18n::tr("排序方式"), |ui| {
        for mode in SortMode::ALL {
            let selected = box_cfg.sort == mode;
            if ui.radio(selected, mode.label()).clicked() {
                actions.push(UiAction::SetBoxSort(idx, mode));
                ui.close();
            }
        }
    });
    ui.separator();
    if !matches!(box_cfg.kind, BoxKind::Todo | BoxKind::Clipboard) {
        ui.menu_button(crate::i18n::tr("新建到桌面"), |ui| {
            if ui.button(crate::i18n::tr("文件夹")).clicked() {
                actions.push(UiAction::NewFolderInBox(idx));
                ui.close();
            }
            if ui.button(crate::i18n::tr("文本文档")).clicked() {
                actions.push(UiAction::NewTextInBox(idx));
                ui.close();
            }
        });
    }
    if ui.button(crate::i18n::tr("粘贴文件到盒子")).clicked() {
        actions.push(UiAction::PasteIntoBox(idx));
        ui.close();
    }
    if invalid > 0
        && ui
            .button(crate::i18n::trf("清理失效引用（{}）", &[&invalid]))
            .clicked()
    {
        actions.push(UiAction::PruneInvalid(idx));
        ui.close();
    }
    ui.separator();
    if ui
        .button(crate::i18n::tr("关闭盒子（隐藏，可重开）"))
        .clicked()
    {
        actions.push(UiAction::CloseBox(idx));
        ui.close();
    }
    if box_cfg.kind == BoxKind::Todo
        && ui
            .button(theme::danger_menu_text(crate::i18n::tr(
                "删除待办盒子（清空全部事项）",
            )))
            .clicked()
    {
        actions.push(UiAction::DeleteTodoBox(idx));
        ui.close();
    }
    if ui
        .button(crate::i18n::tr("解散盒子（不删除文件）"))
        .clicked()
    {
        actions.push(UiAction::DissolveBox(idx));
        ui.close();
    }
    ui.add_enabled(
        false,
        egui::Button::new(crate::i18n::tr("删除盒子及文件（暂不启用）")),
    );
}

/// 用户可创建的磁盘盒子类型；剪贴板 / 待办是虚拟盒子，不参与新建类型选择。
const CREATABLE_BOX_KINDS: [BoxKind; 4] = [
    BoxKind::Normal,
    BoxKind::Files,
    BoxKind::Dirs,
    BoxKind::Shortcuts,
];

/// 可选盒子类型的中文显示名（经 `tr` 翻译，未收录时回退中文）。
fn box_kind_label(kind: BoxKind) -> String {
    crate::i18n::tr(match kind {
        BoxKind::Normal => "普通盒子",
        BoxKind::Files => "文件盒子",
        BoxKind::Dirs => "目录盒子",
        BoxKind::Shortcuts => "快捷方式盒子",
        BoxKind::Clipboard => "剪贴板盒",
        BoxKind::Todo => "待办盒",
    })
    .to_string()
}

/// 切换盒子类型前判断成员是否与目标类型冲突：`true` 表示存在不匹配的条目
/// （文件盒子只收文件、目录盒子只收目录、快捷方式盒子只收 `.lnk`；普通盒子不做限制）。
fn box_kind_conflict(kind: BoxKind, members: &[String]) -> bool {
    members.iter().any(|p| {
        let path = Path::new(p);
        let is_dir = std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false);
        match kind {
            BoxKind::Files => is_dir,
            BoxKind::Dirs => !is_dir,
            BoxKind::Shortcuts => !crate::software::is_shortcut(path),
            _ => false,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{
        box_kind_conflict, box_title_display, can_move_into_folder, nearest_free_cell_index,
        path_is_inside, rename_commit_name, rename_display_name, rename_selection_end_chars,
        truncate_box_name, validate_box_name, validate_rename, validate_rename_name,
    };
    use crate::config::{BoxKind, SoftwareFilter};
    use std::path::Path;

    fn cell(monitor: usize, col: usize, row: usize) -> crate::model::DesktopCell {
        crate::model::DesktopCell {
            monitor,
            x: (col * 100) as f32,
            y: (row * 110) as f32,
            w: 90.0,
            h: 100.0,
            icon: 48.0,
            k: 1.0,
            col,
            row,
        }
    }

    #[test]
    fn path_is_inside_matches_only_real_subdirectories() {
        assert!(path_is_inside(Path::new(r"C:\a\b"), Path::new(r"C:\a")));
        assert!(path_is_inside(
            Path::new(r"C:\a\b\c.txt"),
            Path::new(r"C:\a")
        ));
        assert!(path_is_inside(Path::new(r"C:\a"), Path::new(r"C:\")));
        // 只是同前缀的兄弟目录，不算在内部。
        assert!(!path_is_inside(Path::new(r"C:\ab"), Path::new(r"C:\a")));
        // 自身不算在自己的子目录里。
        assert!(!path_is_inside(Path::new(r"C:\a"), Path::new(r"C:\a")));
    }

    #[test]
    fn box_kind_conflict_checks_member_types() {
        let root = std::env::temp_dir().join(format!("dk-box-kind-{}", std::process::id()));
        let dir = root.join("dir");
        let file = root.join("file.txt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&file, b"x").unwrap();
        let dir = dir.to_string_lossy().to_string();
        let file = file.to_string_lossy().to_string();
        // 目录盒子只允许目录，文件盒子只允许文件，普通盒子不限。
        assert!(!box_kind_conflict(
            BoxKind::Dirs,
            std::slice::from_ref(&dir)
        ));
        assert!(box_kind_conflict(
            BoxKind::Dirs,
            std::slice::from_ref(&file)
        ));
        assert!(!box_kind_conflict(
            BoxKind::Files,
            std::slice::from_ref(&file)
        ));
        assert!(box_kind_conflict(
            BoxKind::Files,
            &[file.clone(), dir.clone()]
        ));
        assert!(!box_kind_conflict(BoxKind::Normal, &[dir, file]));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn can_move_into_folder_rejects_self_nested_and_system_items() {
        let target = Path::new(r"C:\Users\Neil\Desktop\资料");
        // 普通文件 → 可以移动。
        assert!(can_move_into_folder(
            target,
            Path::new(r"C:\Users\Neil\Desktop\a.txt")
        ));
        // 拖到自己身上 / 已经在目标目录里 → 不移动。
        assert!(!can_move_into_folder(target, target));
        assert!(!can_move_into_folder(
            target,
            Path::new(r"C:\Users\Neil\Desktop\资料\b.txt")
        ));
        // 把父级文件夹拖进自己的子目录 → 拒绝，避免自我吞并。
        assert!(!can_move_into_folder(
            Path::new(r"C:\Users\Neil\Desktop\资料\子目录"),
            target
        ));
        // 系统项（此电脑/回收站）不参与移动。
        assert!(!can_move_into_folder(
            target,
            Path::new(crate::model::RECYCLE_BIN_CLSID_PATH)
        ));
    }

    #[test]
    fn nearest_free_cell_prefers_monitor_then_distance() {
        // 3×3 格子，全部空闲。
        let cells: Vec<_> = (0..9).map(|i| cell(0, i % 3, i / 3)).collect();
        let used = vec![false; 9];
        // 落点靠近 (0,0) 格 → 选第 0 格。
        let p = egui::pos2(10.0, 10.0);
        assert_eq!(nearest_free_cell_index(&cells, &used, p, Some(0)), Some(0));
        // 落点靠近右下 → 选最后一格。
        let p = egui::pos2(290.0, 310.0);
        assert_eq!(nearest_free_cell_index(&cells, &used, p, Some(0)), Some(8));
        // 已占用的格子跳过，选最近的空闲格。
        let mut used2 = vec![true; 9];
        used2[4] = false;
        assert_eq!(nearest_free_cell_index(&cells, &used2, p, Some(0)), Some(4));
        // 没有空格 → None。
        assert_eq!(
            nearest_free_cell_index(&cells, &[true; 9], p, Some(0)),
            None
        );
    }

    #[test]
    fn nearest_free_cell_falls_back_to_other_monitor() {
        // 屏 0 全满，屏 1 有一个空格：指针在屏 0 也应落到屏 1 的格子。
        let mut cells: Vec<_> = (0..4).map(|i| cell(0, i % 2, i / 2)).collect();
        cells.push(crate::model::DesktopCell {
            monitor: 1,
            x: 2000.0,
            y: 0.0,
            w: 90.0,
            h: 100.0,
            icon: 48.0,
            k: 1.0,
            col: 0,
            row: 0,
        });
        let used = vec![true, true, true, true, false];
        let p = egui::pos2(10.0, 10.0);
        assert_eq!(nearest_free_cell_index(&cells, &used, p, Some(0)), Some(4));
    }

    fn siblings(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn box_name_validation_rejects_blank_and_overlong() {
        assert!(validate_box_name("   ").is_err());
        assert_eq!(validate_box_name("  工作  ").unwrap(), "工作");
        assert_eq!(validate_box_name("工作 2").unwrap(), "工作 2");
        assert!(validate_box_name(&"长".repeat(41)).is_err());
        assert!(validate_box_name("长".repeat(40).as_str()).is_ok());
    }

    #[test]
    fn box_name_title_truncates_with_ellipsis() {
        let long = "很长很长的盒子名称".repeat(6);
        let shown = truncate_box_name(&long, 24);
        assert_eq!(shown.chars().count(), 24);
        assert!(shown.ends_with('…'));
        assert_eq!(box_title_display("工作", false, 0), "工作");
        assert_eq!(box_title_display("工作", true, 3), "工作 (3)");
    }

    #[test]
    fn rename_validation_rejects_empty_illegal_and_reserved() {
        assert!(validate_rename_name("  ").is_err());
        assert!(validate_rename_name("a<b.txt").is_err());
        assert!(validate_rename_name("a/b.txt").is_err());
        assert!(validate_rename_name("a?.txt").is_err());
        assert!(validate_rename_name("结尾.").is_err());
        assert!(validate_rename_name("CON").is_err());
        assert!(validate_rename_name("com1.txt").is_err());
        assert!(validate_rename_name("2026 年度报告.pdf").is_ok());
        assert!(validate_rename_name("新建文件夹").is_ok());
    }

    #[test]
    fn rename_selects_file_stem_but_keeps_extension() {
        // 文件：只选名字主体，扩展名留在选区外。
        assert_eq!(rename_selection_end_chars("报告.docx", false), 2);
        assert_eq!(rename_selection_end_chars("a.tar.gz", false), 5);
        assert_eq!(rename_selection_end_chars("report", false), 6);
        // `.gitignore` 这类以点开头的名字没有扩展名，整体选中。
        assert_eq!(rename_selection_end_chars(".gitignore", false), 10);
        // 目录（以及“所有点”这类取不到主体的名字）整体选中，不会出现零长度选区。
        assert_eq!(rename_selection_end_chars("新建文件夹", true), 5);
        assert_eq!(rename_selection_end_chars("...", false), 3);
    }

    #[test]
    fn rename_hides_shortcut_suffix_but_keeps_it_on_commit() {
        // 编辑框里不显示 .lnk（大小写都算），提交时补回，避免快捷方式变普通文件。
        assert_eq!(rename_display_name("雷电模拟器.lnk"), "雷电模拟器");
        assert_eq!(rename_display_name("A.LNK"), "A");
        assert_eq!(rename_display_name("a.txt"), "a.txt");
        assert_eq!(rename_display_name("lnk"), "lnk");
        assert_eq!(rename_commit_name("雷电模拟器.lnk", "新名字"), "新名字.lnk");
        // 用户自己写了后缀就别重复补。
        assert_eq!(rename_commit_name("a.lnk", "b.lnk"), "b.lnk");
        // 多行输入框带回的换行/尾随空格要清掉。
        assert_eq!(rename_commit_name("a.lnk", " b \n"), "b.lnk");
        // 非快捷方式原样提交。
        assert_eq!(rename_commit_name("a.txt", "b"), "b");
    }

    #[test]
    fn rename_conflict_is_rejected_case_insensitively() {
        let existing = siblings(&["已有.txt", "report.docx"]);
        // 目标名已被同目录占用：必须拒绝，不能覆盖。
        assert!(validate_rename("旧名.txt", "已有.txt", &existing).is_err());
        assert!(validate_rename("旧名.txt", "REPORT.DOCX", &existing).is_err());
        // 旧名自身不参与判重：仅大小写变化的改名应放行。
        let only_self = siblings(&["report.docx"]);
        assert_eq!(
            validate_rename("report.docx", "REPORT.DOCX", &only_self).unwrap(),
            Some("REPORT.DOCX".to_string())
        );
    }

    #[test]
    fn rename_keeps_full_name_and_rejects_bad_extension_edits() {
        // 编辑框预填完整文件名，提交值即最终文件名：扩展名随用户输入保留。
        assert_eq!(
            validate_rename("报告.docx", "报告 终稿.docx", &[]).unwrap(),
            Some("报告 终稿.docx".to_string())
        );
        // 去掉扩展名属于用户显式输入，不做自动补全。
        assert_eq!(
            validate_rename("报告.docx", "报告终稿", &[]).unwrap(),
            Some("报告终稿".to_string())
        );
        // 以点结尾会破坏扩展名结构，直接拒绝。
        assert!(validate_rename("报告.docx", "报告.", &[]).is_err());
        // 以空格结尾同样拒绝（不会被静默 trim 掉）。
        assert!(validate_rename("报告.docx", "报告 ", &[]).is_err());
        // 名称未变或仅多了前导空白：视为无需操作。
        assert_eq!(
            validate_rename("报告.docx", "报告.docx", &[]).unwrap(),
            None
        );
        assert_eq!(
            validate_rename("报告.docx", " 报告.docx", &[]).unwrap(),
            None
        );
    }

    #[test]
    fn launcher_cache_key_covers_query_entries_and_usage() {
        let cache = super::LauncherResultCache {
            query: "wx".into(),
            entries_rev: 3,
            usage_rev: 7,
            soft: SoftwareFilter::All,
            ordered: Vec::new(),
            query_hits: Vec::new(),
            filtered: Vec::new(),
        };
        assert!(cache.matches("wx", 3, 7, SoftwareFilter::All));
        // 查询词变化（含大小写/全角归一化后的等价性）→ 失效。
        assert!(cache.matches(
            &crate::ui::launcher::normalize_query("ＷＸ"),
            3,
            7,
            SoftwareFilter::All
        ));
        assert!(!cache.matches("bi", 3, 7, SoftwareFilter::All));
        // 条目增删 / 拼音索引重建 → 失效。
        assert!(!cache.matches("wx", 4, 7, SoftwareFilter::All));
        // 使用记录变化 → 失效。
        assert!(!cache.matches("wx", 3, 8, SoftwareFilter::All));
        // 软件类型筛选变化 → 失效。
        assert!(!cache.matches("wx", 3, 7, SoftwareFilter::Browser));
    }

    #[test]
    fn box_filter_counts_cache_invalidates_only_on_items_change() {
        let item = |name: &str, is_dir: bool| crate::model::ItemMeta {
            path: std::path::PathBuf::from(format!(r"C:\audit\{name}")),
            name: name.to_string(),
            is_dir,
            size: 0,
            modified: 0,
            system: None,
        };
        let mut rt = super::BoxRuntime::empty();
        rt.items = vec![
            item("a.docx", false),
            item("b.png", false),
            item("c.zip", false),
            item("d.pdf", false),
            item("dir", true),
        ];
        // [全部, 文档, 表格, 演示, PDF, 图片, 压缩包, 其他]
        let expected = [5, 1, 0, 0, 1, 1, 1, 1];
        assert_eq!(rt.file_counts(), expected);

        // 视图切换不影响计数，也不触发重算（版本未变）。
        rt.nav_view = super::BoxView::List;
        assert_eq!(rt.file_counts(), expected);

        // 成员变化后必须重算：新增一张图片 → 全部 6、图片 2。
        rt.items.push(item("e.png", false));
        assert_eq!(rt.file_counts(), expected, "版本未变时仍用缓存");
        rt.items_rev = rt.items_rev.wrapping_add(1);
        assert_eq!(rt.file_counts(), [6, 1, 0, 0, 1, 2, 1, 1]);
    }

    #[test]
    fn icon_pop_presses_then_springs_back() {
        // 桌面与盒子共用同一套双击回弹：先压下到 1-depth，再带过冲回到 1.0。
        let ctx = egui::Context::default();
        let mut fired = false;
        let mut min_scale = f32::INFINITY;
        let mut last = 1.0;
        for t in [0.0f64, 0.03, 0.06, 0.09, 0.15, 0.22, 0.34, 0.50] {
            let input = egui::RawInput {
                time: Some(t),
                ..Default::default()
            };
            let mut scale = 1.0;
            let mut out = ctx.run_ui(input, |ui| {
                if !fired {
                    fired = true;
                    super::trigger_icon_pop(ui, "pop-test");
                }
                scale = super::icon_pop_scale(ui, "pop-test", true);
            });
            out.textures_delta.clear();
            min_scale = min_scale.min(scale);
            last = scale;
        }
        assert!(
            min_scale <= 1.0 - super::ICON_POP_PRESS_DEPTH + 0.01,
            "双击应先压下，实测最小 {min_scale}"
        );
        assert!((last - 1.0).abs() < 1e-3, "回弹后应回到 1.0，实测 {last}");
        // 关闭动画时既不放大也不压下。
        let ctx_off = egui::Context::default();
        let mut scale_off = 1.0;
        let mut out = ctx_off.run_ui(egui::RawInput::default(), |ui| {
            super::trigger_icon_pop(ui, "pop-test");
            scale_off = super::icon_pop_scale(ui, "pop-test", false);
        });
        out.textures_delta.clear();
        assert_eq!(scale_off, 1.0);
    }

    #[test]
    fn fitted_clip_text_never_exceeds_available_width() {
        // 按真实排版宽度截断：宽字形长文本不能越过右边界去压置顶/删除按钮。
        let ctx = egui::Context::default();
        let mut fitted = String::new();
        let mut width = f32::INFINITY;
        let mut short_kept = String::new();
        let mut legacy_width = 0.0;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            let long = "WWWWmmmm".repeat(40);
            fitted = super::fit_text_width(painter, &long, 180.0, 12.0);
            width = super::measure_text_width(painter, &fitted, 12.0);
            short_kept = super::fit_text_width(painter, "短文本", 180.0, 12.0);
            legacy_width =
                super::measure_text_width(painter, &crate::ui::fit_text(&long, 180.0, 12.0), 12.0);
        });
        out.textures_delta.clear();
        assert!(
            legacy_width > 180.5,
            "旧 0.62em 估算应复现溢出（根因）: {legacy_width}"
        );
        assert!(width <= 180.5, "截断后仍超宽: {width}");
        assert!(fitted.ends_with('…'), "超宽文本应以省略号收尾");
        assert_eq!(short_kept, "短文本", "未超宽文本应原样保留");
    }

    fn image_data(w: u32, h: u32) -> crate::preview::PreviewData {
        crate::preview::PreviewData {
            path: "x.png".into(),
            kind: crate::preview::PreviewKind::Image,
            text: None,
            archive: None,
            lang: crate::preview::Lang::Plain,
            encoding: "-".into(),
            truncated: false,
            total_bytes: 0,
            elapsed_ms: 0.0,
            note: None,
            link_target: None,
            image_size: Some((w, h)),
        }
    }

    #[test]
    fn preview_spec_reserves_button_bar_and_caps_height() {
        let ctx = egui::Context::default();
        let spec = super::preview_spec(&ctx, Some(&image_data(400, 1200)), 1.0, 2560.0, 1392.0);
        assert_eq!(spec.width, 320.0, "竖图应收窄到最小宽度");
        assert_eq!(spec.height, 640.0, "竖图高度到上限");
        assert!(
            (spec.body_max - (spec.height - spec.chrome - spec.button_h)).abs() < 0.01,
            "正文上限必须为按钮区固定预留"
        );
        assert!(spec.button_h >= 40.0);
    }

    #[test]
    fn preview_spec_landscape_image_follows_aspect() {
        let ctx = egui::Context::default();
        let spec = super::preview_spec(&ctx, Some(&image_data(1600, 600)), 1.0, 2560.0, 1392.0);
        assert_eq!(spec.width, 560.0);
        assert!(spec.height > 200.0 && spec.height < 500.0, "横图应比竖图矮");
        assert!(spec.height <= 1392.0 * 0.8);
    }
}
