//! Resilience primitives: three-state [`LookupOutcome`], per-provider token-bucket
//! rate limiting, `Retry-After` + circuit-breaker backoff, and singleflight
//! in-flight deduplication.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::broadcast;

/// Three-state lookup result separating confirmed absence from transient faults.
///
/// Only `Hit` and `NotFound` may be cached; `TransientError` must never poison
/// negative caches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookupOutcome<T> {
    /// A valid result was found and passed all scoring/image gates.
    Hit(T),
    /// Upstream responded cleanly (e.g. HTTP 200), but no qualifying match exists.
    NotFound,
    /// Network timeout, DNS/TLS fault, or HTTP 403/429/5xx error.
    TransientError,
}

impl<T> LookupOutcome<T> {
    /// Maps the inner hit value while preserving `NotFound` and `TransientError`.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> LookupOutcome<U> {
        match self {
            Self::Hit(v) => LookupOutcome::Hit(f(v)),
            Self::NotFound => LookupOutcome::NotFound,
            Self::TransientError => LookupOutcome::TransientError,
        }
    }

    /// Returns `true` if this outcome is `Hit(_)`.
    #[must_use]
    pub const fn is_hit(&self) -> bool {
        matches!(self, Self::Hit(_))
    }

    /// Returns `true` if this outcome is `TransientError`.
    #[must_use]
    pub const fn is_transient(&self) -> bool {
        matches!(self, Self::TransientError)
    }
}

/// Per-provider token-bucket rate limiter and circuit breaker.
#[derive(Debug)]
pub struct ProviderGuard {
    state: Mutex<GuardState>,
    min_interval: Duration,
    burst_capacity: f64,
    circuit_cooldown: Duration,
    failure_threshold: u32,
}

#[derive(Debug)]
struct GuardState {
    tokens: f64,
    last_refill: Instant,
    consecutive_failures: u32,
    open_until: Option<Instant>,
}

impl ProviderGuard {
    /// Creates a guard allowing `rate_per_sec` sustained requests with
    /// `burst_capacity` tokens, tripping a circuit breaker for `circuit_cooldown`
    /// after `failure_threshold` consecutive transient failures.
    #[must_use]
    pub fn new(
        rate_per_sec: f64,
        burst_capacity: f64,
        circuit_cooldown: Duration,
        failure_threshold: u32,
    ) -> Self {
        let min_interval = if rate_per_sec > 0.0 {
            Duration::from_secs_f64(1.0 / rate_per_sec)
        } else {
            Duration::from_secs(1)
        };
        Self {
            state: Mutex::new(GuardState {
                tokens: burst_capacity.max(1.0),
                last_refill: Instant::now(),
                consecutive_failures: 0,
                open_until: None,
            }),
            min_interval,
            burst_capacity: burst_capacity.max(1.0),
            circuit_cooldown,
            failure_threshold: failure_threshold.max(1),
        }
    }

    /// Checks circuit-breaker state and consumes one rate-limit token, sleeping
    /// briefly if a token will become available soon, or returning `false` if the
    /// circuit is open.
    pub fn acquire_blocking(&self) -> bool {
        let wait = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = Instant::now();
            if let Some(until) = guard.open_until {
                if now < until {
                    return false;
                }
                guard.open_until = None;
                guard.consecutive_failures = 0;
            }
            let elapsed = now.duration_since(guard.last_refill).as_secs_f64();
            let refill_rate = 1.0 / self.min_interval.as_secs_f64();
            guard.tokens = (guard.tokens + elapsed * refill_rate).min(self.burst_capacity);
            guard.last_refill = now;

            if guard.tokens >= 1.0 {
                guard.tokens -= 1.0;
                Duration::ZERO
            } else {
                // Debit the token under the lock so concurrent callers serialize
                // onto distinct future slots instead of waking together.
                guard.tokens -= 1.0;
                let deficit = -guard.tokens;
                Duration::from_secs_f64(deficit * self.min_interval.as_secs_f64())
            }
        };

        if !wait.is_zero() {
            // Avoid blocking a worker for more than 2 seconds on a single token;
            // if a strict 1 req/s limiter has a small wait, sleep it cleanly.
            std::thread::sleep(wait.min(Duration::from_secs(2)));
        }
        true
    }

    /// Records a clean response (HTTP 200), resetting consecutive failures.
    pub fn record_success(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.consecutive_failures = 0;
        guard.open_until = None;
    }

    /// Records a transient failure (timeout, 403/429/5xx) with an optional
    /// `Retry-After` duration. Trips the circuit breaker when threshold is reached
    /// or immediately when `retry_after` is provided.
    pub fn record_transient_failure(&self, retry_after: Option<Duration>) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.consecutive_failures = guard.consecutive_failures.saturating_add(1);
        if let Some(ra) = retry_after {
            let until = Instant::now() + ra.max(self.circuit_cooldown);
            guard.open_until = Some(until);
        } else if guard.consecutive_failures >= self.failure_threshold {
            guard.open_until = Some(Instant::now() + self.circuit_cooldown);
        }
    }

    /// Returns `true` when the circuit breaker is currently open.
    #[must_use]
    pub fn is_circuit_open(&self) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.open_until.is_some_and(|until| Instant::now() < until)
    }
}

/// Parses an integer `Retry-After` header value in seconds (clamped to `1..=300` s).
#[must_use]
pub fn parse_retry_after(header_value: Option<&str>) -> Option<Duration> {
    let raw = header_value?.trim();
    let secs: u64 = raw.parse().ok()?;
    Some(Duration::from_secs(secs.clamp(1, 300)))
}

/// Async singleflight deduplicator: ensures at most one in-flight lookup runs
/// per key `K`, broadcasting its result `V` to any concurrent waiters.
#[derive(Debug)]
pub struct InflightDeduper<K, V> {
    inflight: Mutex<HashMap<K, broadcast::Sender<V>>>,
}

impl<K: Eq + Hash, V> Default for InflightDeduper<K, V> {
    fn default() -> Self {
        Self {
            inflight: Mutex::new(HashMap::new()),
        }
    }
}

impl<K: Eq + Hash + Clone, V: Clone + Send + 'static> InflightDeduper<K, V> {
    /// Creates an empty singleflight deduplicator.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs `work` for `key` if no lookup is currently active, or awaits the
    /// active lookup's result. Cancel-safe: if a leader task is aborted, the
    /// key is removed on drop so waiters never deadlock.
    pub async fn run<F, Fut>(&self, key: K, work: F) -> V
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = V>,
    {
        let mut work_opt = Some(work);
        loop {
            let existing_rx = {
                let mut map = self
                    .inflight
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(tx) = map.get(&key) {
                    Some(tx.subscribe())
                } else {
                    let (tx, _) = broadcast::channel(1);
                    map.insert(key.clone(), tx);
                    None
                }
            };

            if let Some(mut rx) = existing_rx {
                if let Ok(val) = rx.recv().await {
                    return val;
                }
                // Leader was cancelled before publishing; loop to become leader
                // or subscribe to the next leader.
                continue;
            }

            let guard = InflightGuard {
                inflight: &self.inflight,
                key: Some(key.clone()),
            };
            let Some(work_fn) = work_opt.take() else {
                unreachable!("leader only runs once")
            };
            let result = work_fn().await;
            if let Some(tx) = guard.complete() {
                let _ = tx.send(result.clone());
            }
            return result;
        }
    }
}

struct InflightGuard<'a, K: Eq + Hash, V> {
    inflight: &'a Mutex<HashMap<K, broadcast::Sender<V>>>,
    key: Option<K>,
}

impl<K: Eq + Hash, V> InflightGuard<'_, K, V> {
    fn complete(mut self) -> Option<broadcast::Sender<V>> {
        let key = self.key.take()?;
        self.inflight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&key)
    }
}

impl<K: Eq + Hash, V> Drop for InflightGuard<'_, K, V> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            self.inflight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&key);
        }
    }
}

/// Shared collection of provider rate-limit / circuit-breaker guards.
#[derive(Debug, Clone)]
pub struct ProviderGuards {
    /// Deezer API (`<= 5 req/s`, burst 5, 60s circuit).
    pub deezer: Arc<ProviderGuard>,
    /// iTunes Search API (`<= 15 req/min` = `0.25 req/s`, burst 3, 90s circuit).
    pub itunes: Arc<ProviderGuard>,
    /// `MusicBrainz` WS/2 (`<= 1 req/s`, burst 1, 90s circuit).
    pub musicbrainz: Arc<ProviderGuard>,
    /// Radio-Browser API (`<= 3 req/s`, burst 4, 60s circuit).
    pub radio_browser: Arc<ProviderGuard>,
}

impl Default for ProviderGuards {
    fn default() -> Self {
        Self {
            deezer: Arc::new(ProviderGuard::new(5.0, 5.0, Duration::from_secs(60), 3)),
            itunes: Arc::new(ProviderGuard::new(0.25, 3.0, Duration::from_secs(90), 2)),
            musicbrainz: Arc::new(ProviderGuard::new(1.0, 1.0, Duration::from_secs(90), 2)),
            radio_browser: Arc::new(ProviderGuard::new(3.0, 4.0, Duration::from_secs(60), 3)),
        }
    }
}
