//! Token-bucket bandwidth control, connection rate limiting, and simple
//! abuse detection shared by coordination and relay servers.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::json;
use skein_types::{ErrorCode, SkeinError, SkeinResult};

#[derive(Debug)]
struct BucketState {
    tokens: f64,
    last_refill: Instant,
}

/// Continuous token bucket. `capacity` is the maximum burst in bytes and
/// `refill_per_second` is the sustained bytes-per-second allowance.
#[derive(Debug)]
pub struct TokenBucket {
    capacity: f64,
    refill_per_second: f64,
    state: Mutex<BucketState>,
}

impl TokenBucket {
    pub fn new(bytes_per_second: u64, burst_bytes: u64) -> Self {
        let capacity = burst_bytes.max(1) as f64;
        Self {
            capacity,
            refill_per_second: bytes_per_second.max(1) as f64,
            state: Mutex::new(BucketState {
                tokens: capacity,
                last_refill: Instant::now(),
            }),
        }
    }

    fn refill(&self, state: &mut BucketState, now: Instant) {
        let elapsed = now
            .saturating_duration_since(state.last_refill)
            .as_secs_f64();
        if elapsed > 0.0 {
            state.tokens = (state.tokens + elapsed * self.refill_per_second).min(self.capacity);
            state.last_refill = now;
        }
    }

    /// Attempts to consume `bytes`. Returns the time to wait before retrying
    /// when the bucket does not currently have enough tokens.
    pub fn try_consume(&self, bytes: u64) -> Result<(), Duration> {
        let now = Instant::now();
        let Ok(mut state) = self.state.lock() else {
            return Ok(());
        };
        self.refill(&mut state, now);
        let requested = bytes as f64;
        if requested > self.capacity {
            // Allow large frames to pass only as capacity grows; report wait
            // time for the full amount rather than dropping unfairly.
            let wait = Duration::from_secs_f64((requested / self.refill_per_second).max(0.001));
            return Err(wait);
        }
        if state.tokens >= requested {
            state.tokens -= requested;
            Ok(())
        } else {
            let deficit = requested - state.tokens;
            Err(Duration::from_secs_f64(
                (deficit / self.refill_per_second).max(0.001),
            ))
        }
    }

    pub async fn acquire(&self, bytes: u64) {
        loop {
            match self.try_consume(bytes) {
                Ok(()) => return,
                Err(wait) => tokio::time::sleep(wait).await,
            }
        }
    }
}

#[derive(Debug)]
struct WindowEntry {
    events: VecDeque<Instant>,
    blocked_until: Option<Instant>,
}

/// Per-key sliding-window rate limiter and failure-based anomaly detector.
#[derive(Debug)]
pub struct ConnectionLimiter {
    max_per_window: u32,
    window: Duration,
    failure_threshold: u32,
    ban_duration: Duration,
    entries: Mutex<HashMap<String, WindowEntry>>,
}

impl ConnectionLimiter {
    pub fn new(
        max_per_window: u32,
        window: Duration,
        failure_threshold: u32,
        ban_duration: Duration,
    ) -> Self {
        Self {
            max_per_window: max_per_window.max(1),
            window,
            failure_threshold: failure_threshold.max(1),
            ban_duration,
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub fn check_connection(&self, key: &str) -> SkeinResult<()> {
        let now = Instant::now();
        let Ok(mut entries) = self.entries.lock() else {
            return Ok(());
        };
        let entry = entries
            .entry(key.to_owned())
            .or_insert_with(|| WindowEntry {
                events: VecDeque::new(),
                blocked_until: None,
            });
        if let Some(blocked_until) = entry.blocked_until {
            if blocked_until > now {
                let retry_after_ms = (blocked_until - now).as_millis().max(1) as u64;
                return Err(rate_limited(
                    "connection rate limit exceeded; temporarily blocked",
                    retry_after_ms,
                ));
            }
            entry.blocked_until = None;
        }
        while let Some(front) = entry.events.front() {
            if now.duration_since(*front) >= self.window {
                entry.events.pop_front();
            } else {
                break;
            }
        }
        if entry.events.len() >= self.max_per_window as usize {
            let retry_after_ms = entry
                .events
                .front()
                .map(|first| {
                    self.window
                        .saturating_sub(now.duration_since(*first))
                        .as_millis()
                        .max(1) as u64
                })
                .unwrap_or(1000);
            return Err(rate_limited(
                "connection rate limit exceeded",
                retry_after_ms,
            ));
        }
        entry.events.push_back(now);
        Ok(())
    }

    /// Records an authentication failure; returns true when the key crosses
    /// the anomaly threshold and is temporarily banned.
    pub fn record_failure(&self, key: &str) -> bool {
        let now = Instant::now();
        let Ok(mut entries) = self.entries.lock() else {
            return false;
        };
        let entry = entries
            .entry(key.to_owned())
            .or_insert_with(|| WindowEntry {
                events: VecDeque::new(),
                blocked_until: None,
            });
        while let Some(front) = entry.events.front() {
            if now.duration_since(*front) >= self.window {
                entry.events.pop_front();
            } else {
                break;
            }
        }
        entry.events.push_back(now);
        if entry.events.len() >= self.failure_threshold as usize {
            entry.blocked_until = Some(now + self.ban_duration);
            entry.events.clear();
            true
        } else {
            false
        }
    }

    pub fn is_blocked(&self, key: &str) -> Option<Duration> {
        let now = Instant::now();
        let entries = self.entries.lock().ok()?;
        let entry = entries.get(key)?;
        entry
            .blocked_until
            .filter(|until| *until > now)
            .map(|until| until - now)
    }

    pub fn prune(&self) {
        let now = Instant::now();
        let Ok(mut entries) = self.entries.lock() else {
            return;
        };
        entries.retain(|_, entry| {
            let active_block = entry.blocked_until.is_some_and(|until| until > now);
            let active_window = entry
                .events
                .back()
                .is_some_and(|last| now.duration_since(*last) < self.window);
            active_block || active_window
        });
    }
}

pub fn rate_limited(message: impl Into<String>, retry_after_ms: u64) -> SkeinError {
    SkeinError::new(ErrorCode::RateLimited, message)
        .with_retryable(true)
        .with_details(json!({ "retry_after_ms": retry_after_ms.max(1) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_bucket_refills_over_time() {
        let bucket = TokenBucket::new(1000, 1000);
        bucket.try_consume(800).unwrap();
        assert!(bucket.try_consume(500).is_err());
        std::thread::sleep(Duration::from_millis(350));
        bucket.try_consume(200).unwrap();
    }

    #[test]
    fn connection_limiter_blocks_over_limit_and_after_failures() {
        let limiter =
            ConnectionLimiter::new(2, Duration::from_secs(60), 2, Duration::from_secs(30));
        limiter.check_connection("192.0.2.1:1000").unwrap();
        limiter.check_connection("192.0.2.1:1000").unwrap();
        let error = limiter.check_connection("192.0.2.1:1000").unwrap_err();
        assert_eq!(error.code, ErrorCode::RateLimited);
        assert!(error.details.unwrap()["retry_after_ms"].as_u64().unwrap() > 0);

        assert!(!limiter.record_failure("198.51.100.7"));
        assert!(limiter.record_failure("198.51.100.7"));
        assert!(limiter.is_blocked("198.51.100.7").is_some());
    }
}
