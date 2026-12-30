//! 进程内按 IP 固定窗口限流。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub struct RateLimits {
    pub register: u32,
    pub join: u32,
    pub token: u32,
    pub window: Duration,
}

impl Default for RateLimits {
    fn default() -> Self {
        RateLimits {
            register: 10,
            join: 20,
            token: 120,
            window: Duration::from_secs(60),
        }
    }
}

#[derive(Debug)]
pub struct RateLimiter {
    limits: RateLimits,
    entries: Mutex<HashMap<(String, &'static str), (Instant, u32)>>,
}

impl RateLimiter {
    pub fn new(limits: RateLimits) -> Self {
        RateLimiter {
            limits,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// 记录一次请求；超过限制返回 false（不增加计数）。
    pub fn allow(&self, ip: &str, bucket: &'static str, now: Instant) -> bool {
        let limit = match bucket {
            "register" => self.limits.register,
            "join" => self.limits.join,
            "token" => self.limits.token,
            _ => u32::MAX,
        };
        let mut map = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        if map.len() > 1024 {
            map.retain(|_, (start, _)| now.duration_since(*start) < self.limits.window);
        }
        let entry = map
            .entry((ip.to_string(), bucket))
            .or_insert((now, 0));
        if now.duration_since(entry.0) >= self.limits.window {
            *entry = (now, 0);
        }
        if entry.1 >= limit {
            return false;
        }
        entry.1 += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_window_limits_and_resets() {
        let limiter = RateLimiter::new(RateLimits {
            register: 2,
            join: 2,
            token: 2,
            window: Duration::from_secs(60),
        });
        let t0 = Instant::now();
        assert!(limiter.allow("1.1.1.1", "register", t0));
        assert!(limiter.allow("1.1.1.1", "register", t0));
        assert!(!limiter.allow("1.1.1.1", "register", t0), "超限拒绝");
        // 不同 IP / 不同桶独立
        assert!(limiter.allow("2.2.2.2", "register", t0));
        assert!(limiter.allow("1.1.1.1", "join", t0));
        // 窗口过期后重置
        assert!(limiter.allow("1.1.1.1", "register", t0 + Duration::from_secs(61)));
    }
}
