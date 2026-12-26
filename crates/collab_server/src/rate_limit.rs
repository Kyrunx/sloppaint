//! Per-IP sliding-window join rate limiter protecting 6-hex room codes from brute force.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct JoinRateLimiter {
    window: Duration,
    max_failures: usize,
    failures: HashMap<IpAddr, VecDeque<Instant>>,
}

impl JoinRateLimiter {
    pub fn new(window: Duration, max_failures: usize) -> Self {
        Self {
            window,
            max_failures: max_failures.max(1),
            failures: HashMap::new(),
        }
    }

    pub fn update_limits(&mut self, window: Duration, max_failures: usize) {
        self.window = window.max(Duration::from_secs(5));
        self.max_failures = max_failures.max(1);
    }

    pub fn clear(&mut self) {
        self.failures.clear();
    }

    #[cfg(test)]
    pub fn window_secs(&self) -> u64 {
        self.window.as_secs()
    }

    #[cfg(test)]
    pub fn max_failures(&self) -> usize {
        self.max_failures
    }

    pub fn is_limited(&mut self, ip: IpAddr, now: Instant) -> bool {
        let Some(q) = self.failures.get_mut(&ip) else {
            return false;
        };
        while let Some(&ts) = q.front() {
            if now.duration_since(ts) > self.window {
                q.pop_front();
            } else {
                break;
            }
        }
        q.len() >= self.max_failures
    }

    pub fn record_failure(&mut self, ip: IpAddr, now: Instant) {
        let q = self.failures.entry(ip).or_default();
        while let Some(&ts) = q.front() {
            if now.duration_since(ts) > self.window {
                q.pop_front();
            } else {
                break;
            }
        }
        q.push_back(now);
        if self.failures.len() > 4096 {
            self.failures.retain(|_, v| {
                v.back()
                    .is_some_and(|&last| now.duration_since(last) <= self.window)
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn rate_limiter_blocks_after_threshold_and_expires() {
        let mut rl = JoinRateLimiter::new(Duration::from_secs(60), 3);
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let t0 = Instant::now();
        assert!(!rl.is_limited(ip, t0));
        rl.record_failure(ip, t0);
        rl.record_failure(ip, t0);
        assert!(!rl.is_limited(ip, t0));
        rl.record_failure(ip, t0);
        assert!(rl.is_limited(ip, t0));
        assert!(!rl.is_limited(ip, t0 + Duration::from_secs(61)));
    }
}
