//! The task system: one registry of jobs, one bounded store of runs and one
//! executor that owns every terminal transition.
//!
//! A long-lived listener has no owner, no progress and no terminal state, so it
//! is a service; a job records every run or only the notable ones, and a failure
//! is always recorded. See `docs/dev/architecture.md` (Background tasks) for the
//! submit contract.

pub mod admission;
pub mod catalog;
pub mod compat;
pub mod context;
pub mod executor;
pub mod queue;
pub mod registry;
pub mod run;
pub mod scratch;
pub mod setup;
pub mod spec;
pub mod store;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use base::error::AppError;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use self::admission::{LoadGauge, LoadSnapshot};
use self::registry::{JobRegistry, RegisteredJob, RegistryError};
use self::run::{JobRun, JobState, Params, RunId, Viewer};
use self::spec::{Dedup, History, JobKey, OverlapPolicy, Priority, SkippedTask};
use self::store::{Admission, RunFilter, RunLimits, RunStore};

pub use self::run::{JobFailure, Origin, Outcome, Progress};
pub use self::spec::{
    ChunkPolicy, Durability, Resource, ServiceKey, TimeoutPolicy, Trigger, Visibility,
};

/// Lifetime counters for one job, for the administrator's view.
///
/// Process-lifetime aggregates, not a substitute for the run table.
#[derive(Clone, Debug, Default)]
pub struct JobStats {
    pub run_count: u64,
    pub success_count: u64,
    pub error_count: u64,
    pub last_run_at: Option<i64>,
    pub last_duration_ms: u64,
    pub last_success_message: String,
    pub last_error_message: String,
    pub total_processed: u64,
    /// Terminal state of the most recent run, for the listing.
    pub last_state: Option<JobState>,
}

/// How long a deferrable job has waited for the server to be calm enough to start it.
#[derive(Default)]
struct QuietState {
    tracker: admission::QuietTracker,
    /// Set while the job is being deferred, for the starvation valve.
    deferred_since: Option<i64>,
}

/// The busy share of `window`, in percent, from the runtime's cumulative busy
/// counter. Kept pure so the conversion is testable without a runtime.
fn busy_percent(window: std::time::Duration, busy_nanos: u64, workers: u64) -> u32 {
    let capacity = (window.as_nanos() as u64).saturating_mul(workers.max(1));
    if capacity == 0 {
        return 0;
    }
    (busy_nanos.saturating_mul(100) / capacity).min(100) as u32
}

/// How long a terminal run's body may take to write its last journal row before
/// the generation boundary stops waiting for it.
const BODY_RECORD_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// The journal attempt a freshly submitted run owns. Recovery bumps the stored
/// attempt when it claims a row, so a body can fence its writes to this value.
const INITIAL_JOURNAL_ATTEMPT: i32 = 1;

/// One recovery read at start-up, and the hard stop on how many such pages a
/// single pass may walk.
const RECOVERY_PAGE: u64 = 50;
const RECOVERY_MAX_PAGES: usize = 100;

/// Reports a database pool's occupancy as `(in use, maximum)`.
pub type DbProbe = Arc<dyn Fn() -> (u64, u64) + Send + Sync>;

/// Process-wide admission limits.
#[derive(Clone, Copy, Debug)]
pub struct TaskLimits {
    /// How many runs may be active server-wide, across every job. `0` means
    /// unlimited. The backstop behind the per-user cap.
    pub max_active_total: usize,
    /// How many runs one user may have active at once, across every job; `0`
    /// means unlimited.
    pub max_active_per_user: usize,
    pub runs: RunLimits,
}

impl Default for TaskLimits {
    fn default() -> Self {
        Self {
            max_active_total: 100,
            max_active_per_user: 8,
            runs: RunLimits::default(),
        }
    }
}

struct Inner {
    /// Populated during startup, read-only afterwards.
    registry: RwLock<JobRegistry>,
    /// One permit pool per job, created with the job's declared concurrency.
    permits: RwLock<HashMap<JobKey, Arc<Semaphore>>>,
    store: RunStore,
    /// Live runs' cancellation handles, so a caller can stop one.
    cancels: RwLock<HashMap<RunId, CancellationToken>>,
    /// Handles for the detached run bodies. The process-lifetime task system
    /// outlives a server generation, so a body that ignores its cancellation would
    /// otherwise keep running beside the next generation's recovery of the same row.
    bodies: RwLock<HashMap<RunId, tokio::task::JoinHandle<()>>>,
    limits: RwLock<TaskLimits>,
    /// When this process's task system was built, for the first occupancy window.
    started_at: std::time::Instant,
    /// When worker occupancy was last read, and the cumulative busy time at that
    /// read. Occupancy is the busy share of the window between two samples, not
    /// the process-lifetime average.
    last_busy_sample: std::sync::Mutex<Option<(std::time::Instant, u64)>>,
    /// The current server generation's cancellation token. Replaced by
    /// [`TaskSystem::install`], because the task system outlives a generation
    /// while the token does not.
    shutdown: RwLock<CancellationToken>,
    /// Long-lived services of the current generation, for the admin listing.
    services: RwLock<Vec<ServiceKey>>,
    /// Catalog jobs this server did not register, with the reason why.
    skipped: RwLock<Vec<SkippedTask>>,
    /// Lifetime counters per job.
    stats: RwLock<HashMap<JobKey, JobStats>>,
    /// How busy the server is, for the admin view and for admission.
    load: LoadGauge,
    /// The gate jobs park at. Shares the gauge with `load`.
    gate: admission::YieldGate,
    /// Reads the database pool's occupancy; installed with each generation's pool.
    db_probe: RwLock<Option<DbProbe>>,
    /// Per-job quiet tracking, behind `deferred_since`.
    quiet: RwLock<HashMap<JobKey, QuietState>>,
    /// Durable history, when the database is available; `None` in a test.
    journal: RwLock<Option<Arc<dyn crate::repository::job_run::JobRunRepository>>>,
    /// Whether jobs may be deferred and throttled by load.
    load_aware: AtomicBool,
    /// Seconds between load samples.
    sample_interval_secs: AtomicU64,
}

#[derive(Clone)]
pub struct TaskSystem {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for TaskSystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskSystem")
            .field("jobs", &self.registry().len())
            .field("runs", &self.inner.store.len())
            .finish_non_exhaustive()
    }
}

impl TaskSystem {
    /// A new, empty task system, built once outside the server generation loop
    /// so run history and schedule state survive an in-place restart.
    pub fn new(limits: TaskLimits, shutdown: CancellationToken) -> Arc<Self> {
        // One gauge, shared by the admin panel and the gate: a job sees what
        // the operator sees.
        let load = LoadGauge::new();
        let gate = admission::YieldGate::new(load.clone(), admission::LoadThresholds::default());
        Arc::new(Self {
            inner: Arc::new(Inner {
                registry: RwLock::new(JobRegistry::new()),
                permits: RwLock::new(HashMap::new()),
                store: RunStore::new(limits.runs),
                cancels: RwLock::new(HashMap::new()),
                bodies: RwLock::new(HashMap::new()),
                limits: RwLock::new(limits),
                started_at: std::time::Instant::now(),
                last_busy_sample: std::sync::Mutex::new(None),
                shutdown: RwLock::new(shutdown),
                services: RwLock::new(Vec::new()),
                skipped: RwLock::new(Vec::new()),
                stats: RwLock::new(HashMap::new()),
                load,
                gate,
                db_probe: RwLock::new(None),
                quiet: RwLock::new(HashMap::new()),
                journal: RwLock::new(None),
                load_aware: AtomicBool::new(false),
                sample_interval_secs: AtomicU64::new(5),
            }),
        })
    }

    fn registry(&self) -> std::sync::RwLockReadGuard<'_, JobRegistry> {
        self.inner
            .registry
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Bind this generation's job set and cancellation token.
    ///
    /// Process-lifetime system, generation-lifetime bodies: they capture the
    /// generation's pool, block store and indexer, so each generation replaces
    /// the whole set while the policies from [`catalog`] stay identical.
    /// Validation runs against the fresh set before anything is swapped in.
    pub fn install(
        &self,
        jobs: Vec<RegisteredJob>,
        shutdown: CancellationToken,
    ) -> Result<(), RegistryError> {
        let mut fresh = JobRegistry::new();
        for job in jobs {
            fresh.register(job)?;
        }
        let mut permits = HashMap::new();
        for job in fresh.jobs() {
            permits.insert(job.key(), Arc::new(Semaphore::new(job.spec.max_concurrent)));
        }
        *self
            .inner
            .registry
            .write()
            .unwrap_or_else(PoisonError::into_inner) = fresh;
        *self
            .inner
            .permits
            .write()
            .unwrap_or_else(PoisonError::into_inner) = permits;
        *self
            .inner
            .shutdown
            .write()
            .unwrap_or_else(PoisonError::into_inner) = shutdown;
        // Rebuilt per generation so stale names do not accumulate; the skip
        // record is written after this call.
        self.inner
            .services
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.inner
            .skipped
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        Ok(())
    }

    /// The current generation's cancellation token.
    pub fn shutdown_token(&self) -> CancellationToken {
        self.inner
            .shutdown
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Register a single job outside the standard set.
    pub fn register(&self, job: RegisteredJob) -> Result<(), RegistryError> {
        let key = job.key();
        let concurrency = job.spec.max_concurrent;
        {
            let mut registry = self
                .inner
                .registry
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            registry.register(job)?;
        }
        self.inner
            .permits
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, Arc::new(Semaphore::new(concurrency)));
        Ok(())
    }

    /// Every registered job, in registration order.
    pub fn jobs(&self) -> Vec<Arc<RegisteredJob>> {
        self.registry().jobs().into_iter().cloned().collect()
    }

    pub fn job(&self, key: JobKey) -> Option<Arc<RegisteredJob>> {
        self.registry().get(key).cloned()
    }

    pub fn store(&self) -> &RunStore {
        &self.inner.store
    }

    pub fn limits(&self) -> TaskLimits {
        *self
            .inner
            .limits
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Replace the admission limits of a running server.
    pub fn set_limits(&self, limits: TaskLimits) {
        self.inner.store.set_limits(limits.runs);
        *self
            .inner
            .limits
            .write()
            .unwrap_or_else(PoisonError::into_inner) = limits;
    }

    /// Submit a job for background execution and return a pollable id.
    ///
    /// The executor owns the state machine from here on.
    pub async fn submit(
        &self,
        key: JobKey,
        owner: Option<i32>,
        params: Params,
        summary: impl Into<String>,
        expected_total: Option<u64>,
    ) -> Result<RunId, AppError> {
        self.submit_as(
            Origin::Request,
            key,
            owner,
            params,
            summary,
            expected_total,
            Vec::new(),
        )
        .await
    }

    /// Submit with small job-specific facts that must outlive the params.
    pub async fn submit_with_details(
        &self,
        key: JobKey,
        owner: Option<i32>,
        params: Params,
        summary: impl Into<String>,
        expected_total: Option<u64>,
        details: Vec<(&str, serde_json::Value)>,
    ) -> Result<RunId, AppError> {
        self.submit_as(
            Origin::Request,
            key,
            owner,
            params,
            summary,
            expected_total,
            details,
        )
        .await
    }

    /// Submit work the timer started, or a one-shot pass the server started.
    ///
    /// Who asked decides whether an idle run is remembered: a timer's tick
    /// nobody asked for leaves no history, a caller's or administrator's does.
    pub(crate) async fn submit_system(
        &self,
        origin: Origin,
        key: JobKey,
        params: Params,
        summary: impl Into<String>,
    ) -> Result<RunId, AppError> {
        self.submit_as(origin, key, None, params, summary, None, Vec::new())
            .await
    }

    /// The one submission path.
    async fn submit_as(
        &self,
        origin: Origin,
        key: JobKey,
        owner: Option<i32>,
        params: Params,
        summary: impl Into<String>,
        expected_total: Option<u64>,
        details: Vec<(&str, serde_json::Value)>,
    ) -> Result<RunId, AppError> {
        let job = self
            .job(key)
            .ok_or_else(|| AppError::Internal(format!("job {key:?} is not registered")))?;
        let now = chrono::Utc::now().timestamp();
        // One shared submission: the store, the journal write and the executor
        // all read it, and a large file list must not be copied per holder.
        let params = Arc::new(params);

        let mut run = JobRun::queued(
            key,
            origin,
            job.spec.visibility,
            owner,
            params.clone(),
            summary,
            expected_total,
            now,
        );
        for (name, value) in details {
            run.set_detail(name, value);
        }
        run.priority = job.spec.priority;
        let id = run.id.clone();

        // Admission and the insert happen in one step: a refusal leaves no trace to sweep, and —
        // unlike separate `count_active` / dedup reads followed by an insert — nothing can slip in
        // between them. That gap was real for a durable job, whose journal row is written before
        // the run is stored, so two concurrent submits both passed the per-repo dedup "lock".
        let dedup = match job.spec.dedup {
            Dedup::ByParams(field) => params.get(field).map(|value| (field, value)),
            Dedup::None => None,
        };
        let limits = self.limits();
        self.inner.store.reserve(
            run.clone(),
            &Admission {
                key,
                owner,
                priority: job.spec.priority,
                queue_depth: job.spec.queue_depth,
                max_active_total: limits.max_active_total,
                max_active_per_user: limits.max_active_per_user,
                dedup,
                job_name: job.spec.name,
            },
        )?;

        // Written down before it starts so a crash leaves a row: a `Durable`
        // run is resumed, while an `Audit` run with every-run history is closed
        // as interrupted by recovery. A `Memory` job, an idle `Notable` tick and
        // a `Failures` job's success are not recorded at all. The condition has
        // to match the terminal write below, or a job's finish updates a row
        // that was never inserted and the journal stays empty.
        let journaled_from_the_start =
            job.spec.durability >= Durability::Audit && job.spec.history.journals_from_the_start();
        if let Some(journal) = self.journal()
            && journaled_from_the_start
        {
            let now = chrono::Utc::now().timestamp();
            if let Err(error) = journal
                .enqueue(
                    crate::repository::job_run::NewJobRun {
                        id: id.as_str().to_string(),
                        kind: key.as_str().to_string(),
                        owner,
                        summary: run.summary.clone(),
                        params: Some(params.to_string()),
                        created_at: now,
                    },
                    crate::tasks::queue::QueuePolicy::DEFAULT.lease_until(now),
                )
                .await
            {
                // Nothing ran, so the reservation must not outlive the failed journal write.
                self.inner.store.discard(&id);
                return Err(error);
            }
        }

        let cancel = CancellationToken::new();
        self.inner
            .cancels
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.clone(), cancel.clone());

        let system = self.clone();
        let spawned_id = id.clone();
        let cleanup_id = id.clone();
        let handle = tokio::spawn(async move {
            system.drive(job, run, params, cancel).await;
            {
                let mut cancels = system
                    .inner
                    .cancels
                    .write()
                    .unwrap_or_else(PoisonError::into_inner);
                cancels.remove(&spawned_id);
            }
            system
                .inner
                .bodies
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&cleanup_id);
        });
        self.inner
            .bodies
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.clone(), handle);
        // A body fast enough to finish before the handle was registered has
        // already run its own cleanup against an empty map. Recheck the run and
        // drop the handle here, so a completed run cannot leave an entry behind.
        if self
            .inner
            .store
            .get(&id)
            .is_some_and(|run| run.state.is_terminal())
        {
            let finished = self
                .inner
                .bodies
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&id);
            drop(finished);
        }

        Ok(id)
    }

    async fn drive(
        &self,
        job: Arc<RegisteredJob>,
        run: JobRun,
        params: Arc<Params>,
        cancel: CancellationToken,
    ) {
        let permits = self
            .inner
            .permits
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&job.key())
            .cloned();
        let _permit = match permits {
            Some(semaphore) => match semaphore.acquire_owned().await {
                Ok(permit) => Some(permit),
                // The semaphore is only closed if the system is being torn
                // down, in which case the run is interrupted by `drain`.
                Err(_) => return,
            },
            None => None,
        };

        let started = std::time::Instant::now();
        // Counted as *background* load: admission deliberately ignores this, so
        // a running pass cannot defer itself.
        let _background = self.inner.load.background_guard();
        let journal = self.journal();
        // Whether this job already has a row from submit, or needs one at the end.
        let journaled_from_the_start =
            job.spec.durability >= Durability::Audit && job.spec.history.journals_from_the_start();
        // The same jobs the submit path recorded a row for, so an audited run's
        // row says when it began instead of reading as pending work.
        if let Some(journal) = &journal
            && journaled_from_the_start
        {
            let now = chrono::Utc::now().timestamp();
            let lease = crate::tasks::queue::QueuePolicy::DEFAULT.lease_until(now);
            match journal
                .mark_running(run.id.as_str(), INITIAL_JOURNAL_ATTEMPT, now, lease)
                .await
            {
                Ok(true) => {}
                Ok(false) => tracing::warn!(
                    run = %run.id,
                    "the run is no longer this attempt's to mark as running"
                ),
                Err(e) => tracing::warn!(run = %run.id, "could not mark the run as running: {e}"),
            }
        }
        let gate = self.yield_gate(job.as_ref());
        let report =
            executor::execute(&job, &run, params, &self.inner.store, cancel.clone(), gate).await;
        self.record_stats(job.key(), &report, started.elapsed());
        // A run that ended badly is the line the default log level would
        // otherwise not carry; a cancellation is expected at shutdown and stays
        // out of the warning stream.
        match &report.state {
            JobState::Failed(message) => tracing::warn!(
                job = job.name(),
                run = %run.id,
                error = %message,
                "job run failed"
            ),
            JobState::TimedOut => {
                tracing::warn!(job = job.name(), run = %run.id, "job run timed out");
            }
            JobState::Interrupted => tracing::warn!(
                job = job.name(),
                run = %run.id,
                "job run was interrupted by a restart"
            ),
            _ => {}
        }

        // An idle run of a timer is not an event: nobody asked, and the next
        // tick redoes it. Any failure, any run that did work, and any idle run
        // somebody asked for by hand is recorded.
        let idle = report.state == JobState::Succeeded
            && report.outcome.as_ref().is_some_and(|outcome| outcome.idle);
        // A `Failures` job keeps its failures and nothing else: a successful
        // derived batch is noise, while a failed one is the only record that some
        // input was left out.
        let silent = match job.spec.history {
            History::Failures => report.state == JobState::Succeeded,
            _ => idle && run.origin == Origin::Schedule,
        };

        let finished_at = report
            .finished_at
            .unwrap_or_else(|| chrono::Utc::now().timestamp());
        let error = match &report.state {
            JobState::Failed(message) => Some(message.as_str()),
            JobState::TimedOut => Some("timed out"),
            JobState::Cancelled => Some("cancelled"),
            JobState::Interrupted => Some("interrupted by a restart"),
            _ => None,
        };
        // The job's own account is what the column is for; a run that failed
        // before reporting anything keeps the submitter's summary, `None` here.
        let summary = report
            .outcome
            .as_ref()
            .map(|outcome| outcome.message.as_str())
            .filter(|message| !message.is_empty());
        // A `Notable` run that failed before reporting has no summary of its
        // own; its error is the account, so the column stays empty.
        let recorded_summary = summary.unwrap_or_default().to_string();
        // The generation boundary may have declared this run interrupted and the
        // next generation may already be replaying it; a body that finished anyway
        // must not overwrite that verdict or the journal row the replay owns.
        if self
            .inner
            .store
            .get(&run.id)
            .is_some_and(|current| current.state == JobState::Interrupted)
        {
            tracing::debug!(
                run = %run.id,
                "run finished after the generation boundary interrupted it; leaving it to recovery"
            );
            return;
        }

        // A `Memory` job is never recorded, whatever its history policy says.
        let keeps_a_record = job.spec.durability >= Durability::Audit;
        if let Some(journal) = &journal
            && keeps_a_record
        {
            if journaled_from_the_start {
                if let Err(e) = journal
                    .finish(
                        run.id.as_str(),
                        INITIAL_JOURNAL_ATTEMPT,
                        report.state.as_str(),
                        error,
                        report
                            .outcome
                            .as_ref()
                            .and_then(|o| o.processed)
                            .map(|p| p as i64),
                        summary,
                        finished_at,
                    )
                    .await
                {
                    tracing::warn!(run = %run.id, "could not record the finished run: {e}");
                }
            } else if !silent
                && let Err(e) = journal
                    .record_finished(crate::repository::job_run::FinishedJobRun {
                        id: run.id.as_str().to_string(),
                        kind: job.key().as_str().to_string(),
                        owner: run.owner,
                        phase: report.state.as_str().to_string(),
                        summary: recorded_summary,
                        error: error.map(str::to_string),
                        processed: report
                            .outcome
                            .as_ref()
                            .and_then(|o| o.processed)
                            .map(|p| p as i64),
                        attempt: report.attempts as i32,
                        created_at: run.created_at,
                        started_at: report.started_at,
                        finished_at,
                    })
                    .await
            {
                tracing::warn!(run = %run.id, "could not record the finished run: {e}");
            }
        }
        if silent {
            self.inner.store.discard(&run.id);
        }
        tracing::debug!(
            job = job.name(),
            run = %run.id,
            state = report.state.as_str(),
            attempts = report.attempts,
            silent,
            "job finished"
        );
    }

    /// Fold one finished run into the job's lifetime counters. These counters
    /// live only in this process: a restart starts them at zero, while the run
    /// journal keeps the last verdict and the finished-run history.
    fn record_stats(
        &self,
        key: JobKey,
        report: &executor::RunReport,
        elapsed: std::time::Duration,
    ) {
        let mut stats = self
            .inner
            .stats
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = stats.entry(key).or_default();
        entry.run_count += 1;
        entry.last_run_at = Some(chrono::Utc::now().timestamp());
        entry.last_duration_ms = elapsed.as_millis() as u64;
        entry.last_state = Some(report.state.clone());
        if report.state == JobState::Succeeded {
            entry.success_count += 1;
            if let Some(outcome) = &report.outcome {
                entry.last_success_message = outcome.message.clone();
                if let Some(processed) = outcome.processed {
                    entry.total_processed += processed;
                }
            }
        } else {
            entry.error_count += 1;
            entry.last_error_message = match &report.state {
                JobState::Failed(message) => message.clone(),
                JobState::TimedOut => "timed out".to_string(),
                JobState::Cancelled => "cancelled".to_string(),
                JobState::Interrupted => "interrupted by a restart".to_string(),
                _ => String::new(),
            };
        }
    }

    /// The gate a job parks at, for jobs that declared a checkpoint.
    fn yield_gate(&self, job: &RegisteredJob) -> Option<admission::YieldGate> {
        job.spec
            .chunkable
            .is_some()
            .then(|| self.inner.gate.clone())
    }

    /// Install the durable run journal.
    pub fn set_journal(&self, journal: Arc<dyn crate::repository::job_run::JobRunRepository>) {
        *self
            .inner
            .journal
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(journal);
    }

    fn journal(&self) -> Option<Arc<dyn crate::repository::job_run::JobRunRepository>> {
        self.inner
            .journal
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Re-submit durable runs whose process died before they finished, at
    /// start-up. The catalog only lets an idempotent job declare `Durable`, so
    /// a destructive run is never repeated; the old attempt is closed as
    /// interrupted rather than dropped.
    ///
    /// A starting process is the only executor for these rows, so a lease left by
    /// the dead process must not hide work: a run that dies inside the lease
    /// window would otherwise stay unfinished until the next restart. The attempt
    /// counter still arbitrates between two processes that start together.
    pub async fn recover(&self) {
        let Some(journal) = self.journal() else {
            return;
        };
        let now = chrono::Utc::now().timestamp();
        let lease = crate::tasks::queue::QueuePolicy::DEFAULT;
        // A page that moves nothing means another owner has the rows, and a page
        // that fails to write must stop rather than re-claim its own row on the
        // next read: either way, spinning here would replay work.
        for _ in 0..RECOVERY_MAX_PAGES {
            let rows = match journal.recoverable(i64::MAX, RECOVERY_PAGE).await {
                Ok(rows) => rows,
                Err(e) => {
                    tracing::warn!("could not read the run journal for recovery: {e}");
                    return;
                }
            };
            if rows.is_empty() {
                return;
            }
            if !self.recover_rows(journal.as_ref(), rows, now, lease).await {
                return;
            }
        }
        tracing::warn!(
            pages = RECOVERY_MAX_PAGES,
            "stopped recovering durable runs at the page cap"
        );
    }

    /// Replay one page of recoverable rows, returning whether anything moved.
    async fn recover_rows(
        &self,
        journal: &dyn crate::repository::job_run::JobRunRepository,
        rows: Vec<infra::entity::job_run::Model>,
        now: i64,
        lease: crate::tasks::queue::QueuePolicy,
    ) -> bool {
        let mut progressed = false;
        for row in rows {
            // The journal row can lag the in-memory run: a body this process is
            // still executing is not abandoned, and replaying it would run the same
            // job twice.
            if self
                .inner
                .store
                .get(&crate::tasks::run::RunId::from_client(row.id.clone()))
                .is_some_and(|run| run.state.is_active())
            {
                continue;
            }
            let Some(key) = JobKey::from_slug(&row.kind) else {
                if !Self::close_recovered_row(
                    journal,
                    &row.id,
                    row.attempt,
                    "interrupted",
                    Some("no job is registered under this name any more"),
                    None,
                    now,
                )
                .await
                {
                    return false;
                }
                progressed = true;
                continue;
            };
            let replayable = self
                .job(key)
                .is_some_and(|job| job.spec.durability == Durability::Durable);
            if !replayable {
                if !Self::close_recovered_row(
                    journal,
                    &row.id,
                    row.attempt,
                    "interrupted",
                    Some("this job is not safe to replay"),
                    None,
                    now,
                )
                .await
                {
                    return false;
                }
                progressed = true;
                continue;
            }
            // Take the row over before re-submitting, so two servers starting
            // together cannot both replay it. The lease is ignored here for the
            // same reason the read above ignores it; the attempt check is what
            // keeps the takeover exclusive.
            match journal
                .claim_for_recovery(&row.id, row.attempt, i64::MAX, lease.lease_until(now))
                .await
            {
                Ok(true) => progressed = true,
                Ok(false) => continue,
                Err(e) => {
                    // A claim that cannot be written is not going to succeed on
                    // the same row in a tight loop; stop this pass instead.
                    tracing::warn!(run = %row.id, "could not claim a run for recovery: {e}");
                    return false;
                }
            }

            let params: Params = row
                .params
                .as_deref()
                .and_then(|p| serde_json::from_str(p).ok())
                .unwrap_or(Params::Null);
            let summary = if row.summary.is_empty() {
                format!("{} (recovered)", key.as_str())
            } else {
                format!("{} (recovered)", row.summary)
            };
            // The submit-time details are rebuilt from the params: a projection
            // that reads one of them (a rebuild's repository) must still resolve
            // after the params are dropped at the terminal transition.
            let details: Vec<(&str, Params)> = params
                .get("repo_id")
                .map(|repo_id| vec![("repo_id", repo_id.clone())])
                .unwrap_or_default();
            // The owner is kept: a recovered run is the continuation of the
            // caller's work, so owner-scoped visibility must still find it.
            match self
                .submit_as(
                    Origin::Startup,
                    key,
                    row.owner,
                    params,
                    summary,
                    None,
                    details,
                )
                .await
            {
                Ok(_) => {
                    // The old attempt is closed as interrupted, so the next
                    // start does not read it as pending work. A write that fails
                    // here would make the next read re-claim and replay the row
                    // again, so this pass stops instead.
                    if !Self::close_recovered_row(
                        journal,
                        &row.id,
                        row.attempt.saturating_add(1),
                        "interrupted",
                        Some("recovered after a restart"),
                        row.processed,
                        now,
                    )
                    .await
                    {
                        return false;
                    }
                    tracing::info!(job = %row.kind, run = %row.id, "recovered a durable run");
                }
                Err(e) => {
                    // The attempt was interrupted by the restart and this pass
                    // could not replay it (usually because a newer run of the same
                    // job already owns the slot). Calling it failed would blame
                    // the work, which never ran.
                    if !Self::close_recovered_row(
                        journal,
                        &row.id,
                        row.attempt.saturating_add(1),
                        "interrupted",
                        Some(&format!("could not be replayed: {e}")),
                        None,
                        now,
                    )
                    .await
                    {
                        return false;
                    }
                }
            }
        }
        progressed
    }

    /// Close a recovered row, reporting whether it was written. Every close in
    /// the recovery pass has to fail closed: an unwritten row is a row the next
    /// read returns again, and re-claiming it would replay the work.
    async fn close_recovered_row(
        journal: &dyn crate::repository::job_run::JobRunRepository,
        id: &str,
        expected_attempt: i32,
        phase: &str,
        error: Option<&str>,
        processed: Option<i64>,
        now: i64,
    ) -> bool {
        match journal
            .finish(id, expected_attempt, phase, error, processed, None, now)
            .await
        {
            Ok(true) => true,
            Ok(false) => {
                tracing::warn!(
                    run = %id,
                    "a recovered row no longer belongs to this recovery pass"
                );
                false
            }
            Err(e) => {
                tracing::warn!(run = %id, "could not close a recovered run: {e}");
                false
            }
        }
    }

    /// Fill the lifetime counters a restart emptied, from the journal.
    ///
    /// Only empty entries are filled: a run this process has already recorded is
    /// the more recent truth. The window is bounded because this reads recent
    /// history rather than the whole journal, so an older last run is reported as
    /// it was.
    ///
    /// Only the last-run fields (`last_run_at`, `last_state`, last message) are
    /// restored. `run_count`, the success/error counts, `total_processed` and
    /// `last_duration_ms` are intentionally *not* backfilled: they describe what
    /// this process has done, and the registry labels them as such. A restarted
    /// job therefore reads "last run: …" but shows an empty Totals section until
    /// it runs again.
    pub async fn seed_stats_from_journal(&self) {
        const WINDOW: u64 = 500;
        let Some(journal) = self.journal() else {
            return;
        };
        let rows = match journal.latest_per_kind(WINDOW).await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!("could not read the run journal for the last verdicts: {e}");
                return;
            }
        };
        let mut stats = self
            .inner
            .stats
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        for row in rows {
            let Some(key) = JobKey::from_slug(&row.kind) else {
                // A retired job's rows are history: no registry row shows them.
                continue;
            };
            let entry = stats.entry(key).or_default();
            if entry.last_run_at.is_some() {
                continue;
            }
            let state = JobState::from_wire(&row.phase, row.error.as_deref());
            entry.last_run_at = row.finished_at;
            if state == JobState::Succeeded {
                entry.last_success_message = row.summary.clone();
            } else {
                entry.last_error_message = row
                    .error
                    .clone()
                    .filter(|error| !error.is_empty())
                    .unwrap_or_else(|| state.as_str().to_string());
            }
            entry.last_state = Some(state);
        }
    }

    /// Drop journal rows past retention, under a policy of its own; the sweeper
    /// calls this.
    pub async fn prune_journal(&self) -> usize {
        let Some(journal) = self.journal() else {
            return 0;
        };
        let policy = crate::tasks::queue::JobHistoryPolicy::DEFAULT;
        let now = chrono::Utc::now().timestamp();
        let (succeeded_before, failed_before) = policy.cutoffs(now);
        match journal
            .prune(succeeded_before, failed_before, policy.max_rows)
            .await
        {
            Ok(pruned) => pruned as usize,
            Err(e) => {
                tracing::warn!("could not prune the run journal: {e}");
                0
            }
        }
    }

    pub fn load(&self) -> &LoadGauge {
        &self.inner.load
    }

    pub fn load_snapshot(&self) -> LoadSnapshot {
        self.inner.load.snapshot()
    }

    /// Whether a job is being deferred, and since when, for the admin page.
    pub fn deferred_since(&self, key: JobKey) -> Option<i64> {
        self.inner
            .quiet
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .and_then(|state| state.deferred_since)
    }

    /// Record a deferred start for the registry page's test.
    #[cfg(test)]
    pub(crate) fn set_deferred_for_test(&self, key: JobKey, since: i64) {
        self.inner
            .quiet
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key)
            .or_default()
            .deferred_since = Some(since);
    }

    /// Override the thresholds admission uses; tests call this.
    pub fn set_load_thresholds(&self, thresholds: admission::LoadThresholds) {
        self.inner.gate.set_thresholds(thresholds);
    }

    /// Install this generation's database-pool probe.
    pub fn set_db_probe(&self, probe: DbProbe) {
        *self
            .inner
            .db_probe
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(probe);
    }

    pub fn load_aware(&self) -> bool {
        self.inner.load_aware.load(Ordering::Relaxed)
    }

    /// Apply the load-aware settings of a saved configuration.
    pub fn configure_load(&self, aware: bool, sample_interval_secs: u64) {
        let was_aware = self.inner.load_aware.swap(aware, Ordering::Relaxed);
        self.inner.gate.set_enabled(aware);
        self.inner
            .sample_interval_secs
            .store(sample_interval_secs.max(1), Ordering::Relaxed);
        self.inner.gate.set_max_sample_age(self.sample_max_age());
        if aware != was_aware {
            // The calm windows describe the previous setting; a job forced into
            // or out of deferral must not carry a stale window (or a stale
            // "deferred since") across the switch.
            for state in self
                .inner
                .quiet
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .values_mut()
            {
                *state = QuietState::default();
            }
        }
    }

    /// How old a load sample may be and still decide whether a job may start or
    /// resume. Derived from the sample interval: three missed windows are a
    /// stalled sampler, and the 30-second floor is the interval the default
    /// thresholds were tuned for.
    pub fn sample_max_age(&self) -> std::time::Duration {
        let interval = self
            .inner
            .sample_interval_secs
            .load(Ordering::Relaxed)
            .max(1);
        std::time::Duration::from_secs(interval.saturating_mul(3).max(30))
    }

    /// Take one sample of everything the gauge cannot see for itself.
    fn sample_load(&self) {
        if let Some(probe) = self
            .inner
            .db_probe
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            let (in_use, max) = probe();
            self.inner.load.set_db(in_use, max);
        }
        // Stable tokio metrics only: everything else needs `tokio_unstable`.
        let handle = tokio::runtime::Handle::current();
        let metrics = handle.metrics();
        let workers = metrics.num_workers().max(1);
        let busy_nanos: u64 = (0..workers)
            .map(|i| metrics.worker_total_busy_duration(i).as_nanos() as u64)
            .sum();
        // Occupancy is the busy share of the window since the previous sample.
        // Dividing the cumulative counter by the process lifetime would report
        // an hours-old average and never notice a server that is busy now.
        let now = std::time::Instant::now();
        let busy_pct = {
            let mut last = self
                .inner
                .last_busy_sample
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let (previous_at, previous_busy) = last.unwrap_or((self.inner.started_at, 0));
            let pct = busy_percent(
                now.saturating_duration_since(previous_at),
                busy_nanos.saturating_sub(previous_busy),
                workers as u64,
            );
            *last = Some((now, busy_nanos));
            pct
        };
        // Only the injection queue is exposed on a stable tokio.
        self.inner.load.set_runtime(
            busy_pct,
            metrics.global_queue_depth() as u64,
            metrics.num_alive_tasks() as u64,
        );
        self.inner.load.mark_sampled(chrono::Utc::now().timestamp());
        self.sample_quiet();
    }

    /// Fold this load sample into every deferrable job's calm window. The dwell
    /// is then measured continuously, not only when a tick happens to ask: a job
    /// that ticks once a day finds the window already open.
    fn sample_quiet(&self) {
        let snapshot = self.inner.load.snapshot();
        let thresholds = self.inner.gate.thresholds();
        let now = chrono::Utc::now().timestamp();
        let mut quiet = self
            .inner
            .quiet
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        for job in self.jobs() {
            if job.spec.quiet.is_none() {
                continue;
            }
            quiet
                .entry(job.key())
                .or_default()
                .tracker
                .observe(&snapshot, &thresholds, now);
        }
    }

    /// Lifetime counters for one job.
    pub fn stats(&self, key: JobKey) -> JobStats {
        self.inner
            .stats
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .cloned()
            .unwrap_or_default()
    }

    /// Ask a run to stop. Only a job declared `cancellable` honours this; for
    /// anything else the request is refused, because a body that has not
    /// declared where the interruption may land must not be interrupted.
    pub fn cancel(&self, id: &RunId, viewer: Viewer) -> Result<(), AppError> {
        let run = self
            .inner
            .store
            .get_for(id, viewer)
            .ok_or_else(|| AppError::NotFound("task not found or expired".into()))?;
        if run.state.is_terminal() {
            return Err(AppError::Conflict("task has already finished".into()));
        }
        let cancellable = self.job(run.key).is_some_and(|job| job.spec.cancellable);
        if !cancellable {
            return Err(AppError::Conflict(format!(
                "{} cannot be cancelled",
                run.key.as_str()
            )));
        }
        if let Some(token) = self
            .inner
            .cancels
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
        {
            token.cancel();
        }
        Ok(())
    }

    /// Drop expired terminal runs. Called by one periodic sweeper.
    pub fn sweep(&self) -> usize {
        let dropped = self.inner.store.sweep(chrono::Utc::now().timestamp());
        self.reap_finished_bodies();
        dropped
    }

    /// Forget the handles of bodies that have already returned. Their own
    /// cleanup normally removed them; this is the backstop for a body that ended
    /// without running it (a panic outside the guarded region).
    fn reap_finished_bodies(&self) {
        self.inner
            .bodies
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|_, handle| !handle.is_finished());
    }

    /// Runs matching `filter`, newest first.
    pub fn runs(&self, filter: &RunFilter) -> Vec<JobRun> {
        self.inner.store.list(filter)
    }

    /// Stop everything this generation started.
    ///
    /// An interruptible run is cancelled outright and gets `grace` to reach its
    /// checkpoint. A body still alive after that is aborted; a body whose run
    /// already reached a terminal state is only finishing its record, so it is
    /// given a short bounded moment to write it — aborting it there would leave
    /// the journal with no verdict to recover.
    pub async fn drain(&self, grace: std::time::Duration) {
        let active = self.inner.store.list(&RunFilter {
            include_active: true,
            include_terminal: false,
            ..Default::default()
        });

        // Collect the tokens to fire first: the guard must not be held across
        // the wait below.
        let to_cancel: Vec<CancellationToken> = {
            let cancels = self
                .inner
                .cancels
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            active
                .iter()
                .filter(|run| {
                    // Only a job with a checkpoint observes its token, and that
                    // is the boundary the cancel is allowed to land on.
                    self.job(run.key)
                        .is_some_and(|job| job.spec.chunkable.is_some())
                })
                .filter_map(|run| cancels.get(&run.id).cloned())
                .collect()
        };
        let cancelled = to_cancel.len();
        for token in to_cancel {
            token.cancel();
        }

        // Wait for the active set to empty: a cancelled run still needs a moment
        // to reach its checkpoint and record the terminal state, and
        // interrupting it in that window would report the wrong outcome.
        if !grace.is_zero() {
            let deadline = tokio::time::Instant::now() + grace;
            while tokio::time::Instant::now() < deadline {
                if self
                    .inner
                    .store
                    .list(&RunFilter {
                        include_active: true,
                        include_terminal: false,
                        ..Default::default()
                    })
                    .is_empty()
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }
        tracing::debug!(
            active = active.len(),
            cancelled,
            "drained this generation's task system"
        );

        // Which runs were still alive when the grace expired. Only those have a
        // body that ignored the cancellation; every other handle belongs to a
        // run that has already reached its terminal state and is writing that
        // result down.
        let still_active: std::collections::HashSet<RunId> = self
            .inner
            .store
            .list(&RunFilter {
                include_active: true,
                include_terminal: false,
                ..Default::default()
            })
            .into_iter()
            .map(|run| run.id)
            .collect();
        let (interrupted, committed) = self
            .inner
            .store
            .interrupt_active(chrono::Utc::now().timestamp());
        if interrupted > 0 {
            tracing::warn!(
                interrupted,
                "recorded runs interrupted by the end of this server generation"
            );
        }
        if committed > 0 {
            tracing::info!(
                committed,
                "closed runs whose result was committed before the boundary"
            );
        }

        // Stop the bodies that outlived their cancellation. The runs are left to
        // the next generation's recovery (the store already says `interrupted`);
        // leaving the bodies running would race that recovery, and every side
        // effect would happen twice.
        let handles = std::mem::take(
            &mut *self
                .inner
                .bodies
                .write()
                .unwrap_or_else(PoisonError::into_inner),
        );
        let mut aborted = 0usize;
        for (id, handle) in &handles {
            if still_active.contains(id) {
                handle.abort();
                aborted += 1;
            }
        }
        // A body that is only writing its final journal row needs one database
        // update, not another work slot. Bound the wait so a wedged body cannot
        // hold the restart, and let the ones that missed it detach: their row is
        // recoverable either way.
        let deadline = tokio::time::Instant::now() + BODY_RECORD_GRACE;
        while handles.values().any(|handle| !handle.is_finished())
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        drop(handles);
        // The bodies that were aborted never run their own cleanup, and every run
        // is terminal now: no live cancellation is worth keeping across the
        // boundary.
        self.inner
            .cancels
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        if aborted > 0 {
            tracing::warn!(
                aborted,
                "aborted run bodies that outlived the drain grace period"
            );
        }
    }

    /// Start the interval loops for every periodic job, the load sampler and the
    /// single run sweeper. Called once per generation, after registration.
    pub fn start_schedules(&self) {
        for job in self.jobs() {
            let Trigger::Periodic {
                interval_secs,
                overlap,
            } = job.spec.trigger
            else {
                continue;
            };
            let system = self.clone();
            let shutdown = self.shutdown_token().child_token();
            tokio::spawn(async move {
                let mut ticker =
                    tokio::time::interval(std::time::Duration::from_secs(interval_secs.max(1)));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                // The first tick completes immediately; consume it so start-up
                // does not fire every job at once.
                ticker.tick().await;
                tracing::info!(job = job.name(), interval_secs, "scheduled job started");
                loop {
                    tokio::select! {
                        _ = shutdown.cancelled() => {
                            tracing::info!(job = job.name(), "scheduled job stopped");
                            break;
                        }
                        _ = ticker.tick() => {
                            system.tick(&job, overlap).await;
                        }
                    }
                }
            });
        }

        // One load sampler for the process, so admission reads a cached struct.
        let system = self.clone();
        let shutdown = self.shutdown_token().child_token();
        let interval = self
            .inner
            .sample_interval_secs
            .load(Ordering::Relaxed)
            .max(1);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(interval));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = ticker.tick() => system.sample_load(),
                }
            }
        });

        // One sweeper for the whole run table: the in-memory table every minute,
        // the journal — a database round trip per pass — every fifth.
        let system = self.clone();
        let shutdown = self.shutdown_token().child_token();
        tokio::spawn(async move {
            const SWEEP_SECS: u64 = 60;
            const PRUNE_EVERY: u32 = 5;
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(SWEEP_SECS));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            let mut sweeps = 0u32;
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = ticker.tick() => {
                        let dropped = system.sweep();
                        if dropped > 0 {
                            tracing::debug!(dropped, "swept expired job runs");
                        }
                        // On the first 60-second sweep (the ticker's first tick
                        // is consumed above), then every fifth minute: a journal
                        // that grew before the restart is tidied within a minute.
                        sweeps += 1;
                        if sweeps == 1 || sweeps.is_multiple_of(PRUNE_EVERY) {
                            system.prune_journal().await;
                        }
                    }
                }
            }
        });
    }

    /// Whether a job may start now, for a job that declared it can wait.
    /// Returns `Admission::Allow` for anything without a quiet policy, so this
    /// is safe to call for every job.
    ///
    /// The starvation valve is `max_deferral_hours`, or a permanently busy
    /// server would never collect its garbage. `force_safe` decides what
    /// happens at the cap: a job whose forced execution is safe runs, and one
    /// whose is not (GC, which would race a concurrent upload) only says so.
    fn admit(&self, job: &RegisteredJob, now: i64) -> admission::Admission {
        let Some(policy) = job.spec.quiet else {
            return admission::Admission::Allow;
        };
        if !self.load_aware() {
            return admission::Admission::Allow;
        }
        // A sampler that stopped must not read as a quiet server.
        if !self.load().is_fresh(self.sample_max_age(), now) {
            return admission::Admission::Defer;
        }

        let snapshot = self.load_snapshot();
        let thresholds = self.inner.gate.thresholds();
        let mut quiet = self
            .inner
            .quiet
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let state = quiet.entry(job.key()).or_default();

        match state
            .tracker
            .admits(&snapshot, &thresholds, policy.min_idle_for_secs, now)
        {
            admission::Admission::Allow => {
                state.deferred_since = None;
                admission::Admission::Allow
            }
            admission::Admission::Defer => {
                let since = *state.deferred_since.get_or_insert(now);
                let waited_hours = (now.saturating_sub(since) / 3600) as u64;
                if policy.max_deferral_hours > 0 && waited_hours >= policy.max_deferral_hours {
                    if job.spec.force_safe {
                        tracing::warn!(
                            job = job.name(),
                            waited_hours,
                            "deferred past its cap; running it anyway"
                        );
                        state.deferred_since = None;
                        return admission::Admission::Allow;
                    }
                    tracing::warn!(
                        job = job.name(),
                        waited_hours,
                        "deferred past its cap, but running it now would be unsafe"
                    );
                }
                admission::Admission::Defer
            }
        }
    }

    /// Fire one periodic tick. Returns whether a run was submitted.
    async fn tick(&self, job: &Arc<RegisteredJob>, overlap: OverlapPolicy) -> bool {
        let now = chrono::Utc::now().timestamp();
        if self.admit(job, now) == admission::Admission::Defer {
            tracing::debug!(job = job.name(), "deferred: waiting for a quiet server");
            return false;
        }
        if overlap == OverlapPolicy::Skip && self.inner.store.count_active(job.key(), None) > 0 {
            // A warning rather than debug: a skipped tick is how a wedged run
            // hides, and the default log level would keep that invisible.
            tracing::warn!(
                job = job.name(),
                "skipping a tick: the previous run is still active"
            );
            return false;
        }
        // No summary: the run row already names the job from its slug, and the
        // job's own report fills the column in when it finishes.
        match self
            .submit_system(Origin::Schedule, job.key(), Params::Null, String::new())
            .await
        {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!(job = job.name(), error = %e, "could not submit a scheduled run");
                false
            }
        }
    }

    /// Run a long-lived background service: a loop with no owner, no progress
    /// and no terminal state. Deliberately not a job — nothing to poll and
    /// nothing to retry — so a run record would only add noise to the table.
    pub fn spawn_service<F, Fut>(&self, key: ServiceKey, task: F)
    where
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        self.inner
            .services
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .push(key);
        let token = self.shutdown_token().child_token();
        let watch = token.clone();
        tokio::spawn(async move {
            tracing::info!(service = key.as_str(), "service started");
            task(token).await;
            if watch.is_cancelled() {
                tracing::info!(service = key.as_str(), "service stopped");
            } else {
                // A listener has no terminal state to show on the task page: if
                // it returns before the shutdown asked it to, this warning is the
                // only sign that the feature went quiet.
                tracing::warn!(
                    service = key.as_str(),
                    "service stopped before the shutdown asked it to"
                );
            }
        });
    }

    /// Record that a job the catalog declares was not registered, and why. The
    /// setup pass calls this after [`TaskSystem::install`], which clears it.
    pub fn record_skipped(&self, task: SkippedTask) {
        self.inner
            .skipped
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .push(task);
    }

    /// Jobs and services this generation did not register, oldest decision first.
    pub fn skipped(&self) -> Vec<SkippedTask> {
        self.inner
            .skipped
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Long-lived services of the current generation.
    pub fn services(&self) -> Vec<ServiceKey> {
        self.inner
            .services
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The priority of a registered job, for the admin listing.
    pub fn priority_of(&self, key: JobKey) -> Option<Priority> {
        self.job(key).map(|job| job.spec.priority)
    }
}

/// Helpers for tests elsewhere in the crate that need a job context.
#[cfg(test)]
pub mod test_support {
    use super::*;

    /// A context whose run has already been asked to stop, for checking in.
    pub fn cancelled_context() -> context::JobContext {
        let store = RunStore::new(RunLimits::default());
        let run = JobRun::queued(
            JobKey::GarbageCollection,
            Origin::Schedule,
            Visibility::OwnerOrAdmin,
            None,
            Params::Null,
            "test",
            None,
            0,
        );
        let id = run.id.clone();
        store.insert(run).expect("the run is never oversized");
        let cancel = CancellationToken::new();
        cancel.cancel();
        let tick = context::LivenessTick::default();
        let sink = context::ProgressSink::new(store, id, std::time::Duration::ZERO, tick);
        context::JobContext::new(
            RunId::new(),
            JobKey::GarbageCollection,
            None,
            cancel,
            sink,
            context::BudgetSignal::full(),
            Some(ChunkPolicy {
                max_chunk_ms: 100,
                unit: "repository",
            }),
            None,
            crate::tasks::spec::SpikePolicy::Yield,
        )
    }
}

#[cfg(test)]
mod tests {
    use self::spec::{
        ChunkPolicy, Dedup, Durability, JobSpec, QuietPolicy, RetryPolicy, TimeoutPolicy, Trigger,
    };
    use super::*;

    fn test_system() -> Arc<TaskSystem> {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::Copy),
                Arc::new(|ctx, params| {
                    Box::pin(async move {
                        let names = params
                            .get("names")
                            .and_then(|v| v.as_array())
                            .map(|a| a.len() as u64)
                            .unwrap_or(0);
                        for i in 0..names {
                            ctx.checkpoint().await?;
                            ctx.report(i + 1, Some(names));
                        }
                        Ok(Outcome::success("copied", Some(names)))
                    })
                }),
            ))
            .unwrap();
        system
    }

    /// A task system with a real (in-memory) database behind its journal.
    async fn journal_system() -> (Arc<TaskSystem>, Arc<crate::repository::Repositories>) {
        use migration::MigratorTrait;
        let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
        migration::Migrator::up(&db, None).await.unwrap();
        let repos = Arc::new(crate::repository::Repositories::new_for_tests(Arc::new(db)));
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        system.set_journal(repos.job_run.clone());
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::Reindex),
                Arc::new(|ctx, _params| {
                    Box::pin(async move {
                        ctx.report(1, Some(1));
                        Ok(Outcome::success("indexed", Some(1)))
                    })
                }),
            ))
            .unwrap();
        (system, repos)
    }

    fn copy_params(names: &[&str]) -> Params {
        serde_json::json!({ "names": names, "repo_id": "r1" })
    }

    /// Two concurrent submissions of the same durable job must not both be admitted: the dedup
    /// key is what makes a per-repo reindex a single run, and a durable job writes its journal row
    /// between the old dedup check and the insert. `join!` polls the futures on one task, so the
    /// first one parks on that journal write and the second runs right past the check.
    #[tokio::test]
    async fn a_duplicate_durable_submit_is_refused() {
        let (system, _repos) = journal_system().await;
        let params = serde_json::json!({ "repo_id": "repo-1" });

        let (first, second) = tokio::join!(
            system.submit(JobKey::Reindex, Some(1), params.clone(), "reindex", None),
            system.submit(JobKey::Reindex, Some(1), params.clone(), "reindex", None),
        );

        assert_eq!(
            usize::from(first.is_ok()) + usize::from(second.is_ok()),
            1,
            "exactly one submit may be admitted: {first:?} / {second:?}"
        );
        assert_eq!(
            system.inner.store.count_active(JobKey::Reindex, None),
            1,
            "the store must hold exactly one active reindex"
        );
    }

    #[tokio::test]
    async fn submit_returns_an_id_that_can_be_polled() {
        let system = test_system();
        let id = system
            .submit(
                JobKey::Copy,
                Some(1),
                copy_params(&["a", "b"]),
                "Copy 2",
                Some(2),
            )
            .await
            .unwrap();

        let run = system.store().get(&id).expect("run is recorded");
        assert_eq!(run.owner, Some(1));
        assert_eq!(run.expected_total, Some(2));
        assert_eq!(run.summary, "Copy 2");

        for _ in 0..100 {
            let run = system.store().get(&id).unwrap();
            if run.state.is_terminal() {
                assert_eq!(run.state, JobState::Succeeded);
                assert_eq!(run.progress.message, "copied");
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("run did not finish");
    }

    #[tokio::test]
    async fn an_unregistered_job_cannot_be_submitted() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        assert!(matches!(
            system
                .submit(JobKey::Copy, Some(1), Params::Null, "x", None)
                .await,
            Err(AppError::Internal(_))
        ));
    }

    #[tokio::test]
    async fn a_duplicate_submission_is_refused_when_the_job_dedups() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        system
            .register(RegisteredJob::new(
                JobSpec {
                    dedup: Dedup::ByParams("repo_id"),
                    ..catalog::policy(JobKey::Reindex)
                },
                Arc::new(|_ctx, _params| {
                    Box::pin(async {
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        Ok(Outcome::ok())
                    })
                }),
            ))
            .unwrap();

        let params = serde_json::json!({"repo_id": "r1"});
        system
            .submit(JobKey::Reindex, Some(1), params.clone(), "reindex", None)
            .await
            .unwrap();
        assert!(matches!(
            system
                .submit(JobKey::Reindex, Some(1), params, "reindex", None)
                .await,
            Err(AppError::Conflict(_))
        ));
    }

    #[tokio::test]
    async fn the_per_user_active_cap_is_enforced() {
        let system = TaskSystem::new(
            TaskLimits {
                max_active_per_user: 2,
                ..TaskLimits::default()
            },
            CancellationToken::new(),
        );
        system
            .register(RegisteredJob::new(
                JobSpec {
                    max_concurrent: 10,
                    timeout: TimeoutPolicy::default(),
                    ..catalog::policy(JobKey::Copy)
                },
                Arc::new(|_ctx, _params| {
                    Box::pin(async {
                        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                        Ok(Outcome::ok())
                    })
                }),
            ))
            .unwrap();

        system
            .submit(JobKey::Copy, Some(1), copy_params(&["a"]), "a", None)
            .await
            .unwrap();
        system
            .submit(JobKey::Copy, Some(1), copy_params(&["b"]), "b", None)
            .await
            .unwrap();
        assert!(
            matches!(
                system
                    .submit(JobKey::Copy, Some(1), copy_params(&["c"]), "c", None)
                    .await,
                Err(AppError::TooManyRequests)
            ),
            "one user must not be able to take unlimited slots"
        );
        // A different user is unaffected: the cap is per user, not global.
        assert!(
            system
                .submit(JobKey::Copy, Some(2), copy_params(&["d"]), "d", None)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn cancel_is_refused_for_a_job_that_cannot_be_interrupted() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::Move),
                Arc::new(|_ctx, _params| {
                    Box::pin(async {
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                        Ok(Outcome::ok())
                    })
                }),
            ))
            .unwrap();
        let id = system
            .submit(JobKey::Move, Some(1), copy_params(&["a"]), "move", None)
            .await
            .unwrap();
        assert!(matches!(
            system.cancel(&id, Viewer::user(1)),
            Err(AppError::Conflict(_))
        ));
    }

    #[tokio::test]
    async fn cancel_stops_a_cancellable_job_and_reports_it_as_cancelled() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::Reindex),
                Arc::new(|ctx, _params| {
                    Box::pin(async move {
                        loop {
                            ctx.checkpoint().await?;
                            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                        }
                    })
                }),
            ))
            .unwrap();
        let id = system
            .submit(
                JobKey::Reindex,
                Some(1),
                copy_params(&["a"]),
                "reindex",
                None,
            )
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        system.cancel(&id, Viewer::user(1)).unwrap();

        for _ in 0..100 {
            let run = system.store().get(&id).unwrap();
            if run.state.is_terminal() {
                assert_eq!(run.state, JobState::Cancelled);
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("run did not stop");
    }

    #[tokio::test]
    async fn cancel_hides_a_run_owned_by_somebody_else() {
        let system = test_system();
        let id = system
            .submit(JobKey::Copy, Some(1), copy_params(&["a"]), "a", None)
            .await
            .unwrap();
        assert!(matches!(
            system.cancel(&id, Viewer::user(2)),
            Err(AppError::NotFound(_))
        ));
    }

    /// A run must not become unknown across an in-place restart: the client
    /// polling it would get a 404.
    #[tokio::test]
    async fn drain_records_an_interrupted_run_instead_of_losing_it() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::Move),
                Arc::new(|ctx, _params| {
                    Box::pin(async move {
                        // Ignores cancellation: what a generation boundary must
                        // record rather than forget.
                        ctx.sleep(std::time::Duration::from_secs(3600)).await.ok();
                        Ok(Outcome::ok())
                    })
                }),
            ))
            .unwrap();
        let id = system
            .submit(JobKey::Move, Some(1), copy_params(&["a"]), "move", None)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        system.drain(std::time::Duration::from_millis(50)).await;

        let run = system.store().get(&id).expect("the run must still exist");
        assert_eq!(run.state, JobState::Interrupted);
        assert!(run.finished_at.is_some());
    }

    #[tokio::test]
    async fn drain_cancels_what_can_be_interrupted() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::Reindex),
                Arc::new(|ctx, _params| {
                    Box::pin(async move {
                        loop {
                            ctx.checkpoint().await?;
                            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                        }
                    })
                }),
            ))
            .unwrap();
        let id = system
            .submit(
                JobKey::Reindex,
                Some(1),
                copy_params(&["a"]),
                "reindex",
                None,
            )
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        system.drain(std::time::Duration::from_millis(200)).await;

        let run = system.store().get(&id).unwrap();
        assert_eq!(
            run.state,
            JobState::Cancelled,
            "an interruptible run is stopped cleanly, not marked interrupted"
        );
    }

    #[tokio::test]
    async fn drain_is_a_no_op_with_nothing_running() {
        let system = test_system();
        system.drain(std::time::Duration::from_millis(10)).await;
        assert!(system.store().get(&RunId::from_client("x")).is_none());
    }

    #[tokio::test]
    async fn submitting_a_job_whose_params_exceed_the_budget_is_refused() {
        let system = TaskSystem::new(
            TaskLimits {
                runs: RunLimits {
                    max_retained: 0,
                    max_retained_bytes: 1,
                    terminal_ttl_secs: 3600,
                },
                ..TaskLimits::default()
            },
            CancellationToken::new(),
        );
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::Copy),
                Arc::new(|_ctx, _params| Box::pin(async { Ok(Outcome::ok()) })),
            ))
            .unwrap();
        assert!(matches!(
            system
                .submit(JobKey::Copy, Some(1), copy_params(&["a"]), "a", None)
                .await,
            Err(AppError::TooManyRequests)
        ));
    }

    #[tokio::test]
    async fn the_global_active_cap_is_enforced() {
        let system = TaskSystem::new(
            TaskLimits {
                max_active_total: 1,
                max_active_per_user: 0,
                ..TaskLimits::default()
            },
            CancellationToken::new(),
        );
        system
            .register(RegisteredJob::new(
                JobSpec {
                    max_concurrent: 10,
                    ..catalog::policy(JobKey::Copy)
                },
                Arc::new(|_ctx, _params| {
                    Box::pin(async {
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        Ok(Outcome::ok())
                    })
                }),
            ))
            .unwrap();
        system
            .submit(JobKey::Copy, Some(1), copy_params(&["a"]), "a", None)
            .await
            .unwrap();
        assert!(matches!(
            system
                .submit(JobKey::Copy, Some(2), copy_params(&["b"]), "b", None)
                .await,
            Err(AppError::TooManyRequests)
        ));
    }

    /// A running job parks while the server is busy and resumes when it is not.
    #[tokio::test]
    async fn a_running_job_yields_while_the_server_is_busy() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        system
            .register(RegisteredJob::new(
                JobSpec {
                    chunkable: Some(ChunkPolicy {
                        max_chunk_ms: 100,
                        unit: "unit",
                    }),
                    ..catalog::policy(JobKey::Reindex)
                },
                Arc::new(|ctx, _params| {
                    Box::pin(async move {
                        for i in 0..5 {
                            ctx.checkpoint().await?;
                            ctx.report(i + 1, Some(5));
                        }
                        Ok(Outcome::success("done", Some(5)))
                    })
                }),
            ))
            .unwrap();
        // Enabled with thresholds that a single in-flight request exceeds.
        system.configure_load(true, 1);
        system.set_load_thresholds(crate::tasks::admission::LoadThresholds {
            max_inflight_requests: 0,
            max_db_utilization: 1.0,
            max_worker_busy_pct: 100,
        });
        // No sampler runs in a unit test; a fresh sample keeps the parked job's
        // calm check meaningful.
        system.load().mark_sampled(chrono::Utc::now().timestamp());

        let busy = system.load().request_guard();
        let id = system
            .submit(JobKey::Reindex, None, copy_params(&["a"]), "busy", None)
            .await
            .unwrap();

        let mut parked = false;
        for _ in 0..200 {
            match system.store().get(&id).unwrap().state {
                JobState::Yielded => {
                    parked = true;
                    break;
                }
                state if state.is_terminal() => panic!("the job finished while busy: {state:?}"),
                _ => tokio::time::sleep(std::time::Duration::from_millis(5)).await,
            }
        }
        assert!(parked, "a busy server must park the job");

        drop(busy);
        for _ in 0..400 {
            let state = system.store().get(&id).unwrap().state;
            if state.is_terminal() {
                assert_eq!(state, JobState::Succeeded);
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("the job did not resume");
    }

    /// With load awareness off, the same job never parks.
    #[tokio::test]
    async fn a_job_does_not_park_when_load_awareness_is_off() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        system
            .register(RegisteredJob::new(
                JobSpec {
                    chunkable: Some(ChunkPolicy {
                        max_chunk_ms: 100,
                        unit: "unit",
                    }),
                    ..catalog::policy(JobKey::Reindex)
                },
                Arc::new(|ctx, _params| {
                    Box::pin(async move {
                        for i in 0..5 {
                            ctx.checkpoint().await?;
                            ctx.report(i + 1, Some(5));
                        }
                        Ok(Outcome::success("done", Some(5)))
                    })
                }),
            ))
            .unwrap();
        system.configure_load(false, 1);
        let _busy = (0..50)
            .map(|_| system.load().request_guard())
            .collect::<Vec<_>>();

        let id = system
            .submit(JobKey::Reindex, None, copy_params(&["a"]), "unaware", None)
            .await
            .unwrap();
        for _ in 0..400 {
            let state = system.store().get(&id).unwrap().state;
            if state.is_terminal() {
                assert_eq!(state, JobState::Succeeded);
                return;
            }
            assert_ne!(state, JobState::Yielded, "the switch is off");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("the job did not finish");
    }

    /// A deferrable job waits for a quiet server; the starvation valve lets it through.
    #[tokio::test]
    async fn a_deferrable_job_waits_for_a_quiet_server() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        let gc = RegisteredJob::new(
            catalog::policy(JobKey::GarbageCollection),
            Arc::new(|_ctx, _params| Box::pin(async { Ok(Outcome::ok()) })),
        );
        // Load awareness is off, so nothing waits however busy the server is.
        let now = 1_000_000;
        let _busy = (0..50)
            .map(|_| system.load().request_guard())
            .collect::<Vec<_>>();
        assert_eq!(system.admit(&gc, now), admission::Admission::Allow);

        system.configure_load(true, 1);
        // GC waits 60s of calm by its own policy, and the sampler has never
        // run, so the sample is stale and nothing starts.
        assert_eq!(system.admit(&gc, now), admission::Admission::Defer);
        drop(_busy);
        system.load().mark_sampled(now);
        assert_eq!(system.admit(&gc, now), admission::Admission::Defer);
        assert_eq!(
            system.admit(&gc, now + 30),
            admission::Admission::Defer,
            "the dwell has not elapsed"
        );
        // The sampler would have refreshed by now.
        system.load().mark_sampled(now + 60);
        assert_eq!(
            system.admit(&gc, now + 60),
            admission::Admission::Allow,
            "after the dwell the job may start"
        );
    }

    /// A stopped sampler must not read as a quiet server.
    #[tokio::test]
    async fn a_stale_sample_defers_a_job() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        let gc = RegisteredJob::new(
            catalog::policy(JobKey::GarbageCollection),
            Arc::new(|_ctx, _params| Box::pin(async { Ok(Outcome::ok()) })),
        );
        system.configure_load(true, 1);
        let now = 1_000_000;
        system.load().mark_sampled(now);
        let late = now + 3600;
        assert_eq!(
            system.admit(&gc, late),
            admission::Admission::Defer,
            "an hour-old sample says nothing about load now"
        );
    }

    /// The starvation valve: a permanently busy server must not defer GC forever.
    #[tokio::test]
    async fn the_starvation_valve_respects_force_safe() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        let gc = RegisteredJob::new(
            catalog::policy(JobKey::GarbageCollection),
            Arc::new(|_ctx, _params| Box::pin(async { Ok(Outcome::ok()) })),
        );
        system.configure_load(true, 1);
        system.set_load_thresholds(admission::LoadThresholds {
            max_inflight_requests: 0,
            max_db_utilization: 0.0,
            max_worker_busy_pct: 0,
        });

        let busy = system.load().request_guard();
        let now = 1_000_000;
        system.load().mark_sampled(now);
        assert_eq!(system.admit(&gc, now), admission::Admission::Defer);

        // Past the cap, but GC's forced execution is not safe, so it still waits.
        let past_cap = now + 25 * 3600;
        system.load().mark_sampled(past_cap);
        assert!(!gc.spec.force_safe);
        assert_eq!(system.admit(&gc, past_cap), admission::Admission::Defer);
        assert_eq!(
            system.deferred_since(JobKey::GarbageCollection),
            Some(now),
            "the wait is visible to the administrator"
        );

        // A job whose forced execution is safe does go through.
        let mut spec = catalog::policy(JobKey::GarbageCollection);
        spec.force_safe = true;
        let safe = RegisteredJob::new(
            spec,
            Arc::new(|_ctx, _params| Box::pin(async { Ok(Outcome::ok()) })),
        );
        assert_eq!(system.admit(&safe, past_cap), admission::Admission::Allow);
        drop(busy);
    }

    /// A job that cannot be interrupted is never handed a gate, which is why the
    /// catalog refuses a quiet policy on it outright.
    #[test]
    fn a_job_without_a_checkpoint_gets_no_gate() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        let copy = RegisteredJob::new(
            catalog::policy(JobKey::Copy),
            Arc::new(|_ctx, _params| Box::pin(async { Ok(Outcome::ok()) })),
        );
        assert!(system.yield_gate(&copy).is_none());

        let gc = RegisteredJob::new(
            catalog::policy(JobKey::GarbageCollection),
            Arc::new(|_ctx, _params| Box::pin(async { Ok(Outcome::ok()) })),
        );
        assert!(system.yield_gate(&gc).is_some());
    }

    /// A finished audited run leaves a row, so a crash is visible rather than
    /// silent. The job is a housekeeping pass: `Audit`, not `Durable`.
    #[tokio::test]
    async fn an_audited_run_is_recorded_in_the_journal() {
        let (system, repos) = journal_system().await;
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::GarbageCollection),
                Arc::new(|_ctx, _params| {
                    Box::pin(async {
                        Ok(Outcome::success("removed 3 unreferenced blocks", Some(3)))
                    })
                }),
            ))
            .unwrap();
        let id = system
            .submit(
                JobKey::GarbageCollection,
                Some(1),
                Params::Null,
                "share link cleanup",
                None,
            )
            .await
            .unwrap();
        for _ in 0..200 {
            if system.store().get(&id).unwrap().state.is_terminal() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        // The journal write happens after the terminal transition.
        let mut rows = Vec::new();
        for _ in 0..200 {
            rows = repos.job_run.recent(10).await.unwrap();
            if !rows.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(rows.len(), 1, "one finished run is recorded");
        let row = &rows[0];
        assert_eq!(row.kind, "gc");
        assert_eq!(row.phase, "succeeded");
        assert_eq!(row.owner, Some(1));
        assert!(row.finished_at.is_some());
        assert!(row.lease_until.is_none(), "a finished run holds no lease");
        assert!(row.params.is_none(), "the input is dropped once it is over");
        // The record says what the job reported, not what its submitter called it.
        assert_eq!(row.summary, "removed 3 unreferenced blocks");
        assert_eq!(row.processed, Some(3));
    }

    /// A run that failed before it could report anything keeps the submitter's summary.
    #[tokio::test]
    async fn a_failed_run_keeps_the_submitters_summary() {
        let (system, repos) = journal_system().await;
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::GarbageCollection),
                Arc::new(|_ctx, _params| {
                    Box::pin(async {
                        Err(JobFailure::App(AppError::Internal(
                            "the database is locked".into(),
                        )))
                    })
                }),
            ))
            .unwrap();
        let id = system
            .submit(
                JobKey::GarbageCollection,
                Some(1),
                Params::Null,
                "share link cleanup",
                None,
            )
            .await
            .unwrap();
        for _ in 0..200 {
            if system.store().get(&id).unwrap().state.is_terminal() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let mut rows = Vec::new();
        for _ in 0..200 {
            rows = repos.job_run.recent(10).await.unwrap();
            if !rows.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].phase, "failed");
        assert_eq!(rows[0].summary, "share link cleanup");
        assert!(
            rows[0]
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("locked")
        );
    }

    /// A `Notable` job, as the catalog declares it, reporting `outcome` when it runs.
    fn notable_job(outcome: Outcome) -> RegisteredJob {
        RegisteredJob::new(
            catalog::policy(JobKey::PasswordCacheCleanup),
            Arc::new(move |_ctx, _params| {
                let outcome = outcome.clone();
                Box::pin(async move { Ok(outcome) })
            }),
        )
    }

    /// Wait until the password-cache cleanup run has finished.
    async fn settle(system: &Arc<TaskSystem>) {
        for _ in 0..400 {
            if system
                .stats(JobKey::PasswordCacheCleanup)
                .last_state
                .is_some()
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("the run never finished");
    }

    /// An idle tick is counted, then gone from the run table and the journal, so a
    /// frequent pass cannot bury the runs that did something.
    #[tokio::test]
    async fn an_idle_tick_leaves_no_run_record() {
        let (system, repos) = journal_system().await;
        system
            .register(notable_job(Outcome::idle(
                "no expired password cache entry",
            )))
            .unwrap();

        let id = system
            .submit_system(
                Origin::Schedule,
                JobKey::PasswordCacheCleanup,
                Params::Null,
                String::new(),
            )
            .await
            .unwrap();
        settle(&system).await;

        // The discard runs after the stats are folded in, so wait for the run
        // to leave the table rather than guessing at the order.
        for _ in 0..400 {
            if system.store().get(&id).is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            system.store().get(&id).is_none(),
            "an idle tick is not kept in memory"
        );
        assert!(
            repos.job_run.recent(10).await.unwrap().is_empty(),
            "and it leaves no journal row"
        );

        // What it does not lose is the count: the page must say the job is ticking.
        let stats = system.stats(JobKey::PasswordCacheCleanup);
        assert_eq!(stats.run_count, 1);
        assert_eq!(stats.success_count, 1);
        assert!(stats.last_run_at.is_some());
        assert_eq!(
            stats.last_success_message,
            "no expired password cache entry"
        );
    }

    /// The same idle run, asked for by hand, is the answer to the press and is recorded.
    #[tokio::test]
    async fn an_idle_run_somebody_asked_for_is_recorded() {
        let (system, repos) = journal_system().await;
        system
            .register(notable_job(Outcome::idle(
                "no expired password cache entry",
            )))
            .unwrap();

        let id = system
            .submit_system(
                Origin::Operator,
                JobKey::PasswordCacheCleanup,
                Params::Null,
                String::new(),
            )
            .await
            .unwrap();
        settle(&system).await;

        let mut rows = Vec::new();
        for _ in 0..400 {
            rows = repos.job_run.recent(10).await.unwrap();
            if !rows.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(rows.len(), 1, "a run somebody asked for is recorded");
        assert_eq!(rows[0].kind, "password-cache-cleanup");
        assert_eq!(rows[0].phase, "succeeded");
        assert_eq!(rows[0].summary, "no expired password cache entry");
        assert!(rows[0].params.is_none(), "nothing needs its input");
        assert!(rows[0].lease_until.is_none());
        assert!(
            system.store().get(&id).is_some(),
            "and it stays readable in memory"
        );
    }

    /// A notable job that did work, and one that failed, are both recorded.
    #[tokio::test]
    async fn a_notable_run_is_recorded_when_it_did_work_or_failed() {
        let (system, repos) = journal_system().await;
        system
            .register(notable_job(Outcome::success(
                "evicted 3 expired password cache entries",
                Some(3),
            )))
            .unwrap();
        system
            .submit_system(
                Origin::Schedule,
                JobKey::PasswordCacheCleanup,
                Params::Null,
                String::new(),
            )
            .await
            .unwrap();
        settle(&system).await;
        let rows = repos.job_run.recent(10).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].phase, "succeeded");
        assert_eq!(rows[0].summary, "evicted 3 expired password cache entries");
        assert_eq!(rows[0].processed, Some(3));
        assert_eq!(rows[0].attempt, 1);

        // A second system, so the failing run stands alone.
        let (system, repos) = journal_system().await;
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::PasswordCacheCleanup),
                Arc::new(|_ctx, _params| {
                    Box::pin(async {
                        Err(JobFailure::App(AppError::Internal(
                            "the cache is locked".into(),
                        )))
                    })
                }),
            ))
            .unwrap();
        system
            .submit_system(
                Origin::Schedule,
                JobKey::PasswordCacheCleanup,
                Params::Null,
                String::new(),
            )
            .await
            .unwrap();
        settle(&system).await;
        let rows = repos.job_run.recent(10).await.unwrap();
        assert_eq!(rows.len(), 1, "a failure is never silent");
        assert_eq!(rows[0].phase, "failed");
        assert!(
            rows[0]
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("locked")
        );
        assert!(rows[0].summary.is_empty(), "the error is the account");
    }

    /// A restart empties the counters but not the journal, so verdicts are read back.
    #[tokio::test]
    async fn a_restart_reads_the_last_verdicts_back() {
        let (_, repos) = journal_system().await;
        let now = chrono::Utc::now().timestamp();
        for (id, kind, phase, summary, error, finished_at) in [
            (
                "gc-run",
                "gc",
                "succeeded",
                "removed 3 unreferenced blocks",
                None,
                now,
            ),
            (
                "reindex-run",
                "reindex",
                "failed",
                "",
                Some("the index is corrupt"),
                now - 10,
            ),
            // A job this build no longer has: history, not a verdict.
            ("old-run", "share-link-cleanup", "succeeded", "", None, now),
        ] {
            repos
                .job_run
                .record_finished(crate::repository::job_run::FinishedJobRun {
                    id: id.to_string(),
                    kind: kind.to_string(),
                    owner: None,
                    phase: phase.to_string(),
                    summary: summary.to_string(),
                    error: error.map(str::to_string),
                    processed: None,
                    attempt: 1,
                    created_at: finished_at - 5,
                    started_at: Some(finished_at - 5),
                    finished_at,
                })
                .await
                .unwrap();
        }

        // A fresh process, with a journal behind it.
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        system.set_journal(repos.job_run.clone());
        system.seed_stats_from_journal().await;

        let gc = system.stats(JobKey::GarbageCollection);
        assert_eq!(gc.last_run_at, Some(now));
        assert_eq!(gc.last_state, Some(JobState::Succeeded));
        assert_eq!(gc.last_success_message, "removed 3 unreferenced blocks");
        assert_eq!(gc.run_count, 0, "the counts are this process's own");

        let reindex = system.stats(JobKey::Reindex);
        assert_eq!(
            reindex.last_state,
            Some(JobState::Failed("the index is corrupt".to_string()))
        );
        assert_eq!(reindex.last_error_message, "the index is corrupt");

        // Nothing ran in this process, so nothing is overwritten by the seed:
        // a run that has already been recorded here is the newer truth.
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::GarbageCollection),
                Arc::new(|_ctx, _params| {
                    Box::pin(async { Ok(Outcome::success("removed nothing", None)) })
                }),
            ))
            .unwrap();
        system
            .submit(JobKey::GarbageCollection, None, Params::Null, "gc", None)
            .await
            .unwrap();
        // The counters, not the last state: the seed has already given this job
        // a last state, so waiting for one would wait for nothing.
        for _ in 0..400 {
            if system.stats(JobKey::GarbageCollection).run_count == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(system.stats(JobKey::GarbageCollection).run_count, 1);
        system.seed_stats_from_journal().await;
        assert_eq!(
            system.stats(JobKey::GarbageCollection).last_success_message,
            "removed nothing",
            "a run this process recorded is not replaced by an older one"
        );
    }

    /// A destructive job is never journalled, so a crash can never repeat it.
    #[tokio::test]
    async fn a_memory_only_run_is_never_journalled() {
        let (system, repos) = journal_system().await;
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::Move),
                Arc::new(|_ctx, _params| Box::pin(async { Ok(Outcome::ok()) })),
            ))
            .unwrap();
        let id = system
            .submit(JobKey::Move, Some(1), copy_params(&["a"]), "move", None)
            .await
            .unwrap();
        for _ in 0..200 {
            if system.store().get(&id).unwrap().state.is_terminal() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            repos.job_run.recent(10).await.unwrap().is_empty(),
            "copy and move are not recorded at all"
        );
        assert!(
            repos
                .job_run
                .recoverable(i64::MAX, 10)
                .await
                .unwrap()
                .is_empty(),
            "and never recovered"
        );
    }

    /// A crash inside the lease window leaves a lease that has not expired. A
    /// starting process is the only executor, so recovery must not wait it out.
    #[tokio::test]
    async fn a_durable_run_with_an_unexpired_lease_is_recovered() {
        let (system, repos) = journal_system().await;
        repos
            .job_run
            .enqueue(
                crate::repository::job_run::NewJobRun {
                    id: "leased-run".to_string(),
                    kind: "reindex".to_string(),
                    owner: Some(7),
                    summary: "Reindex \"r1\"".to_string(),
                    params: Some(serde_json::json!({"repo_id": "r1"}).to_string()),
                    created_at: 0,
                },
                -1,
            )
            .await
            .unwrap();
        // A lease the dead process took seconds before it crashed.
        let live_lease = chrono::Utc::now().timestamp() + 300;
        repos
            .job_run
            .mark_running("leased-run", 1, 0, live_lease)
            .await
            .unwrap();
        assert!(
            repos
                .job_run
                .recoverable(chrono::Utc::now().timestamp(), 10)
                .await
                .unwrap()
                .is_empty(),
            "the live lease is what hides the row from a normal recovery scan"
        );

        system.recover().await;

        let mut replayed = false;
        for _ in 0..200 {
            let recent = repos.job_run.recent(10).await.unwrap();
            if recent.iter().any(|row| row.id != "leased-run") {
                replayed = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            replayed,
            "a run inside its lease window must still be recovered after a crash"
        );
    }

    /// An audited run the process never finished is closed, never replayed.
    #[tokio::test]
    async fn an_unfinished_audited_run_is_closed_rather_than_replayed() {
        let (system, repos) = journal_system().await;
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::GarbageCollection),
                Arc::new(|_ctx, _params| Box::pin(async { Ok(Outcome::ok()) })),
            ))
            .unwrap();
        repos
            .job_run
            .enqueue(
                crate::repository::job_run::NewJobRun {
                    id: "crashed-audit".to_string(),
                    kind: "gc".to_string(),
                    owner: Some(7),
                    summary: String::new(),
                    params: Some(Params::Null.to_string()),
                    created_at: 0,
                },
                -1,
            )
            .await
            .unwrap();

        system.recover().await;

        let rows = repos.job_run.recent(10).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].phase, "interrupted");
        assert_eq!(
            rows[0].error.as_deref(),
            Some("this job is not safe to replay")
        );
    }

    /// A durable run whose process died is replayed; the abandoned attempt is recorded.
    #[tokio::test]
    async fn a_durable_run_is_recovered_after_a_crash() {
        let (system, repos) = journal_system().await;
        // A run left behind by a process that never finished it, with its lease
        // long expired.
        repos
            .job_run
            .enqueue(
                crate::repository::job_run::NewJobRun {
                    id: "crashed-run".to_string(),
                    kind: "reindex".to_string(),
                    owner: Some(7),
                    summary: "Reindex \"r1\"".to_string(),
                    params: Some(serde_json::json!({"repo_id": "r1"}).to_string()),
                    created_at: 0,
                },
                -1,
            )
            .await
            .unwrap();

        system.recover().await;

        let mut recovered: Vec<crate::repository::job_run::NewJobRun> = Vec::new();
        for _ in 0..200 {
            recovered = repos
                .job_run
                .recent(10)
                .await
                .unwrap()
                .into_iter()
                .filter(|row| row.id != "crashed-run")
                .map(|row| crate::repository::job_run::NewJobRun {
                    id: row.id,
                    kind: row.kind,
                    owner: row.owner,
                    summary: row.summary,
                    params: row.params,
                    created_at: row.created_at,
                })
                .collect();
            if !recovered.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(recovered.len(), 1, "the run was replayed once");
        assert_eq!(recovered[0].owner, Some(7), "ownership survives recovery");
        assert!(
            recovered[0].params.is_none(),
            "the finished replay drops its input"
        );

        // The abandoned attempt is closed, so it is not replayed again.
        assert!(
            repos
                .job_run
                .recoverable(i64::MAX, 10)
                .await
                .unwrap()
                .is_empty(),
            "the interrupted attempt is not pending work any more"
        );
    }

    /// A row whose job is gone, or that is not safe to replay, is closed.
    #[tokio::test]
    async fn recovery_closes_a_row_it_cannot_replay() {
        let (system, repos) = journal_system().await;
        for (id, kind) in [("gone", "no-such-job"), ("unsafe", "move")] {
            repos
                .job_run
                .enqueue(
                    crate::repository::job_run::NewJobRun {
                        id: id.to_string(),
                        kind: kind.to_string(),
                        owner: None,
                        summary: String::new(),
                        params: None,
                        created_at: 0,
                    },
                    -1,
                )
                .await
                .unwrap();
        }

        system.recover().await;

        let rows = repos.job_run.recent(10).await.unwrap();
        assert_eq!(rows.len(), 2);
        for row in &rows {
            assert_eq!(row.phase, "interrupted", "{} was closed", row.id);
            assert!(row.finished_at.is_some());
        }
    }

    #[test]
    fn registering_a_duplicate_is_refused() {
        let system = test_system();
        let again = RegisteredJob::new(
            catalog::policy(JobKey::Copy),
            Arc::new(|_ctx, _params| Box::pin(async { Ok(Outcome::ok()) })),
        );
        assert!(matches!(
            system.register(again),
            Err(RegistryError::Duplicate(JobKey::Copy))
        ));
    }

    #[test]
    fn jobs_are_listed_in_registration_order() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::Reindex),
                Arc::new(|_ctx, _params| Box::pin(async { Ok(Outcome::ok()) })),
            ))
            .unwrap();
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::Copy),
                Arc::new(|_ctx, _params| Box::pin(async { Ok(Outcome::ok()) })),
            ))
            .unwrap();
        let keys: Vec<JobKey> = system.jobs().iter().map(|j| j.key()).collect();
        assert_eq!(keys, vec![JobKey::Reindex, JobKey::Copy]);
        assert_eq!(
            system.priority_of(JobKey::Copy),
            Some(Priority::Interactive)
        );
    }

    /// A body that has already returned leaves no handle behind, and the
    /// periodic sweeper reaps one that ended without running its own cleanup.
    #[tokio::test]
    async fn a_finished_body_leaves_no_handle_behind() {
        let system = test_system();
        let id = system
            .submit(JobKey::Copy, Some(1), copy_params(&[]), "copy", None)
            .await
            .unwrap();
        for _ in 0..200 {
            if system
                .store()
                .get(&id)
                .is_some_and(|run| run.state.is_terminal())
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            !system
                .inner
                .bodies
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(&id),
            "the completed run must not keep its handle"
        );

        let handle = tokio::spawn(async {});
        while !handle.is_finished() {
            tokio::task::yield_now().await;
        }
        system
            .inner
            .bodies
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(RunId::from_client("finished"), handle);
        system.sweep();
        assert!(
            system
                .inner
                .bodies
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty(),
            "a finished body's handle is reaped by the sweeper"
        );
    }

    /// The sampler opens a deferrable job's calm window before its first tick,
    /// so a daily pass does not spend a day waiting for a second observation.
    #[tokio::test]
    async fn the_sampler_opens_the_calm_window_before_the_first_tick() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::GarbageCollection),
                Arc::new(|_ctx, _params| Box::pin(async { Ok(Outcome::ok()) })),
            ))
            .unwrap();
        system.configure_load(true, 1);
        assert!(
            !system
                .inner
                .quiet
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&JobKey::GarbageCollection)
                .is_some_and(|state| state.tracker.is_open()),
            "a job starts with no calm window"
        );
        system.sample_load();
        assert!(
            system
                .inner
                .quiet
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&JobKey::GarbageCollection)
                .is_some_and(|state| state.tracker.is_open()),
            "the sample opens the window"
        );
    }

    /// The freshness window follows the configured interval: a sampler set to
    /// run every two minutes cannot be judged by a fixed 30-second window.
    #[test]
    fn sample_freshness_follows_the_configured_interval() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        assert_eq!(system.sample_max_age(), std::time::Duration::from_secs(30));
        system.configure_load(true, 60);
        assert_eq!(system.sample_max_age(), std::time::Duration::from_secs(180));
        system.configure_load(true, 1);
        assert_eq!(system.sample_max_age(), std::time::Duration::from_secs(30));
    }

    /// Worker occupancy is the busy share of the sample window, not the
    /// process-lifetime average the runtime counter holds.
    #[test]
    fn worker_occupancy_is_the_share_of_its_window() {
        let second = std::time::Duration::from_secs(1);
        assert_eq!(busy_percent(second, 0, 1), 0);
        assert_eq!(busy_percent(second, 1_000_000_000, 1), 100);
        assert_eq!(
            busy_percent(second, 500_000_000, 2),
            25,
            "half of one worker's capacity out of two"
        );
        assert_eq!(busy_percent(std::time::Duration::ZERO, 5, 1), 0);
    }

    /// A `ChunkPolicy` on the registered job reaches the context.
    #[test]
    fn the_chunk_policy_reaches_the_context() {
        let system = TaskSystem::new(TaskLimits::default(), CancellationToken::new());
        system
            .register(RegisteredJob::new(
                JobSpec {
                    chunkable: Some(ChunkPolicy {
                        max_chunk_ms: 250,
                        unit: "repo",
                    }),
                    priority: Priority::Background,
                    quiet: Some(QuietPolicy {
                        min_idle_for_secs: 1,
                        max_deferral_hours: 1,
                    }),
                    idempotent: true,
                    retry: RetryPolicy::Never,
                    durability: Durability::Memory,
                    trigger: Trigger::Manual,
                    ..catalog::policy(JobKey::GarbageCollection)
                },
                Arc::new(|_ctx, _params| Box::pin(async { Ok(Outcome::ok()) })),
            ))
            .unwrap();
        let spec = system.job(JobKey::GarbageCollection).unwrap();
        assert_eq!(spec.spec.chunkable.unwrap().max_chunk_ms, 250);
    }

    /// A failures-only job leaves no record of a successful batch, but keeps the
    /// failure: it is the only evidence that some input was left out.
    #[tokio::test]
    async fn a_failures_only_job_keeps_the_failure_and_not_the_success() {
        let (system, repos) = journal_system().await;
        system
            .register(RegisteredJob::new(
                catalog::policy(JobKey::IndexFiles),
                Arc::new(|_ctx, params: Params| {
                    let fails = params
                        .get("fail")
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false);
                    Box::pin(async move {
                        if fails {
                            Err(JobFailure::App(base::error::AppError::Internal(
                                "the extractor failed".into(),
                            )))
                        } else {
                            Ok(Outcome::success("indexed 3 files", Some(3)))
                        }
                    })
                }),
            ))
            .unwrap();

        async fn wait_finished(system: &Arc<TaskSystem>) {
            for _ in 0..400 {
                if system.stats(JobKey::IndexFiles).last_state.is_some() {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            panic!("the run never finished");
        }

        system
            .submit_system(
                Origin::Schedule,
                JobKey::IndexFiles,
                serde_json::json!({"repo_id": "r1", "files": []}),
                String::new(),
            )
            .await
            .unwrap();
        wait_finished(&system).await;
        for _ in 0..200 {
            if repos.job_run.recent(10).await.unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            repos.job_run.recent(10).await.unwrap().is_empty(),
            "a successful batch is not history"
        );

        system
            .submit_system(
                Origin::Schedule,
                JobKey::IndexFiles,
                serde_json::json!({"repo_id": "r1", "files": [], "fail": true}),
                String::new(),
            )
            .await
            .unwrap();
        wait_finished(&system).await;
        let mut rows = Vec::new();
        for _ in 0..400 {
            rows = repos.job_run.recent(10).await.unwrap();
            if !rows.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(rows.len(), 1, "a failed batch is recorded");
        assert_eq!(rows[0].phase, "failed");
        assert!(
            rows[0]
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("extractor failed")
        );
    }
}
