//! Driving one run to a terminal state: the only place the state machine is
//! written, so a handler cannot leave a run stuck and cannot leak a concurrency
//! slot — the permit lives in a task this module owns and is released whatever
//! the body does, including panicking.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt;
use tokio_util::sync::CancellationToken;

use super::context::{BudgetSignal, JobContext, LivenessTick, ProgressSink};
use super::registry::RegisteredJob;
use super::run::{JobFailure, JobRun, JobState, Outcome, Params, RunId};
use super::spec::TimeoutPolicy;
use super::store::RunStore;

/// How often progress writes are coalesced for one run.
const PROGRESS_THROTTLE: Duration = Duration::from_secs(1);

/// The report of a run that recorded its irreversible result and was then
/// stopped by supervision: the change is in place, only its bookkeeping is not.
const COMMITTED_MESSAGE: &str = "the change was committed before the run was stopped";

#[derive(Debug)]
pub struct RunReport {
    pub state: JobState,
    pub outcome: Option<Outcome>,
    pub attempts: u32,
    /// When the first attempt started, as the store recorded it.
    pub started_at: Option<i64>,
    /// When the run reached its terminal state, as the store recorded it.
    pub finished_at: Option<i64>,
}

/// Drive `run`'s body to completion, writing every state transition. `cancel` is
/// the run's own token; the caller keeps a handle so it can ask the run to stop.
pub async fn execute(
    job: &RegisteredJob,
    run: &JobRun,
    params: Arc<Params>,
    store: &RunStore,
    cancel: CancellationToken,
    gate: Option<super::admission::YieldGate>,
) -> RunReport {
    let spec = &job.spec;
    let tick = LivenessTick::default();
    let sink = ProgressSink::new(
        store.clone(),
        run.id.clone(),
        PROGRESS_THROTTLE,
        tick.clone(),
    );
    let spike = spec.spike;
    let ctx = JobContext::new(
        run.id.clone(),
        spec.key,
        run.owner,
        cancel,
        sink,
        BudgetSignal::full(),
        spec.chunkable,
        gate,
        spike,
    );

    let mut attempt = 1u32;
    let attempts_allowed = spec.retry.attempts().max(1);
    // The hard ceiling covers the whole run, retries included: a timeout that
    // restarted per attempt would let a retrying job run for
    // attempts × max_total.
    let total_deadline = spec
        .timeout
        .max_total_secs
        .map(|secs| tokio::time::Instant::now() + Duration::from_secs(secs));

    loop {
        let started_at = mark_running(store, run, attempt);
        match attempt_once(
            job,
            &ctx,
            params.clone(),
            &tick,
            store,
            &run.id,
            total_deadline,
        )
        .await
        {
            Ok(outcome) => {
                let finished_at =
                    mark_terminal(store, run, JobState::Succeeded, Some(outcome.clone()));
                return RunReport {
                    state: JobState::Succeeded,
                    outcome: Some(outcome),
                    attempts: attempt,
                    started_at: Some(started_at),
                    finished_at: Some(finished_at),
                };
            }
            // The body recorded that its irreversible result landed. Whatever
            // stopped it afterwards can only have interrupted bookkeeping, so a
            // failure verdict would contradict the data already stored.
            Err(_) if committed(store, &run.id) => {
                return committed_report(store, run, attempt, started_at);
            }
            // A cancel or timeout is terminal: a retry would ignore the caller or repeat the stall.
            Err(JobFailure::Cancelled) => {
                let finished_at = mark_terminal(store, run, JobState::Cancelled, None);
                return RunReport {
                    state: JobState::Cancelled,
                    outcome: None,
                    attempts: attempt,
                    started_at: Some(started_at),
                    finished_at: Some(finished_at),
                };
            }
            Err(JobFailure::TimedOut) => {
                let finished_at = mark_terminal(store, run, JobState::TimedOut, None);
                return RunReport {
                    state: JobState::TimedOut,
                    outcome: None,
                    attempts: attempt,
                    started_at: Some(started_at),
                    finished_at: Some(finished_at),
                };
            }
            Err(JobFailure::App(e)) => {
                if attempt >= attempts_allowed {
                    let state = JobState::Failed(e.to_string());
                    let finished_at = mark_terminal(store, run, state.clone(), None);
                    return RunReport {
                        state,
                        outcome: None,
                        attempts: attempt,
                        started_at: Some(started_at),
                        finished_at: Some(finished_at),
                    };
                }
                tracing::warn!(
                    job = spec.name,
                    run = %run.id,
                    attempt,
                    error = %e,
                    "job failed; retrying"
                );
                let delay = Duration::from_secs(spec.retry.delay_secs(attempt));
                if !delay.is_zero() && ctx.sleep(delay).await.is_err() {
                    let finished_at = mark_terminal(store, run, JobState::Cancelled, None);
                    return RunReport {
                        state: JobState::Cancelled,
                        outcome: None,
                        attempts: attempt,
                        started_at: Some(started_at),
                        finished_at: Some(finished_at),
                    };
                }
                attempt += 1;
            }
        }
    }
}

/// One attempt: the body under a panic guard and the timeout policy.
async fn attempt_once(
    job: &RegisteredJob,
    ctx: &JobContext,
    params: Arc<Params>,
    tick: &LivenessTick,
    store: &RunStore,
    run_id: &RunId,
    total_deadline: Option<tokio::time::Instant>,
) -> Result<Outcome, JobFailure> {
    // The body closure itself runs inside the guard too: a panic while it builds
    // its future must land in the same terminal state as a panic inside it.
    let body = match std::panic::catch_unwind(AssertUnwindSafe(|| {
        (job.run)(ctx.clone(), params.as_ref().clone())
    })) {
        Ok(body) => body,
        Err(payload) => Box::pin(async move { Err(panic_failure(payload)) }),
    };
    let guarded = AssertUnwindSafe(body).catch_unwind();

    let caught = match job.spec.timeout {
        TimeoutPolicy {
            no_progress_for_secs: None,
            max_total_secs: None,
        } => guarded.await,
        policy => watch(guarded, policy, total_deadline, tick, store, run_id).await,
    };
    flatten(caught)
}

type Caught = Result<Result<Outcome, JobFailure>, Box<dyn std::any::Any + Send>>;

/// Run `body` under the timeout policy: `no_progress_for` fails a run that stopped
/// getting anywhere, and `max_total` is the backstop.
///
/// A run parked at its load gate is not stalled: tokio cannot suspend a task, so
/// a job that stepped aside reports no progress on purpose. The stored state is
/// what tells the watchdog apart from a body that stopped checking in, so a
/// legitimately yielded run is never turned into a timeout.
async fn watch<F>(
    body: F,
    policy: TimeoutPolicy,
    total_deadline: Option<tokio::time::Instant>,
    tick: &LivenessTick,
    store: &RunStore,
    run_id: &RunId,
) -> Caught
where
    F: Future<Output = Caught>,
{
    let mut seen = tick.get();
    tokio::pin!(body);

    loop {
        let progress_window = policy.no_progress_for_secs.map(Duration::from_secs);
        let total_left = total_deadline.map(|deadline| {
            deadline
                .checked_duration_since(tokio::time::Instant::now())
                .unwrap_or(Duration::ZERO)
        });

        tokio::select! {
            biased;
            result = &mut body => return result,
            _ = sleep_opt(progress_window), if progress_window.is_some() => {
                let now = tick.get();
                if now != seen {
                    seen = now;
                    continue;
                }
                // Yielded is a live state: the run parked at a checkpoint while
                // the server was busy, and will bump the tick when it resumes.
                if store
                    .get(run_id)
                    .is_some_and(|run| run.state == JobState::Yielded)
                {
                    continue;
                }
                return Ok(Err(JobFailure::TimedOut));
            }
            _ = sleep_opt(total_left), if total_left.is_some() => {
                return Ok(Err(JobFailure::TimedOut));
            }
        }
    }
}

/// A sleep that is never constructed when the deadline is absent, so an unset
/// timeout cannot fire.
async fn sleep_opt(duration: Option<Duration>) {
    match duration {
        Some(d) => tokio::time::sleep(d).await,
        // The select arms that call this are gated on `is_some`, so this is
        // unreachable; pending forever keeps the arm inert if that ever slips.
        None => std::future::pending::<()>().await,
    }
}

/// Turn a caught panic into a failure, keeping the panic message when it is
/// readable.
fn flatten(result: Caught) -> Result<Outcome, JobFailure> {
    match result {
        Ok(inner) => inner,
        Err(payload) => Err(panic_failure(payload)),
    }
}

/// Turn a caught panic into a failure, keeping its message when readable.
fn panic_failure(payload: Box<dyn std::any::Any + Send>) -> JobFailure {
    let detail = payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".to_string());
    JobFailure::App(base::error::AppError::internal(format!(
        "job panicked: {detail}"
    )))
}

/// Whether the run recorded that its irreversible result is in place.
fn committed(store: &RunStore, id: &RunId) -> bool {
    store.get(id).is_some_and(|run| run.committed)
}

/// The verdict of a run that was stopped after its result landed.
fn committed_report(store: &RunStore, run: &JobRun, attempt: u32, started_at: i64) -> RunReport {
    let outcome = Outcome::success(COMMITTED_MESSAGE, None);
    let finished_at = mark_terminal(store, run, JobState::Succeeded, Some(outcome.clone()));
    RunReport {
        state: JobState::Succeeded,
        outcome: Some(outcome),
        attempts: attempt,
        started_at: Some(started_at),
        finished_at: Some(finished_at),
    }
}

/// Mark the run as executing. Returns when it started: the first attempt's
/// timestamp, which is the one the run keeps.
fn mark_running(store: &RunStore, run: &JobRun, attempt: u32) -> i64 {
    let now = chrono::Utc::now().timestamp();
    let id = run.id.clone();
    let mut started_at = now;
    store.update(&id, |r| {
        if r.state == JobState::Interrupted {
            // The generation boundary already recorded the verdict; a body that
            // was queued behind the abort must not move the run back to Running.
            return;
        }
        r.state = JobState::Running;
        r.started_at.get_or_insert(now);
        started_at = r.started_at.unwrap_or(now);
        r.attempt = attempt;
    });
    started_at
}

/// Mark the run terminal. Returns when it finished.
fn mark_terminal(store: &RunStore, run: &JobRun, state: JobState, outcome: Option<Outcome>) -> i64 {
    let now = chrono::Utc::now().timestamp();
    let id = run.id.clone();
    store.update(&id, |r| {
        if r.state == JobState::Interrupted {
            // The generation boundary already recorded the verdict; the detached
            // body must not flip it back after the fact.
            return;
        }
        if let Some(outcome) = &outcome {
            r.progress.message = outcome.message.clone();
            if let Some(processed) = outcome.processed {
                r.progress.done = processed;
            }
        }
        r.state = state;
        r.finished_at = Some(now);
        // The submit-time input can be large (a batch of file names) and has
        // served its purpose; a wire projection reads the summary instead.
        r.drop_params();
    });
    now
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::run::Origin;
    use crate::tasks::spec::{
        Dedup, Durability, History, JobKey, JobSpec, Priority, Resource, RetryPolicy, SpikePolicy,
        Trigger, Visibility,
    };
    use crate::tasks::store::RunLimits;
    use std::pin::Pin;
    use std::sync::Arc;

    fn job_with(
        retry: RetryPolicy,
        timeout: TimeoutPolicy,
        run: impl Fn(
            JobContext,
            Params,
        ) -> Pin<Box<dyn Future<Output = Result<Outcome, JobFailure>> + Send>>
        + Send
        + Sync
        + 'static,
    ) -> RegisteredJob {
        RegisteredJob::new(
            JobSpec {
                key: JobKey::Copy,
                name: "test-job",
                trigger: Trigger::OnDemand,
                priority: Priority::Normal,
                resource: Resource::Cpu,
                max_concurrent: 1,
                queue_depth: 0,
                timeout,
                retry,
                dedup: Dedup::None,
                history: History::EveryRun,
                visibility: Visibility::Owner,
                durability: Durability::Memory,
                resumable: true,
                cancellable: true,
                chunkable: None,
                spike: SpikePolicy::Yield,
                force_safe: false,
                quiet: None,
                idempotent: true,
            },
            Arc::new(run),
        )
    }

    fn queued() -> JobRun {
        JobRun::queued(
            JobKey::Copy,
            Origin::Request,
            Visibility::Owner,
            Some(1),
            serde_json::json!({"src_dirents": ["a"]}),
            "Copy 1 item",
            Some(1),
            0,
        )
    }

    fn store() -> RunStore {
        RunStore::new(RunLimits::default())
    }

    #[tokio::test]
    async fn a_successful_body_lands_in_succeeded() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        let job = job_with(RetryPolicy::Never, TimeoutPolicy::default(), |_ctx, _p| {
            Box::pin(async { Ok(Outcome::success("done", Some(3))) })
        });

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;
        assert_eq!(report.state, JobState::Succeeded);
        assert_eq!(report.attempts, 1);

        let stored = store.get(&run.id).unwrap();
        assert_eq!(stored.state, JobState::Succeeded);
        assert!(stored.finished_at.is_some());
        assert!(stored.started_at.is_some());
        assert_eq!(stored.progress.done, 3);
        assert_eq!(stored.progress.message, "done");
        assert!(stored.params.is_none(), "params are released at the end");
    }

    #[tokio::test]
    async fn a_failing_body_lands_in_failed_with_the_message() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        let job = job_with(RetryPolicy::Never, TimeoutPolicy::default(), |_ctx, _p| {
            Box::pin(async {
                Err(JobFailure::App(base::error::AppError::BadRequest(
                    "nope".into(),
                )))
            })
        });

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;
        match report.state {
            JobState::Failed(message) => assert!(message.contains("nope")),
            other => panic!("expected Failed, got {other:?}"),
        }
        assert!(matches!(
            store.get(&run.id).unwrap().state,
            JobState::Failed(_)
        ));
    }

    /// A body closure that panics before it produces a future lands in the
    /// same terminal state as a panic inside the future.
    #[tokio::test]
    async fn a_panic_while_building_the_body_lands_in_failed() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        let job = job_with(
            RetryPolicy::Never,
            TimeoutPolicy::default(),
            |_ctx, _p| -> Pin<Box<dyn Future<Output = Result<Outcome, JobFailure>> + Send>> {
                panic!("boom at build")
            },
        );

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;
        match &report.state {
            JobState::Failed(message) => assert!(message.contains("panicked"), "got {message}"),
            other => panic!("expected Failed, got {other:?}"),
        }
        assert!(store.get(&run.id).unwrap().state.is_terminal());
    }

    /// A panicking body lands in a terminal state, so its slot is released.
    #[tokio::test]
    async fn a_panicking_body_lands_in_failed() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        let job = job_with(RetryPolicy::Never, TimeoutPolicy::default(), |_ctx, _p| {
            Box::pin(async { panic!("boom") })
        });

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;
        match &report.state {
            JobState::Failed(message) => {
                assert!(message.contains("panicked"), "got {message}");
                assert!(message.contains("boom"), "the panic message is kept");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        let stored = store.get(&run.id).unwrap();
        assert!(stored.state.is_terminal());
        assert!(stored.finished_at.is_some());
    }

    #[tokio::test]
    async fn a_cancelled_body_lands_in_cancelled_and_is_not_retried() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        let job = job_with(
            RetryPolicy::Fixed {
                attempts: 5,
                delay_secs: 0,
            },
            TimeoutPolicy::default(),
            |_ctx, _p| Box::pin(async { Err(JobFailure::Cancelled) }),
        );

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;
        assert_eq!(report.state, JobState::Cancelled);
        assert_eq!(report.attempts, 1, "a cancel is never retried");
    }

    #[tokio::test]
    async fn a_timed_out_body_lands_in_timed_out() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        let job = job_with(RetryPolicy::Never, TimeoutPolicy::default(), |_ctx, _p| {
            Box::pin(async { Err(JobFailure::TimedOut) })
        });

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;
        assert_eq!(report.state, JobState::TimedOut);
    }

    #[tokio::test]
    async fn retries_until_the_attempt_budget_is_spent() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        let attempts = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter = attempts.clone();
        let job = job_with(
            RetryPolicy::Fixed {
                attempts: 3,
                delay_secs: 0,
            },
            TimeoutPolicy::default(),
            move |_ctx, _p| {
                let counter = counter.clone();
                Box::pin(async move {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Err(JobFailure::App(base::error::AppError::Internal(
                        "flaky".into(),
                    )))
                })
            },
        );

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert_eq!(report.attempts, 3);
        assert!(matches!(report.state, JobState::Failed(_)));
    }

    #[tokio::test]
    async fn a_retry_that_succeeds_reports_one_attempt_used() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        let attempts = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter = attempts.clone();
        let job = job_with(
            RetryPolicy::Fixed {
                attempts: 3,
                delay_secs: 0,
            },
            TimeoutPolicy::default(),
            move |_ctx, _p| {
                let counter = counter.clone();
                Box::pin(async move {
                    let n = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if n == 0 {
                        Err(JobFailure::App(base::error::AppError::Internal(
                            "first try".into(),
                        )))
                    } else {
                        Ok(Outcome::success("second try", None))
                    }
                })
            },
        );

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;
        assert_eq!(report.state, JobState::Succeeded);
        assert_eq!(report.attempts, 2);
    }

    /// The watchdog fails a run that stops checking in, which is the failure
    /// mode a wall-clock timeout cannot distinguish from legitimately slow work.
    #[tokio::test(start_paused = true)]
    async fn a_stalled_body_is_timed_out_by_the_progress_watchdog() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        let job = job_with(
            RetryPolicy::Never,
            TimeoutPolicy {
                no_progress_for_secs: Some(30),
                max_total_secs: None,
            },
            |_ctx, _p| {
                Box::pin(async {
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                    Ok(Outcome::ok())
                })
            },
        );

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;
        assert_eq!(report.state, JobState::TimedOut);
    }

    /// A body that keeps checking in is not killed, however long it runs.
    #[tokio::test(start_paused = true)]
    async fn a_body_that_keeps_checking_in_is_not_timed_out() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        let job = job_with(
            RetryPolicy::Never,
            TimeoutPolicy {
                no_progress_for_secs: Some(30),
                max_total_secs: None,
            },
            |ctx, _p| {
                Box::pin(async move {
                    // Ten 20s chunks: past the 30s window in total, never 30s between checkpoints.
                    for i in 0..10 {
                        ctx.checkpoint().await?;
                        tokio::time::sleep(Duration::from_secs(20)).await;
                        ctx.report(i + 1, Some(10));
                    }
                    Ok(Outcome::success("finished", Some(10)))
                })
            },
        );

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;
        assert_eq!(report.state, JobState::Succeeded);
    }

    /// A run interrupted at a generation boundary is not moved back to Running
    /// by a body that starts after the boundary.
    #[tokio::test]
    async fn starting_a_body_does_not_reopen_an_interrupted_run() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        store.update(&run.id, |stored| {
            stored.state = JobState::Interrupted;
            stored.finished_at = Some(1);
        });
        let job = job_with(RetryPolicy::Never, TimeoutPolicy::default(), |_ctx, _p| {
            Box::pin(async { Ok(Outcome::ok()) })
        });

        execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;

        let stored = store.get(&run.id).unwrap();
        assert_eq!(
            stored.state,
            JobState::Interrupted,
            "the boundary verdict must stay"
        );
    }

    /// The hard ceiling covers every attempt: a retry does not get a fresh
    /// max_total window.
    #[tokio::test(start_paused = true)]
    async fn max_total_covers_every_attempt() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        let attempts = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter = attempts.clone();
        let job = job_with(
            RetryPolicy::Fixed {
                attempts: 2,
                delay_secs: 0,
            },
            TimeoutPolicy {
                no_progress_for_secs: None,
                max_total_secs: Some(50),
            },
            move |_ctx, _p| {
                let counter = counter.clone();
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    if counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                        // The first attempt spends most of the run's budget.
                        return Err(JobFailure::App(base::error::AppError::Internal(
                            "first try".into(),
                        )));
                    }
                    Ok(Outcome::success("second try", None))
                })
            },
        );

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;
        assert_eq!(
            report.state,
            JobState::TimedOut,
            "the second attempt has only the run's remaining budget"
        );
        assert_eq!(report.attempts, 2);
    }

    /// The hard ceiling applies even to a body that is reporting progress.
    #[tokio::test(start_paused = true)]
    async fn max_total_caps_even_a_progressing_body() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        let job = job_with(
            RetryPolicy::Never,
            TimeoutPolicy {
                no_progress_for_secs: None,
                max_total_secs: Some(60),
            },
            |ctx, _p| {
                Box::pin(async move {
                    for i in 0..100 {
                        ctx.checkpoint().await?;
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        ctx.report(i, Some(100));
                    }
                    Ok(Outcome::ok())
                })
            },
        );

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;
        assert_eq!(report.state, JobState::TimedOut);
    }

    /// A run parked at its load gate is alive, not stalled: the no-progress
    /// watchdog must not turn a legitimate yield into a timeout.
    #[tokio::test(start_paused = true)]
    async fn a_run_parked_for_load_is_not_timed_out() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();

        let gauge = crate::tasks::admission::LoadGauge::new();
        let gate = crate::tasks::admission::YieldGate::new(
            gauge.clone(),
            crate::tasks::admission::LoadThresholds {
                max_inflight_requests: 0,
                max_db_utilization: 0.0,
                max_worker_busy_pct: 0,
            },
        );
        gate.set_enabled(true);
        gauge.mark_sampled(chrono::Utc::now().timestamp());
        let busy = gauge.request_guard();
        let release = tokio::spawn(async move {
            // Long enough to cross the no-progress window, then calm again.
            tokio::time::sleep(Duration::from_secs(40)).await;
            drop(busy);
        });

        let job = job_with(
            RetryPolicy::Never,
            TimeoutPolicy {
                no_progress_for_secs: Some(30),
                max_total_secs: None,
            },
            |ctx, _p| {
                Box::pin(async move {
                    ctx.checkpoint().await?;
                    Ok(Outcome::ok())
                })
            },
        );

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            Some(gate),
        )
        .await;
        release.await.unwrap();
        assert_eq!(
            report.state,
            JobState::Succeeded,
            "a parked run is not a stalled one"
        );
    }

    /// The hard timeout can only have interrupted the bookkeeping that follows
    /// the commit, so the run is successful rather than failed.
    #[tokio::test(start_paused = true)]
    async fn a_committed_run_survives_its_timeout() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        let job = job_with(
            RetryPolicy::Never,
            TimeoutPolicy {
                no_progress_for_secs: None,
                max_total_secs: Some(10),
            },
            |ctx, _p| {
                Box::pin(async move {
                    ctx.mark_committed();
                    tokio::time::sleep(Duration::from_secs(600)).await;
                    Ok(Outcome::ok())
                })
            },
        );

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;
        assert_eq!(report.state, JobState::Succeeded);
        assert!(
            report
                .outcome
                .as_ref()
                .is_some_and(|outcome| outcome.message.contains("committed")),
            "the report says the change was already committed"
        );
        assert_eq!(store.get(&run.id).unwrap().state, JobState::Succeeded);
    }

    /// A rerun after a committed result would repeat the irreversible work, so a
    /// failure that follows the commit is not retried.
    #[tokio::test]
    async fn a_committed_run_is_not_retried() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        let attempts = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter = attempts.clone();
        let job = job_with(
            RetryPolicy::Fixed {
                attempts: 3,
                delay_secs: 0,
            },
            TimeoutPolicy::default(),
            move |ctx, _p| {
                let counter = counter.clone();
                Box::pin(async move {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    ctx.mark_committed();
                    Err(JobFailure::App(base::error::AppError::Internal(
                        "bookkeeping failed".into(),
                    )))
                })
            },
        );

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;
        assert_eq!(report.state, JobState::Succeeded);
        assert_eq!(report.attempts, 1);
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// A cancellation that arrives after the commit does not undo it.
    #[tokio::test]
    async fn a_committed_run_survives_a_cancellation() {
        let store = store();
        let run = queued();
        store.insert(run.clone()).unwrap();
        let job = job_with(RetryPolicy::Never, TimeoutPolicy::default(), |ctx, _p| {
            Box::pin(async move {
                ctx.mark_committed();
                Err(JobFailure::Cancelled)
            })
        });

        let report = execute(
            &job,
            &run,
            Arc::new(serde_json::json!({})),
            &store,
            CancellationToken::new(),
            None,
        )
        .await;
        assert_eq!(report.state, JobState::Succeeded);
        assert_eq!(store.get(&run.id).unwrap().state, JobState::Succeeded);
    }
}
