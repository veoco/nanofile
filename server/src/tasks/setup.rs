//! The standard job set, bound to one server generation: the policies come from
//! [`catalog`](super::catalog), while the bodies here capture the generation's
//! pool, block store and indexer, so the whole set is re-installed per
//! generation rather than registered once for the process.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::fs::core::block_encryption_convert::BlockEncryptionConverter;
use crate::fs::core::gc::{GcManager, GcPolicy};
use crate::indexer::TextIndexer;
use crate::notification::manager::NotificationManager;
use crate::repository::Repositories;
use crate::service::index::{IndexScheduler, IndexService};
use crate::service::mail::Mailer;
use crate::service::upload::temp_file::TempFileManager;
use crate::tasks::TaskSystem;
use crate::tasks::registry::RegisteredJob;
use crate::tasks::run::{JobFailure, Outcome};
use crate::tasks::spec::{JobKey, JobSpec, ServiceKey, SkipReason, SkippedTask, Trigger};
use infra::config::GcConfig;
use infra::crypto::password_manager::PasswordManager;
use infra::storage::DynBlockStorage;
use infra::storage::encrypting_block_store::BlockEncryptionMode;

/// How long the outbox waits before looking for retries: a queued message wakes
/// the worker, so this only paces failures in backoff.
const MAIL_RETRY_TICK: Duration = Duration::from_secs(30);

/// Build and install every job this server generation runs. A job whose
/// subsystem is off is not registered; the rest always is, so a runtime switch
/// needs no restart.
pub fn install_default_jobs(
    tasks: &Arc<TaskSystem>,
    shutdown: tokio_util::sync::CancellationToken,
    repos: &Arc<Repositories>,
    db: &Arc<sea_orm::DatabaseConnection>,
    notification_manager: Option<&NotificationManager>,
    // Why the notification subsystem is unavailable, when it is.
    notification_skip: Option<SkipReason>,
    password_manager: &Arc<PasswordManager>,
    gc_config: &GcConfig,
    block_maintenance: &crate::fs::core::block_maintenance::BlockMaintenanceGate,
    block_store: &DynBlockStorage,
    indexer: Option<&TextIndexer>,
    index_enabled: bool,
    index_backfill_enabled: bool,
    face_tags: &infra::settings::RuntimeConfig,
    temp_file_manager: &TempFileManager,
    temp_upload_ttl_hours: u64,
    enc_mode: BlockEncryptionMode,
    block_dir: &Path,
    mail: Option<&Arc<Mailer>>,
) -> Result<(), crate::tasks::registry::RegistryError> {
    // The gauge cannot see the database pool for itself, so the probe is installed here.
    {
        let db = db.clone();
        tasks.set_db_probe(Arc::new(move || {
            let pool = db.get_sqlite_connection_pool();
            let total = pool.size() as u64;
            let idle = pool.num_idle() as u64;
            let max = pool.options().get_max_connections() as u64;
            (total.saturating_sub(idle), max)
        }));
    }

    // Durable history lives in the database, so a crash is visible rather than
    // silent, and a job declared replayable can be resumed.
    tasks.set_journal(repos.job_run.clone());

    let mut jobs: Vec<RegisteredJob> = Vec::new();
    // The jobs the catalog declares that this generation does not register, with
    // the reason.
    let mut skipped: Vec<SkippedTask> = Vec::new();

    // The handle the file services submit index work through; disabled when
    // there is no indexer to write to, so a call site never has to ask.
    let face_tags_config = face_tags.get();
    let face_tags_enabled = face_tags_config.face_tags.enabled;
    let scheduler = IndexScheduler::new(tasks.clone(), indexer.is_some(), face_tags_enabled);
    let runtime_config = face_tags.clone();
    // The index jobs read `[ocr]` from the live snapshot, so a saved switch reaches
    // the next upload or backfill pass without a restart.
    let index_config = face_tags.clone();

    // Copy and move are reference operations: no blocks are copied, just one
    // tree update plus a commit. They are jobs because the desktop client polls.
    jobs.push(job(JobKey::Copy, {
        let db = db.clone();
        let repos = repos.clone();
        let indexer = indexer.cloned();
        let scheduler = scheduler.clone();
        let runtime_config = runtime_config.clone();
        move |ctx, params| {
            let db = db.clone();
            let repos = repos.clone();
            let indexer = indexer.clone();
            let scheduler = scheduler.clone();
            let runtime_config = runtime_config.clone();
            async move {
                let p: BatchParams = parse_params(params)?;
                let user_id = owner_of(&ctx)?;
                // The handler checked write access when it accepted the request;
                // the run executes later, so the grant is checked again here. A
                // revoked membership must not turn a queued copy into a write.
                crate::service::permission::PermissionService::new(repos.clone())
                    .check_repo_write(&p.repo_id, user_id)
                    .await
                    .map_err(JobFailure::App)?;
                let svc = crate::service::fs::fileops::FileOpsService::new(
                    db,
                    repos,
                    indexer,
                    scheduler,
                    runtime_config,
                )
                .with_commit_hook(Arc::new({
                    let ctx = ctx.clone();
                    move || ctx.mark_committed()
                }));
                let copied = svc
                    .batch_copy(
                        &p.repo_id,
                        &p.src_dir,
                        &p.dst_dir,
                        &p.file_names,
                        &p.email,
                        user_id,
                    )
                    .await
                    .map_err(JobFailure::App)?;
                let n = copied.len() as u64;
                Ok(Outcome::success(format!("Copied {n} items"), Some(n)))
            }
        }
    }));

    jobs.push(job(JobKey::Move, {
        let db = db.clone();
        let repos = repos.clone();
        let indexer = indexer.cloned();
        let scheduler = scheduler.clone();
        let runtime_config = runtime_config.clone();
        move |ctx, params| {
            let db = db.clone();
            let repos = repos.clone();
            let indexer = indexer.clone();
            let scheduler = scheduler.clone();
            let runtime_config = runtime_config.clone();
            async move {
                let p: BatchParams = parse_params(params)?;
                let user_id = owner_of(&ctx)?;
                // See the copy body: the permission that let the request in may
                // be gone by the time its run is scheduled.
                crate::service::permission::PermissionService::new(repos.clone())
                    .check_repo_write(&p.repo_id, user_id)
                    .await
                    .map_err(JobFailure::App)?;
                let svc = crate::service::fs::fileops::FileOpsService::new(
                    db,
                    repos,
                    indexer,
                    scheduler,
                    runtime_config,
                )
                .with_commit_hook(Arc::new({
                    let ctx = ctx.clone();
                    move || ctx.mark_committed()
                }));
                let moved = svc
                    .batch_move(
                        &p.repo_id,
                        &p.src_dir,
                        &p.dst_dir,
                        &p.file_names,
                        &p.email,
                        user_id,
                    )
                    .await
                    .map_err(JobFailure::App)?;
                let n = moved.len() as u64;
                Ok(Outcome::success(format!("Moved {n} items"), Some(n)))
            }
        }
    }));

    // The full-text rebuild is idempotent — it converges on the same index —
    // which is what lets it be audited and resumed.
    jobs.push(job(JobKey::Reindex, {
        let repos = repos.clone();
        let block_store = block_store.clone();
        let indexer = indexer.cloned();
        let index_config = index_config.clone();
        move |ctx, params| {
            let repos = repos.clone();
            let block_store = block_store.clone();
            let indexer = indexer.clone();
            let index_config = index_config.clone();
            async move {
                let repo_id = params
                    .get("repo_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        JobFailure::App(base::error::AppError::BadRequest(
                            "repo_id is required".into(),
                        ))
                    })?
                    .to_string();
                let indexer = indexer.ok_or_else(|| {
                    JobFailure::App(base::error::AppError::BadRequest(
                        "full-text indexing is not enabled".into(),
                    ))
                })?;
                // The rebuild is owner-or-admin work; a queued run must not keep
                // that authority after the caller lost it.
                crate::service::admin::reindex::AdminService::new(repos.clone())
                    .check_repo_admin(&repo_id, owner_of(&ctx)?)
                    .await
                    .map_err(JobFailure::App)?;
                let svc = IndexService::new(repos, block_store, indexer, index_config);
                // The pass checks in before every file, so it parks while the
                // server is busy.
                let counts = svc
                    .reindex_repo(Some(&ctx), &repo_id)
                    .await
                    .map_err(|e| map_abort(&ctx, e))?;
                // Kept past the params drop so the progress endpoint can still report the run.
                ctx.set_detail("indexed", serde_json::json!(counts.indexed));
                ctx.set_detail("skipped", serde_json::json!(counts.skipped + counts.gone));
                ctx.set_detail("failed", serde_json::json!(counts.failed));
                reindex_outcome(&counts)
            }
        }
    }));

    // Indexing the files a mutation just produced (an upload, a sync commit, a
    // rename), one bounded batch per run, so a mass upload is not tokenized at once.
    jobs.push(job(JobKey::IndexFiles, {
        let repos = repos.clone();
        let block_store = block_store.clone();
        let indexer = indexer.cloned();
        let index_config = index_config.clone();
        move |ctx, params| {
            let repos = repos.clone();
            let block_store = block_store.clone();
            let indexer = indexer.clone();
            let index_config = index_config.clone();
            async move {
                let p: IndexFilesParams = parse_params(params)?;
                let indexer = indexer.ok_or_else(|| {
                    JobFailure::App(base::error::AppError::BadRequest(
                        "full-text indexing is not enabled".into(),
                    ))
                })?;
                let svc = IndexService::new(repos, block_store, indexer, index_config);
                // Explicit work: the caller says these paths changed, so a
                // hand-pinned document is refreshed rather than left alone.
                let counts = svc
                    .index_batch(Some(&ctx), &p.repo_id, &p.files, p.mode.index_mode())
                    .await
                    .map_err(|e| map_abort(&ctx, e))?;
                ctx.set_detail("indexed", serde_json::json!(counts.indexed));
                ctx.set_detail("skipped", serde_json::json!(counts.skipped));
                ctx.set_detail("failed", serde_json::json!(counts.failed));
                if counts.indexed == 0 && counts.failed == 0 {
                    // A binary upload and a no-op rename both land here.
                    return Ok(Outcome::idle(format!(
                        "nothing to index ({} skipped, {} gone)",
                        counts.skipped, counts.gone
                    )));
                }
                Ok(Outcome::success(
                    format!(
                        "Indexed {} file(s), skipped {}, failed {}",
                        counts.indexed,
                        counts.skipped + counts.gone,
                        counts.failed
                    ),
                    Some(counts.total()),
                ))
            }
        }
    }));

    if let Some(manager) = notification_manager {
        let manager = manager.clone();
        jobs.push(job(JobKey::TokenExpiryCheck, move |_ctx, _params| {
            let manager = manager.clone();
            async move {
                let report = manager.check_expired_tokens().await;
                Ok(if report.total() > 0 {
                    let mut message = format!("Dropped {} expired subscription(s)", report.expired);
                    if report.revoked > 0 {
                        message.push_str(&format!(" and {} revoked", report.revoked));
                    }
                    Outcome::success(message, Some(report.total()))
                } else {
                    Outcome::idle("no token has expired")
                })
            }
        }));
    }

    jobs.push(job(JobKey::PasswordCacheCleanup, {
        let manager = password_manager.clone();
        move |_ctx, _params| {
            let manager = manager.clone();
            async move {
                let count = manager.cleanup_expired_once().await;
                Ok(if count > 0 {
                    Outcome::success(
                        format!("Evicted {count} expired password cache entries"),
                        Some(count),
                    )
                } else {
                    Outcome::idle("no expired password cache entry")
                })
            }
        }
    }));

    // One pass for everything whose only record is an expiry date, plus the
    // request-private scratch directories a killed request leaves behind; one
    // part failing does not hide the others, and a part that is switched off (a
    // zero TTL) still says so.
    let gc_enabled = gc_config.enabled;
    jobs.push(job(JobKey::ExpiredDataCleanup, {
        let db = db.clone();
        let repos = repos.clone();
        let block_store = block_store.clone();
        let temp_file_manager = temp_file_manager.clone();
        move |ctx, _params| {
            let db = db.clone();
            let repos = repos.clone();
            let block_store = block_store.clone();
            let temp_file_manager = temp_file_manager.clone();
            async move {
                let now = chrono::Utc::now().timestamp();
                let temp_dir = temp_file_manager.temp_dir().to_path_buf();
                let mut parts: Vec<String> = Vec::new();
                let mut failures: Vec<String> = Vec::new();
                // Process-local facts worth saying that removed nothing durable.
                let mut notes: Vec<String> = Vec::new();
                let mut removed = 0u64;

                let mut part =
                    |label: &str, result: Result<u64, base::error::AppError>| match result {
                        Ok(count) => {
                            removed += count;
                            parts.push(format!("{count} {label}"));
                        }
                        Err(e) => failures.push(format!("{label} ({e})")),
                    };

                part(
                    "expired tokens",
                    crate::repository::token_cleanup::delete_expired_tokens(db.as_ref(), now).await,
                );
                part(
                    "unverified accounts",
                    repos
                        .user
                        .delete_unverified_older_than(
                            now - crate::service::auth::email_verification::UNVERIFIED_ACCOUNT_TTL_SECS,
                        )
                        .await,
                );
                part(
                    "expired share links",
                    repos.share_link.delete_expired(now).await,
                );
                part(
                    "expired upload links",
                    repos.upload_link.delete_expired(now).await,
                );
                // The activity feed is recent history, not an audit log: rows past
                // its retention window are dropped, and their detail rows follow by
                // foreign-key cascade.
                part(
                    "expired activities",
                    crate::service::activity::prune_activities(repos.as_ref(), now).await,
                );
                // The collector sweeps the upload ledger; with collection off it
                // would keep its rows forever, and the rows protect nothing there.
                // They are dropped on the collector's own horizon, so a later
                // `nanofile gc` finds the same table it would have.
                if !gc_enabled {
                    let cutoff = now - crate::fs::core::gc::GcManager::LEDGER_RETENTION_SECS;
                    part(
                        "expired block announcements",
                        repos.pending_block.drop_expired(cutoff).await,
                    );
                }
                // One unreadable library must not stop the sweep for the rest: the
                // count of unreadable libraries is part of the report.
                match crate::fs::core::prune_all_stale_file_locks(repos.as_ref(), db.as_ref())
                    .await
                {
                    Ok((count, unreadable)) => {
                        removed += count;
                        if unreadable > 0 {
                            parts.push(format!(
                                "{count} stale file locks ({unreadable} libraries unreadable)"
                            ));
                        } else {
                            parts.push(format!("{count} stale file locks"));
                        }
                    }
                    Err(e) => failures.push(format!("stale file locks ({e})")),
                }
                if temp_upload_ttl_hours > 0 {
                    let ttl = Duration::from_secs(temp_upload_ttl_hours.saturating_mul(3600));
                    let dropped = temp_file_manager
                        .cleanup_stale(&repos, ttl, &block_store)
                        .await;
                    removed += dropped as u64;
                    parts.push(format!("{dropped} abandoned uploads"));
                } else {
                    parts.push("temporary uploads never expire".to_string());
                }

                // OCR stills, face-scan copies, media-thumbnail inputs and staged
                // upload bodies are normally removed by their request guard. A
                // killed request cannot run that guard, so sweep what has been
                // sitting longer than the grace period; younger files may belong
                // to a request still in flight and are left for the next pass.
                let scratch_older_than = std::time::SystemTime::now()
                    - Duration::from_secs(crate::tasks::scratch::SCRATCH_GRACE_SECS);
                let scratch_removed =
                    crate::tasks::scratch::purge_abandoned_scratch(&temp_dir, scratch_older_than)
                        .await;
                removed += scratch_removed;
                parts.push(format!("{scratch_removed} abandoned scratch files"));

                let expired_reservations = repos.quota_cache.expire_stale();
                if expired_reservations > 0 {
                    // In-process cache entries, not persisted rows: they are not
                    // part of "removed", and a restart would have dropped them too.
                    notes.push(format!(
                        "{expired_reservations} process-local quota reservation(s)"
                    ));
                }

                let mut outcome = cleanup_outcome(&ctx, &parts, &failures, removed)?;
                if !notes.is_empty() {
                    outcome.message = format!("{} ({})", outcome.message, notes.join(", "));
                }
                Ok(outcome)
            }
        }
    }));

    // Manual repair pass for historical drift. Commits now update HEAD and size
    // atomically, but an instance upgraded from an older build can still carry a
    // stale `size`; this recomputes every library from its HEAD tree.
    jobs.push(job(JobKey::UsageReconcile, {
        let repos = repos.clone();
        move |ctx, _params| {
            let repos = repos.clone();
            async move {
                let all = repos.repo.find_all().await.map_err(JobFailure::App)?;
                let total = all.len() as u64;
                let mut repaired = 0u64;
                let mut changed = 0u64;
                for (index, snapshot) in all.iter().enumerate() {
                    ctx.report(index as u64, Some(total));
                    ctx.checkpoint().await?;
                    let Some(repo) = repos
                        .repo
                        .find_by_id(&snapshot.id)
                        .await
                        .map_err(JobFailure::App)?
                    else {
                        continue;
                    };
                    // Walking a large tree takes a while, so the walk runs outside
                    // the owner's quota lock: holding it there blocked every commit
                    // of that owner for the whole walk. The size is only written
                    // back if HEAD is still the one it was computed against.
                    let expected_head = repo.head_commit_id.clone();
                    let actual = crate::fs::core::compute_repo_size(&repos, &repo.id)
                        .await
                        .map_err(JobFailure::App)?;
                    let scope = repos.lock_quota(repo.owner_id).await;
                    let Some(current) = repos
                        .repo
                        .find_by_id(&repo.id)
                        .await
                        .map_err(JobFailure::App)?
                    else {
                        continue;
                    };
                    if current.head_commit_id != expected_head {
                        // A commit landed while the size was being computed, so
                        // the number is for an older tree: leave it to a later run
                        // rather than write drift back.
                        changed += 1;
                        continue;
                    }
                    if actual != current.size {
                        repos
                            .repo
                            .set_size(&repo.id, actual)
                            .await
                            .map_err(JobFailure::App)?;
                        repos.invalidate_quota(repo.owner_id);
                        repaired += 1;
                    }
                    drop(scope);
                    // The declared reaction to load: one library cannot be split,
                    // so the pass paces itself between libraries instead.
                    if let Some(pause) = reconcile_pause(ctx.budget()) {
                        ctx.sleep(pause).await?;
                    }
                }
                ctx.set_detail("checked", serde_json::json!(all.len()));
                ctx.set_detail("repaired", serde_json::json!(repaired));
                ctx.set_detail("changed", serde_json::json!(changed));
                let mut message = format!("Checked {} libraries, repaired {repaired}", all.len());
                if changed > 0 {
                    message.push_str(&format!(
                        "; {changed} kept their size: they changed during the pass"
                    ));
                }
                Ok(Outcome::success(message, Some(repaired)))
            }
        }
    }));

    // Garbage collection is registered only when it is switched on: a disabled
    // pass has no interval to show, and the switch is a restart-time setting.
    if gc_config.enabled {
        let mut policy = GcPolicy::new(gc_config.min_block_age_secs);
        let block_maintenance = block_maintenance.clone();
        // `Config::validate` has already rejected anything but the two known
        // words; the fallback here is the safe one, never the cheap one.
        policy.mode = gc_config.mode.parse().unwrap_or_default();
        policy.pending_ttl_secs = gc_config.pending_ttl_hours.saturating_mul(3600);
        policy.audit_interval_secs = gc_config.audit_interval_hours.saturating_mul(3600);
        jobs.push(job_with_trigger(
            JobKey::GarbageCollection,
            Trigger::Periodic {
                // `Config::validate` rejects a zero interval, but startup only
                // warns and carries on: clamp here too, so a bad value cannot
                // turn the pass into a once-a-second loop.
                interval_secs: gc_config.interval_hours.saturating_mul(3600).max(60),
                overlap: super::spec::OverlapPolicy::Skip,
            },
            {
                let repos = repos.clone();
                let block_store = block_store.clone();
                move |ctx, _params| {
                    let repos = repos.clone();
                    let block_store = block_store.clone();
                    let block_maintenance = block_maintenance.clone();
                    async move {
                        // The legacy-block conversion owns the store while it
                        // rewrites every block: a collection now would delete
                        // blocks out from under it. Skip this pass; the next
                        // tick finds the conversion finished.
                        let Some(_maintenance) = block_maintenance.try_hold() else {
                            return Ok(Outcome::success(
                                "skipped: a block conversion is rewriting the store",
                                None,
                            ));
                        };
                        // The pass checks in at every repository boundary, so it
                        // parks while the server is busy; a cancellation lands there.
                        let report = GcManager::garbage_collect_report(
                            &repos,
                            &block_store,
                            policy,
                            Some(&ctx),
                        )
                        .await
                        .map_err(|e| {
                            // The failure is opaque; the context knows it was a
                            // cancellation.
                            if ctx.is_cancelled() {
                                JobFailure::Cancelled
                            } else {
                                JobFailure::App(e)
                            }
                        })?;
                        let removed = report.total();
                        let mut message = if removed > 0 {
                            format!("GC removed {removed} unreferenced objects/blocks")
                        } else {
                            "GC completed: nothing to remove".to_string()
                        };
                        // A library is skipped rather than forced when it may still
                        // be uploading, and one library's damage must not hide the
                        // rest of the pass. Both are worth reporting, or an operator
                        // sees a growing disk and a successful job.
                        if report.busy_repos > 0 {
                            message.push_str(&format!("; {} libraries busy", report.busy_repos));
                        }
                        if report.failed_repos > 0 {
                            message
                                .push_str(&format!("; {} libraries failed", report.failed_repos));
                        }
                        if report.incomplete_repos > 0 {
                            message.push_str(&format!(
                                "; {} libraries incomplete",
                                report.incomplete_repos
                            ));
                        }
                        if report.moved_repos > 0 {
                            message.push_str(&format!(
                                "; {} libraries changed during the pass",
                                report.moved_repos
                            ));
                        }
                        ctx.set_detail("busy_repos", serde_json::json!(report.busy_repos));
                        ctx.set_detail("failed_repos", serde_json::json!(report.failed_repos));
                        ctx.set_detail(
                            "incomplete_repos",
                            serde_json::json!(report.incomplete_repos),
                        );
                        ctx.set_detail("moved_repos", serde_json::json!(report.moved_repos));
                        ctx.set_detail("audited_repos", serde_json::json!(report.audited_repos));
                        Ok(Outcome::success(message, (removed > 0).then_some(removed)))
                    }
                }
            },
        ));
    }

    // Registered as a manual job (it also runs once at startup) and only in
    // `Lazy` mode, where pre-existing plaintext blocks can exist. The pass
    // records each finished repository and skips a completed store on its
    // marker, so a restart continues instead of walking the store again.
    if enc_mode == BlockEncryptionMode::Lazy {
        let block_dir = block_dir.to_path_buf();
        let block_maintenance = block_maintenance.clone();
        jobs.push(job_with_trigger(
            JobKey::BlockEncryptionConvert,
            Trigger::Manual,
            {
                let block_store = block_store.clone();
                move |ctx, _params| {
                    let block_store = block_store.clone();
                    let block_dir = block_dir.clone();
                    let block_maintenance = block_maintenance.clone();
                    async move {
                        // Wait for a running collection rather than fail: this is
                        // the one-shot migration out of the lazy window, and a
                        // failed pass would leave the store there until a restart.
                        let _maintenance = block_maintenance.hold().await;
                        let report = BlockEncryptionConverter::convert_legacy_blocks(
                            &block_store,
                            &block_dir,
                            Some(&ctx),
                        )
                        .await
                        .map_err(|e| {
                            if ctx.is_cancelled() {
                                JobFailure::Cancelled
                            } else {
                                JobFailure::App(e)
                            }
                        })?;
                        Ok(if report.already_converted {
                            Outcome::success("already converted, skipped", None)
                        } else if report.blocks_converted == 0 {
                            Outcome::success("no legacy blocks to convert", None)
                        } else {
                            Outcome::success(
                                format!(
                                    "Converted {} legacy blocks ({} checked)",
                                    report.blocks_converted, report.blocks_checked
                                ),
                                Some(report.blocks_converted),
                            )
                        })
                    }
                }
            },
        ));
    }

    // The index committer is a durability deadline: it must run on time, so it
    // is never gated on load and never deferred.
    if let Some(idx) = indexer {
        jobs.push(job(JobKey::IndexCommit, {
            let idx = idx.clone();
            move |_ctx, _params| {
                let idx = idx.clone();
                async move {
                    if !idx.has_pending() {
                        return Ok(Outcome::idle("index clean, nothing to commit"));
                    }
                    tokio::task::spawn_blocking(move || idx.commit())
                        .await
                        .map_err(|e| {
                            JobFailure::App(base::error::AppError::internal(format!(
                                "background index commit task failed: {e}"
                            )))
                        })?
                        .map_err(JobFailure::App)?;
                    Ok(Outcome::success("index committed", None))
                }
            }
        }));
    }

    // Automatic people tags. The scan job is the upload/sync path; the
    // backfill pass catches images that predate the feature.
    if face_tags_enabled {
        jobs.push(job(JobKey::FaceTagScan, {
            let repos = repos.clone();
            let block_store = block_store.clone();
            let face_tags = face_tags.clone();
            move |ctx, params| {
                let repos = repos.clone();
                let block_store = block_store.clone();
                let face_tags = face_tags.clone();
                async move {
                    let p: IndexFilesParams = parse_params(params)?;
                    let targets: Vec<crate::service::face_tags::ScanTarget> = p
                        .files
                        .into_iter()
                        .map(|file| crate::service::face_tags::ScanTarget {
                            path: file.path,
                            fs_id: file.fs_id.unwrap_or_default(),
                        })
                        .collect();
                    let svc = crate::service::face_tags::FaceTagService::new(
                        repos,
                        block_store,
                        face_tags,
                    );
                    let counts = svc
                        .scan_paths(Some(&ctx), &p.repo_id, &targets)
                        .await
                        .map_err(|e| map_abort(&ctx, e))?;
                    ctx.set_detail("indexed", serde_json::json!(counts.indexed));
                    ctx.set_detail("skipped", serde_json::json!(counts.skipped));
                    ctx.set_detail("failed", serde_json::json!(counts.failed));
                    if counts.indexed == 0 && counts.failed == 0 {
                        return Ok(Outcome::idle(format!(
                            "checked {} image(s), no new faces",
                            counts.total()
                        )));
                    }
                    Ok(Outcome::success(
                        format!(
                            "Scanned {} image(s): tagged {}, skipped {}, failed {}",
                            counts.total(),
                            counts.indexed,
                            counts.skipped,
                            counts.failed
                        ),
                        Some(counts.total()),
                    ))
                }
            }
        }));

        if face_tags_config.face_tags.backfill_enabled {
            let cursor = Arc::new(std::sync::Mutex::new(0usize));
            jobs.push(job(JobKey::FaceTagBackfill, {
                let repos = repos.clone();
                let block_store = block_store.clone();
                let face_tags = face_tags.clone();
                let cursor = cursor.clone();
                move |ctx, _params| {
                    let repos = repos.clone();
                    let block_store = block_store.clone();
                    let face_tags = face_tags.clone();
                    let cursor = cursor.clone();
                    async move {
                        let svc = crate::service::face_tags::FaceTagService::new(
                            repos,
                            block_store,
                            face_tags,
                        );
                        let report = svc
                            .backfill_pass(Some(&ctx), &cursor)
                            .await
                            .map_err(|e| map_abort(&ctx, e))?;
                        Ok(finish_backfill(
                            &ctx,
                            report.files_checked,
                            report.repos_scanned,
                            report.counts.indexed,
                            report.counts.skipped,
                            report.counts.failed,
                            report.stale_deleted,
                            report.skipped_repos,
                            report.counts.total(),
                            "image",
                            "nothing to tag",
                            "tagged",
                        ))
                    }
                }
            }));
        } else {
            skipped.push(SkippedTask::job(
                JobKey::FaceTagBackfill,
                SkipReason::FaceTagsBackfillOff,
            ));
        }
    }
    if !face_tags_enabled {
        skipped.push(SkippedTask::job(
            JobKey::FaceTagScan,
            SkipReason::FaceTagsOff,
        ));
        skipped.push(SkippedTask::job(
            JobKey::FaceTagBackfill,
            SkipReason::FaceTagsOff,
        ));
    }

    // The low-load pass over files the index has never seen or whose document an
    // older extractor wrote; the cursor advances across repositories.
    if let Some(idx) = indexer.filter(|_| index_backfill_enabled) {
        let cursor = Arc::new(std::sync::Mutex::new(0usize));
        jobs.push(job(JobKey::IndexBackfill, {
            let repos = repos.clone();
            let block_store = block_store.clone();
            let idx = idx.clone();
            let cursor = cursor.clone();
            let index_config = index_config.clone();
            move |ctx, _params| {
                let repos = repos.clone();
                let block_store = block_store.clone();
                let idx = idx.clone();
                let cursor = cursor.clone();
                let index_config = index_config.clone();
                async move {
                    let svc = IndexService::new(repos, block_store, idx, index_config);
                    let report = svc
                        .backfill_pass(Some(&ctx), &cursor)
                        .await
                        .map_err(|e| map_abort(&ctx, e))?;
                    Ok(finish_backfill(
                        &ctx,
                        report.files_checked,
                        report.repos_scanned,
                        report.counts.indexed,
                        report.counts.skipped + report.counts.gone,
                        report.counts.failed,
                        report.stale_deleted,
                        report.skipped_repos,
                        report.counts.indexed,
                        "file",
                        "nothing to index",
                        "indexed",
                    ))
                }
            }
        }));
    }

    jobs.push(job(JobKey::ZipTaskCleanup, |_ctx, _params| async move {
        let dropped =
            crate::service::upload::zip_task::cleanup_expired(chrono::Utc::now().timestamp());
        Ok(if dropped > 0 {
            Outcome::success(
                format!("Dropped {dropped} expired zip downloads"),
                Some(dropped as u64),
            )
        } else {
            Outcome::idle("no zip download had expired")
        })
    }));

    // A job whose subsystem is switched off is not registered, which is
    // invisible; recording why lets the admin listing say so. The caller knows
    // whether notifications are off or merely missing their key, and the two are
    // different problems.
    if let Some(reason) = notification_skip {
        skipped.push(SkippedTask::job(JobKey::TokenExpiryCheck, reason));
        // A service, not a job: the registry page must say why the listener is
        // missing, just as it does for a job.
        skipped.push(SkippedTask::service(ServiceKey::EventListener, reason));
    }
    if !gc_config.enabled {
        skipped.push(SkippedTask::job(
            JobKey::GarbageCollection,
            SkipReason::GcDisabled,
        ));
    }
    if enc_mode != BlockEncryptionMode::Lazy {
        skipped.push(SkippedTask::job(
            JobKey::BlockEncryptionConvert,
            SkipReason::EncryptionNotLazy,
        ));
    }
    if indexer.is_none() {
        // An enabled index that could not be opened is not the same thing as an
        // index the operator switched off; the page must not conflate them.
        let reason = if index_enabled {
            SkipReason::IndexUnavailable
        } else {
            SkipReason::IndexOff
        };
        skipped.push(SkippedTask::job(JobKey::IndexCommit, reason));
        skipped.push(SkippedTask::job(JobKey::IndexBackfill, reason));
    } else if !index_backfill_enabled {
        skipped.push(SkippedTask::job(
            JobKey::IndexBackfill,
            SkipReason::IndexBackfillOff,
        ));
    }
    // Install first: it replaces the generation's job set *and* clears the
    // service listing, so anything registered before it would be forgotten.
    tasks.install(jobs, shutdown)?;

    for task in skipped {
        tasks.record_skipped(task);
    }

    // Read back the previous process's last verdicts and unfinished runs; spawned
    // rather than awaited because this runs from a synchronous constructor.
    {
        let tasks = tasks.clone();
        tokio::spawn(async move {
            tasks.seed_stats_from_journal().await;
            tasks.recover().await;
        });
    }

    // The outbox worker is a service, not a job: a loop with no owner, no
    // progress and no terminal state; a queued message wakes it immediately.
    if let Some(mail) = mail {
        let mail = mail.clone();
        tasks.spawn_service(ServiceKey::MailOutbox, move |token| async move {
            loop {
                if !mail.config_enabled() {
                    // Nothing can be sent, so wait for the setting to change
                    // (which nudges) or for the tick.
                    tokio::select! {
                        _ = token.cancelled() => break,
                        _ = mail.wait_for_nudge() => continue,
                        _ = tokio::time::sleep(MAIL_RETRY_TICK) => continue,
                    }
                }
                match mail.drain_once().await {
                    Ok(report) => tracing::debug!(
                        attempted = report.attempted(),
                        delivered = report.delivered,
                        "drained the outbox"
                    ),
                    // A database failure is worth a line and a retry, not a dead worker.
                    Err(e) => tracing::warn!("could not drain the outbox: {e}"),
                }
                tokio::select! {
                    _ = token.cancelled() => break,
                    _ = mail.wait_for_nudge() => {}
                    _ = tokio::time::sleep(MAIL_RETRY_TICK) => {}
                }
            }
            tracing::info!(service = ServiceKey::MailOutbox.as_str(), "service stopped");
        });
    }

    // An event listener: a service, so it gets a lifecycle rather than a record.
    if let Some(manager) = notification_manager {
        let manager = manager.clone();
        tasks.spawn_service(ServiceKey::EventListener, move |token| async move {
            manager.run_event_listener(token).await;
        });
    }

    Ok(())
}

/// What an expired-data pass reports: every part is named, including one that
/// could not be run, so a failed part never hides what the others did.
///
/// Only a pass where every part failed is a failed run. A partial pass already
/// committed the deletions it did make, so it reports success with the failures
/// named and keeps its count: marking it failed would both hide the work done and
/// drop the only number that says how much was cleaned up.
fn cleanup_outcome(
    ctx: &crate::tasks::context::JobContext,
    parts: &[String],
    failures: &[String],
    removed: u64,
) -> Result<Outcome, JobFailure> {
    if !failures.is_empty() {
        ctx.set_detail("failed_parts", serde_json::json!(failures.len()));
        if parts.is_empty() {
            return Err(JobFailure::App(base::error::AppError::Internal(format!(
                "could not clean up {}",
                failures.join(", ")
            ))));
        }
        return Ok(Outcome::success(
            format!(
                "Removed {}; could not clean up {}",
                parts.join(", "),
                failures.join(", ")
            ),
            Some(removed),
        ));
    }
    Ok(if removed > 0 {
        Outcome::success(format!("Removed {}", parts.join(", ")), Some(removed))
    } else {
        Outcome::idle(format!("nothing had expired: {}", parts.join(", ")))
    })
}

/// The request payload the copy/move handlers submit.
#[derive(serde::Deserialize)]
struct BatchParams {
    repo_id: String,
    src_dir: String,
    dst_dir: String,
    file_names: Vec<String>,
    email: String,
}

fn parse_params<T: serde::de::DeserializeOwned>(
    params: crate::tasks::run::Params,
) -> Result<T, JobFailure> {
    serde_json::from_value(params).map_err(|e| {
        JobFailure::App(base::error::AppError::BadRequest(format!(
            "invalid job params: {e}"
        )))
    })
}

/// The files a mutation submitted for indexing.
#[derive(serde::Deserialize)]
struct IndexFilesParams {
    repo_id: String,
    #[serde(default)]
    files: Vec<crate::service::index::IndexTarget>,
    /// What "already done" means for this batch. A path change only fills the
    /// gaps the move left; the default refreshes the named files.
    #[serde(default)]
    mode: ScheduledIndexMode,
}

/// The indexing mode a scheduled batch carries.
#[derive(serde::Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ScheduledIndexMode {
    #[default]
    Explicit,
    Backfill,
}

impl ScheduledIndexMode {
    fn index_mode(self) -> crate::service::index::IndexMode {
        match self {
            Self::Explicit => crate::service::index::IndexMode::Explicit,
            Self::Backfill => crate::service::index::IndexMode::Backfill,
        }
    }
}

/// The submitting user a request-scoped job needs.
///
/// Copy, move and rebuild are somebody's request: acting as user 0 would
/// misattribute the activity and check the wrong permissions, so a run without
/// an owner is an error rather than a silent default.
fn owner_of(ctx: &crate::tasks::context::JobContext) -> Result<i32, JobFailure> {
    ctx.owner().ok_or_else(|| {
        JobFailure::App(base::error::AppError::internal(
            "the job has no submitting user",
        ))
    })
}

/// What a full rebuild reports./// What a full rebuild reports.
///
/// A partial pass is a success with the failures named: the files it did index
/// are in place, and failing the run would hide them. A pass that indexed nothing
/// and failed everything is a failure, so an extractor that stopped working is
/// visible as one rather than as "completed".
fn reindex_outcome(outcome: &crate::service::index::IndexCounts) -> Result<Outcome, JobFailure> {
    let skipped = outcome.skipped + outcome.gone;
    if outcome.indexed == 0 && outcome.failed > 0 {
        return Err(JobFailure::App(base::error::AppError::Internal(format!(
            "could not index any file: {} failed",
            outcome.failed
        ))));
    }
    Ok(Outcome::success(
        format!(
            "Indexed {} files, skipped {skipped}, failed {}",
            outcome.indexed, outcome.failed
        ),
        Some(outcome.indexed),
    ))
}

/// How long a usage reconcile waits between libraries under load.
///
/// The job declares `SpikePolicy::Throttle`, and one library is its indivisible
/// unit: pacing between libraries is the only way to slow the pass down without
/// leaving a library half-repaired.
fn reconcile_pause(budget: f32) -> Option<std::time::Duration> {
    let budget = budget.clamp(0.0, 1.0);
    if budget >= 1.0 {
        return None;
    }
    Some(std::time::Duration::from_millis(
        ((1.0 - budget) as f64 * 250.0) as u64 + 1,
    ))
}

/// Map a pass that stopped at a checkpoint onto a cancellation: the pipeline
/// reports an abort as opaque, and only the job body knows it was cancelled.
/// Shared tail of the two backfill jobs.
///
/// The index and face-tag passes report the same counters and the same three
/// outcomes; only the nouns, the idle verb and which counter counts as progress
/// differ. Their task bodies were mirrors of each other, so a wording or detail
/// change had to be made twice.
#[allow(clippy::too_many_arguments)]
fn finish_backfill(
    ctx: &crate::tasks::context::JobContext,
    files_checked: u64,
    repos_scanned: u64,
    indexed: u64,
    skipped: u64,
    failed: u64,
    stale_deleted: u64,
    skipped_repos: u64,
    progress: u64,
    unit: &str,
    idle_verb: &str,
    done_verb: &str,
) -> Outcome {
    ctx.set_detail("checked", serde_json::json!(files_checked));
    ctx.set_detail("repos", serde_json::json!(repos_scanned));
    ctx.set_detail("indexed", serde_json::json!(indexed));
    ctx.set_detail("stale", serde_json::json!(stale_deleted));
    ctx.set_detail("skipped_repos", serde_json::json!(skipped_repos));
    // A pass that only cleaned up documents, or that could not read a library,
    // still did something worth recording; "nothing to do" means all three
    // counters are zero.
    if indexed == 0 && failed == 0 && stale_deleted == 0 && skipped_repos == 0 {
        return Outcome::idle(format!(
            "checked {files_checked} {unit}(s) in {repos_scanned} librar(ies), {idle_verb}"
        ));
    }
    let mut message = format!(
        "Checked {files_checked} {unit}(s) in {repos_scanned} librar(ies): \
         {done_verb} {indexed}, skipped {skipped}, failed {failed}"
    );
    if stale_deleted > 0 {
        message.push_str(&format!("; removed {stale_deleted} stale document(s)"));
    }
    if skipped_repos > 0 {
        message.push_str(&format!(
            "; {skipped_repos} librar(y/ies) could not be read"
        ));
    }
    Outcome::success(message, Some(progress))
}

fn map_abort(ctx: &crate::tasks::context::JobContext, e: base::error::AppError) -> JobFailure {
    if ctx.is_cancelled() {
        JobFailure::Cancelled
    } else {
        JobFailure::App(e)
    }
}

/// Pair a catalog policy with a body, keeping the catalog's trigger.
fn job<F, Fut>(key: JobKey, run: F) -> RegisteredJob
where
    F: Fn(crate::tasks::context::JobContext, crate::tasks::run::Params) -> Fut
        + Send
        + Sync
        + 'static,
    Fut: std::future::Future<Output = Result<Outcome, JobFailure>> + Send + 'static,
{
    RegisteredJob::new(super::catalog::policy(key), into_run_fn(run))
}

/// Pair a catalog policy with a body, replacing the trigger.
fn job_with_trigger<F, Fut>(key: JobKey, trigger: Trigger, run: F) -> RegisteredJob
where
    F: Fn(crate::tasks::context::JobContext, crate::tasks::run::Params) -> Fut
        + Send
        + Sync
        + 'static,
    Fut: std::future::Future<Output = Result<Outcome, JobFailure>> + Send + 'static,
{
    let mut spec: JobSpec = super::catalog::policy(key);
    spec.trigger = trigger;
    RegisteredJob::new(spec, into_run_fn(run))
}

/// Erase a body's concrete future type into the boxed [`JobRunFn`].
///
/// [`JobRunFn`]: super::spec::JobRunFn
fn into_run_fn<F, Fut>(run: F) -> super::spec::JobRunFn
where
    F: Fn(crate::tasks::context::JobContext, crate::tasks::run::Params) -> Fut
        + Send
        + Sync
        + 'static,
    Fut: std::future::Future<Output = Result<Outcome, JobFailure>> + Send + 'static,
{
    Arc::new(move |ctx, params| Box::pin(run(ctx, params)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::run::JobState;

    /// Every part is named, so the report says what the pass looked at.
    #[test]
    fn a_pass_that_removed_something_reports_each_part() {
        let ctx = crate::tasks::test_support::cancelled_context();
        let parts = vec![
            "3 expired tokens".to_string(),
            "2 expired share links".to_string(),
        ];
        let outcome = cleanup_outcome(&ctx, &parts, &[], 5).unwrap();
        assert_eq!(
            outcome.message,
            "Removed 3 expired tokens, 2 expired share links"
        );
        assert_eq!(outcome.processed, Some(5));
        assert!(!outcome.idle);
    }

    /// Nothing expired is not nothing checked: the idle report still names every
    /// part, including one that is switched off.
    #[test]
    fn a_pass_with_nothing_to_do_says_what_it_checked() {
        let ctx = crate::tasks::test_support::cancelled_context();
        let parts = vec![
            "0 expired tokens".to_string(),
            "temporary uploads never expire".to_string(),
        ];
        let outcome = cleanup_outcome(&ctx, &parts, &[], 0).unwrap();
        assert!(outcome.idle);
        assert_eq!(
            outcome.message,
            "nothing had expired: 0 expired tokens, temporary uploads never expire"
        );
    }

    /// One part failing must not hide what the others did. The deletions the
    /// pass did make are already committed, so the run succeeds and keeps its
    /// count while naming the part that failed.
    #[test]
    fn a_failing_part_does_not_hide_the_others() {
        let ctx = crate::tasks::test_support::cancelled_context();
        let parts = vec!["3 expired tokens".to_string()];
        let failures = vec!["expired share links (the database is locked)".to_string()];
        let outcome = cleanup_outcome(&ctx, &parts, &failures, 3).unwrap();
        assert!(!outcome.idle);
        assert_eq!(outcome.processed, Some(3));
        assert!(
            outcome.message.contains("3 expired tokens"),
            "{}",
            outcome.message
        );
        assert!(
            outcome
                .message
                .contains("expired share links (the database is locked)"),
            "{}",
            outcome.message
        );
    }

    /// A pass where nothing could be cleaned up is a failure, and its message
    /// names every part that failed.
    #[test]
    fn a_pass_that_cleaned_up_nothing_fails() {
        let ctx = crate::tasks::test_support::cancelled_context();
        let failures = vec![
            "expired tokens (the database is locked)".to_string(),
            "stale file locks (the database is locked)".to_string(),
        ];
        let failure = cleanup_outcome(&ctx, &[], &failures, 0).unwrap_err();
        let JobState::Failed(message) = failure.into_state() else {
            panic!("a pass that cleaned nothing is a failed run");
        };
        assert!(message.contains("expired tokens"), "{message}");
        assert!(message.contains("stale file locks"), "{message}");
    }

    /// A pass that only dropped documents whose path left the tree did work; it
    /// must not read as "nothing to index" and leave no record.
    #[test]
    fn a_pass_that_only_cleaned_up_is_not_idle() {
        let ctx = crate::tasks::test_support::cancelled_context();
        let outcome = finish_backfill(
            &ctx,
            10,
            1,
            0,
            0,
            0,
            3,
            0,
            0,
            "file",
            "nothing to index",
            "indexed",
        );
        assert!(!outcome.idle);
        assert!(
            outcome.message.contains("removed 3 stale"),
            "{}",
            outcome.message
        );
    }

    /// A library the pass could not read is reported rather than silently
    /// leaving its documents unmaintained.
    #[test]
    fn a_pass_that_could_not_read_a_library_says_so() {
        let ctx = crate::tasks::test_support::cancelled_context();
        let outcome = finish_backfill(
            &ctx,
            10,
            1,
            0,
            0,
            0,
            0,
            2,
            0,
            "file",
            "nothing to index",
            "indexed",
        );
        assert!(!outcome.idle);
        assert!(
            outcome.message.contains("could not be read"),
            "{}",
            outcome.message
        );
    }

    /// A tick that found nothing and lost nothing is still the idle pass it was.
    #[test]
    fn a_pass_with_nothing_to_report_is_still_idle() {
        let ctx = crate::tasks::test_support::cancelled_context();
        let outcome = finish_backfill(
            &ctx,
            10,
            1,
            0,
            0,
            0,
            0,
            0,
            0,
            "file",
            "nothing to index",
            "indexed",
        );
        assert!(outcome.idle);
    }

    /// The declared throttle is real: full budget is full speed, a busy server
    /// paces the pass between libraries.
    #[test]
    fn a_busy_server_slows_the_reconcile_between_libraries() {
        assert_eq!(reconcile_pause(1.0), None, "a calm server runs flat out");
        let half = reconcile_pause(0.5).expect("half budget pauses");
        assert_eq!(half.as_millis(), 126);
        let none = reconcile_pause(0.0).expect("no budget still moves");
        assert_eq!(none.as_millis(), 251);
    }

    /// A partial rebuild keeps its count and names the failures, while a rebuild
    /// that indexed nothing at all is a failed run.
    #[test]
    fn a_rebuild_reports_its_failures() {
        use crate::service::index::IndexCounts;

        let partial = reindex_outcome(&IndexCounts {
            indexed: 7,
            skipped: 2,
            failed: 3,
            gone: 1,
        })
        .expect("the documents that were indexed are in place");
        assert!(!partial.idle);
        assert_eq!(partial.processed, Some(7), "only indexed files count");
        assert!(partial.message.contains("failed 3"), "{}", partial.message);
        assert!(partial.message.contains("skipped 3"), "{}", partial.message);

        let nothing = reindex_outcome(&IndexCounts {
            indexed: 0,
            skipped: 0,
            failed: 4,
            gone: 0,
        });
        let Err(failure) = nothing else {
            panic!("a rebuild that indexed nothing must fail");
        };
        let JobState::Failed(message) = failure.into_state() else {
            panic!("a rebuild that indexed nothing is a failed run");
        };
        assert!(message.contains("failed"), "{message}");
    }
}
