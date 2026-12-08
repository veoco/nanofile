//! A generic sliding-window rate limiter for non-login endpoints (password reset,
//! registration, TOTP verification, …).
//!
//! Tracks attempts per key within a window and returns a human-readable message when
//! limited. `max_attempts == 0` disables it, matching every config field's
//! "(0 = unlimited)"; callers must not turn 0 into 1.
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// Cap on tracked keys. Keys come from client-controlled values on unauthenticated
/// endpoints, so a flood (IPv6 /64, share tokens) could grow the map; window expiry
/// only drops a key when it is looked up again. Once full, the least recently active
/// keys are evicted — failing open rather than growing memory until the process dies.
const MAX_KEYS: usize = 50_000;

pub struct GenericRateLimiter {
    attempts: Mutex<HashMap<String, Vec<i64>>>,
    /// Atomic so the budget can change on a running server; counted attempts are kept, so
    /// raising the limit does not clear lockouts.
    max_attempts: AtomicU32,
    window_secs: AtomicI64,
}

impl GenericRateLimiter {
    pub fn new(max_attempts: u32, window_secs: u64) -> Self {
        Self {
            attempts: Mutex::new(HashMap::new()),
            max_attempts: AtomicU32::new(max_attempts),
            window_secs: AtomicI64::new(window_secs as i64),
        }
    }

    /// Replace the budget and the window without touching what is counted.
    pub fn set_limits(&self, max_attempts: u32, window_secs: u64) {
        self.max_attempts.store(max_attempts, Ordering::Relaxed);
        self.window_secs
            .store(window_secs as i64, Ordering::Relaxed);
    }

    /// Whether this limiter is disabled (`0 = unlimited`).
    fn disabled(&self) -> bool {
        self.max_attempts.load(Ordering::Relaxed) == 0
    }

    fn limit(&self) -> u32 {
        self.max_attempts.load(Ordering::Relaxed)
    }

    fn window(&self) -> i64 {
        self.window_secs.load(Ordering::Relaxed)
    }

    fn now() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64
    }

    /// Acquire the internal mutex, recovering from a poisoned state.
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Vec<i64>>> {
        self.attempts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Evict the least recently active keys once [`MAX_KEYS`] is exceeded, keeping the
    /// common path to a couple of hash operations.
    fn shrink(map: &mut HashMap<String, Vec<i64>>) {
        super::evict_oldest(map, MAX_KEYS);
    }

    pub fn record_attempt(&self, key: &str) {
        if self.disabled() {
            return;
        }
        let now = Self::now();
        let mut map = self.lock();
        super::SlidingWindow::record(&mut map, key, now, self.window());
        Self::shrink(&mut map);
    }

    pub fn is_limited(&self, key: &str) -> bool {
        if self.disabled() {
            return false;
        }
        let now = Self::now();
        let mut map = self.lock();
        let count = super::SlidingWindow::count(&mut map, key, now, self.window());
        count as u32 >= self.limit()
    }

    /// Check the budget and record this attempt in one lock acquisition.
    ///
    /// Returns `true` when the attempt is allowed (and has been recorded) and
    /// `false` when the key was already over budget (nothing is recorded, so a
    /// blocked flood does not keep extending its own window). Disabled limiters
    /// allow everything and record nothing.
    pub fn check_and_record(&self, key: &str) -> bool {
        if self.disabled() {
            return true;
        }
        let now = Self::now();
        let mut map = self.lock();
        if super::SlidingWindow::count(&mut map, key, now, self.window()) as u32 >= self.limit() {
            return false;
        }
        super::SlidingWindow::record(&mut map, key, now, self.window());
        Self::shrink(&mut map);
        true
    }

    /// Give back the most recent attempt recorded under `key`.
    ///
    /// For a caller that reserves its slot before fallible work: a refused
    /// submission must not spend the caller's budget. The newest entry is the
    /// one this request recorded; if two concurrent releases interleave they may
    /// refund each other's slot, which keeps the count bounded while never
    /// charging work that was not queued.
    pub fn release_one(&self, key: &str) {
        if self.disabled() {
            return;
        }
        let mut map = self.lock();
        let Some(entries) = map.get_mut(key) else {
            return;
        };
        entries.pop();
        if entries.is_empty() {
            map.remove(key);
        }
    }

    pub fn clear(&self, key: &str) {
        let mut map = self.lock();
        map.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::{GenericRateLimiter, MAX_KEYS};

    /// A slot reserved before fallible work can be given back, so a rejected
    /// submission does not consume the caller's budget.
    #[test]
    fn a_released_slot_can_be_used_again() {
        let limiter = GenericRateLimiter::new(1, 3600);
        assert!(limiter.check_and_record("k"));
        assert!(!limiter.check_and_record("k"), "the budget is one");
        limiter.release_one("k");
        assert!(
            limiter.check_and_record("k"),
            "the released slot is available again"
        );
    }

    /// Raising the budget takes effect immediately without forgetting who has been trying:
    /// a save that cleared counters would clear every lockout.
    #[test]
    fn set_limits_keeps_what_is_already_counted() {
        let limiter = GenericRateLimiter::new(2, 3600);
        limiter.record_attempt("k");
        limiter.record_attempt("k");
        assert!(
            limiter.is_limited("k"),
            "the second attempt hits the budget"
        );

        limiter.set_limits(3, 3600);
        assert!(
            !limiter.is_limited("k"),
            "the raised budget applies at once, over the two attempts already counted"
        );
        limiter.record_attempt("k");
        assert!(limiter.is_limited("k"), "the third attempt now hits it");

        limiter.set_limits(0, 3600);
        assert!(!limiter.is_limited("k"), "0 still means unlimited");
    }

    #[test]
    fn zero_attempts_means_unlimited() {
        let limiter = GenericRateLimiter::new(0, 3600);
        for _ in 0..100 {
            limiter.record_attempt("k");
        }
        assert!(
            !limiter.is_limited("k"),
            "0 must mean unlimited, not 'the first request is rejected'"
        );
        // Disabled limiters record nothing, so the map cannot grow.
        assert!(limiter.attempts.lock().unwrap().is_empty());
    }

    #[test]
    fn positive_limit_still_applies() {
        let limiter = GenericRateLimiter::new(2, 3600);
        limiter.record_attempt("k");
        assert!(!limiter.is_limited("k"));
        limiter.record_attempt("k");
        assert!(limiter.is_limited("k"));
        limiter.clear("k");
        assert!(!limiter.is_limited("k"));
    }

    /// `check_and_record` must be atomic: two concurrent requests cannot both see
    /// a free slot. A read-then-write pair (`is_limited` then `record_attempt`)
    /// admits that race.
    #[test]
    fn check_and_record_admits_exactly_the_budget_under_contention() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let limiter = Arc::new(GenericRateLimiter::new(5, 60));
        let admitted = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..32 {
            let limiter = Arc::clone(&limiter);
            let admitted = Arc::clone(&admitted);
            handles.push(std::thread::spawn(move || {
                if limiter.check_and_record("k") {
                    admitted.fetch_add(1, Ordering::SeqCst);
                }
            }));
        }
        for handle in handles {
            handle.join().expect("thread");
        }
        assert_eq!(admitted.load(Ordering::SeqCst), 5);
        assert!(limiter.is_limited("k"));
    }

    #[test]
    fn a_blocked_attempt_is_not_recorded() {
        let limiter = GenericRateLimiter::new(2, 3600);
        assert!(limiter.check_and_record("k"));
        assert!(limiter.check_and_record("k"));
        assert!(!limiter.check_and_record("k"), "over budget");
        let map = limiter.attempts.lock().unwrap();
        assert_eq!(
            map.get("k").map(Vec::len),
            Some(2),
            "a refused attempt must not extend the window"
        );
    }

    #[test]
    fn disabled_check_and_record_allows_without_recording() {
        let limiter = GenericRateLimiter::new(0, 3600);
        for _ in 0..100 {
            assert!(limiter.check_and_record("k"));
        }
        assert!(limiter.attempts.lock().unwrap().is_empty());
    }

    /// A flood of distinct keys must not grow the map: the oldest are evicted.
    #[test]
    fn shrink_bounds_the_map_and_drops_the_oldest_keys() {
        let limiter = GenericRateLimiter::new(5, 3600);
        {
            let mut map = limiter.attempts.lock().unwrap();
            for i in 0..(MAX_KEYS + 5) {
                map.insert(format!("k{i}"), vec![i as i64]);
            }
        }
        // The trigger's timestamp is newest, so injected keys are evicted first.
        limiter.record_attempt("trigger");

        let guard = limiter.attempts.lock().unwrap();
        assert!(
            guard.len() <= MAX_KEYS,
            "map must stay capped, len={}",
            guard.len()
        );
        for i in 0..5 {
            assert!(
                !guard.contains_key(&format!("k{i}")),
                "k{i} is the oldest and must be evicted"
            );
        }
        assert!(guard.contains_key("trigger"));
    }
}
