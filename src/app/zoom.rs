//! 桌面图标 Ctrl+滚轮缩放：档位、上下限与滚轮换算。
//!
//! 这里只放纯逻辑（档位表、吸附、单方向步进、滚轮累计），不接触 egui 与配置，
//! 便于单测；真正的采样点在 `DeskApp::handle_desktop_zoom`。

/// 图标尺寸下限（物理像素，与设置页滑杆一致）。
pub const MIN_ICON: u32 = 24;
/// 图标尺寸上限（物理像素，与设置页滑杆一致）。
pub const MAX_ICON: u32 = 96;

/// 缩放档位：约每档 +10%，等比递增，避免某一格跨度过大。
/// 必须包含默认值 48，否则首次缩放会先跳到邻近档位。
const LADDER: [u32; 15] = [24, 27, 30, 33, 37, 41, 45, 48, 53, 59, 65, 72, 80, 88, 96];

/// 一次滚轮事件至少累计这么多点才走一档（触摸板的小增量会被合并）。
pub const WHEEL_STEP: f32 = 30.0;
/// 两档之间的最小间隔（秒）：连续滚动时最多约 22 档/秒，避免一格跳多档。
pub const WHEEL_COOLDOWN: f64 = 0.045;

/// 把任意尺寸吸附到最近的档位，并夹到上下限内。
pub fn snap(size: u32) -> u32 {
    let size = size.clamp(MIN_ICON, MAX_ICON);
    LADDER
        .iter()
        .copied()
        .min_by_key(|v| v.abs_diff(size))
        .unwrap_or(size)
}

/// 按一档放大（`up`）或缩小；已在端点时返回 `None`。
pub fn step(size: u32, up: bool) -> Option<u32> {
    let snapped = snap(size);
    let idx = match LADDER.binary_search(&snapped) {
        Ok(i) => i,
        // `snap` 的结果必然在档位表内；万一未来档位表改动，这里按最近位置兜底。
        Err(_) => LADDER.iter().position(|v| *v == snapped).unwrap_or(0),
    };
    if up {
        LADDER.get(idx + 1).copied()
    } else {
        idx.checked_sub(1).map(|i| LADDER[i])
    }
}

/// 滚轮累计器：把离散/平滑的滚轮增量折算成「每帧最多一档」。
pub struct WheelZoom {
    acc: f32,
    last_step_at: f64,
}

impl Default for WheelZoom {
    fn default() -> Self {
        Self {
            acc: 0.0,
            // 负无穷：启动后的第一次滚轮不受冷却影响。
            last_step_at: f64::NEG_INFINITY,
        }
    }
}

impl WheelZoom {
    /// 指针离开桌面、松开 Ctrl 或滚动方向反转时清空累计，避免残留触发。
    pub fn reset(&mut self) {
        self.acc = 0.0;
    }

    /// 喂入一帧的滚轮增量与时刻，返回 -1（缩小）/ 0（不动）/ +1（放大）。
    ///
    /// - 单帧增量再大也只走一档，杜绝「一格跳很多」；
    /// - 两档之间留冷却时间，密集事件不会连跳；
    /// - 方向反转立即清零，避免在临界点上抖动。
    pub fn feed(&mut self, delta: f32, now: f64) -> i32 {
        if delta == 0.0 {
            return 0;
        }
        if self.acc != 0.0 && self.acc.signum() != delta.signum() {
            self.acc = 0.0;
        }
        self.acc += delta;
        if self.acc.abs() < WHEEL_STEP {
            return 0;
        }
        if now - self.last_step_at < WHEEL_COOLDOWN {
            return 0;
        }
        self.last_step_at = now;
        let dir = if self.acc > 0.0 { 1 } else { -1 };
        // 走完一档就把累计清零：剩余增量不会在后续空闲帧里继续触发。
        self.acc = 0.0;
        dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ladder_is_monotonic_and_bounded() {
        for pair in LADDER.windows(2) {
            assert!(pair[0] < pair[1], "档位必须严格递增: {pair:?}");
        }
        assert_eq!(LADDER[0], MIN_ICON);
        assert_eq!(*LADDER.last().unwrap(), MAX_ICON);
    }

    #[test]
    fn snap_clamps_and_selects_nearest_rung() {
        assert_eq!(snap(0), MIN_ICON);
        assert_eq!(snap(10), MIN_ICON);
        assert_eq!(snap(1000), MAX_ICON);
        // 48 是默认值，必须正好落在档位上，避免首次缩放先跳一档。
        assert_eq!(snap(48), 48);
        // 50 距 48 两档、距 53 三档，应吸到 48。
        assert_eq!(snap(50), 48);
        assert_eq!(snap(52), 53);
    }

    #[test]
    fn step_stops_at_both_ends() {
        assert_eq!(step(MIN_ICON, false), None);
        assert_eq!(step(MIN_ICON, true), Some(27));
        assert_eq!(step(MAX_ICON, true), None);
        assert_eq!(step(MAX_ICON, false), Some(88));
        // 非档位输入先吸附再走一步。
        assert_eq!(step(49, true), Some(53));
    }

    #[test]
    fn wheel_needs_threshold_then_emits_single_step() {
        let mut w = WheelZoom::default();
        assert_eq!(w.feed(10.0, 0.0), 0);
        assert_eq!(w.feed(10.0, 0.0), 0);
        assert_eq!(w.feed(10.0, 0.0), 1);
        // 一帧巨大增量也只走一档。
        assert_eq!(w.feed(500.0, 1.0), 1);
        assert_eq!(w.feed(-500.0, 2.0), -1);
    }

    #[test]
    fn wheel_cooldown_limits_step_rate() {
        let mut w = WheelZoom::default();
        assert_eq!(w.feed(40.0, 10.0), 1);
        // 冷却期内不连跳。
        assert_eq!(w.feed(40.0, 10.01), 0);
        assert_eq!(w.feed(40.0, 10.02), 0);
        // 冷却结束后恢复。
        assert_eq!(w.feed(40.0, 10.1), 1);
    }

    #[test]
    fn wheel_reversal_resets_accumulator() {
        let mut w = WheelZoom::default();
        assert_eq!(w.feed(25.0, 0.0), 0);
        // 反向：清零后从 0 开始累计，不立刻触发。
        assert_eq!(w.feed(-20.0, 0.0), 0);
        assert_eq!(w.feed(-20.0, 1.0), -1);
    }
}
