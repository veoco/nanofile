//! Measuring how busy the server is, and deciding whether a job may run.
//!
//! tokio cannot preempt a running task: a job steps aside only because it checks
//! in at its checkpoints, and only shrinks because it reads its budget. Admission
//! reads foreground load only — a job's own block I/O would otherwise make it
//! defer forever.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LoadSnapshot {
    pub inflight_requests: u64,
    /// Jobs running right now, which admission deliberately ignores.
    pub background_active: u64,
    /// Database connections in use, and how many exist.
    pub db_in_use: u64,
    pub db_max: u64,
    /// Worker threads busy, as a percentage.
    pub worker_busy_pct: u32,
    pub queue_depth: u64,
    pub alive_tasks: u64,
    /// Unix time the sample was taken, so a stale sample is visible.
    pub sampled_at: i64,
}

impl LoadSnapshot {
    /// Database pool occupancy in `0.0..=1.0`.
    pub fn db_utilization(&self) -> f32 {
        if self.db_max == 0 {
            return 0.0;
        }
        self.db_in_use as f32 / self.db_max as f32
    }
}

/// The thresholds below which the server counts as quiet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoadThresholds {
    pub max_inflight_requests: u64,
    pub max_db_utilization: f32,
    pub max_worker_busy_pct: u32,
}

impl Default for LoadThresholds {
    fn default() -> Self {
        Self {
            max_inflight_requests: 8,
            max_db_utilization: 0.5,
            max_worker_busy_pct: 70,
        }
    }
}

impl LoadThresholds {
    /// Whether every foreground signal is below its threshold; `background_active`
    /// is not consulted, since counting it would let a long pass defer itself.
    pub fn is_calm(&self, snapshot: &LoadSnapshot) -> bool {
        snapshot.inflight_requests <= self.max_inflight_requests
            && snapshot.db_utilization() <= self.max_db_utilization
            && snapshot.worker_busy_pct <= self.max_worker_busy_pct
    }
}

/// What to do with a job right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// Start it.
    Allow,
    /// Wait: the server is busy.
    Defer,
}

/// RAII counter for work that is in flight, dropped on every path including a
/// panic, so a leaked counter cannot make the gauge read busy forever.
pub struct GaugeGuard {
    counter: Arc<AtomicU64>,
}

impl GaugeGuard {
    fn new(counter: Arc<AtomicU64>) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self { counter }
    }
}

impl Drop for GaugeGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

impl std::fmt::Debug for GaugeGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GaugeGuard")
    }
}

struct Inner {
    inflight_requests: Arc<AtomicU64>,
    background_active: Arc<AtomicU64>,
    db_in_use: AtomicU64,
    db_max: AtomicU64,
    worker_busy_pct: AtomicU32,
    queue_depth: AtomicU64,
    alive_tasks: AtomicU64,
    sampled_at: AtomicI64,
}

/// The process's one set of load counters.
#[derive(Clone)]
pub struct LoadGauge {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for LoadGauge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadGauge")
            .field("snapshot", &self.snapshot())
            .finish()
    }
}

impl Default for LoadGauge {
    fn default() -> Self {
        Self::new()
    }
}

impl LoadGauge {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                inflight_requests: Arc::new(AtomicU64::new(0)),
                background_active: Arc::new(AtomicU64::new(0)),
                db_in_use: AtomicU64::new(0),
                db_max: AtomicU64::new(0),
                worker_busy_pct: AtomicU32::new(0),
                queue_depth: AtomicU64::new(0),
                alive_tasks: AtomicU64::new(0),
                sampled_at: AtomicI64::new(0),
            }),
        }
    }

    /// Count a request for as long as the guard lives.
    pub fn request_guard(&self) -> GaugeGuard {
        GaugeGuard::new(self.inner.inflight_requests.clone())
    }

    /// Count a job for as long as the guard lives.
    pub fn background_guard(&self) -> GaugeGuard {
        GaugeGuard::new(self.inner.background_active.clone())
    }

    pub fn set_db(&self, in_use: u64, max: u64) {
        self.inner.db_in_use.store(in_use, Ordering::Relaxed);
        self.inner.db_max.store(max, Ordering::Relaxed);
    }

    pub fn set_runtime(&self, worker_busy_pct: u32, queue_depth: u64, alive_tasks: u64) {
        self.inner
            .worker_busy_pct
            .store(worker_busy_pct, Ordering::Relaxed);
        self.inner.queue_depth.store(queue_depth, Ordering::Relaxed);
        self.inner.alive_tasks.store(alive_tasks, Ordering::Relaxed);
    }

    pub fn mark_sampled(&self, now: i64) {
        self.inner.sampled_at.store(now, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> LoadSnapshot {
        LoadSnapshot {
            inflight_requests: self.inner.inflight_requests.load(Ordering::Relaxed),
            background_active: self.inner.background_active.load(Ordering::Relaxed),
            db_in_use: self.inner.db_in_use.load(Ordering::Relaxed),
            db_max: self.inner.db_max.load(Ordering::Relaxed),
            worker_busy_pct: self.inner.worker_busy_pct.load(Ordering::Relaxed),
            queue_depth: self.inner.queue_depth.load(Ordering::Relaxed),
            alive_tasks: self.inner.alive_tasks.load(Ordering::Relaxed),
            sampled_at: self.inner.sampled_at.load(Ordering::Relaxed),
        }
    }

    /// Whether a sample is recent enough to act on: a stalled sampler must not
    /// read as a quiet server, which would be permanent permission to run
    /// everything.
    pub fn is_fresh(&self, max_age: Duration, now: i64) -> bool {
        let at = self.snapshot().sampled_at;
        at > 0 && now.saturating_sub(at) <= max_age.as_secs() as i64
    }
}

/// The gate a running job checks at its checkpoints; shared by every job, so
/// its idea of "busy" is the same as the administrator's panel.
#[derive(Clone)]
pub struct YieldGate {
    inner: Arc<GateInner>,
}

struct GateInner {
    gauge: LoadGauge,
    /// Settable without `&mut`, because one gate is shared by every job.
    thresholds: std::sync::RwLock<LoadThresholds>,
    enabled: AtomicBool,
    /// How often a parked job re-checks, in milliseconds. Short enough to
    /// resume promptly, long enough not to spin.
    poll_ms: AtomicU64,
    /// How old a load sample may be and still decide whether a parked job
    /// resumes. Kept in step with the sampler's interval by
    /// [`TaskSystem::configure_load`](super::TaskSystem::configure_load).
    max_sample_age_secs: AtomicU64,
}

impl std::fmt::Debug for YieldGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YieldGate")
            .field("enabled", &self.is_enabled())
            .field("snapshot", &self.inner.gauge.snapshot())
            .finish()
    }
}

impl YieldGate {
    pub fn new(gauge: LoadGauge, thresholds: LoadThresholds) -> Self {
        Self {
            inner: Arc::new(GateInner {
                gauge,
                thresholds: std::sync::RwLock::new(thresholds),
                enabled: AtomicBool::new(false),
                poll_ms: AtomicU64::new(200),
                max_sample_age_secs: AtomicU64::new(30),
            }),
        }
    }

    /// Whether load-aware scheduling is switched on.
    pub fn is_enabled(&self) -> bool {
        self.inner.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.inner.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn set_thresholds(&self, thresholds: LoadThresholds) {
        *self
            .inner
            .thresholds
            .write()
            .unwrap_or_else(|e| e.into_inner()) = thresholds;
    }

    /// The thresholds in force, for the administrator's view.
    pub fn thresholds(&self) -> LoadThresholds {
        *self
            .inner
            .thresholds
            .read()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Take a shorter poll interval, for tests.
    pub fn set_poll(&self, poll: Duration) {
        self.inner
            .poll_ms
            .store(poll.as_millis().max(1) as u64, Ordering::Relaxed);
    }

    /// Set how old a load sample may be before it stops counting as calm.
    pub fn set_max_sample_age(&self, max_age: Duration) {
        self.inner
            .max_sample_age_secs
            .store(max_age.as_secs().max(1), Ordering::Relaxed);
    }

    /// Whether the current sample is recent enough to act on. A parked job must
    /// not resume on a stale reading any more than a job may start on one.
    fn sample_is_fresh(&self) -> bool {
        let max_age = Duration::from_secs(self.inner.max_sample_age_secs.load(Ordering::Relaxed));
        self.inner
            .gauge
            .is_fresh(max_age, chrono::Utc::now().timestamp())
    }

    /// Whether the server is calm enough for a parked job to continue. A
    /// checkpoint tests this, not the budget, which can round to full speed
    /// while the server is still over a threshold of zero. A stale sample is
    /// never calm: the sampler stopping must not read as permanent permission.
    pub fn is_calm(&self) -> bool {
        self.sample_is_fresh() && self.thresholds().is_calm(&self.inner.gauge.snapshot())
    }

    /// How much of its normal work a job should attempt now: full speed when the
    /// server is calm or the feature is off, else scaled by the worst signal down
    /// to a tenth.
    pub fn budget(&self) -> f32 {
        if !self.is_enabled() || !self.sample_is_fresh() {
            return 1.0;
        }
        let thresholds = self.thresholds();
        let snapshot = self.inner.gauge.snapshot();
        if thresholds.is_calm(&snapshot) {
            return 1.0;
        }
        let ratios = [
            ratio(snapshot.inflight_requests, thresholds.max_inflight_requests),
            if thresholds.max_db_utilization > 0.0 {
                snapshot.db_utilization() / thresholds.max_db_utilization
            } else {
                0.0
            },
            if thresholds.max_worker_busy_pct > 0 {
                snapshot.worker_busy_pct as f32 / thresholds.max_worker_busy_pct as f32
            } else {
                0.0
            },
        ];
        let worst = ratios.into_iter().fold(0.0f32, f32::max);
        if worst <= 1.0 {
            1.0
        } else {
            (1.0 / worst).clamp(0.1, 1.0)
        }
    }

    /// Wait until the server is calm again or the run is cancelled; `false` means
    /// the wait ended because of cancellation, so the caller can turn it into a
    /// terminal state.
    pub async fn wait_until_calm(&self, cancel: &tokio_util::sync::CancellationToken) -> bool {
        loop {
            if !self.is_enabled() || self.is_calm() {
                return true;
            }
            let poll = Duration::from_millis(self.inner.poll_ms.load(Ordering::Relaxed).max(1));
            tokio::select! {
                _ = cancel.cancelled() => return false,
                _ = tokio::time::sleep(poll) => {}
            }
        }
    }
}

fn ratio(value: u64, threshold: u64) -> f32 {
    if value == 0 {
        return 0.0;
    }
    // A zero threshold means "any load at all is over it", so the ratio is
    // large rather than zero — otherwise the worst-case fold would read the
    // strictest signal as the most relaxed one.
    if threshold == 0 {
        return 1_000_000.0;
    }
    value as f32 / threshold as f32
}

/// Tracks how long the server has been quiet, so a job starts in a lull rather
/// than in the gap between two requests. One tracker per job: the dwell a job
/// wants is part of its own [`QuietPolicy`](super::spec::QuietPolicy).
#[derive(Debug, Clone, Copy)]
pub struct QuietTracker {
    /// When the current calm window began, or `None` before the first
    /// observation. A busy sample pushes it forward.
    calm_since: Option<i64>,
}

impl Default for QuietTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl QuietTracker {
    pub fn new() -> Self {
        Self { calm_since: None }
    }

    /// Fold one load observation into the calm window.
    ///
    /// The sampler calls this every sample, so the dwell is measured in real
    /// elapsed time rather than from the first tick that happened to ask: a job
    /// that ticks once a day enters a window that has been open for a day, not
    /// one that is only about to open.
    pub fn observe(&mut self, snapshot: &LoadSnapshot, thresholds: &LoadThresholds, now: i64) {
        if thresholds.is_calm(snapshot) {
            self.calm_since.get_or_insert(now);
        } else {
            // Busy time pushes the window forward, so a lull must be
            // uninterrupted to count.
            self.calm_since = Some(now);
        }
    }

    /// Whether the server has been calm for at least `min_idle_for_secs`; the
    /// observation is recorded either way, so a caller may poll this as often as
    /// it likes.
    pub fn admits(
        &mut self,
        snapshot: &LoadSnapshot,
        thresholds: &LoadThresholds,
        min_idle_for_secs: u64,
        now: i64,
    ) -> Admission {
        self.observe(snapshot, thresholds, now);
        if !thresholds.is_calm(snapshot) {
            return Admission::Defer;
        }
        // The window opens on the first calm observation, so a job waits its
        // full dwell on a server that was never busy at all — which is what
        // keeps a start-up burst from running every deferrable job at once.
        let since = self.calm_since.unwrap_or(now);
        if now.saturating_sub(since) >= min_idle_for_secs as i64 {
            Admission::Allow
        } else {
            Admission::Defer
        }
    }

    /// Forget the calm window, so a job that was forced or that just ran waits
    /// for a fresh one.
    pub fn reset(&mut self, now: i64) {
        self.calm_since = Some(now);
    }

    /// Whether a calm window has been opened, for tests of the sampler wiring.
    #[cfg(test)]
    pub(crate) fn is_open(&self) -> bool {
        self.calm_since.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calm() -> LoadSnapshot {
        LoadSnapshot {
            inflight_requests: 0,
            db_in_use: 0,
            db_max: 10,
            worker_busy_pct: 0,
            ..Default::default()
        }
    }

    #[test]
    fn a_guard_counts_up_and_down() {
        let gauge = LoadGauge::new();
        assert_eq!(gauge.snapshot().inflight_requests, 0);
        {
            let _a = gauge.request_guard();
            let _b = gauge.request_guard();
            assert_eq!(gauge.snapshot().inflight_requests, 2);
        }
        assert_eq!(gauge.snapshot().inflight_requests, 0);
    }

    /// A leaked counter would read as permanently busy and defer every job.
    #[test]
    fn a_dropped_guard_releases_the_counter() {
        let gauge = LoadGauge::new();
        let guard = gauge.request_guard();
        drop(guard);
        assert_eq!(gauge.snapshot().inflight_requests, 0);
    }

    #[test]
    fn blocking_work_is_counted_separately_from_requests() {
        let gauge = LoadGauge::new();
        let _job = gauge.background_guard();
        let snapshot = gauge.snapshot();
        assert_eq!(snapshot.background_active, 1);
        assert_eq!(snapshot.inflight_requests, 0);
    }

    /// The self-blocking trap: a job must not be able to defer itself.
    #[test]
    fn background_load_is_not_part_of_the_calm_check() {
        let thresholds = LoadThresholds::default();
        let mut snapshot = calm();
        snapshot.background_active = 10_000;
        assert!(
            thresholds.is_calm(&snapshot),
            "a job running is not a reason for another job to wait"
        );
    }

    #[test]
    fn each_foreground_signal_can_make_the_server_busy() {
        let thresholds = LoadThresholds {
            max_inflight_requests: 4,
            max_db_utilization: 0.5,
            max_worker_busy_pct: 70,
        };

        let mut busy = calm();
        busy.inflight_requests = 5;
        assert!(!thresholds.is_calm(&busy));

        let mut busy = calm();
        busy.db_in_use = 6;
        busy.db_max = 10;
        assert!(!thresholds.is_calm(&busy));

        let mut busy = calm();
        busy.worker_busy_pct = 71;
        assert!(!thresholds.is_calm(&busy));

        assert!(thresholds.is_calm(&calm()), "an idle server is calm");
    }

    #[test]
    fn db_utilization_handles_a_missing_pool() {
        let mut s = calm();
        s.db_max = 0;
        assert_eq!(s.db_utilization(), 0.0);
    }

    #[test]
    fn a_job_waits_for_the_dwell_even_on_a_quiet_server() {
        let thresholds = LoadThresholds::default();
        let mut tracker = QuietTracker::new();
        assert_eq!(
            tracker.admits(&calm(), &thresholds, 30, 1_000),
            Admission::Defer
        );
        assert_eq!(
            tracker.admits(&calm(), &thresholds, 30, 1_020),
            Admission::Defer
        );
        assert_eq!(
            tracker.admits(&calm(), &thresholds, 30, 1_030),
            Admission::Allow
        );
    }

    #[test]
    fn a_busy_moment_restarts_the_dwell() {
        let thresholds = LoadThresholds::default();
        let mut tracker = QuietTracker::new();
        assert_eq!(
            tracker.admits(&calm(), &thresholds, 30, 1_000),
            Admission::Defer
        );
        assert_eq!(
            tracker.admits(&calm(), &thresholds, 30, 1_100),
            Admission::Allow
        );

        let mut busy = calm();
        busy.inflight_requests = 99;
        assert_eq!(
            tracker.admits(&busy, &thresholds, 30, 1_200),
            Admission::Defer
        );
        // The dwell now dates from the busy moment, not from start-up.
        assert_eq!(
            tracker.admits(&calm(), &thresholds, 30, 1_220),
            Admission::Defer
        );
        assert_eq!(
            tracker.admits(&calm(), &thresholds, 30, 1_230),
            Admission::Allow
        );
    }

    #[test]
    fn a_zero_dwell_admits_immediately_once_calm() {
        let thresholds = LoadThresholds::default();
        let mut tracker = QuietTracker::new();
        assert_eq!(
            tracker.admits(&calm(), &thresholds, 0, 1_000),
            Admission::Allow
        );
    }

    #[test]
    fn reset_pushes_the_window_back() {
        let thresholds = LoadThresholds::default();
        let mut tracker = QuietTracker::new();
        tracker.admits(&calm(), &thresholds, 0, 0);
        tracker.reset(1_000);
        assert_eq!(
            tracker.admits(&calm(), &thresholds, 30, 1_010),
            Admission::Defer
        );
        assert_eq!(
            tracker.admits(&calm(), &thresholds, 30, 1_030),
            Admission::Allow
        );
    }

    /// Observations between ticks advance the calm window: a job that ticks
    /// once a day must not have to wait a second interval for its dwell.
    #[test]
    fn sampling_advances_the_calm_window_between_ticks() {
        let thresholds = LoadThresholds::default();
        let mut tracker = QuietTracker::new();
        for now in [1_000, 1_005, 1_010, 1_015, 1_020, 1_025, 1_030] {
            tracker.observe(&calm(), &thresholds, now);
        }
        assert_eq!(
            tracker.admits(&calm(), &thresholds, 30, 1_030),
            Admission::Allow,
            "the window opened at the first sample, not at the first tick"
        );

        let mut busy = calm();
        busy.inflight_requests = 100;
        tracker.observe(&busy, &thresholds, 1_035);
        assert_eq!(
            tracker.admits(&calm(), &thresholds, 30, 1_040),
            Admission::Defer,
            "a busy sample restarts the dwell"
        );
    }

    /// A stalled sampler must not read as a quiet server.
    #[test]
    fn a_stale_sample_is_not_fresh() {
        let gauge = LoadGauge::new();
        assert!(
            !gauge.is_fresh(Duration::from_secs(15), 1_000),
            "never sampled"
        );
        gauge.mark_sampled(1_000);
        assert!(gauge.is_fresh(Duration::from_secs(15), 1_010));
        assert!(!gauge.is_fresh(Duration::from_secs(15), 1_100));
    }

    fn gate_with(gauge: LoadGauge, thresholds: LoadThresholds, enabled: bool) -> YieldGate {
        gauge.mark_sampled(chrono::Utc::now().timestamp());
        let gate = YieldGate::new(gauge, thresholds);
        gate.set_enabled(enabled);
        gate.set_poll(Duration::from_millis(1));
        gate
    }

    fn gate(gauge: LoadGauge) -> YieldGate {
        gate_with(gauge, LoadThresholds::default(), false)
    }

    #[test]
    fn a_disabled_gate_never_yields_and_offers_full_budget() {
        let gauge = LoadGauge::new();
        let _busy: Vec<_> = (0..100).map(|_| gauge.request_guard()).collect();
        let gate = gate(gauge.clone());
        assert!(!gate.is_enabled());
        assert_eq!(gate.budget(), 1.0, "a switched-off gate is never busy");
    }

    #[test]
    fn budget_scales_with_how_far_over_the_server_is() {
        let gauge = LoadGauge::new();
        let gate = gate_with(
            gauge.clone(),
            LoadThresholds {
                max_inflight_requests: 4,
                max_db_utilization: 0.5,
                max_worker_busy_pct: 70,
            },
            true,
        );

        assert_eq!(gate.budget(), 1.0, "an idle server allows full speed");

        // Exactly at the threshold is still calm.
        let _at = (0..4).map(|_| gauge.request_guard()).collect::<Vec<_>>();
        assert_eq!(gate.budget(), 1.0);

        // Twice the threshold halves the budget.
        let _over = (0..4).map(|_| gauge.request_guard()).collect::<Vec<_>>();
        assert!((gate.budget() - 0.5).abs() < 0.01, "got {}", gate.budget());

        // A very busy server still makes some progress.
        let _flood: Vec<_> = (0..96).map(|_| gauge.request_guard()).collect();
        assert!(gate.budget() >= 0.1);
        assert!(gate.budget() < 0.2);
    }

    #[tokio::test]
    async fn a_parked_job_resumes_when_the_server_goes_quiet() {
        let gauge = LoadGauge::new();
        let gate = gate_with(gauge.clone(), LoadThresholds::default(), true);
        let busy = (0..20).map(|_| gauge.request_guard()).collect::<Vec<_>>();
        let cancel = tokio_util::sync::CancellationToken::new();

        // While busy, the wait does not return.
        assert!(
            tokio::time::timeout(Duration::from_millis(20), gate.wait_until_calm(&cancel))
                .await
                .is_err(),
            "a busy server must keep the job parked"
        );

        drop(busy);
        assert!(
            tokio::time::timeout(Duration::from_secs(1), gate.wait_until_calm(&cancel))
                .await
                .expect("the job must resume once the server is quiet"),
            "resuming is not a cancellation"
        );
    }

    /// A stopped sampler must not read as a quiet server: the parked job keeps
    /// waiting until a fresh sample says the load is gone.
    #[tokio::test]
    async fn a_parked_job_does_not_resume_on_a_stale_sample() {
        let gauge = LoadGauge::new();
        gauge.mark_sampled(chrono::Utc::now().timestamp() - 3_600);
        let gate = YieldGate::new(gauge.clone(), LoadThresholds::default());
        gate.set_enabled(true);
        gate.set_poll(Duration::from_millis(1));
        let cancel = tokio_util::sync::CancellationToken::new();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), gate.wait_until_calm(&cancel))
                .await
                .is_err(),
            "a stale sample must not count as calm"
        );

        gauge.mark_sampled(chrono::Utc::now().timestamp());
        assert!(
            tokio::time::timeout(Duration::from_secs(1), gate.wait_until_calm(&cancel))
                .await
                .expect("a fresh calm sample resumes the job"),
        );
    }

    #[tokio::test]
    async fn a_parked_job_returns_immediately_when_cancelled() {
        let gauge = LoadGauge::new();
        let gate = gate_with(gauge.clone(), LoadThresholds::default(), true);
        let _busy = (0..20).map(|_| gauge.request_guard()).collect::<Vec<_>>();
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        assert!(
            !gate.wait_until_calm(&cancel).await,
            "the wait reports cancellation rather than calm"
        );
    }

    /// The self-blocking trap, at the level that matters: a job's own activity
    /// must not keep it parked.
    #[tokio::test]
    async fn a_jobs_own_activity_does_not_park_it() {
        let gauge = LoadGauge::new();
        let gate = gate_with(gauge.clone(), LoadThresholds::default(), true);
        let _background = (0..50)
            .map(|_| gauge.background_guard())
            .collect::<Vec<_>>();
        let cancel = tokio_util::sync::CancellationToken::new();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), gate.wait_until_calm(&cancel))
                .await
                .expect("its own load must not park a job"),
        );
        assert_eq!(gate.budget(), 1.0);
    }

    #[test]
    fn the_snapshot_reports_what_was_set() {
        let gauge = LoadGauge::new();
        gauge.set_db(3, 12);
        gauge.set_runtime(40, 5, 9);
        gauge.mark_sampled(77);
        let s = gauge.snapshot();
        assert_eq!(s.db_in_use, 3);
        assert_eq!(s.db_max, 12);
        assert_eq!(s.worker_busy_pct, 40);
        assert_eq!(s.queue_depth, 5);
        assert_eq!(s.alive_tasks, 9);
        assert_eq!(s.sampled_at, 77);
    }
}
