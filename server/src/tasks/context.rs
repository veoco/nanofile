//! What a running job is handed: identity, progress, cancellation, checkpoints.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::admission::YieldGate;
use super::run::{JobFailure, JobState, RunId};
use super::spec::{ChunkPolicy, JobKey, SpikePolicy};
use super::store::RunStore;

/// The share of its normal work a job should attempt right now, in percent: a
/// job written with a variable batch size or concurrency width shrinks by it,
/// the only way to reduce load from a running task — tokio cannot preempt one.
#[derive(Clone)]
pub struct BudgetSignal {
    percent: Arc<AtomicU32>,
}

impl BudgetSignal {
    /// Full speed, which is the only setting before load awareness is on.
    pub fn full() -> Self {
        Self {
            percent: Arc::new(AtomicU32::new(100)),
        }
    }

    pub fn get(&self) -> f32 {
        self.percent.load(Ordering::Relaxed) as f32 / 100.0
    }

    pub fn set_percent(&self, percent: u32) {
        self.percent.store(percent.min(100), Ordering::Relaxed);
    }
}

impl Default for BudgetSignal {
    fn default() -> Self {
        Self::full()
    }
}

/// Liveness counter shared between a context and the executor's watchdog, bumped
/// by every checkpoint and report, so the watchdog measures progress rather than
/// a reported number; a job working on one large item must call `checkpoint` in.
#[derive(Clone, Default)]
pub(crate) struct LivenessTick(Arc<AtomicU64>);

impl LivenessTick {
    pub(crate) fn bump(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn get(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// Per-run progress writes, coalesced: one write per `min_interval`, the rest
/// bumping liveness only, all synchronously. The executor writes the terminal
/// transition, so a coalesced final report cannot lose the outcome.
#[derive(Clone)]
pub(crate) struct ProgressSink {
    store: RunStore,
    id: RunId,
    base: std::time::Instant,
    min_interval_ms: u64,
    /// Millis since `base` at the last write, the throttle slot; [`NEVER`] until
    /// the first write, so the first report always lands.
    last_ms: Arc<AtomicU64>,
    tick: LivenessTick,
}

impl ProgressSink {
    pub(crate) fn new(
        store: RunStore,
        id: RunId,
        min_interval: Duration,
        tick: LivenessTick,
    ) -> Self {
        let base = std::time::Instant::now();
        Self {
            store,
            id,
            base,
            min_interval_ms: min_interval.as_millis() as u64,
            last_ms: Arc::new(AtomicU64::new(NEVER)),
            tick,
        }
    }

    pub(crate) fn report(&self, done: u64, total: Option<u64>, message: Option<String>) {
        // Liveness counts even a coalesced report: the job is running.
        self.tick.bump();
        if !self.claim_slot() {
            return;
        }
        self.store.update(&self.id, |run| {
            run.progress.done = done;
            if total.is_some() {
                run.progress.total = total;
            }
            if let Some(message) = message {
                run.progress.message = message;
            }
        });
    }

    /// Take the current throttle slot, if it is free.
    fn claim_slot(&self) -> bool {
        let now = self.base.elapsed().as_millis() as u64;
        let mut last = self.last_ms.load(Ordering::Relaxed);
        loop {
            let due = last == NEVER || now.saturating_sub(last) >= self.min_interval_ms;
            if !due {
                return false;
            }
            // Whoever wins the swap owns this window; the rest coalesce.
            match self.last_ms.compare_exchange_weak(
                last,
                now,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => last = actual,
            }
        }
    }
}

/// Sentinel for "this sink has not written yet".
const NEVER: u64 = u64::MAX;

/// The clock behind a job's declared chunk budget, shared by every clone of the
/// context: a checkpoint that lands more than [`ChunkPolicy::max_chunk_ms`] after
/// the previous one gives the runtime back, which stops a synchronous-CPU chunk
/// from owning its worker.
struct ChunkBudget {
    max_chunk_ms: u64,
    /// When the context was built, so a chunk can be measured in millis.
    base: std::time::Instant,
    /// Millis since `base` at the last yield.
    last_ms: AtomicU64,
}

/// The handle a job body uses to talk to the task system.
#[derive(Clone)]
pub struct JobContext {
    id: RunId,
    key: JobKey,
    owner: Option<i32>,
    cancel: CancellationToken,
    progress: ProgressSink,
    budget: BudgetSignal,
    chunk: Option<ChunkPolicy>,
    /// The declared chunk budget and its clock; `None` for a job declaring no unit.
    chunk_budget: Option<Arc<ChunkBudget>>,
    /// The load gate, for a job that declared it can be interrupted. `None`
    /// means the job never consults load at its checkpoints.
    gate: Option<YieldGate>,
    /// What the job asked for when load rises: park, shrink, or keep going.
    spike: SpikePolicy,
}

impl JobContext {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: RunId,
        key: JobKey,
        owner: Option<i32>,
        cancel: CancellationToken,
        progress: ProgressSink,
        budget: BudgetSignal,
        chunk: Option<ChunkPolicy>,
        gate: Option<YieldGate>,
        spike: SpikePolicy,
    ) -> Self {
        // A job that declared no unit, or one of zero, is not bounded: `0` reads
        // as "unlimited" here as for the other caps in the catalog.
        let chunk_budget = chunk
            .filter(|policy| policy.max_chunk_ms > 0)
            .map(|policy| {
                Arc::new(ChunkBudget {
                    max_chunk_ms: policy.max_chunk_ms,
                    base: std::time::Instant::now(),
                    last_ms: AtomicU64::new(0),
                })
            });
        Self {
            id,
            key,
            owner,
            cancel,
            progress,
            budget,
            chunk,
            chunk_budget,
            gate,
            spike,
        }
    }

    pub fn id(&self) -> &RunId {
        &self.id
    }

    pub fn key(&self) -> JobKey {
        self.key
    }

    /// The submitting user, for a job that scopes its work to one.
    pub fn owner(&self) -> Option<i32> {
        self.owner
    }

    /// How much of its normal work the job should attempt now: full speed
    /// unless load awareness is on and the server is busy. A job that asked to
    /// keep going at full speed, or one that ignores the budget, is unaffected.
    pub fn budget(&self) -> f32 {
        if self.spike == SpikePolicy::Continue {
            return 1.0;
        }
        match &self.gate {
            Some(gate) => gate.budget(),
            None => self.budget.get(),
        }
    }

    /// How long one indivisible unit of this job may run, if it declares one.
    pub fn chunk(&self) -> Option<ChunkPolicy> {
        self.chunk
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub fn cancellation(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// Report progress: synchronous and cheap, with writes coalesced per window.
    pub fn report(&self, done: u64, total: Option<u64>) {
        self.progress.report(done, total, None);
    }

    /// Record that the run's irreversible result is in place.
    ///
    /// A timeout, a cancellation or a generation boundary after this point can
    /// only interrupt bookkeeping, so the executor reports success rather than a
    /// failure that would contradict what is already stored.
    pub fn mark_committed(&self) {
        self.progress
            .store
            .update(&self.id, |run| run.committed = true);
    }

    /// Record a small fact the client-compatibility projection needs after the
    /// run's params have been released.
    pub fn set_detail(&self, key: &str, value: serde_json::Value) {
        self.progress
            .store
            .update(&self.id, |run| run.set_detail(key, value));
    }

    /// The one interruption point a job must call: returns
    /// [`JobFailure::Cancelled`] once the run has been asked to stop, and is
    /// where load-aware yielding and [`ChunkPolicy::max_chunk_ms`] apply.
    ///
    /// While parked the run is recorded as [`JobState::Yielded`], deliberately
    /// distinct from `Running` so a recovery pass does not mistake it for dead.
    pub async fn checkpoint(&self) -> Result<(), JobFailure> {
        self.progress.tick.bump();
        if self.cancel.is_cancelled() {
            return Err(JobFailure::Cancelled);
        }

        // Before the gate, so the hand-back happens on a calm server too.
        self.yield_after_chunk().await;

        // The declared reaction to load, not simply the presence of a gate:
        // a job that asked only to be throttled keeps running while the body
        // scales its own batch through [`JobContext::budget`].
        if self.spike != SpikePolicy::Yield {
            return Ok(());
        }
        let Some(gate) = &self.gate else {
            return Ok(());
        };
        if !gate.is_enabled() || gate.is_calm() {
            return Ok(());
        }

        let id = self.id.clone();
        self.progress.store.update(&id, |run| {
            if run.state == JobState::Running {
                run.state = JobState::Yielded;
            }
        });
        let calm = gate.wait_until_calm(&self.cancel).await;
        self.progress.store.update(&id, |run| {
            if run.state == JobState::Yielded {
                run.state = JobState::Running;
            }
        });
        if !calm || self.cancel.is_cancelled() {
            return Err(JobFailure::Cancelled);
        }
        Ok(())
    }

    /// Give the runtime back once the declared chunk has run its course: a yield,
    /// not a park, letting the other tasks on its worker be polled, and the
    /// budget decides when.
    async fn yield_after_chunk(&self) {
        let Some(budget) = &self.chunk_budget else {
            return;
        };
        let now = budget.base.elapsed().as_millis() as u64;
        let mut last = budget.last_ms.load(Ordering::Relaxed);
        loop {
            if now.saturating_sub(last) < budget.max_chunk_ms {
                return;
            }
            // Whoever wins the window owns the yield: concurrent chunks need the
            // runtime back once, not once per task that checks in.
            match budget.last_ms.compare_exchange_weak(
                last,
                now,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    tokio::task::yield_now().await;
                    return;
                }
                Err(actual) => last = actual,
            }
        }
    }

    /// Run blocking work on the blocking pool, but only after a checkpoint: when
    /// the server is busy the job parks *before* taking a blocking thread, so a
    /// background job stops replenishing the pool.
    pub async fn run_blocking<F, T>(&self, f: F) -> Result<T, JobFailure>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        self.checkpoint().await?;
        tokio::task::spawn_blocking(f)
            .await
            .map_err(|e| JobFailure::App(base::error::AppError::internal(e.to_string())))
    }

    /// An interruptible sleep: a cancellation wakes it instead of being noticed
    /// only when the pause happens to end.
    pub async fn sleep(&self, duration: Duration) -> Result<(), JobFailure> {
        self.checkpoint().await?;
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return Err(JobFailure::Cancelled),
            _ = tokio::time::sleep(duration) => {}
        }
        self.checkpoint().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::run::{JobRun, Origin};
    use crate::tasks::spec::Visibility;
    use crate::tasks::store::RunLimits;

    fn sink(min_interval: Duration) -> (ProgressSink, RunStore, RunId, LivenessTick) {
        let store = RunStore::new(RunLimits::default());
        let run = JobRun::queued(
            JobKey::Copy,
            Origin::Request,
            Visibility::Owner,
            Some(1),
            serde_json::json!({}),
            "t",
            None,
            0,
        );
        let id = run.id.clone();
        store.insert(run).unwrap();
        let tick = LivenessTick::default();
        (
            ProgressSink::new(store.clone(), id.clone(), min_interval, tick.clone()),
            store,
            id,
            tick,
        )
    }

    /// A context with no gate, so only its chunk budget can yield.
    fn context(chunk: Option<ChunkPolicy>) -> JobContext {
        let (sink, _store, id, _tick) = sink(Duration::ZERO);
        JobContext::new(
            id,
            JobKey::Copy,
            Some(1),
            CancellationToken::new(),
            sink,
            BudgetSignal::full(),
            chunk,
            None,
            SpikePolicy::Yield,
        )
    }

    /// A context with a declared reaction to load and a busy gate whose
    /// freshness is pinned. The guards keep the gauge busy for the test's life.
    fn context_with_load(
        spike: SpikePolicy,
    ) -> (
        JobContext,
        YieldGate,
        Vec<crate::tasks::admission::GaugeGuard>,
    ) {
        let (sink, _store, id, _tick) = sink(Duration::ZERO);
        let gauge = crate::tasks::admission::LoadGauge::new();
        gauge.mark_sampled(chrono::Utc::now().timestamp());
        let gate = YieldGate::new(
            gauge.clone(),
            crate::tasks::admission::LoadThresholds {
                max_inflight_requests: 0,
                max_db_utilization: 0.0,
                max_worker_busy_pct: 0,
            },
        );
        gate.set_enabled(true);
        gate.set_poll(Duration::from_millis(1));
        let busy = (0..2).map(|_| gauge.request_guard()).collect();
        let ctx = JobContext::new(
            id,
            JobKey::GarbageCollection,
            Some(1),
            CancellationToken::new(),
            sink,
            BudgetSignal::full(),
            None,
            Some(gate.clone()),
            spike,
        );
        (ctx, gate, busy)
    }

    /// A job that asked to be throttled keeps working; it must not park.
    #[tokio::test]
    async fn a_throttled_job_does_not_park_on_load() {
        let (ctx, _gate, _busy) = context_with_load(SpikePolicy::Throttle);
        tokio::time::timeout(Duration::from_millis(50), ctx.checkpoint())
            .await
            .expect("a throttled job does not park")
            .unwrap();
        assert!(
            ctx.budget() < 1.0,
            "it still slows down through its budget: {}",
            ctx.budget()
        );
    }

    /// A job that asked to keep going runs at full speed and does not park.
    #[tokio::test]
    async fn a_job_that_continues_ignores_load() {
        let (ctx, _gate, _busy) = context_with_load(SpikePolicy::Continue);
        tokio::time::timeout(Duration::from_millis(50), ctx.checkpoint())
            .await
            .expect("a continuing job does not park")
            .unwrap();
        assert_eq!(ctx.budget(), 1.0);
    }

    /// A yielding job parks while the server is busy and resumes when it is calm.
    #[tokio::test]
    async fn a_yielding_job_parks_and_resumes() {
        let (ctx, _gate, busy) = context_with_load(SpikePolicy::Yield);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), ctx.checkpoint())
                .await
                .is_err(),
            "a yielding job parks on a busy server"
        );
        drop(busy);
        tokio::time::timeout(Duration::from_secs(1), ctx.checkpoint())
            .await
            .expect("the job resumes once the server is calm")
            .unwrap();
    }

    /// A body whose only await points are its checkpoints, plus a witness task
    /// that can only run if one of them gives the runtime back. `#[tokio::test]`
    /// is a current-thread runtime, so a job that never yields starves the
    /// witness.
    async fn chunked_loop(chunk: Option<ChunkPolicy>, chunk_ms: u64) -> u64 {
        let ctx = context(chunk);
        let ran = Arc::new(AtomicU64::new(0));
        tokio::spawn({
            let ran = ran.clone();
            async move {
                ran.fetch_add(1, Ordering::SeqCst);
            }
        });
        for _ in 0..4 {
            ctx.checkpoint().await.unwrap();
            std::thread::sleep(Duration::from_millis(chunk_ms));
        }
        ran.load(Ordering::SeqCst)
    }

    /// A chunk that has run its course hands the runtime back.
    #[tokio::test]
    async fn a_declared_chunk_hands_the_runtime_back() {
        let ran = chunked_loop(
            Some(ChunkPolicy {
                max_chunk_ms: 5,
                unit: "unit",
            }),
            6,
        )
        .await;
        assert!(ran > 0, "a chunk past its budget must yield");
    }

    /// A chunk inside its budget does not yield: the budget decides, not the
    /// checkpoint.
    #[tokio::test]
    async fn a_chunk_inside_its_budget_does_not_yield() {
        let ran = chunked_loop(
            Some(ChunkPolicy {
                max_chunk_ms: 3_600_000,
                unit: "unit",
            }),
            1,
        )
        .await;
        assert_eq!(ran, 0, "a chunk inside its budget must not yield");
    }

    /// A job that declared no unit is not asked to hand anything back.
    #[tokio::test]
    async fn a_job_without_a_declared_chunk_does_not_yield() {
        let ran = chunked_loop(None, 6).await;
        assert_eq!(ran, 0, "an unbounded job must not yield");
    }

    #[test]
    fn reports_inside_the_window_are_coalesced() {
        let (sink, store, id, _tick) = sink(Duration::from_secs(3600));
        sink.report(1, Some(10), None);
        sink.report(2, Some(10), None);
        sink.report(3, Some(10), None);
        assert_eq!(
            store.get(&id).unwrap().progress.done,
            1,
            "only the first report lands inside the window"
        );
    }

    #[test]
    fn an_immediate_sink_writes_every_report() {
        let (sink, store, id, _tick) = sink(Duration::ZERO);
        sink.report(1, Some(10), None);
        sink.report(2, Some(10), None);
        assert_eq!(store.get(&id).unwrap().progress.done, 2);
        assert_eq!(store.get(&id).unwrap().progress.total, Some(10));
    }

    /// Liveness is bumped even by a coalesced report: the watchdog asks whether
    /// the job is running, not whether its number moved.
    #[test]
    fn liveness_counts_coalesced_reports() {
        let (sink, _store, _id, tick) = sink(Duration::from_secs(3600));
        let before = tick.get();
        sink.report(1, None, None);
        sink.report(2, None, None);
        assert_eq!(tick.get(), before + 2);
    }

    #[test]
    fn a_total_is_only_replaced_when_supplied() {
        let (sink, store, id, _tick) = sink(Duration::ZERO);
        sink.report(1, Some(4), None);
        sink.report(2, None, None);
        let progress = store.get(&id).unwrap().progress;
        assert_eq!(progress.done, 2);
        assert_eq!(
            progress.total,
            Some(4),
            "an unknown total keeps the old one"
        );
    }

    #[test]
    fn a_message_replaces_the_previous_one() {
        let (sink, store, id, _tick) = sink(Duration::ZERO);
        sink.report(1, Some(4), Some("first".into()));
        sink.report(2, Some(4), None);
        assert_eq!(store.get(&id).unwrap().progress.message, "first");
    }

    #[test]
    fn reporting_to_a_gone_run_is_harmless() {
        let (sink, store, id, _tick) = sink(Duration::ZERO);
        store.update(&id, |run| {
            run.state = crate::tasks::run::JobState::Succeeded;
        });
        // The run still exists; a swept one would simply be a no-op.
        sink.report(1, None, None);
        assert_eq!(store.get(&id).unwrap().progress.done, 1);
    }

    #[tokio::test]
    async fn checkpoint_reports_cancellation() {
        let cancel = CancellationToken::new();
        let (sink, _store, id, tick) = sink(Duration::ZERO);
        let ctx = JobContext::new(
            id,
            JobKey::Copy,
            Some(1),
            cancel.clone(),
            sink,
            BudgetSignal::full(),
            None,
            None,
            SpikePolicy::Yield,
        );
        assert!(ctx.checkpoint().await.is_ok());
        assert!(!ctx.is_cancelled());

        cancel.cancel();
        assert!(ctx.is_cancelled());
        assert!(matches!(ctx.checkpoint().await, Err(JobFailure::Cancelled)));
        assert!(tick.get() >= 2, "a checkpoint counts as liveness");
    }

    #[tokio::test]
    async fn run_blocking_returns_the_value_and_stops_when_cancelled() {
        let cancel = CancellationToken::new();
        let (sink, _store, id, _tick) = sink(Duration::ZERO);
        let ctx = JobContext::new(
            id,
            JobKey::Copy,
            Some(1),
            cancel.clone(),
            sink,
            BudgetSignal::full(),
            None,
            None,
            SpikePolicy::Yield,
        );
        assert_eq!(ctx.run_blocking(|| 7).await.unwrap(), 7);

        cancel.cancel();
        assert!(matches!(
            ctx.run_blocking(|| 7).await,
            Err(JobFailure::Cancelled)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancel_during_sleep_wakes_the_pause() {
        let cancel = CancellationToken::new();
        let (sink, _store, id, _tick) = sink(Duration::ZERO);
        let ctx = JobContext::new(
            id,
            JobKey::Copy,
            Some(1),
            cancel.clone(),
            sink,
            BudgetSignal::full(),
            None,
            None,
            SpikePolicy::Yield,
        );
        let canceller = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            canceller.cancel();
        });

        let started = tokio::time::Instant::now();
        assert!(matches!(
            ctx.sleep(Duration::from_secs(3_600)).await,
            Err(JobFailure::Cancelled)
        ));
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the pause must not sleep to its end after a cancel"
        );
    }

    #[tokio::test]
    async fn sleep_is_interrupted_by_cancellation_on_the_way_out() {
        let cancel = CancellationToken::new();
        let (sink, _store, id, _tick) = sink(Duration::ZERO);
        let ctx = JobContext::new(
            id,
            JobKey::Copy,
            Some(1),
            cancel.clone(),
            sink,
            BudgetSignal::full(),
            None,
            None,
            SpikePolicy::Yield,
        );
        cancel.cancel();
        assert!(matches!(
            ctx.sleep(Duration::from_secs(3600)).await,
            Err(JobFailure::Cancelled)
        ));
    }

    #[test]
    fn marking_a_run_committed_is_recorded_on_the_store() {
        let (sink, store, id, _tick) = sink(Duration::ZERO);
        let ctx = JobContext::new(
            id.clone(),
            JobKey::Copy,
            Some(1),
            CancellationToken::new(),
            sink,
            BudgetSignal::full(),
            None,
            None,
            SpikePolicy::Continue,
        );
        assert!(!store.get(&id).unwrap().committed);
        ctx.mark_committed();
        assert!(
            store.get(&id).unwrap().committed,
            "the executor reads this flag to keep the run's verdict honest"
        );
    }

    #[test]
    fn budget_defaults_to_full_and_clamps() {
        let b = BudgetSignal::full();
        assert_eq!(b.get(), 1.0);
        b.set_percent(40);
        assert_eq!(b.get(), 0.4);
        b.set_percent(500);
        assert_eq!(b.get(), 1.0);
    }
}
