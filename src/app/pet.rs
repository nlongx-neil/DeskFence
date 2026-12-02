//! 桌面宠物：独立透明置顶窗口、单图动效、拖动记忆、点击提示与到期气泡。
//!
//! 宠物窗口与叠加层完全解耦：它是独立视口（标题不同），不参与叠加层的看门狗，
//! 因此可以置顶在普通窗口之上；位置始终夹在工作区内，不会压住任务栏。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use egui::{Color32, ColorImage, Pos2, Rect, TextureHandle, Vec2};

use crate::config::{PetAnimMode, PetConfig};
use crate::platform::pet as native;
use crate::platform::PxRect;
use crate::ui::theme;

/// 宠物窗口四周留白（逻辑点）：容纳呼吸/摆动的位移，避免贴边被裁。
const PAD_PT: f32 = 10.0;
/// 拖动判定阈值（物理像素）：小于它算点击。
const DRAG_THRESHOLD_PX: f32 = 4.0;
/// 呼吸周期与幅度。
const BREATH_PERIOD: f32 = 3.2;
const BREATH_AMPLITUDE: f32 = 0.015;
/// 摆动周期与角度（弧度，约 ±1°）。
const SWAY_PERIOD: f32 = 5.0;
const SWAY_RADIANS: f32 = 0.0175;
/// 视线跟随：最大倾斜角约 2.5°、最大位移为宠物高度的 1.5%。
const GAZE_ANGLE_MAX: f32 = 0.0436;
const GAZE_OFFSET_RATIO: f32 = 0.015;
/// 弹簧参数：常态稍软（跟随呼吸/视线带一点回弹）；关动画时更硬，立即回正。
const SPRING_FREQ: f32 = 3.0;
const SPRING_DAMPING: f32 = 0.85;
const SPRING_STIFF_FREQ: f32 = 12.0;
/// 无交互多久后打瞌睡。
const SLEEP_AFTER: Duration = Duration::from_secs(180);
/// 漫游：两次出发的间隔、移动速度（像素/秒）、单次目标的最远距离。
const WANDER_MIN_GAP: f32 = 25.0;
const WANDER_MAX_GAP: f32 = 55.0;
const WANDER_SPEED_PX: f32 = 42.0;
const WANDER_RANGE_PX: f32 = 260.0;
/// 眨眼：每 3–7 秒一次，一次 220ms（闭合快、睁开稍慢）。
const BLINK_SECS: f32 = 0.22;
/// 点击压扁回弹时长。
const SQUASH_SECS: f32 = 0.18;
/// 点击提示语停留。
const SAY_DWELL: Duration = Duration::from_secs(4);
/// 单条到期气泡停留 8 秒；多条合并 12 秒。
const DUE_DWELL: Duration = Duration::from_secs(8);
const DUE_MERGED_DWELL: Duration = Duration::from_secs(12);
/// 两条合并提示之间的最小间隔（避免退出全屏后连刷）。
const RECAP_COOLDOWN: Duration = Duration::from_secs(5 * 60);
/// 气泡队列上限：排队过多时丢弃最早的一条，避免连点把提示堆到几分钟后。
const QUEUE_MAX: usize = 12;
/// 点击提示语卡片的最大高度（pt）：内容超出才截断并给悬浮提示。
const SAY_MAX_H: f32 = 168.0;
/// 到期卡片的最大高度（pt）：超出后按条裁剪，按钮始终保留。
const DUE_MAX_H: f32 = 300.0;
/// 抑制探测节流。
const PROBE_INTERVAL: Duration = Duration::from_millis(500);
/// 锁屏状态轮询间隔：比抑制探测更勤，解锁后尽快把宠物钉回置顶层。
const LOCK_PROBE_INTERVAL: Duration = Duration::from_millis(200);
/// 安静时长（右键菜单固定 1 小时）。
const MUTE_DURATION: Duration = Duration::from_secs(60 * 60);
/// 纹理最长边：原图过大时先缩小，控制显存与解码耗时。
const TEXTURE_MAX: u32 = 512;
/// 单个片段的帧数上限：超过的部分忽略，避免纹理显存失控。
const MAX_FRAMES: usize = 32;
/// 序列帧播放帧率范围（帧/秒）。
const MIN_FPS: u32 = 1;
const MAX_FPS: u32 = 30;
/// 抠图羽化宽度（颜色距离）。
const KEY_FEATHER: u8 = 32;
/// 启用 U2Netp 抠图的最小短边：更小的图（图标/缩略图）放大到 320 后细节失真，
/// 显著性掩码不可信，继续用色键。
const U2NET_MIN_SIDE: u32 = 96;

/// 左/右眼区域（归一化 `[x, y, w, h]`）的列表。
pub(crate) type EyeRects = Vec<[f32; 4]>;

/// 单帧：一份纹理 + 该帧的眼睛参数。
struct PetFrame {
    texture: TextureHandle,
    /// 眼睛区域；`None` 表示这一帧没有可眨眼的位置。
    eye: Option<EyeArt>,
}

/// 一个播放片段。
struct PetClip {
    frames: Vec<PetFrame>,
    /// `true` = 单次播放（播完回 idle），`false` = 循环播放。
    once: bool,
}

/// 已加载的宠物动画：待机片段 + 可选的点击反馈片段。
struct LoadedPet {
    /// 待机片段（至少一帧，循环播放）。
    idle: PetClip,
    /// 点击反馈片段；没有对应素材时为 `None`。
    react: Option<PetClip>,
    /// 瞌睡片段（循环播放）；没有 `sleep/` 素材时为 `None`，退回待机帧并闭眼。
    sleep: Option<PetClip>,
    /// 处理后的单帧像素尺寸（各帧已统一）。
    w: u32,
    h: u32,
    /// 处理后的宽高比（宽 / 高）。
    aspect: f32,
}

/// 宠物动作状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PetState {
    /// 循环播放待机片段。
    #[default]
    Idle,
    /// 点击反馈：单次播放 react 片段，播完回 idle。
    React,
    /// 瞌睡：长时间无交互后进入，闭眼并停止视线跟随，点击唤醒。
    Sleep,
}

/// 眼睛区域的绘制参数（归一化坐标 + 从图里采样的毛色）。
#[derive(Clone)]
pub(crate) struct EyeArt {
    /// 每只眼睛一个眼睑；双眼图通常是两个，侧脸图是一个。
    lids: Vec<EyeLid>,
}

#[derive(Clone)]
struct EyeLid {
    /// 归一化 `[x, y, w, h]`，相对裁边后的纹理。
    rect: [f32; 4],
    /// 睑缘各列毛色（从左到右）。眼睛上方若是白色鼻梁/花纹，会被逐列保留。
    edge: Vec<Color32>,
}

/// 气泡内容。
#[derive(Clone)]
enum BubbleKind {
    /// 点击宠物时的随机提示语。
    Say(String),
    /// 待办到期。
    Due {
        box_id: String,
        items: Vec<DueLine>,
        /// 合并的提醒总数（可能大于 `items.len()`）。
        total: usize,
    },
    /// 抑制/静默结束后的一次性汇总。
    Recap {
        count: usize,
        box_id: Option<String>,
    },
}

impl BubbleKind {
    /// 日志用的类型名。
    fn tag(&self) -> &'static str {
        match self {
            BubbleKind::Say(_) => "say",
            BubbleKind::Due { .. } => "due",
            BubbleKind::Recap { .. } => "recap",
        }
    }
}

#[derive(Clone)]
struct DueLine {
    box_id: String,
    todo_id: String,
    text: String,
}

struct Bubble {
    kind: BubbleKind,
    /// 完整展示时长：排队等待期不计时，出队时才按它设定 `until`。
    dwell: Duration,
    until: Instant,
}

/// 气泡视口的共享状态：延迟视口在自己的回调里绘制，不能借用 `DeskApp`，
/// 因此绘制所需的数据与按钮输出都放在这里。
struct BubblePaint {
    kind: BubbleKind,
    /// 按卡片高度上限排版后的内容（可能已截断）。
    fit: FittedKind,
    pal: theme::Palette,
    /// 输出：指针是否悬停在气泡上（用于顺延停留时间）。
    hovered: bool,
    /// 输出：关闭气泡 / 安静 1 小时 / 稍后提醒 / 打开待办盒子。
    dismiss: bool,
    mute: bool,
    snooze: Vec<DueLine>,
    view_box: Option<String>,
}

struct DragState {
    start_cursor: (i32, i32),
    win_pos: (f32, f32),
    moved: bool,
}

/// 动作脚本文件（TOML）：一组点击时随机播放的动作。
#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(default)]
struct ActionFile {
    actions: Vec<ActionDef>,
}

/// 单个动作：按 `t`（秒）升序的关键帧。
#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(default)]
struct ActionDef {
    name: String,
    keyframes: Vec<Keyframe>,
}

/// 关键帧：缩放为倍率，`angle` 为弧度，`dx`/`dy` 为宠物高度的比例。
#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(default)]
struct Keyframe {
    t: f32,
    scale_x: f32,
    scale_y: f32,
    angle: f32,
    dx: f32,
    dy: f32,
}

impl Default for Keyframe {
    fn default() -> Self {
        Self {
            t: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            angle: 0.0,
            dx: 0.0,
            dy: 0.0,
        }
    }
}

/// 采样出的动作姿态。
#[derive(Clone, Copy, Debug)]
struct ActionPose {
    scale_x: f32,
    scale_y: f32,
    angle: f32,
    dx: f32,
    dy: f32,
    /// 已播到最后一帧，调用方应结束播放。
    finished: bool,
}

/// 在关键帧之间平滑采样；不足两帧视为无效动作。
fn sample_action(action: &ActionDef, elapsed: f32) -> Option<ActionPose> {
    let frames = &action.keyframes;
    if frames.len() < 2 {
        return None;
    }
    let last = *frames.last()?;
    let last_pose = |finished| ActionPose {
        scale_x: last.scale_x,
        scale_y: last.scale_y,
        angle: last.angle,
        dx: last.dx,
        dy: last.dy,
        finished,
    };
    if elapsed >= last.t {
        return Some(last_pose(true));
    }
    let mut prev = frames[0];
    for next in &frames[1..] {
        if elapsed <= next.t {
            let span = (next.t - prev.t).max(1e-4);
            let p = ((elapsed - prev.t) / span).clamp(0.0, 1.0);
            // 平滑进出，避免关键帧处速度突变。
            let p = p * p * (3.0 - 2.0 * p);
            let mix = |a: f32, b: f32| a + (b - a) * p;
            return Some(ActionPose {
                scale_x: mix(prev.scale_x, next.scale_x),
                scale_y: mix(prev.scale_y, next.scale_y),
                angle: mix(prev.angle, next.angle),
                dx: mix(prev.dx, next.dx),
                dy: mix(prev.dy, next.dy),
                finished: false,
            });
        }
        prev = *next;
    }
    Some(last_pose(true))
}

/// 单个变换通道的阻尼弹簧（半隐式欧拉积分）。
///
/// 目标由呼吸/摆动/压扁/视线/动作脚本合成，弹簧负责把突变抹平，避免身体瞬移。
#[derive(Clone, Copy, Debug, Default)]
struct Spring {
    value: f32,
    vel: f32,
}

impl Spring {
    fn new(value: f32) -> Self {
        Self { value, vel: 0.0 }
    }

    /// 推进到 `target`：`freq` 为固有频率（Hz），`damping` 1 附近接近临界阻尼。
    fn step(&mut self, target: f32, dt: f32, freq: f32, damping: f32) -> f32 {
        if !dt.is_finite() || dt <= 0.0 {
            return self.value;
        }
        // 卡顿/挂起后的超大步长会让弹簧发散，这里按 50ms 截断。
        let dt = dt.min(0.05);
        let w = freq.max(0.001) * std::f32::consts::TAU;
        let accel = w * w * (target - self.value) - 2.0 * damping * w * self.vel;
        self.vel += accel * dt;
        self.value += self.vel * dt;
        if !self.value.is_finite() || !self.vel.is_finite() {
            self.value = target;
            self.vel = 0.0;
        }
        self.value
    }
}

/// 宠物运行时状态（跨帧保存；与配置分离，避免每帧写盘）。
#[derive(Default)]
pub(super) struct PetRuntime {
    loaded: Option<LoadedPet>,
    /// 已加载图片的签名（路径 + mtime + 影响像素的处理参数）。
    load_sig: Option<String>,
    /// 加载失败的签名：同一份坏图只记一次日志。
    load_failed: Option<String>,
    /// 最近一次绘制时的窗口物理尺寸。
    window_px: Vec2,
    /// 窗口左上角（物理像素）。
    pos: Option<(f32, f32)>,
    /// 宠物视口的实际缩放（points → px）。
    pp: f32,
    /// 只在首次绘制/换图后记录一次尺寸日志。
    logged_metrics: bool,
    anim_start: Option<Instant>,
    /// 当前动作状态与进入 React 的时刻。
    state: PetState,
    react_start: Option<Instant>,
    drag: Option<DragState>,
    bubble: Option<Bubble>,
    /// 待播放的气泡队列：当前气泡结束后依次播放，新内容不会顶掉旧内容。
    queue: VecDeque<Bubble>,
    /// 未读积压：锁屏/安静/抑制/合并冷却期间漏掉的到期提醒数。
    unread: usize,
    unread_box: Option<String>,
    menu_open: bool,
    menu_lbtn_prev: bool,
    /// 提示语轮换游标：每次点击取当前下标再前进，一轮走完才回到开头。
    line_cursor: usize,
    squash_at: Option<Instant>,
    /// 安静截止时刻。
    muted_until: Option<Instant>,
    /// 上次合并提示的时刻（冷却用）。
    last_recap: Option<Instant>,
    /// 抑制探测节流。
    last_probe: Option<Instant>,
    suppressed: bool,
    /// 抑制开始/结束只在变化时记日志。
    suppress_logged: bool,
    /// 会话是否处于锁屏：锁屏期间暂停宠物绘制，解锁后做一次恢复。
    locked: bool,
    /// 锁屏状态轮询时间（与抑制探测同样 500ms 节流）。
    last_lock_probe: Option<Instant>,
    /// 变换弹簧：缩放 x/y、旋转角、位移 x/y。
    spring_sx: Spring,
    spring_sy: Spring,
    spring_angle: Spring,
    spring_off_x: Spring,
    spring_off_y: Spring,
    /// 上一帧时刻：用来算弹簧步长；`None` 表示弹簧需要复位。
    last_tick: Option<Instant>,
    /// 最近一次与宠物交互（点击/拖动）的时刻，用于瞌睡判定。
    last_active: Option<Instant>,
    /// 漫游目标与下一段出发时刻。
    wander_target: Option<(f32, f32)>,
    next_wander: Option<Instant>,
    /// 动作脚本（TOML）及其签名/失败签名。
    script: Option<Vec<ActionDef>>,
    script_sig: Option<String>,
    script_failed: Option<String>,
    /// 正在播放的动作：开始时刻 + 动作下标。
    action_play: Option<(Instant, usize)>,
}

impl PetRuntime {
    pub(super) fn available(&self) -> bool {
        self.loaded.is_some()
    }

    pub(super) fn window_exists(&self) -> bool {
        native::pet_hwnd().is_some()
    }

    pub(super) fn muted(&self, now: Instant) -> bool {
        self.muted_until.is_some_and(|until| now < until)
    }

    /// 配置里的图片/抠图参数变化后强制重新解码。
    pub(super) fn reset_load(&mut self) {
        self.loaded = None;
        self.load_sig = None;
        self.load_failed = None;
        self.window_px = Vec2::ZERO;
        self.logged_metrics = false;
    }

    /// 清除拖动记录，下次回到默认位置。
    pub(super) fn reset_position(&mut self) {
        self.pos = None;
        self.drag = None;
    }

    /// 把 (盒 id, 待办 id, 文本) 转成气泡项并入队。
    pub(super) fn push_due_items(&mut self, items: &[(String, String, String)], now: Instant) {
        let due: Vec<DueLine> = items
            .iter()
            .map(|(box_id, todo_id, text)| DueLine {
                box_id: box_id.clone(),
                todo_id: todo_id.clone(),
                text: text.clone(),
            })
            .collect();
        self.push_due(due, items.len(), now);
    }

    fn hide(&mut self) {
        if self.unread > 0 {
            log::info!("宠物隐藏：丢弃 {} 项未读提醒", self.unread);
        }
        self.bubble = None;
        self.queue.clear();
        self.menu_open = false;
        self.drag = None;
        self.unread = 0;
        self.unread_box = None;
        self.state = PetState::Idle;
        self.react_start = None;
        // 下次重新显示时从静止姿态开始，不要把隐藏前的弹簧速度带回来。
        self.last_tick = None;
        self.last_active = None;
        self.wander_target = None;
        self.next_wander = None;
        self.action_play = None;
    }

    /// 弹簧复位：缩放回 1，倾斜/位移回 0。
    fn reset_springs(&mut self) {
        self.spring_sx = Spring::new(1.0);
        self.spring_sy = Spring::new(1.0);
        self.spring_angle = Spring::new(0.0);
        self.spring_off_x = Spring::new(0.0);
        self.spring_off_y = Spring::new(0.0);
    }

    /// 推进帧时钟并返回本帧步长（秒，上限 50ms）；首帧/刚复位返回 0。
    fn tick(&mut self, now: Instant) -> f32 {
        let dt = match self.last_tick {
            Some(last) => now
                .saturating_duration_since(last)
                .as_secs_f32()
                .clamp(0.0, 0.05),
            None => {
                self.reset_springs();
                0.0
            }
        };
        self.last_tick = Some(now);
        // 首次显示时把交互时钟对齐到现在，避免一出现就打瞌睡。
        self.last_active.get_or_insert(now);
        dt
    }

    /// 是否该进入瞌睡：长时间没有点击/拖动。
    fn sleep_due(&self, now: Instant) -> bool {
        self.last_active
            .is_some_and(|at| now.saturating_duration_since(at) >= SLEEP_AFTER)
    }

    /// 唤醒：重置交互时钟并退出瞌睡。
    fn wake(&mut self, now: Instant) {
        self.last_active = Some(now);
        if self.state == PetState::Sleep {
            self.state = PetState::Idle;
        }
    }

    /// 动作脚本加载：路径或 mtime 变化时重读；坏文件只警告一次。
    fn ensure_script(&mut self, cfg: &PetConfig) {
        let text = cfg.actions.trim();
        let sig = (!text.is_empty()).then(|| file_stamp(Path::new(text)));
        if self.script_sig == sig {
            return;
        }
        let Some(sig) = sig else {
            self.script = None;
            self.script_sig = None;
            self.script_failed = None;
            return;
        };
        if self.script_failed.as_deref() == Some(sig.as_str()) {
            return;
        }
        let path = Path::new(text);
        let parsed = std::fs::read_to_string(path)
            .map_err(|e| crate::i18n::trf("读取失败：{}", &[&e]))
            .and_then(|body| {
                toml::from_str::<ActionFile>(&body)
                    .map_err(|e| crate::i18n::trf("解析失败：{}", &[&e]))
            });
        match parsed {
            Ok(mut file) => {
                for action in &mut file.actions {
                    action.keyframes.sort_by(|a, b| a.t.total_cmp(&b.t));
                }
                let actions: Vec<ActionDef> = file
                    .actions
                    .into_iter()
                    .filter(|a| a.keyframes.len() >= 2)
                    .collect();
                log::info!("宠物动作脚本已加载：{} 个动作", actions.len());
                self.script = (!actions.is_empty()).then_some(actions);
                self.script_sig = Some(sig);
                self.script_failed = None;
            }
            Err(e) => {
                log::warn!("宠物动作脚本不可用（{}）：{e}", path.display());
                self.script = None;
                self.script_sig = Some(sig.clone());
                self.script_failed = Some(sig);
            }
        }
    }

    /// 采样当前动作，把 `dx`/`dy` 从高度比例换算成点；播完自动结束。
    fn action_pose(&mut self, now: Instant, height_pt: f32) -> Option<ActionPose> {
        let (start, idx) = self.action_play?;
        let action = self.script.as_ref()?.get(idx)?;
        let elapsed = now.saturating_duration_since(start).as_secs_f32();
        let pose = sample_action(action, elapsed)?;
        if pose.finished {
            self.action_play = None;
            return None;
        }
        Some(ActionPose {
            dx: pose.dx * height_pt,
            dy: pose.dy * height_pt,
            ..pose
        })
    }

    /// 漫游一步：到期后挑一个新目标，再按固定速度逐帧靠近。
    fn wander_step(
        &mut self,
        now: Instant,
        dt: f32,
        size: Vec2,
        areas: &[PxRect],
        primary: PxRect,
    ) {
        if dt <= 0.0 {
            return;
        }
        let Some(mut cur) = self.pos else {
            return;
        };
        if self.wander_target.is_none() {
            let due = self
                .next_wander
                .get_or_insert(now + Duration::from_secs_f32(wander_gap(random_seed())));
            if now < *due {
                return;
            }
            let seed = random_seed();
            let target = (
                cur.0 + (rand01(seed) * 2.0 - 1.0) * WANDER_RANGE_PX,
                cur.1 + (rand01(seed ^ 0x9E37_79B9_7F4A_7C15) * 2.0 - 1.0) * WANDER_RANGE_PX * 0.6,
            );
            self.wander_target = Some(clamp_to_areas(target, size, areas, primary));
        }
        let Some(target) = self.wander_target else {
            return;
        };
        let (next, arrived) = wander_advance(cur, target, WANDER_SPEED_PX * dt);
        cur = clamp_to_areas(next, size, areas, primary);
        self.pos = Some(cur);
        if let Some(hwnd) = native::pet_hwnd() {
            native::move_window(hwnd, cur.0, cur.1);
        }
        if arrived {
            self.wander_target = None;
            self.next_wander = Some(now + Duration::from_secs_f32(wander_gap(random_seed())));
        }
    }

    /// 按素材签名加载动效；输入文件与处理参数不变时是空操作。
    fn ensure_loaded(&mut self, ctx: &egui::Context, cfg: &PetConfig) {
        let Some(source) = resolve_source(cfg) else {
            self.loaded = None;
            self.load_sig = None;
            return;
        };
        let sig = source_signature(&source, cfg);
        if self.load_sig.as_deref() == Some(sig.as_str()) {
            return;
        }
        if self.load_failed.as_deref() == Some(sig.as_str()) {
            return;
        }
        match load_pet(ctx, &source, cfg) {
            Ok(loaded) => {
                log::info!(
                    "桌面宠物已加载：{}（{}x{}，待机 {} 帧，点击反馈 {} 帧）",
                    source.describe(),
                    loaded.w,
                    loaded.h,
                    loaded.idle.frames.len(),
                    loaded.react.as_ref().map_or(0, |c| c.frames.len())
                );
                self.loaded = Some(loaded);
                self.load_sig = Some(sig);
                self.load_failed = None;
                self.window_px = Vec2::ZERO;
                self.logged_metrics = false;
                self.state = PetState::Idle;
                self.react_start = None;
            }
            Err(e) => {
                log::warn!("桌面宠物素材加载失败（{}）：{e}", source.describe());
                // 序列帧/sheet 坏掉时回退单图，避免整只宠物消失。
                let fallback = single_image(cfg)
                    .filter(|path| !matches!(&source, PetSource::Single(cur) if cur == path));
                let mut loaded = None;
                if let Some(path) = fallback {
                    match load_pet(ctx, &PetSource::Single(path.clone()), cfg) {
                        Ok(pet) => {
                            log::info!("桌面宠物回退单图：{}", path.display());
                            loaded = Some(pet);
                        }
                        Err(fallback_err) => {
                            log::warn!("桌面宠物回退单图也失败：{fallback_err}");
                        }
                    }
                }
                self.loaded = loaded;
                self.load_sig = Some(sig.clone());
                self.load_failed = Some(sig);
                self.window_px = Vec2::ZERO;
                self.logged_metrics = false;
                self.state = PetState::Idle;
                self.react_start = None;
            }
        }
    }

    /// 首次摆放：配置里有拖动记录就沿用，否则落在主屏右下角。
    fn ensure_pos(
        &mut self,
        cfg: &PetConfig,
        size: Vec2,
        areas: &[PxRect],
        primary: PxRect,
    ) -> (f32, f32) {
        let raw = match (cfg.x, cfg.y) {
            (Some(x), Some(y)) => (x, y),
            _ => self.pos.unwrap_or_else(|| {
                (
                    primary.right() as f32 - size.x - 48.0,
                    primary.bottom() as f32 - size.y - 48.0,
                )
            }),
        };
        let clamped = clamp_to_areas(raw, size, areas, primary);
        self.pos = Some(clamped);
        clamped
    }

    /// 点击：唤醒、进入 React（有反馈片段时），并随机换一条提示语，不连续重复。
    fn on_click(&mut self, lines: &[String], now: Instant, has_react: bool) {
        self.wake(now);
        self.squash_at = Some(now);
        if has_react {
            self.state = PetState::React;
            self.react_start = Some(now);
        }
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as usize)
            .unwrap_or(0);
        // 动作脚本：随机挑一个，与提示语共用随机源。
        if let Some(script) = self.script.as_ref().filter(|s| !s.is_empty()) {
            self.action_play = Some((now, seed % script.len()));
        }
        let Some(idx) = self.next_line(lines) else {
            return;
        };
        if let Some(line) = lines.get(idx) {
            let text = line.trim();
            if self
                .bubble
                .as_ref()
                .is_some_and(|b| matches!(b.kind, BubbleKind::Due { .. }))
            {
                // 到期提醒优先：提示语排在它后面播。
                self.enqueue(BubbleKind::Say(text.to_string()), SAY_DWELL, now);
            } else {
                // 点击必须立刻看到新提示语：直接打断当前提示语气泡。
                self.bubble = Some(Bubble {
                    kind: BubbleKind::Say(text.to_string()),
                    dwell: SAY_DWELL,
                    until: now + SAY_DWELL,
                });
                // 之前排队的提示语已被这次点击取代，只保留到期提醒。
                self.queue.retain(|b| !matches!(b.kind, BubbleKind::Say(_)));
            }
        }
    }

    /// 取下一句提示语下标：按顺序轮换，跳过空行；一轮走完才回到开头。
    ///
    /// 早期是随机抽取，可能连续两次抽到同一条，看起来像"点了没反应"。
    fn next_line(&mut self, lines: &[String]) -> Option<usize> {
        let n = lines.len();
        if n == 0 {
            return None;
        }
        if self.line_cursor >= n {
            self.line_cursor = 0;
        }
        for _ in 0..n {
            let idx = self.line_cursor;
            self.line_cursor = (idx + 1) % n;
            if !lines[idx].trim().is_empty() {
                return Some(idx);
            }
        }
        None
    }

    /// 入队一条气泡；排队过多时丢弃最早的一条。
    fn enqueue(&mut self, kind: BubbleKind, dwell: Duration, now: Instant) {
        while self.queue.len() >= QUEUE_MAX {
            if let Some(dropped) = self.queue.pop_front() {
                log::info!("气泡队列已满，丢弃最早的一条：{:?}", dropped.kind.tag());
            }
        }
        self.queue.push_back(Bubble {
            kind,
            dwell,
            until: now + dwell,
        });
    }

    /// 到期提醒并入当前气泡或队尾的到期卡片；两者都没有时入队。
    ///
    /// 锁屏/安静/抑制期间不进队，而是计入未读积压，恢复后统一汇总。
    fn push_due(&mut self, items: Vec<DueLine>, total: usize, now: Instant) {
        if self.blocked(now) {
            let box_id = items
                .iter()
                .find_map(|i| (!i.box_id.is_empty()).then(|| i.box_id.clone()))
                .unwrap_or_default();
            self.add_unread(total, box_id);
            return;
        }
        if Self::merge_due_into(self.bubble.as_mut(), &items, total, now) {
            return;
        }
        if Self::merge_due_into(self.queue.back_mut(), &items, total, now) {
            return;
        }
        let box_id = items
            .iter()
            .find_map(|i| (!i.box_id.is_empty()).then(|| i.box_id.clone()))
            .unwrap_or_default();
        let dwell = if total > 1 {
            DUE_MERGED_DWELL
        } else {
            DUE_DWELL
        };
        self.enqueue(
            BubbleKind::Due {
                box_id,
                items,
                total,
            },
            dwell,
            now,
        );
    }

    /// 把新到期项合并进一张到期卡片：明细最多 3 条，其余只累计总数。
    fn merge_due_into(
        target: Option<&mut Bubble>,
        items: &[DueLine],
        total: usize,
        now: Instant,
    ) -> bool {
        let Some(Bubble {
            kind:
                BubbleKind::Due {
                    items: cur,
                    total: cur_total,
                    ..
                },
            dwell,
            until,
        }) = target
        else {
            return false;
        };
        for item in items {
            if cur.len() < 3 {
                cur.push(item.clone());
            }
        }
        *cur_total = (*cur_total + items.len()).max(total);
        *dwell = DUE_MERGED_DWELL;
        *until = now + DUE_MERGED_DWELL;
        true
    }

    /// 计入未读积压（锁屏/安静/抑制/合并冷却期间漏掉的到期提醒）。
    pub(super) fn add_unread(&mut self, count: usize, box_id: String) {
        self.unread += count;
        if self.unread_box.is_none() && !box_id.is_empty() {
            self.unread_box = Some(box_id);
        }
    }

    /// 阻塞期间：到期卡片转入未读积压并丢弃；其它类型原样返回（继续排队）。
    fn absorb_due(&mut self, b: Bubble) -> Option<Bubble> {
        if let BubbleKind::Due { box_id, total, .. } = &b.kind {
            let (box_id, total) = (box_id.clone(), *total);
            self.add_unread(total, box_id);
            None
        } else {
            Some(b)
        }
    }

    /// 当前是否完全不展示气泡。
    pub(super) fn blocked(&self, now: Instant) -> bool {
        self.locked || self.muted(now) || self.suppressed
    }

    /// 气泡生命周期：到点出队下一条；阻塞期间把在播/排队的到期卡片转为未读积压；
    /// 解除阻塞后补一次汇总（合并冷却内先攒着，冷却结束再补）。
    pub(super) fn tick_bubbles(&mut self, now: Instant) {
        if self.blocked(now) {
            if let Some(b) = self.bubble.take() {
                let _ = self.absorb_due(b);
            }
            let mut rest = VecDeque::new();
            while let Some(b) = self.queue.pop_front() {
                if let Some(b) = self.absorb_due(b) {
                    rest.push_back(b);
                }
            }
            self.queue = rest;
            return;
        }

        // 解除阻塞后补一次汇总（先入队，再由本轮出队立刻展示）。
        if self.unread > 0 && recap_allowed(self.last_recap, now) {
            let count = std::mem::take(&mut self.unread);
            let box_id = self.unread_box.take();
            log::info!("宠物恢复：合并提示期间 {count} 项到期提醒");
            self.last_recap = Some(now);
            self.enqueue(BubbleKind::Recap { count, box_id }, DUE_MERGED_DWELL, now);
        }

        // 当前气泡到期就出队下一条，并重新计时。
        let expired = self.bubble.as_ref().is_some_and(|b| now >= b.until);
        if expired {
            self.bubble = None;
        }
        if self.bubble.is_none() {
            if let Some(mut next) = self.queue.pop_front() {
                next.until = now + next.dwell;
                self.bubble = Some(next);
            }
        }
    }

    /// 抑制探测（500ms 节流）；返回当前是否被抑制。
    fn probe_suppression(&mut self, now: Instant) -> bool {
        if self
            .last_probe
            .is_none_or(|last| now.duration_since(last) >= PROBE_INTERVAL)
        {
            self.last_probe = Some(now);
            let hit = native::suppression();
            self.suppressed = hit.is_some();
            match (&hit, self.suppress_logged) {
                (Some(s), false) => {
                    log::info!("宠物提示被抑制：{}", s.describe());
                    self.suppress_logged = true;
                }
                (None, true) => {
                    log::info!("宠物提示抑制解除");
                    self.suppress_logged = false;
                }
                _ => {}
            }
        }
        self.suppressed
    }

    /// 会话锁屏状态探测（200ms 节流）。
    ///
    /// 锁屏时收起提示并把宠物降回普通层级（由锁屏画面盖住，避免与锁屏抢层级导致
    /// 若隐若现）；解锁的那一刻做一次恢复：复位弹簧、重钉窗口层级并立刻重绘。
    fn probe_session_lock(&mut self, now: Instant, ctx: &egui::Context) {
        if self
            .last_lock_probe
            .is_none_or(|last| now.duration_since(last) >= LOCK_PROBE_INTERVAL)
        {
            self.last_lock_probe = Some(now);
            let locked = native::session_locked();
            if locked == self.locked {
                return;
            }
            self.locked = locked;
            if locked {
                log::info!("检测到锁屏：收起宠物提示并退出置顶层");
                // 正在展示/排队的到期卡片由 tick_bubbles 转入未读积压，解锁后补汇总。
                self.menu_open = false;
                self.drag = None;
                native::set_pin_paused(true);
            } else {
                log::info!("锁屏已解除：恢复宠物绘制");
                native::set_pin_paused(false);
                self.recover_after_resume(ctx);
            }
        }
    }

    /// 解锁/睡眠唤醒后的恢复：复位弹簧、重钉窗口层级，并请求立刻重绘，
    /// 避免宠物停留在旧帧或被其它置顶窗口压在后面。
    pub(super) fn recover_after_resume(&mut self, ctx: &egui::Context) {
        self.last_tick = None;
        self.reset_springs();
        if self.locked {
            // 仍在锁屏（例如睡眠恢复后还没解锁）：继续保持普通层级，别盖到锁屏上。
            native::set_pin_paused(true);
        } else {
            native::recover_pet_window();
        }
        ctx.request_repaint();
    }
}

/// 配置解析出的像素来源。
enum PetSource {
    /// 单图（作为一帧的待机片段）。
    Single(PathBuf),
    /// 序列帧目录：`idle` 按文件名自然序循环，`react` 为点击反馈、`sleep` 为瞌睡（可为空）。
    Frames {
        idle: Vec<PathBuf>,
        react: Vec<PathBuf>,
        sleep: Vec<PathBuf>,
    },
    /// sprite sheet 与切格尺寸（0 表示按图片尺寸自动推断）。
    Sheet {
        path: PathBuf,
        frame_w: u32,
        frame_h: u32,
    },
}

impl PetSource {
    /// 日志里用的简短描述。
    fn describe(&self) -> String {
        match self {
            PetSource::Single(path) => path.display().to_string(),
            PetSource::Frames { idle, react, .. } => {
                format!("序列帧 {} 帧 + 点击反馈 {} 帧", idle.len(), react.len())
            }
            PetSource::Sheet { path, .. } => format!("sprite sheet {}", path.display()),
        }
    }
}

fn single_image(cfg: &PetConfig) -> Option<PathBuf> {
    let text = cfg.image.trim();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

/// 按 `anim` 选择像素来源；`Auto` 依次尝试序列帧 → sheet → 单图。
fn resolve_source(cfg: &PetConfig) -> Option<PetSource> {
    let frames = || {
        let dir = cfg.frames_dir.trim();
        if dir.is_empty() {
            return None;
        }
        let dir = Path::new(dir);
        let idle = image_files(dir);
        if idle.is_empty() {
            return None;
        }
        Some(PetSource::Frames {
            idle,
            react: image_files(&dir.join("react")),
            sleep: image_files(&dir.join("sleep")),
        })
    };
    let sheet = || {
        let text = cfg.sheet.trim();
        if text.is_empty() {
            return None;
        }
        let path = PathBuf::from(text);
        path.is_file().then_some(PetSource::Sheet {
            path,
            frame_w: cfg.frame_w,
            frame_h: cfg.frame_h,
        })
    };
    match cfg.anim {
        PetAnimMode::Single => single_image(cfg).map(PetSource::Single),
        PetAnimMode::Frames => frames(),
        PetAnimMode::Sheet => sheet(),
        PetAnimMode::Auto => frames()
            .or_else(sheet)
            .or_else(|| single_image(cfg).map(PetSource::Single)),
    }
}

/// 目录下的图片文件（PNG/JPG），按文件名自然序排列；超过 [`MAX_FRAMES`] 的部分忽略。
fn image_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_image_path(path))
        .collect();
    files.sort_by(|a, b| natural_cmp(&file_label(a), &file_label(b)));
    files.truncate(MAX_FRAMES);
    files
}

fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg"))
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// 文件名自然排序：连续数字段按数值比较（`frame2` 排在 `frame10` 之前）。
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let si = i;
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            let sj = j;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let na: String = a[si..i].iter().collect();
            let nb: String = b[sj..j].iter().collect();
            let na = na.trim_start_matches('0');
            let nb = nb.trim_start_matches('0');
            let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let la = a[i].to_ascii_lowercase();
            let lb = b[j].to_ascii_lowercase();
            if la != lb {
                return la.cmp(&lb);
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

/// 文件戳：路径 + mtime + 长度，用于判断素材是否变化。
fn file_stamp(path: &Path) -> String {
    let meta = std::fs::metadata(path).ok();
    let mtime = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let len = meta.map(|m| m.len()).unwrap_or(0);
    format!("{}|{mtime}|{len}", path.display())
}

/// 像素处理签名（路径 + mtime + 抠图参数），供设置页预览缓存复用。
pub(crate) fn pixel_signature(path: &Path, cfg: &PetConfig) -> String {
    let meta = std::fs::metadata(path).ok();
    let mtime = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let len = meta.map(|m| m.len()).unwrap_or(0);
    format!(
        "{}|{mtime}|{len}|{}|{}",
        path.display(),
        cfg.remove_bg,
        cfg.bg_tolerance
    )
}

/// 素材签名：所有输入文件 + 影响像素的参数（不含帧率与显示尺寸）。
fn source_signature(source: &PetSource, cfg: &PetConfig) -> String {
    let mut sig = match source {
        PetSource::Single(path) => file_stamp(path),
        PetSource::Frames { idle, react, sleep } => {
            let mut parts: Vec<String> = idle.iter().map(|p| file_stamp(p)).collect();
            parts.push("react".into());
            parts.extend(react.iter().map(|p| file_stamp(p)));
            parts.push("sleep".into());
            parts.extend(sleep.iter().map(|p| file_stamp(p)));
            parts.join(";")
        }
        PetSource::Sheet {
            path,
            frame_w,
            frame_h,
        } => format!("{}|{frame_w}x{frame_h}", file_stamp(path)),
    };
    sig.push_str(&format!(
        "|{}|{}|{:?}|{:?}|{}",
        cfg.remove_bg, cfg.bg_tolerance, cfg.eye_rect, cfg.eye_rects, cfg.blink_auto
    ));
    sig
}

/// 解码 → 预缩 → 抠背 → 裁边 → 缩到纹理尺寸。
fn process_pixels(path: &Path, cfg: &PetConfig) -> Result<(image::RgbaImage, bool), String> {
    let mut img = image::open(path)
        .map_err(|e| crate::i18n::trf("解码失败：{}", &[&e]))?
        .to_rgba8();
    // 超大图片先缩到可显示尺寸，再做抠图/裁边，避免 4K 图逐像素扫描拖慢首帧。
    if img.width().max(img.height()) > TEXTURE_MAX * 2 {
        img = fit_for_texture(img, TEXTURE_MAX * 2);
    }
    let keyed = if cfg.remove_bg {
        key_background(&mut img, cfg.bg_tolerance, KEY_FEATHER)
    } else {
        false
    };
    let mut cropped = crop_alpha(&img)
        .ok_or_else(|| crate::i18n::tr("图片全透明（抠图后没有可见像素）").to_string())?;
    trim_faint_alpha(&mut cropped);
    Ok((fit_for_texture(cropped, TEXTURE_MAX), keyed))
}

/// 解码一帧：预缩 → 抠背景。
fn decode_frame(path: &Path, cfg: &PetConfig) -> Result<image::RgbaImage, String> {
    let mut img = image::open(path)
        .map_err(|e| crate::i18n::trf("{} 解码失败：{}", &[&path.display(), &e]))?
        .to_rgba8();
    // 超大图片先缩到可显示尺寸，再做抠图，避免 4K 图逐像素扫描拖慢首帧。
    if img.width().max(img.height()) > TEXTURE_MAX * 2 {
        img = fit_for_texture(img, TEXTURE_MAX * 2);
    }
    if cfg.remove_bg {
        key_background(&mut img, cfg.bg_tolerance, KEY_FEATHER);
    }
    Ok(img)
}

fn decode_frames(paths: &[PathBuf], cfg: &PetConfig) -> Result<Vec<image::RgbaImage>, String> {
    paths.iter().map(|path| decode_frame(path, cfg)).collect()
}

/// 把一组帧统一画布、按并集裁边、缩到纹理尺寸。
///
/// 逐帧单独裁边会让宠物在播放时上下抖动；这里按所有帧可见区域的并集裁一次，
/// 每帧共用同一个裁剪矩形与缩放比例。
fn prepare_frames(frames: Vec<image::RgbaImage>) -> Result<Vec<image::RgbaImage>, String> {
    if frames.is_empty() {
        return Err(crate::i18n::tr("没有可用帧").into());
    }
    let (cw, ch) = frames.iter().fold((0u32, 0u32), |(w, h), frame| {
        (w.max(frame.width()), h.max(frame.height()))
    });
    let frames: Vec<_> = frames
        .into_iter()
        .map(|frame| pad_centered(frame, cw, ch))
        .collect();
    let mut union: Option<(u32, u32, u32, u32)> = None;
    for frame in &frames {
        let Some(bbox) = alpha_bbox(frame) else {
            continue;
        };
        union = Some(match union {
            Some((x0, y0, x1, y1)) => (
                x0.min(bbox.0),
                y0.min(bbox.1),
                x1.max(bbox.2),
                y1.max(bbox.3),
            ),
            None => bbox,
        });
    }
    let Some((x0, y0, x1, y1)) = union else {
        return Err(crate::i18n::tr("图片全透明（抠图后没有可见像素）").into());
    };
    let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
    let scale = (TEXTURE_MAX as f32 / bw.max(bh) as f32).min(1.0);
    let tw = ((bw as f32 * scale).round() as u32).max(1);
    let th = ((bh as f32 * scale).round() as u32).max(1);
    Ok(frames
        .into_iter()
        .map(|frame| {
            let mut cropped = image::imageops::crop_imm(&frame, x0, y0, bw, bh).to_image();
            trim_faint_alpha(&mut cropped);
            if (tw, th) == (bw, bh) {
                cropped
            } else {
                image::imageops::resize(&cropped, tw, th, image::imageops::FilterType::Lanczos3)
            }
        })
        .collect())
}

/// 清掉极淡的半透明残留（草叶尖、细树枝、JPEG 残影）。
///
/// 抠图羽化会给主体边缘留 1px 渐变，也会把细碎的背景残留成一层几乎看不见的
/// “灰纱”。裁边已经完成，这里再清掉 alpha 很低的像素，不会改变画布尺寸与
/// 眼睛坐标，只会让宠物边缘更干净。
fn trim_faint_alpha(img: &mut image::RgbaImage) {
    for px in img.pixels_mut() {
        if px.0[3] < 90 {
            px.0 = [0, 0, 0, 0];
        }
    }
}

/// 把帧居中贴到统一画布上（尺寸已一致时原样返回）。
fn pad_centered(img: image::RgbaImage, w: u32, h: u32) -> image::RgbaImage {
    if img.dimensions() == (w, h) {
        return img;
    }
    let mut canvas = image::RgbaImage::new(w, h);
    let x = ((w - img.width()) / 2) as i64;
    let y = ((h - img.height()) / 2) as i64;
    image::imageops::overlay(&mut canvas, &img, x, y);
    canvas
}

/// 解析 sheet 的单帧尺寸：两者都为 0 时按正方形帧、整图一行切；只给一个值时另一边取同值。
fn sheet_frame_size(w: u32, h: u32, frame_w: u32, frame_h: u32) -> (u32, u32) {
    let fw = match (frame_w, frame_h) {
        (0, 0) => w.min(h),
        (0, fh) => fh,
        (fw, _) => fw,
    };
    let fh = if frame_h == 0 { fw } else { frame_h };
    (fw.max(1).min(w.max(1)), fh.max(1).min(h.max(1)))
}

/// 按单帧尺寸切 sprite sheet（行优先，忽略右侧/底部不足一格的余量）。
fn slice_sheet(img: &image::RgbaImage, frame_w: u32, frame_h: u32) -> Vec<image::RgbaImage> {
    let (w, h) = img.dimensions();
    let (fw, fh) = sheet_frame_size(w, h, frame_w, frame_h);
    let cols = (w / fw).max(1);
    let rows = (h / fh).max(1);
    let mut out = Vec::new();
    for row in 0..rows {
        for col in 0..cols {
            if out.len() >= MAX_FRAMES {
                return out;
            }
            out.push(image::imageops::crop_imm(img, col * fw, row * fh, fw, fh).to_image());
        }
    }
    out
}

/// 把一组已处理的帧转成纹理片段。
///
/// 眼睛定位做多帧投票：单帧的眉毛/鼻影偶尔会被误判成眼睛，取各帧结果中出现最多、
/// 位置一致的一组坐标；与投票结果偏差过大的帧退回投票坐标。
fn build_clip(
    ctx: &egui::Context,
    frames: Vec<image::RgbaImage>,
    once: bool,
    cfg: &PetConfig,
    tag: &str,
) -> PetClip {
    let detections: Vec<Option<EyeRects>> = frames.iter().map(auto_eye_rects).collect();
    let voted = vote_eye_detections(&detections);
    let mut out = Vec::with_capacity(frames.len());
    for (i, img) in frames.into_iter().enumerate() {
        let own = detections[i].as_ref();
        let auto = match (&voted, own) {
            (Some(v), Some(o)) if eyes_compatible(o, v) => Some(o.clone()),
            (Some(v), _) => Some(v.clone()),
            (None, Some(o)) => Some(o.clone()),
            (None, None) => None,
        };
        let eye = resolve_eye(&img, cfg, auto);
        let (w, h) = img.dimensions();
        let color = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], img.as_raw());
        let texture = ctx.load_texture(
            format!("deskneat-pet-{tag}-{i}"),
            color,
            egui::TextureOptions::LINEAR,
        );
        out.push(PetFrame { texture, eye });
    }
    PetClip { frames: out, once }
}

/// 两组眼睛坐标是否一致（左右顺序相同、对应中心足够接近）。
fn eyes_compatible(a: &EyeRects, b: &EyeRects) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(r, s)| {
            let dx = (r[0] + r[2] * 0.5) - (s[0] + s[2] * 0.5);
            let dy = (r[1] + r[3] * 0.5) - (s[1] + s[3] * 0.5);
            (dx * dx + dy * dy).sqrt() <= 0.12
        })
}

/// 多帧投票：取出现最多的一组眼睛数量，要求至少覆盖一半帧；
/// 再按中心距离剔除离群帧后取平均坐标。结果不稳定时返回 `None`。
fn vote_eye_detections(dets: &[Option<EyeRects>]) -> Option<EyeRects> {
    let total = dets.len();
    if total == 0 {
        return None;
    }
    let mut one: Vec<&EyeRects> = Vec::new();
    let mut two: Vec<&EyeRects> = Vec::new();
    for det in dets.iter().flatten() {
        match det.len() {
            1 => one.push(det),
            2 => two.push(det),
            _ => {}
        }
    }
    let pick = if two.len() >= one.len() && two.len() * 2 >= total {
        2
    } else if one.len() * 2 >= total {
        1
    } else {
        return None;
    };
    let group: Vec<&EyeRects> = if pick == 2 { two } else { one };
    // 先粗平均，再剔除中心偏离过大的检测（被误判的眉毛/背景块）。
    let avg = |group: &[&EyeRects]| -> EyeRects {
        let mut out = vec![[0.0f32; 4]; pick];
        for det in group {
            for (i, r) in det.iter().enumerate().take(pick) {
                for (o, v) in out[i].iter_mut().zip(r.iter()) {
                    *o += v;
                }
            }
        }
        let n = group.len().max(1) as f32;
        for r in &mut out {
            for v in r.iter_mut() {
                *v /= n;
            }
        }
        out
    };
    let rough = avg(&group);
    let kept: Vec<&EyeRects> = group
        .iter()
        .copied()
        .filter(|det| eyes_compatible(det, &rough))
        .collect();
    // 帧数很少时要求逐帧一致；帧多时过半即可，允许个别姿态差异。
    let needed = if total <= 2 { total } else { total.div_ceil(2) };
    if kept.len() < needed {
        return None;
    }
    Some(avg(&kept))
}

/// 解码素材的待机帧（尚未统一裁剪）。
fn decode_source_frames(
    source: &PetSource,
    cfg: &PetConfig,
) -> Result<Vec<image::RgbaImage>, String> {
    match source {
        PetSource::Single(path) => Ok(vec![decode_frame(path, cfg)?]),
        PetSource::Frames { idle, .. } => decode_frames(idle, cfg),
        PetSource::Sheet {
            path,
            frame_w,
            frame_h,
        } => {
            let img = image::open(path)
                .map_err(|e| crate::i18n::trf("{} 解码失败：{}", &[&path.display(), &e]))?
                .to_rgba8();
            let mut cells = slice_sheet(&img, *frame_w, *frame_h);
            if cfg.remove_bg {
                for cell in &mut cells {
                    key_background(cell, cfg.bg_tolerance, KEY_FEATHER);
                }
            }
            Ok(cells)
        }
    }
}

fn load_pet(ctx: &egui::Context, source: &PetSource, cfg: &PetConfig) -> Result<LoadedPet, String> {
    let started = Instant::now();
    let idle_frames = prepare_frames(decode_source_frames(source, cfg)?)?;
    let (w, h) = idle_frames
        .first()
        .map(|frame| frame.dimensions())
        .ok_or_else(|| crate::i18n::tr("待机片段没有帧").to_string())?;
    let idle = build_clip(ctx, idle_frames, false, cfg, "idle");
    let react = match source {
        PetSource::Frames { react, .. } if !react.is_empty() => {
            let frames = prepare_frames(decode_frames(react, cfg)?)?;
            Some(build_clip(ctx, frames, true, cfg, "react"))
        }
        _ => None,
    };
    let sleep = match source {
        PetSource::Frames { sleep, .. } if !sleep.is_empty() => {
            let frames = prepare_frames(decode_frames(sleep, cfg)?)?;
            Some(build_clip(ctx, frames, false, cfg, "sleep"))
        }
        _ => None,
    };
    if let Some(eye) = idle.frames.first().and_then(|frame| frame.eye.as_ref()) {
        log::info!(
            "宠物眼睛区域：{}（手动={:?}，眨眼={}）",
            eye.lids
                .iter()
                .map(|lid| fmt_rect(lid.rect))
                .collect::<Vec<_>>()
                .join(" / "),
            cfg.eye_rect.map(fmt_rect),
            cfg.blink
        );
    } else {
        log::info!(
            "宠物眼睛：未定位到可眨眼区域（手动={:?}），本次不眨眼",
            cfg.eye_rect.map(fmt_rect)
        );
    }
    log::debug!(
        "宠物素材处理完成：{}x{}，耗时 {} ms",
        w,
        h,
        started.elapsed().as_millis()
    );
    Ok(LoadedPet {
        idle,
        react,
        sleep,
        w,
        h,
        aspect: w as f32 / h.max(1) as f32,
    })
}

/// 设置页预览：返回处理后的图片与自动定位出的每只眼睛区域（不建纹理）。
pub(crate) fn settings_preview(
    path: &Path,
    cfg: &PetConfig,
) -> Result<(image::RgbaImage, Option<EyeRects>), String> {
    let (img, _) = process_pixels(path, cfg)?;
    let auto = auto_eye_rects(&img);
    Ok((img, auto))
}

fn fmt_rect(r: [f32; 4]) -> String {
    format!(
        "{:.0}%,{:.0}% {:.0}%x{:.0}%",
        r[0] * 100.0,
        r[1] * 100.0,
        r[2] * 100.0,
        r[3] * 100.0
    )
}

/// 手动框选优先：先看左右眼分别框选的 `eye_rects`，其次兼容旧的整眼框 `eye_rect`；
/// 都没有时按 `blink_auto` 决定是否采用自动定位。
fn resolve_eye(img: &image::RgbaImage, cfg: &PetConfig, auto: Option<EyeRects>) -> Option<EyeArt> {
    let mut manual: Vec<[f32; 4]> = cfg
        .eye_rects
        .iter()
        .copied()
        .filter(|r| valid_eye_rect(*r))
        .take(2)
        .collect();
    manual.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let bands = if !manual.is_empty() {
        manual
    } else {
        match (cfg.eye_rect.filter(|r| valid_eye_rect(*r)), cfg.blink_auto) {
            (Some(r), _) => split_eye_band(r),
            (None, true) => auto?,
            (None, false) => return None,
        }
    };
    let lids = bands
        .into_iter()
        .filter(|r| valid_eye_rect(*r))
        .map(|rect| EyeLid {
            rect,
            edge: sample_lid_colors(img, rect, 12),
        })
        .collect::<Vec<_>>();
    if lids.is_empty() {
        return None;
    }
    Some(EyeArt { lids })
}

/// 手动框的是「双眼区域」时，从中点切成左右两个眼睑，避免把鼻梁一起盖上。
fn split_eye_band(band: [f32; 4]) -> Vec<[f32; 4]> {
    if band[2] < 0.06 || band[2] < band[3] * 1.2 {
        return vec![band];
    }
    let half = band[2] * 0.5;
    vec![
        [band[0], band[1], half, band[3]],
        [band[0] + half, band[1], half, band[3]],
    ]
}

pub(crate) fn valid_eye_rect(r: [f32; 4]) -> bool {
    r.iter().all(|v| v.is_finite())
        && r[2] >= 0.01
        && r[3] >= 0.01
        && r[0] >= 0.0
        && r[1] >= 0.0
        && r[0] + r[2] <= 1.001
        && r[1] + r[3] <= 1.001
}

/// 把图片等比缩到最长边不超过 `max_side`。
fn fit_for_texture(img: image::RgbaImage, max_side: u32) -> image::RgbaImage {
    let (w, h) = img.dimensions();
    let longest = w.max(h);
    if longest <= max_side || longest == 0 {
        return img;
    }
    let scale = max_side as f32 / longest as f32;
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Lanczos3)
}

/// 背景模型：四角纯色，或逐行/逐列取边界颜色（处理渐变/晕影背景）。
enum BgModel {
    Key([u8; 3]),
    Seam {
        left: Vec<[u8; 3]>,
        right: Vec<[u8; 3]>,
        top: Vec<[u8; 3]>,
        bottom: Vec<[u8; 3]>,
    },
    /// 复杂背景（草地、树林、衣服、人手）：取边界上反复出现的几种主色。
    Palette(Vec<[u8; 3]>),
}

impl BgModel {
    /// 与背景模型的颜色距离（Chebyshev）。
    fn distance(&self, x: u32, y: u32, px: [u8; 4]) -> u8 {
        match self {
            BgModel::Key(k) => color_distance(px, *k),
            BgModel::Seam {
                left,
                right,
                top,
                bottom,
            } => {
                let c = [px[0], px[1], px[2]];
                let d = |r: [u8; 3]| (0..3).map(|i| c[i].abs_diff(r[i])).max().unwrap_or(0);
                d(left[y as usize])
                    .min(d(right[y as usize]))
                    .min(d(top[x as usize]))
                    .min(d(bottom[x as usize]))
            }
            BgModel::Palette(colors) => colors
                .iter()
                .map(|k| color_distance(px, *k))
                .min()
                .unwrap_or(255),
        }
    }
}

/// 复杂背景的背景色模型：统计画布外圈出现过的颜色，只保留反复出现的主色。
///
/// 草地、树林、衣服、人手这类背景没有单一主色，但它们在画面四周边框上会形成
/// 一组稳定的「背景色簇」；宠物通常不出现在边框上，因此用这组颜色做泛洪目标，
/// 既能删掉成片背景，又不会因为某个偶发颜色（项圈、背景里的红色物体）误伤主体。
fn palette_model(img: &image::RgbaImage) -> Option<BgModel> {
    let (w, h) = img.dimensions();
    if w < 16 || h < 16 {
        return None;
    }
    let ring = ((w.min(h) as f32 * 0.02).round() as u32).clamp(2, 8);
    // 量化到 4bit/通道，最多记录 4096 个桶，计数用扁平表避免线性查找。
    let mut counts = vec![0u32; 4096];
    let mut total = 0u32;
    let tally = |p: [u8; 4], counts: &mut Vec<u32>, total: &mut u32| {
        let idx = ((p[0] as usize >> 4) << 8) | ((p[1] as usize >> 4) << 4) | (p[2] as usize >> 4);
        counts[idx] += 1;
        *total += 1;
    };
    for y in 0..h {
        for x in 0..ring.min(w) {
            tally(img.get_pixel(x, y).0, &mut counts, &mut total);
            tally(img.get_pixel(w - 1 - x, y).0, &mut counts, &mut total);
        }
    }
    for x in 0..w {
        for y in 0..ring.min(h) {
            tally(img.get_pixel(x, y).0, &mut counts, &mut total);
            tally(img.get_pixel(x, h - 1 - y).0, &mut counts, &mut total);
        }
    }
    if total == 0 {
        return None;
    }
    // 只保留占边框 1.2% 以上的主色；最多 24 种，避免把偶发色也当成背景。
    let min_count = (total as f32 * 0.012).ceil() as u32;
    let mut kept: Vec<(u32, usize)> = counts
        .iter()
        .enumerate()
        .filter(|(_, c)| **c >= min_count.max(2))
        .map(|(i, c)| (*c, i))
        .collect();
    kept.sort_unstable_by_key(|e| std::cmp::Reverse(e.0));
    kept.truncate(24);
    if kept.len() < 2 {
        return None;
    }
    let colors = kept
        .into_iter()
        .map(|(_, i)| {
            [
                (((i >> 8) & 0xF) as u8) << 4 | 8,
                (((i >> 4) & 0xF) as u8) << 4 | 8,
                ((i & 0xF) as u8) << 4 | 8,
            ]
        })
        .collect();
    Some(BgModel::Palette(colors))
}

/// 取边界像素建立逐行/逐列参考色，用于渐变、晕影这类不能用单一颜色的背景。
fn seam_model(img: &image::RgbaImage) -> BgModel {
    let (w, h) = img.dimensions();
    let rgb = |x: u32, y: u32| {
        let p = img.get_pixel(x, y).0;
        [p[0], p[1], p[2]]
    };
    BgModel::Seam {
        left: (0..h).map(|y| rgb(0, y)).collect(),
        right: (0..h).map(|y| rgb(w - 1, y)).collect(),
        top: (0..w).map(|x| rgb(x, 0)).collect(),
        bottom: (0..w).map(|x| rgb(x, h - 1)).collect(),
    }
}

/// 边界相邻像素的 90 分位颜色差：很小说明背景是纯色/平滑渐变，适合逐位置键控。
fn border_step_p90(img: &image::RgbaImage) -> f32 {
    let (w, h) = img.dimensions();
    let mut steps: Vec<u8> = Vec::with_capacity((2 * (w + h)) as usize);
    let mut push = |a: [u8; 4], b: [u8; 4]| {
        if a[3] >= 200 && b[3] >= 200 {
            steps.push(color_distance(a, [b[0], b[1], b[2]]));
        }
    };
    for x in 1..w {
        push(img.get_pixel(x - 1, 0).0, img.get_pixel(x, 0).0);
        push(img.get_pixel(x - 1, h - 1).0, img.get_pixel(x, h - 1).0);
    }
    for y in 1..h {
        push(img.get_pixel(0, y - 1).0, img.get_pixel(0, y).0);
        push(img.get_pixel(w - 1, y - 1).0, img.get_pixel(w - 1, y).0);
    }
    if steps.is_empty() {
        return 255.0;
    }
    steps.sort_unstable();
    let idx = ((steps.len() as f32 * 0.9) as usize).min(steps.len() - 1);
    steps[idx] as f32
}

/// 无透明通道时按背景模型抠图：从边缘泛洪，只删与边界连通的背景色。
///
/// 先用四角纯色判断；四角不一致但边界非常平滑时（渐变/晕影背景），改用
/// 逐行/逐列边界参考色，避免整张照片因为角落偏色而放弃抠图。
/// 用泛洪而不是全图色键，避免把主体内部与被抠颜色相同的区域（白衬衫等）打穿。
/// 返回是否真的删掉了背景。
fn key_background(img: &mut image::RgbaImage, tolerance: u8, feather: u8) -> bool {
    let (w, h) = img.dimensions();
    if w < 3 || h < 3 {
        return false;
    }
    // 容差 0（或极小）等于「只删与背景色完全一致的像素」，照片带 JPEG 噪点，
    // 结果会静默失效或只删掉一条窄带；这时按默认容差 36 处理。
    let tolerance = if tolerance < 12 { 36 } else { tolerance };
    // 已有 alpha 的图尊重原图，不再抠。
    if img.pixels().any(|p| p[3] < 250) {
        return false;
    }
    // 复杂背景优先交给 U2Netp 显著性分割：它按“主体 vs 背景”整体判断，
    // 比按边界颜色泛洪更贴合毛发颜色与背景接近、背景杂乱的宠物照片。
    // 掩码不合理（前景过多/过少、主体零碎）时继续走下面的色键路径。
    // 小图（图标、缩略图）放大到 320 后细节失真，掩码不可信，直接走色键。
    if w.min(h) >= U2NET_MIN_SIDE {
        if let Some(mask) = super::u2net::subject_alpha(img) {
            if apply_subject_mask(img, &mask) {
                log::debug!("宠物图片改用 U2Netp 主体分割抠图");
                return true;
            }
        }
    }
    let corners = [
        *img.get_pixel(0, 0),
        *img.get_pixel(w - 1, 0),
        *img.get_pixel(0, h - 1),
        *img.get_pixel(w - 1, h - 1),
    ];
    let (mut lo, mut hi) = ([255u8; 3], [0u8; 3]);
    for px in &corners {
        for c in 0..3 {
            lo[c] = lo[c].min(px[c]);
            hi[c] = hi[c].max(px[c]);
        }
    }
    let (model, seam, palette) = if (0..3).any(|c| hi[c].saturating_sub(lo[c]) > 48) {
        // 四角不一致：边界仍非常平滑（渐变/晕影）时用逐行/逐列参考色；
        // 否则退到「边界调色板」，只认边框上反复出现的主色，复杂背景也能抠。
        if border_step_p90(img) > 4.0 {
            match palette_model(img) {
                Some(m) => {
                    log::debug!("宠物图片背景复杂，改用边界调色板抠图");
                    (m, true, true)
                }
                None => {
                    log::debug!("宠物图片背景复杂，跳过背景抠图");
                    return false;
                }
            }
        } else {
            log::debug!("宠物图片边界平滑，改用渐变背景抠图");
            (seam_model(img), true, false)
        }
    } else {
        let key = [
            (corners.iter().map(|p| p[0] as u32).sum::<u32>() / 4) as u8,
            (corners.iter().map(|p| p[1] as u32).sum::<u32>() / 4) as u8,
            (corners.iter().map(|p| p[2] as u32).sum::<u32>() / 4) as u8,
        ];
        (BgModel::Key(key), false, false)
    };
    // 渐变背景的参考色本来就逐位置变化，容差可以收紧一些：
    // 否则浅色毛发（白猫贴浅灰背景）与背景只差二三十级，泛洪会顺着毛发打穿主体。
    // 复杂背景更危险：背景色簇（草地/衣服/皮肤）与毛发颜色的差距本来就不大，
    // 容差要再收紧一档，宁可少删一点背景，也不能把身体吃掉。
    let tolerance = if palette {
        ((tolerance as f32) * 0.55) as u8
    } else if seam {
        ((tolerance as f32) * 0.6) as u8
    } else {
        tolerance
    };

    struct BgFill<'a> {
        img: &'a image::RgbaImage,
        model: &'a BgModel,
        tolerance: u8,
        w: u32,
        visited: Vec<bool>,
        queue: VecDeque<(u32, u32)>,
    }

    impl BgFill<'_> {
        fn push(&mut self, x: u32, y: u32) {
            let i = (y * self.w + x) as usize;
            if !self.visited[i]
                && self.model.distance(x, y, self.img.get_pixel(x, y).0) <= self.tolerance
            {
                self.visited[i] = true;
                self.queue.push_back((x, y));
            }
        }
    }

    let (mut visited, removed) = {
        let mut fill = BgFill {
            img,
            model: &model,
            tolerance,
            w,
            visited: vec![false; (w * h) as usize],
            queue: VecDeque::new(),
        };
        for x in 0..w {
            fill.push(x, 0);
            fill.push(x, h - 1);
        }
        for y in 0..h {
            fill.push(0, y);
            fill.push(w - 1, y);
        }
        let mut removed = 0usize;
        while let Some((x, y)) = fill.queue.pop_front() {
            removed += 1;
            if x > 0 {
                fill.push(x - 1, y);
            }
            if x + 1 < w {
                fill.push(x + 1, y);
            }
            if y > 0 {
                fill.push(x, y - 1);
            }
            if y + 1 < h {
                fill.push(x, y + 1);
            }
        }
        (fill.visited, removed)
    };
    if removed == 0 {
        return false;
    }
    // 泛洪把整张图都吃掉了：说明背景色与主体色太接近（例如猫毛与手臂肤色），
    // 继续抠只会得到空图，宁可保留原照片。
    if palette && (removed as f32) > (w * h) as f32 * 0.90 {
        log::debug!("宠物图片背景泛洪覆盖 {removed}/{}，跳过背景抠图", w * h);
        return false;
    }
    // 复杂背景只删掉很小一部分（<35%）时，说明调色板只匹配到了背景的一小片，
    // 剩下的背景仍然留在原地，结果像「破洞照片」——不如保留原照片。
    if palette && (removed as f32) < (w * h) as f32 * 0.35 {
        log::debug!("宠物图片背景只匹配到 {removed}/{}，跳过背景抠图", w * h);
        return false;
    }
    // 复杂背景还要确认「抠完的主体是一整块」：如果泛洪顺着毛发/皮肤把身体打穿，
    // 留下的会是零碎小片（猫脸 + 一堆毛尖碎片），这种结果比不抠更难看。
    if palette {
        let (retained, comps) = retained_components(&visited, w, h);
        let largest = comps.iter().map(|c| c.len()).max().unwrap_or(0);
        if retained == 0 || (largest as f32) < retained as f32 * 0.55 {
            log::debug!("宠物图片抠图结果过于零碎（主体 {largest}/{retained}），跳过背景抠图");
            return false;
        }
        // 主体之外的小色块（草叶、衣褶碎片、背景杂物）不是宠物的一部分，一并去掉。
        for c in &comps {
            if c.len() * 20 < largest {
                for i in c {
                    visited[*i as usize] = true;
                }
            }
        }
    }
    // 背景应沿着画布四周成圈：如果只删掉了边界的一小部分，说明主色只匹配了
    // 局部（例如草地/树林里的一片），继续抠会得到「半张照片 + 一片洞」的结果，
    // 宁可保留原图。
    let mut border_total = 0usize;
    let mut border_removed = 0usize;
    for x in 0..w {
        for y in [0, h - 1] {
            border_total += 1;
            if visited[(y * w + x) as usize] {
                border_removed += 1;
            }
        }
    }
    for y in 1..h - 1 {
        for x in [0, w - 1] {
            border_total += 1;
            if visited[(y * w + x) as usize] {
                border_removed += 1;
            }
        }
    }
    if (border_removed as f32) < border_total as f32 * 0.55 {
        log::debug!(
            "宠物图片背景只覆盖边界局部（{}/{}），跳过背景抠图",
            border_removed,
            border_total
        );
        return false;
    }
    // 羽化：紧贴背景的半透明边缘按颜色距离渐变，避免锯齿。
    let idx = |x: u32, y: u32| (y * w + x) as usize;
    for y in 0..h {
        for x in 0..w {
            let i = idx(x, y);
            if visited[i] {
                // 透明像素的 RGB 一并清零，避免后续缩放把背景色插值到主体边缘。
                img.get_pixel_mut(x, y).0 = [0, 0, 0, 0];
                continue;
            }
            let touches = (x > 0 && visited[idx(x - 1, y)])
                || (x + 1 < w && visited[idx(x + 1, y)])
                || (y > 0 && visited[idx(x, y - 1)])
                || (y + 1 < h && visited[idx(x, y + 1)]);
            if !touches {
                continue;
            }
            let d = model.distance(x, y, img.get_pixel(x, y).0);
            if d <= tolerance.saturating_add(feather) {
                let span = feather.max(1) as f32;
                let alpha = ((d.saturating_sub(tolerance)) as f32 / span).clamp(0.0, 1.0);
                let px = img.get_pixel_mut(x, y);
                px.0[3] = (alpha * 255.0) as u8;
                // 去绿色溢出：主体边缘常混入背景绿，压掉 G 通道的高光可消除绿边。
                if px.0[1] > px.0[0] && px.0[1] > px.0[2] {
                    let cap = px.0[0].max(px.0[2]).saturating_add(8);
                    if px.0[1] > cap {
                        px.0[1] = cap;
                    }
                }
            }
        }
    }
    // 背景色会顺着 JPEG 色度扩散到毛发边缘 1–3px，向外再做 3 环去绿。
    let mut near = visited;
    for _ in 0..3 {
        let mut ring = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let i = idx(x, y);
                if near[i] {
                    continue;
                }
                let adjacent = (x > 0 && near[idx(x - 1, y)])
                    || (x + 1 < w && near[idx(x + 1, y)])
                    || (y > 0 && near[idx(x, y - 1)])
                    || (y + 1 < h && near[idx(x, y + 1)]);
                if !adjacent {
                    continue;
                }
                let px = img.get_pixel_mut(x, y);
                if px.0[1] > px.0[0] && px.0[1] > px.0[2] {
                    let cap = px.0[0].max(px.0[2]).saturating_add(8);
                    if px.0[1] > cap {
                        px.0[1] = cap;
                    }
                }
                ring.push(i);
            }
        }
        if ring.is_empty() {
            break;
        }
        for i in ring {
            near[i] = true;
        }
    }
    true
}

/// 把 U2Netp 主体掩码写进图片 alpha；掩码不可信时返回 `false`（保持原图）。
///
/// 可信条件：前景占 5%~95%，且最大连通块占前景 60% 以上——模型偶尔会把整张
/// 照片都判成主体（纯色背景），或者只判出一堆零碎色块，这两种结果比不抠更难看。
fn apply_subject_mask(img: &mut image::RgbaImage, mask: &image::GrayImage) -> bool {
    let (w, h) = img.dimensions();
    if mask.dimensions() != (w, h) {
        return false;
    }
    let total = (w * h) as f32;
    let mut fg = vec![false; (w * h) as usize];
    let mut count = 0usize;
    for (i, px) in mask.pixels().enumerate() {
        if px.0[0] >= 128 {
            fg[i] = true;
            count += 1;
        }
    }
    let ratio = count as f32 / total;
    if !(0.05..=0.95).contains(&ratio) {
        log::debug!("U2Netp 前景占比 {:.0}%，不采用", ratio * 100.0);
        return false;
    }
    // `retained_components` 统计的是 `mask=false` 的连通块，这里取反后即前景块。
    let bg: Vec<bool> = fg.iter().map(|v| !v).collect();
    let (_, comps) = retained_components(&bg, w, h);
    let largest = comps.iter().map(|c| c.len()).max().unwrap_or(0);
    if (largest as f32) < count as f32 * 0.6 {
        log::debug!("U2Netp 主体零碎（{largest}/{count}），不采用");
        return false;
    }
    for (i, px) in mask.pixels().enumerate() {
        let a = px.0[0];
        let p = img.get_pixel_mut((i as u32) % w, (i as u32) / w);
        // 全透明像素的 RGB 一并清零，避免后续缩放把背景色插值到主体边缘。
        p.0 = if a == 0 {
            [0, 0, 0, 0]
        } else {
            [p.0[0], p.0[1], p.0[2], a]
        };
    }
    true
}

fn color_distance(px: [u8; 4], key: [u8; 3]) -> u8 {
    (0..3).map(|c| px[c].abs_diff(key[c])).max().unwrap_or(0)
}

/// 统计保留区域（`mask=false`）的连通块：返回（保留像素总数，各块像素下标）。
fn retained_components(mask: &[bool], w: u32, h: u32) -> (usize, Vec<Vec<u32>>) {
    let mut seen = vec![false; mask.len()];
    let mut queue: VecDeque<(u32, u32)> = VecDeque::new();
    let mut comps: Vec<Vec<u32>> = Vec::new();
    let mut retained = 0usize;
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) as usize;
            if mask[i] {
                continue;
            }
            retained += 1;
            if seen[i] {
                continue;
            }
            seen[i] = true;
            queue.clear();
            queue.push_back((x, y));
            let mut cur: Vec<u32> = Vec::new();
            while let Some((cx, cy)) = queue.pop_front() {
                cur.push(cy * w + cx);
                let mut push = |nx: u32, ny: u32, seen: &mut Vec<bool>| {
                    let j = (ny * w + nx) as usize;
                    if !mask[j] && !seen[j] {
                        seen[j] = true;
                        queue.push_back((nx, ny));
                    }
                };
                if cx > 0 {
                    push(cx - 1, cy, &mut seen);
                }
                if cx + 1 < w {
                    push(cx + 1, cy, &mut seen);
                }
                if cy > 0 {
                    push(cx, cy - 1, &mut seen);
                }
                if cy + 1 < h {
                    push(cx, cy + 1, &mut seen);
                }
            }
            comps.push(cur);
        }
    }
    (retained, comps)
}

/// 最大不透明连通块（alpha≥200）的像素集合；整张图都完全不透明时返回 `None`。
///
/// 抠图后仍可能留下与主体分离的不透明碎片（水印、远处杂物、JPEG 色块），
/// 它们虽然不透明，但不是宠物身体的一部分，不能当作眼睛的搜索范围。
fn subject_pixels(img: &image::RgbaImage) -> Option<Vec<bool>> {
    let (w, h) = img.dimensions();
    if !img.pixels().any(|p| p[3] < 200) {
        return None;
    }
    // `retained_components` 统计 `mask=false` 的块，传入“透明”即得到各不透明连通块。
    let transparent: Vec<bool> = img.pixels().map(|p| p[3] < 200).collect();
    let (_, comps) = retained_components(&transparent, w, h);
    let best = comps.iter().max_by_key(|c| c.len())?;
    let mut mask = vec![false; (w * h) as usize];
    for i in best {
        mask[*i as usize] = true;
    }
    Some(mask)
}

/// 面积最大的不透明连通块的外接矩形（`min_x, min_y, max_x, max_y`）。
///
/// 抠图后常会留下零星的 JPEG 噪点/色块，如果按「任意 alpha>8 像素」取边界，
/// 远处的噪点会把画布撑大，宠物在纹理里只占一小块。这里按连通块取最大主体，
/// 既能贴紧宠物，也能把远处噪点裁掉。
fn alpha_bbox(img: &image::RgbaImage) -> Option<(u32, u32, u32, u32)> {
    let (w, h) = img.dimensions();
    let mut visited = vec![false; (w * h) as usize];
    let mut queue = VecDeque::new();
    let mut best: Option<(u64, (u32, u32, u32, u32))> = None;
    for sy in 0..h {
        for sx in 0..w {
            let si = (sy * w + sx) as usize;
            if visited[si] || img.get_pixel(sx, sy).0[3] <= 8 {
                continue;
            }
            visited[si] = true;
            queue.clear();
            queue.push_back((sx, sy));
            let (mut min_x, mut min_y, mut max_x, mut max_y) = (sx, sy, sx, sy);
            let mut count = 0u64;
            while let Some((x, y)) = queue.pop_front() {
                count += 1;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                let mut push = |nx: u32, ny: u32, visited: &mut Vec<bool>| {
                    let i = (ny * w + nx) as usize;
                    if !visited[i] && img.get_pixel(nx, ny).0[3] > 8 {
                        visited[i] = true;
                        queue.push_back((nx, ny));
                    }
                };
                if x > 0 {
                    push(x - 1, y, &mut visited);
                }
                if x + 1 < w {
                    push(x + 1, y, &mut visited);
                }
                if y > 0 {
                    push(x, y - 1, &mut visited);
                }
                if y + 1 < h {
                    push(x, y + 1, &mut visited);
                }
            }
            if best.is_none_or(|(best_count, _)| count > best_count) {
                best = Some((count, (min_x, min_y, max_x, max_y)));
            }
        }
    }
    best.map(|(_, bbox)| bbox)
}

/// 裁到最大不透明连通块的外接矩形。
fn crop_alpha(img: &image::RgbaImage) -> Option<image::RgbaImage> {
    let (min_x, min_y, max_x, max_y) = alpha_bbox(img)?;
    Some(
        image::imageops::crop_imm(img, min_x, min_y, max_x - min_x + 1, max_y - min_y + 1)
            .to_image(),
    )
}

fn luma(p: [u8; 4]) -> f64 {
    0.299 * p[0] as f64 + 0.587 * p[1] as f64 + 0.114 * p[2] as f64
}

/// 对上半部不透明像素的 luma 直方图求 Otsu 阈值。
///
/// 阈值贴到两端（几乎没有暗部或亮部）时返回 `None`：说明这块区域亮度单一，
/// 没有可用于分离眼睛的对比度。
fn otsu_threshold(img: &image::RgbaImage, upper: u32) -> Option<f64> {
    let (w, _) = img.dimensions();
    let mut hist = [0u64; 256];
    let mut total = 0u64;
    for y in 0..upper {
        for x in 0..w {
            let p = img.get_pixel(x, y).0;
            if p[3] < 200 {
                continue;
            }
            let bin = luma(p).round().clamp(0.0, 255.0) as usize;
            hist[bin] += 1;
            total += 1;
        }
    }
    if total < 200 {
        return None;
    }
    let sum: f64 = hist
        .iter()
        .enumerate()
        .map(|(i, c)| i as f64 * *c as f64)
        .sum();
    let (mut w_bg, mut sum_bg) = (0u64, 0.0f64);
    // 记录最大类间方差处的两类均值，阈值取两者的中点，避免贴到暗部像素上。
    let mut best = (0.0f64, 0.0f64, 0.0f64);
    for (t, c) in hist.iter().enumerate() {
        w_bg += *c;
        if w_bg == 0 {
            continue;
        }
        let w_fg = total - w_bg;
        if w_fg == 0 {
            break;
        }
        sum_bg += t as f64 * *c as f64;
        let m_bg = sum_bg / w_bg as f64;
        let m_fg = (sum - sum_bg) / w_fg as f64;
        let between = w_bg as f64 * w_fg as f64 * (m_bg - m_fg).powi(2);
        if between > best.0 {
            best = (between, m_bg, m_fg);
        }
    }
    let t = (best.1 + best.2) * 0.5;
    (12.0..=243.0).contains(&t).then_some(t)
}

/// 上半部每个像素的局部背景亮度（盒均值，忽略透明像素）。
///
/// 用积分图一次算好，供「局部对比度」判定使用：毛发阴影整体偏暗但局部平坦，
/// 眼睛则是局部背景中突出的暗点。
fn local_mean_upper(img: &image::RgbaImage, upper: u32, radius: u32) -> Vec<f32> {
    let (w, h) = img.dimensions();
    let stride = w as usize + 1;
    let size = stride * (h as usize + 1);
    let mut sum = vec![0f64; size];
    let mut cnt = vec![0u32; size];
    for y in 0..h as usize {
        let mut row_sum = 0.0f64;
        let mut row_cnt = 0u32;
        for x in 0..w as usize {
            let p = img.get_pixel(x as u32, y as u32).0;
            if p[3] >= 200 {
                row_sum += luma(p);
                row_cnt += 1;
            }
            let idx = (y + 1) * stride + (x + 1);
            sum[idx] = sum[idx - stride] + row_sum;
            cnt[idx] = cnt[idx - stride] + row_cnt;
        }
    }
    let mut out = vec![0f32; (w * upper) as usize];
    let r = radius as i64;
    for y in 0..upper {
        let y0 = (y as i64 - r).max(0) as usize;
        let y1 = (y as i64 + r).min(h as i64 - 1) as usize;
        let row0 = y0 * stride;
        let row1 = (y1 + 1) * stride;
        for x in 0..w {
            let x0 = (x as i64 - r).max(0) as usize;
            let x1 = (x as i64 + r).min(w as i64 - 1) as usize;
            let a = row0 + x0;
            let b = row0 + x1 + 1;
            let c = row1 + x0;
            let d = row1 + x1 + 1;
            let s = sum[d] - sum[b] - sum[c] + sum[a];
            let n = cnt[d] + cnt[a] - cnt[b] - cnt[c];
            out[(y * w + x) as usize] = if n == 0 { 0.0 } else { (s / n as f64) as f32 };
        }
    }
    out
}

/// 3x3 闭运算（先膨胀后腐蚀）：填小孔、连通 1px 断裂。
fn close_mask(mask: &mut [bool], w: u32, h: u32) {
    let dilated = morph3(mask, w, h, false);
    let closed = morph3(&dilated, w, h, true);
    mask.copy_from_slice(&closed);
}

/// 3x3 形态学：`erode=false` 取邻域任意、`erode=true` 取邻域全部。
fn morph3(src: &[bool], w: u32, h: u32, erode: bool) -> Vec<bool> {
    let mut out = vec![false; src.len()];
    for y in 0..h {
        for x in 0..w {
            let mut any = false;
            let mut all = true;
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    let nx = x as i32 + dx;
                    let ny = y as i32 + dy;
                    let on = nx >= 0
                        && ny >= 0
                        && nx < w as i32
                        && ny < h as i32
                        && src[(ny as u32 * w + nx as u32) as usize];
                    any |= on;
                    all &= on;
                }
            }
            out[(y * w + x) as usize] = if erode { all } else { any };
        }
    }
    out
}

/// 未抠图照片的主体提示：外接矩形 + 上部重心（脸部中线估计）。
///
/// 草地、衣服、人手这类复杂背景没法整片抠掉，宠物仍会带着背景一起显示；但主体与
/// 边界颜色的差异足以圈出大致的宠物范围。把眼睛搜索限制在主体上半部，就不会把
/// 背景里的暗块（树叶、衣褶）当成眼睛。
#[derive(Clone, Copy, Debug)]
struct SubjectHint {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    /// 主体上部（前 45% 高度）的重心 x。
    cx: u32,
}

/// 估计主体范围；已有透明背景（已抠图）或背景过于混杂时返回 `None`。
fn subject_hint(img: &image::RgbaImage) -> Option<SubjectHint> {
    let (w, h) = img.dimensions();
    if w < 32 || h < 32 {
        return None;
    }
    // 已有 alpha 的图交给 `face_region` 的轮廓路径，这里不重复判断。
    if img.pixels().any(|p| p[3] < 250) {
        return None;
    }
    // 边界颜色量化成 4bit/通道，只保留出现过的少数几种背景色。
    let step = (w.min(h) / 32).max(1) as usize;
    let mut pal: Vec<[u8; 3]> = Vec::new();
    let mut push = |p: &image::Rgba<u8>| {
        let q = [
            (p.0[0] & 0xF0) | 8,
            (p.0[1] & 0xF0) | 8,
            (p.0[2] & 0xF0) | 8,
        ];
        if !pal.contains(&q) {
            pal.push(q);
        }
    };
    for x in (0..w).step_by(step) {
        push(img.get_pixel(x, 0));
        push(img.get_pixel(x, h - 1));
    }
    for y in (0..h).step_by(step) {
        push(img.get_pixel(0, y));
        push(img.get_pixel(w - 1, y));
    }
    if pal.is_empty() || pal.len() > 160 {
        return None;
    }
    // 与最近的背景色差得足够远 => 属于主体。
    let mut fg = vec![false; (w * h) as usize];
    let mut fg_count = 0u32;
    for y in 0..h {
        for x in 0..w {
            let p = img.get_pixel(x, y).0;
            let mut best = 255u8;
            for c in &pal {
                let d = p[0]
                    .abs_diff(c[0])
                    .max(p[1].abs_diff(c[1]))
                    .max(p[2].abs_diff(c[2]));
                best = best.min(d);
                if best == 0 {
                    break;
                }
            }
            if best > 40 {
                fg[(y * w + x) as usize] = true;
                fg_count += 1;
            }
        }
    }
    if fg_count < 400 || fg_count as f32 > (w * h) as f32 * 0.92 {
        return None;
    }
    // 主体 = 最大连通块。
    let mut seen = vec![false; fg.len()];
    let mut queue: VecDeque<(u32, u32)> = VecDeque::new();
    let mut best_box = (0u32, 0u32, 0u32, 0u32, 0u32);
    for sy in 0..h {
        for sx in 0..w {
            let si = (sy * w + sx) as usize;
            if seen[si] || !fg[si] {
                continue;
            }
            seen[si] = true;
            queue.clear();
            queue.push_back((sx, sy));
            let (mut x0, mut y0, mut x1, mut y1) = (sx, sy, sx, sy);
            let mut count = 0u32;
            while let Some((x, y)) = queue.pop_front() {
                count += 1;
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
                let mut push_pt = |nx: u32, ny: u32| {
                    if nx < w && ny < h {
                        let i = (ny * w + nx) as usize;
                        if !seen[i] && fg[i] {
                            seen[i] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                };
                if x > 0 {
                    push_pt(x - 1, y);
                }
                if x + 1 < w {
                    push_pt(x + 1, y);
                }
                if y > 0 {
                    push_pt(x, y - 1);
                }
                if y + 1 < h {
                    push_pt(x, y + 1);
                }
            }
            if count > best_box.0 {
                best_box = (count, x0, y0, x1, y1);
            }
        }
    }
    let (count, x0, y0, x1, y1) = best_box;
    if count < 400 || (x1 - x0 + 1) * (y1 - y0 + 1) < (w * h) / 8 {
        return None;
    }
    // 脸部中线：主体上部（前 45% 高度）的重心 x，比整图中心更贴近真实的脸。
    let band_end = (y0 + ((y1 - y0) as f32 * 0.45) as u32).min(y1);
    let (mut sum, mut n) = (0u64, 0u64);
    for y in y0..=band_end {
        for x in x0..=x1 {
            if fg[(y * w + x) as usize] {
                sum += x as u64;
                n += 1;
            }
        }
    }
    let cx = sum.checked_div(n).unwrap_or((x0 + x1) as u64 / 2) as u32;
    Some(SubjectHint { x0, y0, x1, y1, cx })
}

/// 从「眼睛与眼窝/周围深色毛连成一片」的大块里，取最暗的核心重新成块。
///
/// 大眼特写常因眼睑、眼角阴影与眼睛连成一片而超出尺寸上限；块内偏暗的子区域里，
/// 最接近圆的那块通常正好是瞳孔。按「像素数 × 圆度」挑一个，而不是简单取最大块
/// （最大块常常是贴着眼睛的一条眼睑阴影）。
fn dark_core(
    img: &image::RgbaImage,
    comp: &[u32],
    w: u32,
    upper: u32,
) -> Option<(u32, u32, u32, u32, u32)> {
    if comp.len() < 12 {
        return None;
    }
    let mut vals: Vec<f64> = comp
        .iter()
        .map(|i| luma(img.get_pixel(*i % w, *i / w).0))
        .collect();
    vals.sort_by(|a, b| a.total_cmp(b));
    // 逐档收紧阈值，最后按「像素数 × 填充率 × 圆度」挑最像瞳孔的一块：
    // 阈值太紧会把瞳孔切碎，太松又会把眼睑阴影卷进来。
    let mut overall: Option<(f32, u32, u32, u32, u32, u32)> = None;
    for frac in [0.20f32, 0.32, 0.45] {
        let cut = vals[((vals.len() - 1) as f32 * frac) as usize];
        let mut core = vec![false; (w * upper) as usize];
        for i in comp {
            if luma(img.get_pixel(*i % w, *i / w).0) <= cut {
                core[*i as usize] = true;
            }
        }
        let mut seen = vec![false; core.len()];
        let mut queue: VecDeque<(u32, u32)> = VecDeque::new();
        let mut best: Option<(f32, u32, u32, u32, u32, u32)> = None;
        for i in comp {
            if !core[*i as usize] || seen[*i as usize] {
                continue;
            }
            seen[*i as usize] = true;
            queue.clear();
            queue.push_back((*i % w, *i / w));
            let (mut x0, mut y0, mut x1, mut y1) = (*i % w, *i / w, *i % w, *i / w);
            let mut count = 0u32;
            while let Some((x, y)) = queue.pop_front() {
                count += 1;
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
                let mut push_pt = |nx: u32, ny: u32| {
                    if nx < w && ny < upper {
                        let j = (ny * w + nx) as usize;
                        if !seen[j] && core[j] {
                            seen[j] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                };
                if x > 0 {
                    push_pt(x - 1, y);
                }
                if x + 1 < w {
                    push_pt(x + 1, y);
                }
                if y > 0 {
                    push_pt(x, y - 1);
                }
                if y + 1 < upper {
                    push_pt(x, y + 1);
                }
            }
            if count < 8 {
                continue;
            }
            let bw = (x1 - x0 + 1) as f32;
            let bh = (y1 - y0 + 1) as f32;
            let fill = count as f32 / (bw * bh);
            let score = count as f32 * fill * (bw.min(bh) / bw.max(bh));
            if best.as_ref().is_none_or(|(s, ..)| score > *s) {
                best = Some((score, count, x0, y0, x1, y1));
            }
        }
        if let Some((score, count, x0, y0, x1, y1)) = best {
            if overall.as_ref().is_none_or(|(s, ..)| score > *s) {
                overall = Some((score, count, x0, y0, x1, y1));
            }
        }
    }
    overall.map(|(_, count, x0, y0, x1, y1)| (count, x0, y0, x1, y1))
}

/// 两处候选区域的镜像相似度（归一化互相关，-1~1）。
///
/// 真正的两只眼睛结构高度相似（同样的眼睑/虹膜/高光分布）；而「镜像过去刚好有一点
/// 纹理」的位置（嘴部、脸颊、背景）互相关明显更低。只用于校验镜像补出来的眼睛。
fn patch_corr(img: &image::RgbaImage, a: (f32, f32, f32), b: (f32, f32, f32)) -> f64 {
    let (w, h) = img.dimensions();
    let side = ((a.2.max(b.2)) * 2.6).round().max(6.0) as u32;
    let side = side.min(w.min(h));
    if side < 6 {
        return 0.0;
    }
    let grab = |cx: f32, cy: f32| -> Vec<f64> {
        let x0 = ((cx - side as f32 * 0.5) as i64).clamp(0, (w - side) as i64) as u32;
        let y0 = ((cy - side as f32 * 0.5) as i64).clamp(0, (h - side) as i64) as u32;
        let mut out = Vec::with_capacity((side * side) as usize);
        for y in y0..y0 + side {
            for x in x0..x0 + side {
                out.push(luma(img.get_pixel(x, y).0));
            }
        }
        out
    };
    let pa = grab(a.0, a.1);
    let pb = grab(b.0, b.1);
    let n = pa.len();
    if n != pb.len() || n == 0 {
        return 0.0;
    }
    let ma = pa.iter().sum::<f64>() / n as f64;
    let mb = pb.iter().sum::<f64>() / n as f64;
    let (mut num, mut da, mut db) = (0.0f64, 0.0f64, 0.0f64);
    for (va, vb) in pa.iter().zip(pb.iter()) {
        let (xa, xb) = (va - ma, vb - mb);
        num += xa * xb;
        da += xa * xa;
        db += xb * xb;
    }
    if da < 1e-6 || db < 1e-6 {
        return 0.0;
    }
    num / (da.sqrt() * db.sqrt())
}

/// 在 (cx, cy) 附近找「最暗小片」的重心，用于把镜像出来的眼睛吸附到真实瞳孔上。
fn snap_dark_centroid(img: &image::RgbaImage, cx: f32, cy: f32, bw: f32, bh: f32) -> (f32, f32) {
    let (w, h) = img.dimensions();
    let rx = (bw * 0.6).max(3.0) as i64;
    let ry = (bh * 0.6).max(3.0) as i64;
    let x0 = (cx as i64 - rx).max(0) as u32;
    let x1 = (cx as i64 + rx).min(w as i64 - 1) as u32;
    let y0 = (cy as i64 - ry).max(0) as u32;
    let y1 = (cy as i64 + ry).min(h as i64 - 1) as u32;
    let mut min = f64::INFINITY;
    for y in y0..=y1 {
        for x in x0..=x1 {
            min = min.min(luma(img.get_pixel(x, y).0));
        }
    }
    if !min.is_finite() {
        return (cx, cy);
    }
    let cut = min + 18.0;
    let (mut sx, mut sy, mut n) = (0.0f64, 0.0f64, 0u32);
    for y in y0..=y1 {
        for x in x0..=x1 {
            if luma(img.get_pixel(x, y).0) <= cut {
                sx += x as f64;
                sy += y as f64;
                n += 1;
            }
        }
    }
    if n == 0 {
        return (cx, cy);
    }
    ((sx / n as f64) as f32, (sy / n as f64) as f32)
}

/// 在暗块内部找真正的「眼睛核心」：取块内最暗的 35% 像素，挑离块中心最近的连通块。
///
/// 眼睛常与眉毛、眼角阴影、深色毛发连成一整块，块的外接矩形会比眼睛本身大一圈、
/// 中心也会被拉偏；只用外接矩形做眼睑，眨眼时会盖到额头或鼻梁。核心能重新贴回
/// 瞳孔/虹膜本身。返回 `(cx, cy, w, h)`，找不到时由调用方退回暗块外接矩形。
fn eye_core(
    img: &image::RgbaImage,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
) -> Option<(f32, f32, f32, f32)> {
    let (w, h) = img.dimensions();
    let x0 = x0.min(w - 1);
    let y0 = y0.min(h - 1);
    let x1 = x1.min(w - 1).max(x0);
    let y1 = y1.min(h - 1).max(y0);
    let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
    let mut vals: Vec<f64> = Vec::new();
    for y in y0..=y1 {
        for x in x0..=x1 {
            let p = img.get_pixel(x, y).0;
            if p[3] >= 200 {
                vals.push(luma(p));
            }
        }
    }
    if vals.len() < 6 {
        return None;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let cut = vals[((vals.len() - 1) as f32 * 0.35) as usize];
    let idx = |x: u32, y: u32| ((y - y0) * bw + (x - x0)) as usize;
    let mut mask = vec![false; (bw * bh) as usize];
    for y in y0..=y1 {
        for x in x0..=x1 {
            let p = img.get_pixel(x, y).0;
            mask[idx(x, y)] = p[3] >= 200 && luma(p) <= cut;
        }
    }
    let (cx0, cy0) = ((x0 + x1) as f32 * 0.5, (y0 + y1) as f32 * 0.5);
    let mut seen = vec![false; mask.len()];
    let mut queue: VecDeque<(u32, u32)> = VecDeque::new();
    let mut best: Option<(f32, u32, u32, u32, u32)> = None;
    for y in y0..=y1 {
        for x in x0..=x1 {
            let si = idx(x, y);
            if seen[si] || !mask[si] {
                continue;
            }
            seen[si] = true;
            queue.clear();
            queue.push_back((x, y));
            let (mut lx0, mut ly0, mut lx1, mut ly1) = (x, y, x, y);
            let mut count = 0u32;
            while let Some((px, py)) = queue.pop_front() {
                count += 1;
                lx0 = lx0.min(px);
                ly0 = ly0.min(py);
                lx1 = lx1.max(px);
                ly1 = ly1.max(py);
                let mut push = |nx: u32, ny: u32, seen: &mut Vec<bool>| {
                    if nx < x0 || nx > x1 || ny < y0 || ny > y1 {
                        return;
                    }
                    let i = idx(nx, ny);
                    if !seen[i] && mask[i] {
                        seen[i] = true;
                        queue.push_back((nx, ny));
                    }
                };
                if px > x0 {
                    push(px - 1, py, &mut seen);
                }
                if px < x1 {
                    push(px + 1, py, &mut seen);
                }
                if py > y0 {
                    push(px, py - 1, &mut seen);
                }
                if py < y1 {
                    push(px, py + 1, &mut seen);
                }
            }
            if count < 4 {
                continue;
            }
            let ccx = (lx0 + lx1) as f32 * 0.5;
            let ccy = (ly0 + ly1) as f32 * 0.5;
            let d = ((ccx - cx0).powi(2) + (ccy - cy0).powi(2)).sqrt();
            let score = count as f32 / (1.0 + d);
            if best.as_ref().is_none_or(|(s, ..)| score > *s) {
                best = Some((score, lx0, ly0, lx1, ly1));
            }
        }
    }
    best.map(|(_, lx0, ly0, lx1, ly1)| {
        (
            (lx0 + lx1) as f32 * 0.5,
            (ly0 + ly1) as f32 * 0.5,
            (lx1 - lx0 + 1) as f32,
            (ly1 - ly0 + 1) as f32,
        )
    })
}

/// 自动定位眼睛：在图片上半部找成对（或单个）暗色连通块，外扩成眼睛区域。
///
/// 返回归一化 `[x, y, w, h]`（相对裁边后的图片）。找不到成对暗区、或整体是
/// 纯色图标时返回 `None`——这类图没有可用的眼睛位置，不应硬做眨眼。
pub(crate) fn detect_eye_band(img: &image::RgbaImage) -> Option<EyeRects> {
    let (w, h) = img.dimensions();
    if w < 24 || h < 24 {
        return None;
    }
    let upper = ((h as f32 * 0.58) as u32).clamp(1, h);
    // 眼睛搜索范围限定在宠物主体内：抠图后残留的不透明碎片（水印、远处杂物、
    // JPEG 色块）虽然不透明，但不属于身体，其上的暗块不能作为眼睛候选。
    // 未抠图的照片没有 alpha，交给下面的 `subject_hint` 按边界颜色圈主体。
    let subject = subject_pixels(img);
    let comp_in_body = |comp: &[u32]| -> bool {
        match &subject {
            None => true,
            Some(subject) => {
                let inside = comp.iter().filter(|i| subject[**i as usize]).count();
                inside * 5 >= comp.len() * 4
            }
        }
    };
    // 区域版判定（按外接框采样）：用作镜像补眼、成对结果的最后一道主体检查。
    let box_in_body = |x0: u32, y0: u32, x1: u32, y1: u32| -> bool {
        let Some(subject) = &subject else {
            return true;
        };
        let (mut n, mut inside) = (0u32, 0u32);
        for y in y0..=y1.min(h - 1) {
            for x in x0..=x1.min(w - 1) {
                n += 1;
                if subject[(y * w + x) as usize] {
                    inside += 1;
                }
            }
        }
        n == 0 || inside * 5 >= n * 3
    };
    // 先找脸：只在脸部候选区里找眼睛与虹膜，身体花纹/领结/爪子不在搜索范围内。
    // 未抠图的照片先用边界颜色圈出主体，把背景（草地、衣服、人手）挡在搜索区外。
    let (fx0, fy0, fx1, fy1) = match subject_hint(img) {
        Some(s) => {
            let face_h = ((s.y1 - s.y0) as f32 * 0.62).max(1.0) as u32;
            let half = ((s.x1 - s.x0) as f32 * 0.55) as u32;
            (
                s.cx.saturating_sub(half),
                s.y0,
                (s.cx + half).min(w),
                (s.y0 + face_h).min(h),
            )
        }
        None => face_region(img),
    };
    let fy1 = fy1.min(upper);
    let mut lum_sum = 0.0;
    let mut opaque = 0u64;
    for y in 0..upper {
        for x in 0..w {
            let p = img.get_pixel(x, y).0;
            if p[3] < 200 {
                continue;
            }
            lum_sum += luma(p);
            opaque += 1;
        }
    }
    if opaque < 200 {
        return None;
    }
    let mean = lum_sum / opaque as f64;
    // 整张上半部就很暗时没有明暗对比，无法可靠判断。
    if mean < 24.0 {
        return None;
    }
    // Otsu 自适应阈值：比固定比例更能适应白毛/深色毛的宠物。
    let thresh = otsu_threshold(img, upper)?;
    // 局部背景亮度：只有「比周围明显更暗」的像素才算眼睛候选。
    // 这一步能压掉大面积的毛色阴影——它们整体偏暗但与周围差异不大，
    // 而眼睛/瞳孔在浅色毛上是非常突出的暗点。
    let radius = ((w.min(h) as f32 * 0.035).round() as u32).clamp(3, 16);
    let local = local_mean_upper(img, upper, radius);

    // 暗像素二值化后先闭运算填掉高光小孔，再开运算去掉细眉线/睫毛，
    // 避免眼睛和眉毛连成一大块后被整体丢弃。
    let mut mask = vec![false; (w * upper) as usize];
    for y in 0..upper {
        for x in 0..w {
            let p = img.get_pixel(x, y).0;
            if p[3] < 200 {
                continue;
            }
            let v = luma(p);
            let bg = local[(y * w + x) as usize] as f64;
            // 暗于全局阈值，且暗于局部背景（比例 + 最小差值双约束）。
            mask[(y * w + x) as usize] = v < thresh && v < bg * 0.72 && v < bg - 16.0;
        }
    }
    close_mask(&mut mask, w, upper);
    let opened = morph3(&morph3(&mask, w, upper, true), w, upper, false);
    mask.copy_from_slice(&opened);

    #[derive(Clone, Copy)]
    struct Blob {
        count: u32,
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        cx: f32,
        cy: f32,
        bw: f32,
        bh: f32,
        /// 连通块像素数 / 外接框面积。
        fill: f32,
        /// 短边 / 长边：眼睛通常接近圆形。
        round: f32,
        /// 外框一圈的平均亮度 / 框内平均亮度：眼睛被浅色毛发包围，比值偏高。
        ring: f32,
    }

    /// 脸部候选区：轮廓上半部。先定位脸，再只在脸里找眼睛。
    fn face_region(img: &image::RgbaImage) -> (u32, u32, u32, u32) {
        let (w, h) = img.dimensions();
        let mut rows = vec![0u32; h as usize];
        for (y, row) in rows.iter_mut().enumerate() {
            let mut n = 0u32;
            for x in 0..w {
                if img.get_pixel(x, y as u32).0[3] >= 200 {
                    n += 1;
                }
            }
            *row = n;
        }
        let max_row = rows.iter().copied().max().unwrap_or(0).max(1);
        // 头顶：第一行有明显宽度的不透明像素（跳过耳尖/细毛）。
        let head_top = rows
            .iter()
            .position(|&c| c as f32 >= max_row as f32 * 0.05)
            .unwrap_or(0) as u32;
        let face_h = ((h - head_top) as f32 * 0.62).max(1.0) as u32;
        let bottom = (head_top + face_h).min(h);
        // 水平中心：脸部上部不透明像素的重心。
        let band_end = (head_top + (face_h as f32 * 0.45) as u32).min(bottom);
        let (mut sum, mut n) = (0u64, 0u64);
        for y in head_top..band_end {
            for x in 0..w {
                if img.get_pixel(x, y).0[3] >= 200 {
                    sum += x as u64;
                    n += 1;
                }
            }
        }
        let cx = sum.checked_div(n).map_or(w / 2, |v| v as u32);
        let half = (w as f32 * 0.46) as u32;
        (
            cx.saturating_sub(half),
            head_top,
            (cx + half).min(w),
            bottom,
        )
    }

    /// 只剩一只眼可见时（侧脸，或另一只眼和黑毛混成一片），借鼻子把这只眼镜像到另一侧。
    /// 只对「可见眼明显偏离脸部中线」的正脸生效：侧脸时可见眼几乎就在中线附近，
    /// 另一只眼通常被鼻梁挡住，强行镜像只会凭空多画一个错误眼睑。
    fn mirror_eye_pair(
        img: &image::RgbaImage,
        blobs: &[Blob],
        face: (u32, u32, u32, u32),
    ) -> Option<(f64, Blob, Blob)> {
        let (w, h) = img.dimensions();
        let (fx0, _, fx1, _) = face;
        let face_cx = (fx0 as f32 + fx1 as f32) * 0.5;
        let mut best: Option<(f64, Blob, Blob)> = None;
        for eye in blobs {
            // 用来镜像的「可见眼」不能是细长条（眉毛、脸颊阴影、衣褶），
            // 也不能只是几个像素的碎点。
            if eye.round < 0.5 || eye.count < 40 {
                continue;
            }
            let offset = (eye.cx - face_cx).abs();
            // 可见眼必须明显偏离脸部中线，镜像才有意义：正脸时两眼分居中线两侧
            // （偏移约 0.15~0.3 个图宽），而侧脸时唯一可见的那只眼几乎就在中线附近，
            // 这时把嘴部镜像成「第二只眼」只会得到错误结果。
            if offset < w as f32 * 0.10 || offset > w as f32 * 0.30 {
                continue;
            }
            for nose in blobs {
                // 鼻子必须是有分量的暗块；几个像素的小碎点（胡须根部、嘴缝）
                // 会把镜像轴带偏，补出来的第二只眼会落得莫名其妙。
                if nose.count < 40 {
                    continue;
                }
                // 鼻子在眼睛下方、比眼睛更靠近脸部中线。
                if nose.cy <= eye.cy + eye.bh * 0.5 {
                    continue;
                }
                if (nose.cx - face_cx).abs() >= offset {
                    continue;
                }
                let dx = (nose.cx - eye.cx).abs();
                let dy = nose.cy - eye.cy;
                if dx < eye.bw * 0.9 || dx > eye.bw * 2.0 {
                    continue;
                }
                if dy < eye.bh * 1.8 || dy > eye.bh * 3.6 {
                    continue;
                }
                if nose.count * 3 < eye.count {
                    continue;
                }
                // 按鼻子中线镜像出另一只眼：必须落在脸内，且看起来确实像眼睛
                // （暗块，外圈明显更亮）。
                let mx = 2.0 * nose.cx - eye.cx;
                let my = eye.cy;
                let half_w = eye.bw * 0.5;
                let half_h = eye.bh * 0.5;
                if mx - half_w < fx0 as f32 || mx + half_w > fx1 as f32 {
                    continue;
                }
                if my - half_h < 0.0 || my + half_h > h as f32 {
                    continue;
                }
                let bw = eye.bw.max(2.0) as u32;
                let bh = eye.bh.max(2.0) as u32;
                let x0 = (mx - half_w).max(0.0) as u32;
                let y0 = (my - half_h).max(0.0) as u32;
                // 镜像位置必须像眼睛：暗块 + 外圈更亮（排除平坦的额头/脸颊）。
                if ring_ratio(img, x0, y0, bw, bh) < 1.03 {
                    continue;
                }
                let mirrored = Blob {
                    count: eye.count,
                    x0,
                    y0,
                    x1: x0 + bw - 1,
                    y1: y0 + bh - 1,
                    cx: mx,
                    cy: my,
                    bw: eye.bw,
                    bh: eye.bh,
                    fill: eye.fill,
                    round: eye.round,
                    ring: eye.ring,
                };
                let score = (eye.count + nose.count) as f64;
                if best.as_ref().is_none_or(|(s, _, _)| score > *s) {
                    let pair = if eye.cx <= mirrored.cx {
                        (*eye, mirrored)
                    } else {
                        (mirrored, *eye)
                    };
                    best = Some((score, pair.0, pair.1));
                }
            }
        }
        best
    }

    // 外框一圈与框内的亮度比。透明像素不参与统计。
    fn ring_ratio(img: &image::RgbaImage, x0: u32, y0: u32, bw: u32, bh: u32) -> f32 {
        let (w, h) = img.dimensions();
        let pad_x = (bw as f32 * 0.6).round() as u32;
        let pad_y = (bh as f32 * 0.6).round() as u32;
        let ex0 = x0.saturating_sub(pad_x);
        let ey0 = y0.saturating_sub(pad_y);
        let ex1 = (x0 + bw + pad_x).min(w);
        let ey1 = (y0 + bh + pad_y).min(h);
        let (mut in_sum, mut in_n, mut out_sum, mut out_n) = (0.0f64, 0u32, 0.0f64, 0u32);
        for y in ey0..ey1 {
            for x in ex0..ex1 {
                let p = img.get_pixel(x, y).0;
                if p[3] < 200 {
                    continue;
                }
                if x >= x0 && x < x0 + bw && y >= y0 && y < y0 + bh {
                    in_sum += luma(p);
                    in_n += 1;
                } else {
                    out_sum += luma(p);
                    out_n += 1;
                }
            }
        }
        if in_n == 0 || out_n == 0 {
            return 1.0;
        }
        (out_sum / out_n as f64 / (in_sum / in_n as f64).max(1.0)) as f32
    }

    let mut blobs: Vec<Blob> = Vec::new();
    let mut seen = vec![false; (w * upper) as usize];
    let mut queue: VecDeque<(u32, u32)> = VecDeque::new();
    let mut comp: Vec<u32> = Vec::new();
    for sy in fy0..fy1 {
        for sx in fx0..fx1 {
            let si = (sy * w + sx) as usize;
            if seen[si] || !mask[si] {
                continue;
            }
            seen[si] = true;
            queue.clear();
            comp.clear();
            queue.push_back((sx, sy));
            let (mut x0, mut y0, mut x1, mut y1) = (sx, sy, sx, sy);
            let mut count = 0u32;
            while let Some((x, y)) = queue.pop_front() {
                count += 1;
                comp.push(y * w + x);
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
                let mut push = |nx: u32, ny: u32, seen: &mut Vec<bool>| {
                    if nx < fx0 || nx >= fx1 || ny < fy0 || ny >= fy1 {
                        return;
                    }
                    let i = (ny * w + nx) as usize;
                    if !seen[i] && mask[i] {
                        seen[i] = true;
                        queue.push_back((nx, ny));
                    }
                };
                if x > fx0 {
                    push(x - 1, y, &mut seen);
                }
                if x + 1 < fx1 {
                    push(x + 1, y, &mut seen);
                }
                if y > fy0 {
                    push(x, y - 1, &mut seen);
                }
                if y + 1 < fy1 {
                    push(x, y + 1, &mut seen);
                }
            }
            if count < 6 {
                continue;
            }
            // 连通块必须基本落在主体里，否则就是背景碎片上的暗点。
            if !comp_in_body(&comp) {
                continue;
            }
            let bw = x1 - x0 + 1;
            let bh = y1 - y0 + 1;
            let fill = count as f32 / (bw * bh) as f32;
            let (fw, fh) = (bw as f32, bh as f32);
            // 两级候选：
            // 1) 严格：小、实心、近圆——多数正面照的瞳孔/眼窝；
            // 2) 放宽：大眼特写、虎斑/黑毛会把眼睛与周围深色毛发连成一大块，
            //    此时放宽尺寸与填充率，靠后面的成对约束与形状评分兜底。
            let ring = ring_ratio(img, x0, y0, bw, bh);
            let strict = count >= 6
                && fw >= w as f32 * 0.02
                && fw <= w as f32 * 0.12
                && fh >= h as f32 * 0.015
                && fh <= h as f32 * 0.075
                && fill >= 0.55;
            let relaxed = count >= 20
                && fw >= w as f32 * 0.02
                && fw <= w as f32 * 0.13
                && fh >= h as f32 * 0.015
                && fh <= h as f32 * 0.13
                && fill >= 0.42;
            // 3) 远景小眼睛：只有几个像素宽，但对比度极高（浅色毛上的深色眼珠）。
            //    常规下限会把它滤掉，而花纹杂物通常没有这么强的明暗对比。
            let tiny = count >= 12
                && fw >= w as f32 * 0.006
                && fw <= w as f32 * 0.05
                && fh >= h as f32 * 0.008
                && fh <= h as f32 * 0.05
                && fill >= 0.70
                && ring >= 1.8;
            if strict || relaxed || tiny {
                blobs.push(Blob {
                    count,
                    x0,
                    y0,
                    x1,
                    y1,
                    cx: (x0 + x1) as f32 * 0.5,
                    cy: (y0 + y1) as f32 * 0.5,
                    bw: fw,
                    bh: fh,
                    fill,
                    round: fw.min(fh) / fw.max(fh).max(1.0),
                    ring,
                });
                continue;
            }
            // 超大块（大眼特写被眼睑/阴影连成一片）：取最暗的核心当候选。
            let Some((ccnt, cx0, cy0, cx1, cy1)) = dark_core(img, &comp, w, upper) else {
                continue;
            };
            let cbw = cx1 - cx0 + 1;
            let cbh = cy1 - cy0 + 1;
            let cfw = cbw as f32;
            let cfh = cbh as f32;
            let cfill = ccnt as f32 / (cbw * cbh) as f32;
            let cround = cfw.min(cfh) / cfw.max(cfh).max(1.0);
            let cring = ring_ratio(img, cx0, cy0, cbw, cbh);
            // 眼睛常被眼睑/阴影连成一大块，此时取最暗的核心当候选。核心常是
            // 「高光 + 黑瞳孔」的环状，填充率天然偏低；只要足够圆、外圈明显更亮，
            // 仍按眼睛处理，否则大眼特写的眼睛会整块被丢弃。
            let core_ok = ccnt >= 8
                && cfw >= w as f32 * 0.010
                && cfw <= w as f32 * 0.18
                && cfh >= h as f32 * 0.010
                && cfh <= h as f32 * 0.10
                && (cfill >= 0.45 || (cfill >= 0.30 && cround >= 0.60 && cring >= 1.5));
            if !core_ok {
                continue;
            }
            blobs.push(Blob {
                count: ccnt,
                x0: cx0,
                y0: cy0,
                x1: cx1,
                y1: cy1,
                cx: (cx0 + cx1) as f32 * 0.5,
                cy: (cy0 + cy1) as f32 * 0.5,
                bw: cfw,
                bh: cfh,
                fill: cfill,
                round: cround,
                ring: cring,
            });
        }
    }

    // 大块候选常常把小候选整个包住（眼睛被并入眼窝/深色毛发），
    // 只保留面积更大的那块，避免同一只眼睛被重复配对。
    let overlap = |a: &Blob, b: &Blob| -> f32 {
        let ix0 = a.x0.max(b.x0);
        let iy0 = a.y0.max(b.y0);
        let ix1 = (a.x1 + 1).min(b.x1 + 1);
        let iy1 = (a.y1 + 1).min(b.y1 + 1);
        if ix1 <= ix0 || iy1 <= iy0 {
            return 0.0;
        }
        let inter = ((ix1 - ix0) * (iy1 - iy0)) as f32;
        let min_area = (a.bw * a.bh).min(b.bw * b.bh).max(1.0);
        inter / min_area
    };
    let keep: Vec<Blob> = blobs
        .iter()
        .enumerate()
        .filter(|(i, c)| {
            !blobs
                .iter()
                .enumerate()
                .any(|(j, d)| j != *i && d.count > c.count && overlap(c, d) > 0.8)
        })
        .map(|(_, c)| *c)
        .collect();
    let blobs = keep;

    // 眼睛几乎总在上半部：越往下越不可能是眼睑，避免把领结/毯子/胸口花纹配成一对。
    // 特写会占满画面，眼睛可能落在 45%~55% 高度；这类深位成对要求暗块总量足够大，
    // 用体重/花纹冒充的「深色大块」通常远小于真正的眼窝。
    let pair_cap = h as f32 * 0.45;
    let deep_cap = h as f32 * 0.55;
    let deep_min_count = w as f32 * h as f32 * 0.0035;
    // 眼睛也不该贴近左右画布边缘。
    let edge_factor = |b: &Blob| {
        if b.cx < w as f32 * 0.07 || b.cx > w as f32 * 0.93 {
            0.3f64
        } else {
            1.0f64
        }
    };
    // 成对评分：镜像相似度以外的所有先验都放在这里，供「直接成对」与
    // 「借鼻子镜像」两条路径共用，避免两边尺度不一致。
    let face_cx = (fx0 as f32 + fx1 as f32) * 0.5;
    let face_half = ((fx1 - fx0) as f32 * 0.5).max(1.0);
    let score_pair = |a: &Blob, b: &Blob| -> f64 {
        let mid_x = (a.cx + b.cx) * 0.5;
        let sym = (1.0 - ((mid_x - face_cx).abs() / face_half).min(1.0)).max(0.0) as f64;
        let width_sym = (a.bw.min(b.bw) / a.bw.max(b.bw).max(1.0)) as f64;
        let height_sym = (a.bh.min(b.bh) / a.bh.max(b.bh).max(1.0)) as f64;
        let y_prior = (1.0 - 0.5 * ((a.cy + b.cy) * 0.5) / h as f32).max(0.0) as f64;
        let ring = a.ring.min(b.ring).min(2.5) as f64;
        let shape = ((a.fill + b.fill) * 0.5 * (a.round + b.round) * 0.5) as f64;
        let mass = ((a.count + b.count) as f64).powf(0.7);
        let dy = (a.cy - b.cy).abs() as f64;
        mass * (0.55 + 0.45 * sym)
            * height_sym
            * width_sym
            * y_prior
            * ring
            * edge_factor(a)
            * edge_factor(b)
            * shape
            / (1.0 + dy)
    };
    // 未抠图的整张照片：画面顶部通常只剩背景/耳朵，眼睛几乎不会出现在最上方
    // 20% 里。这类图没有主体轮廓可依，宁可这次不眨眼，也不要在背景杂物上画眼睑。
    let has_alpha = img.pixels().any(|p| p[3] < 250);
    // 优先找左右成对、高度接近的暗块。
    let mut pair: Option<(f64, Blob, Blob)> = None;
    for i in 0..blobs.len() {
        for j in (i + 1)..blobs.len() {
            let (a, b) = if blobs[i].cx <= blobs[j].cx {
                (&blobs[i], &blobs[j])
            } else {
                (&blobs[j], &blobs[i])
            };
            let cy_mid = (a.cy + b.cy) * 0.5;
            if cy_mid > deep_cap {
                continue;
            }
            if cy_mid > pair_cap && ((a.count + b.count) as f32) < deep_min_count {
                continue;
            }
            let dy = (a.cy - b.cy).abs();
            if dy > h as f32 * 0.045 {
                continue;
            }
            // 成对眼睛应大致在同一水平线上（相对自身高度）。
            if dy > 0.7 * (a.bh + b.bh) * 0.5 {
                continue;
            }
            if a.ring < 1.15 || b.ring < 1.15 {
                continue;
            }
            // 细长的暗条（眉毛/胡须/耳朵边缘）不是眼睛，哪怕左右各有一条。
            if a.round < 0.45 || b.round < 0.45 {
                continue;
            }
            // 一只眼可能和周围深色毛发连成一大块，因此宽高比的容忍度要放宽；
            // 但仍要求两只眼睛高度接近，避免把「眼睛 + 另一处花纹」凑成一对。
            if a.bh.max(b.bh) > a.bh.min(b.bh) * 2.4 {
                continue;
            }
            let width_sym = a.bw.min(b.bw) / a.bw.max(b.bw).max(1.0);
            if width_sym < 0.30 {
                continue;
            }
            let gap = b.x0 as f32 - a.x1 as f32;
            if gap < 2.0 || gap > w as f32 * 0.24 {
                continue;
            }
            // 贴到画布最左/最右边缘的暗块不是眼睛：那是身体轮廓、耳根或残留背景，
            // 即使凑成「左右各一块」也不能成对（侧脸时另一只眼常在边缘外）。
            if edge_factor(a) < 0.5 || edge_factor(b) < 0.5 {
                continue;
            }
            // 两只眼睛之间有鼻梁，绝不会挤在一起：间距至少要有半个眼宽，
            // 否则「同一块花纹被切成的两半」也会被配成一对。
            let avg_w0 = (a.bw + b.bw) * 0.5;
            if gap < avg_w0 * 0.6 {
                continue;
            }
            if (b.x1 - a.x0 + 1) as f32 > w as f32 * 0.55 {
                continue;
            }
            // 两眼间距与眼睛宽度应成比例：眼睛都贴着鼻梁，间距约 1~3 个眼宽；
            // 耳根深色簇/分开的花纹间距会明显更大（实测缅因猫耳簇约 6 个眼宽）。
            let avg_w = (a.bw + b.bw) * 0.5;
            if gap / avg_w.max(1.0) > 4.5 {
                continue;
            }
            // 对称先验：成对眼睛应大致关于脸的中轴左右对称，且大小接近。
            // 中轴取「脸部搜索区」的中心而不是整图中心：宠物偏在画面一侧、
            // 或未抠图照片带了背景时，整图中心会把真实的一对眼睛判成不对称。
            let mid_x = (a.cx + b.cx) * 0.5;
            let face_cx = (fx0 as f32 + fx1 as f32) * 0.5;
            let face_half = ((fx1 - fx0) as f32 * 0.5).max(1.0);
            let sym = 1.0 - ((mid_x - face_cx).abs() / face_half).min(1.0);
            // 眼睛必须落在脸部区域内：偏离中轴太远的「成对暗块」是背景杂物。
            if sym < 0.25 {
                continue;
            }
            let height_sym = a.bh.min(b.bh) / a.bh.max(b.bh).max(1.0);
            let size_sym = (height_sym * width_sym) as f64;
            // 两只眼睛的大小必须接近：花纹/耳根这类「一大一小」的配对不可信。
            if size_sym < 0.30 {
                continue;
            }
            // 越低越不可能是眼睛。
            let score = score_pair(a, b);
            if !has_alpha && cy_mid < h as f32 * 0.20 {
                continue;
            }
            if pair.as_ref().is_none_or(|(s, _, _)| score > *s) {
                pair = Some((score, *a, *b));
            }
        }
    }

    // 暗块配不成对时（另一只眼被黑毛淹没、或侧脸只露一只眼），
    // 在脸部借鼻子做左右镜像补出另一只眼。
    let mirrored = mirror_eye_pair(img, &blobs, (fx0, fy0, fx1, fy1));
    let pair = pair.or(mirrored).or_else(|| {
        // 只找到一只高对比度的眼睛、也借不到鼻子时（另一只眼被大面积深色毛吞掉），
        // 关于脸部中线镜像出另一只，再把镜像位置吸附到附近最暗的一小片（真实瞳孔）。
        let eye = blobs
            .iter()
            .filter(|b| {
                b.ring >= 2.2
                    && b.round >= 0.6
                    && b.count >= 60
                    && b.cy <= h as f32 * 0.6
                    && (b.cx - face_cx).abs() >= w as f32 * 0.04
            })
            .max_by(|x, y| x.ring.total_cmp(&y.ring))?;
        let half_w = eye.bw * 0.5;
        let half_h = eye.bh * 0.5;
        let (sx, sy) = snap_dark_centroid(img, 2.0 * face_cx - eye.cx, eye.cy, eye.bw, eye.bh);
        let cx = sx.clamp(fx0 as f32 + half_w, fx1 as f32 - half_w);
        let cy = sy.clamp(half_h, h as f32 - half_h);
        let x0 = (cx - half_w).max(0.0) as u32;
        let y0 = (cy - half_h).max(0.0) as u32;
        let bw = eye.bw.max(2.0) as u32;
        let bh = eye.bh.max(2.0) as u32;
        let mirrored = Blob {
            count: eye.count,
            x0,
            y0,
            x1: x0 + bw - 1,
            y1: y0 + bh - 1,
            cx,
            cy,
            bw: eye.bw,
            bh: eye.bh,
            fill: eye.fill,
            round: eye.round,
            ring: ring_ratio(img, x0, y0, bw, bh),
        };
        // 镜像位置也得有明暗对比（确实是眼睛所在），且和可见眼结构相像，否则宁可不眨眼。
        if mirrored.ring < 1.15
            || patch_corr(
                img,
                (eye.cx, eye.cy, eye.bw),
                (mirrored.cx, mirrored.cy, mirrored.bw),
            ) < 0.25
        {
            return None;
        }
        let (a, b) = if eye.cx <= cx {
            (*eye, mirrored)
        } else {
            (mirrored, *eye)
        };
        Some((score_pair(&a, &b), a, b))
    });
    // 镜像补出的那只眼可能落到背景碎片上（主体外的暗色残留），
    // 成对结果必须两只都基本在主体内，否则退回“只眨可见的那只眼”。
    let pair = pair.filter(|(_, a, b)| {
        box_in_body(a.x0, a.y0, a.x1, a.y1) && box_in_body(b.x0, b.y0, b.x1, b.y1)
    });

    let bands: Vec<[f32; 4]> = if let Some((_, a, b)) = pair {
        // 每只眼睛单独一个眼睑，中间鼻梁完全不覆盖。
        // 先用暗核把眼框贴回瞳孔（暗块常把眉毛/深色毛发也算进去），两只眼睛共用
        // 同一尺寸：真实双眼大小接近，分别取尺寸会在眨眼时出现「一大一小」。
        let core = |blob: &Blob| {
            eye_core(img, blob.x0, blob.y0, blob.x1, blob.y1)
                .unwrap_or((blob.cx, blob.cy, blob.bw, blob.bh))
        };
        let (ca, cb) = (core(&a), core(&b));
        let eye_w = ((ca.2 + cb.2) * 0.5 * 1.7).clamp(w as f32 * 0.045, w as f32 * 0.135);
        let eye_h = ((ca.3 + cb.3) * 0.5 * 1.55).clamp(h as f32 * 0.02, h as f32 * 0.075);
        let rect_at = |c: (f32, f32, f32, f32)| {
            [
                (c.0 - eye_w * 0.5) / w as f32,
                (c.1 - eye_h * 0.5) / h as f32,
                eye_w / w as f32,
                eye_h / h as f32,
            ]
        };
        vec![rect_at(ca), rect_at(cb)]
    } else {
        // 侧脸/遮挡只有一只眼睛：在上半部挑「环形对比强、近圆、靠上」的暗块，
        // 而不是简单取最大块（胸口/毯子的深色块通常更大）。
        let single_cap = h as f32 * 0.40;
        let min_count = ((w as f32 * h as f32 * 0.0004) as u32).max(8);
        let best = blobs
            .iter()
            .filter(|b| b.cy <= single_cap && b.ring >= 1.1 && b.count >= min_count)
            .map(|b| {
                let ring = b.ring.min(2.5) as f64;
                let score = b.count as f64
                    * (1.0 - 0.6 * b.cy / h as f32) as f64
                    * ring
                    * ring
                    * b.round as f64
                    * b.fill as f64
                    * edge_factor(b);
                (score, b)
            })
            .max_by(|(s1, _), (s2, _)| s1.total_cmp(s2))
            .map(|(_, b)| b)?;
        // 单眼同样用暗核定尺寸：旧实现按暗块宽度 ×2 外扩，侧面照会盖到半张脸。
        let (cx, cy, cw, ch) = eye_core(img, best.x0, best.y0, best.x1, best.y1)
            .unwrap_or((best.cx, best.cy, best.bw, best.bh));
        let eye_w = (cw * 1.7).clamp(w as f32 * 0.04, w as f32 * 0.13);
        let eye_h = (ch * 1.6).clamp(h as f32 * 0.022, h as f32 * 0.09);
        vec![[
            (cx - eye_w * 0.5) / w as f32,
            (cy - eye_h * 0.5) / h as f32,
            eye_w / w as f32,
            eye_h / h as f32,
        ]]
    };
    let bands: Vec<[f32; 4]> = bands.into_iter().map(clamp_eye_rect).collect();
    // 眼睛区域里必须有足够多的不透明像素，避免把透明边角当眼睛。
    if bands.iter().any(|r| opaque_ratio(img, *r) < 0.55) {
        return None;
    }
    Some(bands)
}

/// 自动定位眼睛：优先用 RTMPose 的关键点，模型不可用或结果不可信时回落到色块算法。
fn auto_eye_rects(img: &image::RgbaImage) -> Option<EyeRects> {
    if let Some(pts) = super::rtmpose::eye_points(img) {
        if let Some(rects) = eye_rects_from_points(img, &pts) {
            log::debug!("宠物眼睛由 RTMPose 定位：{rects:?}");
            return Some(rects);
        }
    }
    detect_eye_band(img)
}

/// 把关键点给出的双眼中心扩成眼睑框：宽度按双眼间距估算，尺寸沿用色块算法的夹取范围。
fn eye_rects_from_points(img: &image::RgbaImage, pts: &[[f32; 2]]) -> Option<EyeRects> {
    let (w, h) = img.dimensions();
    let (wf, hf) = (w as f32, h as f32);
    let eye_w = if pts.len() >= 2 {
        ((pts[1][0] - pts[0][0]).abs() * wf * 0.62).clamp(wf * 0.045, wf * 0.135)
    } else {
        (wf * 0.09).clamp(wf * 0.045, wf * 0.135)
    };
    let eye_h = (eye_w * 0.55).clamp(hf * 0.02, hf * 0.075);
    let rects: EyeRects = pts
        .iter()
        .map(|p| {
            clamp_eye_rect([
                p[0] - eye_w * 0.5 / wf,
                p[1] - eye_h * 0.5 / hf,
                eye_w / wf,
                eye_h / hf,
            ])
        })
        .collect();
    // 眼框里必须有足够多的不透明像素，避免落到透明边角。
    if rects.iter().any(|r| opaque_ratio(img, *r) < 0.55) {
        return None;
    }
    Some(rects)
}

fn clamp_eye_rect(r: [f32; 4]) -> [f32; 4] {
    let w = r[2].clamp(0.02, 0.6);
    let h = r[3].clamp(0.02, 0.3);
    let x = r[0].clamp(0.0, 1.0 - w);
    let y = r[1].clamp(0.0, 1.0 - h);
    [x, y, w, h]
}

fn opaque_ratio(img: &image::RgbaImage, r: [f32; 4]) -> f32 {
    let (w, h) = img.dimensions();
    let x0 = (r[0] * w as f32) as u32;
    let y0 = (r[1] * h as f32) as u32;
    let x1 = ((r[0] + r[2]) * w as f32).min(w as f32) as u32;
    let y1 = ((r[1] + r[3]) * h as f32).min(h as f32) as u32;
    let mut n = 0u32;
    let mut opaque = 0u32;
    for y in y0..y1 {
        for x in x0..x1 {
            n += 1;
            if img.get_pixel(x, y).0[3] >= 200 {
                opaque += 1;
            }
        }
    }
    if n == 0 {
        return 0.0;
    }
    opaque as f32 / n as f32
}

/// 按列采样眼睛上方的毛色，供眼睑逐列上色（保留鼻梁白纹、花纹的横向变化）。
fn sample_lid_colors(img: &image::RgbaImage, rect: [f32; 4], cols: usize) -> Vec<Color32> {
    let (w, h) = img.dimensions();
    let x0 = rect[0] * w as f32;
    let y0 = rect[1] * h as f32;
    let ew = rect[2] * w as f32;
    let eh = rect[3] * h as f32;
    // 取眼睛上方一条带：从上睑再往上 1.1 倍眼高，到眼睛上沿稍上方。
    let ry0 = (y0 - eh * 0.30).max(0.0);
    let ry1 = (y0 - eh * 0.02).max(ry0 + 1.0).min(h as f32);
    // 眼睛两侧的毛色（狗/猫脸颊通常比额头更接近真实毛色），与上方采样各取一半。
    let side_y = ((y0 + eh * 0.5) as u32).min(h - 1);
    let sample_at = |x: f32| -> Option<[u8; 3]> {
        let x = x.clamp(0.0, w as f32 - 1.0) as u32;
        let p = img.get_pixel(x, side_y).0;
        (p[3] >= 180).then_some([p[0], p[1], p[2]])
    };
    let side = match (sample_at(x0 - ew * 0.25), sample_at(x0 + ew * 1.25)) {
        (Some(a), Some(b)) => Some([
            ((a[0] as u16 + b[0] as u16) / 2) as u8,
            ((a[1] as u16 + b[1] as u16) / 2) as u8,
            ((a[2] as u16 + b[2] as u16) / 2) as u8,
        ]),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let cols = cols.max(2);
    let mut out = Vec::with_capacity(cols);
    for i in 0..cols {
        let xn = (i as f32 + 0.5) / cols as f32;
        let xc = x0 + ew * xn;
        let mut acc = [0u64; 3];
        let mut n = 0u64;
        for y in (ry0 as u32)..(ry1 as u32) {
            for x in ((xc - 1.5).max(0.0) as u32)..=((xc + 1.5).min(w as f32 - 1.0) as u32) {
                let p = img.get_pixel(x, y).0;
                if p[3] < 180 {
                    continue;
                }
                for c in 0..3 {
                    acc[c] += p[c] as u64;
                }
                n += 1;
            }
        }
        if n == 0 {
            out.push(Color32::from_gray(128));
            continue;
        }
        let mut c = [(acc[0] / n) as u8, (acc[1] / n) as u8, (acc[2] / n) as u8];
        if let Some(s) = side {
            for k in 0..3 {
                c[k] = ((c[k] as u32 * 65 + s[k] as u32 * 35) / 100) as u8;
            }
        }
        out.push(Color32::from_rgb(c[0], c[1], c[2]));
    }
    out
}

fn with_alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

fn darken(c: Color32, k: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(
        (c.r() as f32 * k) as u8,
        (c.g() as f32 * k) as u8,
        (c.b() as f32 * k) as u8,
        c.a(),
    )
}

/// 呼吸纵向缩放：以 1 为基准上下浮动 ±1.5%。
fn breath_scale(t: f32, enabled: bool) -> f32 {
    if !enabled {
        return 1.0;
    }
    1.0 + BREATH_AMPLITUDE * (std::f32::consts::TAU * t / BREATH_PERIOD).sin()
}

/// 摆动角度（弧度，±1°）。
fn sway_angle(t: f32, enabled: bool) -> f32 {
    if !enabled {
        return 0.0;
    }
    SWAY_RADIANS * (std::f32::consts::TAU * t / SWAY_PERIOD).sin()
}

/// 眨眼进度 0..1：闭合（0–35%，缓入）、保持（35–50%）、睁开（50–100%，缓出）。
///
/// 间隔按 3.2/5.4/4.1/6.6 秒循环（均落在 3–7 秒），避免机械式等间隔。
fn blink_amount(t: f32, enabled: bool) -> f32 {
    if !enabled {
        return 0.0;
    }
    const INTERVALS: [f32; 4] = [3.2, 5.4, 4.1, 6.6];
    const PERIOD: f32 = 19.3;
    let local = t.rem_euclid(PERIOD);
    let mut acc = 0.0;
    for interval in INTERVALS {
        if local < acc + interval {
            let phase = (local - acc) / interval;
            let blink_fraction = BLINK_SECS / interval;
            if phase >= blink_fraction {
                return 0.0;
            }
            let p = phase / blink_fraction;
            return if p < 0.35 {
                // 缓入：先慢后快，避免眼皮突然跳下来。
                let x = p / 0.35;
                0.5 - 0.5 * (std::f32::consts::PI * x).cos()
            } else if p < 0.5 {
                1.0
            } else {
                // 睁开比闭合稍慢。
                let x = (p - 0.5) / 0.5;
                0.5 + 0.5 * (std::f32::consts::PI * x).cos()
            };
        }
        acc += interval;
    }
    0.0
}

/// 测试用：`DESKNEAT_PET_BLINK_PHASE` 固定眨眼进度（0=睁眼，0.5=半闭，1=闭眼）。
fn forced_blink_phase() -> Option<f32> {
    use std::sync::OnceLock;
    static V: OnceLock<Option<f32>> = OnceLock::new();
    *V.get_or_init(|| {
        std::env::var("DESKNEAT_PET_BLINK_PHASE")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .map(|v| v.clamp(0.0, 1.0))
    })
}

/// 测试用：`DESKNEAT_PET_DEBUG_EYES=1` 在宠物上画出眼睛区域红框。
fn debug_eyes() -> bool {
    use std::sync::OnceLock;
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| {
        std::env::var("DESKNEAT_PET_DEBUG_EYES")
            .map(|v| v.trim() == "1")
            .unwrap_or(false)
    })
}

/// 测试用：`DESKNEAT_PET_ANIM_T` 固定动画时间，便于逐帧对比身体是否移动。
fn forced_anim_time() -> Option<f32> {
    use std::sync::OnceLock;
    static V: OnceLock<Option<f32>> = OnceLock::new();
    *V.get_or_init(|| {
        std::env::var("DESKNEAT_PET_ANIM_T")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
    })
}

/// 点击压扁回弹：前 180ms 内纵向 0.9 → 1.0，横向 1.05 → 1.0。
fn squash_scale(since: Option<Instant>, now: Instant) -> (f32, f32) {
    let Some(at) = since else {
        return (1.0, 1.0);
    };
    let p = (now.duration_since(at).as_secs_f32() / SQUASH_SECS).clamp(0.0, 1.0);
    let amount = 1.0 - p;
    (1.0 - 0.10 * amount, 1.0 + 0.05 * amount)
}

/// 漫游用的随机种子（纳秒 + 秒，避免同一帧内多次调用得到相同值）。
fn random_seed() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64 ^ (d.as_secs() << 20))
        .unwrap_or(0)
}

/// 线性同余把种子映射到 `[0, 1)`。
fn rand01(seed: u64) -> f32 {
    let x = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    ((x >> 40) as f32) / (1u64 << 24) as f32
}

/// 两段漫游之间的随机间隔（秒）。
fn wander_gap(seed: u64) -> f32 {
    WANDER_MIN_GAP + rand01(seed) * (WANDER_MAX_GAP - WANDER_MIN_GAP)
}

/// 朝目标走一步；返回新位置与是否已到达。
fn wander_advance(from: (f32, f32), to: (f32, f32), step: f32) -> ((f32, f32), bool) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let dist = (dx * dx + dy * dy).sqrt();
    if dist <= step.max(1e-3) {
        return (to, true);
    }
    (
        (from.0 + dx / dist * step, from.1 + dy / dist * step),
        false,
    )
}

/// 帧索引：循环片段取模，单次片段夹到最后一帧。
fn frame_index(len: usize, fps: u32, elapsed: f32, once: bool) -> usize {
    if len == 0 {
        return 0;
    }
    let fps = fps.clamp(MIN_FPS, MAX_FPS);
    let step = (elapsed.max(0.0) * fps as f32) as usize;
    if once {
        step.min(len - 1)
    } else {
        step % len
    }
}

/// 单次片段是否已播完（按帧数 × 帧时长计算）。
fn clip_finished(len: usize, fps: u32, elapsed: f32) -> bool {
    if len == 0 {
        return true;
    }
    let fps = fps.clamp(MIN_FPS, MAX_FPS);
    elapsed.max(0.0) * fps as f32 >= len as f32
}

/// 状态推进：React 在没有片段或播完后回到 Idle。
fn advance_state(state: PetState, has_react: bool, react_done: bool) -> PetState {
    if state == PetState::React && (!has_react || react_done) {
        PetState::Idle
    } else {
        state
    }
}

fn recap_allowed(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|at| now.duration_since(at) >= RECAP_COOLDOWN)
}

/// 在显示器工作区集合里夹取窗口位置，保证整窗可见且不压任务栏。
fn clamp_to_areas(pos: (f32, f32), size: Vec2, areas: &[PxRect], primary: PxRect) -> (f32, f32) {
    let areas = if areas.is_empty() {
        std::slice::from_ref(&primary)
    } else {
        areas
    };
    let center = (pos.0 + size.x * 0.5, pos.1 + size.y * 0.5);
    let area = areas
        .iter()
        .find(|a| {
            center.0 >= a.x as f32
                && center.0 <= a.right() as f32
                && center.1 >= a.y as f32
                && center.1 <= a.bottom() as f32
        })
        .or_else(|| {
            areas.iter().min_by(|a, b| {
                let da = (a.x as f32 + a.w as f32 * 0.5 - center.0).powi(2)
                    + (a.y as f32 + a.h as f32 * 0.5 - center.1).powi(2);
                let db = (b.x as f32 + b.w as f32 * 0.5 - center.0).powi(2)
                    + (b.y as f32 + b.h as f32 * 0.5 - center.1).powi(2);
                da.total_cmp(&db)
            })
        });
    let Some(area) = area else {
        return primary_clamp(pos, size, primary);
    };
    clamp_in_area(pos, size, *area)
}

fn clamp_in_area(pos: (f32, f32), size: Vec2, area: PxRect) -> (f32, f32) {
    let max_x = (area.right() as f32 - size.x).max(area.x as f32);
    let max_y = (area.bottom() as f32 - size.y).max(area.y as f32);
    (
        pos.0.clamp(area.x as f32, max_x),
        pos.1.clamp(area.y as f32, max_y),
    )
}

fn primary_clamp(pos: (f32, f32), size: Vec2, area: PxRect) -> (f32, f32) {
    clamp_in_area(pos, size, area)
}

/// 点所在的工作区；找不到时用主屏。
fn area_at(center: (f32, f32), areas: &[PxRect], primary: PxRect) -> PxRect {
    areas
        .iter()
        .find(|a| {
            center.0 >= a.x as f32
                && center.0 <= a.right() as f32
                && center.1 >= a.y as f32
                && center.1 <= a.bottom() as f32
        })
        .copied()
        .unwrap_or(primary)
}

/// 视线目标点：光标在宠物所在屏幕就用光标；在别的屏幕则退到离它最近的工作区中心，
/// 避免归一化后直接打满成「死盯一边」；没有光标时用宠物所在屏幕中心。
fn gaze_point(cursor: Option<(i32, i32)>, pet_area: PxRect, areas: &[PxRect]) -> (f32, f32) {
    let center_of = |a: &PxRect| (a.x as f32 + a.w as f32 * 0.5, a.y as f32 + a.h as f32 * 0.5);
    let Some((cx, cy)) = cursor else {
        return center_of(&pet_area);
    };
    let inside = cx as f32 >= pet_area.x as f32
        && cx as f32 <= pet_area.right() as f32
        && cy as f32 >= pet_area.y as f32
        && cy as f32 <= pet_area.bottom() as f32;
    if inside {
        return (cx as f32, cy as f32);
    }
    let nearest = areas.iter().min_by(|a, b| {
        let da = (center_of(a).0 - cx as f32).powi(2) + (center_of(a).1 - cy as f32).powi(2);
        let db = (center_of(b).0 - cx as f32).powi(2) + (center_of(b).1 - cy as f32).powi(2);
        da.total_cmp(&db)
    });
    nearest.map_or_else(|| center_of(&pet_area), center_of)
}

/// 由视线目标算（倾斜角、横向位移、纵向位移）；位移单位是点，上限为高度的 1.5%。
fn gaze_follow(
    gaze: (f32, f32),
    center: (f32, f32),
    half: (f32, f32),
    height_pt: f32,
    enabled: bool,
) -> (f32, f32, f32) {
    if !enabled {
        return (0.0, 0.0, 0.0);
    }
    let nx = ((gaze.0 - center.0) / half.0.max(1.0)).clamp(-1.0, 1.0);
    let ny = ((gaze.1 - center.1) / half.1.max(1.0)).clamp(-1.0, 1.0);
    let max_off = GAZE_OFFSET_RATIO * height_pt.max(0.0);
    // 纵向只取一半，避免上下抽动过于抢眼。
    (GAZE_ANGLE_MAX * nx, max_off * nx, max_off * ny * 0.5)
}

/// 气泡位置：优先放在宠物上方，放不下就放下方，最后夹回工作区。
/// 气泡按卡片上限排版后的内容：`cut` 表示文本被截断（悬停可看全文）。
#[derive(Clone)]
enum FittedKind {
    Say {
        text: String,
        cut: bool,
    },
    Due {
        items: Vec<(String, bool)>,
        more: bool,
    },
    Recap,
}

/// 排版结果：绘制用内容 + 卡片尺寸（pt）。
struct FittedBubble {
    kind: FittedKind,
    size: Vec2,
}

/// 气泡内边距（与绘制时的 `S3` 一致）。
const BUBBLE_PAD: f32 = crate::ui::tokens::S3;

/// 量一段文本在给定宽度下换行后的高度（pt）。
fn text_height(ctx: &egui::Context, text: &str, size: f32, wrap: f32) -> f32 {
    ctx.fonts_mut(|f| {
        f.layout(
            text.to_owned(),
            egui::FontId::proportional(size),
            Color32::WHITE,
            wrap,
        )
        .rect
        .height()
    })
}

/// 把文本裁到最多 `max_lines` 行，超出补省略号；返回（文本, 是否截断）。
fn fit_lines(
    ctx: &egui::Context,
    text: &str,
    size: f32,
    wrap: f32,
    max_lines: usize,
) -> (String, bool) {
    let font = egui::FontId::proportional(size);
    let rows = |s: &str| {
        ctx.fonts_mut(|f| {
            f.layout(s.to_owned(), font.clone(), Color32::WHITE, wrap)
                .rows
                .len()
        })
    };
    if rows(text) <= max_lines {
        return (text.to_owned(), false);
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let mut s: String = chars[..mid].iter().collect();
        s.push('…');
        if rows(&s) <= max_lines {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut s: String = chars[..lo].iter().collect();
    s.push('…');
    (s, true)
}

/// 按内容算气泡尺寸：高度随文字增长，超过上限才截断（截断后可悬停看全文）。
fn fit_bubble(ctx: &egui::Context, kind: &BubbleKind) -> FittedBubble {
    match kind {
        BubbleKind::Say(text) => {
            let body = crate::ui::tokens::T_BODY;
            let wrap = 260.0 - BUBBLE_PAD * 2.0;
            let line_h = text_height(ctx, "国", body, wrap).max(1.0);
            let max_lines =
                (((SAY_MAX_H - BUBBLE_PAD * 2.0 - 4.0) / line_h).floor() as usize).max(1);
            let (shown, cut) = fit_lines(ctx, text, body, wrap, max_lines);
            let h = (text_height(ctx, &shown, body, wrap) + BUBBLE_PAD * 2.0 + 4.0)
                .clamp(64.0, SAY_MAX_H);
            FittedBubble {
                kind: FittedKind::Say { text: shown, cut },
                size: Vec2::new(260.0, h),
            }
        }
        BubbleKind::Due { items, total, .. } => {
            let wrap = 300.0 - BUBBLE_PAD * 2.0;
            // 固定部分：内边距 + 标题 + 间距 + 按钮两行。
            let fixed = BUBBLE_PAD * 2.0 + 18.0 + 2.0 + 6.0 + 60.0;
            let avail = (DUE_MAX_H - fixed).max(18.0);
            let mut shown: Vec<(String, bool)> = Vec::new();
            let mut need = 0.0f32;
            for item in items.iter().take(3) {
                // 单条最多两行，超出显示省略号并可悬停看全文。
                let (text, cut) = fit_lines(ctx, &item.text, 12.0, wrap, 2);
                let h = text_height(ctx, &text, 12.0, wrap) + 4.0;
                // 后面还有条数时要给「…等 N 项」留一行。
                let reserve = if *total > shown.len() + 1 { 15.0 } else { 0.0 };
                if need + h + reserve > avail {
                    break;
                }
                shown.push((text, cut));
                need += h;
            }
            let more = *total > shown.len();
            let h = (fixed + need + if more { 15.0 } else { 0.0 }).clamp(120.0, DUE_MAX_H);
            FittedBubble {
                kind: FittedKind::Due { items: shown, more },
                size: Vec2::new(300.0, h),
            }
        }
        BubbleKind::Recap { .. } => FittedBubble {
            kind: FittedKind::Recap,
            size: Vec2::new(300.0, 96.0),
        },
    }
}

fn bubble_position(
    pet: (f32, f32),
    pet_size: Vec2,
    bubble: Vec2,
    areas: &[PxRect],
    primary: PxRect,
) -> (f32, f32) {
    const GAP: f32 = 10.0;
    let center_x = pet.0 + pet_size.x * 0.5;
    let mut x = center_x - bubble.x * 0.5;
    let mut y = pet.1 - bubble.y - GAP;
    let area = areas
        .iter()
        .find(|a| {
            center_x >= a.x as f32
                && center_x <= a.right() as f32
                && pet.1 >= a.y as f32
                && pet.1 <= a.bottom() as f32
        })
        .copied()
        .unwrap_or(primary);
    if y < area.y as f32 {
        y = pet.1 + pet_size.y + GAP;
    }
    x = x.clamp(
        area.x as f32,
        (area.right() as f32 - bubble.x).max(area.x as f32),
    );
    y = y.clamp(
        area.y as f32,
        (area.bottom() as f32 - bubble.y).max(area.y as f32),
    );
    (x, y)
}

/// 用可旋转的纹理网格绘制宠物（egui 的 `image()` 只能画轴对齐矩形）。
fn paint_rotated_texture(
    painter: &egui::Painter,
    texture: egui::TextureId,
    rect: Rect,
    angle: f32,
    tint: Color32,
) {
    let c = rect.center();
    let (sin, cos) = angle.sin_cos();
    let rot = |p: Pos2| {
        let d = p - c;
        Pos2::new(c.x + d.x * cos - d.y * sin, c.y + d.x * sin + d.y * cos)
    };
    let mut mesh = egui::Mesh::with_texture(texture);
    let base = mesh.vertices.len() as u32;
    let uv = [
        (Pos2::new(0.0, 0.0), rect.left_top()),
        (Pos2::new(1.0, 0.0), rect.right_top()),
        (Pos2::new(1.0, 1.0), rect.right_bottom()),
        (Pos2::new(0.0, 1.0), rect.left_bottom()),
    ];
    for (uv, pos) in uv {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: rot(pos),
            uv,
            color: tint,
        });
    }
    mesh.indices
        .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    painter.add(egui::Shape::mesh(mesh));
}

/// 只在眼睛区域画上下眼睑，身体与其余像素完全不动。
///
/// `amount` 0=睁眼、1=闭眼。上睑从眼睛上沿滑下，睑缘是一条向下鼓的弧线；
/// 颜色逐列取自眼睛上方的毛色，因此鼻梁白纹、花纹不会被打断。整张纹理不做缩放。
fn paint_eye_lids(painter: &egui::Painter, pet: Rect, angle: f32, eye: &EyeArt, amount: f32) {
    if amount <= 0.02 {
        return;
    }
    for lid in &eye.lids {
        paint_one_lid(painter, pet, angle, lid, amount);
    }
}

fn paint_one_lid(painter: &egui::Painter, pet: Rect, angle: f32, lid: &EyeLid, amount: f32) {
    if lid.edge.len() < 2 {
        return;
    }
    let c = pet.center();
    let (sin, cos) = angle.sin_cos();
    let rot = |p: Pos2| {
        let d = p - c;
        Pos2::new(c.x + d.x * cos - d.y * sin, c.y + d.x * sin + d.y * cos)
    };
    let ex0 = pet.left() + lid.rect[0] * pet.width();
    let ey0 = pet.top() + lid.rect[1] * pet.height();
    let ew = lid.rect[2] * pet.width();
    let eh = lid.rect[3] * pet.height();
    let cx = ex0 + ew * 0.5;
    let cy = ey0 + eh * 0.5;
    let rx = ew * 0.50;
    let ry = eh * 0.46;
    let travel = amount.clamp(0.0, 1.0);
    let cols = lid.edge.len();
    let column_color =
        |tn: f32| lid.edge[((tn * (cols - 1) as f32).round() as usize).min(cols - 1)];
    const STEPS: usize = 18;

    // 上眼睑：沿眼睛上缘的椭圆弧，睑缘是一条从眼角到眼角、中间下压的弧线。
    // 两端自然收尖，不会出现矩形贴片。
    let mut upper = egui::Mesh::default();
    for i in 0..=STEPS {
        let tn = i as f32 / STEPS as f32;
        let theta = std::f32::consts::PI + std::f32::consts::PI * tn;
        let arc = Pos2::new(cx + rx * theta.cos(), cy + ry * theta.sin());
        let bulge = (std::f32::consts::PI * tn).sin().powf(0.75);
        let edge_y = cy + ry * (0.05 + 0.65 * travel) * bulge;
        let ec = column_color(tn);
        let base = upper.vertices.len() as u32;
        upper.vertices.push(egui::epaint::Vertex {
            pos: rot(arc),
            uv: egui::Pos2::ZERO,
            color: with_alpha(darken(ec, 0.93), (120.0 + 110.0 * travel) as u8),
        });
        upper.vertices.push(egui::epaint::Vertex {
            pos: rot(Pos2::new(cx + rx * theta.cos(), edge_y)),
            uv: egui::Pos2::ZERO,
            color: with_alpha(ec, (125.0 + 105.0 * travel) as u8),
        });
        if i > 0 {
            let p = base - 2;
            upper
                .indices
                .extend_from_slice(&[p, p + 1, base, base, p + 1, base + 1]);
        }
    }
    painter.add(egui::Shape::mesh(upper));

    // 睑缘褶皱线：沿上睑下缘画一条更深的细线。
    let mut crease = Vec::with_capacity(STEPS + 1);
    for i in 0..=STEPS {
        let tn = i as f32 / STEPS as f32;
        let bulge = (std::f32::consts::PI * tn).sin().powf(0.75);
        let edge_y = cy + ry * (0.05 + 0.65 * travel) * bulge;
        crease.push(rot(Pos2::new(
            cx + rx * (std::f32::consts::PI + std::f32::consts::PI * tn).cos(),
            edge_y,
        )));
    }
    let avg = {
        let n = lid.edge.len() as u32;
        let r = lid.edge.iter().map(|c| c.r() as u32).sum::<u32>() / n;
        let g = lid.edge.iter().map(|c| c.g() as u32).sum::<u32>() / n;
        let b = lid.edge.iter().map(|c| c.b() as u32).sum::<u32>() / n;
        Color32::from_rgba_unmultiplied(r as u8, g as u8, b as u8, 170)
    };
    painter.add(egui::Shape::line(
        crease,
        egui::Stroke::new(1.2, darken(avg, 0.55)),
    ));

    // 下眼睑：沿眼睛下缘轻轻上抬，闭合时与上睑合拢。
    if travel > 0.35 {
        let mut lower = egui::Mesh::default();
        for i in 0..=STEPS {
            let tn = i as f32 / STEPS as f32;
            let theta = std::f32::consts::PI * tn;
            let arc = Pos2::new(cx + rx * theta.cos(), cy + ry * theta.sin());
            let bulge = (std::f32::consts::PI * tn).sin().powf(0.75);
            let edge_y = cy + ry * (1.0 - 0.16 * travel * bulge);
            let ec = column_color(tn);
            let base = lower.vertices.len() as u32;
            lower.vertices.push(egui::epaint::Vertex {
                pos: rot(Pos2::new(cx + rx * theta.cos(), edge_y)),
                uv: egui::Pos2::ZERO,
                color: darken(ec, 0.95),
            });
            lower.vertices.push(egui::epaint::Vertex {
                pos: rot(arc),
                uv: egui::Pos2::ZERO,
                color: darken(ec, 0.88),
            });
            if i > 0 {
                let p = base - 2;
                lower
                    .indices
                    .extend_from_slice(&[p, p + 1, base, base, p + 1, base + 1]);
            }
        }
        painter.add(egui::Shape::mesh(lower));
    }
}
/// 绘制圆角卡片底；`border` 为 `None` 时不描边（气泡不要那圈亮线）。
fn paint_card(ui: &egui::Ui, rect: Rect, pal: &theme::Palette, border: Option<Color32>) {
    // 与弹窗/菜单统一浮层底板（r14 + 1px 边框）。
    let bg = crate::ui::tokens::overlay_bg(pal.dark);
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(theme::RADIUS_MD), bg);
    if let Some(color) = border {
        ui.painter().rect_stroke(
            rect,
            egui::CornerRadius::same(theme::RADIUS_MD),
            egui::Stroke::new(1.0, color),
            egui::StrokeKind::Inside,
        );
    }
}

/// 气泡/菜单视口共用的构建参数。
fn popup_builder(title: &str, pos: (f32, f32), size: Vec2, pp: f32) -> egui::ViewportBuilder {
    crate::ui::viewport_builder(true)
        .with_title(title)
        .with_decorations(false)
        .with_resizable(false)
        .with_always_on_top()
        .with_taskbar(false)
        .with_active(false)
        .with_inner_size(size)
        .with_position(egui::pos2(pos.0 / pp, pos.1 / pp))
}

impl super::DeskApp {
    /// 每帧绘制宠物、气泡与右键菜单；配置关闭时不创建视口（窗口随之销毁）。
    pub(super) fn show_pet(&mut self) {
        let now = Instant::now();
        let ctx = self.ctx.clone();
        // 锁屏探测放在所有绘制早退之前：宠物被关闭或素材缺失时也要及时更新锁屏状态，
        // 否则「锁屏期间暂停置顶」会一直挂着，解锁后宠物不再回到置顶层。
        self.pet.probe_session_lock(now, &ctx);
        if !self.cfg.pet.enabled {
            self.pet.hide();
            return;
        }
        let pcfg = self.cfg.pet.clone();
        let animations = self.cfg.desktop.animations;
        self.pet.ensure_loaded(&ctx, &pcfg);
        self.pet.ensure_script(&pcfg);
        if !self.pet.available() {
            self.pet.hide();
            return;
        }

        let pp = self.scale.max(1.0);
        let primary = crate::platform::desktop::primary_work_area();
        let areas: Vec<PxRect> = if self.monitors.is_empty() {
            vec![primary]
        } else {
            self.monitors.iter().map(|m| m.work).collect()
        };
        // 弹簧步长：首帧/刚显示时为 0，弹簧保持初始姿态。
        let dt = self.pet.tick(now);

        // 帧内只读一次环境变量（测试用），避免每帧解析。
        let forced_phase = forced_blink_phase();
        let forced_t = forced_anim_time();
        let fps = pcfg.fps.clamp(MIN_FPS, MAX_FPS);
        let anim_t = forced_t.unwrap_or_else(|| {
            self.pet
                .anim_start
                .get_or_insert(now)
                .elapsed()
                .as_secs_f32()
        });

        // 状态机：React 片段播完后自动回 Idle，再按状态选当前帧。
        let react_elapsed = self
            .pet
            .react_start
            .map_or(0.0, |at| now.duration_since(at).as_secs_f32());
        let react_available = self.pet.loaded.as_ref().is_some_and(|l| l.react.is_some());
        let react_done = self
            .pet
            .loaded
            .as_ref()
            .and_then(|l| l.react.as_ref())
            .is_none_or(|clip| clip_finished(clip.frames.len(), fps, react_elapsed));
        let state = advance_state(self.pet.state, react_available, react_done);
        // 长时间无交互后打瞌睡；点一下立即醒来（on_click 里处理）。
        let state =
            if state == PetState::Idle && pcfg.sleep && animations && self.pet.sleep_due(now) {
                PetState::Sleep
            } else {
                state
            };
        self.pet.state = state;

        let (tex_id, aspect, eye) = {
            let Some(loaded) = self.pet.loaded.as_ref() else {
                return;
            };
            let (clip, elapsed) = match state {
                PetState::React => match loaded.react.as_ref() {
                    Some(clip) => (clip, react_elapsed),
                    None => (&loaded.idle, anim_t),
                },
                PetState::Sleep => match loaded.sleep.as_ref() {
                    Some(clip) => (clip, anim_t),
                    None => (&loaded.idle, anim_t),
                },
                PetState::Idle => (&loaded.idle, anim_t),
            };
            let idx = frame_index(clip.frames.len(), fps, elapsed, clip.once);
            let frame = &clip.frames[idx];
            (frame.texture.id(), loaded.aspect, frame.eye.clone())
        };
        let height_pt = pcfg.height_pt.clamp(48.0, 512.0);
        let width_pt = height_pt * aspect;
        let size_pt = Vec2::new(width_pt + PAD_PT * 2.0, height_pt + PAD_PT * 2.0);
        // 位置/夹取用物理像素；窗口创建后会有真实尺寸，下一帧按真实尺寸再夹一次。
        let size_px = size_pt * pp;
        let mut pos = self.pet.ensure_pos(&pcfg, size_px, &areas, primary);
        // 空闲漫游：拖拽/提示气泡/右键菜单期间暂停。
        if pcfg.wander
            && animations
            && state == PetState::Idle
            && self.pet.drag.is_none()
            && self.pet.bubble.is_none()
            && !self.pet.menu_open
        {
            self.pet.wander_step(now, dt, size_px, &areas, primary);
            pos = self.pet.pos.unwrap_or(pos);
        }
        // 视线跟随：光标相对宠物中心的归一化偏移，转成倾斜与小额位移。
        let pet_center_px = (pos.0 + size_px.x * 0.5, pos.1 + size_px.y * 0.5);
        let pet_area = area_at(pet_center_px, &areas, primary);
        let gaze = gaze_follow(
            gaze_point(native::cursor_pos(), pet_area, &areas),
            pet_center_px,
            (size_px.x * 0.5, size_px.y * 0.5),
            height_pt,
            animations && state != PetState::Sleep,
        );
        let pos_pt = egui::pos2(pos.0 / pp, pos.1 / pp);

        let viewport_id = egui::ViewportId::from_hash_of("deskneat-pet");
        let builder = crate::ui::viewport_builder(true)
            .with_title(native::PET_TITLE)
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_active(false)
            .with_inner_size(size_pt)
            .with_position(pos_pt);

        let mut click = false;
        let mut open_menu = false;
        let mut drag_end: Option<(f32, f32)> = None;
        let rt = &mut self.pet;

        ctx.show_viewport_immediate(viewport_id, builder, |ui, _class| {
            native::ensure_style(native::PET_TITLE, true);
            let full = ui.max_rect();
            let pp_actual = ui.ctx().pixels_per_point().max(0.5);
            rt.pp = pp_actual;
            rt.window_px = full.size() * pp_actual;
            let resp = ui.interact(
                full,
                egui::Id::unique("deskneat-pet-body"),
                egui::Sense::click_and_drag(),
            );
            if resp.clicked() {
                click = true;
            }
            if resp.secondary_clicked() {
                open_menu = true;
            }

            let t = anim_t;
            // 眨眼只在确实定位到眼睛、且总开关打开时启用；不再整图缩放。
            let blink_enabled = animations && pcfg.blink && eye.is_some();
            let blink = forced_phase.unwrap_or_else(|| {
                if state == PetState::Sleep && blink_enabled {
                    1.0
                } else {
                    blink_amount(t, blink_enabled)
                }
            });
            let breathing = breath_scale(t, animations);
            let (sq_x, sq_y) = squash_scale(rt.squash_at, now);
            let sway = sway_angle(t, animations);
            // 动作脚本叠加在呼吸/视线之上；播完自动失效。
            let action = rt.action_pose(now, height_pt);
            let (act_sx, act_sy, act_angle, act_dx, act_dy) = action.map_or(
                (1.0, 1.0, 0.0, 0.0, 0.0),
                |a| (a.scale_x, a.scale_y, a.angle, a.dx, a.dy),
            );

            // 各通道走弹簧：动画关闭时目标天然归零，并用更硬的弹簧快速回正。
            let (freq, damping) = if animations {
                (SPRING_FREQ, SPRING_DAMPING)
            } else {
                (SPRING_STIFF_FREQ, 1.0)
            };
            let sx = rt.spring_sx.step(sq_x * act_sx, dt, freq, damping);
            let sy = rt
                .spring_sy
                .step(breathing * sq_y * act_sy, dt, freq, damping);
            let angle = rt
                .spring_angle
                .step(sway + gaze.0 + act_angle, dt, freq, damping);
            let off_x = rt.spring_off_x.step(gaze.1 + act_dx, dt, freq, damping);
            let off_y = rt.spring_off_y.step(gaze.2 + act_dy, dt, freq, damping);

            let pad = PAD_PT;
            let center_x = full.center().x + off_x;
            let base_h = height_pt.min(full.height() - pad * 2.0);
            let h = (base_h * sy).max(1.0);
            let w = (h * aspect.max(0.01) * sx).max(1.0);
            let bottom = full.bottom() - pad + off_y;
            let rect = Rect::from_min_max(
                egui::pos2(center_x - w * 0.5, bottom - h),
                egui::pos2(center_x + w * 0.5, bottom),
            );
            paint_rotated_texture(ui.painter(), tex_id, rect, angle, Color32::WHITE);
            if let Some(eye) = &eye {
                paint_eye_lids(ui.painter(), rect, angle, eye, blink);
                if debug_eyes() {
                    for lid in &eye.lids {
                        let r = Rect::from_min_size(
                            egui::pos2(
                                rect.left() + lid.rect[0] * rect.width(),
                                rect.top() + lid.rect[1] * rect.height(),
                            ),
                            egui::vec2(lid.rect[2] * rect.width(), lid.rect[3] * rect.height()),
                        );
                        ui.painter().rect_stroke(
                            r,
                            0.0,
                            egui::Stroke::new(1.5, Color32::RED),
                            egui::StrokeKind::Inside,
                        );
                    }
                }
            }
            if !rt.logged_metrics {
                rt.logged_metrics = true;
                log::info!(
                    "宠物视口：pp={pp_actual:.2}，点尺寸={:.1}x{:.1}，设定高度={height_pt:.0}pt，绘制高度={:.1}pt",
                    full.width(),
                    full.height(),
                    h
                );
            }

            // 拖动：用全局光标算位移，窗口移动不会污染窗口内坐标。
            if resp.drag_started() {
                rt.last_active = Some(now);
                rt.wander_target = None;
                if let Some(c) = native::cursor_pos() {
                    rt.drag = Some(DragState {
                        start_cursor: c,
                        win_pos: pos,
                        moved: false,
                    });
                }
            }
            if let Some(drag) = rt.drag.as_mut() {
                if let Some(c) = native::cursor_pos() {
                    let dx = (c.0 - drag.start_cursor.0) as f32;
                    let dy = (c.1 - drag.start_cursor.1) as f32;
                    if !drag.moved && (dx.abs() > DRAG_THRESHOLD_PX || dy.abs() > DRAG_THRESHOLD_PX)
                    {
                        drag.moved = true;
                    }
                    if drag.moved {
                        let want = (drag.win_pos.0 + dx, drag.win_pos.1 + dy);
                        let clamped = clamp_to_areas(want, size_px, &areas, primary);
                        rt.pos = Some(clamped);
                        if let Some(hwnd) = native::pet_hwnd() {
                            native::move_window(hwnd, clamped.0, clamped.1);
                        }
                    }
                }
                // 用全局按键状态兜底：鼠标在窗口外松开时 egui 可能收不到抬起事件。
                let released = !native::left_down() || ui.input(|i| !i.pointer.primary_down());
                if released || resp.drag_stopped() {
                    if drag.moved {
                        drag_end = rt.pos;
                    }
                    rt.drag = None;
                }
            }

            // 外部移动（DPI 变化/系统恢复）后把窗口拉回记录坐标，并按真实尺寸重新夹取。
            if rt.drag.is_none() {
                if let Some(hwnd) = native::pet_hwnd() {
                    if let Some(r) = native::outer_rect(hwnd) {
                        let actual = Vec2::new(r.w as f32, r.h as f32);
                        let want = clamp_to_areas(rt.pos.unwrap_or(pos), actual, &areas, primary);
                        rt.pos = Some(want);
                        if (r.x as f32 - want.0).abs() > 1.5 || (r.y as f32 - want.1).abs() > 1.5 {
                            native::move_window(hwnd, want.0, want.1);
                        }
                    }
                }
            }
        });

        if click {
            let has_react = self.pet.loaded.as_ref().is_some_and(|l| l.react.is_some());
            self.pet.on_click(&pcfg.click_lines, now, has_react);
        }
        if open_menu {
            self.pet.menu_open = true;
            self.pet.wake(now);
        }
        if let Some(pos) = drag_end {
            self.cfg.pet.x = Some(pos.0);
            self.cfg.pet.y = Some(pos.1);
            self.persist();
            log::info!("桌面宠物位置已记住：{},{}", pos.0, pos.1);
        }

        // 抑制探测 + 气泡队列推进：阻塞期间到期提醒转未读积压，解除后补汇总。
        self.pet.probe_suppression(now);
        self.pet.tick_bubbles(now);

        let pp_view = self.pet.pp.max(0.5);
        self.show_pet_bubble(&areas, primary, pp_view, now);
        self.show_pet_menu(&areas, primary, pp_view, now);

        // 压扁回弹期间用 16ms 刷新（约 60fps）保证点击反馈顺滑；其余时间 33ms 省电。
        let squashing = self
            .pet
            .squash_at
            .is_some_and(|at| now.duration_since(at).as_secs_f32() < SQUASH_SECS);
        self.ctx.request_repaint_after(if squashing {
            Duration::from_millis(16)
        } else {
            Duration::from_millis(33)
        });
    }

    /// 到期/点击提示气泡（独立小视口，画在宠物上方或下方）。
    fn show_pet_bubble(&mut self, areas: &[PxRect], primary: PxRect, pp: f32, now: Instant) {
        // 用延迟视口承载气泡：窗口只在有气泡时显示，隐藏时 eframe 不做 egui pass、
        // 不清屏也不 swap（每帧开销≈0）；首次显示的建窗/建 GL 表面发生在主视口这一帧
        // 绘制之后，不会像即时视口那样卡住点击那一帧。
        let active = self.pet.bubble.is_some();
        let kind = self
            .pet
            .bubble
            .as_ref()
            .map(|b| b.kind.clone())
            .unwrap_or(BubbleKind::Say(String::new()));
        let fitted = if active {
            fit_bubble(&self.ctx, &kind)
        } else {
            // 无气泡时不排版（省掉每帧的字体测量）。
            FittedBubble {
                kind: FittedKind::Say {
                    text: String::new(),
                    cut: false,
                },
                size: Vec2::new(260.0, 64.0),
            }
        };
        let pet_pos = self.pet.pos.unwrap_or((0.0, 0.0));
        let pet_size = self.pet.window_px;
        let pal = self.pal;

        let (size_pt, pos) = if active {
            // 尺寸由内容排版得出（高度随文字增长，超过上限才截断）。
            let size_px = fitted.size * pp;
            (
                fitted.size,
                bubble_position(pet_pos, pet_size, size_px, areas, primary),
            )
        } else {
            // 保留点击提示的尺寸，避免气泡真正出现时再触发窗口 resize。
            (Vec2::new(260.0, 64.0), (-10000.0, -10000.0))
        };

        let ctx = self.ctx.clone();
        let viewport_id = egui::ViewportId::from_hash_of("deskneat-pet-bubble");
        let builder = popup_builder(native::BUBBLE_TITLE, pos, size_pt, pp).with_visible(active);
        let state = Arc::new(Mutex::new(BubblePaint {
            kind: kind.clone(),
            fit: fitted.kind.clone(),
            pal,
            hovered: false,
            dismiss: false,
            mute: false,
            snooze: Vec::new(),
            view_box: None,
        }));
        {
            let state = Arc::clone(&state);
            ctx.show_viewport_deferred(viewport_id, builder, move |ui, _class| {
                native::ensure_style(native::BUBBLE_TITLE, false);
                let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
                let full = ui.max_rect();
                paint_card(ui, full, &g.pal, None);
                g.hovered = ui.rect_contains_pointer(full);
                let pal = g.pal;
                let kind = g.kind.clone();
                let fit = g.fit.clone();
                let box_id = match &kind {
                    BubbleKind::Due { box_id, .. } => Some(box_id.clone()),
                    BubbleKind::Recap { box_id, .. } => box_id.clone(),
                    BubbleKind::Say(_) => None,
                };
                let mut dismiss = false;
                let mut snooze: Vec<DueLine> = Vec::new();
                let mut view_box: Option<String> = None;
                let mut mute = false;
                let inner = full.shrink(crate::ui::tokens::S3);
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(inner)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                    |ui| {
                        // 气泡按钮与设置页统一：28 高、10px 圆角。
                        ui.spacing_mut().interact_size.y = 28.0;
                        ui.spacing_mut().button_padding = egui::vec2(10.0, 4.0);
                        match &kind {
                            BubbleKind::Say(full_text) => {
                                ui.add_space(2.0);
                                let (text, cut) = match &fit {
                                    FittedKind::Say { text, cut } => (text.as_str(), *cut),
                                    _ => (full_text.as_str(), false),
                                };
                                let label = ui.label(
                                    egui::RichText::new(text)
                                        .size(crate::ui::tokens::T_BODY)
                                        .color(pal.text)
                                        .strong(),
                                );
                                if cut {
                                    label.on_hover_text(full_text);
                                }
                            }
                            BubbleKind::Due { items, total, .. } => {
                                ui.label(
                                    egui::RichText::new(crate::i18n::tr("待办到期"))
                                        .size(12.5)
                                        .color(pal.accent)
                                        .strong(),
                                );
                                ui.add_space(2.0);
                                let (shown, more) = match &fit {
                                    FittedKind::Due { items, more, .. } => {
                                        (items.as_slice(), *more)
                                    }
                                    _ => (&[][..], false),
                                };
                                for (idx, (text, cut)) in shown.iter().enumerate() {
                                    let label = ui.label(
                                        egui::RichText::new(text).size(12.0).color(pal.text),
                                    );
                                    if *cut {
                                        if let Some(orig) = items.get(idx) {
                                            label.on_hover_text(&orig.text);
                                        }
                                    }
                                }
                                if more {
                                    ui.label(
                                        egui::RichText::new(crate::i18n::trf(
                                            "…等 {} 项",
                                            &[&total],
                                        ))
                                        .size(11.5)
                                        .color(pal.text_dim),
                                    );
                                }
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    if ui.button(crate::i18n::tr("稍后提醒")).clicked() {
                                        snooze = items.clone();
                                        dismiss = true;
                                    }
                                    if ui.button(crate::i18n::tr("安静 1 小时")).clicked() {
                                        mute = true;
                                        dismiss = true;
                                    }
                                });
                                ui.horizontal(|ui| {
                                    if ui.button(crate::i18n::tr("查看待办")).clicked() {
                                        view_box = items.iter().find_map(|i| {
                                            (!i.box_id.is_empty()).then(|| i.box_id.clone())
                                        });
                                        dismiss = true;
                                    }
                                    if ui.button(crate::i18n::tr("知道了")).clicked() {
                                        dismiss = true;
                                    }
                                });
                            }
                            BubbleKind::Recap { count, .. } => {
                                ui.label(
                                    egui::RichText::new(crate::i18n::trf(
                                        "刚才有 {} 项待办到期",
                                        &[&count],
                                    ))
                                    .size(12.5)
                                    .color(pal.text)
                                    .strong(),
                                );
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    if ui.button(crate::i18n::tr("安静 1 小时")).clicked() {
                                        mute = true;
                                        dismiss = true;
                                    }
                                    if ui.button(crate::i18n::tr("查看待办")).clicked() {
                                        view_box = box_id.clone();
                                        dismiss = true;
                                    }
                                    if ui.button(crate::i18n::tr("知道了")).clicked() {
                                        dismiss = true;
                                    }
                                });
                            }
                        }
                    },
                );
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    dismiss = true;
                }
                g.dismiss |= dismiss;
                g.mute |= mute;
                if !snooze.is_empty() {
                    g.snooze = snooze;
                }
                if view_box.is_some() {
                    g.view_box = view_box;
                }
            });
        }
        if active {
            // 延迟视口不跟随父视口重绘：有气泡时补一次，保证内容/位置同步。
            ctx.request_repaint_of(viewport_id);
        }
        let (dismiss, mute, snooze, view_box, hovered) = {
            let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
            let out = (
                g.dismiss,
                g.mute,
                std::mem::take(&mut g.snooze),
                g.view_box.take(),
                g.hovered,
            );
            g.dismiss = false;
            g.mute = false;
            g.hovered = false;
            out
        };
        if hovered {
            // 悬停时顺延，避免看到一半消失。
            if let Some(b) = self.pet.bubble.as_mut() {
                b.until = b.until.max(now + Duration::from_secs(1));
            }
        }

        if dismiss {
            self.pet.bubble = None;
        }
        if mute {
            self.pet.muted_until = Some(now + MUTE_DURATION);
            self.pet.bubble = None;
            self.toast_msg(crate::i18n::tr("宠物已安静 1 小时，期间不弹到期提示"));
            log::info!("桌面宠物安静 1 小时（气泡）");
        }
        if !snooze.is_empty() {
            for item in &snooze {
                if let Some(idx) = self.cfg.boxes.iter().position(|b| b.id == item.box_id) {
                    self.snooze_todo(idx, &item.todo_id);
                }
            }
        }
        if let Some(box_id) = view_box {
            self.activate_todo_box(&box_id);
        }
    }

    /// 右键菜单：安静 1 小时 / 查看待办 / 隐藏宠物 / 打开设置。
    fn show_pet_menu(&mut self, areas: &[PxRect], primary: PxRect, pp: f32, now: Instant) {
        if !self.pet.menu_open {
            return;
        }
        let pet_pos = self.pet.pos.unwrap_or((0.0, 0.0));
        let pet_size = self.pet.window_px;
        let size_pt = Vec2::new(188.0, 132.0);
        let size_px = size_pt * pp;
        const GAP: f32 = 8.0;
        let mut pos = (pet_pos.0 + pet_size.x + GAP, pet_pos.1 - size_px.y * 0.25);
        // 右侧放不下就改放左侧。
        let area = areas
            .iter()
            .find(|a| pet_pos.0 >= a.x as f32 && pet_pos.0 <= a.right() as f32)
            .copied()
            .unwrap_or(primary);
        if pos.0 + size_px.x > area.right() as f32 {
            pos.0 = pet_pos.0 - size_px.x - GAP;
        }
        pos = clamp_to_areas(pos, size_px, areas, primary);

        // 点菜单外任意位置关闭（宠物窗口不抢焦点，无法靠失焦事件）。
        let ldown = native::left_down();
        if ldown && !self.pet.menu_lbtn_prev {
            if let Some((cx, cy)) = native::cursor_pos() {
                let inside = cx as f32 >= pos.0
                    && cx as f32 <= pos.0 + size_px.x
                    && cy as f32 >= pos.1
                    && cy as f32 <= pos.1 + size_px.y;
                if !inside {
                    self.pet.menu_open = false;
                }
            }
        }
        self.pet.menu_lbtn_prev = ldown;
        if !self.pet.menu_open {
            return;
        }

        let pal = self.pal;
        let border = if pal.dark {
            Color32::from_white_alpha(36)
        } else {
            Color32::from_black_alpha(28)
        };
        let mut mute = false;
        let mut view_todo = false;
        let mut hide = false;
        let mut settings = false;
        let ctx = self.ctx.clone();
        let viewport_id = egui::ViewportId::from_hash_of("deskneat-pet-menu");
        let builder = popup_builder(native::MENU_TITLE, pos, size_pt, pp);
        let rt = &mut self.pet;
        ctx.show_viewport_immediate(viewport_id, builder, |ui, _class| {
            native::ensure_style(native::MENU_TITLE, false);
            let full = ui.max_rect();
            paint_card(ui, full, &pal, Some(border));
            let inner = full.shrink(8.0);
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(inner)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    let width = ui.available_width();
                    let muted = rt.muted(now);
                    let mute_label = crate::i18n::tr(if muted {
                        "取消安静"
                    } else {
                        "安静 1 小时"
                    });
                    if ui
                        .add_sized([width, 26.0], egui::Button::new(mute_label))
                        .clicked()
                    {
                        mute = true;
                    }
                    if ui
                        .add_sized(
                            [width, 26.0],
                            egui::Button::new(crate::i18n::tr("查看待办")),
                        )
                        .clicked()
                    {
                        view_todo = true;
                    }
                    if ui
                        .add_sized(
                            [width, 26.0],
                            egui::Button::new(crate::i18n::tr("隐藏宠物")),
                        )
                        .clicked()
                    {
                        hide = true;
                    }
                    if ui
                        .add_sized(
                            [width, 26.0],
                            egui::Button::new(crate::i18n::tr("打开设置")),
                        )
                        .clicked()
                    {
                        settings = true;
                    }
                },
            );
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                rt.menu_open = false;
            }
        });

        if mute {
            self.pet.menu_open = false;
            if self.pet.muted(now) {
                self.pet.muted_until = None;
                self.pet.bubble = None;
                self.toast_msg(crate::i18n::tr("已取消安静"));
                log::info!("桌面宠物取消安静");
            } else {
                self.pet.muted_until = Some(now + MUTE_DURATION);
                self.pet.bubble = None;
                self.toast_msg(crate::i18n::tr("宠物已安静 1 小时，期间不弹到期提示"));
                log::info!("桌面宠物安静 1 小时");
            }
        }
        if view_todo {
            self.pet.menu_open = false;
            match self.first_todo_box_id() {
                Some(id) => self.activate_todo_box(&id),
                None => self.toast_msg(crate::i18n::tr("当前没有待办盒")),
            }
        }
        if hide {
            self.pet.menu_open = false;
            self.cfg.pet.enabled = false;
            self.persist();
            self.toast_msg(crate::i18n::tr("桌面宠物已隐藏（可在设置页重新启用）"));
        }
        if settings {
            self.pet.menu_open = false;
            self.open_settings();
        }
    }

    /// 首个未关闭的待办盒：右键「查看待办」在没有具体提醒时的落点。
    fn first_todo_box_id(&self) -> Option<String> {
        self.cfg
            .boxes
            .iter()
            .find(|b| b.kind == crate::config::BoxKind::Todo && !b.closed)
            .map(|b| b.id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn img(w: u32, h: u32, fill: [u8; 4]) -> image::RgbaImage {
        image::RgbaImage::from_pixel(w, h, Rgba(fill))
    }

    #[test]
    fn keying_removes_border_but_keeps_enclosed_same_color() {
        // 白底 + 蓝色边框 + 内部白色区域：泛洪只能删外圈，不能打穿内部。
        let mut im = img(9, 9, [255, 255, 255, 255]);
        for x in 0..9 {
            for y in 0..9 {
                if (2..7).contains(&x) && (2..7).contains(&y) {
                    im.put_pixel(x, y, Rgba([30, 60, 200, 255]));
                }
            }
        }
        assert!(key_background(&mut im, 18, 32));
        assert_eq!(im.get_pixel(0, 0).0[3], 0, "外圈背景应被抠掉");
        assert_eq!(im.get_pixel(4, 4).0[3], 255, "内部同色区域必须保留");
    }

    #[test]
    fn keying_respects_existing_alpha() {
        let mut im = img(4, 4, [0, 0, 0, 0]);
        assert!(!key_background(&mut im, 18, 32), "已有 alpha 不再抠背景");
    }

    #[test]
    fn bubbles_play_in_queue_order() {
        let now = Instant::now();
        let mut rt = PetRuntime::default();
        rt.enqueue(BubbleKind::Say("甲".into()), SAY_DWELL, now);
        rt.enqueue(BubbleKind::Say("乙".into()), SAY_DWELL, now);
        rt.tick_bubbles(now);
        assert!(matches!(
            rt.bubble.as_ref().map(|b| &b.kind),
            Some(BubbleKind::Say(t)) if t == "甲"
        ));
        assert_eq!(rt.queue.len(), 1, "第二条应留在队列里");
        // 第一条播完后接着播第二条，不会被覆盖丢失。
        rt.tick_bubbles(now + SAY_DWELL + Duration::from_millis(10));
        assert!(matches!(
            rt.bubble.as_ref().map(|b| &b.kind),
            Some(BubbleKind::Say(t)) if t == "乙"
        ));
        assert!(rt.queue.is_empty());
    }

    #[test]
    fn due_bubble_does_not_overwrite_saying() {
        let now = Instant::now();
        let mut rt = PetRuntime::default();
        rt.enqueue(BubbleKind::Say("陪你待会儿".into()), SAY_DWELL, now);
        rt.tick_bubbles(now);
        rt.push_due_items(
            &[("b1".to_string(), "t1".to_string(), "写周报".to_string())],
            now,
        );
        assert!(matches!(
            rt.bubble.as_ref().map(|b| &b.kind),
            Some(BubbleKind::Say(_))
        ));
        assert_eq!(rt.queue.len(), 1, "到期卡片应排队，而不是顶掉提示语");
        assert!(matches!(
            rt.queue.front().map(|b| &b.kind),
            Some(BubbleKind::Due { .. })
        ));
    }

    #[test]
    fn muted_due_becomes_unread_then_recaps() {
        let now = Instant::now();
        let mut rt = PetRuntime {
            muted_until: Some(now + Duration::from_secs(60)),
            ..Default::default()
        };
        rt.push_due_items(
            &[
                ("b1".to_string(), "t1".to_string(), "写周报".to_string()),
                ("b1".to_string(), "t2".to_string(), "回邮件".to_string()),
            ],
            now,
        );
        assert!(rt.bubble.is_none(), "安静时段不弹气泡");
        assert_eq!(rt.unread, 2);
        rt.tick_bubbles(now + Duration::from_secs(10));
        assert!(rt.bubble.is_none(), "仍处于安静时段");
        // 静音结束：补一次汇总。
        rt.tick_bubbles(now + Duration::from_secs(61));
        assert!(matches!(
            rt.bubble.as_ref().map(|b| &b.kind),
            Some(BubbleKind::Recap { count: 2, .. })
        ));
        assert_eq!(rt.unread, 0);
    }

    #[test]
    fn recap_cooldown_keeps_backlog() {
        let now = Instant::now();
        let mut rt = PetRuntime {
            last_recap: Some(now),
            ..Default::default()
        };
        rt.add_unread(3, "b1".into());
        // 冷却期内：不补提示，但计数保留。
        rt.tick_bubbles(now + Duration::from_secs(60));
        assert!(rt.bubble.is_none());
        assert_eq!(rt.unread, 3);
        // 冷却结束：补一次合并提示。
        rt.tick_bubbles(now + RECAP_COOLDOWN + Duration::from_secs(1));
        assert!(matches!(
            rt.bubble.as_ref().map(|b| &b.kind),
            Some(BubbleKind::Recap { count: 3, .. })
        ));
        assert_eq!(rt.unread, 0);
    }

    #[test]
    fn lock_absorbs_pending_due_bubble() {
        let now = Instant::now();
        let mut rt = PetRuntime::default();
        rt.push_due_items(
            &[("b1".to_string(), "t1".to_string(), "写周报".to_string())],
            now,
        );
        rt.tick_bubbles(now);
        assert!(rt.bubble.is_some());
        // 锁屏：在播的到期卡片转入未读积压。
        rt.locked = true;
        rt.tick_bubbles(now + Duration::from_secs(1));
        assert!(rt.bubble.is_none());
        assert_eq!(rt.unread, 1);
        // 解锁后补汇总。
        rt.locked = false;
        rt.tick_bubbles(now + Duration::from_secs(2));
        assert!(matches!(
            rt.bubble.as_ref().map(|b| &b.kind),
            Some(BubbleKind::Recap { count: 1, .. })
        ));
    }

    #[test]
    fn crop_finds_visible_bounds() {
        let mut im = img(10, 10, [0, 0, 0, 0]);
        for x in 3..7 {
            for y in 2..8 {
                im.put_pixel(x, y, Rgba([1, 2, 3, 255]));
            }
        }
        let out = crop_alpha(&im).expect("应有可见像素");
        assert_eq!(out.dimensions(), (4, 6));
    }

    #[test]
    fn crop_ignores_far_specks() {
        let mut im = img(20, 20, [0, 0, 0, 0]);
        for x in 3..7 {
            for y in 2..8 {
                im.put_pixel(x, y, Rgba([1, 2, 3, 255]));
            }
        }
        // 远处一个孤立噪点，不应把画布撑大。
        im.put_pixel(18, 18, Rgba([1, 2, 3, 255]));
        let out = crop_alpha(&im).expect("应有主体");
        assert_eq!(out.dimensions(), (4, 6));
    }

    #[test]
    fn fully_transparent_image_has_no_crop() {
        assert!(crop_alpha(&img(8, 8, [0, 0, 0, 0])).is_none());
    }

    #[test]
    fn eye_detection_finds_two_dark_blobs() {
        // 透明底 + 浅色身体 + 上半部两个暗色眼睛。
        let mut im = img(200, 260, [0, 0, 0, 0]);
        for x in 40..160 {
            for y in 30..240 {
                im.put_pixel(x, y, Rgba([220, 180, 140, 255]));
            }
        }
        for cx in [80u32, 120] {
            for x in (cx - 4)..(cx + 4) {
                for y in 90..102 {
                    im.put_pixel(x, y, Rgba([35, 25, 20, 255]));
                }
            }
        }
        let rects = detect_eye_band(&im).expect("应定位到双眼");
        assert_eq!(rects.len(), 2, "双眼应拆成两个眼睑：{rects:?}");
        let left = rects[0];
        let right = rects[1];
        assert!(
            left[0] < 80.0 / 200.0 && left[0] + left[2] > 76.0 / 200.0,
            "左框应覆盖左眼：{left:?}"
        );
        assert!(
            right[0] < 124.0 / 200.0 && right[0] + right[2] > 120.0 / 200.0,
            "右框应覆盖右眼：{right:?}"
        );
        assert!(left[1] < 90.0 / 260.0, "上边界应在眼睛上方");
        assert!(left[1] + left[3] > 102.0 / 260.0, "下边界应在眼睛下方");
    }

    #[test]
    fn eye_detection_rejects_flat_icons() {
        let mut im = img(40, 40, [0, 0, 0, 0]);
        for x in 8..32 {
            for y in 8..32 {
                im.put_pixel(x, y, Rgba([70, 110, 200, 255]));
            }
        }
        assert!(
            detect_eye_band(&im).is_none(),
            "纯色图标没有眼睛，不应硬定位"
        );
        assert!(detect_eye_band(&img(40, 40, [80, 80, 80, 255])).is_none());
    }

    #[test]
    fn otsu_threshold_separates_dark_eyes_from_fur() {
        let mut im = img(80, 40, [0, 0, 0, 0]);
        for x in 5..75 {
            for y in 5..35 {
                im.put_pixel(x, y, Rgba([235, 225, 210, 255]));
            }
        }
        for x in 30..50 {
            for y in 12..24 {
                im.put_pixel(x, y, Rgba([20, 15, 12, 255]));
            }
        }
        let t = otsu_threshold(&im, 40).expect("有明暗对比应给出阈值");
        assert!(t > 30.0 && t < 220.0, "阈值应落在明暗之间：{t}");
        // 亮度单一的区域没有可比阈值。
        assert!(otsu_threshold(&img(40, 40, [128, 128, 128, 255]), 40).is_none());
    }

    #[test]
    fn closed_mask_bridges_one_pixel_gap() {
        let (w, h) = (5u32, 5u32);
        let mut mask = vec![false; (w * h) as usize];
        mask[(2 * w + 1) as usize] = true;
        mask[(2 * w + 3) as usize] = true;
        close_mask(&mut mask, w, h);
        assert!(mask[(2 * w + 2) as usize], "1px 断裂应被闭运算连通");
        assert!(!mask[0], "空白角落应保持为空");
    }

    #[test]
    fn eye_vote_averages_stable_detections() {
        let a: EyeRects = vec![[0.40, 0.30, 0.10, 0.05], [0.60, 0.30, 0.10, 0.05]];
        let b: EyeRects = vec![[0.40, 0.32, 0.10, 0.05], [0.60, 0.32, 0.10, 0.05]];
        let dets = vec![Some(a.clone()), Some(a.clone()), Some(b)];
        let voted = vote_eye_detections(&dets).expect("多数帧一致应投票成功");
        assert_eq!(voted.len(), 2);
        assert!((voted[0][1] - 0.3067).abs() < 0.01, "voted={voted:?}");
    }

    #[test]
    fn eye_vote_rejects_inconsistent_detections() {
        let a: EyeRects = vec![[0.40, 0.30, 0.10, 0.05], [0.60, 0.30, 0.10, 0.05]];
        let far: EyeRects = vec![[0.05, 0.60, 0.10, 0.05], [0.85, 0.60, 0.10, 0.05]];
        let dets = vec![Some(a.clone()), Some(far), None];
        assert!(
            vote_eye_detections(&dets).is_none(),
            "坐标互相矛盾时不应硬投票"
        );
        // 两帧完全一致时直接采用。
        assert!(vote_eye_detections(&[Some(a.clone()), Some(a)]).is_some());
    }

    #[test]
    fn lid_colors_sample_fur_above_eyes_per_column() {
        let mut im = img(40, 40, [0, 0, 0, 0]);
        for x in 5..35 {
            for y in 5..35 {
                im.put_pixel(x, y, Rgba([200, 160, 120, 255]));
            }
        }
        // 左半边额头是白毛，右半边是深棕毛；眼睛本身是黑的。
        for x in 12..22 {
            for y in 8..13 {
                im.put_pixel(x, y, Rgba([240, 240, 240, 255]));
            }
        }
        for x in 22..32 {
            for y in 8..13 {
                im.put_pixel(x, y, Rgba([90, 60, 40, 255]));
            }
        }
        for x in 14..26 {
            for y in 14..22 {
                im.put_pixel(x, y, Rgba([20, 20, 20, 255]));
            }
        }
        let rect = [13.0 / 40.0, 13.0 / 40.0, 14.0 / 40.0, 10.0 / 40.0];
        let cols = sample_lid_colors(&im, rect, 8);
        assert_eq!(cols.len(), 8);
        assert!(cols[0].r() > 200, "左侧应采到白毛：{:?}", cols[0]);
        assert!(cols[7].r() < 170, "右侧应采到深棕毛：{:?}", cols[7]);
        // 中间列位于眼睛正上方，采到的是额头白毛而不是黑色眼睛。
        assert!(cols[3].r() > 200, "应采眼睛上方的毛色：{:?}", cols[3]);
    }

    #[test]
    fn clamp_keeps_window_inside_work_area() {
        let areas = [
            PxRect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1040,
            },
            PxRect {
                x: 1920,
                y: 0,
                w: 1280,
                h: 1000,
            },
        ];
        let size = Vec2::new(200.0, 200.0);
        let (x, y) = clamp_to_areas((1700.0, -50.0), size, &areas, areas[0]);
        assert!(x >= 0.0 && x + size.x <= 1920.0, "x={x}");
        assert!(y >= 0.0, "y={y}");
        // 落在第二屏中心附近时应留在第二屏。
        let (x, _) = clamp_to_areas((2800.0, 100.0), size, &areas, areas[0]);
        assert!((1920.0..=3000.0).contains(&x), "x={x}");
    }

    #[test]
    fn bubble_goes_above_when_room() {
        let area = PxRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        let (_, y) = bubble_position(
            (500.0, 600.0),
            Vec2::new(150.0, 150.0),
            Vec2::new(300.0, 120.0),
            &[area],
            area,
        );
        assert!(y + 120.0 <= 600.0, "气泡应整体在宠物上方，y={y}");
    }

    #[test]
    fn bubble_flips_below_near_top_edge() {
        let area = PxRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        let (_, y) = bubble_position(
            (500.0, 20.0),
            Vec2::new(150.0, 150.0),
            Vec2::new(300.0, 120.0),
            &[area],
            area,
        );
        assert!(y >= 20.0 + 150.0, "空间不足时应落到宠物下方，y={y}");
    }

    #[test]
    fn blink_amount_reaches_full_close_and_returns() {
        assert_eq!(blink_amount(1.0, false), 0.0, "关闭时不产生闭眼帧");
        let samples: Vec<f32> = (0..2200)
            .map(|i| blink_amount(i as f32 * 0.01, true))
            .collect();
        assert!(samples.iter().any(|a| *a > 0.98), "应出现完全闭眼的一帧");
        assert!(
            samples.iter().any(|a| *a > 0.3 && *a < 0.7),
            "应出现半闭的过渡帧"
        );
        // 眨眼之间必须完全睁开，不能长期半闭。
        assert!(
            samples.iter().filter(|a| **a > 0.0).count() < samples.len() / 4,
            "闭眼帧占比过高"
        );
    }

    #[test]
    fn valid_eye_rect_requires_inside_bounds() {
        assert!(valid_eye_rect([0.2, 0.1, 0.3, 0.1]));
        assert!(!valid_eye_rect([0.9, 0.1, 0.3, 0.1]));
        assert!(!valid_eye_rect([0.1, 0.1, 0.0, 0.1]));
        assert!(!valid_eye_rect([f32::NAN, 0.1, 0.3, 0.1]));
    }

    #[test]
    fn eye_detection_ignores_soft_shading_blobs() {
        use image::Rgba;
        let (w, h) = (240u32, 320u32);
        let mut im = img(w, h, [170, 170, 170, 255]);
        let mut put = |x0: u32, y0: u32, bw: u32, bh: u32, c: [u8; 4]| {
            for y in y0..y0 + bh {
                for x in x0..x0 + bw {
                    im.put_pixel(x, y, Rgba(c));
                }
            }
        };
        // 两只很小的深色眼睛（间距约两个眼宽）。
        put(96, 80, 12, 10, [25, 20, 18, 255]);
        put(132, 80, 12, 10, [25, 20, 18, 255]);
        // 两团只比局部背景略暗的柔和阴影：旧算法会把它们当成候选眼睛。
        put(80, 150, 16, 14, [120, 120, 120, 255]);
        put(160, 150, 16, 14, [120, 120, 120, 255]);
        let rects = detect_eye_band(&im).expect("应定位到两只眼睛");
        assert_eq!(rects.len(), 2);
        let cx = rects[0][0] + rects[0][2] * 0.5;
        let cy = rects[0][1] + rects[0][3] * 0.5;
        assert!((cx - 102.0 / 240.0).abs() < 0.05, "rects={rects:?}");
        assert!((cy - 85.0 / 320.0).abs() < 0.05, "rects={rects:?}");
    }

    #[test]
    fn manual_eye_rects_take_precedence_over_legacy_and_auto() {
        let im = img(100, 50, [200, 200, 200, 255]);
        let mut cfg = PetConfig::default();
        let auto: EyeRects = vec![[0.1, 0.1, 0.05, 0.05]];
        cfg.eye_rects = vec![[0.3, 0.2, 0.1, 0.08], [0.6, 0.2, 0.1, 0.08]];
        cfg.eye_rect = Some([0.05, 0.05, 0.8, 0.2]);
        let art = resolve_eye(&im, &cfg, Some(auto.clone())).expect("分别框选应生效");
        assert_eq!(art.lids.len(), 2);
        assert!((art.lids[0].rect[0] - 0.3).abs() < 1e-6);
        assert!((art.lids[1].rect[0] - 0.6).abs() < 1e-6);

        // 旧的整体框仍按中点拆成左右眼。
        cfg.eye_rects.clear();
        let art = resolve_eye(&im, &cfg, None).expect("旧整体框仍应生效");
        assert_eq!(art.lids.len(), 2);
        assert!((art.lids[0].rect[2] - 0.4).abs() < 1e-6);

        // 都没有手动结果时回到自动定位。
        cfg.eye_rect = None;
        let art = resolve_eye(&im, &cfg, Some(auto)).expect("应回退自动定位");
        assert_eq!(art.lids.len(), 1);
    }

    #[test]
    fn breathing_and_sway_are_disabled_when_animations_off() {
        assert_eq!(breath_scale(1.3, false), 1.0);
        assert_eq!(sway_angle(1.3, false), 0.0);
    }

    #[test]
    fn spring_converges_to_target() {
        let mut s = Spring::new(1.0);
        for _ in 0..240 {
            s.step(2.0, 1.0 / 60.0, SPRING_FREQ, SPRING_DAMPING);
        }
        assert!((s.value - 2.0).abs() < 0.01, "value={}", s.value);
        assert!(s.value <= 2.05, "阻尼应避免大幅过冲，value={}", s.value);

        let mut s = Spring::new(0.0);
        for _ in 0..240 {
            s.step(1.0, 1.0 / 60.0, SPRING_FREQ, SPRING_DAMPING);
        }
        assert!((s.value - 1.0).abs() < 0.01, "value={}", s.value);
    }

    #[test]
    fn spring_ignores_invalid_dt() {
        let mut s = Spring::new(0.5);
        assert_eq!(s.step(1.0, 0.0, SPRING_FREQ, SPRING_DAMPING), 0.5);
        assert_eq!(s.step(1.0, -0.1, SPRING_FREQ, SPRING_DAMPING), 0.5);
        assert_eq!(s.step(1.0, f32::NAN, SPRING_FREQ, SPRING_DAMPING), 0.5);
        // 超大步长按 50ms 截断，不会发散。
        s.step(1.0, 5.0, SPRING_FREQ, SPRING_DAMPING);
        assert!(s.value.is_finite() && s.value <= 1.05, "value={}", s.value);
    }

    #[test]
    fn gaze_follows_cursor_and_is_clamped() {
        let center = (100.0, 100.0);
        let half = (50.0, 50.0);
        let (angle, dx, dy) = gaze_follow((500.0, 300.0), center, half, 100.0, true);
        assert!((angle - GAZE_ANGLE_MAX).abs() < 1e-4, "angle={angle}");
        assert!((dx - GAZE_OFFSET_RATIO * 100.0).abs() < 1e-4, "dx={dx}");
        assert!(dy > 0.0 && dy <= GAZE_OFFSET_RATIO * 100.0, "dy={dy}");
        // 光标在中心时完全静止。
        assert_eq!(
            gaze_follow(center, center, half, 100.0, true),
            (0.0, 0.0, 0.0)
        );
        // 关闭动画时不跟随光标。
        assert_eq!(
            gaze_follow((500.0, 300.0), center, half, 100.0, false),
            (0.0, 0.0, 0.0)
        );
    }

    #[test]
    fn gaze_point_falls_back_on_other_screen() {
        let left = PxRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1040,
        };
        let right = PxRect {
            x: 1920,
            y: 0,
            w: 1280,
            h: 1000,
        };
        let areas = [left, right];
        // 光标在宠物所在屏：直接用光标。
        assert_eq!(gaze_point(Some((100, 200)), left, &areas), (100.0, 200.0));
        // 光标在另一块屏：退到那块屏中心，避免视线直接打满。
        assert_eq!(gaze_point(Some((2500, 500)), left, &areas), (2560.0, 500.0));
        // 没有光标时用宠物所在屏中心。
        assert_eq!(gaze_point(None, left, &areas), (960.0, 520.0));
    }

    #[test]
    fn action_keyframes_interpolate_and_finish() {
        let action = ActionDef {
            name: "点头".into(),
            keyframes: vec![
                Keyframe::default(),
                Keyframe {
                    t: 1.0,
                    angle: 0.2,
                    dx: 0.1,
                    ..Keyframe::default()
                },
            ],
        };
        let mid = sample_action(&action, 0.5).expect("应能采样");
        assert!((mid.angle - 0.1).abs() < 1e-4, "angle={}", mid.angle);
        assert!((mid.dx - 0.05).abs() < 1e-4, "dx={}", mid.dx);
        assert!(!mid.finished);
        assert!(sample_action(&action, 1.5).expect("末帧").finished);
        assert!(sample_action(&action, -1.0).is_some(), "负时间按首帧处理");
        let empty = ActionDef {
            name: "空".into(),
            keyframes: Vec::new(),
        };
        assert!(sample_action(&empty, 0.0).is_none());
    }

    #[test]
    fn action_script_toml_uses_defaults() {
        let file: ActionFile = toml::from_str(
            r#"
[[actions]]
name = "挥手"
[[actions.keyframes]]
t = 0.0
[[actions.keyframes]]
t = 0.2
angle = 0.1
dy = 0.05
"#,
        )
        .expect("脚本应能解析");
        assert_eq!(file.actions.len(), 1);
        let frames = &file.actions[0].keyframes;
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].scale_x, 1.0, "缺省缩放应为 1");
        assert!((frames[1].dy - 0.05).abs() < 1e-6);
    }

    #[test]
    fn wander_advance_stops_at_target() {
        let (p, arrived) = wander_advance((0.0, 0.0), (10.0, 0.0), 4.0);
        assert!(!arrived);
        assert!((p.0 - 4.0).abs() < 1e-4 && p.1.abs() < 1e-4, "p={p:?}");
        let (p, arrived) = wander_advance((9.0, 0.0), (10.0, 0.0), 4.0);
        assert!(arrived, "剩余距离小于步长应一次到达");
        assert_eq!(p, (10.0, 0.0));
    }

    #[test]
    fn sleep_triggers_after_idle_and_wakes_on_click() {
        let now = Instant::now();
        let mut rt = PetRuntime {
            last_active: Some(now),
            ..PetRuntime::default()
        };
        assert!(!rt.sleep_due(now));
        assert!(rt.sleep_due(now + SLEEP_AFTER));
        rt.state = PetState::Sleep;
        rt.wake(now + SLEEP_AFTER);
        assert_eq!(rt.state, PetState::Idle, "点击应唤醒");
        assert!(!rt.sleep_due(now + SLEEP_AFTER), "唤醒后重新计时");
    }

    #[test]
    fn clicking_switches_saying_immediately() {
        let now = Instant::now();
        let lines = vec![
            "一".to_string(),
            "二".to_string(),
            "三".to_string(),
            "四".to_string(),
        ];
        let mut rt = PetRuntime::default();
        let mut seq = Vec::new();
        for _ in 0..5 {
            rt.on_click(&lines, now, false);
            match rt.bubble.as_ref().map(|b| &b.kind) {
                Some(BubbleKind::Say(t)) => seq.push(t.clone()),
                other => panic!(
                    "应立刻显示提示语，实际 {}",
                    other.map(|k| k.tag()).unwrap_or("无")
                ),
            }
            assert!(rt.queue.is_empty(), "连续点击不应堆积队列");
        }
        assert_eq!(
            seq,
            vec!["一", "二", "三", "四", "一"],
            "应顺序轮换并回到开头"
        );
    }

    #[test]
    fn click_during_due_bubble_queues_after_it() {
        let now = Instant::now();
        let mut rt = PetRuntime::default();
        rt.push_due_items(
            &[("b1".to_string(), "t1".to_string(), "写周报".to_string())],
            now,
        );
        rt.tick_bubbles(now);
        rt.on_click(&["我在这儿。".to_string()], now, false);
        assert!(
            matches!(
                rt.bubble.as_ref().map(|b| &b.kind),
                Some(BubbleKind::Due { .. })
            ),
            "到期卡片不被点击打断"
        );
        assert_eq!(rt.queue.len(), 1, "提示语排在到期卡片之后");
    }

    #[test]
    fn click_lines_skip_blank_and_reset_when_shrunk() {
        let mut rt = PetRuntime::default();
        let lines = vec!["甲".to_string(), "  ".to_string(), "丙".to_string()];
        assert_eq!(rt.next_line(&lines), Some(0));
        assert_eq!(rt.next_line(&lines), Some(2), "空行应跳过");
        assert_eq!(rt.next_line(&lines), Some(0), "一轮走完回到开头");
        // 条数变少时游标越界也要能从头开始。
        rt.line_cursor = 7;
        let short = vec!["只有一条".to_string()];
        assert_eq!(rt.next_line(&short), Some(0));
        assert_eq!(rt.next_line(&Vec::new()), None);
    }

    #[test]
    fn recap_has_five_minute_cooldown() {
        let now = Instant::now();
        assert!(recap_allowed(None, now));
        assert!(!recap_allowed(Some(now), now + Duration::from_secs(299)));
        assert!(recap_allowed(Some(now), now + Duration::from_secs(300)));
    }

    #[test]
    fn natural_sort_orders_numeric_names() {
        let mut names = ["frame10.png", "frame2.png", "frame1.png", "frame02.png"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            ["frame1.png", "frame2.png", "frame02.png", "frame10.png"]
        );
    }

    #[test]
    fn frame_index_loops_and_clamps() {
        assert_eq!(frame_index(0, 12, 1.0, false), 0);
        assert_eq!(frame_index(4, 10, 0.0, false), 0);
        assert_eq!(frame_index(4, 10, 0.25, false), 2);
        assert_eq!(frame_index(4, 10, 0.45, false), 0, "循环片段应取模");
        assert_eq!(frame_index(4, 10, 0.45, true), 3, "单次片段夹到最后一帧");
        // 帧率夹取：0 按 1fps 处理，避免停住。
        assert_eq!(frame_index(4, 0, 2.0, false), 2);
        assert!(clip_finished(4, 10, 0.4));
        assert!(!clip_finished(4, 10, 0.39));
        assert!(clip_finished(0, 10, 0.0));
    }

    #[test]
    fn state_returns_to_idle_after_react() {
        assert_eq!(advance_state(PetState::Idle, true, false), PetState::Idle);
        assert_eq!(advance_state(PetState::React, true, false), PetState::React);
        assert_eq!(advance_state(PetState::React, true, true), PetState::Idle);
        assert_eq!(advance_state(PetState::React, false, false), PetState::Idle);
    }

    #[test]
    fn click_enters_react_only_when_clip_exists() {
        let now = Instant::now();
        let mut rt = PetRuntime::default();
        rt.on_click(&["我在这儿。".to_string()], now, false);
        assert_eq!(rt.state, PetState::Idle, "没有反馈片段不进入 React");
        assert!(rt.squash_at.is_some(), "点击仍应有压扁反馈");

        let mut rt = PetRuntime::default();
        rt.on_click(&["我在这儿。".to_string()], now, true);
        assert_eq!(rt.state, PetState::React);
        assert!(rt.react_start.is_some());
    }

    #[test]
    fn sheet_splits_cells_in_row_major_order() {
        // 2x2 的 sheet，每格 4x4，颜色区分。
        let mut sheet = image::RgbaImage::new(8, 8);
        let colors = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 0, 255],
        ];
        for (i, color) in colors.iter().enumerate() {
            let (cx, cy) = ((i % 2) as u32 * 4, (i / 2) as u32 * 4);
            for x in cx..cx + 4 {
                for y in cy..cy + 4 {
                    sheet.put_pixel(x, y, Rgba(*color));
                }
            }
        }
        let frames = slice_sheet(&sheet, 4, 4);
        assert_eq!(frames.len(), 4);
        for (i, color) in colors.iter().enumerate() {
            assert_eq!(frames[i].dimensions(), (4, 4));
            assert_eq!(frames[i].get_pixel(1, 1).0, *color, "第 {i} 格颜色不符");
        }
    }

    #[test]
    fn sheet_frame_size_defaults() {
        assert_eq!(sheet_frame_size(80, 80, 0, 0), (80, 80), "无配置时整图一行");
        assert_eq!(
            sheet_frame_size(80, 40, 0, 20),
            (20, 20),
            "只给高度时取正方形"
        );
        assert_eq!(sheet_frame_size(80, 40, 20, 0), (20, 20));
        assert_eq!(sheet_frame_size(80, 40, 20, 20), (20, 20));
        assert_eq!(
            sheet_frame_size(80, 40, 200, 200),
            (80, 40),
            "超出图片时夹到图片尺寸"
        );
    }

    #[test]
    fn union_crop_keeps_all_frames_same_size() {
        // 两帧主体落在同一画布的不同位置：并集裁边后尺寸一致，各自内容都保留。
        let blob = |x0: u32, y0: u32| {
            let mut im = image::RgbaImage::new(40, 40);
            for x in x0..x0 + 10 {
                for y in y0..y0 + 10 {
                    im.put_pixel(x, y, Rgba([200, 100, 50, 255]));
                }
            }
            im
        };
        let frames = prepare_frames(vec![blob(5, 5), blob(20, 25)]).expect("应有可见像素");
        assert_eq!(frames[0].dimensions(), frames[1].dimensions());
        assert_eq!(frames[0].dimensions(), (25, 30), "并集包围盒应覆盖两帧");
        let opaque_block = |im: &image::RgbaImage, x0: u32, y0: u32| {
            (y0..y0 + 10).all(|y| (x0..x0 + 10).all(|x| im.get_pixel(x, y).0[3] > 0))
        };
        assert!(opaque_block(&frames[0], 0, 0), "首帧主体应保留");
        assert!(opaque_block(&frames[1], 15, 20), "次帧主体应保留");
        assert_eq!(frames[1].get_pixel(0, 0).0[3], 0, "次帧左上应为透明");
    }

    #[test]
    fn keying_handles_smooth_gradient_border() {
        // 左右渐变背景 + 中央主体：四角差异远超阈值，但边界逐像素只差几级，
        // 应走「渐变背景」分支，而不是直接放弃。
        let (w, h) = (64u32, 64u32);
        let mut im = img(w, h, [0, 0, 0, 255]);
        for y in 0..h {
            for x in 0..w {
                let g = (60 + x * 120 / (w - 1)) as u8;
                im.put_pixel(x, y, Rgba([g, g, g, 255]));
            }
        }
        for y in 24..40 {
            for x in 24..40 {
                im.put_pixel(x, y, Rgba([220, 40, 30, 255]));
            }
        }
        assert!(key_background(&mut im, 36, 32), "渐变背景应能抠掉");
        assert_eq!(im.get_pixel(1, 1).0[3], 0, "左上背景应透明");
        assert_eq!(im.get_pixel(w - 2, h - 2).0[3], 0, "右下背景应透明");
        assert_eq!(im.get_pixel(32, 32).0[3], 255, "中央主体必须保留");
    }

    #[test]
    fn keying_skips_when_background_only_covers_part_of_border() {
        // 四角是与主体无关的浅灰小块，四周大面积为另一种颜色：
        // 抠掉只会得到「半张照片 + 一片洞」，边界覆盖率不足时应整体跳过。
        let (w, h) = (64u32, 64u32);
        let mut im = img(w, h, [120, 160, 80, 255]);
        for &(x0, y0) in &[(0u32, 0u32), (w - 4, 0), (0, h - 4), (w - 4, h - 4)] {
            for y in y0..y0 + 4 {
                for x in x0..x0 + 4 {
                    im.put_pixel(x, y, Rgba([30, 30, 30, 255]));
                }
            }
        }
        for y in 24..40 {
            for x in 24..40 {
                im.put_pixel(x, y, Rgba([210, 60, 40, 255]));
            }
        }
        assert!(!key_background(&mut im, 36, 32), "边界覆盖不足应跳过");
        assert_eq!(im.get_pixel(0, 0).0[3], 255, "跳过后不应改像素");
        assert_eq!(im.get_pixel(24, 24).0[3], 255, "主体不应被改");
    }

    /// 浅色身体 + 若干深色矩形「眼睛」的测试图。
    fn body_with_eyes(
        blobs: &[(u32, u32, u32, u32)],
        body: [u8; 4],
        dark: [u8; 4],
    ) -> image::RgbaImage {
        let mut im = img(240, 240, [0, 0, 0, 0]);
        for x in 20..220 {
            for y in 20..220 {
                im.put_pixel(x, y, Rgba(body));
            }
        }
        for &(x0, y0, bw, bh) in blobs {
            for y in y0..y0 + bh {
                for x in x0..x0 + bw {
                    im.put_pixel(x, y, Rgba(dark));
                }
            }
        }
        im
    }

    #[test]
    fn eye_pair_survives_one_eye_merged_into_dark_fur() {
        // 左眼和周围深色毛发连成 24x18 的大块，右眼只有 12x14：
        // 宽度相差一倍也应能配成一对（旧的 0.55 宽度比会漏掉）。
        let im = body_with_eyes(
            &[(64, 90, 24, 18), (140, 92, 12, 14)],
            [220, 180, 140, 255],
            [25, 20, 18, 255],
        );
        let rects = detect_eye_band(&im).expect("应配成一对眼睛");
        assert_eq!(rects.len(), 2, "rects={rects:?}");
        let right = rects[1];
        assert!(right[0] < 152.0 / 240.0, "右框左边界应覆盖右眼：{right:?}");
        assert!(
            right[0] + right[2] > 140.0 / 240.0,
            "右框右边界应覆盖右眼：{right:?}"
        );
    }

    #[test]
    fn eye_pair_accepts_low_but_large_pair_in_close_up() {
        // 特写里眼睛落在约 53% 高度，但两团暗块都很大：应放行（旧的上半部高度上限会拒绝）。
        let im = body_with_eyes(
            &[(60, 118, 22, 20), (130, 118, 22, 20)],
            [220, 180, 140, 255],
            [25, 20, 18, 255],
        );
        let rects = detect_eye_band(&im).expect("低位大块应能成对");
        assert_eq!(rects.len(), 2, "rects={rects:?}");
        for r in rects {
            let cy = r[1] + r[3] * 0.5;
            assert!((cy - 128.0 / 240.0).abs() < 0.04, "rect={r:?}");
        }
    }

    #[test]
    fn eye_pair_rejects_low_small_pair() {
        // 同样位置但只有 8x8 的小暗点：量级不够，不能当作低位眼睛。
        let im = body_with_eyes(
            &[(60, 118, 8, 8), (130, 118, 8, 8)],
            [220, 180, 140, 255],
            [25, 20, 18, 255],
        );
        assert!(
            detect_eye_band(&im).is_none(),
            "低位小暗点不应成对，也不该走单眼兜底"
        );
    }

    #[test]
    fn face_mirror_completes_a_single_visible_eye() {
        // 正脸但另一只眼和黑毛糊在一起：只有左眼是干净暗块，靠鼻子镜像补出右眼。
        let mut im = img(240, 240, [0, 0, 0, 0]);
        for x in 10..230 {
            for y in 10..230 {
                im.put_pixel(x, y, Rgba([220, 180, 140, 255]));
            }
        }
        let dark = [25, 20, 18, 255];
        for y in 70..84 {
            for x in 60..76 {
                im.put_pixel(x, y, Rgba(dark));
            }
        }
        // 右眼：暗环 + 亮虹膜，填充率低，暗块检测不会自己凑成一对。
        let amber = [205, 165, 95, 255];
        for y in 70..84 {
            for x in 120..136 {
                let d = ((x as f32 - 127.5) / 8.0).powi(2) + ((y as f32 - 76.5) / 7.0).powi(2);
                if d <= 1.0 {
                    im.put_pixel(x, y, Rgba(if d <= 0.55 { amber } else { dark }));
                }
            }
        }
        // 鼻子：眼睛下方、靠近脸部中线。
        for y in 116..126 {
            for x in 92..104 {
                im.put_pixel(x, y, Rgba(dark));
            }
        }
        let rects = detect_eye_band(&im).expect("应通过镜像补出另一只眼");
        assert_eq!(rects.len(), 2, "rects={rects:?}");
        let centers: Vec<f32> = rects.iter().map(|r| r[0] + r[2] * 0.5).collect();
        assert!(centers[0] < 0.40, "左眼框应在左侧：{rects:?}");
        assert!(
            (centers[1] - 128.0 / 240.0).abs() < 0.06,
            "右眼框应落在镜像位置：{rects:?}"
        );
    }

    #[test]
    fn face_mirror_skips_profile_face() {
        // 可见眼就在脸部中线附近（侧脸/回头），另一只眼本来就被挡住，不应镜像。
        let mut im = img(240, 240, [0, 0, 0, 0]);
        for x in 10..230 {
            for y in 10..230 {
                im.put_pixel(x, y, Rgba([220, 180, 140, 255]));
            }
        }
        let dark = [25, 20, 18, 255];
        for y in 70..84 {
            for x in 110..126 {
                im.put_pixel(x, y, Rgba(dark));
            }
        }
        for y in 116..126 {
            for x in 120..132 {
                im.put_pixel(x, y, Rgba(dark));
            }
        }
        let rects = detect_eye_band(&im).expect("仍应识别出可见的那只眼");
        assert_eq!(rects.len(), 1, "侧脸不应凭空镜像出第二只眼：{rects:?}");
    }
}
