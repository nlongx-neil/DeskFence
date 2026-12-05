//! 后台线程 → UI 线程的事件通道。

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use crate::clipboard::store::ClipRecord;
use crate::config::{BoxKind, SoftwareFilter};
use crate::fileops::MoveRecord;
use crate::model::ItemMeta;
use crate::platform::icons::IconResponse;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    ShowClipboardBox,
    ToggleOverlay,
    TogglePause,
    AutoGroup,
    /// 清空桌面棋盘占位，回到按排序紧凑排列
    RestoreAutoArrange,
    /// 重新启用棋盘摆放
    EnableBoardPlacement,
    Settings,
    NewBox,
    /// 托盘快速新建桌面倒计时（分钟）。
    NewCountdown(u32),
    /// 打开/关闭全屏启动台
    Launcher,
    /// 开始区域截图（托盘菜单与全局热键）
    Screenshot,
    /// 截图并在选区完成后直接识别文字
    ScreenshotOcr,
    /// 重新显示磁盘上保存的贴图（历史贴图）
    RestorePins,
    Exit,
}

/// 桌面空白处原生菜单中 DeskNeat 子菜单的动作（在 UI 线程执行）。
#[derive(Clone, Debug)]
pub enum DesktopMenuAction {
    /// 一次性把桌面上尚未归属的图标按类型整理进盒子（纯引用）。
    AutoGroup,
    /// 新建指定类型的磁盘盒子（普通 / 文件 / 目录）。
    NewBoxKind(BoxKind),
    NewClipboardBox,
    NewTodoBox,
    Settings,
    ReloadDesktop,
    UndoLast,
    /// 清空棋盘占位，回到紧凑排列
    RestoreAutoArrange,
    /// 重新启用棋盘摆放
    EnableBoardPlacement,
    ToggleOverlay,
}

/// Windows 原生右键菜单中我们追加项被选中后的动作（在 UI 线程执行）。
#[derive(Clone, Debug)]
pub enum ShellMenuAction {
    /// 进入行内重命名：桌面（`None`）或某个盒子的第 `item` 个条目。
    Rename { box_idx: Option<usize>, item: usize },
    /// 把真实路径写入系统剪贴板。
    CopyPath(PathBuf),
    /// 与复制路径同源，但给出“已加入剪贴板盒”的反馈。
    AddToClipboard(PathBuf),
    /// 把条目移动进另一个盒子的目录。
    MoveToBox {
        from: Option<usize>,
        item: usize,
        to: usize,
    },
    /// 把盒子内条目放回桌面。
    Eject { box_idx: usize, item: usize },
    /// 系统菜单项已执行（目前只上报 delete/cut），用于在文件真正消失后清理盒子引用。
    SystemVerb { verb: String, path: PathBuf },
    /// 在资源管理器中定位（内置菜单使用；原生菜单由系统自带该项）。
    Reveal(PathBuf),
    /// 删除（移到回收站）。单条菜单只带一个条目；整组走 app 的多选菜单。
    Delete { box_idx: Option<usize>, item: usize },
    /// 手动指定软件分类（快捷方式盒 / 启动台共用），覆盖内置识别。
    SetSoftwareTag(PathBuf, SoftwareFilter),
    /// 清除手动分类，恢复内置识别。
    ClearSoftwareTag(PathBuf),
}

#[derive(Clone, Debug)]
pub enum BgEvent {
    /// 剪贴板内容发生变化（需要采样）
    ClipboardChanged,
    /// 托盘菜单命令
    Tray(TrayCommand),
    /// 显示器/分辨率/DPI 变化
    DisplayChanged,
    /// 系统从睡眠/休眠恢复：通知 UI 线程修复宠物窗口并重绘一帧
    SystemResumed,
    /// 请求 UI 线程立即重绘一帧（叠加层恢复显示后用）
    Repaint,
    /// 系统主题/个性化设置变化（不需要重排窗口）
    SystemThemeChanged,
    /// 整理层隐藏时双击系统桌面空白处：恢复显示整理层。
    /// 是否真的落在空白处由 UI 线程复核（命中测试较慢，不能放在钩子回调里）。
    DesktopDoubleClicked { x: i32, y: i32 },
    /// 钩子拦截到名称选区上的 Ctrl+C：把当前选区文本复制到系统剪贴板
    CopySelection,
    /// 请求显示/聚焦剪贴板盒（关闭状态下会自动恢复）。
    ShowClipboardBox,
    /// 第二个进程启动时的唤醒：若叠加层已隐藏则先恢复显示，再显示剪贴板盒。
    Activate,
    /// 回收站空/非空状态变化（后台轻量轮询发现变化时才发送）
    RecycleBinState(bool),
    /// 某个目录的扫描结果
    DirContents { dir: PathBuf, items: Vec<ItemMeta> },
    /// 图标/缩略图加载完成
    IconLoaded(IconResponse),
    /// 剪贴板历史查询结果
    History { records: Vec<ClipRecord> },
    /// 历史数据发生变化（剪贴板盒需要刷新）
    HistoryChanged,
    /// 后台文件移动完成（成功时 `record` 可用于撤销）
    FileMoved {
        record: Option<MoveRecord>,
        error: Option<String>,
    },
    /// 记录状态提示
    Status(String),
    /// 系统原生右键菜单里我们追加项的动作
    ShellMenu(ShellMenuAction),
    /// 桌面空白处系统原生菜单里 DeskNeat 子菜单的动作
    DesktopMenu(DesktopMenuAction),
    /// 原生右键菜单在当前环境不可用：UI 线程收到请求后改为弹出内置菜单
    ShellMenuFallback(crate::platform::shell_menu::ShellMenuRequest),
    /// 桌面原生菜单不可用：UI 线程在坐标处退回内置桌面菜单
    DesktopMenuFallback { x: i32, y: i32, reason: String },
    /// 空格预览：打开/关闭当前唯一选中项的快速预览
    TogglePreview,
    /// 回车：打开当前唯一选中项（与资源管理器默认动作一致）
    OpenSelected,
    /// 资源管理器窗口内的空格：查询该窗口的唯一选中项并打开/关闭独立预览
    ToggleExplorerPreview {
        /// 前台资源管理器窗口句柄（打开预览时用于定位选中项）。
        hwnd: isize,
        /// 按下空格时的光标屏幕物理坐标（用于就近定位面板）。
        cursor: (i32, i32),
    },
    /// 独立预览窗口自身获得焦点时按空格：直接关闭预览
    CloseExplorerPreview,
    /// 资源管理器选中项查询完成：唯一选中项就绪，打开独立预览窗口
    ExplorerPreviewOpen {
        path: std::path::PathBuf,
        name: String,
        modified: u64,
        /// 来源资源管理器窗口句柄（仅用于日志）。
        hwnd: isize,
        /// 请求序号：用户在查询返回前已再次按空格时，丢弃过期结果。
        seq: u64,
        /// 按下空格时的光标屏幕物理坐标。
        cursor: (i32, i32),
        /// 选中项图标矩形（屏幕物理像素）；UIA/LVM 都失败时为 `None`。
        item_rect: Option<(i32, i32, i32, i32)>,
    },
    /// 关闭快速预览（Esc 或面板关闭按钮）
    ClosePreview,
    /// 预览面板内的 Ctrl+C：把预览文本写入系统剪贴板
    CopyPreviewText,
    /// 后台预览内容抽取完成
    PreviewReady(crate::preview::PreviewData),
    /// 方向键：在已聚焦盒子里移动当前焦点（`extend` 表示 Shift 扩展选区）
    NavKey {
        dir: crate::model::NavDir,
        extend: bool,
    },
    /// Ctrl+A：选中聚焦盒子当前筛选内的全部条目
    SelectAllBox,
    /// Ctrl+A（桌面上下文）：选中桌面全部图标
    SelectAllDesktop,
    /// Esc：清空盒子/桌面多选（预览未打开时）
    ClearBoxSelection,
    /// 回收站删除完成（成功时 UI 线程清理引用并同步桌面）
    FileRecycled {
        paths: Vec<PathBuf>,
        ok: bool,
        error: Option<String>,
    },
    /// 成员路径存在性探测结果：`deleted` 为已确认删除（卷可用且路径不存在），
    /// `unreachable` 为暂时不可达（盘符卸载/网络不可用），必须保留引用。
    MembersProbed {
        deleted: Vec<String>,
        unreachable: Vec<String>,
        checked: usize,
        elapsed_ms: f64,
    },
    /// 调度器扫描到的到期提醒（UI 线程负责展示、去重与推进周期）。
    RemindersDue(Vec<crate::reminder::scheduler::DueItem>),
    /// 用户点击了到期气泡：打开对应的待办盒。
    ReminderActivated(String),
    /// 启动台后台扫描完成。`detected_us` 仅在开始菜单监听触发时为变更检测时刻。
    LauncherScanned {
        scan: crate::ui::launcher::ScanResult,
        detected_us: Option<u128>,
    },
    /// 开始菜单 Programs 目录发生变化（监听线程已按 800ms 防抖合并）。
    LauncherChanged { detected_us: u128 },
    /// 壁纸快照就绪：低分辨率预模糊底图，盒子文字深浅判定与启动台背景共用。
    WallpaperSample(crate::platform::wallpaper::Snapshot),
    /// 壁纸不可用（纯色桌面/文件缺失/解码失败）：回退到现有主题色。
    WallpaperUnavailable { fingerprint: String },
    /// 系统壁纸发生变化（含幻灯片轮播）：需要重新采样。
    WallpaperChanged,
}

/// 可在任意线程克隆使用的事件发送器；发送后主动唤醒 egui。
#[derive(Clone)]
pub struct EventSink {
    tx: Sender<BgEvent>,
    ctx: egui::Context,
}

impl EventSink {
    pub fn new(ctx: egui::Context) -> (Self, Receiver<BgEvent>) {
        let (tx, rx) = mpsc::channel();
        (Self { tx, ctx }, rx)
    }

    pub fn emit(&self, event: BgEvent) {
        if self.tx.send(event).is_err() {
            return;
        }
        self.ctx.request_repaint();
        // request_repaint 在空闲的 winit 循环里不一定能唤醒窗口；
        // 叠加层还活着时直接标脏一次，保证事件送达后立刻有一帧把它画出来。
        crate::platform::desktop::wake_repaint();
    }

    pub fn raw_sender(&self) -> Sender<BgEvent> {
        self.tx.clone()
    }
}
