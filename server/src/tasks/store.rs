//! The bounded in-memory table of job runs.
//!
//! One sweeper enforces retention, so no read path garbage-collects under a lock.
//! Two budgets, not one: a count cap alone does not bound memory when a run
//! carries a thousand file names, and a byte cap alone does not bound the scan.
//! Active runs are never evicted, so the byte budget is also a submission limit:
//! when the table is full of live work and the incoming run would not fit, the
//! submission is refused instead of growing past the memory the operator set.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use base::error::AppError;

use super::run::{JobRun, JobState, RunId, Viewer};
use super::spec::{JobKey, Priority};

/// The account a run gets when a generation boundary closes it after its result
/// was committed.
const COMMITTED_BY_BOUNDARY: &str = "the change was committed before the server stopped the run";

#[derive(Clone, Copy, Debug)]
pub struct RunLimits {
    /// Maximum number of runs (active runs are never evicted; only terminal
    /// runs are evicted and the table may grow past the count while work is
    /// live).
    pub max_retained: usize,
    /// Maximum total footprint in bytes, as measured by [`JobRun::bytes`]. A run
    /// that would take the table past this while every row is active is refused
    /// with [`AppError::TooManyRequests`].
    pub max_retained_bytes: usize,
    /// How long a terminal run stays readable.
    pub terminal_ttl_secs: i64,
}

impl Default for RunLimits {
    fn default() -> Self {
        Self {
            max_retained: 1000,
            max_retained_bytes: 8 * 1024 * 1024,
            terminal_ttl_secs: 3600,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RunFilter {
    pub key: Option<JobKey>,
    pub owner: Option<i32>,
    pub include_active: bool,
    pub include_terminal: bool,
    /// Newest first, at most this many. `0` means no limit.
    pub limit: usize,
}

impl RunFilter {
    pub fn all() -> Self {
        Self {
            include_active: true,
            include_terminal: true,
            ..Default::default()
        }
    }

    fn matches(&self, run: &JobRun) -> bool {
        if let Some(key) = self.key
            && run.key != key
        {
            return false;
        }
        if let Some(owner) = self.owner
            && run.owner != Some(owner)
        {
            return false;
        }
        if run.state.is_terminal() {
            self.include_terminal
        } else {
            self.include_active
        }
    }
}

struct Inner {
    runs: RwLock<HashMap<RunId, JobRun>>,
    /// Maintained alongside `runs` so the byte check is O(1).
    bytes: AtomicUsize,
    /// Budgets are atomics so a live settings change needs no lock.
    max_retained: AtomicUsize,
    max_retained_bytes: AtomicUsize,
    terminal_ttl_secs: AtomicI64,
}

/// Everything a submission has to satisfy before its run may exist.
///
/// Passed to [`RunStore::reserve`] so the checks and the insert happen under one lock. `dedup`
/// carries the job's declared dedup key (`Dedup::ByParams`) as `(field, value)`.
pub struct Admission<'a> {
    pub key: JobKey,
    /// The submitting user; also what the per-user cap counts.
    pub owner: Option<i32>,
    /// What the work competes with: background jobs may only fill part of the
    /// global cap, so an interactive submission still finds a slot.
    pub priority: Priority,
    /// How many active runs of this job one owner may have; `0` is unlimited.
    pub queue_depth: usize,
    pub max_active_total: usize,
    pub max_active_per_user: usize,
    pub dedup: Option<(&'a str, &'a serde_json::Value)>,
    /// The job's display name, used in the "already in progress" message.
    pub job_name: &'a str,
}

/// A bounded table of job runs, shared behind an `Arc`.
#[derive(Clone)]
pub struct RunStore {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for RunStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunStore")
            .field("len", &self.len())
            .field("bytes", &self.bytes())
            .finish()
    }
}

impl RunStore {
    pub fn new(limits: RunLimits) -> Self {
        Self {
            inner: Arc::new(Inner {
                runs: RwLock::new(HashMap::new()),
                bytes: AtomicUsize::new(0),
                max_retained: AtomicUsize::new(limits.max_retained),
                max_retained_bytes: AtomicUsize::new(limits.max_retained_bytes),
                terminal_ttl_secs: AtomicI64::new(limits.terminal_ttl_secs),
            }),
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, HashMap<RunId, JobRun>> {
        self.inner
            .runs
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<RunId, JobRun>> {
        self.inner
            .runs
            .write()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn len(&self) -> usize {
        self.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn bytes(&self) -> usize {
        self.inner.bytes.load(Ordering::Relaxed)
    }

    pub fn limits(&self) -> RunLimits {
        RunLimits {
            max_retained: self.inner.max_retained.load(Ordering::Relaxed),
            max_retained_bytes: self.inner.max_retained_bytes.load(Ordering::Relaxed),
            terminal_ttl_secs: self.inner.terminal_ttl_secs.load(Ordering::Relaxed),
        }
    }

    /// Replace the budgets on a running server; the next insert enforces them.
    pub fn set_limits(&self, limits: RunLimits) {
        self.inner
            .max_retained
            .store(limits.max_retained, Ordering::Relaxed);
        self.inner
            .max_retained_bytes
            .store(limits.max_retained_bytes, Ordering::Relaxed);
        self.inner
            .terminal_ttl_secs
            .store(limits.terminal_ttl_secs, Ordering::Relaxed);
    }

    /// Store a run, evicting terminal runs oldest-first until both budgets hold.
    /// [`AppError::TooManyRequests`] when this single run exceeds the byte budget:
    /// it can never be stored, so it is a refusal, not something to wait for.
    ///
    /// This bypasses admission on purpose and is for tests and bare bookkeeping;
    /// a submitted run goes through [`RunStore::reserve`].
    pub fn insert(&self, run: JobRun) -> Result<(), AppError> {
        let size = run.bytes();
        let limits = self.limits();
        if limits.max_retained_bytes > 0 && size > limits.max_retained_bytes {
            return Err(AppError::TooManyRequests);
        }

        let mut runs = self.write();
        if !self.make_room(&mut runs, size) {
            return Err(AppError::TooManyRequests);
        }
        runs.insert(run.id.clone(), run);
        self.inner.bytes.fetch_add(size, Ordering::Relaxed);
        Ok(())
    }

    /// Check every admission rule and insert the run in **one** write-locked step.
    ///
    /// Submitting cannot use separate `count_active` / `find_active_by_param` reads followed by
    /// [`RunStore::insert`]: a durable job writes its journal row (an `.await`) between them, so
    /// two concurrent submissions both pass the checks and both insert — the per-repo dedup that
    /// is supposed to be a lock stops being one. Doing the checks and the insert under the same
    /// lock is what makes "reserved" mean reserved.
    pub fn reserve(&self, run: JobRun, admission: &Admission<'_>) -> Result<(), AppError> {
        let size = run.bytes();
        let limits = self.limits();
        if limits.max_retained_bytes > 0 && size > limits.max_retained_bytes {
            return Err(AppError::TooManyRequests);
        }

        let mut runs = self.write();
        let active = |r: &&JobRun| r.state.is_active();
        if admission.queue_depth > 0
            && runs
                .values()
                .filter(active)
                .filter(|r| r.key == admission.key)
                .filter(|r| admission.owner.is_none_or(|o| r.owner == Some(o)))
                .count()
                >= admission.queue_depth
        {
            return Err(AppError::TooManyRequests);
        }
        if admission.max_active_total > 0
            && runs.values().filter(active).count() >= admission.max_active_total
        {
            return Err(AppError::TooManyRequests);
        }
        if admission.max_active_per_user > 0
            && let Some(owner) = admission.owner
            && runs
                .values()
                .filter(active)
                .filter(|r| r.owner == Some(owner))
                .count()
                >= admission.max_active_per_user
        {
            return Err(AppError::TooManyRequests);
        }
        // Keep headroom for work a caller is waiting on: a background pass may
        // only fill three quarters of the global cap. Without this a large sync
        // could queue enough background runs to turn a copy or a move into a 429.
        if admission.max_active_total > 0 && admission.priority == Priority::Background {
            let background_cap = (admission.max_active_total * 3 / 4).max(1);
            let background = runs
                .values()
                .filter(active)
                .filter(|r| r.priority == Priority::Background)
                .count();
            if background >= background_cap {
                return Err(AppError::TooManyRequests);
            }
        }
        if let Some((field, value)) = admission.dedup
            && runs.values().filter(active).any(|r| {
                r.key == admission.key
                    && r.params
                        .as_ref()
                        .and_then(|p| p.get(field))
                        .is_some_and(|v| v == value)
            })
        {
            return Err(AppError::Conflict(format!(
                "{} is already in progress",
                admission.job_name
            )));
        }

        if !self.make_room(&mut runs, size) {
            return Err(AppError::TooManyRequests);
        }
        runs.insert(run.id.clone(), run);
        self.inner.bytes.fetch_add(size, Ordering::Relaxed);
        Ok(())
    }

    /// Apply `f` to a run. Returns `false` when the run is gone.
    pub fn update(&self, id: &RunId, f: impl FnOnce(&mut JobRun)) -> bool {
        let mut runs = self.write();
        let Some(run) = runs.get_mut(id) else {
            return false;
        };
        let before = run.bytes();
        f(run);
        let after = run.bytes();
        if after >= before {
            self.inner
                .bytes
                .fetch_add(after - before, Ordering::Relaxed);
        } else {
            self.inner
                .bytes
                .fetch_sub(before - after, Ordering::Relaxed);
        }
        true
    }

    pub fn get(&self, id: &RunId) -> Option<JobRun> {
        self.read().get(id).cloned()
    }

    /// Fetch a run the viewer is allowed to see; anything else reads as absent.
    pub fn get_for(&self, id: &RunId, viewer: Viewer) -> Option<JobRun> {
        self.get(id).filter(|run| run.is_visible_to(viewer))
    }

    pub fn list(&self, filter: &RunFilter) -> Vec<JobRun> {
        let mut out: Vec<JobRun> = self
            .read()
            .values()
            .filter(|run| filter.matches(run))
            .cloned()
            .collect();
        out.sort_unstable_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        if filter.limit > 0 {
            out.truncate(filter.limit);
        }
        out
    }

    /// How many active runs exist for `key`, optionally limited to one owner.
    pub fn count_active(&self, key: JobKey, owner: Option<i32>) -> usize {
        self.read()
            .values()
            .filter(|run| {
                run.key == key
                    && run.state.is_active()
                    && owner.is_none_or(|o| run.owner == Some(o))
            })
            .count()
    }

    pub fn count_active_all(&self, owner: Option<i32>) -> usize {
        self.read()
            .values()
            .filter(|run| run.state.is_active() && owner.is_none_or(|o| run.owner == Some(o)))
            .count()
    }

    /// Drop one run and reclaim its bytes, whatever state it is in: an idle pass
    /// is finished the moment it is over, and holding it would push a run
    /// somebody cares about out of the budget.
    pub fn discard(&self, id: &RunId) -> bool {
        let mut runs = self.write();
        let Some(run) = runs.remove(id) else {
            return false;
        };
        self.inner.bytes.fetch_sub(run.bytes(), Ordering::Relaxed);
        true
    }

    /// Drop expired terminal runs and reclaim their bytes, returning how many
    /// were removed. Called by one periodic sweeper and on insert; never from a
    /// read path.
    pub fn sweep(&self, now: i64) -> usize {
        let ttl = self.limits().terminal_ttl_secs;
        let mut runs = self.write();
        let mut dropped = 0usize;
        let mut freed = 0usize;
        runs.retain(|_, run| {
            let expired = run.state.is_terminal()
                && ttl > 0
                && now.saturating_sub(run.finished_at.unwrap_or(run.created_at)) >= ttl;
            if expired {
                dropped += 1;
                freed += run.bytes();
            }
            !expired
        });
        if freed > 0 {
            self.inner.bytes.fetch_sub(freed, Ordering::Relaxed);
        }
        dropped
    }

    /// Close every active run at a generation boundary.
    ///
    /// At a generation boundary the handlers are gone, so such a run will never
    /// report again; recording it stops a client polling a `task_id` from getting
    /// a 404 after an administrator restarts the server. A run that recorded its
    /// irreversible result is closed as succeeded instead: the change is in
    /// place, and only its bookkeeping was interrupted.
    ///
    /// Returns `(interrupted, committed)`.
    pub fn interrupt_active(&self, now: i64) -> (usize, usize) {
        let mut runs = self.write();
        let mut interrupted = 0usize;
        let mut committed = 0usize;
        let mut freed = 0usize;
        for run in runs.values_mut() {
            if !run.state.is_active() {
                continue;
            }
            if run.committed {
                run.state = JobState::Succeeded;
                run.progress.message = COMMITTED_BY_BOUNDARY.to_string();
                committed += 1;
            } else {
                run.state = JobState::Interrupted;
                interrupted += 1;
            }
            run.finished_at = Some(now);
            let before = run.bytes();
            run.drop_params();
            freed += before - run.bytes();
        }
        if freed > 0 {
            self.inner.bytes.fetch_sub(freed, Ordering::Relaxed);
        }
        (interrupted, committed)
    }

    /// Evict terminal runs until both budgets have room for `incoming`.
    ///
    /// Returns whether the bytes budget could be met. The count budget may be
    /// exceeded by live work (that is what its own admission caps are for), but
    /// the bytes budget is the memory bound: carrying it past the configured
    /// size would make the limit advisory, so the caller refuses the run.
    fn make_room(&self, runs: &mut HashMap<RunId, JobRun>, incoming: usize) -> bool {
        let limits = self.limits();
        loop {
            let over_count = limits.max_retained > 0 && runs.len() >= limits.max_retained;
            let over_bytes = limits.max_retained_bytes > 0
                && self.inner.bytes.load(Ordering::Relaxed) + incoming > limits.max_retained_bytes;
            if !over_count && !over_bytes {
                return true;
            }
            let Some(oldest) = runs
                .values()
                .filter(|run| run.state.is_terminal())
                .min_by_key(|run| (run.finished_at.unwrap_or(run.created_at), run.id.clone()))
                .map(|run| run.id.clone())
            else {
                return !over_bytes;
            };
            if let Some(removed) = runs.remove(&oldest) {
                self.inner
                    .bytes
                    .fetch_sub(removed.bytes(), Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::run::{JobRun, Origin, Progress};
    use crate::tasks::spec::Visibility;

    fn run_at(owner: i32, created_at: i64) -> JobRun {
        JobRun::queued(
            JobKey::Copy,
            Origin::Request,
            Visibility::Owner,
            Some(owner),
            serde_json::json!({"src_dirents": ["a"]}),
            "Copy 1 item",
            Some(1),
            created_at,
        )
    }

    fn finish(run: JobRun, at: i64) -> JobRun {
        let mut run = run;
        run.state = JobState::Succeeded;
        run.finished_at = Some(at);
        run.drop_params();
        run
    }

    fn store(max_retained: usize, max_bytes: usize, ttl: i64) -> RunStore {
        RunStore::new(RunLimits {
            max_retained,
            max_retained_bytes: max_bytes,
            terminal_ttl_secs: ttl,
        })
    }

    #[test]
    fn insert_and_fetch_round_trip() {
        let s = store(10, 0, 3600);
        let run = run_at(1, 100);
        let id = run.id.clone();
        s.insert(run).unwrap();
        assert_eq!(s.len(), 1);
        assert!(s.bytes() > 0);
        assert_eq!(s.get(&id).unwrap().owner, Some(1));
        assert!(s.get(&RunId::from_client("nope")).is_none());
    }

    #[test]
    fn visibility_filters_the_owner_lookup() {
        let s = store(10, 0, 3600);
        let run = run_at(7, 100);
        let id = run.id.clone();
        s.insert(run).unwrap();
        assert!(s.get_for(&id, Viewer::user(7)).is_some());
        assert!(
            s.get_for(&id, Viewer::user(8)).is_none(),
            "another user must not see the run"
        );
        assert!(s.get(&id).is_some());
    }

    #[test]
    fn byte_budget_evicts_the_oldest_terminal_run() {
        // Room for exactly two of these runs.
        let probe = run_at(1, 0).bytes();
        let s = store(0, probe * 2, 3600);

        let first = run_at(1, 100);
        let first_id = first.id.clone();
        let second = run_at(1, 200);
        let second_id = second.id.clone();
        s.insert(finish(first, 100)).unwrap();
        s.insert(finish(second, 200)).unwrap();
        let newest = run_at(1, 300);
        let newest_id = newest.id.clone();
        // Active, so it can never be the one evicted.
        s.insert(newest).unwrap();

        assert_eq!(s.len(), 2, "the byte budget holds two runs");
        assert!(s.get(&newest_id).is_some(), "the active run survives");
        assert!(
            !s.get(&first_id).is_some() || !s.get(&second_id).is_some(),
            "at least one terminal run was evicted"
        );
        assert!(s.bytes() <= probe * 2, "the tally stays within budget");
    }

    #[test]
    fn active_runs_are_never_evicted() {
        let probe = run_at(1, 0).bytes();
        let s = store(1, 0, 3600);
        // max_retained = 1, but both are active: the table grows rather than
        // discarding live work.
        s.insert(run_at(1, 100)).unwrap();
        s.insert(run_at(1, 200)).unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!(s.count_active_all(None), 2);
        assert!(s.bytes() >= probe * 2);
    }

    #[test]
    fn an_oversized_run_is_refused() {
        let s = store(10, 1, 3600);
        assert!(matches!(
            s.insert(run_at(1, 100)),
            Err(AppError::TooManyRequests)
        ));
        assert!(s.is_empty());
    }

    #[test]
    fn sweep_drops_expired_terminal_runs_and_frees_bytes() {
        let s = store(10, 0, 100);
        s.insert(finish(run_at(1, 100), 100)).unwrap();
        s.insert(finish(run_at(1, 250), 250)).unwrap();
        s.insert(run_at(1, 260)).unwrap();
        let before = s.bytes();

        assert_eq!(s.sweep(300), 1, "only the run older than the TTL goes");
        assert_eq!(s.len(), 2);
        assert!(s.bytes() < before);
    }

    /// A run that never started is swept by its creation time, so a crashed
    /// generation cannot leave queued entries forever.
    #[test]
    fn sweep_uses_created_at_when_a_run_never_finished() {
        let s = store(10, 0, 100);
        let mut run = run_at(1, 100);
        run.state = JobState::Failed("boom".into());
        s.insert(run).unwrap();
        assert_eq!(s.sweep(201), 1);
        assert!(s.is_empty());
    }

    /// Discarding is what makes an idle tick cost nothing: the run leaves the
    /// table and its bytes with it, whatever state it reached.
    #[test]
    fn discard_drops_one_run_and_frees_its_bytes() {
        let s = store(10, 0, 3600);
        let kept = run_at(1, 100);
        let kept_id = kept.id.clone();
        let gone = finish(run_at(1, 200), 200);
        let gone_id = gone.id.clone();
        s.insert(kept).unwrap();
        s.insert(gone).unwrap();
        let before = s.bytes();

        assert!(s.discard(&gone_id));
        assert_eq!(s.len(), 1);
        assert!(s.get(&gone_id).is_none());
        assert!(s.get(&kept_id).is_some());
        assert!(s.bytes() < before);

        assert!(!s.discard(&gone_id), "discarding twice is not an error");
        assert_eq!(s.len(), 1);
    }

    #[test]
    fn interrupt_marks_every_active_run() {
        let s = store(10, 0, 3600);
        let active = run_at(1, 100);
        let active_id = active.id.clone();
        let mut done = run_at(1, 100);
        done.state = JobState::Succeeded;
        let done_id = done.id.clone();
        s.insert(active).unwrap();
        s.insert(done).unwrap();

        assert_eq!(s.interrupt_active(500), (1, 0));
        let run = s.get(&active_id).unwrap();
        assert_eq!(run.state, JobState::Interrupted);
        assert_eq!(run.finished_at, Some(500));
        assert!(
            run.params.is_none(),
            "params are released on the transition"
        );
        assert_eq!(
            s.get(&done_id).unwrap().state,
            JobState::Succeeded,
            "a finished run is left alone"
        );
    }

    /// A run whose result was committed is closed as succeeded: the boundary can
    /// only interrupt its bookkeeping, and reporting it as interrupted would
    /// contradict what is already stored.
    #[test]
    fn a_boundary_keeps_a_committed_run_successful() {
        let s = store(10, 0, 3600);
        let mut run = run_at(1, 100);
        run.committed = true;
        let committed_id = run.id.clone();
        let plain = run_at(1, 100);
        let plain_id = plain.id.clone();
        s.insert(run).unwrap();
        s.insert(plain).unwrap();

        assert_eq!(s.interrupt_active(500), (1, 1));
        let committed = s.get(&committed_id).unwrap();
        assert_eq!(committed.state, JobState::Succeeded);
        assert!(committed.progress.message.contains("committed"));
        assert_eq!(committed.finished_at, Some(500));
        assert_eq!(s.get(&plain_id).unwrap().state, JobState::Interrupted);
    }

    #[test]
    fn list_filters_by_key_owner_and_state() {
        let s = store(10, 0, 3600);
        s.insert(run_at(1, 100)).unwrap();
        s.insert(run_at(2, 200)).unwrap();
        let mut reindex = run_at(1, 300);
        reindex.key = JobKey::Reindex;
        s.insert(reindex).unwrap();

        let all = s.list(&RunFilter::all());
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].created_at, 300, "newest first");

        let mine = s.list(&RunFilter {
            owner: Some(1),
            ..RunFilter::all()
        });
        assert_eq!(mine.len(), 2);

        let only_reindex = s.list(&RunFilter {
            key: Some(JobKey::Reindex),
            ..RunFilter::all()
        });
        assert_eq!(only_reindex.len(), 1);

        let terminal_only = s.list(&RunFilter {
            include_active: false,
            include_terminal: true,
            ..Default::default()
        });
        assert_eq!(terminal_only.len(), 0);

        assert_eq!(
            s.list(&RunFilter {
                limit: 2,
                ..RunFilter::all()
            })
            .len(),
            2
        );
    }

    /// A submission whose dedup key is already active is refused by the same locked step that
    /// inserts it, so nothing can slip in between the check and the insert.
    #[test]
    fn reserve_refuses_an_active_run_with_the_same_dedup_key() {
        let s = store(10, 0, 3600);
        let repo = serde_json::json!("r1");
        fn admission(repo: &serde_json::Value) -> Admission<'_> {
            Admission {
                key: JobKey::Reindex,
                owner: Some(1),
                priority: Priority::Normal,
                queue_depth: 0,
                max_active_total: 0,
                max_active_per_user: 0,
                dedup: Some(("repo_id", repo)),
                job_name: "reindex",
            }
        }

        let mut first = run_at(1, 100);
        first.key = JobKey::Reindex;
        first.set_params(serde_json::json!({"repo_id": "r1"}));
        let first_id = first.id.clone();
        assert!(s.reserve(first, &admission(&repo)).is_ok());

        let mut duplicate = run_at(1, 110);
        duplicate.key = JobKey::Reindex;
        duplicate.set_params(serde_json::json!({"repo_id": "r1"}));
        assert!(matches!(
            s.reserve(duplicate, &admission(&repo)),
            Err(AppError::Conflict(_))
        ));

        // Another library is a different piece of work, and so is another job key.
        let other_repo = serde_json::json!("r2");
        let mut elsewhere = run_at(1, 120);
        elsewhere.key = JobKey::Reindex;
        elsewhere.set_params(serde_json::json!({"repo_id": "r2"}));
        assert!(s.reserve(elsewhere, &admission(&other_repo)).is_ok());

        let mut other_job = run_at(1, 125);
        other_job.set_params(serde_json::json!({"repo_id": "r1"}));
        let copy_admission = Admission {
            key: JobKey::Copy,
            ..admission(&repo)
        };
        assert!(s.reserve(other_job, &copy_admission).is_ok());

        // A terminal run no longer blocks a fresh submission.
        s.update(&first_id, |r| {
            r.state = JobState::Succeeded;
            r.drop_params();
        });
        let mut again = run_at(1, 130);
        again.key = JobKey::Reindex;
        again.set_params(serde_json::json!({"repo_id": "r1"}));
        assert!(s.reserve(again, &admission(&repo)).is_ok());
    }

    /// The queue depth is part of the same admission step: one active run of the job leaves no room
    /// for a second, whatever its params.
    #[test]
    fn reserve_enforces_the_queue_depth() {
        let s = store(10, 0, 3600);
        let admission = Admission {
            key: JobKey::Copy,
            owner: Some(1),
            priority: Priority::Normal,
            queue_depth: 1,
            max_active_total: 0,
            max_active_per_user: 0,
            dedup: None,
            job_name: "copy",
        };
        assert!(s.reserve(run_at(1, 100), &admission).is_ok());
        assert!(matches!(
            s.reserve(run_at(1, 110), &admission),
            Err(AppError::TooManyRequests)
        ));
        // Another owner has their own depth budget.
        let mut other_owner = admission;
        other_owner.owner = Some(2);
        assert!(s.reserve(run_at(2, 120), &other_owner).is_ok());
    }

    #[test]
    fn count_active_can_be_scoped_to_an_owner() {
        let s = store(10, 0, 3600);
        s.insert(run_at(1, 100)).unwrap();
        s.insert(run_at(1, 200)).unwrap();
        s.insert(run_at(2, 300)).unwrap();
        assert_eq!(s.count_active(JobKey::Copy, None), 3);
        assert_eq!(s.count_active(JobKey::Copy, Some(1)), 2);
        assert_eq!(s.count_active(JobKey::Copy, Some(9)), 0);
        assert_eq!(s.count_active(JobKey::Reindex, None), 0);
    }

    #[test]
    fn update_adjusts_the_byte_tally() {
        let s = store(10, 0, 3600);
        let run = run_at(1, 100);
        let id = run.id.clone();
        s.insert(run).unwrap();
        let before = s.bytes();

        s.update(&id, |r| {
            r.progress = Progress {
                done: 1,
                total: Some(1),
                message: "a much longer progress message".to_string(),
            };
        });
        assert!(s.bytes() > before, "a bigger run raises the tally");

        assert!(!s.update(&RunId::from_client("missing"), |_| {}));
    }

    #[test]
    fn set_limits_applies_to_the_next_insert() {
        let s = store(0, 0, 3600);
        s.insert(run_at(1, 100)).unwrap();
        let probe = run_at(1, 0).bytes();
        s.set_limits(RunLimits {
            max_retained: 0,
            max_retained_bytes: probe,
            terminal_ttl_secs: 3600,
        });
        assert_eq!(s.limits().max_retained_bytes, probe);
        // The table is full of live work and cannot be shrunk: the next insert is
        // refused rather than silently growing past the operator's memory bound.
        assert!(matches!(
            s.insert(run_at(1, 200)),
            Err(AppError::TooManyRequests)
        ));
    }

    /// The byte budget is a memory bound, not an eviction hint: when every row is
    /// active and the new run does not fit, it is refused.
    #[test]
    fn an_active_run_that_would_exceed_the_byte_budget_is_refused() {
        let probe = run_at(1, 0).bytes();
        let s = store(0, probe * 2, 3600);
        s.insert(run_at(1, 100)).unwrap();
        s.insert(run_at(1, 200)).unwrap();
        assert!(matches!(
            s.insert(run_at(1, 300)),
            Err(AppError::TooManyRequests)
        ));
        assert_eq!(s.len(), 2, "the live runs are kept");
        assert_eq!(s.count_active_all(None), 2);
    }

    /// Background work may not fill the global cap: the reserved share is what
    /// keeps a submission a caller is waiting on from being refused.
    #[test]
    fn background_work_cannot_fill_the_global_cap() {
        let s = store(100, 0, 3600);
        let admission = |priority| Admission {
            key: JobKey::GarbageCollection,
            owner: Some(1),
            priority,
            queue_depth: 0,
            max_active_total: 4,
            max_active_per_user: 0,
            dedup: None,
            job_name: "gc",
        };
        for _ in 0..3 {
            let mut run = run_at(1, 100);
            run.priority = Priority::Background;
            s.reserve(run, &admission(Priority::Background)).unwrap();
        }

        let mut fourth = run_at(1, 100);
        fourth.priority = Priority::Background;
        assert!(
            matches!(
                s.reserve(fourth, &admission(Priority::Background)),
                Err(AppError::TooManyRequests)
            ),
            "three quarters of four is the background share"
        );
        assert!(
            s.reserve(run_at(1, 100), &admission(Priority::Interactive))
                .is_ok(),
            "interactive work still finds the reserved slot"
        );
    }
}
