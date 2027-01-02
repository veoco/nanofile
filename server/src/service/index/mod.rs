//! The full-text index pipeline: read a file, extract its text, record the
//! result and the state that says what was recorded.
//!
//! Every path that wants a file indexed goes through here — the per-upload task,
//! a sync batch, the manual re-index endpoint and the low-load backfill — and
//! they differ only in where the file list comes from and whether the work may
//! park under load.
//!
//! The index is derived data: a file that cannot be read is counted and logged,
//! never a reason to fail the request that scheduled the work. A *backfill* must
//! not touch a document a client pinned by hand (`/api/index-file-text/`) or
//! re-read a file it already processed. An *explicit* request refreshes even a
//! pinned document.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures::StreamExt;
use tokio::sync::Semaphore;

use crate::indexer::extract;
use crate::indexer::{DocMeta, TextIndexer, collect_tree_entries_under};
use crate::repository::Repositories;
use crate::sandbox::worker;
use crate::tasks::context::JobContext;
use crate::tasks::run::JobFailure;
use crate::tasks::spec::JobKey;
use crate::tasks::{Origin, TaskSystem};
use base::error::AppError;
use infra::storage::DynBlockStorage;

const CONCURRENCY: usize = 8;

const BACKFILL_BUDGET: Duration = Duration::from_secs(20);

pub const BATCH_FILES: usize = 256;

/// Returned when a pass stopped at a checkpoint rather than finishing; the job
/// body maps it back onto a cancellation, as the repository reindex does.
pub const ABORTED: &str = "indexing stopped at a checkpoint";

/// How many documents may be parsed at once, process-wide: one file can hold its
/// whole document in memory on top of its own caches and a batch keeps
/// [`CONCURRENCY`] files in flight, so this bounds large parses. Callers queue.
const STRUCTURED_CONCURRENCY: usize = 2;

static STRUCTURED_GATE: OnceLock<Arc<Semaphore>> = OnceLock::new();

fn structured_gate() -> &'static Arc<Semaphore> {
    STRUCTURED_GATE.get_or_init(|| Arc::new(Semaphore::new(STRUCTURED_CONCURRENCY)))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IndexTarget {
    /// Repo-absolute path with a leading `/`.
    pub path: String,
    /// The entry's content or directory-object identity, when the caller already
    /// knows it. A caller that does not (the manual endpoint) leaves this unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs_id: Option<String>,
    /// Whether this target is a directory. A scheduled change from a tree walk
    /// knows it; a single-file upload does not.
    #[serde(default)]
    pub is_dir: bool,
    #[serde(default)]
    pub mtime: i64,
    #[serde(default)]
    pub size: u64,
}

impl IndexTarget {
    pub fn new(path: impl Into<String>, fs_id: Option<String>) -> Self {
        Self {
            path: path.into(),
            fs_id,
            is_dir: false,
            mtime: 0,
            size: 0,
        }
    }

    /// A target straight from a subtree walk, with the metadata the schedule
    /// already carries.
    pub fn from_tree(entry: &crate::indexer::TreeEntry) -> Self {
        Self {
            path: entry.path.clone(),
            fs_id: Some(entry.fs_id.clone()),
            is_dir: entry.is_dir,
            mtime: entry.mtime,
            size: entry.size.max(0) as u64,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IndexCounts {
    pub indexed: u64,
    /// Files examined and deliberately not indexed (binary, unsupported).
    pub skipped: u64,
    /// Files whose read or extraction failed; the backfill retries them.
    pub failed: u64,
    pub gone: u64,
}

impl IndexCounts {
    pub fn total(&self) -> u64 {
        self.indexed + self.skipped + self.failed + self.gone
    }

    pub fn add(&mut self, other: IndexCounts) {
        self.indexed += other.indexed;
        self.skipped += other.skipped;
        self.failed += other.failed;
        self.gone += other.gone;
    }
}

/// Why a batch is being indexed, which decides what "already done" means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexMode {
    /// The caller is saying these paths changed. A document a client pinned by
    /// hand is refreshed; an unchanged document is still skipped.
    Explicit,
    /// An automatic pass. A pinned document is never touched: the client knows
    /// the format better than the extractor does.
    Backfill,
    /// Rebuild: re-read and rewrite every file, whatever the index already says.
    Force,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OneOutcome {
    Indexed,
    Skipped,
    /// The read or extraction failed; a failed document was recorded.
    Failed,
    Gone,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BackfillReport {
    pub repos_scanned: u64,
    pub files_checked: u64,
    pub counts: IndexCounts,
    /// Documents removed because the HEAD tree no longer holds their path.
    pub stale_deleted: u64,
    /// Libraries this pass could not read; they are reported rather than
    /// silently leaving their documents unmaintained.
    pub skipped_repos: u64,
}

/// The read → extract → write pipeline over one index.
#[derive(Clone)]
pub struct IndexService {
    repos: Arc<Repositories>,
    block_store: DynBlockStorage,
    indexer: TextIndexer,
    /// The live snapshot: `[ocr]` can be switched on without a restart, and the
    /// next backfill pass picks existing images up.
    config: infra::settings::RuntimeConfig,
}

impl IndexService {
    pub fn new(
        repos: Arc<Repositories>,
        block_store: DynBlockStorage,
        indexer: TextIndexer,
        config: infra::settings::RuntimeConfig,
    ) -> Self {
        Self {
            repos,
            block_store,
            indexer,
            config,
        }
    }

    pub fn indexer(&self) -> &TextIndexer {
        &self.indexer
    }

    /// Index one file, resolving its content identity from the repo tree; used by
    /// the manual single-file re-index endpoint, where the caller has a path only.
    pub async fn index_path(&self, repo_id: &str, path: &str) -> Result<OneOutcome, AppError> {
        let head_root = self.head_root(repo_id).await?;
        let target = IndexTarget::new(path, None);
        self.index_one(None, repo_id, &target, &head_root).await
    }

    /// Index the given files with bounded concurrency, checking in before each read
    /// so the pass parks while the server is busy. `mode` selects what "already
    /// done" means; see [`IndexMode`].
    pub async fn index_batch(
        &self,
        ctx: Option<&JobContext>,
        repo_id: &str,
        targets: &[IndexTarget],
        mode: IndexMode,
    ) -> Result<IndexCounts, AppError> {
        let mut counts = IndexCounts::default();
        if targets.is_empty() {
            return Ok(counts);
        }

        let head_root = match self.head_root(repo_id).await {
            Ok(root) => root,
            // A repository that has gone away is no error for a derived index.
            Err(e) => {
                tracing::debug!("cannot index {repo_id}: {e}");
                counts.gone = targets.len() as u64;
                return Ok(counts);
            }
        };

        // Drop the files this repo already has a current document for: no block read,
        // no tokenization.
        let paths: Vec<String> = targets.iter().map(|t| t.path.clone()).collect();
        let states = self.indexer.doc_states(repo_id, &paths)?;
        let now = chrono::Utc::now().timestamp();
        let ocr_on = self.config.get().ocr.enabled;
        // An image or scanned PDF that was skipped before OCR was enabled has a
        // `Skipped` state that is current at this extractor version. When OCR is
        // on, re-examine those files once; OCR then records `Indexed` or
        // `NoText`, and the pass converges instead of re-reading them forever.
        let ocr_worth_retry = |target: &IndexTarget, state: &crate::indexer::DocState| {
            ocr_on
                && (crate::ocr::is_image(&target.path) || crate::ocr::is_pdf(&target.path))
                && state.status == crate::indexer::DocStatus::Skipped
                && !state.is_manual()
        };
        let work: Vec<IndexTarget> = targets
            .iter()
            .filter(|target| {
                if mode == IndexMode::Force {
                    return true;
                }
                // Content identity unknown: the only safe answer is "look".
                let Some(fs_id) = target.fs_id.as_deref().filter(|id| !id.is_empty()) else {
                    return true;
                };
                if target.is_dir {
                    // A directory document only has to exist: its mtime changes
                    // whenever a child is written, which must not rewrite it on
                    // every pass. Moves/renames carry the document explicitly.
                    return match states.get(&target.path) {
                        Some(state) => {
                            !matches!(state.status, crate::indexer::DocStatus::Dir)
                                || state.extractor_version
                                    != crate::indexer::extract::EXTRACTOR_VERSION
                        }
                        None => true,
                    };
                }
                match states.get(&target.path) {
                    // An explicit request refreshes even a hand-pinned document; a
                    // backfill leaves those alone.
                    Some(state) if mode == IndexMode::Explicit => {
                        state.is_manual()
                            || !state.is_current(fs_id, now)
                            || ocr_worth_retry(target, state)
                    }
                    Some(state) => !state.is_current(fs_id, now) || ocr_worth_retry(target, state),
                    None => true,
                }
            })
            .cloned()
            .collect();

        if work.is_empty() {
            return Ok(counts);
        }

        // A fresh upload must be findable by name before extraction finishes.
        // The write is tiny (no content) and the extraction below replaces it.
        if mode == IndexMode::Explicit {
            for target in &work {
                if target.is_dir {
                    continue;
                }
                let Some(fs_id) = target.fs_id.as_deref().filter(|id| !id.is_empty()) else {
                    continue;
                };
                let filename = target
                    .path
                    .rsplit_once('/')
                    .map_or(target.path.as_str(), |(_, name)| name);
                if let Err(e) = self
                    .indexer
                    .mark_pending_async(repo_id, &target.path, filename, fs_id)
                    .await
                {
                    tracing::warn!(
                        "indexing {}: cannot write the pending name: {e}",
                        target.path
                    );
                }
            }
        }

        let width = (CONCURRENCY as f32 * ctx.map_or(1.0, JobContext::budget))
            .max(1.0)
            .round() as usize;
        let total = work.len() as u64;
        let mut done = 0u64;
        let stream = futures::stream::iter(work.into_iter().map(|target| {
            let svc = self.clone();
            let repo_id = repo_id.to_string();
            let head_root = head_root.clone();
            let ctx = ctx.cloned();
            async move {
                if target.is_dir {
                    svc.index_directory(&repo_id, &target).await
                } else {
                    svc.index_one(ctx.as_ref(), &repo_id, &target, &head_root)
                        .await
                }
            }
        }))
        .buffer_unordered(width.max(1));

        futures::pin_mut!(stream);
        while let Some(result) = stream.next().await {
            match result? {
                OneOutcome::Indexed => counts.indexed += 1,
                OneOutcome::Skipped => counts.skipped += 1,
                OneOutcome::Failed => counts.failed += 1,
                OneOutcome::Gone => counts.gone += 1,
            }
            done += 1;
            if let Some(ctx) = ctx {
                ctx.report(done, Some(total));
            }
        }
        Ok(counts)
    }

    /// Rebuild a repository's index. Every file in HEAD is read and rewritten, so
    /// `indexed` is the number of files the library holds; skipping is the
    /// *backfill*'s job, and a rebuild that skipped files would report zero.
    pub async fn reindex_repo(
        &self,
        ctx: Option<&JobContext>,
        repo_id: &str,
    ) -> Result<IndexCounts, AppError> {
        let head_root = self.head_root(repo_id).await?;
        if head_root == infra::common::EMPTY_SHA1 {
            return Ok(IndexCounts::default());
        }
        let entries = collect_tree_entries_under(&self.repos, repo_id, &head_root, "", ctx).await?;
        let targets: Vec<IndexTarget> = entries.iter().map(IndexTarget::from_tree).collect();
        self.index_batch(ctx, repo_id, &targets, IndexMode::Force)
            .await
    }

    /// Look at one repository's files and index whatever is missing or stale.
    ///
    /// The pass advances `cursor` so on a busy server every repository is reached
    /// rather than the first one being retried forever.
    pub async fn backfill_pass(
        &self,
        ctx: Option<&JobContext>,
        cursor: &Arc<Mutex<usize>>,
    ) -> Result<BackfillReport, AppError> {
        let mut report = BackfillReport::default();
        let mut repos = self.repos.repo.find_all().await?;
        repos.sort_by(|a, b| a.id.cmp(&b.id));
        if repos.is_empty() {
            return Ok(report);
        }

        let start = *cursor.lock().unwrap_or_else(|e| e.into_inner()) % repos.len();
        let deadline = Instant::now() + BACKFILL_BUDGET;

        let repo_count = repos.len() as u64;
        for offset in 0..repos.len() {
            let index = (start + offset) % repos.len();
            let repo = &repos[index];

            if ctx.is_some_and(JobContext::is_cancelled) {
                return Err(AppError::OperationFailed(ABORTED.into()));
            }
            if Instant::now() >= deadline {
                break;
            }
            // Advance only once this repository is actually going to be looked
            // at. Advancing before the checks above skipped whichever library
            // followed an over-budget one, on every pass: its cursor was already
            // past the library it never reached.
            *cursor.lock().unwrap_or_else(|e| e.into_inner()) = (index + 1) % repos.len();
            if let Some(ctx) = ctx {
                // Liveness per library, so the watchdog sees a pass that is
                // working through a large set rather than one long silence.
                ctx.report(report.repos_scanned, Some(repo_count));
            }

            if repo.head_commit_id.is_none() {
                continue;
            }
            let root = match self.head_root(&repo.id).await {
                Ok(root) => root,
                Err(e) => {
                    tracing::warn!(repo_id = %repo.id, "cannot read the library's head: {e}");
                    report.skipped_repos += 1;
                    continue;
                }
            };
            if root == infra::common::EMPTY_SHA1 {
                continue;
            }
            report.repos_scanned += 1;

            let entries =
                match collect_tree_entries_under(&self.repos, &repo.id, &root, "", ctx).await {
                    Ok(entries) => entries,
                    Err(e) => {
                        tracing::warn!(
                            repo_id = %repo.id,
                            "cannot walk the library's tree: {e}"
                        );
                        report.skipped_repos += 1;
                        continue;
                    }
                };
            report.files_checked += entries.iter().filter(|entry| !entry.is_dir).count() as u64;

            // Reverse reconciliation: a delete/rename whose best-effort cleanup
            // failed leaves a document that reindex and backfill otherwise only
            // add around. Compare the index's paths with the HEAD tree and drop
            // whatever the tree no longer holds.
            let stale = {
                let head_paths: std::collections::HashSet<&str> =
                    entries.iter().map(|entry| entry.path.as_str()).collect();
                match self.indexer.list_reconcilable_paths_async(&repo.id).await {
                    Ok(indexed) => Some(
                        indexed
                            .into_iter()
                            .filter(|path| !head_paths.contains(path.as_str()))
                            .collect::<Vec<String>>(),
                    ),
                    Err(e) => {
                        tracing::warn!(
                            repo_id = %repo.id,
                            "could not list indexed paths for reconciliation: {e}"
                        );
                        None
                    }
                }
            };
            if let Some(stale) = stale
                && !stale.is_empty()
            {
                match self.indexer.delete_files(&repo.id, &stale).await {
                    Ok(()) => {
                        report.stale_deleted += stale.len() as u64;
                        tracing::info!(
                            repo_id = %repo.id,
                            paths = stale.len(),
                            "removed stale full-text index documents"
                        );
                    }
                    Err(e) => tracing::warn!(
                        repo_id = %repo.id,
                        "could not remove stale index documents: {e}"
                    ),
                }
            }

            let targets: Vec<IndexTarget> = entries.iter().map(IndexTarget::from_tree).collect();
            report.counts.add(
                self.index_batch(ctx, &repo.id, &targets, IndexMode::Backfill)
                    .await?,
            );
        }
        Ok(report)
    }

    /// Index one directory entry: no extraction, no content, name and metadata only.
    async fn index_directory(
        &self,
        repo_id: &str,
        target: &IndexTarget,
    ) -> Result<OneOutcome, AppError> {
        let Some(fs_id) = target.fs_id.as_deref().filter(|id| !id.is_empty()) else {
            return Ok(OneOutcome::Gone);
        };
        let filename = target
            .path
            .rsplit_once('/')
            .map_or(target.path.as_str(), |(_, name)| name);
        self.indexer
            .index_dir_async(repo_id, &target.path, filename, fs_id, target.mtime)
            .await?;
        Ok(OneOutcome::Indexed)
    }

    /// Index one file: resolve its identity, read what its format needs, record the outcome.
    async fn index_one(
        &self,
        ctx: Option<&JobContext>,
        repo_id: &str,
        target: &IndexTarget,
        head_root: &str,
    ) -> Result<OneOutcome, AppError> {
        checkpoint(ctx).await?;

        let path = &target.path;
        let filename = path.rsplit_once('/').map(|(_, name)| name).unwrap_or(path);

        // A target that carries an fs_id was produced before this batch ran, and
        // the tree may have moved since: a queued `IndexFiles` batch can outlive
        // the delete or rename of its path by seconds. Resolve against the HEAD
        // this batch read (not the one from submit time) and index what is there
        // now; a path that no longer exists is a stale document to drop, never one
        // to write for the old content. A move after that read is left to the
        // backfill's reconciliation.
        let (fs_id, resolved_mtime, resolved_size) =
            match crate::fs::core::resolve_file_entry_with_head(
                &self.repos,
                repo_id,
                head_root,
                path,
            )
            .await
            {
                Ok(Some((current, false, size, mtime))) => (current, mtime, size),
                // A path that is now a directory, or has disappeared: remove any
                // document left behind. Without this a best-effort delete that raced
                // this batch would keep the old content searchable until a reindex.
                Ok(_) | Err(_) => {
                    if let Err(e) = self.indexer.delete_file_async(repo_id, path).await {
                        tracing::warn!("indexing {path}: cannot drop a stale document: {e}");
                    }
                    return Ok(OneOutcome::Gone);
                }
            };

        let file_data = match crate::fs::core::read_fs_file_data(&self.repos, repo_id, &fs_id).await
        {
            Ok(data) => data,
            // Not `Gone`: the file exists, its block could not be read. A retry
            // (the backfill, or another explicit pass) can still index it, and
            // the count says so.
            Err(e) => {
                tracing::debug!("indexing {path}: cannot read file object: {e}");
                return Ok(OneOutcome::Failed);
            }
        };

        let config = self.config.get();
        let size = file_data.size.max(0) as u64;
        // The stored metadata drives the Pro time/size filters and the result
        // shape; `size` is the same value `resolve` reported, read from the file
        // object so a concurrent replace cannot leave the two out of step.
        let meta_mtime = resolved_mtime;
        let meta_size = size.max(resolved_size.max(0) as u64);

        // What this file is, and whether an OCR path owns it. The plan is still
        // computed for the non-OCR path; an image extension only ever reaches
        // `Sniff`.
        let plan = extract::plan(filename);
        let ocr_image = if config.ocr.enabled {
            crate::ocr::source_for(filename)
        } else {
            None
        };
        let ocr_pdf =
            config.ocr.enabled && matches!(plan, extract::Plan::Document(extract::Document::Pdf));
        let ocr_enabled = ocr_image.is_some() || ocr_pdf;
        let ocr_options = crate::ocr::OcrOptions {
            min_score: config.ocr.min_score,
            max_side: config.ocr.max_side,
        };

        if ocr_image.is_some() && (size == 0 || size > crate::ocr::MAX_IMAGE_BYTES as u64) {
            tracing::debug!("indexing {path}: image is {size} bytes, outside the OCR cap");
            self.indexer
                .mark_file_async(
                    repo_id,
                    path,
                    filename,
                    DocMeta::no_text(fs_id.as_str()).with_file_meta(meta_mtime, meta_size),
                )
                .await?;
            return Ok(OneOutcome::Skipped);
        }

        // A document above the cap is skipped unread: a container cannot be indexed
        // from a prefix. An image is OCR'd whole, up to the OCR cap.
        let budget = if ocr_image.is_some() {
            crate::ocr::MAX_IMAGE_BYTES
        } else {
            match extract::budget(plan, size) {
                Ok(budget) => budget,
                Err(reason) => {
                    tracing::debug!("indexing {path}: not indexable: {reason}");
                    // A PDF that is too large cannot be OCR'd either; with OCR on
                    // this is terminal, so the backfill does not re-read it forever.
                    let meta = if ocr_enabled {
                        DocMeta::no_text(fs_id.as_str()).with_file_meta(meta_mtime, meta_size)
                    } else {
                        DocMeta::skipped(fs_id.as_str()).with_file_meta(meta_mtime, meta_size)
                    };
                    self.indexer
                        .mark_file_async(repo_id, path, filename, meta)
                        .await?;
                    return Ok(OneOutcome::Skipped);
                }
            }
        };

        // A failure here is recorded as a failed document so the backfill retries
        // it after a cooldown instead of re-reading it on every pass.
        let data = match crate::fs::core::download::Downloader::read_file_limited_from_blocks(
            repo_id,
            &self.block_store,
            &file_data.block_ids,
            file_data.size,
            None,
            budget,
        )
        .await
        {
            Ok(data) => data,
            Err(e) => {
                tracing::warn!("indexing {path}: cannot read content: {e}");
                self.indexer
                    .mark_file_async(
                        repo_id,
                        path,
                        filename,
                        DocMeta::failed(fs_id.as_str()).with_file_meta(meta_mtime, meta_size),
                    )
                    .await?;
                return Ok(OneOutcome::Failed);
            }
        };

        // A document or an image is read whole, so a short read is a transient
        // failure.
        if (matches!(plan, extract::Plan::Document(_)) || ocr_image.is_some())
            && (data.len() as u64) < size
        {
            tracing::warn!("indexing {path}: read {} of {size} bytes", data.len());
            self.indexer
                .mark_file_async(
                    repo_id,
                    path,
                    filename,
                    DocMeta::failed(fs_id.as_str()).with_file_meta(meta_mtime, meta_size),
                )
                .await?;
            return Ok(OneOutcome::Failed);
        }

        let data = Arc::new(data);

        let extracted = if let Some(source) = ocr_image {
            let extension = extension_of(filename);
            match self
                .ocr_extract(
                    ctx,
                    repo_id,
                    &extension,
                    &file_data,
                    Arc::clone(&data),
                    source,
                    ocr_options,
                )
                .await?
            {
                worker::Outcome::Extracted(extracted) => extracted,
                // The sandbox, the helper or a model is unavailable: an
                // environment problem, retried once the host can do the work.
                worker::Outcome::Unavailable(reason) => {
                    tracing::warn!("indexing {path}: OCR is unavailable: {reason}");
                    self.indexer
                        .mark_file_async(
                            repo_id,
                            path,
                            filename,
                            DocMeta::failed(fs_id.as_str()).with_file_meta(meta_mtime, meta_size),
                        )
                        .await?;
                    return Ok(OneOutcome::Failed);
                }
                // A child killed at a resource limit or timed out says nothing
                // about the bytes: mark the file failed so the backfill retries it
                // after the cooldown instead of skipping it forever.
                worker::Outcome::Failed(reason) if worker::retryable_failure(reason) => {
                    tracing::warn!("indexing {path}: {reason}");
                    self.indexer
                        .mark_file_async(
                            repo_id,
                            path,
                            filename,
                            DocMeta::failed(fs_id.as_str()).with_file_meta(meta_mtime, meta_size),
                        )
                        .await?;
                    return Ok(OneOutcome::Failed);
                }
                // The child ran and did not answer: a property of the image, so it
                // is terminal for this content rather than retried every pass.
                worker::Outcome::Failed(reason) => extract::Extracted::Unsupported(reason),
            }
        } else if ocr_pdf {
            // The text layer is extracted page by page so the indexer can ask
            // OCR only for pages that have little or no text. The document gate is
            // released before the OCR gate is taken.
            let page_data = Arc::clone(&data);
            let pages = {
                let _permit = structured_gate()
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|e| AppError::internal(format!("document gate closed: {e}")))?;
                offload_extract(ctx, move || {
                    worker::extract(extract::Plan::PdfPageText, &page_data)
                })
                .await?
            };
            match pages {
                worker::Outcome::Extracted(extract::Extracted::Text(joined)) => {
                    let page_texts: Vec<String> =
                        joined.split('\u{1e}').map(ToString::to_string).collect();
                    let candidates: Vec<u32> = page_texts
                        .iter()
                        .enumerate()
                        .filter(|(_, text)| pdf_page_is_scan_like(text))
                        .map(|(index, _)| index as u32 + 1)
                        .collect();
                    if candidates.is_empty() {
                        extract::finish(page_texts.join("\n"))
                    } else {
                        match self
                            .ocr_extract_pdf(ctx, Arc::clone(&data), &candidates, ocr_options)
                            .await?
                        {
                            worker::Outcome::Extracted(extract::Extracted::Text(ocr_text)) => {
                                merge_pdf_pages(page_texts, &candidates, &ocr_text)
                            }
                            // The child ran and could not render/read the pages:
                            // keep whatever text layer the document had.
                            worker::Outcome::Extracted(extract::Extracted::Unsupported(reason))
                            | worker::Outcome::Failed(reason) => {
                                keep_pdf_text_or(page_texts, reason)
                            }
                            worker::Outcome::Unavailable(reason) => {
                                tracing::warn!("indexing {path}: PDF OCR is unavailable: {reason}");
                                self.indexer
                                    .mark_file_async(
                                        repo_id,
                                        path,
                                        filename,
                                        DocMeta::failed(fs_id.as_str())
                                            .with_file_meta(meta_mtime, meta_size),
                                    )
                                    .await?;
                                return Ok(OneOutcome::Failed);
                            }
                        }
                    }
                }
                worker::Outcome::Extracted(extract::Extracted::Unsupported(reason)) => {
                    extract::Extracted::Unsupported(reason)
                }
                worker::Outcome::Unavailable(reason) => {
                    tracing::warn!("indexing {path}: {reason}");
                    self.indexer
                        .mark_file_async(
                            repo_id,
                            path,
                            filename,
                            DocMeta::failed(fs_id.as_str()).with_file_meta(meta_mtime, meta_size),
                        )
                        .await?;
                    return Ok(OneOutcome::Failed);
                }
                worker::Outcome::Failed(reason) => extract::Extracted::Unsupported(reason),
            }
        } else if matches!(plan, extract::Plan::Document(_)) {
            // A document is parsed by a confined child process, never here: see
            // `sandbox::worker`. Spawning and waiting is synchronous and can take
            // seconds, so it runs on the blocking pool under a gate permit that bounds
            // how many children are alive; the permit is released when this branch ends.
            let doc_data = Arc::clone(&data);
            let _permit = structured_gate()
                .clone()
                .acquire_owned()
                .await
                .map_err(|e| AppError::internal(format!("document gate closed: {e}")))?;
            match offload_extract(ctx, move || worker::extract(plan, &doc_data)).await? {
                worker::Outcome::Extracted(extracted) => extracted,
                // The sandbox or the child is unavailable: an environment problem, so
                // the file is failed and the backfill retries it once the host can
                // confine the worker; deliberately *not* retried in this process.
                worker::Outcome::Unavailable(reason) => {
                    tracing::warn!("indexing {path}: {reason}");
                    self.indexer
                        .mark_file_async(
                            repo_id,
                            path,
                            filename,
                            DocMeta::failed(fs_id.as_str()).with_file_meta(meta_mtime, meta_size),
                        )
                        .await?;
                    return Ok(OneOutcome::Failed);
                }
                // A child killed at a resource limit or timed out is a statement
                // about this attempt, not the bytes: let the backfill retry it.
                worker::Outcome::Failed(reason) if worker::retryable_failure(reason) => {
                    tracing::warn!("indexing {path}: {reason}");
                    self.indexer
                        .mark_file_async(
                            repo_id,
                            path,
                            filename,
                            DocMeta::failed(fs_id.as_str()).with_file_meta(meta_mtime, meta_size),
                        )
                        .await?;
                    return Ok(OneOutcome::Failed);
                }
                // The child ran and did not answer: a property of the bytes, so the
                // document is skipped rather than retried every pass.
                worker::Outcome::Failed(reason) => extract::Extracted::Unsupported(reason),
            }
        } else {
            let owned = Arc::try_unwrap(data).unwrap_or_else(|shared| (*shared).clone());
            extract::extract(plan, owned)
        };

        match extracted {
            extract::Extracted::Text(content) => {
                self.indexer
                    .index_file_with_meta_async(
                        repo_id,
                        path,
                        filename,
                        &content,
                        DocMeta::indexed(fs_id.as_str()).with_file_meta(meta_mtime, meta_size),
                    )
                    .await?;
                Ok(OneOutcome::Indexed)
            }
            extract::Extracted::Unsupported(reason) => {
                tracing::debug!("indexing {path}: not indexable: {reason}");
                let status = unsupported_status(reason, ocr_enabled);
                let meta = match status {
                    // The sandbox being off is the admin's choice, not a verdict
                    // on the file: a `Skipped` (or `NoText`) state would never be
                    // re-examined when the switch is turned back on. This also
                    // covers a PDF whose page-text extraction could not start
                    // because OCR is on but the sandbox is off.
                    crate::indexer::DocStatus::Failed => {
                        DocMeta::failed(fs_id.as_str()).with_file_meta(meta_mtime, meta_size)
                    }
                    // OCR examined the image, or every page of the PDF it was
                    // asked to read, and found nothing searchable. `NoText` is
                    // current at this extractor version, so the file is not
                    // re-read by every backfill pass.
                    crate::indexer::DocStatus::NoText => {
                        DocMeta::no_text(fs_id.as_str()).with_file_meta(meta_mtime, meta_size)
                    }
                    _ => DocMeta::skipped(fs_id.as_str()).with_file_meta(meta_mtime, meta_size),
                };
                self.indexer
                    .mark_file_async(repo_id, path, filename, meta)
                    .await?;
                if status == crate::indexer::DocStatus::Failed {
                    Ok(OneOutcome::Failed)
                } else {
                    Ok(OneOutcome::Skipped)
                }
            }
        }
    }

    /// OCR one image in its confined child.
    ///
    /// In-process formats hand the bytes straight to the OCR profile. HEIC/HEIF/
    /// AVIF are decoded to a still through the media profile first, exactly as
    /// the face-tag scan does; only the JPEG frame reaches OCR.
    async fn ocr_extract(
        &self,
        ctx: Option<&JobContext>,
        repo_id: &str,
        extension: &str,
        file_data: &base::common::FsFileData,
        data: Arc<Vec<u8>>,
        source: crate::ocr::Source,
        options: crate::ocr::OcrOptions,
    ) -> Result<worker::Outcome, AppError> {
        match source {
            crate::ocr::Source::InProcess => {
                let _permit = crate::sandbox::jobs::ocr::acquire_ocr_permit()
                    .await
                    .map_err(AppError::internal)?;
                offload_extract(ctx, move || {
                    crate::sandbox::jobs::ocr::extract(&data, options)
                })
                .await
            }
            crate::ocr::Source::Media => {
                // The HEIC/AVIF decode below spawns a media child, and the OCR pass
                // that follows runs under the OCR gate. Take the gate before the
                // decode so both halves of the work are bounded: otherwise a batch
                // index could pile up far more ffmpeg children than the media
                // profile's design allows (ocr is the only caller that decodes a
                // still without an image/face permit).
                let _permit = crate::sandbox::jobs::ocr::acquire_ocr_permit()
                    .await
                    .map_err(AppError::internal)?;
                let Some(ffmpeg) = worker::helper() else {
                    // Deliberate difference from face scanning: OCR's index state
                    // has no durable "skipped" verdict, so a missing ffmpeg becomes
                    // `Unavailable` here and is recorded as a failed extraction. The
                    // backfill retries it after the failed-file cooldown
                    // (FAILED_RETRY_AFTER_SECS, one hour). Face scanning records
                    // `skipped` and retries as soon as a decoder is configured; see
                    // `service::face_tags::SKIP_NO_FFMPEG`.
                    return Ok(worker::Outcome::Unavailable(
                        "OCR needs ffmpeg for HEIC/HEIF/AVIF".to_string(),
                    ));
                };
                let scratch = match crate::service::fs::scratch::write_blocks(
                    &self.config.get().storage.temp_dir.join("ocr"),
                    "ocr",
                    extension,
                    repo_id,
                    &file_data.block_ids,
                    &self.block_store,
                    crate::ocr::MAX_IMAGE_BYTES as u64,
                )
                .await
                {
                    Ok(Some(scratch)) => scratch,
                    Ok(None) => return Ok(worker::Outcome::Failed(extract::reason::FAILED)),
                    Err(error) => return Err(error),
                };
                let source = scratch.granted_path();
                let ffmpeg = ffmpeg.to_path_buf();
                let decoded = tokio::task::spawn_blocking(move || {
                    match crate::sandbox::jobs::media::still(&source, &ffmpeg) {
                        Ok(frame) => Ok(frame),
                        Err(crate::sandbox::jobs::media::StillError::Unavailable(why))
                        | Err(crate::sandbox::jobs::media::StillError::Failed(why)) => {
                            Err(worker::Outcome::Unavailable(format!(
                                "HEIC/AVIF decode unavailable: {why}"
                            )))
                        }
                        Err(crate::sandbox::jobs::media::StillError::Refused(why)) => {
                            tracing::debug!("OCR still refused: {why}");
                            Err(worker::Outcome::Extracted(extract::Extracted::Unsupported(
                                extract::reason::NOT_TEXT,
                            )))
                        }
                    }
                })
                .await;
                // Dropping the guard removes the file; the media child is gone.
                drop(scratch);
                let frame = match decoded {
                    Ok(Ok(frame)) => frame,
                    Ok(Err(outcome)) => return Ok(outcome),
                    Err(join) => {
                        return Err(AppError::internal(format!(
                            "OCR media decode task failed: {join}"
                        )));
                    }
                };
                offload_extract(ctx, move || {
                    crate::sandbox::jobs::ocr::extract(&frame, options)
                })
                .await
            }
        }
    }

    /// Ask the confined OCR child to render and read selected PDF pages.
    ///
    /// The returned `Text` separates page texts with `\u{1e}`, in the order of
    /// `pages`; the indexer merges them back by page number.
    async fn ocr_extract_pdf(
        &self,
        ctx: Option<&JobContext>,
        data: Arc<Vec<u8>>,
        pages: &[u32],
        options: crate::ocr::OcrOptions,
    ) -> Result<worker::Outcome, AppError> {
        let _permit = crate::sandbox::jobs::ocr::acquire_ocr_permit()
            .await
            .map_err(AppError::internal)?;
        let pages = pages.to_vec();
        offload_extract(ctx, move || {
            crate::sandbox::jobs::ocr::extract_pdf(data.as_slice(), &pages, options)
        })
        .await
    }

    async fn head_root(&self, repo_id: &str) -> Result<String, AppError> {
        let repo = self
            .repos
            .repo
            .find_by_id(repo_id)
            .await?
            .ok_or_else(|| AppError::NotFound("repo not found".into()))?;
        let commit_id = repo
            .head_commit_id
            .ok_or_else(|| AppError::NotFound("repo has no commits".into()))?;
        let commit = self
            .repos
            .commit
            .find_by_id(&commit_id)
            .await?
            .ok_or_else(|| AppError::NotFound("head commit not found".into()))?;
        Ok(commit.root_id)
    }
}

/// A page with fewer non-whitespace characters than this is treated as a scan.
///
/// There is no reliable PDF-level "scanned" flag: an image-only scan has no text
/// operators, while a digital document has many. A page below this threshold is
/// rendered and read by OCR; a page at or above it keeps its text layer unless
/// that layer looks broken.
const PDF_PAGE_TEXT_MIN_CHARS: usize = 32;

/// Whether a page's text layer should be replaced/merged by OCR.
///
/// A short layer is the obvious scan signature. A long layer can still be a scan
/// with a watermark, or the unusable text an earlier OCR pass embedded; there the
/// replacement character, private-use and control-character densities, and a
/// layer that is mostly non-alphanumeric, are the signals available without
/// rendering the page first. A suspicious layer is OCR'd and then discarded in
/// favour of the OCR text (`merge_page_text`); a plausible short layer is kept
/// beside the OCR text.
fn pdf_page_is_scan_like(text: &str) -> bool {
    let non_whitespace = text
        .chars()
        .filter(|character| !character.is_whitespace())
        .count();
    if non_whitespace < PDF_PAGE_TEXT_MIN_CHARS {
        return true;
    }
    let suspicious = text
        .chars()
        .filter(|character| is_broken_layer_char(*character))
        .count();
    if suspicious * 8 >= non_whitespace {
        return true;
    }
    let meaningful = text
        .chars()
        .filter(|character| character.is_alphanumeric())
        .count();
    meaningful * 2 < non_whitespace
}

/// Characters a PDF text layer carries when its font encoding or producer is broken.
fn is_broken_layer_char(character: char) -> bool {
    character == '\u{FFFD}'
        || matches!(character,
            '\u{E000}'..='\u{F8FF}'
            | '\u{F0000}'..='\u{FFFFD}'
            | '\u{100000}'..='\u{10FFFD}')
        || (character.is_control() && !character.is_whitespace())
}

/// Merge the OCR text of a candidate page into its text layer.
///
/// A broken layer is replaced: keeping its private-use soup would only add noise
/// to the index. A plausible layer is kept and the OCR lines that are not already
/// there are appended, so a stamped word or a caption that OCR missed survives.
fn merge_page_text(layer: &str, ocr: &str) -> String {
    if ocr.trim().is_empty() {
        return layer.to_string();
    }
    if layer.trim().is_empty() || pdf_page_is_scan_like(layer) && text_layer_is_broken(layer) {
        return ocr.to_string();
    }
    let mut merged = layer.to_string();
    for line in ocr.lines() {
        let line = line.trim();
        if !line.is_empty() && !merged.contains(line) {
            if !merged.is_empty() {
                merged.push('\n');
            }
            merged.push_str(line);
        }
    }
    merged
}

/// Whether a long text layer is broken enough that OCR should replace it.
///
/// This is the replacement half of [`pdf_page_is_scan_like`]: a page can be
/// scan-like because it is short (keep the short layer beside the OCR text) or
/// because its long layer is broken (do not keep it).
fn text_layer_is_broken(text: &str) -> bool {
    let non_whitespace = text
        .chars()
        .filter(|character| !character.is_whitespace())
        .count();
    if non_whitespace < PDF_PAGE_TEXT_MIN_CHARS {
        return false;
    }
    let suspicious = text
        .chars()
        .filter(|character| is_broken_layer_char(*character))
        .count();
    if suspicious * 8 >= non_whitespace {
        return true;
    }
    let meaningful = text
        .chars()
        .filter(|character| character.is_alphanumeric())
        .count();
    meaningful * 2 < non_whitespace
}

/// Merge OCR text back into the page texts, then apply the document text rules.
///
/// `ocr` has one `\u{1e}`-separated field per candidate page, in the same order.
/// An empty OCR field keeps that page's text layer; a page outside the text
/// layer is ignored.
fn merge_pdf_pages(mut pages: Vec<String>, candidates: &[u32], ocr: &str) -> extract::Extracted {
    let ocr_pages: Vec<&str> = ocr.split('\u{1e}').collect();
    for (slot, &page_number) in candidates.iter().enumerate() {
        let Some(text) = ocr_pages.get(slot) else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        let Some(page) = page_number
            .checked_sub(1)
            .map(|number| number as usize)
            .and_then(|index| pages.get_mut(index))
        else {
            continue;
        };
        *page = merge_page_text(page, text);
    }
    extract::finish(pages.join("\n"))
}

/// The state an unsupported extraction records.
///
/// The sandbox being off is an environment choice, not a verdict on the bytes,
/// so it outranks the OCR-on rule: turning the sandbox back on must re-examine
/// the file, including a PDF whose page text could not be read because the
/// document worker never started.
fn unsupported_status(reason: &'static str, ocr_enabled: bool) -> crate::indexer::DocStatus {
    if reason == extract::reason::SANDBOX_OFF {
        crate::indexer::DocStatus::Failed
    } else if ocr_enabled {
        crate::indexer::DocStatus::NoText
    } else {
        crate::indexer::DocStatus::Skipped
    }
}

/// Keep the text layer when OCR could not run on the candidate pages.
///
/// The fallback reason is used only when the text layer has nothing either; the
/// caller's OCR-on rule then records `NoText`.
fn keep_pdf_text_or(pages: Vec<String>, reason: &'static str) -> extract::Extracted {
    match extract::finish(pages.join("\n")) {
        extract::Extracted::Text(text) => extract::Extracted::Text(text),
        extract::Extracted::Unsupported(_) => extract::Extracted::Unsupported(reason),
    }
}

/// The lowercased extension of a path, without the dot.
fn extension_of(path: &str) -> String {
    path.rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default()
}

/// Ask the run to stop, if there is a run to ask. Every pipeline entry point uses
/// this, so a cancellation and a shutdown both surface as [`ABORTED`].
pub(crate) async fn checkpoint(ctx: Option<&JobContext>) -> Result<(), AppError> {
    let Some(ctx) = ctx else {
        return Ok(());
    };
    ctx.checkpoint().await.map_err(map_failure)
}

/// Map a job failure onto this pipeline's error. A cancellation and a timeout are
/// terminal but not failures, so they surface as [`ABORTED`].
fn map_failure(failure: JobFailure) -> AppError {
    match failure {
        JobFailure::Cancelled | JobFailure::TimedOut => AppError::OperationFailed(ABORTED.into()),
        JobFailure::App(e) => e,
    }
}

/// Run one document through the extraction worker, on the blocking pool.
///
/// `JobContext::run_blocking` checkpoints *before* taking a blocking thread, so a
/// job parked under load stops replenishing the pool; the manual endpoint has no
/// context and gets a plain blocking task. The worker runs inside the extractor's
/// panic boundary: one unreadable file never fails the run that carried it.
async fn offload_extract<F>(ctx: Option<&JobContext>, f: F) -> Result<worker::Outcome, AppError>
where
    F: FnOnce() -> worker::Outcome + Send + 'static,
{
    let run = move || {
        extract::guard(
            "index",
            |_| worker::Outcome::Failed(extract::reason::PANIC),
            f,
        )
    };
    match ctx {
        Some(ctx) => ctx.run_blocking(run).await.map_err(map_failure),
        None => tokio::task::spawn_blocking(run)
            .await
            .map_err(|e| AppError::internal(format!("extraction task failed: {e}"))),
    }
}

/// Schedules index work on the task system.
///
/// Call sites describe *what changed*, and the job body — which captured this
/// generation's resources — does the work, so an upload pays no block read on the
/// request path.
///
/// A submission the admission cap refuses is retried in the background: the runs
/// that fill the cap drain on their own, while dropping the batch silently left a
/// gap only the backfill could find.
#[derive(Clone)]
pub struct IndexScheduler {
    tasks: Arc<TaskSystem>,
    index_enabled: bool,
    face_tags_enabled: bool,
    /// Bounds how many refused batches may wait for capacity at once; the
    /// scheduler must not grow its own unbounded queue behind the run store's.
    retry_pending: Arc<tokio::sync::Semaphore>,
}

/// How many refused submissions may wait for capacity before further batches are
/// dropped (with a warning) instead of piling up in memory.
const PENDING_SUBMISSIONS: usize = 64;

/// Backoff between retries of a capacity-refused submission, in milliseconds.
const SUBMISSION_RETRY_DELAYS_MS: &[u64] = &[250, 1_000, 4_000, 10_000, 30_000, 60_000];

impl IndexScheduler {
    pub fn new(tasks: Arc<TaskSystem>, index_enabled: bool, face_tags_enabled: bool) -> Self {
        Self {
            tasks,
            index_enabled,
            face_tags_enabled,
            retry_pending: Arc::new(tokio::sync::Semaphore::new(PENDING_SUBMISSIONS)),
        }
    }

    /// Whether scheduling can do anything; callers skip building the file list
    /// when it cannot.
    pub fn is_enabled(&self) -> bool {
        self.index_enabled || self.face_tags_enabled
    }

    /// Submit index work for `targets`, split into bounded runs.
    ///
    /// Best effort: the index is derived data and the backfill re-discovers
    /// anything a dropped submission missed, so a scheduling failure is logged.
    pub async fn schedule(
        &self,
        repo_id: &str,
        targets: Vec<IndexTarget>,
        reason: &'static str,
        mode: IndexMode,
    ) -> usize {
        if targets.is_empty() {
            return 0;
        }
        let mut submitted = 0;
        for chunk in targets.chunks(BATCH_FILES) {
            let files: Vec<&IndexTarget> = chunk.iter().collect();
            if self.index_enabled {
                let params = serde_json::json!({
                    "repo_id": repo_id,
                    "files": files,
                    "reason": reason,
                    // What "already done" means for this batch: a path change
                    // must only fill the gaps, or it would re-extract (and
                    // overwrite a hand-pinned document) that the move kept.
                    "mode": index_mode_slug(mode),
                });
                let summary = format!("Index {} file(s)", chunk.len());
                if self
                    .submit_scheduled(JobKey::IndexFiles, params, summary)
                    .await
                {
                    submitted += chunk.len();
                }
            }
            if self.face_tags_enabled {
                let images: Vec<&IndexTarget> = chunk
                    .iter()
                    .filter(|target| is_image_path(&target.path))
                    .collect();
                if images.is_empty() {
                    continue;
                }
                let params = serde_json::json!({
                    "repo_id": repo_id,
                    "files": images,
                    "reason": reason,
                });
                let summary = format!("Face-tag {} image(s)", images.len());
                self.submit_scheduled(JobKey::FaceTagScan, params, summary)
                    .await;
            }
        }
        submitted
    }
}

impl IndexScheduler {
    /// Submit a batch, retrying a capacity refusal in the background.
    ///
    /// Returns whether the run was queued now. A refusal is not a failure of the
    /// work: the global active cap is full of runs that finish on their own, so
    /// the same submission is retried with backoff off the caller's path, and the
    /// caller (an upload, a sync commit) never waits for index capacity.
    async fn submit_scheduled(
        &self,
        key: JobKey,
        params: serde_json::Value,
        summary: String,
    ) -> bool {
        match self
            .tasks
            .submit_system(Origin::Schedule, key, params.clone(), summary.clone())
            .await
        {
            Ok(_) => true,
            Err(e) if is_capacity_refusal(&e) => {
                self.retry_submission(key, params, summary, &e);
                false
            }
            Err(e) => {
                tracing::warn!(job = key.as_str(), "could not schedule index work: {e}");
                false
            }
        }
    }

    /// Keep trying a refused batch, bounded by [`PENDING_SUBMISSIONS`] and the
    /// retry schedule; a batch that never fits is reported rather than silent.
    fn retry_submission(
        &self,
        key: JobKey,
        params: serde_json::Value,
        summary: String,
        refusal: &AppError,
    ) {
        let permit = match self.retry_pending.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                tracing::warn!(
                    job = key.as_str(),
                    pending = PENDING_SUBMISSIONS,
                    "dropping a scheduled batch: {refusal}; too many batches are already                      waiting for capacity"
                );
                return;
            }
        };
        let tasks = self.tasks.clone();
        tokio::spawn(async move {
            let _permit = permit;
            for delay in SUBMISSION_RETRY_DELAYS_MS {
                tokio::time::sleep(std::time::Duration::from_millis(*delay)).await;
                match tasks
                    .submit_system(Origin::Schedule, key, params.clone(), summary.clone())
                    .await
                {
                    Ok(_) => return,
                    Err(e) if is_capacity_refusal(&e) => continue,
                    Err(e) => {
                        tracing::warn!(job = key.as_str(), "could not schedule index work: {e}");
                        return;
                    }
                }
            }
            tracing::warn!(
                job = key.as_str(),
                "gave up scheduling index work: the active cap stayed full through every retry"
            );
        });
    }
}

/// Whether a submission failed because the admission cap is full, which the runs
/// occupying it will free on their own.
fn is_capacity_refusal(error: &AppError) -> bool {
    matches!(error, AppError::TooManyRequests)
}

/// The wire name of an indexing mode, as the job body reads it back.
fn index_mode_slug(mode: IndexMode) -> &'static str {
    match mode {
        IndexMode::Explicit => "explicit",
        IndexMode::Backfill => "backfill",
        // Nothing schedules a rebuild; the handler runs it through its own
        // submission, so this is only a safe default.
        IndexMode::Force => "explicit",
    }
}

/// Whether the path has an extension the image worker can decode.
fn is_image_path(path: &str) -> bool {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    crate::thumbnail_util::is_thumbnail_image_ext(&ext)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_below_the_threshold_is_scan_like() {
        assert!(pdf_page_is_scan_like(""));
        assert!(pdf_page_is_scan_like(" \n\t "));
        assert!(pdf_page_is_scan_like("page 1"));
    }

    #[test]
    fn a_text_page_is_not_scan_like() {
        assert!(!pdf_page_is_scan_like(&"word ".repeat(10)));
    }

    #[test]
    fn a_broken_long_layer_is_scan_like() {
        let broken = "\u{FFFD}".repeat(40);
        assert!(pdf_page_is_scan_like(&broken));
        let private = "\u{E000}".repeat(40);
        assert!(pdf_page_is_scan_like(&private));
        // Symbols with no letters or digits are the other broken-layer signal.
        assert!(pdf_page_is_scan_like(&"#@$%^&*()-=+[]{};:,.<>/?".repeat(3)));
    }

    #[test]
    fn ocr_pages_replace_candidates_and_keep_short_fallbacks() {
        let pages = vec!["typed".to_string(), "".to_string(), "caption".to_string()];
        let merged = merge_pdf_pages(pages, &[2, 3], "scanned\u{1e}");
        let extract::Extracted::Text(text) = merged else {
            panic!("the text layer still has a word");
        };
        let typed = text.find("typed").expect("the text page survives");
        let scanned = text.find("scanned").expect("the OCR page is merged");
        let caption = text.find("caption").expect("the short layer is kept");
        assert!(typed < scanned && scanned < caption, "{text:?}");
    }

    #[test]
    fn merge_keeps_a_short_layer_and_appends_only_new_lines() {
        let merged = merge_page_text("Page 1", "Page 1\nrecognised text");
        assert_eq!(merged, "Page 1\nrecognised text");
    }

    #[test]
    fn merge_replaces_a_broken_layer() {
        let broken = "\u{FFFD}".repeat(40);
        assert_eq!(merge_page_text(&broken, "recognised"), "recognised");
        assert_eq!(merge_page_text("short", ""), "short");
    }

    #[test]
    fn sandbox_off_stays_retryable_even_when_ocr_is_on() {
        assert_eq!(
            unsupported_status(extract::reason::SANDBOX_OFF, true),
            crate::indexer::DocStatus::Failed
        );
    }

    #[test]
    fn an_unsupported_ocr_input_is_terminal_no_text() {
        assert_eq!(
            unsupported_status(extract::reason::NO_TEXT, true),
            crate::indexer::DocStatus::NoText
        );
    }

    #[test]
    fn an_unsupported_input_without_ocr_is_skipped() {
        assert_eq!(
            unsupported_status(extract::reason::NO_TEXT, false),
            crate::indexer::DocStatus::Skipped
        );
    }

    #[test]
    fn an_empty_text_layer_with_no_ocr_text_is_unsupported() {
        let merged = merge_pdf_pages(vec![String::new()], &[1], "");
        assert!(matches!(merged, extract::Extracted::Unsupported(_)));
    }

    /// A path change only fills the gaps the move left: it is scheduled in
    /// backfill mode, which never overwrites a document a client pinned by hand.
    #[tokio::test]
    async fn a_path_change_is_scheduled_in_backfill_mode() {
        let tasks = crate::tasks::TaskSystem::new(
            crate::tasks::TaskLimits::default(),
            tokio_util::sync::CancellationToken::new(),
        );
        tasks
            .register(crate::tasks::registry::RegisteredJob::new(
                crate::tasks::catalog::policy(crate::tasks::spec::JobKey::IndexFiles),
                std::sync::Arc::new(|_ctx, _params| {
                    Box::pin(std::future::pending::<
                        Result<crate::tasks::run::Outcome, crate::tasks::run::JobFailure>,
                    >())
                }),
            ))
            .expect("the index-files job registers once");
        let scheduler = IndexScheduler::new(tasks.clone(), true, false);

        scheduler
            .schedule(
                "repo-1",
                vec![IndexTarget::new("/dst/note.txt", Some("fs".into()))],
                "path-change",
                IndexMode::Backfill,
            )
            .await;

        let runs = tasks.store().list(&crate::tasks::store::RunFilter::all());
        let params = runs[0]
            .params
            .as_ref()
            .expect("a running run keeps its params");
        assert_eq!(
            params["mode"], "backfill",
            "a path change must not refresh a pinned document"
        );
        tasks.drain(std::time::Duration::ZERO).await;
    }

    /// Only a full admission cap is retried: any other failure is a real one.
    #[test]
    fn only_a_full_cap_is_retried() {
        assert!(is_capacity_refusal(&AppError::TooManyRequests));
        assert!(!is_capacity_refusal(&AppError::internal(
            "the index is gone"
        )));
    }

    /// A batch refused by the global active cap is retried once the runs filling
    /// it finish, instead of being dropped and left to the backfill.
    #[tokio::test(start_paused = true)]
    async fn a_capacity_refusal_is_retried_off_the_callers_path() {
        let tasks = crate::tasks::TaskSystem::new(
            crate::tasks::TaskLimits {
                max_active_total: 1,
                max_active_per_user: 0,
                runs: Default::default(),
            },
            tokio_util::sync::CancellationToken::new(),
        );
        tasks
            .register(crate::tasks::registry::RegisteredJob::new(
                crate::tasks::catalog::policy(crate::tasks::spec::JobKey::IndexFiles),
                std::sync::Arc::new(|_ctx, _params| {
                    Box::pin(std::future::pending::<
                        Result<crate::tasks::run::Outcome, crate::tasks::run::JobFailure>,
                    >())
                }),
            ))
            .expect("the index-files job registers once");
        // Fill the only active slot with a run that never finishes.
        tasks
            .submit(
                crate::tasks::spec::JobKey::IndexFiles,
                None,
                serde_json::json!({"repo_id": "busy"}),
                "busy",
                None,
            )
            .await
            .expect("the first run fits the cap");

        let scheduler = IndexScheduler::new(tasks.clone(), true, false);
        scheduler
            .schedule(
                "repo-1",
                vec![IndexTarget::new("/retry.txt", Some("fs".into()))],
                "upload",
                IndexMode::Explicit,
            )
            .await;

        // The run filling the cap ends at a generation boundary.
        let (_, committed) = tasks
            .store()
            .interrupt_active(chrono::Utc::now().timestamp());
        assert_eq!(committed, 0);
        // Auto-advancing time lets the background retry wake and submit.
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;

        let runs = tasks.store().list(&crate::tasks::store::RunFilter::all());
        assert!(
            runs.iter().any(|run| {
                run.params
                    .as_ref()
                    .and_then(|params| params["files"][0]["path"].as_str())
                    == Some("/retry.txt")
            }),
            "the refused batch should be submitted once capacity frees"
        );
        tasks.drain(std::time::Duration::ZERO).await;
    }
}
