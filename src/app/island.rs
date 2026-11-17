//! 灵动岛（P1）：三态状态机 + 队列/合并/静默 + 展开态操作。
//!
//! 方案见 `docs/灵动岛-方案.md` §2/§3/§7。要点：
//! - 状态：Silent / Collapsed / Expanded，同时最多 1 条可见，`pending` 容量 8、到期优先；
//! - 合并：同来源 2s 内的连续事件合成一条（`+n` 计数）；到期按 `todo_id` 去重；
//! - 可见性：`可见 = !muted && !suppressed`，不可见期间只计数，恢复后合并成一条；
//! - 重绘：只在动画期按 16ms 重绘；展开态静止 500ms（相对时间文案）；折叠/静默不额外请求。
//!
//! 岛窗口是 `NOACTIVATE`，点击不会改变前台窗口；Esc 由全局键盘钩子转成
//! `BgEvent::IslandEscape` 投递进来（见 `platform::key_hook`）。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use egui::{CornerRadius, FontId, Rect, Sense, Stroke, StrokeKind, Vec2};

use crate::clipboard::store::ClipRecord;
use crate::platform::desktop::{self, MonitorInfo};
use crate::platform::input::WindowRef;
use crate::platform::island as native;
use crate::ui::theme;

/// 折叠态尺寸（逻辑点）：方案 §3.1 的 320×36。
const COLLAPSED_W: f32 = 320.0;
const EXPANDED_W: f32 = 420.0;
const HEADER_H: f32 = 36.0;
/// 折叠态默认停留 8s（设置页可改）；合并提示（"期间 N 条"）按用户拍板固定停留 12s。
/// 单条停留的可选范围（设置页输入框）。
pub(super) const DWELL_RANGE: std::ops::RangeInclusive<u32> = 4..=30;
const RECAP_DWELL_SECS: f64 = 12.0;
/// 两条合并提示之间的最小间隔（方案 §4.2：≥ 5 分钟，避免退出全屏后连刷）。
const RECAP_COOLDOWN: Duration = Duration::from_secs(5 * 60);
/// 悬停展开延迟 / 移出收起延迟。
const HOVER_EXPAND_MS: u64 = 180;
const HOVER_COLLAPSE_MS: u64 = 400;
/// 展开 220ms / 收起 160ms。
const EXPAND_MS: f32 = 220.0;
const COLLAPSE_MS: f32 = 160.0;
/// 出现动画（透明度 + 6pt 位移）。
const APPEAR_MS: f64 = 0.14;
const APPEAR_OFFSET: f32 = 6.0;
/// 抑制/静默探测节流。
const PROBE_MS: u64 = 500;
/// 队列容量。
const QUEUE_CAP: usize = 8;
/// 同来源合并窗口。
const MERGE_WINDOW: Duration = Duration::from_millis(2000);
/// 卡片外扩留白（逻辑点）：`card_shadows` 的环境阴影是 24px 模糊 + 8px 下偏移，
/// 需要 12pt 左右、20pt 下方才不被视口裁掉，这里统一留 24pt。
const SHADOW_PAD: f32 = 24.0;
/// 「查看」定位后高亮行的停留时长（秒）。
const REVEAL_HIGHLIGHT_SECS: f64 = 2.4;
/// 剪贴板图片卡片的缩略图边长（逻辑点，方案 §3.2 要求 ≤96）。
const CLIP_THUMB: f32 = 96.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum IslandPhase {
    #[default]
    Silent,
    Collapsed,
    Expanded,
}

/// 到期卡片里的一条待办（展开态最多显示 3 条，但动作要作用到全部）。
#[derive(Clone, Debug)]
pub(super) struct DueLine {
    pub todo_id: String,
    pub text: String,
}

#[derive(Clone, Debug)]
pub(super) enum IslandKind {
    Due {
        box_id: String,
        box_name: String,
        lines: Vec<DueLine>,
        total: usize,
    },
    Clip {
        rec: ClipRecord,
    },
}

/// 岛当前承载的一张卡片。
#[derive(Clone, Debug)]
pub(super) struct IslandCard {
    pub kind: IslandKind,
    /// 2s 合并窗口内累计的条数（显示 `+n`）。
    pub count: u32,
    /// 恢复提示（"期间 N 条"），停留 12s。
    pub recap: bool,
}

impl IslandCard {
    fn due(box_id: String, box_name: String, lines: Vec<DueLine>, total: usize) -> Self {
        Self {
            kind: IslandKind::Due {
                box_id,
                box_name,
                lines,
                total,
            },
            count: total.max(1) as u32,
            recap: false,
        }
    }

    fn recap(n: usize) -> Self {
        Self {
            kind: IslandKind::Due {
                box_id: String::new(),
                box_name: String::new(),
                lines: Vec::new(),
                total: n,
            },
            count: n.max(1) as u32,
            recap: true,
        }
    }

    fn clip(rec: ClipRecord) -> Self {
        Self {
            kind: IslandKind::Clip { rec },
            count: 1,
            recap: false,
        }
    }

    /// 合并键：到期按盒子、剪贴板按来源（同来源 2s 内合并）。
    fn merge_key(&self) -> String {
        match &self.kind {
            IslandKind::Due { box_id, .. } => format!("due:{box_id}"),
            IslandKind::Clip { rec } => format!("clip:{}", rec.source.as_deref().unwrap_or("")),
        }
    }

    fn is_due(&self) -> bool {
        matches!(self.kind, IslandKind::Due { .. })
    }

    /// 打点日志用的短标签。
    fn kind_label(&self) -> &'static str {
        match &self.kind {
            IslandKind::Due { .. } => "到期",
            IslandKind::Clip { rec } => match rec.kind.as_str() {
                "image" => "剪贴板·图片",
                "files" => "剪贴板·文件",
                _ => "剪贴板·文本",
            },
        }
    }

    /// 停留时长：合并提示固定 12s（用户拍板），其余按设置里的单条时长。
    fn dwell(&self, single_secs: f64) -> f64 {
        if self.recap {
            RECAP_DWELL_SECS
        } else {
            single_secs
        }
    }

    fn summary(&self) -> String {
        if self.recap {
            return "抑制期间的事件已合并，不逐条补发".into();
        }
        match &self.kind {
            IslandKind::Due { lines, total, .. } => {
                let first = lines.first().map(|l| l.text.as_str()).unwrap_or("");
                if *total > 1 {
                    format!("{} · 等 {} 项", first, total)
                } else {
                    first.to_string()
                }
            }
            IslandKind::Clip { rec } => rec.preview(),
        }
    }

    /// 同来源 2s 内合并。返回是否合并成功（合并失败则入队新卡片）。
    fn merge(&mut self, other: IslandCard) -> bool {
        if self.merge_key() != other.merge_key() || self.recap || other.recap {
            return false;
        }
        match (&mut self.kind, other.kind) {
            (
                IslandKind::Due {
                    lines,
                    total,
                    box_name,
                    ..
                },
                IslandKind::Due {
                    lines: mut add,
                    total: add_total,
                    box_name: add_name,
                    ..
                },
            ) => {
                for line in add.drain(..) {
                    if !lines.iter().any(|l| l.todo_id == line.todo_id) {
                        lines.push(line);
                    }
                }
                *total += add_total;
                if box_name.is_empty() {
                    *box_name = add_name;
                }
            }
            (IslandKind::Clip { rec }, IslandKind::Clip { rec: newer }) => {
                *rec = newer;
            }
            _ => return false,
        }
        self.count = self.count.saturating_add(1);
        true
    }

    fn expanded_h(&self) -> f32 {
        match &self.kind {
            IslandKind::Due { lines, .. } => {
                let rows = if self.recap {
                    2
                } else {
                    1 + lines.len().min(3)
                };
                HEADER_H + rows as f32 * 20.0 + 50.0
            }
            IslandKind::Clip { rec } => {
                // 与 `paint_card` 的按钮行对齐：正文行 20pt、按钮 24pt、底部留 10pt，
                // 否则单行文本卡片底部会空出一截。
                if rec.kind == "image" {
                    HEADER_H + 36.0 + CLIP_THUMB + 8.0 + 34.0
                } else {
                    let rows = match rec.kind.as_str() {
                        "files" => rec.file_paths.len().min(3),
                        _ => rec
                            .text
                            .lines()
                            .map(str::trim)
                            .filter(|l| !l.is_empty())
                            .take(2)
                            .count(),
                    };
                    HEADER_H + 6.0 + 10.0 + (1 + rows) as f32 * 20.0 + 4.0 + 24.0 + 10.0
                }
            }
        }
    }
}

/// 展开/收起的尺寸动画（高度与宽度一起插值，位置每帧重新居中）。
struct SizeAnim {
    from: Vec2,
    to: Vec2,
    start: Instant,
    dur: f32,
    expanding: bool,
}

impl SizeAnim {
    fn sample(&self, now: Instant) -> (f32, f32, f32) {
        let p = (now.duration_since(self.start).as_secs_f32() * 1000.0 / self.dur).clamp(0.0, 1.0);
        let eased = if self.expanding {
            ease_out_cubic(p)
        } else {
            1.0 - ease_in_cubic(p)
        };
        let w = self.from.x + (self.to.x - self.from.x) * eased;
        let h = self.from.y + (self.to.y - self.from.y) * eased;
        (w, h, eased)
    }
}

fn ease_out_cubic(p: f32) -> f32 {
    1.0 - (1.0 - p).powi(3)
}

fn ease_in_cubic(p: f32) -> f32 {
    p.powi(3)
}

/// 展开态下用户点到的动作，闭包外统一执行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum IslandAction {
    None,
    Close,
    Toggle,
    View,
    Snooze,
    CompleteAll,
    Mute,
    Paste,
    Copy,
    Launcher,
}

#[derive(Default)]
pub(super) struct IslandState {
    phase: IslandPhase,
    card: Option<IslandCard>,
    pending: VecDeque<IslandCard>,
    /// 最近一次入队的时间与合并键（2s 合并窗口）。
    last_push: Option<(Instant, String)>,
    /// 当前卡片开始显示的时刻。
    shown_at: Option<Instant>,
    /// 出现动画起点。
    appear_at: Option<Instant>,
    /// 窗口是否在绘制（= 可见）。
    drawn: bool,
    /// 当前的窗口尺寸（逻辑点），用于只在变化时下发 `InnerSize`。
    size: Vec2,
    /// 上一次下发给窗口的尺寸（逻辑点）。
    sent: Vec2,
    /// 展开/收起动画。
    anim: Option<SizeAnim>,
    /// 悬停 / 移出起始时刻。
    hover_at: Option<Instant>,
    unhover_at: Option<Instant>,
    /// 抑制期间被挡下的提醒条数；恢复后合并成一条。
    deferred: usize,
    /// 上一次合并提示显示的时刻，用于 5 分钟冷却（方案 §4.2）。
    last_recap_at: Option<Instant>,
    /// 「静默 1 小时」截止时刻。
    muted_until: Option<Instant>,
    suppressed: Option<native::Suppression>,
    next_probe: Option<Instant>,
    /// 高对比度开启时的卡片描边色（系统窗口文字色）；`None` 表示未开启。
    hc_border: Option<egui::Color32>,
    /// 当前卡片的目标屏（工作区 + 缩放）；卡片开始时锁定，切换卡片才重算。
    target: Option<(crate::platform::PxRect, f32)>,
    /// `target` 对应的卡片序号。
    target_seq: u64,
    /// 卡片序号：每次切换当前卡片 +1（合并同一张卡片不变）。
    card_seq: u64,
    placed_work: Option<crate::platform::PxRect>,
    placed_at: Option<egui::Pos2>,
    last_clip_id: Option<i64>,
    clip_primed: bool,
    ready_logged: bool,
    /// 上一次是否悬停（只在变化时写日志，便于验证悬停链路）。
    last_hover: bool,
    /// 重绘打点：动画期 / 静止期各请求了多少次。
    anim_repaints: u32,
    rest_repaints: u32,
}

impl IslandState {
    /// 当前抑制源是否属于全屏（方案 §4.2 的强提醒例外要用）。
    pub(super) fn suppressed_fullscreen(&self) -> bool {
        self.suppressed
            .as_ref()
            .is_some_and(native::Suppression::is_fullscreen)
    }

    /// 静默是否仍在生效；到期时顺手清除标记（供 `island_visible` 调用）。
    ///
    /// `now` 由调用方注入，测试可以在不改 `MUTE_SECS` 的前提下定到到期边界。
    fn mute_blocks(&mut self, now: Instant) -> bool {
        match self.muted_until {
            Some(until) if now < until => true,
            Some(_) => {
                self.muted_until = None;
                log::info!("灵动岛静默结束");
                false
            }
            None => false,
        }
    }
}

/// 敏感来源黑名单（方案 D7）：命中即不上屏。
const SENSITIVE_SOURCES: [&str; 9] = [
    "keepass",
    "1password",
    "bitwarden",
    "lastpass",
    "dashlane",
    "enpass",
    "protonpass",
    "keepass2",
    "keeper",
];

/// 剪贴板来源是否属于密码管理器（大小写不敏感，按可执行文件名判断）。
fn is_sensitive_source(source: Option<&str>) -> bool {
    let Some(source) = source else {
        return false;
    };
    let lower = source.to_ascii_lowercase();
    let name = lower.rsplit(['\\', '/']).next().unwrap_or(&lower);
    let stem = name.strip_suffix(".exe").unwrap_or(name);
    SENSITIVE_SOURCES.iter().any(|p| stem.contains(p))
}

fn island_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("deskkeeper-island")
}

/// 队列里挑下一条：到期优先，其次先进先出。
fn pop_next(queue: &mut VecDeque<IslandCard>) -> Option<IslandCard> {
    if let Some(pos) = queue.iter().position(|c| c.is_due()) {
        return queue.remove(pos);
    }
    queue.pop_front()
}

/// 入队；超容量时优先丢最旧的剪贴板项，到期项永不丢弃。
fn enqueue(queue: &mut VecDeque<IslandCard>, card: IslandCard) {
    if queue.len() >= QUEUE_CAP {
        if let Some(pos) = queue.iter().position(|c| !c.is_due()) {
            if let Some(dropped) = queue.remove(pos) {
                log::info!("灵动岛队列已满，丢弃最旧剪贴板项：{}", dropped.summary());
            }
        } else {
            log::warn!("灵动岛队列已满且全为到期项，丢弃最早一条（容量 {QUEUE_CAP}）");
            queue.pop_front();
        }
    }
    queue.push_back(card);
}

/// 恢复后是否可以补合并提示：距上次合并不足 5 分钟就不补（方案 §4.2）。
fn recap_allowed(last: Option<Instant>, now: Instant) -> bool {
    match last {
        Some(at) => now.saturating_duration_since(at) >= RECAP_COOLDOWN,
        None => true,
    }
}

/// 岛的目标屏来源（日志与单测用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetSource {
    /// 待办盒所在屏（盒子跨屏时按中心点归属）。
    Box,
    /// 鼠标所在屏（剪贴板等非盒子内容、或盒子已找不到）。
    Mouse,
}

/// 解析岛应停靠的工作区与缩放。
///
/// `box_rect` 是当前卡片来源盒子的矩形（非盒子卡片或盒子已删除时为 `None`）。
/// 盒子能找到所在屏就用它，否则回退鼠标所在屏（方案 §5：岛跟到盒子那块屏）。
fn resolve_target_work(
    monitors: &[MonitorInfo],
    box_rect: Option<crate::platform::PxRect>,
    mouse: (crate::platform::PxRect, f32),
) -> (crate::platform::PxRect, f32, TargetSource) {
    if let Some(rect) = box_rect {
        if let Some(m) = desktop::monitor_at_rect(monitors, rect) {
            return (m.work, m.scale.max(1.0), TargetSource::Box);
        }
    }
    (mouse.0, mouse.1.max(1.0), TargetSource::Mouse)
}

fn log_mouse_target(work: crate::platform::PxRect, scale: f32) {
    log::info!(
        "灵动岛目标屏：鼠标所在屏 {},{} {}x{}（缩放 {scale:.2}）",
        work.x,
        work.y,
        work.w,
        work.h
    );
}

fn relative_time(created_at: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(created_at);
    let secs = now.saturating_sub(created_at);
    if secs < 60 {
        "刚刚".into()
    } else if secs < 3600 {
        format!("{} 分钟前", secs / 60)
    } else {
        format!("{} 小时前", secs / 3600)
    }
}

impl super::DeskApp {
    /// 到期提醒进岛；返回是否由岛承接（`true` 时调用方不再弹气泡）。
    pub(super) fn island_on_due(
        &mut self,
        box_id: String,
        box_name: String,
        lines: Vec<DueLine>,
        total: usize,
    ) -> bool {
        if !self.cfg.island.enabled {
            // 关闭岛：不承接，调用方按 balloon 策略回退托盘气泡（P6 验收 ②）。
            log::info!(
                "灵动岛已关闭：到期提醒回退原有气泡通道（balloon={:?}）",
                self.cfg.reminder.balloon
            );
            return false;
        }
        self.island_push(IslandCard::due(box_id, box_name, lines, total));
        true
    }

    /// 剪贴板最近一条；密码管理器来源直接丢弃（不显示也不排队）。
    pub(super) fn island_on_clip(&mut self, rec: &ClipRecord) {
        if !self.cfg.island.enabled {
            return;
        }
        if !self.island.clip_primed {
            // 启动期第一条只建立基线：历史里已有的内容不该在启动时弹出来。
            self.island.clip_primed = true;
            self.island.last_clip_id = Some(rec.id);
            return;
        }
        if self.island.last_clip_id.is_some_and(|prev| rec.id <= prev) {
            return;
        }
        self.island.last_clip_id = Some(rec.id);
        if is_sensitive_source(rec.source.as_deref()) {
            log::info!(
                "灵动岛：剪贴板来源 {} 命中敏感黑名单，不上屏",
                rec.source.as_deref().unwrap_or("未知")
            );
            return;
        }
        self.island_push(IslandCard::clip(rec.clone()));
    }

    /// 历史为空时也要建立基线：否则第一条真实复制会被当成"启动基线"吞掉。
    pub(super) fn mark_clip_baseline(&mut self) {
        self.island.clip_primed = true;
    }

    /// Esc：展开 → 折叠；折叠 → 静默（渐进，不会一次点掉整条）。
    pub(super) fn island_escape(&mut self) {
        match self.island.phase {
            IslandPhase::Expanded => {
                log::info!("灵动岛：Esc 收起展开态");
                self.island_collapse();
            }
            IslandPhase::Collapsed => {
                log::info!("灵动岛：Esc 静默当前条");
                self.island_drop_current("Esc 静默");
            }
            IslandPhase::Silent => {}
        }
    }

    /// 入队：可见则显示，不可见（抑制/静默）只计数。
    fn island_push(&mut self, card: IslandCard) {
        let now = Instant::now();
        if !self.island_visible(now) {
            self.island.deferred += 1;
            log::info!(
                "灵动岛不可见（{}），已积压 {} 条：{}",
                self.island_block_reason(now),
                self.island.deferred,
                card.summary()
            );
            self.request_island_repaint(now, false);
            return;
        }
        // 2s 合并：优先并进正在显示的卡片，其次并进队尾同键卡片。
        let key = card.merge_key();
        let can_merge = self
            .island
            .last_push
            .as_ref()
            .is_some_and(|(at, k)| *k == key && now.duration_since(*at) <= MERGE_WINDOW);
        let mut merged = false;
        if can_merge {
            if let Some(cur) = self.island.card.as_mut() {
                merged = cur.merge(card.clone());
                if merged {
                    self.island.shown_at = Some(now);
                    // 展开态合并后行数可能变多：同步窗口高度，避免内容被裁掉。
                    if self.island.phase == IslandPhase::Expanded {
                        self.island.size.y = cur.expanded_h().max(HEADER_H);
                        self.island.size.x = EXPANDED_W;
                    }
                    log::info!("灵动岛合并到当前条（+{}）", cur.count);
                }
            }
            if !merged {
                if let Some(last) = self.island.pending.back_mut() {
                    merged = last.merge(card.clone());
                }
            }
        }
        if !merged {
            if self.island.phase == IslandPhase::Silent {
                self.island.card = Some(card.clone());
                self.island.card_seq += 1;
                self.island.phase = IslandPhase::Collapsed;
                self.island.shown_at = Some(now);
                self.island.appear_at = Some(now);
                log::info!("灵动岛显示：{}", card.summary());
            } else {
                enqueue(&mut self.island.pending, card);
            }
        }
        self.island.last_push = Some((now, key));
        self.request_island_repaint(now, false);
    }

    /// 显示下一条或进入静默。
    fn island_advance(&mut self, reason: &str) {
        if let Some(next) = pop_next(&mut self.island.pending) {
            log::info!("灵动岛切换下一条（{reason}）：{}", next.summary());
            self.island.card = Some(next);
            self.island.card_seq += 1;
            self.island.phase = IslandPhase::Collapsed;
            self.island.shown_at = Some(Instant::now());
            self.island.appear_at = Some(Instant::now());
            self.island.anim = None;
        } else {
            self.island_hide(reason);
        }
    }

    /// 关闭当前条：队列非空则显示下一条。
    fn island_drop_current(&mut self, reason: &str) {
        self.island.card = None;
        self.island.anim = None;
        self.island_advance(reason);
    }

    /// 鼠标所在屏的工作区与缩放（非盒子内容的默认目标）。
    fn mouse_target(&self) -> (crate::platform::PxRect, f32) {
        let work = desktop::cursor_work_area();
        let scale = self
            .monitor_scale_at((work.x + work.w / 2) as f32, (work.y + work.h / 2) as f32)
            .max(1.0);
        (work, scale)
    }

    /// 当前卡片的目标屏：卡片开始时解析一次并锁定，不随后续鼠标移动改变（方案 §5）。
    fn island_target(&mut self, card: &IslandCard) -> (crate::platform::PxRect, f32) {
        if self.island.target_seq != self.island.card_seq || self.island.target.is_none() {
            self.island.target_seq = self.island.card_seq;
            self.island.target = Some(self.resolve_island_target(card));
        }
        self.island.target.unwrap_or_else(|| self.mouse_target())
    }

    /// 显示器拓扑变化（拔屏/换屏）：目标屏可能已不存在，下一帧按新布局重新解析。
    pub(crate) fn island_invalidate_target(&mut self) {
        self.island.target = None;
    }

    /// 来源是待办盒 → 盒子中心点所在屏；剪贴板 / 合并提示 / 盒子已删除 → 鼠标所在屏。
    fn resolve_island_target(&self, card: &IslandCard) -> (crate::platform::PxRect, f32) {
        let mouse = self.mouse_target();
        let IslandKind::Due {
            box_id, box_name, ..
        } = &card.kind
        else {
            log_mouse_target(mouse.0, mouse.1);
            return mouse;
        };
        if box_id.is_empty() {
            // 恢复合并提示（"期间 N 条"）没有单一来源盒子。
            log_mouse_target(mouse.0, mouse.1);
            return mouse;
        }
        let Some(b) = self.cfg.boxes.iter().find(|b| &b.id == box_id) else {
            log::warn!("灵动岛目标屏：来源盒子「{box_name}」({box_id}) 已不存在，回退鼠标所在屏");
            return mouse;
        };
        let rect = crate::platform::PxRect {
            x: b.x.round() as i32,
            y: b.y.round() as i32,
            w: b.w.round() as i32,
            h: b.h.round() as i32,
        };
        let (work, scale, src) = resolve_target_work(&self.monitors, Some(rect), mouse);
        match src {
            TargetSource::Box => log::info!(
                "灵动岛目标屏：盒子「{}」中心点 {},{} 所在屏 → 工作区 {},{} {}x{}（缩放 {scale:.2}）",
                b.name,
                rect.x + rect.w / 2,
                rect.y + rect.h / 2,
                work.x,
                work.y,
                work.w,
                work.h
            ),
            TargetSource::Mouse => log_mouse_target(work, scale),
        }
        (work, scale)
    }

    fn island_hide(&mut self, reason: &str) {
        if self.island.drawn {
            self.ctx
                .send_viewport_cmd_to(island_viewport_id(), egui::ViewportCommand::Visible(false));
            log::info!(
                "灵动岛隐藏：{reason}（队列 {} 条，重绘打点：动画期 {} 次 / 显示期 {} 次）",
                self.island.pending.len(),
                self.island.anim_repaints,
                self.island.rest_repaints
            );
        }
        self.island.drawn = false;
        self.island.phase = IslandPhase::Silent;
        self.island.card = None;
        self.island.shown_at = None;
        self.island.appear_at = None;
        self.island.hover_at = None;
        self.island.unhover_at = None;
        self.island.anim = None;
        crate::platform::key_hook::set_island_expanded(false);
        crate::platform::key_hook::set_island_visible(false);
    }

    fn island_expand(&mut self) {
        if self.island.phase != IslandPhase::Collapsed {
            return;
        }
        let Some(card) = self.island.card.as_ref() else {
            return;
        };
        let to = Vec2::new(EXPANDED_W, card.expanded_h().max(HEADER_H));
        let now = Instant::now();
        let from = if self.island.size == Vec2::ZERO {
            Vec2::new(COLLAPSED_W, HEADER_H)
        } else {
            self.island.size
        };
        self.island.phase = IslandPhase::Expanded;
        self.island.anim = Some(SizeAnim {
            from,
            to,
            start: now,
            dur: EXPAND_MS,
            expanding: true,
        });
        crate::platform::key_hook::set_island_expanded(true);
        log::info!("灵动岛展开");
        self.request_island_repaint(now, true);
    }

    fn island_collapse(&mut self) {
        if self.island.phase != IslandPhase::Expanded {
            return;
        }
        let now = Instant::now();
        let from = self.island.size;
        self.island.phase = IslandPhase::Collapsed;
        self.island.anim = Some(SizeAnim {
            from,
            to: Vec2::new(COLLAPSED_W, HEADER_H),
            start: now,
            dur: COLLAPSE_MS,
            expanding: false,
        });
        self.island.hover_at = None;
        crate::platform::key_hook::set_island_expanded(false);
        log::info!("灵动岛收起");
        self.request_island_repaint(now, true);
    }

    /// 重绘请求：动画期 16ms；显示期按需轮询（折叠 60ms 抓悬停、展开 120ms）；
    /// 静默态一律不请求，保证零帧。
    fn request_island_repaint(&mut self, now: Instant, animating: bool) {
        if animating {
            self.island.anim_repaints += 1;
            self.ctx.request_repaint_after(Duration::from_millis(16));
            return;
        }
        if self.island.card.is_none() {
            return;
        }
        self.island.rest_repaints += 1;
        let _ = now;
        let ms = if self.island.phase == IslandPhase::Expanded {
            120
        } else {
            60
        };
        self.ctx.request_repaint_after(Duration::from_millis(ms));
    }

    fn island_visible(&mut self, now: Instant) -> bool {
        if self.island.mute_blocks(now) {
            return false;
        }
        self.island_probe(now).is_none()
    }

    fn island_block_reason(&self, now: Instant) -> String {
        if let Some(t) = self.island.muted_until {
            if now < t {
                return "静默期内".into();
            }
        }
        match &self.island.suppressed {
            Some(s) => s.describe(),
            None => "不可见".into(),
        }
    }

    /// 抑制探测（节流）。
    fn island_probe(&mut self, now: Instant) -> Option<native::Suppression> {
        if self.island.next_probe.is_some_and(|at| now < at) {
            return self.island.suppressed;
        }
        self.island.next_probe = Some(now + Duration::from_millis(PROBE_MS));
        self.island.hc_border = native::high_contrast_border().map(colorref_to_color32);
        let sup = native::suppression();
        if sup != self.island.suppressed {
            match &sup {
                Some(s) => log::info!("灵动岛进入抑制：{}", s.describe()),
                None => log::info!("灵动岛退出抑制"),
            }
        }
        self.island.suppressed = sup;
        sup
    }

    /// 每帧调用：状态机推进（停留、悬停、抑制、静默、恢复合并）。
    ///
    /// 静默且无积压时**不请求重绘**，保证静止期零帧。
    pub(super) fn poll_island(&mut self) {
        let now = Instant::now();
        if !self.island.ready_logged {
            self.island.ready_logged = true;
            log::info!(
                "灵动岛：P1 三态就绪（静默态；TOPMOST|TOOLWINDOW|NOACTIVATE；标题 \"{}\"）",
                native::ISLAND_TITLE
            );
            // P6 自检：主题对比度实测值（不达标会 warn），随启动写一条，便于取证。
            theme::log_contrast_self_check();
            log::info!(
                "灵动岛设置自检：启用={} 单条停留={}s 合并提示=12s 静默={}min 气泡策略={:?}",
                self.cfg.island.enabled,
                self.cfg.island.dwell_secs,
                self.cfg.island.mute_minutes,
                self.cfg.reminder.balloon
            );
        }
        if !self.cfg.island.enabled {
            // 关闭后立刻收起，并不再请求重绘（零帧）。
            if self.island.drawn
                || self.island.card.is_some()
                || self.island.phase != IslandPhase::Silent
            {
                self.island.pending.clear();
                self.island.deferred = 0;
                self.island.last_push = None;
                self.island_hide("设置已关闭灵动岛");
            }
            return;
        }
        // 静默期：只有积压需要继续探测，恢复后合并成一条。
        if self.island.phase == IslandPhase::Silent {
            if self.island.deferred > 0 {
                if self.island_visible(now) {
                    let n = std::mem::take(&mut self.island.deferred);
                    // 方案 §4.2：距上次合并不足 5 分钟就不补，避免反复进出全屏时连刷。
                    if !recap_allowed(self.island.last_recap_at, now) {
                        log::info!(
                            "灵动岛恢复：{n} 条积压，距上次合并 {}s（<300s），本次不补提示",
                            now.duration_since(self.island.last_recap_at.unwrap_or(now))
                                .as_secs()
                        );
                        return;
                    }
                    log::info!("灵动岛恢复：合并显示期间 {n} 条提醒");
                    let card = IslandCard::recap(n);
                    self.island.card = Some(card);
                    self.island.card_seq += 1;
                    self.island.last_recap_at = Some(now);
                    self.island.phase = IslandPhase::Collapsed;
                    self.island.shown_at = Some(now);
                    self.island.appear_at = Some(now);
                    self.ctx.request_repaint_after(Duration::from_millis(200));
                } else {
                    self.ctx.request_repaint_after(Duration::from_millis(1000));
                }
            }
            return;
        }
        // 可见期：进入抑制/静默立刻收起，未显示的内容转为积压。
        if !self.island_visible(now) {
            let held =
                self.island.card.as_ref().map(|_| 1).unwrap_or(0) + self.island.pending.len();
            self.island.deferred += held;
            self.island.pending.clear();
            self.island.last_push = None;
            let reason = self.island_block_reason(now);
            self.island_hide(&format!("进入不可见：{reason}"));
            return;
        }
        // 动画推进。
        if let Some(anim) = &self.island.anim {
            let (w, h, t) = anim.sample(now);
            if now.duration_since(anim.start).as_secs_f32() * 1000.0 >= anim.dur {
                let expanding = anim.expanding;
                self.island.size = anim.to;
                self.island.anim = None;
                if !expanding {
                    self.island.phase = IslandPhase::Collapsed;
                }
                log::debug!(
                    "灵动岛动画结束：{}",
                    if expanding { "展开" } else { "收起" }
                );
            } else {
                self.island.size = Vec2::new(w, h);
                let _ = t;
                self.request_island_repaint(now, true);
            }
            return;
        }
        // 折叠/展开的悬停判定。
        if self.island.phase == IslandPhase::Collapsed {
            if let Some(at) = self.island.hover_at {
                if now.duration_since(at).as_millis() >= HOVER_EXPAND_MS as u128 {
                    self.island_expand();
                    return;
                }
            }
            // 显示期轮询：悬停判定与停留到期都靠它推进（静默态不会走到这里）。
            self.request_island_repaint(now, false);
        } else if self.island.phase == IslandPhase::Expanded {
            if let Some(at) = self.island.unhover_at {
                if now.duration_since(at).as_millis() >= HOVER_COLLAPSE_MS as u128 {
                    self.island_collapse();
                    return;
                }
            }
            self.request_island_repaint(now, false);
        }
        // 停留到期（合并提示固定 12s，其余按设置）。
        let single = f64::from(
            self.cfg
                .island
                .dwell_secs
                .clamp(*DWELL_RANGE.start(), *DWELL_RANGE.end()),
        );
        let dwell = self
            .island
            .card
            .as_ref()
            .map(|c| c.dwell(single))
            .unwrap_or(single);
        let expired = self
            .island
            .shown_at
            .is_some_and(|t| now.duration_since(t).as_secs_f64() >= dwell);
        if expired {
            let reason = if dwell > single {
                "合并提示停留 12s 到期".to_string()
            } else {
                format!("折叠态停留 {single:.0}s 到期")
            };
            self.island_advance(&reason);
        }
    }

    /// 执行展开态按钮动作（在绘制闭包外统一分发，避免借用冲突）。
    fn island_apply(&mut self, action: IslandAction) {
        if action == IslandAction::None {
            return;
        }
        log::info!("灵动岛动作：{action:?}");
        match action {
            IslandAction::None => {}
            IslandAction::Close => self.island_drop_current("用户关闭"),
            IslandAction::Toggle => {
                if self.island.phase == IslandPhase::Expanded {
                    self.island_collapse();
                } else {
                    self.island_expand();
                }
            }
            IslandAction::Mute => {
                let now = Instant::now();
                let mins = self.cfg.island.mute_minutes.clamp(1, 24 * 60);
                self.island.muted_until = Some(now + Duration::from_secs(u64::from(mins) * 60));
                let held =
                    self.island.card.as_ref().map(|_| 1).unwrap_or(0) + self.island.pending.len();
                self.island.deferred += held;
                self.island.pending.clear();
                self.island.last_push = None;
                self.island_hide(&format!("用户选择静默 {mins} 分钟"));
                self.toast_msg(format!("灵动岛已静默 {mins} 分钟"));
                self.ctx.request_repaint();
            }
            IslandAction::View => {
                let card = self.island.card.clone();
                if let Some(IslandCard {
                    kind: IslandKind::Due { box_id, lines, .. },
                    ..
                }) = card
                {
                    if let Some(idx) = self.cfg.boxes.iter().position(|b| b.id == box_id) {
                        let b = &mut self.cfg.boxes[idx];
                        b.closed = false;
                        b.collapsed = false;
                        self.focus_box = Some(idx);
                        // 定位到具体那一条：卡片里的第一条就是最早到期的那条。
                        if let Some(first) = lines.first() {
                            let now = self.ctx.input(|i| i.time);
                            self.todo_reveal = Some(super::TodoReveal {
                                box_idx: idx,
                                todo_id: first.todo_id.clone(),
                                until: now + REVEAL_HIGHLIGHT_SECS,
                                scrolled: false,
                            });
                            log::info!(
                                "灵动岛「查看」：展开盒子 {box_id} 并滚动到待办 {}",
                                first.todo_id
                            );
                        } else {
                            log::info!("灵动岛「查看」：展开并聚焦盒子 {box_id}");
                        }
                        // 叠加层被隐藏时先恢复，否则「查看」在用户看不到的地方发生。
                        if !self.overlay_visible {
                            self.set_overlay_visible(true);
                        }
                        self.toast_msg("已定位到到期条目".to_string());
                        self.persist();
                        self.ctx.request_repaint();
                    } else {
                        log::warn!("灵动岛「查看」：找不到盒子 {box_id}");
                    }
                }
                self.island_drop_current("查看后关闭");
            }
            IslandAction::Snooze => {
                if let Some(IslandCard {
                    kind: IslandKind::Due { box_id, lines, .. },
                    ..
                }) = self.island.card.clone()
                {
                    if let Some(idx) = self.cfg.boxes.iter().position(|b| b.id == box_id) {
                        for line in &lines {
                            self.snooze_todo(idx, &line.todo_id);
                        }
                        log::info!("灵动岛「稍后」：{} 项推迟", lines.len());
                    }
                }
                self.island_drop_current("稍后提醒");
            }
            IslandAction::CompleteAll => {
                if let Some(IslandCard {
                    kind: IslandKind::Due { box_id, lines, .. },
                    ..
                }) = self.island.card.clone()
                {
                    if let Some(b) = self.cfg.boxes.iter_mut().find(|b| b.id == box_id) {
                        let mut done = 0;
                        for line in &lines {
                            if let Some(t) = b.todos.iter_mut().find(|t| t.id == line.todo_id) {
                                if !t.done {
                                    t.done = true;
                                    t.last_fired = None;
                                    done += 1;
                                }
                            }
                        }
                        log::info!("灵动岛「全部完成」：{done} 项已标记完成");
                        self.toast_msg(format!("已完成 {done} 项待办"));
                        self.persist();
                        self.ctx.request_repaint();
                    }
                }
                self.island_drop_current("全部完成");
            }
            IslandAction::Paste => {
                if let Some(IslandCard {
                    kind: IslandKind::Clip { rec },
                    ..
                }) = self.island.card.clone()
                {
                    let target = native::foreground_hwnd().unwrap_or(0);
                    log::info!("灵动岛「粘贴」：目标窗口 hwnd={target}");
                    self.start_paste(rec, WindowRef(target));
                }
                self.island_drop_current("粘贴后关闭");
            }
            IslandAction::Copy => {
                if let Some(IslandCard {
                    kind: IslandKind::Clip { rec },
                    ..
                }) = self.island.card.clone()
                {
                    self.copy_record_back(rec);
                }
                self.island_drop_current("复制后关闭");
            }
            IslandAction::Launcher => {
                self.open_launcher();
                self.island_drop_current("打开启动台");
            }
        }
    }

    /// 绘制岛（仅当有内容时调用）。位置按鼠标所在屏顶部居中，尺寸随动画插值。
    pub(super) fn show_island(&mut self) {
        let Some(card) = self.island.card.clone() else {
            return;
        };
        // 只要在屏上就允许 Esc 逐级收起（折叠态不吞键，见 key_hook）。
        crate::platform::key_hook::set_island_visible(true);
        let now = Instant::now();
        // 目标屏按卡片来源解析一次并锁定：待办盒 → 盒子所在屏；其余 → 鼠标所在屏。
        let (work, scale) = self.island_target(&card);

        let (w, h, t) = match &self.island.anim {
            Some(anim) => anim.sample(now),
            None => {
                let size = if self.island.size.x <= 0.0 {
                    Vec2::new(COLLAPSED_W, HEADER_H)
                } else {
                    self.island.size
                };
                let t = if self.island.phase == IslandPhase::Expanded {
                    1.0
                } else {
                    0.0
                };
                (size.x, size.y, t)
            }
        };
        // 出现动画：透明度 0→1 + 向下 6pt 位移。
        let appear = self
            .island
            .appear_at
            .map(|at| (now.duration_since(at).as_secs_f64() / APPEAR_MS).clamp(0.0, 1.0))
            .unwrap_or(1.0) as f32;
        let alpha = appear;
        let y_shift = (1.0 - appear) * APPEAR_OFFSET;

        // 窗口比卡片四周各多留 SHADOW_PAD，给投影外扩；卡片本身仍在原来的视觉位置。
        let win = Vec2::new(w + SHADOW_PAD * 2.0, h + SHADOW_PAD * 2.0);
        let (x, y) = native::top_center(work, scale, win.x);
        let position = egui::pos2(x, y - SHADOW_PAD + y_shift);
        if self.island.placed_work != Some(work) {
            self.island.placed_work = Some(work);
            log::info!(
                "灵动岛定位：工作区 {},{} {}x{}（缩放 {scale:.2}）→ 顶部居中",
                work.x,
                work.y,
                work.w,
                work.h
            );
        }
        if self.island.placed_at != Some(position) {
            self.island.placed_at = Some(position);
            self.ctx.send_viewport_cmd_to(
                island_viewport_id(),
                egui::ViewportCommand::OuterPosition(position),
            );
        }
        if (self.island.sent - win).length() > 0.5 {
            self.island.sent = win;
            self.ctx
                .send_viewport_cmd_to(island_viewport_id(), egui::ViewportCommand::InnerSize(win));
        }

        let builder = egui::ViewportBuilder::default()
            .with_title(native::ISLAND_TITLE)
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top()
            .with_transparent(true)
            .with_taskbar(false)
            .with_clamp_size_to_monitor_size(false)
            .with_position(position)
            .with_inner_size(win);

        let pal = self.pal;
        let first_frame = !self.island.drawn;
        let mut action = IslandAction::None;
        let mut hovered = false;
        // 图片卡片的缩略图：走后台线程解码的纹理缓存，UI 线程只做查表。
        let thumb_tex = match &card.kind {
            IslandKind::Clip { rec } if rec.kind == "image" => {
                rec.thumb_path.as_ref().and_then(|p| {
                    let px = (CLIP_THUMB * scale).round().max(16.0) as u32;
                    let mtime = std::fs::metadata(p)
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let key = format!("thumb:{px}:{mtime}:{}", p.display());
                    self.textures
                        .ensure_shell_thumb(&self.icon_tx, key, p.clone(), px)
                })
            }
            _ => None,
        };

        let paint_t0 = Instant::now();
        self.ctx
            .show_viewport_immediate(island_viewport_id(), builder, |ui, _class| {
                if first_frame {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Visible(true));
                }
                let card_rect =
                    Rect::from_min_size(egui::pos2(SHADOW_PAD, SHADOW_PAD), egui::vec2(w, h));
                hovered = ui.rect_contains_pointer(card_rect);
                paint_card(
                    ui,
                    &pal,
                    &card,
                    CardFx {
                        size: Vec2::new(w, h),
                        t,
                        alpha,
                        thumb: thumb_tex,
                        hc_border: self.island.hc_border,
                        mute_minutes: self.cfg.island.mute_minutes,
                    },
                    &mut action,
                );
            });
        // 帧耗时打点（验收要求图片卡片 < 16ms/帧）。
        log::debug!(
            "灵动岛绘制 {:.2}ms（{}）",
            paint_t0.elapsed().as_secs_f64() * 1000.0,
            card.kind_label()
        );

        if first_frame {
            self.island.drawn = true;
            let changed = native::ensure_island_styles();
            match native::island_ex_style_now() {
                Some(ex) => log::info!(
                    "岛窗口就绪：ex=0x{ex:X} topmost={} noactivate={}（样式已校正={changed}）",
                    native::has_topmost(ex),
                    native::has_noactivate(ex)
                ),
                None => log::warn!("岛视口已绘制，但按标题找不到 HWND（样式无法校正）"),
            }
        }
        // 悬停判定以 OS 命中测试为准（NOACTIVATE 视口可能收不到指针事件）。
        // 窗口含投影外扩，这里按外扩量收进来，只在卡片本体上触发展开。
        let hovered = native::cursor_over_island((SHADOW_PAD * scale).round() as i32) || hovered;
        // 悬停计时：折叠 → 展开 180ms；展开 → 收起 400ms。
        if hovered != self.island.last_hover {
            self.island.last_hover = hovered;
            log::info!("灵动岛悬停={hovered}");
        }
        if hovered {
            self.island.unhover_at = None;
            if self.island.phase == IslandPhase::Collapsed
                && self.island.hover_at.is_none()
                && self.island.anim.is_none()
            {
                self.island.hover_at = Some(now);
            }
            self.ctx.request_repaint_after(Duration::from_millis(40));
        } else {
            self.island.hover_at = None;
            if self.island.phase == IslandPhase::Expanded
                && self.island.anim.is_none()
                && self.island.unhover_at.is_none()
            {
                self.island.unhover_at = Some(now);
            }
        }
        if action != IslandAction::None {
            self.island_apply(action);
        }
    }
}

/// 把颜色按出现动画的透明度淡入。
fn fade(color: egui::Color32, alpha: f32) -> egui::Color32 {
    let a = (color.a() as f32 * alpha.clamp(0.0, 1.0)).round() as u8;
    egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), a)
}

/// Win32 `COLORREF`（`0x00BBGGRR`）→ egui 颜色。
fn colorref_to_color32(c: u32) -> egui::Color32 {
    egui::Color32::from_rgb(
        (c & 0xFF) as u8,
        ((c >> 8) & 0xFF) as u8,
        ((c >> 16) & 0xFF) as u8,
    )
}

/// 一枚文字按钮：命中区域 + hover 底色 + 居中文案。
fn paint_button(
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    pal: &theme::Palette,
    rect: Rect,
    label: &str,
    alpha: f32,
) -> bool {
    let hovered = ui.rect_contains_pointer(rect);
    let bg = if hovered {
        fade(pal.card_hover, alpha)
    } else {
        fade(pal.card_bg, 0.0)
    };
    if hovered {
        painter.rect_filled(rect, CornerRadius::same(theme::RADIUS_SM), bg);
    }
    let color = if hovered { pal.text } else { pal.text_dim };
    let c = rect.center();
    painter.text(
        egui::pos2(c.x, c.y),
        egui::Align2::CENTER_CENTER,
        label,
        FontId::proportional(12.0),
        fade(color, alpha),
    );
    hovered && ui.input(|i| i.pointer.primary_clicked())
}

/// 卡片绘制参数：尺寸 / 展开进度 / 出现透明度 / 剪贴板缩略图 / 高对比度描边色。
struct CardFx {
    size: Vec2,
    t: f32,
    alpha: f32,
    thumb: Option<(egui::TextureId, Vec2)>,
    /// 高对比度开启时为系统「窗口文字」色；`None` 表示用常规 1px 边框。
    hc_border: Option<egui::Color32>,
    /// 「静默」按钮时长（分钟），用于按钮文案。
    mute_minutes: u32,
}

/// 静默按钮文案：整小时说"1 小时"，否则说分钟。
fn mute_label(minutes: u32) -> String {
    if minutes.is_multiple_of(60) && minutes >= 60 {
        format!("静默 {} 小时", minutes / 60)
    } else {
        format!("静默 {minutes} 分钟")
    }
}

/// 画整张卡片（折叠时只画头行，展开时补内容与按钮）。
fn paint_card(
    ui: &mut egui::Ui,
    pal: &theme::Palette,
    card: &IslandCard,
    fx: CardFx,
    action: &mut IslandAction,
) {
    let CardFx {
        size,
        t,
        alpha,
        thumb: thumb_tex,
        hc_border,
        mute_minutes,
    } = fx;
    // 卡片本体在窗口里四周缩进 `SHADOW_PAD`，外围留给投影外扩。
    let o = egui::vec2(SHADOW_PAD, SHADOW_PAD);
    let at = |x: f32, y: f32| egui::pos2(o.x + x, o.y + y);
    let full = Rect::from_min_size(at(0.0, 0.0), size);
    let painter = ui.painter().clone();
    let radius = theme::RADIUS_LG as f32 + (theme::RADIUS_MD as f32 - theme::RADIUS_LG as f32) * t;
    let corner = CornerRadius::same(radius.round() as u8);

    // 与卡片同一套双层投影：4px 紧阴影 + 24px 环境阴影。alpha 跟随出现动画，
    // 避免卡片还在淡入时阴影先一步"砸"下去。
    for mut shadow in theme::card_shadows(pal, 0.0) {
        shadow.color = shadow.color.gamma_multiply(alpha);
        painter.add(shadow.as_shape(full, corner));
    }
    painter.rect_filled(full, corner, fade(pal.card_bg, alpha));
    // 高对比度下 1px 8% 白边在纯色桌面上几乎不可见，换成系统色 2px 描边；
    // 其余情况保持原来的 1px 边框。
    let (border_w, border_color) = match hc_border {
        Some(c) => (2.0, c),
        None => (1.0, pal.border),
    };
    painter.rect_stroke(
        full.shrink(border_w * 0.5),
        corner,
        Stroke::new(border_w, fade(border_color, alpha)),
        StrokeKind::Inside,
    );

    // 左侧图标：到期红环，剪贴板强调色实心点。
    let icon = at(20.0, HEADER_H * 0.5);
    if card.is_due() {
        painter.circle_stroke(icon, 7.0, Stroke::new(2.0, fade(super::DUE_DANGER, alpha)));
    } else {
        painter.circle_filled(icon, 6.0, fade(pal.accent, alpha));
    }

    // 右侧按钮区：计数徽标 + 关闭。
    let close = Rect::from_min_size(
        at(size.x - 8.0 - 24.0, (HEADER_H - 24.0) * 0.5),
        egui::vec2(24.0, 24.0),
    );
    let badge_w = if card.count > 1 { 36.0 } else { 0.0 };
    if card.count > 1 {
        painter.text(
            egui::pos2(close.left() - 6.0, o.y + HEADER_H * 0.5),
            egui::Align2::RIGHT_CENTER,
            format!("+{}", card.count),
            FontId::proportional(11.0),
            fade(pal.accent, alpha),
        );
    }
    // 剪贴板卡片在摘要前缀一个类型胶囊（文本 / 图片 / 文件，方案 §3.2）。
    let mut text_x = 38.0;
    if let IslandKind::Clip { rec } = &card.kind {
        let pill = Rect::from_min_size(at(38.0, (HEADER_H - 16.0) * 0.5), egui::vec2(34.0, 16.0));
        painter.rect_filled(pill, CornerRadius::same(8), fade(pal.card_hover, alpha));
        painter.text(
            pill.center(),
            egui::Align2::CENTER_CENTER,
            rec.kind_label(),
            FontId::proportional(10.0),
            fade(pal.text_dim, alpha),
        );
        text_x = 78.0;
    }
    let text_w = (size.x - text_x - badge_w - 8.0 - 24.0 - 6.0).max(0.0);
    paint_line(
        &painter,
        at(text_x, HEADER_H * 0.5),
        &card.summary(),
        text_w,
        FontId::proportional(13.0),
        fade(pal.text, alpha),
    );

    let resp = ui.allocate_rect(close, Sense::click());
    let color = if resp.hovered() {
        fade(pal.text, alpha)
    } else {
        fade(pal.text_dim, alpha)
    };
    let c = close.center();
    let r = 4.0;
    let stroke = Stroke::new(1.4, color);
    painter.line_segment([c + egui::vec2(-r, -r), c + egui::vec2(r, r)], stroke);
    painter.line_segment([c + egui::vec2(-r, r), c + egui::vec2(r, -r)], stroke);
    if resp.clicked() {
        *action = IslandAction::Close;
    }

    // 头行主体：单击 = 展开/收起（不直接执行动作，防误触）。
    let head = Rect::from_min_size(at(0.0, 0.0), egui::vec2(close.left() - 4.0 - o.x, HEADER_H));
    if ui.allocate_rect(head, Sense::click()).clicked() && *action == IslandAction::None {
        *action = IslandAction::Toggle;
    }

    if t < 0.55 {
        return;
    }
    let content_alpha = ((t - 0.55) / 0.45).clamp(0.0, 1.0) * alpha;

    // 内容行：1 行标题 + 正文。图片走缩略图，文件逐项列名，文本最多 2 行。
    let mut thumb: Option<(Rect, Option<(egui::TextureId, egui::Vec2)>)> = None;
    let rows: Vec<(String, bool)> = match &card.kind {
        IslandKind::Due {
            box_name,
            lines,
            total,
            ..
        } => {
            if card.recap {
                vec![
                    (format!("期间 {total} 条提醒"), true),
                    ("抑制期间的事件已合并，不逐条补发".into(), false),
                ]
            } else {
                let mut rows = vec![(format!("{box_name} · 共 {total} 项到期"), true)];
                // 最多 3 行正文：超出时最后一行用「…等 n 项」收尾（方案 §3.2）。
                let shown = if lines.len() > 3 { 2 } else { lines.len() };
                for line in lines.iter().take(shown) {
                    rows.push((format!("· {}", line.text), false));
                }
                if lines.len() > 3 {
                    rows.push((format!("…等 {} 项", lines.len()), false));
                }
                rows
            }
        }
        IslandKind::Clip { rec } => {
            let source = rec.source.clone().unwrap_or_else(|| "剪贴板".into());
            let mut rows = vec![(
                format!("{source} · {}", relative_time(rec.created_at)),
                true,
            )];
            match rec.kind.as_str() {
                "image" => {
                    thumb = Some((
                        Rect::from_min_size(
                            at(14.0, HEADER_H + 36.0),
                            egui::vec2(CLIP_THUMB, CLIP_THUMB),
                        ),
                        thumb_tex,
                    ));
                }
                "files" => {
                    for p in rec.file_paths.iter().take(3) {
                        let name = p
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| p.to_string_lossy().to_string());
                        rows.push((name, false));
                    }
                }
                _ => {
                    // 正文最多 2 行：按原始文本换行切（`preview()` 会把换行压成空格）。
                    for line in rec
                        .text
                        .lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .take(2)
                    {
                        rows.push((line.to_string(), false));
                    }
                }
            }
            rows
        }
    };
    let max_rows = 4;
    // 图片卡片只画标题行，正文位置让给缩略图。
    let text_rows = if thumb.is_some() {
        1
    } else {
        rows.len().min(max_rows)
    };
    for (i, (text, primary)) in rows.iter().take(text_rows).enumerate() {
        let y = HEADER_H + 6.0 + 10.0 + i as f32 * 20.0;
        let color = if *primary { pal.text } else { pal.text_dim };
        paint_line(
            &painter,
            at(14.0, y),
            text,
            size.x - 28.0,
            FontId::proportional(if *primary { 13.0 } else { 12.0 }),
            fade(color, content_alpha),
        );
    }
    if let Some((rect, tex)) = thumb {
        let label = match &card.kind {
            IslandKind::Clip { rec } => format!(
                "{} · {} KB",
                rec.kind_label(),
                rec.byte_len.div_ceil(1024).max(1)
            ),
            _ => String::new(),
        };
        if let Some((tid, natural)) = tex {
            painter.image(
                tid,
                fit_inside(rect, natural),
                Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                fade(egui::Color32::WHITE, content_alpha),
            );
        } else {
            // 纹理还没解码好：先画占位，后台线程就绪后自然替换。
            painter.rect_filled(
                rect,
                CornerRadius::same(8),
                fade(pal.card_hover, content_alpha),
            );
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "图片",
                FontId::proportional(11.0),
                fade(pal.text_dim, content_alpha),
            );
        }
        paint_line(
            &painter,
            egui::pos2(rect.right() + 10.0, rect.top() + 2.0),
            &label,
            (size.x - (rect.right() - full.left()) - 24.0).max(0.0),
            FontId::proportional(12.0),
            fade(pal.text_dim, content_alpha),
        );
    }

    // 按钮行：4 个等宽按钮（静默时长文案跟随设置）。
    let mute_text = mute_label(mute_minutes);
    let labels: [&str; 4] = match card.kind {
        IslandKind::Due { .. } => ["查看", "稍后 10 分钟", "全部完成", mute_text.as_str()],
        IslandKind::Clip { .. } => ["粘贴", "复制", "启动台", mute_text.as_str()],
    };
    let (actions, _kind_ok): ([IslandAction; 4], ()) = match card.kind {
        IslandKind::Due { .. } => (
            [
                IslandAction::View,
                IslandAction::Snooze,
                IslandAction::CompleteAll,
                IslandAction::Mute,
            ],
            (),
        ),
        IslandKind::Clip { .. } => (
            [
                IslandAction::Paste,
                IslandAction::Copy,
                IslandAction::Launcher,
                IslandAction::Mute,
            ],
            (),
        ),
    };
    let gap = 6.0;
    let pad = 10.0;
    let bw = (size.x - pad * 2.0 - gap * 3.0) / 4.0;
    let by = if thumb.is_some() {
        HEADER_H + 36.0 + CLIP_THUMB + 8.0
    } else {
        HEADER_H + 6.0 + 10.0 + text_rows as f32 * 20.0 + 4.0
    };
    for (i, label) in labels.iter().enumerate() {
        let rect = Rect::from_min_size(at(pad + i as f32 * (bw + gap), by), egui::vec2(bw, 24.0));
        if paint_button(ui, &painter, pal, rect, label, content_alpha)
            && *action == IslandAction::None
        {
            *action = actions[i].clone();
        }
    }
}

/// 把 `natural` 尺寸的图片按比例塞进 `rect` 并居中（letterbox）。
fn fit_inside(rect: Rect, natural: Vec2) -> Rect {
    if natural.x <= 0.0 || natural.y <= 0.0 {
        return rect;
    }
    let s = (rect.width() / natural.x).min(rect.height() / natural.y);
    Rect::from_center_size(rect.center(), natural * s)
}

/// 单行绘制（按真实字形测量截断，宽超限用 `paint_title`）。
fn paint_line(
    painter: &egui::Painter,
    pos: egui::Pos2,
    text: &str,
    max_w: f32,
    font: FontId,
    color: egui::Color32,
) {
    if max_w <= 2.0 {
        return;
    }
    super::paint_title(painter, pos, text, max_w, font, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn due_card(box_id: &str, todo: &str, total: usize) -> IslandCard {
        IslandCard::due(
            box_id.into(),
            "待办盒 1".into(),
            vec![DueLine {
                todo_id: todo.into(),
                text: format!("事项 {todo}"),
            }],
            total,
        )
    }

    fn clip_card(id: i64, source: &str) -> IslandCard {
        IslandCard::clip(ClipRecord {
            id,
            source: Some(source.into()),
            text: "hello".into(),
            created_at: 1_700_000_000,
            ..Default::default()
        })
    }

    fn mon(x: i32, y: i32, w: i32, h: i32, scale: f32, primary: bool) -> MonitorInfo {
        MonitorInfo {
            work: crate::platform::PxRect { x, y, w, h },
            scale,
            primary,
        }
    }

    fn rect(x: i32, y: i32, w: i32, h: i32) -> crate::platform::PxRect {
        crate::platform::PxRect { x, y, w, h }
    }

    /// 左屏 100%、右屏 150% 的典型混合 DPI 布局。
    fn two_screens() -> Vec<MonitorInfo> {
        vec![
            mon(0, 0, 1920, 1040, 1.0, true),
            mon(1920, 0, 2880, 1560, 1.5, false),
        ]
    }

    /// 盒子在左屏、鼠标在右屏：岛必须跟盒子那块屏（方案 §5）。
    #[test]
    fn target_follows_box_screen_not_mouse() {
        let mons = two_screens();
        let mouse = (rect(1920, 0, 2880, 1560), 1.5);
        let (work, scale, src) = resolve_target_work(&mons, Some(rect(200, 300, 520, 480)), mouse);
        assert_eq!(src, TargetSource::Box);
        assert_eq!(work, rect(0, 0, 1920, 1040));
        assert_eq!(scale, 1.0, "缩放到盒子所在屏取值，避免跨屏尺寸跳变");
    }

    /// 盒子跨两块屏：按中心点归属（左半在左屏、中心落在右屏 → 右屏）。
    #[test]
    fn target_uses_box_center_when_spanning_screens() {
        let mons = two_screens();
        let mouse = (rect(0, 0, 1920, 1040), 1.0);

        // 中心 x = 1900，仍在左屏。
        let (work, _, src) = resolve_target_work(&mons, Some(rect(1500, 100, 800, 400)), mouse);
        assert_eq!(src, TargetSource::Box);
        assert_eq!(work.x, 0, "中心在左屏");

        // 中心 x = 2200，落在右屏。
        let (work, scale, src) = resolve_target_work(&mons, Some(rect(1800, 100, 800, 400)), mouse);
        assert_eq!(src, TargetSource::Box);
        assert_eq!(work, rect(1920, 0, 2880, 1560));
        assert_eq!(scale, 1.5);
    }

    /// 非盒子内容（剪贴板/合并提示）与盒子已删除：回退鼠标所在屏。
    #[test]
    fn target_falls_back_to_mouse_screen() {
        let mons = two_screens();
        let mouse = (rect(1920, 0, 2880, 1560), 1.5);
        let (work, scale, src) = resolve_target_work(&mons, None, mouse);
        assert_eq!(src, TargetSource::Mouse);
        assert_eq!(work, rect(1920, 0, 2880, 1560));
        assert_eq!(scale, 1.5);

        // 显示器枚举为空（异常）时也不能把岛丢到屏外，仍用鼠标屏。
        let (work, _, src) = resolve_target_work(&[], Some(rect(200, 300, 520, 480)), mouse);
        assert_eq!(src, TargetSource::Mouse);
        assert_eq!(work, mouse.0);
    }

    /// 同来源合并：条数累加，同 todo 不重复。
    #[test]
    fn merge_same_source_accumulates() {
        let mut a = due_card("box", "t1", 1);
        let b = due_card("box", "t2", 1);
        assert!(a.merge(b));
        match &a.kind {
            IslandKind::Due { lines, total, .. } => {
                assert_eq!(*total, 2);
                assert_eq!(lines.len(), 2);
            }
            _ => panic!("应为到期卡片"),
        }
        assert_eq!(a.count, 2, "合并后计数 +1");

        // 重复的 todo 只保留一条，但条数仍然累加（用户确实又触发了一次）。
        let dup = due_card("box", "t1", 1);
        let before = a.count;
        assert!(a.merge(dup));
        match &a.kind {
            IslandKind::Due { lines, .. } => assert_eq!(lines.len(), 2, "同 todo 去重"),
            _ => panic!(),
        }
        assert_eq!(a.count, before + 1);
    }

    /// 不同来源不合并（到期与剪贴板各自成条）。
    #[test]
    fn merge_rejects_other_source() {
        let mut a = due_card("box", "t1", 1);
        assert!(!a.merge(clip_card(1, "notepad.exe")));
        assert_eq!(a.count, 1);
    }

    /// 缩略图按比例塞进 96×96，不拉伸。
    #[test]
    fn thumb_keeps_aspect_ratio() {
        let box_rect = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(96.0, 96.0));
        let wide = fit_inside(box_rect, egui::vec2(200.0, 100.0));
        assert!((wide.width() - 96.0).abs() < 0.01);
        assert!((wide.height() - 48.0).abs() < 0.01);
        let tall = fit_inside(box_rect, egui::vec2(100.0, 400.0));
        assert!((tall.height() - 96.0).abs() < 0.01);
        assert!((tall.width() - 24.0).abs() < 0.01);
    }

    /// 图片卡片的展开高度要装得下缩略图 + 按钮，文本/文件按行数增长。
    #[test]
    fn clip_height_fits_content() {
        let mut img = clip_card(1, "截图工具");
        if let IslandKind::Clip { rec } = &mut img.kind {
            rec.kind = "image".into();
            rec.byte_len = 240 * 1024;
        }
        let buttons_bottom = HEADER_H + 36.0 + CLIP_THUMB + 8.0 + 24.0;
        assert!(img.expanded_h() >= buttons_bottom, "缩略图卡片不能裁到按钮");

        let mut files = clip_card(2, "资源管理器");
        if let IslandKind::Clip { rec } = &mut files.kind {
            rec.kind = "files".into();
            rec.file_paths = (0..5)
                .map(|i| std::path::PathBuf::from(format!("C:/tmp/f{i}.txt")))
                .collect();
        }
        // 最多列 3 项，高度不应随第 4、5 项继续增长；按钮底边距固定 10pt。
        let three = HEADER_H + 6.0 + 10.0 + 4.0 * 20.0 + 4.0 + 24.0 + 10.0;
        assert!((files.expanded_h() - three).abs() < 0.01);

        // 单行文本卡片：正文 1 行 + 来源 1 行，按钮底边同样留 10pt。
        let one_line = clip_card(3, "记事本");
        assert!(
            (one_line.expanded_h() - (HEADER_H + 6.0 + 10.0 + 2.0 * 20.0 + 4.0 + 24.0 + 10.0))
                .abs()
                < 0.01
        );
    }

    /// 队列满时优先丢最旧的剪贴板项，到期项永不丢弃。
    #[test]
    fn queue_cap_drops_clip_first() {
        let mut q = VecDeque::new();
        q.push_back(due_card("box", "keep", 1));
        for i in 0..(QUEUE_CAP - 1) {
            q.push_back(clip_card(i as i64 + 1, "notepad.exe"));
        }
        assert_eq!(q.len(), QUEUE_CAP);
        enqueue(&mut q, clip_card(99, "notepad.exe"));
        assert_eq!(q.len(), QUEUE_CAP, "容量恒为 8");
        assert!(q.iter().any(|c| c.is_due()), "到期项不能被丢弃");
        assert!(
            !q.iter()
                .any(|c| matches!(&c.kind, IslandKind::Clip { rec } if rec.id == 1)),
            "最旧剪贴板项应被丢弃"
        );
    }

    /// 到期优先：队列里同时有两类时先出到期。
    #[test]
    fn pop_next_prefers_due() {
        let mut q = VecDeque::new();
        q.push_back(clip_card(1, "notepad.exe"));
        q.push_back(due_card("box", "t1", 1));
        let next = pop_next(&mut q).expect("应有下一条");
        assert!(next.is_due());
        assert_eq!(q.len(), 1);
    }

    /// 高对比度描边色按 Win32 COLORREF 的 BGR 字节序解析。
    #[test]
    fn colorref_converts_bgr_bytes() {
        // 0x00BBGGRR：0x0000FF 是纯红，0xFF0000 是纯蓝。
        assert_eq!(
            colorref_to_color32(0x0000FF),
            egui::Color32::from_rgb(255, 0, 0)
        );
        assert_eq!(
            colorref_to_color32(0xFF0000),
            egui::Color32::from_rgb(0, 0, 255)
        );
        assert_eq!(
            colorref_to_color32(0xFFFFFF),
            egui::Color32::from_rgb(255, 255, 255)
        );
    }

    /// 合并提示停留 12s（用户拍板），普通卡片默认 8s 且可调，两条之间至少隔 5 分钟。
    #[test]
    fn recap_dwell_and_cooldown_follow_spec() {
        let default_dwell = f64::from(crate::config::IslandConfig::default().dwell_secs);
        assert_eq!(default_dwell, 8.0);
        assert_eq!(due_card("box", "t1", 1).dwell(default_dwell), 8.0);
        assert_eq!(due_card("box", "t1", 1).dwell(20.0), 20.0);
        assert_eq!(IslandCard::recap(3).dwell(20.0), RECAP_DWELL_SECS);
        const { assert!(RECAP_DWELL_SECS == 12.0) };
        const { assert!(RECAP_COOLDOWN.as_secs() == 300) };
        const { assert!(*DWELL_RANGE.start() == 4 && *DWELL_RANGE.end() == 30) };

        let t0 = Instant::now();
        assert!(recap_allowed(None, t0), "首次合并应允许");
        assert!(
            !recap_allowed(Some(t0), t0 + Duration::from_secs(299)),
            "不足 5 分钟不补"
        );
        assert!(
            recap_allowed(Some(t0), t0 + Duration::from_secs(300)),
            "满 5 分钟可补"
        );
    }

    /// 静默满设置时长（默认 60 分钟）自动恢复：`now` 由测试注入。
    #[test]
    fn mute_expires_after_one_hour() {
        let mut state = IslandState::default();
        let t0 = Instant::now();
        let mute_secs = u64::from(crate::config::IslandConfig::default().mute_minutes) * 60;
        assert_eq!(mute_secs, 3600);
        state.muted_until = Some(t0 + Duration::from_secs(mute_secs));
        assert!(state.mute_blocks(t0), "静默期内应阻止显示");
        assert!(
            state.mute_blocks(t0 + Duration::from_secs(mute_secs - 1)),
            "差 1 秒仍在静默期内"
        );
        assert!(
            !state.mute_blocks(t0 + Duration::from_secs(mute_secs)),
            "满 1 小时应自动恢复"
        );
        assert!(state.muted_until.is_none(), "恢复后应清除截止时刻");
        assert!(
            !state.mute_blocks(t0 + Duration::from_secs(mute_secs + 60)),
            "恢复后不再静默"
        );
    }

    /// 展开高度随内容行增长，且始终高于折叠态。
    #[test]
    fn expanded_height_grows_with_rows() {
        let one = due_card("box", "t1", 1);
        let three = IslandCard::due(
            "box".into(),
            "待办盒 1".into(),
            vec![
                DueLine {
                    todo_id: "a".into(),
                    text: "a".into(),
                },
                DueLine {
                    todo_id: "b".into(),
                    text: "b".into(),
                },
                DueLine {
                    todo_id: "c".into(),
                    text: "c".into(),
                },
            ],
            3,
        );
        assert!(one.expanded_h() > HEADER_H);
        assert!(three.expanded_h() > one.expanded_h());
    }

    #[test]
    fn sensitive_sources_are_filtered() {
        assert!(is_sensitive_source(Some("KeePassXC.exe")));
        assert!(is_sensitive_source(Some(
            r"C:\Program Files\1Password\1Password.exe"
        )));
        assert!(!is_sensitive_source(Some("notepad.exe")));
        assert!(!is_sensitive_source(None));
    }

    /// 相对时间文案覆盖"刚刚/分钟前/小时前"。
    #[test]
    fn relative_time_buckets() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        assert_eq!(relative_time(now), "刚刚");
        assert_eq!(relative_time(now - 180), "3 分钟前");
        assert_eq!(relative_time(now - 7200), "2 小时前");
    }
}
