//! Per-subject rate limiting for `/api/v1/commands*` and `/mcp`.
//!
//! GCRA (the token bucket expressed as one timestamp per subject): each
//! request advances the subject's theoretical arrival time (TAT) by
//! `60s / requests_per_minute`; a request is refused when that would put the
//! TAT more than `burst` intervals ahead of now. Over the limit is a `429
//! RATE_LIMITED` with `Retry-After`.
//!
//! - **Key:** the authenticated [`Identity::subject`] (all keys of one owner
//!   share a bucket). With auth off (dev), the client IP from the socket, or
//!   the first `X-Forwarded-For` hop when `trust_forwarded_for` is set; with
//!   neither (in-process tests), one shared `anon` bucket.
//! - **Order:** runs after authentication, so unauthenticated requests are
//!   401s and never touch a bucket. Idempotent replays are requests too and
//!   count, so replaying a key cannot be used to skip the limiter.
//! - **Memory:** a bucket whose TAT has passed is indistinguishable from a
//!   fresh one, so it is dropped. Idle buckets are swept every minute and
//!   whenever `max_tracked` is reached; if the map is still full, a new
//!   subject is refused (fail closed) until buckets drain.
//! - **Scope:** per process. Several replicas each allow the full rate.

use super::problem::ApiError;
use app_config::RateLimitConfig;
use axum::{
    extract::{ConnectInfo, Request, State},
    middleware::Next,
    response::Response,
};
use engine::Identity;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How often idle buckets are swept even when the map is not full.
const SWEEP_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Allow,
    Reject { retry_after: Duration },
}

pub(crate) struct RateLimiter {
    /// Time one request "costs".
    interval: Duration,
    /// How far ahead of now a TAT may run (`interval * burst`).
    tolerance: Duration,
    max_tracked: usize,
    trust_forwarded_for: bool,
    state: Mutex<Buckets>,
}

struct Buckets {
    tat: HashMap<String, Instant>,
    last_sweep: Instant,
}

impl RateLimiter {
    /// `None` when disabled, or when `requests_per_minute` is 0.
    pub(crate) fn from_config(cfg: &RateLimitConfig) -> Option<Self> {
        if !cfg.enabled || cfg.requests_per_minute == 0 {
            return None;
        }
        let interval = Duration::from_secs(60) / cfg.requests_per_minute;
        Some(Self {
            interval,
            tolerance: interval * cfg.burst.max(1),
            max_tracked: cfg.max_tracked.max(1),
            trust_forwarded_for: cfg.trust_forwarded_for,
            state: Mutex::new(Buckets {
                tat: HashMap::new(),
                last_sweep: Instant::now(),
            }),
        })
    }

    pub(crate) fn check(&self, key: &str) -> Decision {
        self.check_at(key, Instant::now())
    }

    pub(crate) fn check_at(&self, key: &str, now: Instant) -> Decision {
        // A poisoned lock only means another request panicked mid-update;
        // the map is still a valid map.
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let known = st.tat.contains_key(key);
        let full = !known && st.tat.len() >= self.max_tracked;
        if full || now.saturating_duration_since(st.last_sweep) >= SWEEP_EVERY {
            st.tat.retain(|_, tat| *tat > now);
            st.last_sweep = now;
            if !known && st.tat.len() >= self.max_tracked {
                tracing::warn!(
                    tracked = st.tat.len(),
                    "rate limiter full; refusing new subjects"
                );
                // The soonest a slot frees is when the earliest bucket drains.
                let soonest = st
                    .tat
                    .values()
                    .map(|tat| tat.saturating_duration_since(now))
                    .min()
                    .unwrap_or(self.interval);
                return Decision::Reject {
                    retry_after: soonest.max(Duration::from_secs(1)),
                };
            }
        }
        let tat = st.tat.get(key).copied().unwrap_or(now).max(now);
        let next = tat + self.interval;
        let ahead = next - now;
        if ahead > self.tolerance {
            return Decision::Reject {
                retry_after: ahead - self.tolerance,
            };
        }
        st.tat.insert(key.to_owned(), next);
        Decision::Allow
    }

    #[cfg(test)]
    pub(crate) fn tracked(&self) -> usize {
        self.state.lock().unwrap().tat.len()
    }

    /// The bucket a request is charged to.
    fn key_for(&self, req: &Request) -> String {
        if let Some(id) = req.extensions().get::<Identity>() {
            return format!("sub:{}", id.subject);
        }
        if self.trust_forwarded_for {
            let hop = req
                .headers()
                .get("x-forwarded-for")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(',').next())
                .map(str::trim)
                .filter(|v| !v.is_empty());
            if let Some(ip) = hop {
                return format!("ip:{ip}");
            }
        }
        match req.extensions().get::<ConnectInfo<SocketAddr>>() {
            Some(ConnectInfo(addr)) => format!("ip:{}", addr.ip()),
            None => "anon".to_owned(),
        }
    }
}

/// Middleware: charge the request to its subject's bucket, or 429.
pub(super) async fn limit(
    State(rl): State<Arc<RateLimiter>>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let key = rl.key_for(&req);
    match rl.check(&key) {
        Decision::Allow => Ok(next.run(req).await),
        Decision::Reject { retry_after } => {
            tracing::debug!(%key, ?retry_after, "rate limited");
            // Round up: retrying a fraction of a second early would 429 again.
            let secs = retry_after.as_secs() + u64::from(retry_after.subsec_nanos() > 0);
            Err(ApiError::rate_limited(secs))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limiter(rpm: u32, burst: u32, max_tracked: usize) -> RateLimiter {
        RateLimiter::from_config(&RateLimitConfig {
            enabled: true,
            requests_per_minute: rpm,
            burst,
            max_tracked,
            trust_forwarded_for: false,
        })
        .unwrap()
    }

    #[test]
    fn allows_a_burst_then_rejects_with_retry_after() {
        let rl = limiter(60, 3, 10);
        let t0 = Instant::now();
        for _ in 0..3 {
            assert_eq!(rl.check_at("a", t0), Decision::Allow);
        }
        assert_eq!(
            rl.check_at("a", t0),
            Decision::Reject {
                retry_after: Duration::from_secs(1)
            }
        );
    }

    #[test]
    fn refills_at_the_sustained_rate() {
        let rl = limiter(60, 2, 10);
        let t0 = Instant::now();
        assert_eq!(rl.check_at("a", t0), Decision::Allow);
        assert_eq!(rl.check_at("a", t0), Decision::Allow);
        assert!(matches!(rl.check_at("a", t0), Decision::Reject { .. }));
        // One interval later exactly one more request fits.
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(rl.check_at("a", t1), Decision::Allow);
        assert!(matches!(rl.check_at("a", t1), Decision::Reject { .. }));
        // After a long pause the whole burst is back.
        let t2 = t1 + Duration::from_secs(60);
        assert_eq!(rl.check_at("a", t2), Decision::Allow);
        assert_eq!(rl.check_at("a", t2), Decision::Allow);
    }

    #[test]
    fn subjects_are_isolated() {
        let rl = limiter(60, 1, 10);
        let t0 = Instant::now();
        assert_eq!(rl.check_at("a", t0), Decision::Allow);
        assert!(matches!(rl.check_at("a", t0), Decision::Reject { .. }));
        assert_eq!(rl.check_at("b", t0), Decision::Allow);
    }

    #[test]
    fn idle_buckets_are_evicted_and_a_full_map_fails_closed() {
        let rl = limiter(60, 1, 2);
        let t0 = Instant::now();
        assert_eq!(rl.check_at("a", t0), Decision::Allow);
        assert_eq!(rl.check_at("b", t0), Decision::Allow);
        // Full and nothing idle yet: a new subject is refused until the
        // soonest bucket drains.
        assert_eq!(
            rl.check_at("c", t0),
            Decision::Reject {
                retry_after: Duration::from_secs(1)
            }
        );
        assert_eq!(rl.tracked(), 2);
        // Once a and b drained, they are swept and c gets in.
        let later = t0 + Duration::from_secs(2);
        assert_eq!(rl.check_at("c", later), Decision::Allow);
        assert_eq!(rl.tracked(), 1);
    }

    #[test]
    fn a_full_map_advertises_the_soonest_drain() {
        let rl = limiter(60, 5, 1);
        let t0 = Instant::now();
        for _ in 0..5 {
            assert_eq!(rl.check_at("a", t0), Decision::Allow);
        }
        // a's bucket is 5 intervals deep, so that is when a slot frees.
        assert_eq!(
            rl.check_at("b", t0),
            Decision::Reject {
                retry_after: Duration::from_secs(5)
            }
        );
    }

    #[test]
    fn traffic_from_known_subjects_also_sweeps_idle_buckets() {
        let rl = limiter(60, 1, 10);
        let t0 = Instant::now();
        assert_eq!(rl.check_at("a", t0), Decision::Allow);
        assert_eq!(rl.check_at("b", t0), Decision::Allow);
        let later = t0 + SWEEP_EVERY + Duration::from_secs(1);
        // b drained long ago; a's next request sweeps it.
        assert_eq!(rl.check_at("a", later), Decision::Allow);
        assert_eq!(rl.tracked(), 1);
    }

    #[test]
    fn disabled_or_zero_rate_builds_nothing() {
        let off = RateLimitConfig {
            enabled: false,
            ..RateLimitConfig::default()
        };
        assert!(RateLimiter::from_config(&off).is_none());
        let zero = RateLimitConfig {
            requests_per_minute: 0,
            ..RateLimitConfig::default()
        };
        assert!(RateLimiter::from_config(&zero).is_none());
    }
}
