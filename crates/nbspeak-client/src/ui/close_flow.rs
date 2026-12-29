//! 关闭窗口时的延迟关闭状态机。

use std::time::{Duration, Instant};

/// 有活动会话时等待清理的最长时间。
pub const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDecision {
    /// 直接关闭窗口。
    CloseNow,
    /// 延迟关闭：保持窗口，等待会话清理完成或超时。
    Defer,
}

#[derive(Debug, Default, Clone)]
pub struct CloseFlow {
    closing: bool,
    deadline: Option<Instant>,
}

impl CloseFlow {
    /// 收到关闭请求：无活动会话直接关闭；有会话（或正在清理）延迟并保持原超时点。
    pub fn on_close_requested(&mut self, now: Instant, has_session: bool) -> CloseDecision {
        if !has_session {
            self.closing = false;
            self.deadline = None;
            return CloseDecision::CloseNow;
        }
        if !self.closing {
            self.closing = true;
            self.deadline = Some(now + CLOSE_TIMEOUT);
        }
        CloseDecision::Defer
    }

    /// 会话已发送 Ended：返回是否应关闭窗口（仅在清理期间收到才关闭）。
    pub fn on_session_ended(&mut self) -> bool {
        let was_closing = self.closing;
        self.closing = false;
        self.deadline = None;
        was_closing
    }

    /// 超时兜底：到期返回 true 并要求关闭窗口。
    pub fn on_timeout(&mut self, now: Instant) -> bool {
        if self.closing && self.deadline.is_some_and(|deadline| now >= deadline) {
            self.closing = false;
            self.deadline = None;
            true
        } else {
            false
        }
    }

    pub fn is_closing(&self) -> bool {
        self.closing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_flow_no_session_closes_immediately() {
        let mut flow = CloseFlow::default();
        assert_eq!(
            flow.on_close_requested(Instant::now(), false),
            CloseDecision::CloseNow
        );
        assert!(!flow.is_closing());
    }

    #[test]
    fn close_flow_active_session_defers_and_cleanup_closes() {
        let mut flow = CloseFlow::default();
        let now = Instant::now();
        assert_eq!(
            flow.on_close_requested(now, true),
            CloseDecision::Defer
        );
        assert!(flow.is_closing());
        // 清理完成（收到 Ended）→ 应关闭窗口
        assert!(flow.on_session_ended());
        assert!(!flow.is_closing());
        // 再次 Ended 不重复关闭
        assert!(!flow.on_session_ended());
    }

    #[test]
    fn close_flow_repeated_requests_keep_deferring_without_extending_deadline() {
        let mut flow = CloseFlow::default();
        let t0 = Instant::now();
        assert_eq!(flow.on_close_requested(t0, true), CloseDecision::Defer);
        let t1 = t0 + Duration::from_millis(1500);
        assert_eq!(flow.on_close_requested(t1, true), CloseDecision::Defer);
        // 截止时间仍是 t0 + 2s：t0+1.9s 未超时，t0+2s 到期
        assert!(!flow.on_timeout(t0 + Duration::from_millis(1900)));
        assert!(flow.on_timeout(t0 + CLOSE_TIMEOUT));
        // 超时关闭后不再重复触发
        assert!(!flow.on_timeout(t0 + Duration::from_secs(5)));
        assert!(!flow.is_closing());
    }

    #[test]
    fn close_flow_timeout_fallback_after_two_seconds() {
        let mut flow = CloseFlow::default();
        let t0 = Instant::now();
        assert_eq!(flow.on_close_requested(t0, true), CloseDecision::Defer);
        assert!(!flow.on_timeout(t0 + Duration::from_millis(1999)));
        assert!(flow.on_timeout(t0 + Duration::from_millis(2000)));
    }

    #[test]
    fn close_flow_ended_without_close_request_does_not_close_window() {
        let mut flow = CloseFlow::default();
        // 用户主动离开（未点关闭窗口）时收到 Ended：不应触发关闭窗口
        assert!(!flow.on_session_ended());
        assert!(!flow.is_closing());
    }

    #[test]
    fn close_flow_second_request_after_cleared_closes_immediately() {
        let mut flow = CloseFlow::default();
        let t0 = Instant::now();
        assert_eq!(flow.on_close_requested(t0, true), CloseDecision::Defer);
        assert!(flow.on_session_ended());
        // 会话已结束，再次请求关闭直接关闭
        assert_eq!(
            flow.on_close_requested(t0 + Duration::from_millis(100), false),
            CloseDecision::CloseNow
        );
    }
}
