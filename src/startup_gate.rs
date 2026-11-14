//! 开机自启的「等桌面就绪 + 额外延迟」门控（纯逻辑，便于单测）。
//!
//! 登录早期会话里，Progman/WorkerW、DefView、任务栏可能还没创建完，资源管理器也
//! 可能正在重启。此时若立刻隐藏系统图标层或迁移棋盘布局，会把桌面洗成空布局。
//! 因此自启进程先按固定间隔采样桌面就绪状态，连续多次成功才算稳定；超过上限
//! 则放弃等待照常启动（宁可晚一点，也不能永远不出现）。

use std::time::Duration;

/// 就绪采样间隔。
pub const READY_POLL: Duration = Duration::from_millis(250);
/// 连续多少次采样成功才算「资源管理器稳定」。
pub const READY_REQUIRED_STREAK: u32 = 3;
/// 等待上限：超时后仍然启动。
pub const READY_TIMEOUT: Duration = Duration::from_secs(20);
/// 额外延迟的上限（秒），避免配置写坏后睡太久。
pub const MAX_DELAY_SECS: u32 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitOutcome {
    /// 桌面已稳定就绪。
    Ready,
    /// 超过上限，按原计划继续启动。
    TimedOut,
}

/// 是否需要在启动时等待桌面（只有开机自启需要；手动启动通常是用户已经在用桌面）。
pub fn should_wait_for_desktop(autostart: bool) -> bool {
    autostart
}

/// 就绪之后的额外延迟；关闭自启或配置为 0 时不延迟。
pub fn extra_delay(autostart: bool, delay_secs: u32) -> Duration {
    if !autostart {
        return Duration::ZERO;
    }
    Duration::from_secs(delay_secs.min(MAX_DELAY_SECS) as u64)
}

/// 桌面就绪采样器：连续 `required` 次成功才返回 [`WaitOutcome::Ready`]。
#[derive(Clone, Debug)]
pub struct DesktopWaiter {
    required: u32,
    streak: u32,
    elapsed_ms: u64,
    timeout_ms: u64,
}

impl DesktopWaiter {
    pub fn new(required: u32, timeout: Duration) -> Self {
        Self {
            required: required.max(1),
            streak: 0,
            elapsed_ms: 0,
            timeout_ms: timeout.as_millis() as u64,
        }
    }

    /// 喂入一次采样；`step` 为本次采样消耗的时间。未得出结论时返回 `None`。
    pub fn observe(&mut self, ready: bool, step: Duration) -> Option<WaitOutcome> {
        self.elapsed_ms = self.elapsed_ms.saturating_add(step.as_millis() as u64);
        if ready {
            self.streak += 1;
            if self.streak >= self.required {
                return Some(WaitOutcome::Ready);
            }
        } else {
            self.streak = 0;
        }
        if self.elapsed_ms >= self.timeout_ms {
            return Some(WaitOutcome::TimedOut);
        }
        None
    }

    pub fn elapsed(&self) -> Duration {
        Duration::from_millis(self.elapsed_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_requires_consecutive_successes() {
        let mut w = DesktopWaiter::new(3, Duration::from_secs(20));
        assert_eq!(w.observe(true, READY_POLL), None);
        assert_eq!(w.observe(true, READY_POLL), None);
        assert_eq!(w.observe(true, READY_POLL), Some(WaitOutcome::Ready));
    }

    #[test]
    fn a_failed_sample_resets_the_streak() {
        let mut w = DesktopWaiter::new(3, Duration::from_secs(20));
        assert_eq!(w.observe(true, READY_POLL), None);
        assert_eq!(w.observe(false, READY_POLL), None);
        assert_eq!(w.observe(true, READY_POLL), None);
        assert_eq!(w.observe(true, READY_POLL), None);
        assert_eq!(w.observe(true, READY_POLL), Some(WaitOutcome::Ready));
    }

    #[test]
    fn times_out_and_still_starts() {
        let mut w = DesktopWaiter::new(3, Duration::from_millis(1000));
        for _ in 0..3 {
            assert_eq!(w.observe(false, READY_POLL), None);
        }
        assert_eq!(w.observe(false, READY_POLL), Some(WaitOutcome::TimedOut));
        assert_eq!(w.elapsed(), Duration::from_millis(1000));
    }

    #[test]
    fn delay_is_only_applied_for_autostart_and_clamped() {
        assert_eq!(extra_delay(false, 5), Duration::ZERO);
        assert_eq!(extra_delay(true, 0), Duration::ZERO);
        assert_eq!(extra_delay(true, 4), Duration::from_secs(4));
        assert_eq!(
            extra_delay(true, 999),
            Duration::from_secs(MAX_DELAY_SECS as u64)
        );
        assert!(should_wait_for_desktop(true));
        assert!(!should_wait_for_desktop(false));
    }
}
