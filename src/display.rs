//! 显示器配置的快照、比对与布局降级（纯逻辑，便于单测）。
//!
//! 启动时显示器枚举可能尚未稳定（登录早期、接/拔外接屏、改分辨率后 Windows
//! 会短暂给出旧的或临时的几何）。这里把「上次记录」与「当前枚举」做确定性对齐：
//!
//! - 先按工作区矩形 + DPI + 主屏标记精确匹配；
//! - 剩余屏幕按左上到右下的空间顺序配对（枚举顺序变化时仍能对上）；
//! - 对不上的槽位丢弃，交给棋盘规则重新落位（能对上的保留原列/行）。
//!
//! 盒子几何则采用「可抓取角落」判定：只要盒子仍有一块可点到的区域就保留原位置，
//! 完全落在屏幕外时才整体移入最近的显示器，避免把用户故意跨屏的布局夹坏。

use crate::config::{DesktopSlot, MonitorRecord};
use crate::platform::desktop::MonitorInfo;

/// 盒子在屏幕上至少要有这么宽/高的区域可见，才认为「用户还能抓到它」。
const GRAB_W: f32 = 80.0;
const GRAB_H: f32 = 40.0;

/// 枚举显示器并按左上到右下排序，保证 `desktop.slots.monitor` 下标稳定。
pub fn sorted_monitors() -> Vec<MonitorInfo> {
    let mut found = crate::platform::desktop::monitor_infos();
    sort_monitors(&mut found);
    found
}

pub fn sort_monitors(list: &mut [MonitorInfo]) {
    list.sort_by(|a, b| {
        (a.work.x, a.work.y)
            .cmp(&(b.work.x, b.work.y))
            .then(a.work.w.cmp(&b.work.w))
            .then(a.work.h.cmp(&b.work.h))
    });
}

pub fn record_of(m: &MonitorInfo) -> MonitorRecord {
    MonitorRecord {
        x: m.work.x,
        y: m.work.y,
        w: m.work.w,
        h: m.work.h,
        scale: m.scale,
        primary: m.primary,
    }
}

pub fn signature(monitors: &[MonitorInfo]) -> Vec<MonitorRecord> {
    monitors.iter().map(record_of).collect()
}

/// 由上次记录还原显示器几何，作为枚举稳定前的临时渲染基准。
pub fn monitors_from_records(records: &[MonitorRecord]) -> Vec<MonitorInfo> {
    records
        .iter()
        .map(|r| MonitorInfo {
            work: crate::platform::PxRect {
                x: r.x,
                y: r.y,
                w: r.w,
                h: r.h,
            },
            scale: r.scale,
            primary: r.primary,
        })
        .collect()
}

/// 两组显示器记录是否完全一致（几何、DPI、主屏标记都相同）。
pub fn same_layout(a: &[MonitorRecord], b: &[MonitorRecord]) -> bool {
    a == b
}

/// 旧显示器下标 → 新显示器下标。对不上的旧屏返回 `None`。
pub fn monitor_mapping(prev: &[MonitorRecord], cur: &[MonitorInfo]) -> Vec<Option<usize>> {
    let mut mapping = vec![None; prev.len()];
    let mut used = vec![false; cur.len()];
    // 1) 精确匹配：同一块屏（几何 + DPI + 主屏标记）直接沿用下标语义。
    for (i, p) in prev.iter().enumerate() {
        if let Some(j) = cur
            .iter()
            .enumerate()
            .position(|(j, m)| !used[j] && &record_of(m) == p)
        {
            mapping[i] = Some(j);
            used[j] = true;
        }
    }
    // 2) 剩余屏幕按空间顺序配对：数量变化（接/拔外接屏）时仍保留相对位置。
    let mut prev_left: Vec<usize> = (0..prev.len()).filter(|&i| mapping[i].is_none()).collect();
    prev_left.sort_by_key(|&i| (prev[i].x, prev[i].y, prev[i].w, prev[i].h));
    let mut cur_left: Vec<usize> = (0..cur.len()).filter(|&j| !used[j]).collect();
    cur_left.sort_by_key(|&j| {
        let w = cur[j].work;
        (w.x, w.y, w.w, w.h)
    });
    for (i, j) in prev_left.into_iter().zip(cur_left) {
        mapping[i] = Some(j);
    }
    mapping
}

/// 按显示器映射重写棋盘槽位：对不上的槽位丢弃（随后按棋盘规则重新落位）。
///
/// 返回 `(新槽位, 丢弃数)`。能对上的槽位保留原 `col/row`，越界由
/// [`crate::model::assign_board_slots`] 夹取到新网格。
pub fn remap_slots(
    prev_monitors: &[MonitorRecord],
    cur_monitors: &[MonitorInfo],
    slots: &[DesktopSlot],
) -> (Vec<DesktopSlot>, usize) {
    let mapping = monitor_mapping(prev_monitors, cur_monitors);
    let mut out = Vec::with_capacity(slots.len());
    let mut dropped = 0usize;
    for slot in slots {
        match mapping.get(slot.monitor).copied().flatten() {
            Some(new_index) => out.push(DesktopSlot {
                key: slot.key.clone(),
                monitor: new_index,
                col: slot.col,
                row: slot.row,
            }),
            None => dropped += 1,
        }
    }
    (out, dropped)
}

/// 盒子是否还有可抓取的可见区域。
fn has_grabbable_area(x: f32, y: f32, w: f32, h: f32, monitors: &[MonitorInfo]) -> bool {
    let gw = w.min(GRAB_W);
    let gh = h.min(GRAB_H);
    monitors.iter().any(|m| {
        let r = m.work;
        x + gw > r.x as f32 && x < r.right() as f32 && y + gh > r.y as f32 && y < r.bottom() as f32
    })
}

fn nearest_monitor(x: f32, y: f32, monitors: &[MonitorInfo]) -> MonitorInfo {
    monitors
        .iter()
        .copied()
        .min_by(|a, b| {
            let da = (a.work.x as f32 + a.work.w as f32 * 0.5 - x).powi(2)
                + (a.work.y as f32 + a.work.h as f32 * 0.5 - y).powi(2);
            let db = (b.work.x as f32 + b.work.w as f32 * 0.5 - x).powi(2)
                + (b.work.y as f32 + b.work.h as f32 * 0.5 - y).powi(2);
            da.total_cmp(&db)
        })
        .unwrap_or(monitors[0])
}

/// 所有显示器工作区的包围盒（物理像素）。
fn union_rect(monitors: &[MonitorInfo]) -> crate::platform::PxRect {
    let mut left = i32::MAX;
    let mut top = i32::MAX;
    let mut right = i32::MIN;
    let mut bottom = i32::MIN;
    for m in monitors {
        left = left.min(m.work.x);
        top = top.min(m.work.y);
        right = right.max(m.work.right());
        bottom = bottom.max(m.work.bottom());
    }
    crate::platform::PxRect {
        x: left,
        y: top,
        w: right - left,
        h: bottom - top,
    }
}

/// 把明显落在屏幕外的盒子移回最近的显示器工作区；仍在屏内的盒子保持原位。
///
/// 「仍在屏内」= 至少有一块 80x40 的可抓取区域。跨屏摆放的盒子因此不会被夹坏；
/// 但尺寸始终限制在所有工作区的包围盒内，避免拖出虚拟屏幕。
/// 完全在屏外时整体移入最近的显示器，并按该屏尺寸收缩。
pub fn clamp_box_to_monitors(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    monitors: &[MonitorInfo],
    min_w: f32,
    min_h: f32,
) -> (f32, f32, f32, f32) {
    if monitors.is_empty() {
        return (x, y, w, h);
    }
    if has_grabbable_area(x, y, w, h, monitors) {
        let u = union_rect(monitors);
        let nw = w.min((u.right() as f32 - x).max(min_w)).max(min_w);
        let nh = h.min((u.bottom() as f32 - y).max(min_h)).max(min_h);
        return (x, y, nw, nh);
    }
    let target = nearest_monitor(x + w * 0.5, y + h * 0.5, monitors);
    let r = target.work;
    let nw = w.min(r.w as f32).max(min_w);
    let nh = h.min(r.h as f32).max(min_h);
    let nx = x.clamp(r.x as f32, (r.right() as f32 - nw).max(r.x as f32));
    let ny = y.clamp(r.y as f32, (r.bottom() as f32 - nh).max(r.y as f32));
    (nx, ny, nw, nh)
}

/// 启动期显示器稳定性跟踪：连续两次采样一致、或到达超时才认为「稳定」。
///
/// 这样启动早期拿到临时的单屏/低分辨率枚举时不会立刻校正布局；等 Windows
/// 真正把显示器拓扑报全后再一次性校正。
#[derive(Clone, Debug)]
pub struct MonitorStability {
    prev: Vec<MonitorRecord>,
    streak: u32,
    elapsed: f64,
    required: u32,
    timeout: f64,
    done: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonitorStatus {
    /// 本次采样与上次不同：调用方应先用新几何渲染（不提交槽位）。
    Changed,
    /// 尚未稳定：保持当前（可能是上次记录的）布局渲染。
    Settling,
    /// 已稳定（连续一致或超时）：可以校正布局并落盘。
    Stable,
}

impl MonitorStability {
    pub fn new(initial: Vec<MonitorRecord>, required: u32, timeout: f64) -> Self {
        Self {
            prev: initial,
            streak: 1,
            elapsed: 0.0,
            required: required.max(1),
            timeout: timeout.max(0.0),
            done: false,
        }
    }

    /// 喂入一次采样；`dt` 为距上次采样的秒数。
    pub fn observe(&mut self, sample: &[MonitorRecord], dt: f64) -> MonitorStatus {
        if self.done {
            return MonitorStatus::Stable;
        }
        self.elapsed += dt.max(0.0);
        if sample != self.prev.as_slice() {
            self.prev = sample.to_vec();
            self.streak = 1;
            if self.elapsed >= self.timeout {
                self.done = true;
                return MonitorStatus::Stable;
            }
            return MonitorStatus::Changed;
        }
        self.streak += 1;
        if self.streak >= self.required || self.elapsed >= self.timeout {
            self.done = true;
            MonitorStatus::Stable
        } else {
            MonitorStatus::Settling
        }
    }

    pub fn is_done(&self) -> bool {
        self.done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::PxRect;

    fn mon(x: i32, y: i32, w: i32, h: i32, scale: f32, primary: bool) -> MonitorInfo {
        MonitorInfo {
            work: PxRect { x, y, w, h },
            scale,
            primary,
        }
    }

    fn rec(x: i32, y: i32, w: i32, h: i32, scale: f32, primary: bool) -> MonitorRecord {
        MonitorRecord {
            x,
            y,
            w,
            h,
            scale,
            primary,
        }
    }

    fn slot(key: &str, monitor: usize, col: usize, row: usize) -> DesktopSlot {
        DesktopSlot {
            key: key.to_string(),
            monitor,
            col,
            row,
        }
    }

    #[test]
    fn sort_orders_left_to_right_then_top_to_bottom() {
        let mut list = vec![
            mon(1920, 0, 1920, 1080, 1.0, false),
            mon(0, 0, 1920, 1080, 1.0, true),
            mon(0, -1080, 1920, 1080, 1.0, false),
        ];
        sort_monitors(&mut list);
        assert_eq!(list[0].work.y, -1080);
        assert_eq!(list[1].work.x, 0);
        assert_eq!(list[2].work.x, 1920);
    }

    #[test]
    fn mapping_is_identity_when_monitors_unchanged() {
        let prev = vec![
            rec(0, 0, 1920, 1040, 1.0, true),
            rec(1920, 0, 1280, 1024, 1.5, false),
        ];
        let cur = vec![
            mon(0, 0, 1920, 1040, 1.0, true),
            mon(1920, 0, 1280, 1024, 1.5, false),
        ];
        assert_eq!(monitor_mapping(&prev, &cur), vec![Some(0), Some(1)]);
        let slots = vec![slot("a", 0, 1, 2), slot("b", 1, 0, 0)];
        let (out, dropped) = remap_slots(&prev, &cur, &slots);
        assert_eq!(dropped, 0);
        assert_eq!(out, slots);
    }

    #[test]
    fn mapping_follows_exact_monitor_when_enumeration_order_changes() {
        // 枚举顺序颠倒，但每块屏的几何一致：槽位必须跟着屏走，而不是跟着下标走。
        let prev = vec![
            rec(0, 0, 1920, 1040, 1.0, true),
            rec(1920, 0, 1280, 1024, 1.5, false),
        ];
        let cur = vec![
            mon(1920, 0, 1280, 1024, 1.5, false),
            mon(0, 0, 1920, 1040, 1.0, true),
        ];
        assert_eq!(monitor_mapping(&prev, &cur), vec![Some(1), Some(0)]);
        let (out, dropped) = remap_slots(&prev, &cur, &[slot("a", 1, 0, 0)]);
        assert_eq!(dropped, 0);
        assert_eq!(out[0].monitor, 0, "副屏槽位应改写到当前枚举下标 0");
    }

    #[test]
    fn slots_on_removed_monitor_are_dropped_for_board_reflow() {
        let prev = vec![
            rec(0, 0, 1920, 1040, 1.0, true),
            rec(1920, 0, 1280, 1024, 1.0, false),
        ];
        let cur = vec![mon(0, 0, 1920, 1040, 1.0, true)];
        let (out, dropped) = remap_slots(&prev, &cur, &[slot("a", 0, 0, 0), slot("b", 1, 1, 0)]);
        assert_eq!(dropped, 1, "拔掉的屏上的槽位应丢弃并重新落位");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].key, "a");
    }

    #[test]
    fn added_monitor_keeps_existing_slots() {
        let prev = vec![rec(0, 0, 1920, 1040, 1.0, true)];
        let cur = vec![
            mon(0, 0, 1920, 1040, 1.0, true),
            mon(1920, 0, 1280, 1024, 1.0, false),
        ];
        let (out, dropped) = remap_slots(&prev, &cur, &[slot("a", 0, 3, 2)]);
        assert_eq!(dropped, 0);
        assert_eq!((out[0].monitor, out[0].col, out[0].row), (0, 3, 2));
    }

    #[test]
    fn resolution_change_keeps_slot_and_grid_clamps_later() {
        // 分辨率变小：槽位保留（monitor/col/row 不变），越界由棋盘夹取，不在这里洗掉。
        let prev = vec![rec(0, 0, 1920, 1040, 1.0, true)];
        let cur = vec![mon(0, 0, 1280, 720, 1.0, true)];
        let (out, dropped) = remap_slots(&prev, &cur, &[slot("a", 0, 5, 8)]);
        assert_eq!(dropped, 0);
        assert_eq!((out[0].col, out[0].row), (5, 8));
    }

    #[test]
    fn records_restore_render_geometry() {
        let records = vec![
            rec(0, 0, 1920, 1040, 1.0, true),
            rec(1920, 0, 1280, 1024, 1.5, false),
        ];
        assert_eq!(
            monitors_from_records(&records),
            vec![
                mon(0, 0, 1920, 1040, 1.0, true),
                mon(1920, 0, 1280, 1024, 1.5, false),
            ]
        );
        assert_eq!(signature(&monitors_from_records(&records)), records);
    }

    #[test]
    fn clamp_moves_fully_offscreen_box_into_nearest_monitor() {
        let monitors = vec![mon(0, 0, 1920, 1040, 1.0, true)];
        let (x, y, w, h) =
            clamp_box_to_monitors(5000.0, 3000.0, 420.0, 320.0, &monitors, 200.0, 120.0);
        assert_eq!((x, y, w, h), (1500.0, 720.0, 420.0, 320.0));
    }

    #[test]
    fn clamp_keeps_partially_visible_box_for_cross_screen_layout() {
        let monitors = vec![
            mon(0, 0, 1920, 1040, 1.0, true),
            mon(1920, 0, 1920, 1040, 1.0, false),
        ];
        // 横跨两屏的盒子：左上角在左屏可抓取，保持原样。
        let r = clamp_box_to_monitors(1500.0, 200.0, 900.0, 400.0, &monitors, 200.0, 120.0);
        assert_eq!(r, (1500.0, 200.0, 900.0, 400.0));
    }

    #[test]
    fn clamp_shrinks_oversized_box_to_visible_area() {
        let monitors = vec![mon(0, 0, 1280, 720, 1.0, true)];
        let (x, y, w, h) =
            clamp_box_to_monitors(100.0, 100.0, 4000.0, 3000.0, &monitors, 200.0, 120.0);
        assert_eq!((x, y, w, h), (100.0, 100.0, 1180.0, 620.0));
        assert!(x + w <= 1280.0 && y + h <= 720.0);
    }

    #[test]
    fn clamp_noop_without_monitors() {
        assert_eq!(
            clamp_box_to_monitors(1.0, 2.0, 3.0, 4.0, &[], 10.0, 10.0),
            (1.0, 2.0, 3.0, 4.0)
        );
    }

    #[test]
    fn stability_needs_consecutive_equal_samples() {
        let a = vec![rec(0, 0, 1920, 1040, 1.0, true)];
        let b = vec![rec(0, 0, 1280, 720, 1.0, true)];
        // 启动基线是上次记录的 b，第一次采到 a：判为变化，不立刻校正。
        let mut st = MonitorStability::new(b, 2, 3.0);
        assert_eq!(st.observe(&a, 0.25), MonitorStatus::Changed);
        assert_eq!(st.observe(&a, 0.25), MonitorStatus::Stable);
        assert!(st.is_done());
        // 已结束后不再反复触发校正。
        assert_eq!(st.observe(&a, 0.25), MonitorStatus::Stable);
    }

    #[test]
    fn stability_times_out_without_flickering_layout() {
        let a = vec![rec(0, 0, 1920, 1040, 1.0, true)];
        let b = vec![rec(0, 0, 1280, 720, 1.0, true)];
        let mut st = MonitorStability::new(a.clone(), 2, 1.0);
        assert_eq!(st.observe(&b, 0.25), MonitorStatus::Changed);
        assert_eq!(st.observe(&a, 0.25), MonitorStatus::Changed);
        assert_eq!(st.observe(&b, 0.25), MonitorStatus::Changed);
        // 第 4 次累计 1.0s，超时后即使仍在变化也必须稳定下来，避免永远不校正。
        assert_eq!(st.observe(&a, 0.25), MonitorStatus::Stable);
    }
}
