use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// Lock-free fast-path global bandwidth limiter.
/// When `limit_bps == 0` (the default), `acquire` returns immediately with zero contention.
pub struct RateLimiter {
    limit_bps: AtomicU64,
    state: Mutex<BucketState>,
}

struct BucketState {
    tokens: f64,
    last_refill: Instant,
}

impl RateLimiter {
    pub fn new(limit_bps: u64) -> Self {
        Self {
            limit_bps: AtomicU64::new(limit_bps),
            state: Mutex::new(BucketState {
                tokens: limit_bps as f64,
                last_refill: Instant::now(),
            }),
        }
    }

    pub fn set_limit(&self, limit_bps: u64) {
        self.limit_bps.store(limit_bps, Ordering::Relaxed);
    }

    pub fn get_limit(&self) -> u64 {
        self.limit_bps.load(Ordering::Relaxed)
    }

    /// Wait until `bytes` can be consumed under the configured bandwidth cap.
    /// Returns immediately when unlimited (`limit_bps == 0`).
    pub async fn acquire(&self, bytes: u64) {
        let limit = self.limit_bps.load(Ordering::Relaxed);
        if limit == 0 || bytes == 0 {
            return;
        }

        loop {
            let limit = self.limit_bps.load(Ordering::Relaxed);
            if limit == 0 {
                return;
            }

            let wait_duration = {
                let mut state = self.state.lock().await;
                let now = Instant::now();
                let elapsed = now.duration_since(state.last_refill).as_secs_f64();
                state.last_refill = now;

                // Allow up to 0.5s burst for smooth TCP windowing
                let capacity = (limit as f64 * 0.5).max(bytes as f64).max(65_536.0);
                state.tokens = (state.tokens + elapsed * limit as f64).min(capacity);

                let needed = bytes as f64;
                if state.tokens >= needed {
                    state.tokens -= needed;
                    None
                } else {
                    let deficit = needed - state.tokens;
                    state.tokens = 0.0;
                    let secs = (deficit / limit as f64).clamp(0.002, 0.25);
                    Some(Duration::from_secs_f64(secs))
                }
            };

            match wait_duration {
                None => return,
                Some(d) => tokio::time::sleep(d).await,
            }
        }
    }
}
