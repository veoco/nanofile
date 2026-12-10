//! Full-text search indexing using Tantivy: creates/opens an index directory on
//! disk and registers the dictionary-free analyzers. Content and filename word
//! fields use Han/Kana bigrams plus whole-word tokens for the other scripts; a
//! character field gives filename substring matching; a unigram field makes a
//! single Han/Kana character searchable wherever it occurs. All three share one
//! normalization filter (NFC, full-width folding, Greek sigma, Arabic/Hebrew
//! diacritics), so the indexed spelling and the query spelling meet.
//!
//! This module is deliberately only the *document store*: it writes, deletes
//! and searches index documents, and knows nothing about where a file's bytes
//! come from or what format they are. Format dispatch lives in [`extract`],
//! and the read → extract → write pipeline lives in [`crate::service::index`].
//!
//! Every document records the `fs_id`, [`extract::EXTRACTOR_VERSION`] and
//! `status` that let the backfill tell "already processed as unsupported" from
//! "never seen". A debounced task commits pending writes once a batch is large
//! enough or the write stream went quiet for half a second; the task system
//! repeats the commit every 120 seconds as a backstop. OCR records
//! [`DocStatus::NoText`] for an image, or the scan pages of a PDF, it examined and
//! found nothing searchable in; that is current at this extractor version but
//! excluded from search.

pub mod extract;
mod ocr_confusions;
mod tokenizer;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tantivy::Index;
use tantivy::ReloadPolicy;
use tantivy::TantivyDocument;
use tantivy::collector::TopDocs;
use tantivy::doc;
use tantivy::schema::*;
use tantivy::tokenizer::TextAnalyzer;

use crate::repository::Repositories;
use base::error::AppError;

use tokenizer::{CharTokenizer, CjkBigramTokenizer, CjkUnigramTokenizer, NormalizeFilter};

const FIELD_REPO_ID: &str = "repo_id";
const FIELD_FULLPATH: &str = "fullpath";
const FIELD_DOC_KEY: &str = "doc_key";
const FIELD_FILENAME: &str = "filename";
const FIELD_FILENAME_CHARS: &str = "filename_chars";
const FIELD_CONTENT: &str = "content";
const FIELD_CONTENT_UNIGRAM: &str = "content_unigram";
const FIELD_IS_DIR: &str = "is_dir";
const FIELD_MTIME: &str = "mtime";
const FIELD_SIZE: &str = "size";
const FIELD_SUFFIX: &str = "suffix";
/// Analyzer registered for [`FIELD_CONTENT`] and [`FIELD_FILENAME`]. The name is
/// stored in the index schema, so changing the tokenizer is a schema change (see
/// [`SCHEMA_VERSION`]).
const CONTENT_ANALYZER: &str = "cjk_bigram";
/// Character tokenizer for [`FIELD_FILENAME_CHARS`].
const FILENAME_CHARS_ANALYZER: &str = "filename_chars";
/// Han/Kana unigram tokenizer for [`FIELD_CONTENT_UNIGRAM`].
const UNIGRAM_ANALYZER: &str = "cjk_unigram";
/// Content identity of the file the document was built from (the repo's `fs_id`).
const FIELD_FS_ID: &str = "fs_id";
/// [`extract::EXTRACTOR_VERSION`] that produced this document.
const FIELD_EXTRACTOR_VERSION: &str = "extractor_version";
const FIELD_STATUS: &str = "status";
/// When the last attempt was made, for a failed document's retry cooldown.
const FIELD_ATTEMPTED_AT: &str = "attempted_at";

/// One `(occur, query)` clause of a boolean query.
type QueryClause = (tantivy::query::Occur, Box<dyn tantivy::query::Query>);

/// Marks the on-disk schema generation inside `index_dir`; a mismatch turns a
/// later panic on a missing field into an explicit rebuild at startup.
const SCHEMA_VERSION_FILE: &str = ".nanofile_schema_version";
/// Bump when the field set **or** the content analyzer changes: either makes an
/// index written by the old code unservable by this one.
const SCHEMA_VERSION: u32 = 4;
/// Fields the on-disk schema must expose for this code to serve it.
///
/// [`SCHEMA_VERSION_FILE`] alone is not sufficient: an index opened before the
/// marker was ever written leaves `on_disk = None`, which the version check treats
/// as current, so a stale schema can survive and then be stamped with the current
/// version. The field set is the real contract.
const REQUIRED_FIELDS: &[&str] = &[
    FIELD_REPO_ID,
    FIELD_FULLPATH,
    FIELD_DOC_KEY,
    FIELD_FILENAME,
    FIELD_FILENAME_CHARS,
    FIELD_CONTENT,
    FIELD_CONTENT_UNIGRAM,
    FIELD_IS_DIR,
    FIELD_MTIME,
    FIELD_SIZE,
    FIELD_SUFFIX,
    FIELD_FS_ID,
    FIELD_EXTRACTOR_VERSION,
    FIELD_STATUS,
    FIELD_ATTEMPTED_AT,
];

/// How long a failed document waits before the backfill retries it, so a corrupt
/// or unreadable file is not re-read on every pass (its extractor version is
/// stamped current, so that check alone cannot hold it back).
pub const FAILED_RETRY_AFTER_SECS: i64 = 3600;

/// A search slower than this logs at WARN, so a regression is visible without
/// turning every query into a log line. The number is a diagnostic threshold,
/// not a timeout: the timeout lives in [`TextIndexer::search`].
const SLOW_SEARCH_WARN_MS: u128 = 300;

/// Bound the keyword length so a multi-MB payload never reaches the Tantivy
/// parser or the blocking pool. Callers see an empty result, not an error.
const MAX_SEARCH_KEYWORD_LEN: usize = 256;

/// Commit as soon as this many operations are pending, otherwise after the quiet
/// window. A commit creates a segment, so coalescing writes keeps segment count
/// and merge work down during a backfill.
const COMMIT_BATCH_OPS: usize = 512;
const COMMIT_QUIET_MS: u64 = 500;

/// What the index recorded about a file, independent of its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocStatus {
    Indexed,
    /// Examined and deliberately not indexed (binary, or a format no extractor
    /// claims); recorded so the backfill does not re-read it.
    Skipped,
    /// OCR examined the image, or every page of the PDF it was asked to read, and
    /// found nothing searchable: no text, a decoder/renderer refusal, a file over
    /// the OCR cap, or a terminal worker failure. It is current at this extractor
    /// version (so OCR does not run again on every pass) and, like `Skipped`,
    /// cannot be returned by a content search.
    NoText,
    /// Extraction or the block read failed. Retried after a cooldown.
    Failed,
    /// A directory entry: searchable by name, never by content.
    Dir,
    /// A filename-only document written before extraction ran. The name is
    /// immediately searchable; the content search filters it out and the backfill
    /// treats it as unfinished.
    Pending,
}

impl DocStatus {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Indexed => "indexed",
            Self::Skipped => "skipped",
            Self::NoText => "no_text",
            Self::Failed => "failed",
            Self::Dir => "dir",
            Self::Pending => "pending",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "skipped" => Self::Skipped,
            "no_text" => Self::NoText,
            "failed" => Self::Failed,
            "dir" => Self::Dir,
            "pending" => Self::Pending,
            _ => Self::Indexed,
        }
    }
}

/// The per-document state written alongside the content.
#[derive(Debug, Clone)]
pub struct DocMeta {
    /// The repo `fs_id` this document was built from. Empty when unknown (a
    /// caller that only has content), which the backfill reads as stale.
    pub fs_id: String,
    /// [`extract::EXTRACTOR_VERSION`] that produced the content. `u32::MAX` is
    /// the sentinel for text injected by hand (`/api/index-file-text/`):
    /// never overwritten by the automatic pipeline.
    pub extractor_version: u32,
    pub status: DocStatus,
    /// Unix seconds of the last attempt, used only for [`DocStatus::Failed`].
    pub attempted_at: i64,
    /// Whether the document describes a directory. Directories carry no content
    /// but are searchable by name and are filtered by `obj_type`.
    pub is_dir: bool,
    /// Directory-entry mtime; drives the Pro time filters.
    pub mtime: i64,
    /// File size; a directory is zero. Drives the Pro size filters.
    pub size: u64,
}

impl DocMeta {
    /// The version stamped on text a client supplied directly.
    pub const MANUAL_VERSION: u32 = u32::MAX;

    pub fn indexed(fs_id: impl Into<String>) -> Self {
        Self {
            fs_id: fs_id.into(),
            extractor_version: extract::EXTRACTOR_VERSION,
            status: DocStatus::Indexed,
            attempted_at: chrono::Utc::now().timestamp(),
            is_dir: false,
            mtime: 0,
            size: 0,
        }
    }

    pub fn skipped(fs_id: impl Into<String>) -> Self {
        Self {
            fs_id: fs_id.into(),
            extractor_version: extract::EXTRACTOR_VERSION,
            status: DocStatus::Skipped,
            attempted_at: chrono::Utc::now().timestamp(),
            is_dir: false,
            mtime: 0,
            size: 0,
        }
    }

    pub fn no_text(fs_id: impl Into<String>) -> Self {
        Self {
            fs_id: fs_id.into(),
            extractor_version: extract::EXTRACTOR_VERSION,
            status: DocStatus::NoText,
            attempted_at: chrono::Utc::now().timestamp(),
            is_dir: false,
            mtime: 0,
            size: 0,
        }
    }

    pub fn failed(fs_id: impl Into<String>) -> Self {
        Self {
            fs_id: fs_id.into(),
            extractor_version: extract::EXTRACTOR_VERSION,
            status: DocStatus::Failed,
            attempted_at: chrono::Utc::now().timestamp(),
            is_dir: false,
            mtime: 0,
            size: 0,
        }
    }

    /// A directory document: searchable by name, never by content.
    pub fn dir(fs_id: impl Into<String>, mtime: i64) -> Self {
        Self {
            fs_id: fs_id.into(),
            extractor_version: extract::EXTRACTOR_VERSION,
            status: DocStatus::Dir,
            attempted_at: chrono::Utc::now().timestamp(),
            is_dir: true,
            mtime,
            size: 0,
        }
    }

    /// A filename-only document written before extraction.
    pub fn pending(fs_id: impl Into<String>) -> Self {
        Self {
            fs_id: fs_id.into(),
            extractor_version: extract::EXTRACTOR_VERSION,
            status: DocStatus::Pending,
            attempted_at: chrono::Utc::now().timestamp(),
            is_dir: false,
            mtime: 0,
            size: 0,
        }
    }

    /// Attach the file metadata the filters and result shaping need.
    pub fn with_file_meta(mut self, mtime: i64, size: u64) -> Self {
        self.mtime = mtime;
        self.size = size;
        self
    }

    /// Whether this document was pinned by a client and must not be refreshed.
    pub fn is_manual(&self) -> bool {
        self.extractor_version == Self::MANUAL_VERSION
    }

    /// Whether the stored state means "no further work for this content at this extractor version".
    pub fn is_current(&self, fs_id: &str, now: i64) -> bool {
        self.is_current_at(fs_id, self.mtime, self.size, now)
    }

    /// Metadata-aware variant used by the pipeline: an mtime/size change means
    /// the Pro time/size filters and the displayed metadata would be stale even
    /// though the content identity did not move.
    pub fn is_current_at(&self, fs_id: &str, mtime: i64, size: u64, now: i64) -> bool {
        if self.is_manual() {
            return true;
        }
        if self.extractor_version != extract::EXTRACTOR_VERSION
            || self.fs_id != fs_id
            || self.mtime != mtime
            || self.size != size
        {
            return false;
        }
        match self.status {
            DocStatus::Indexed | DocStatus::Skipped | DocStatus::NoText | DocStatus::Dir => true,
            // Extraction has not run yet (or its task died); the name is visible,
            // the content is not, and the next pass must finish the document.
            DocStatus::Pending => false,
            // A failure is retried, but not on every pass.
            DocStatus::Failed => now.saturating_sub(self.attempted_at) >= FAILED_RETRY_AFTER_SECS,
        }
    }
}

/// What the index knows about one `(repo_id, fullpath)`.
#[derive(Debug, Clone)]
pub struct DocState {
    pub fs_id: String,
    pub extractor_version: u32,
    pub status: DocStatus,
    pub attempted_at: i64,
    pub is_dir: bool,
    pub mtime: i64,
    pub size: u64,
}

impl DocState {
    /// Whether a client pinned this document, so an automatic pass must not refresh it.
    pub fn is_manual(&self) -> bool {
        self.extractor_version == DocMeta::MANUAL_VERSION
    }

    /// Whether this document needs no further work for `fs_id` at `now`.
    pub fn is_current(&self, fs_id: &str, now: i64) -> bool {
        self.is_current_at(fs_id, self.mtime, self.size, now)
    }

    /// Metadata-aware variant used by the pipeline.
    pub fn is_current_at(&self, fs_id: &str, mtime: i64, size: u64, now: i64) -> bool {
        DocMeta {
            fs_id: self.fs_id.clone(),
            extractor_version: self.extractor_version,
            status: self.status.clone(),
            attempted_at: self.attempted_at,
            is_dir: self.is_dir,
            mtime: self.mtime,
            size: self.size,
        }
        .is_current_at(fs_id, mtime, size, now)
    }
}

/// A single full-text hit, optionally carrying a highlighted content snippet.
#[derive(Debug, Clone)]
pub struct IndexHit {
    pub repo_id: String,
    pub fullpath: String,
    /// HTML snippet around the first content match (`<mark>` around matches);
    /// empty when the hit matched only the filename or has no indexed content.
    pub content_highlight: String,
}

/// A scored search candidate before its stored content is materialized.
#[derive(Debug, Clone)]
pub struct IndexCandidate {
    pub repo_id: String,
    pub fullpath: String,
    pub score: f32,
    /// Produced by an approximate fallback rather than the exact query.
    pub approximate: bool,
}

/// One filename-prefix suggestion before the service adds its library name.
#[derive(Debug, Clone)]
pub struct FilenameSuggestion {
    pub repo_id: String,
    pub fullpath: String,
    pub filename: String,
    pub is_dir: bool,
}

/// Filters pushed down into the index query.
///
/// `None` means "no filter"; `Some(empty)` on `suffixes` means "no file can
/// match" (the caller asked for a custom file-type list that expanded to
/// nothing), which is distinct from "every file".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryFilters {
    /// Restrict to a repo-absolute directory subtree.
    pub path_prefix: Option<String>,
    pub obj_type: Option<FilterObjType>,
    pub suffixes: Option<Vec<String>>,
    pub time_from: Option<i64>,
    pub time_to: Option<i64>,
    pub size_from: Option<u64>,
    pub size_to: Option<u64>,
}

/// The `obj_type` filter: directories or files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterObjType {
    File,
    Dir,
}

/// The schema fields every read and write path needs, resolved once, so a missing
/// field fails behind the rebuild guard in [`TextIndexer::new`] instead of panicking.
#[derive(Clone, Copy)]
struct SchemaFields {
    repo_id: Field,
    fullpath: Field,
    doc_key: Field,
    filename: Field,
    filename_chars: Field,
    content: Field,
    content_unigram: Field,
    is_dir: Field,
    mtime: Field,
    size: Field,
    suffix: Field,
    fs_id: Field,
    extractor_version: Field,
    status: Field,
    attempted_at: Field,
}

impl SchemaFields {
    /// Resolve every field the indexer uses, or report the first one missing. Runs
    /// after the guard in [`TextIndexer::new`], so a failure there means the guard
    /// is wrong; it still returns an error rather than panicking.
    fn resolve(schema: &Schema) -> Result<Self, AppError> {
        let field = |name: &str| -> Result<Field, AppError> {
            schema.get_field(name).map_err(|e| {
                AppError::internal(format!("index schema is missing field {name:?}: {e}"))
            })
        };
        Ok(Self {
            repo_id: field(FIELD_REPO_ID)?,
            fullpath: field(FIELD_FULLPATH)?,
            doc_key: field(FIELD_DOC_KEY)?,
            filename: field(FIELD_FILENAME)?,
            filename_chars: field(FIELD_FILENAME_CHARS)?,
            content: field(FIELD_CONTENT)?,
            content_unigram: field(FIELD_CONTENT_UNIGRAM)?,
            is_dir: field(FIELD_IS_DIR)?,
            mtime: field(FIELD_MTIME)?,
            size: field(FIELD_SIZE)?,
            suffix: field(FIELD_SUFFIX)?,
            fs_id: field(FIELD_FS_ID)?,
            extractor_version: field(FIELD_EXTRACTOR_VERSION)?,
            status: field(FIELD_STATUS)?,
            attempted_at: field(FIELD_ATTEMPTED_AT)?,
        })
    }
}

/// Full-text indexer wrapping Tantivy.
#[derive(Clone)]
pub struct TextIndexer {
    index: Index,
    writer: Arc<Mutex<tantivy::IndexWriter<TantivyDocument>>>,
    fields: SchemaFields,
    reader: tantivy::IndexReader,
    /// Uncommitted index operations since the last `commit()`, so the background
    /// committer can skip a needless commit+fsync. `Arc` shares it across clones.
    pending: Arc<AtomicUsize>,
    /// Whether a debounced commit task is already scheduled, so concurrent writes coalesce.
    commit_scheduled: Arc<AtomicBool>,
    /// Canonical directory this writer owns. A restart compares it so the same
    /// directory reuses the live writer instead of opening a second one.
    index_dir: PathBuf,
}

/// Pick the full-text writer for one server generation.
///
/// The writer owns an exclusive OS lock on `index_dir`, and the previous
/// generation's job bodies can still hold a clone when the next generation is
/// built. Reusing the live writer when the switch and directory are unchanged is
/// what makes an in-place restart keep the index instead of falling back to
/// filename-only search.
pub fn for_generation(
    shared: &mut Option<TextIndexer>,
    enabled: bool,
    index_dir: &Path,
) -> Option<TextIndexer> {
    if !enabled {
        *shared = None;
        return None;
    }
    if let Err(e) = std::fs::create_dir_all(index_dir) {
        tracing::warn!(
            "Failed to prepare full-text index directory {:?}: {e}. Search will use filename-only mode.",
            index_dir
        );
        *shared = None;
        return None;
    }
    let canonical = std::fs::canonicalize(index_dir).unwrap_or_else(|_| index_dir.to_path_buf());
    if let Some(existing) = shared.as_ref()
        && existing.index_dir() == canonical
    {
        tracing::debug!("Reusing full-text indexer at {:?}", canonical);
        return Some(existing.clone());
    }

    // A different directory has a different lock, so dropping the previous
    // writer here is safe even while old job bodies still hold their clones.
    *shared = None;
    match TextIndexer::new(index_dir) {
        Ok(indexer) => {
            tracing::info!("Full-text indexer initialized at {:?}", index_dir);
            *shared = Some(indexer.clone());
            Some(indexer)
        }
        Err(e) => {
            tracing::warn!(
                "Failed to initialize full-text indexer: {e}. Search will use filename-only mode."
            );
            None
        }
    }
}

impl TextIndexer {
    /// Create or open a Tantivy index at `index_dir`, registering the
    /// dictionary-free CJK analyzer. Errors if the directory cannot be created or
    /// the index is incompatible.
    pub fn new(index_dir: &Path) -> Result<Self, AppError> {
        std::fs::create_dir_all(index_dir)
            .map_err(|e| AppError::internal(format!("create index dir: {e}")))?;
        let index_dir =
            std::fs::canonicalize(index_dir).unwrap_or_else(|_| index_dir.to_path_buf());

        let raw_stored_fast = || {
            TextOptions::default()
                .set_stored()
                .set_indexing_options(
                    TextFieldIndexing::default()
                        .set_tokenizer("raw")
                        .set_index_option(IndexRecordOption::Basic),
                )
                .set_fast("raw")
        };
        let raw_indexed = || {
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("raw")
                    .set_index_option(IndexRecordOption::Basic),
            )
        };

        let mut schema_builder = Schema::builder();
        schema_builder.add_text_field(FIELD_REPO_ID, raw_stored_fast());
        schema_builder.add_text_field(FIELD_FULLPATH, raw_stored_fast());
        // The unique document key: `repo_id` and `fullpath` cannot be combined in
        // one term otherwise, and a single `delete_term` is cheaper than a query.
        schema_builder.add_text_field(FIELD_DOC_KEY, raw_indexed());
        schema_builder.add_text_field(
            FIELD_FILENAME,
            TextOptions::default().set_stored().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(CONTENT_ANALYZER)
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            ),
        );
        schema_builder.add_text_field(
            FIELD_FILENAME_CHARS,
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(FILENAME_CHARS_ANALYZER)
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            ),
        );
        schema_builder.add_text_field(
            FIELD_CONTENT,
            TextOptions::default().set_stored().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(CONTENT_ANALYZER)
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            ),
        );
        schema_builder.add_text_field(
            FIELD_CONTENT_UNIGRAM,
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(UNIGRAM_ANALYZER)
                    .set_index_option(IndexRecordOption::Basic),
            ),
        );
        schema_builder.add_u64_field(
            FIELD_IS_DIR,
            NumericOptions::default()
                .set_stored()
                .set_indexed()
                .set_fast(),
        );
        schema_builder.add_i64_field(
            FIELD_MTIME,
            NumericOptions::default().set_stored().set_fast(),
        );
        schema_builder.add_u64_field(
            FIELD_SIZE,
            NumericOptions::default().set_stored().set_fast(),
        );
        schema_builder.add_text_field(FIELD_SUFFIX, raw_indexed().set_fast("raw"));
        schema_builder.add_text_field(FIELD_FS_ID, raw_stored_fast());
        schema_builder.add_text_field(FIELD_EXTRACTOR_VERSION, raw_stored_fast());
        schema_builder.add_text_field(FIELD_STATUS, raw_stored_fast());
        schema_builder.add_text_field(FIELD_ATTEMPTED_AT, raw_stored_fast());
        let schema = schema_builder.build();

        // An index written by an older field set cannot be served by this code
        // (`get_field` on a missing field panics), and the index is derived data
        // that the backfill can rebuild, so incompatibility means "start over".
        //
        // The marker alone is not enough: an index opened before the marker existed
        // leaves `on_disk = None`, which the version check reads as current, so a
        // stale schema can survive. A marker mismatch *or* a missing required field
        // both force a rebuild.
        let marker = index_dir.join(SCHEMA_VERSION_FILE);
        let on_disk: Option<u32> = std::fs::read_to_string(&marker)
            .ok()
            .and_then(|s| s.trim().parse().ok());

        let schema_is_compatible = |index: &Index| -> bool {
            REQUIRED_FIELDS
                .iter()
                .all(|name| index.schema().get_field(name).is_ok())
        };

        let mut index = match Index::open_in_dir(&index_dir) {
            Ok(index) => {
                let stale_marker = on_disk.is_some_and(|v| v != SCHEMA_VERSION);
                if stale_marker || !schema_is_compatible(&index) {
                    tracing::warn!(
                        "full-text index at {:?} is incompatible (on-disk schema version {:?}, current is {SCHEMA_VERSION}, required fields present: {}); rebuilding",
                        index_dir,
                        on_disk,
                        schema_is_compatible(&index)
                    );
                    std::fs::remove_dir_all(&index_dir)
                        .map_err(|e| AppError::internal(format!("remove stale index dir: {e}")))?;
                    std::fs::create_dir_all(&index_dir)
                        .map_err(|e| AppError::internal(format!("create index dir: {e}")))?;
                    Index::create_in_dir(&index_dir, schema.clone())
                        .map_err(|e| AppError::internal(format!("create tantivy index: {e}")))?
                } else {
                    tracing::info!("Opened existing full-text index at {:?}", index_dir);
                    index
                }
            }
            Err(_) => {
                if index_dir.join("meta.json").exists() {
                    tracing::warn!(
                        "Full-text index meta.json found but corrupt, rebuilding at {:?}",
                        index_dir
                    );
                    std::fs::remove_dir_all(&index_dir).map_err(|e| {
                        AppError::internal(format!("remove corrupt index dir: {e}"))
                    })?;
                    std::fs::create_dir_all(&index_dir)
                        .map_err(|e| AppError::internal(format!("create index dir: {e}")))?;
                } else {
                    tracing::info!("Creating new full-text index at {:?}", index_dir);
                }
                Index::create_in_dir(&index_dir, schema.clone())
                    .map_err(|e| AppError::internal(format!("create tantivy index: {e}")))?
            }
        };

        if let Err(e) = std::fs::write(&marker, SCHEMA_VERSION.to_string()) {
            tracing::warn!("could not write the index schema marker: {e}");
        }

        // Search the per-segment scorers in parallel. A small pool is deliberate:
        // the server also runs extraction, the sandbox and the HTTP workers, and a
        // desktop install should not see a search borrow every core.
        let search_threads = std::thread::available_parallelism()
            .map(|n| n.get().min(4))
            .unwrap_or(1);
        if let Err(e) = index.set_multithread_executor(search_threads) {
            tracing::warn!("could not enable the multi-threaded search executor: {e}");
        }

        // Take the fields from the index, not the schema just built: the guard above
        // guarantees they match, and this keeps a future edit from disagreeing silently.
        let schema = index.schema();
        let fields = SchemaFields::resolve(&schema)?;

        // Register the dictionary-free analyzers. `NormalizeFilter` runs before
        // `LowerCaser`, so NFC, full-width and script folding happen once for both
        // the indexed text and the query.
        index.tokenizers().register(
            CONTENT_ANALYZER,
            TextAnalyzer::builder(CjkBigramTokenizer::new())
                .filter(NormalizeFilter)
                .filter(tantivy::tokenizer::LowerCaser)
                .build(),
        );
        index.tokenizers().register(
            FILENAME_CHARS_ANALYZER,
            TextAnalyzer::builder(CharTokenizer)
                .filter(NormalizeFilter)
                .filter(tantivy::tokenizer::LowerCaser)
                .build(),
        );
        index.tokenizers().register(
            UNIGRAM_ANALYZER,
            TextAnalyzer::builder(CjkUnigramTokenizer)
                .filter(NormalizeFilter)
                .build(),
        );

        let writer: tantivy::IndexWriter<TantivyDocument> = index
            .writer_with_num_threads(1, 256_000_000)
            .map_err(|e| AppError::internal(format!("create tantivy writer: {e}")))?;
        // A single writer thread produces fewer, larger segments. Updates and
        // moves are delete+add pairs, so segments otherwise accumulate tombstones
        // (the default policy never merges on delete ratio).
        let mut merge_policy = tantivy::merge_policy::LogMergePolicy::default();
        merge_policy.set_del_docs_ratio_before_merge(0.2);
        writer.set_merge_policy(Box::new(merge_policy));

        // Use Manual reload policy — callers must commit() explicitly and the reader
        // picks up the new version on the next search() call via searcher.reload().
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .map_err(|e| AppError::internal(format!("create tantivy reader: {e}")))?;

        let writer_arc = Arc::new(Mutex::new(writer));

        Ok(Self {
            index: index.clone(),
            writer: writer_arc,
            fields,
            reader,
            pending: Arc::new(AtomicUsize::new(0)),
            commit_scheduled: Arc::new(AtomicBool::new(false)),
            index_dir,
        })
    }

    fn index_dir(&self) -> &Path {
        &self.index_dir
    }

    /// Index a file's text content.
    ///
    /// If a document with the same `(repo_id, fullpath)` already exists, it is
    /// replaced (delete + add).
    ///
    /// This is the content-only entry point: it records the document as indexed
    /// at the current extractor version but with no `fs_id`, which the backfill
    /// reads as "content identity unknown" and refreshes. The pipeline uses
    /// [`Self::index_file_with_meta`].
    pub fn index_file(
        &self,
        repo_id: &str,
        fullpath: &str,
        filename: &str,
        content: &str,
    ) -> Result<(), AppError> {
        self.write_doc(repo_id, fullpath, filename, content, &DocMeta::indexed(""))
    }

    /// Index a file's text content together with the state that says which
    /// content and which extractor produced it.
    pub fn index_file_with_meta(
        &self,
        repo_id: &str,
        fullpath: &str,
        filename: &str,
        content: &str,
        meta: &DocMeta,
    ) -> Result<(), AppError> {
        self.write_doc(repo_id, fullpath, filename, content, meta)
    }

    /// Record that a file was examined and is not searchable, without storing any
    /// content. The document exists only for its state: that is what makes the
    /// backfill skip a binary file instead of re-reading it on every pass.
    pub fn mark_file(
        &self,
        repo_id: &str,
        fullpath: &str,
        filename: &str,
        meta: &DocMeta,
    ) -> Result<(), AppError> {
        self.write_doc(repo_id, fullpath, filename, "", meta)
    }

    /// Index a directory entry: searchable by name, never by content.
    pub fn index_directory(
        &self,
        repo_id: &str,
        fullpath: &str,
        filename: &str,
        fs_id: &str,
        mtime: i64,
    ) -> Result<(), AppError> {
        let meta = DocMeta::dir(fs_id, mtime);
        self.write_doc(repo_id, fullpath, filename, "", &meta)
    }

    /// Run [`Self::index_directory`] on a blocking thread and schedule the commit.
    pub async fn index_dir_async(
        &self,
        repo_id: &str,
        fullpath: &str,
        filename: &str,
        fs_id: &str,
        mtime: i64,
    ) -> Result<(), AppError> {
        let idx = self.clone();
        let repo_id = repo_id.to_string();
        let fullpath = fullpath.to_string();
        let filename = filename.to_string();
        let fs_id = fs_id.to_string();
        tokio::task::spawn_blocking(move || {
            idx.index_directory(&repo_id, &fullpath, &filename, &fs_id, mtime)
        })
        .await
        .map_err(|e| AppError::internal(format!("indexer dir task failed: {e}")))??;

        self.schedule_debounced_commit();
        Ok(())
    }

    /// Write a filename-only document before extraction runs.
    pub async fn mark_pending_async(
        &self,
        repo_id: &str,
        fullpath: &str,
        filename: &str,
        fs_id: &str,
    ) -> Result<(), AppError> {
        let idx = self.clone();
        let repo_id = repo_id.to_string();
        let fullpath = fullpath.to_string();
        let filename = filename.to_string();
        let meta = DocMeta::pending(fs_id);
        tokio::task::spawn_blocking(move || idx.mark_file(&repo_id, &fullpath, &filename, &meta))
            .await
            .map_err(|e| AppError::internal(format!("indexer pending task failed: {e}")))??;

        self.schedule_debounced_commit();
        Ok(())
    }

    /// The shared body of the write paths: replace any document at `(repo_id, fullpath)`.
    fn write_doc(
        &self,
        repo_id: &str,
        fullpath: &str,
        filename: &str,
        content: &str,
        meta: &DocMeta,
    ) -> Result<(), AppError> {
        let mut writer = self
            .writer
            .lock()
            .map_err(|e| AppError::internal(format!("indexer mutex poisoned: {e}")))?;

        self.delete_docs_inner(&mut writer, repo_id, fullpath)?;

        let SchemaFields {
            repo_id: repo_id_field,
            fullpath: fullpath_field,
            doc_key: doc_key_field,
            filename: filename_field,
            filename_chars: filename_chars_field,
            content: content_field,
            content_unigram: content_unigram_field,
            is_dir: is_dir_field,
            mtime: mtime_field,
            size: size_field,
            suffix: suffix_field,
            fs_id: fs_id_field,
            extractor_version: version_field,
            status: status_field,
            attempted_at: attempted_field,
        } = self.fields;

        let key = doc_key(repo_id, fullpath);
        let suffix = file_suffix(filename);
        let doc = doc!(
            repo_id_field => repo_id,
            fullpath_field => fullpath,
            doc_key_field => key.as_str(),
            filename_field => filename,
            filename_chars_field => filename,
            content_field => content,
            content_unigram_field => content,
            is_dir_field => u64::from(meta.is_dir),
            mtime_field => meta.mtime,
            size_field => meta.size,
            suffix_field => suffix.as_str(),
            fs_id_field => meta.fs_id.as_str(),
            version_field => meta.extractor_version.to_string(),
            status_field => meta.status.as_str(),
            attempted_field => meta.attempted_at.to_string(),
        );

        writer
            .add_document(doc)
            .map_err(|e| AppError::internal(format!("index add doc: {e}")))?;
        self.pending.fetch_add(1, Ordering::Relaxed);

        // No automatic commit here: the background committer persists pending documents
        // periodically. Call commit() when immediate durability is required.
        Ok(())
    }

    /// The stored state of every requested path, keyed by path; paths never seen are
    /// absent. The lookup is chunked so a repository pass does not build a huge query.
    ///
    /// State comes from fast fields, not the document store: a state lookup for a
    /// batch of paths must not decode up to 8 MiB of stored content per document.
    pub fn doc_states(
        &self,
        repo_id: &str,
        paths: &[String],
    ) -> Result<std::collections::HashMap<String, DocState>, AppError> {
        use std::collections::HashMap;
        use tantivy::query::TermSetQuery;

        let mut out: HashMap<String, DocState> = HashMap::new();
        if paths.is_empty() {
            return Ok(out);
        }
        if let Err(e) = self.reader.reload() {
            tracing::warn!("doc_states: reload failed: {e}");
        }
        let searcher = self.reader.searcher();
        let doc_key_field = self.fields.doc_key;

        // 256 paths per query: a repository pass is a few round trips, yet the
        // query stays cheap.
        const CHUNK: usize = 256;
        for chunk in paths.chunks(CHUNK) {
            let terms: Vec<tantivy::Term> = chunk
                .iter()
                .map(|path| tantivy::Term::from_field_text(doc_key_field, &doc_key(repo_id, path)))
                .collect();
            let query = TermSetQuery::new(terms);
            let top_docs = searcher
                .search(&query, &TopDocs::with_limit(chunk.len()).order_by_score())
                .map_err(|e| AppError::internal(format!("doc_states search: {e}")))?;
            for (_score, address) in top_docs {
                let Some(path) = fast_text(&searcher, address, FIELD_FULLPATH) else {
                    continue;
                };
                let state = DocState {
                    fs_id: fast_text(&searcher, address, FIELD_FS_ID).unwrap_or_default(),
                    extractor_version: fast_text(&searcher, address, FIELD_EXTRACTOR_VERSION)
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0),
                    status: fast_text(&searcher, address, FIELD_STATUS)
                        .map(|s| DocStatus::from_str(&s))
                        .unwrap_or(DocStatus::Indexed),
                    attempted_at: fast_text(&searcher, address, FIELD_ATTEMPTED_AT)
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0),
                    is_dir: fast_u64(&searcher, address, FIELD_IS_DIR).unwrap_or(0) != 0,
                    mtime: fast_i64(&searcher, address, FIELD_MTIME).unwrap_or(0),
                    size: fast_u64(&searcher, address, FIELD_SIZE).unwrap_or(0),
                };
                out.insert(path, state);
            }
        }
        Ok(out)
    }

    /// Run [`Self::index_file_with_meta`] on a blocking thread (tokenization is
    /// CPU-heavy), then schedule the debounced commit.
    pub async fn index_file_with_meta_async(
        &self,
        repo_id: &str,
        fullpath: &str,
        filename: &str,
        content: &str,
        meta: DocMeta,
    ) -> Result<(), AppError> {
        let idx = self.clone();
        let repo_id = repo_id.to_string();
        let fullpath = fullpath.to_string();
        let filename = filename.to_string();
        let content = content.to_string();
        tokio::task::spawn_blocking(move || {
            idx.index_file_with_meta(&repo_id, &fullpath, &filename, &content, &meta)
        })
        .await
        .map_err(|e| AppError::internal(format!("indexer index task failed: {e}")))??;

        self.schedule_debounced_commit();
        Ok(())
    }

    pub async fn mark_file_async(
        &self,
        repo_id: &str,
        fullpath: &str,
        filename: &str,
        meta: DocMeta,
    ) -> Result<(), AppError> {
        let idx = self.clone();
        let repo_id = repo_id.to_string();
        let fullpath = fullpath.to_string();
        let filename = filename.to_string();
        tokio::task::spawn_blocking(move || idx.mark_file(&repo_id, &fullpath, &filename, &meta))
            .await
            .map_err(|e| AppError::internal(format!("indexer mark task failed: {e}")))??;

        self.schedule_debounced_commit();
        Ok(())
    }

    /// Delete the indexed document for `(repo_id, fullpath)`.
    pub fn delete_file(&self, repo_id: &str, fullpath: &str) -> Result<(), AppError> {
        let mut writer = self
            .writer
            .lock()
            .map_err(|e| AppError::internal(format!("indexer mutex poisoned: {e}")))?;
        self.delete_docs_inner(&mut writer, repo_id, fullpath)?;
        self.pending.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Drop every document of a permanently deleted library.
    ///
    /// A purge is irreversible, so the deletion is committed here rather than
    /// batched: the library's extracted plaintext must not outlive its data nor
    /// depend on a later process still running to reach the index.
    pub fn delete_repo(&self, repo_id: &str) -> Result<(), AppError> {
        let mut writer = self
            .writer
            .lock()
            .map_err(|e| AppError::internal(format!("indexer mutex poisoned: {e}")))?;
        writer.delete_term(tantivy::Term::from_field_text(self.fields.repo_id, repo_id));
        writer
            .commit()
            .map_err(|e| AppError::internal(format!("index commit: {e}")))?;
        // The purge committed every pending write too; leaving the counter high
        // would make the next IndexCommit fsync an empty index again and record a
        // successful run for it.
        self.pending.store(0, Ordering::Relaxed);
        Ok(())
    }

    /// Run [`Self::delete_repo`] on a blocking thread.
    pub async fn delete_repo_async(&self, repo_id: &str) -> Result<(), AppError> {
        let idx = self.clone();
        let repo_id = repo_id.to_string();
        tokio::task::spawn_blocking(move || idx.delete_repo(&repo_id))
            .await
            .map_err(|e| AppError::internal(format!("indexer delete task failed: {e}")))?
    }

    /// Explicitly commit all pending index operations (tests, server shutdown).
    pub fn commit(&self) -> Result<(), AppError> {
        let mut writer = self
            .writer
            .lock()
            .map_err(|e| AppError::internal(format!("indexer mutex poisoned: {e}")))?;
        writer
            .commit()
            .map_err(|e| AppError::internal(format!("index commit: {e}")))?;
        self.pending.store(0, Ordering::Relaxed);
        Ok(())
    }

    /// Run `commit` on a blocking thread so the fsync doesn't stall the async executor.
    pub async fn commit_async(&self) -> Result<(), AppError> {
        let idx = self.clone();
        tokio::task::spawn_blocking(move || idx.commit())
            .await
            .map_err(|e| AppError::internal(format!("indexer commit task failed: {e}")))?
    }

    pub async fn index_file_async(
        &self,
        repo_id: &str,
        fullpath: &str,
        filename: &str,
        content: &str,
    ) -> Result<(), AppError> {
        let idx = self.clone();
        let repo_id = repo_id.to_string();
        let fullpath = fullpath.to_string();
        let filename = filename.to_string();
        let content = content.to_string();
        tokio::task::spawn_blocking(move || {
            idx.index_file(&repo_id, &fullpath, &filename, &content)
        })
        .await
        .map_err(|e| AppError::internal(format!("indexer index task failed: {e}")))??;

        self.schedule_debounced_commit();
        Ok(())
    }

    pub async fn delete_file_async(&self, repo_id: &str, fullpath: &str) -> Result<(), AppError> {
        let idx = self.clone();
        let repo_id = repo_id.to_string();
        let fullpath = fullpath.to_string();
        tokio::task::spawn_blocking(move || idx.delete_file(&repo_id, &fullpath))
            .await
            .map_err(|e| AppError::internal(format!("indexer delete task failed: {e}")))??;

        self.schedule_debounced_commit();
        Ok(())
    }

    /// Run `delete_file` on a blocking thread for every path, then schedule a
    /// single debounced commit — one lock acquisition and one commit for the
    /// whole batch instead of one per path (used for directory delete/rename).
    pub async fn delete_files(&self, repo_id: &str, paths: &[String]) -> Result<(), AppError> {
        if paths.is_empty() {
            return Ok(());
        }
        let idx = self.clone();
        let repo_id = repo_id.to_string();
        let paths: Vec<String> = paths.to_vec();
        tokio::task::spawn_blocking(move || -> Result<(), AppError> {
            let mut writer = idx
                .writer
                .lock()
                .map_err(|e| AppError::internal(format!("indexer mutex poisoned: {e}")))?;
            for path in &paths {
                idx.delete_docs_inner(&mut writer, &repo_id, path)?;
            }
            idx.pending.fetch_add(paths.len(), Ordering::Relaxed);
            Ok(())
        })
        .await
        .map_err(|e| AppError::internal(format!("indexer delete task failed: {e}")))??;

        self.schedule_debounced_commit();
        Ok(())
    }

    /// Copy the documents of moved paths to their new location.
    ///
    /// A rename or a move changes the path, not the bytes: the stored fields are
    /// reused, so no block is read and no content is tokenized again. The add is
    /// queued before the delete and both are committed before this returns, so a
    /// reader sees the document at its new path before it disappears from the
    /// old one — never at neither, which is what a delete now + reindex later
    /// pair leaves behind for as long as the queued extraction takes.
    ///
    /// Returns the old paths the index has no document for. A file that was never
    /// indexed cannot be moved, and the caller schedules it for extraction.
    pub async fn move_paths(
        &self,
        repo_id: &str,
        moves: &[(String, String)],
    ) -> Result<Vec<String>, AppError> {
        if moves.is_empty() {
            return Ok(Vec::new());
        }
        let idx = self.clone();
        let repo_id = repo_id.to_string();
        let moves: Vec<(String, String)> = moves.to_vec();
        let (moved, missing) =
            tokio::task::spawn_blocking(move || idx.move_paths_inner(&repo_id, &moves))
                .await
                .map_err(|e| AppError::internal(format!("index move task failed: {e}")))??;

        if moved > 0 {
            // Committed here, not on the debounce: the caller's response is what
            // tells a client its path changed, and a search in between must not
            // find the file at neither path.
            self.commit_async().await?;
        }
        Ok(missing)
    }

    fn move_paths_inner(
        &self,
        repo_id: &str,
        moves: &[(String, String)],
    ) -> Result<(usize, Vec<String>), AppError> {
        use std::collections::HashMap;
        use tantivy::query::{BooleanQuery, Occur, TermQuery};
        use tantivy::schema::IndexRecordOption;

        if let Err(e) = self.reader.reload() {
            tracing::warn!("move_paths: reload failed: {e}");
        }
        let searcher = self.reader.searcher();
        let mut writer = self
            .writer
            .lock()
            .map_err(|e| AppError::internal(format!("indexer mutex poisoned: {e}")))?;

        let SchemaFields {
            repo_id: repo_id_field,
            fullpath: fullpath_field,
            doc_key: doc_key_field,
            filename: filename_field,
            filename_chars: filename_chars_field,
            content: content_field,
            content_unigram: content_unigram_field,
            is_dir: is_dir_field,
            mtime: mtime_field,
            size: size_field,
            suffix: suffix_field,
            fs_id: fs_id_field,
            extractor_version: version_field,
            status: status_field,
            attempted_at: attempted_field,
        } = self.fields;

        let mut missing = Vec::new();
        let mut moved = 0usize;
        // Same chunk size as `doc_states`: one query per 256 paths keeps the
        // `should` clause count sane without a round trip per file.
        const CHUNK: usize = 256;
        for chunk in moves.chunks(CHUNK) {
            let clauses: Vec<(Occur, Box<dyn tantivy::query::Query>)> = chunk
                .iter()
                .map(|(old, _)| {
                    (
                        Occur::Should,
                        Box::new(TermQuery::new(
                            tantivy::Term::from_field_text(fullpath_field, old),
                            IndexRecordOption::Basic,
                        )) as Box<dyn tantivy::query::Query>,
                    )
                })
                .collect();
            let query = BooleanQuery::new(vec![
                (
                    Occur::Must,
                    Box::new(TermQuery::new(
                        tantivy::Term::from_field_text(repo_id_field, repo_id),
                        IndexRecordOption::Basic,
                    )) as Box<dyn tantivy::query::Query>,
                ),
                (
                    Occur::Must,
                    Box::new(BooleanQuery::new(clauses)) as Box<dyn tantivy::query::Query>,
                ),
            ]);
            let top_docs = searcher
                .search(&query, &TopDocs::with_limit(chunk.len()).order_by_score())
                .map_err(|e| AppError::internal(format!("move_paths search: {e}")))?;

            let mut stored: HashMap<String, TantivyDocument> = HashMap::new();
            for (_score, doc_address) in top_docs {
                let doc = searcher
                    .doc::<TantivyDocument>(doc_address)
                    .map_err(|e| AppError::internal(format!("move_paths retrieve doc: {e}")))?;
                let Some(path) = doc.get_first(fullpath_field).and_then(|v| v.as_str()) else {
                    continue;
                };
                stored.insert(path.to_string(), doc);
            }

            for (old, new) in chunk {
                if old == new {
                    // Nothing to move; the document is already where it belongs.
                    continue;
                }
                let Some(doc) = stored.get(old.as_str()) else {
                    missing.push(old.clone());
                    continue;
                };
                // The basename is what `filename` holds, so it follows the path:
                // a file rename changes it, a directory move does not.
                let filename = new.rsplit_once('/').map_or(new.as_str(), |(_, name)| name);
                let text = |field: tantivy::schema::Field| {
                    doc.get_first(field)
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string()
                };
                let content = text(content_field);
                let fs_id = text(fs_id_field);
                let version = text(version_field);
                let status = text(status_field);
                let attempted = text(attempted_field);
                let is_dir = doc
                    .get_first(is_dir_field)
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let mtime = doc
                    .get_first(mtime_field)
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                let size = doc
                    .get_first(size_field)
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let key = doc_key(repo_id, new);
                let suffix = file_suffix(filename);
                let new_doc = doc!(
                    repo_id_field => repo_id,
                    fullpath_field => new.as_str(),
                    doc_key_field => key.as_str(),
                    filename_field => filename,
                    filename_chars_field => filename,
                    content_field => content.as_str(),
                    content_unigram_field => content.as_str(),
                    is_dir_field => is_dir,
                    mtime_field => mtime,
                    size_field => size,
                    suffix_field => suffix.as_str(),
                    fs_id_field => fs_id.as_str(),
                    version_field => version.as_str(),
                    status_field => status.as_str(),
                    attempted_field => attempted.as_str(),
                );
                // Add before delete: if a commit lands between the two writes the
                // document is briefly at both paths, never at neither.
                writer
                    .add_document(new_doc)
                    .map_err(|e| AppError::internal(format!("index move add doc: {e}")))?;
                self.delete_docs_inner(&mut writer, repo_id, old)?;
                moved += 1;
            }
        }
        if moved > 0 {
            self.pending.fetch_add(moved * 2, Ordering::Relaxed);
        }
        Ok((moved, missing))
    }

    /// Whether there are uncommitted index operations since the last commit.
    pub(crate) fn has_pending(&self) -> bool {
        self.pending.load(Ordering::Relaxed) > 0
    }

    /// Coalesce writes into a single commit shortly after the last one, so freshly
    /// indexed documents become searchable without the fsync on the read path.
    fn schedule_debounced_commit(&self) {
        if self.commit_scheduled.swap(true, Ordering::AcqRel) {
            return;
        }
        let idx = self.clone();
        // Debounce on an async task: the sleep coalesces a batch of writes, then
        // the commit runs off the async executor so the Tantivy fsync doesn't
        // occupy a worker. A plain `spawn_blocking(move || commit())` would
        // deadlock under a current-thread runtime (Tantivy's commit waits on its
        // own threads, which can't run while the executor blocks on the join), so
        // only the join is offloaded.
        tokio::runtime::Handle::current().spawn(async move {
            // A big batch commits at once; a trickle waits for the quiet window so
            // writes coalesce into one segment.
            if idx.pending.load(Ordering::Relaxed) < COMMIT_BATCH_OPS {
                tokio::time::sleep(Duration::from_millis(COMMIT_QUIET_MS)).await;
            }
            let commit_idx = idx.clone();
            let thread_handle = std::thread::spawn(move || commit_idx.commit());
            let result = tokio::task::spawn_blocking(move || thread_handle.join()).await;
            // Store `false` before the re-check: a write landing after this store
            // but before the `has_pending` load is seen by the load and
            // re-schedules; one landing before the store is either in this commit
            // or seen by the load.
            idx.commit_scheduled.store(false, Ordering::Release);
            match result {
                Ok(Ok(Ok(()))) => {
                    if idx.has_pending() {
                        idx.schedule_debounced_commit();
                    }
                }
                Ok(Ok(Err(e))) => tracing::warn!("index debounce commit failed: {e}"),
                Ok(Err(e)) => tracing::warn!("index debounce commit panicked: {e:?}"),
                Err(e) => tracing::warn!("index debounce commit join task failed: {e}"),
            }
        });
    }

    /// Explicitly reload the reader to pick up newly committed documents.
    pub fn reload(&self) -> Result<(), AppError> {
        self.reader
            .reload()
            .map_err(|e| AppError::internal(format!("index reload: {e}")))
    }

    /// Search the full-text index and materialize one content snippet per hit.
    ///
    /// This is the convenience used by the indexer's own tests and by callers
    /// that do not paginate. The service path uses [`Self::search_candidates`]
    /// first and materializes snippets only for the page it is about to return.
    pub async fn search(
        &self,
        keyword: &str,
        repo_ids: &[String],
        limit: usize,
        offset: usize,
        filename_only: bool,
    ) -> Result<Vec<IndexHit>, AppError> {
        let (candidates, _total) = self
            .search_candidates(keyword, repo_ids, limit, offset, filename_only)
            .await?;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let pairs: Vec<(String, String)> = candidates
            .iter()
            .map(|candidate| (candidate.repo_id.clone(), candidate.fullpath.clone()))
            .collect();
        let highlights = if filename_only {
            vec![String::new(); pairs.len()]
        } else {
            self.content_highlights(keyword, &pairs).await?
        };
        Ok(candidates
            .into_iter()
            .zip(highlights)
            .map(|(candidate, content_highlight)| IndexHit {
                repo_id: candidate.repo_id,
                fullpath: candidate.fullpath,
                content_highlight,
            })
            .collect())
    }

    /// Search the index and return candidates plus the true number of matching
    /// documents, without touching the document store.
    ///
    /// `total` counts every document matching the query, including hits beyond
    /// `offset + limit`; callers decide how much of that range they serve.
    pub async fn search_candidates(
        &self,
        keyword: &str,
        repo_ids: &[String],
        limit: usize,
        offset: usize,
        filename_only: bool,
    ) -> Result<(Vec<IndexCandidate>, u64), AppError> {
        self.search_candidates_with_filters(
            keyword,
            repo_ids,
            limit,
            offset,
            filename_only,
            &QueryFilters::default(),
        )
        .await
    }

    /// [`Self::search_candidates`] with the Pro filters pushed into the query.
    pub async fn search_candidates_with_filters(
        &self,
        keyword: &str,
        repo_ids: &[String],
        limit: usize,
        offset: usize,
        filename_only: bool,
        filters: &QueryFilters,
    ) -> Result<(Vec<IndexCandidate>, u64), AppError> {
        if !search_input_is_usable(keyword, repo_ids) {
            return Ok((Vec::new(), 0));
        }
        let idx = self.clone();
        let keyword_len = keyword.len();
        let repo_count = repo_ids.len();
        let keyword = keyword.to_string();
        let repo_ids = repo_ids.to_vec();
        let filters = filters.clone();
        let started = Instant::now();
        let join = tokio::task::spawn_blocking(move || {
            idx.search_candidates_sync(&keyword, &repo_ids, limit, offset, filename_only, &filters)
        });
        match tokio::time::timeout(std::time::Duration::from_secs(10), join).await {
            Ok(res) => {
                let (candidates, total) = res.map_err(|e| {
                    AppError::internal(format!("indexer search task failed: {e}"))
                })??;
                let elapsed_ms = started.elapsed().as_millis();
                if elapsed_ms >= SLOW_SEARCH_WARN_MS {
                    tracing::warn!(
                        elapsed_ms,
                        query_len = keyword_len,
                        repos = repo_count,
                        limit,
                        offset,
                        filename_only,
                        returned = candidates.len(),
                        total,
                        "indexer search candidates are slow"
                    );
                } else {
                    tracing::debug!(
                        elapsed_ms,
                        query_len = keyword_len,
                        repos = repo_count,
                        limit,
                        offset,
                        filename_only,
                        returned = candidates.len(),
                        total,
                        "indexer search candidates"
                    );
                }
                Ok((candidates, total))
            }
            Err(_) => {
                tracing::warn!(
                    elapsed_ms = started.elapsed().as_millis(),
                    query_len = keyword_len,
                    repos = repo_count,
                    "indexer search timed out"
                );
                Ok((Vec::new(), 0))
            }
        }
    }

    /// Typo-tolerant candidate lookup: one edit on whole terms, used only when
    /// the exact query found nothing.
    pub async fn search_fuzzy(
        &self,
        keyword: &str,
        repo_ids: &[String],
        limit: usize,
        filename_only: bool,
    ) -> Result<Vec<IndexCandidate>, AppError> {
        let Some(keyword) = fuzzy_keyword(keyword) else {
            return Ok(Vec::new());
        };
        if repo_ids.is_empty() {
            return Ok(Vec::new());
        }
        let idx = self.clone();
        let repo_ids = repo_ids.to_vec();
        tokio::task::spawn_blocking(move || {
            idx.search_fuzzy_sync(&keyword, &repo_ids, limit, filename_only)
        })
        .await
        .map_err(|e| AppError::internal(format!("indexer fuzzy task failed: {e}")))?
    }

    /// Approximate candidate lookup for a CJK query: OR the query's bigrams and
    /// require enough of them to survive. One wrong OCR character breaks two
    /// adjacent bigrams, so this still recalls the document without a dictionary.
    pub async fn search_approximate(
        &self,
        keyword: &str,
        repo_ids: &[String],
        limit: usize,
        filename_only: bool,
        filters: &QueryFilters,
    ) -> Result<Vec<IndexCandidate>, AppError> {
        if repo_ids.is_empty() || self.approximate_cjk_query(keyword, filename_only).is_none() {
            return Ok(Vec::new());
        }
        let idx = self.clone();
        let keyword_len = keyword.len();
        let keyword = keyword.to_string();
        let repo_ids = repo_ids.to_vec();
        let filters = filters.clone();
        let join = tokio::task::spawn_blocking(move || {
            idx.search_approximate_sync(&keyword, &repo_ids, limit, filename_only, &filters)
        });
        match tokio::time::timeout(std::time::Duration::from_secs(10), join).await {
            Ok(res) => res
                .map_err(|e| AppError::internal(format!("indexer approximate task failed: {e}")))?,
            Err(_) => {
                tracing::warn!(
                    query_len = keyword_len,
                    "indexer approximate search timed out"
                );
                Ok(Vec::new())
            }
        }
    }

    /// Candidate lookup through OCR-confusion query variants.
    ///
    /// The exact query already missed; this tries one-character substitutions from
    /// the curated confusion table and runs the normal phrase query on each. It is
    /// most useful for short CJK queries, where bigram overlap has too little signal.
    pub async fn search_ocr_variants(
        &self,
        keyword: &str,
        repo_ids: &[String],
        limit: usize,
        filename_only: bool,
        filters: &QueryFilters,
    ) -> Result<Vec<IndexCandidate>, AppError> {
        if repo_ids.is_empty() || ocr_confusions::variants(keyword, 1).is_empty() {
            return Ok(Vec::new());
        }
        let idx = self.clone();
        let keyword = keyword.to_string();
        let repo_ids = repo_ids.to_vec();
        let filters = filters.clone();
        let join = tokio::task::spawn_blocking(move || {
            idx.search_ocr_variants_sync(&keyword, &repo_ids, limit, filename_only, &filters)
        });
        match tokio::time::timeout(std::time::Duration::from_secs(10), join).await {
            Ok(res) => res
                .map_err(|e| AppError::internal(format!("indexer OCR variant task failed: {e}")))?,
            Err(_) => {
                tracing::warn!("indexer OCR variant search timed out");
                Ok(Vec::new())
            }
        }
    }

    /// Filename suggestions for the search box's combobox.
    ///
    /// A phrase-prefix query over the character field matches the typed substring
    /// without tokenising, so it works the same for Latin and CJK names and needs no
    /// separate suggest index.
    pub async fn suggest_filenames(
        &self,
        keyword: &str,
        repo_ids: &[String],
        limit: usize,
    ) -> Result<Vec<FilenameSuggestion>, AppError> {
        let keyword = keyword.trim();
        if keyword.is_empty() || keyword.chars().count() > 64 || repo_ids.is_empty() {
            return Ok(Vec::new());
        }
        let idx = self.clone();
        let keyword = keyword.to_string();
        let repo_ids = repo_ids.to_vec();
        let join = tokio::task::spawn_blocking(move || {
            idx.suggest_filenames_sync(&keyword, &repo_ids, limit)
        });
        match tokio::time::timeout(std::time::Duration::from_secs(5), join).await {
            Ok(res) => {
                res.map_err(|e| AppError::internal(format!("indexer suggest task failed: {e}")))?
            }
            Err(_) => {
                tracing::warn!("indexer suggest timed out");
                Ok(Vec::new())
            }
        }
    }

    /// Materialize the content snippet for the given `(repo_id, fullpath)` pairs.
    ///
    /// The result is aligned with `hits`; a hit without indexed content gets an
    /// empty string. Prefix-only matches (which a `SnippetGenerator` cannot
    /// highlight) fall back to the substring highlighter.
    pub async fn content_highlights(
        &self,
        keyword: &str,
        hits: &[(String, String)],
    ) -> Result<Vec<String>, AppError> {
        if hits.is_empty() {
            return Ok(Vec::new());
        }
        let idx = self.clone();
        let keyword = keyword.to_string();
        let hits = hits.to_vec();
        let hit_count = hits.len();
        let join =
            tokio::task::spawn_blocking(move || idx.content_highlights_sync(&keyword, &hits));
        match tokio::time::timeout(std::time::Duration::from_secs(10), join).await {
            Ok(res) => res
                .map_err(|e| AppError::internal(format!("indexer highlight task failed: {e}")))?
                .map_err(|e| AppError::internal(format!("indexer highlight failed: {e}"))),
            Err(_) => {
                tracing::warn!(hits = hit_count, "indexer highlight timed out");
                Ok(vec![String::new(); hit_count])
            }
        }
    }

    /// The content-field part of a query: exact/phrase terms via `QueryParser`,
    /// the whitespace-term prefix fallback, and the single-character unigram
    /// lookup. No status filter: that is applied by [`Self::search_text_query`].
    fn content_terms_query(&self, keyword: &str) -> Box<dyn tantivy::query::Query> {
        use tantivy::query::{BooleanQuery, Occur, QueryParser, RegexQuery, TermQuery};
        use tantivy::schema::IndexRecordOption;

        let content_field = self.fields.content;
        let query_parser = QueryParser::for_index(&self.index, vec![content_field]);
        // Lenient parsing: invalid syntax (unbalanced quotes, field:foo, /regex/
        // which is disabled by default) becomes a match-nothing subquery instead
        // of a hard error, so garbage input yields an empty result set.
        let (exact_query, _errors) = query_parser.parse_query_lenient(keyword);
        let mut subqueries: Vec<(Occur, Box<dyn tantivy::query::Query>)> =
            vec![(Occur::Should, exact_query)];

        for term in keyword.split_whitespace() {
            let escaped = regex_escape(&term.to_lowercase());
            let pattern = format!("{escaped}.*");
            if let Ok(regex_q) = RegexQuery::from_pattern(&pattern, content_field) {
                subqueries.push((Occur::Should, Box::new(regex_q)));
            }
        }

        // A single Han/Kana character is a term lookup on the unigram field. The
        // bigram field has no token starting at the last character of a run, so
        // without this a query like `试` could never match `测试`.
        if let Some(ch) = single_cjk_char(keyword) {
            subqueries.push((
                Occur::Should,
                Box::new(TermQuery::new(
                    tantivy::Term::from_field_text(self.fields.content_unigram, &ch.to_string()),
                    IndexRecordOption::Basic,
                )),
            ));
        }

        if subqueries.len() == 1 {
            subqueries
                .into_iter()
                .next()
                .map(|(_, query)| query)
                .expect("non-empty subqueries")
        } else {
            Box::new(BooleanQuery::new(subqueries))
        }
    }

    /// The filename part of a query: word/bigram terms plus an exact character
    /// phrase over the raw keyword, which is the old case-insensitive substring
    /// semantics including punctuation and spaces.
    fn filename_query(&self, keyword: &str) -> Box<dyn tantivy::query::Query> {
        use tantivy::query::{BooleanQuery, Occur, QueryParser};

        let filename_field = self.fields.filename;
        let query_parser = QueryParser::for_index(&self.index, vec![filename_field]);
        let (exact_query, _errors) = query_parser.parse_query_lenient(keyword);
        let mut subqueries: Vec<(Occur, Box<dyn tantivy::query::Query>)> =
            vec![(Occur::Should, exact_query)];
        if let Some(chars_query) = self.filename_chars_query(keyword) {
            subqueries.push((Occur::Should, chars_query));
        }
        if subqueries.len() == 1 {
            subqueries
                .into_iter()
                .next()
                .map(|(_, query)| query)
                .expect("non-empty subqueries")
        } else {
            Box::new(BooleanQuery::new(subqueries))
        }
    }

    /// The raw-keyword character phrase for the filename substring field.
    fn filename_chars_query(&self, keyword: &str) -> Option<Box<dyn tantivy::query::Query>> {
        use tantivy::query::{PhraseQuery, TermQuery};
        use tantivy::schema::IndexRecordOption;

        let field = self.fields.filename_chars;
        let mut analyzer = self.index.tokenizer_for_field(field).ok()?;
        let mut terms: Vec<(usize, tantivy::Term)> = Vec::new();
        let mut stream = analyzer.token_stream(keyword);
        while let Some(token) = stream.next() {
            if token.text.is_empty() {
                continue;
            }
            terms.push((
                token.position,
                tantivy::Term::from_field_text(field, &token.text),
            ));
        }
        match terms.len() {
            0 => None,
            1 => terms
                .pop()
                .map(|(_, term)| -> Box<dyn tantivy::query::Query> {
                    Box::new(TermQuery::new(term, IndexRecordOption::WithFreqs))
                }),
            _ => Some(Box::new(PhraseQuery::new_with_offset(terms))),
        }
    }

    /// The complete text predicate: filename matches always, content matches only
    /// for documents whose `status` is `indexed` (directories and pending names
    /// must not match through the content fields).
    fn search_text_query(
        &self,
        keyword: &str,
        filename_only: bool,
    ) -> Box<dyn tantivy::query::Query> {
        use tantivy::query::{BooleanQuery, Occur, TermQuery};
        use tantivy::schema::IndexRecordOption;

        let filename_clause = self.filename_query(keyword);
        if filename_only {
            return filename_clause;
        }
        let content_terms = self.content_terms_query(keyword);
        let status_clause: Box<dyn tantivy::query::Query> = Box::new(TermQuery::new(
            tantivy::Term::from_field_text(self.fields.status, DocStatus::Indexed.as_str()),
            IndexRecordOption::Basic,
        ));
        let content_clause: Box<dyn tantivy::query::Query> = Box::new(BooleanQuery::new(vec![
            (Occur::Must, content_terms),
            (Occur::Must, status_clause),
        ]));
        Box::new(BooleanQuery::new(vec![
            (Occur::Should, filename_clause),
            (Occur::Should, content_clause),
        ]))
    }

    /// The filter clauses shared by every query path, all `Must`.
    fn filter_queries(&self, filters: &QueryFilters) -> Result<Vec<QueryClause>, AppError> {
        use tantivy::query::{
            BooleanQuery, EmptyQuery, Occur, RegexQuery, TermQuery, TermSetQuery,
        };
        use tantivy::schema::IndexRecordOption;

        let mut clauses: Vec<(Occur, Box<dyn tantivy::query::Query>)> = Vec::new();

        if let Some(prefix) = filters.path_prefix.as_deref() {
            let prefix = prefix.trim_end_matches('/');
            if !prefix.is_empty() {
                // The FST automaton matches whole terms, so a subtree is the exact
                // directory term plus its descendants. An optional-group pattern
                // is rejected by tantivy-fst ("empty match operators").
                let escaped = regex_escape(prefix);
                let exact = RegexQuery::from_pattern(&escaped, self.fields.fullpath)
                    .map_err(|e| AppError::internal(format!("path filter: {e}")))?;
                let descendants =
                    RegexQuery::from_pattern(&format!("{escaped}/.*"), self.fields.fullpath)
                        .map_err(|e| AppError::internal(format!("path filter: {e}")))?;
                let subtree: Box<dyn tantivy::query::Query> = Box::new(BooleanQuery::new(vec![
                    (Occur::Should, Box::new(exact)),
                    (Occur::Should, Box::new(descendants)),
                ]));
                clauses.push((Occur::Must, subtree));
            }
        }

        if let Some(obj_type) = filters.obj_type {
            let wanted = match obj_type {
                FilterObjType::File => 0,
                FilterObjType::Dir => 1,
            };
            clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    tantivy::Term::from_field_u64(self.fields.is_dir, wanted),
                    IndexRecordOption::Basic,
                )),
            ));
        }

        if let Some(suffixes) = filters.suffixes.as_ref() {
            if suffixes.is_empty() {
                clauses.push((Occur::Must, Box::new(EmptyQuery)));
            } else {
                let terms: Vec<tantivy::Term> = suffixes
                    .iter()
                    .map(|suffix| tantivy::Term::from_field_text(self.fields.suffix, suffix))
                    .collect();
                clauses.push((Occur::Must, Box::new(TermSetQuery::new(terms))));
            }
        }

        let time_query = range_or_none(
            filters
                .time_from
                .map(|value| tantivy::Term::from_field_i64(self.fields.mtime, value)),
            filters
                .time_to
                .map(|value| tantivy::Term::from_field_i64(self.fields.mtime, value)),
        );
        if let Some(query) = time_query {
            clauses.push((Occur::Must, query));
        }
        let size_query = range_or_none(
            filters
                .size_from
                .map(|value| tantivy::Term::from_field_u64(self.fields.size, value)),
            filters
                .size_to
                .map(|value| tantivy::Term::from_field_u64(self.fields.size, value)),
        );
        if let Some(query) = size_query {
            clauses.push((Occur::Must, query));
        }

        Ok(clauses)
    }

    fn search_candidates_sync(
        &self,
        keyword: &str,
        repo_ids: &[String],
        limit: usize,
        offset: usize,
        filename_only: bool,
        filters: &QueryFilters,
    ) -> Result<(Vec<IndexCandidate>, u64), AppError> {
        use tantivy::collector::Count;
        use tantivy::query::{BooleanQuery, Occur, TermSetQuery};

        let started = Instant::now();
        // Always reload: cheap, and needed to see documents committed by the
        // debounce, the background committer, or an explicit commit() since the
        // last search. The fsync is never on this read path.
        if let Err(e) = self.reader.reload() {
            tracing::warn!("search: reload failed: {e}");
        }
        let reader = self.reader.clone();
        let searcher = reader.searcher();
        let reload_ms = started.elapsed().as_millis();

        let text_query = self.search_text_query(keyword, filename_only);
        let repo_terms: Vec<tantivy::Term> = repo_ids
            .iter()
            .map(|repo_id| tantivy::Term::from_field_text(self.fields.repo_id, repo_id))
            .collect();
        let repo_query: Box<dyn tantivy::query::Query> = Box::new(TermSetQuery::new(repo_terms));

        let mut clauses: Vec<(Occur, Box<dyn tantivy::query::Query>)> =
            vec![(Occur::Must, text_query), (Occur::Must, repo_query)];
        clauses.extend(self.filter_queries(filters)?);
        let query: Box<dyn tantivy::query::Query> = Box::new(BooleanQuery::new(clauses));
        let build_ms = started.elapsed().as_millis();

        let (top_docs, total) = searcher
            .search(
                &query,
                &(TopDocs::with_limit(limit + offset).order_by_score(), Count),
            )
            .map_err(|e| AppError::internal(format!("search: {e}")))?;
        let search_ms = started.elapsed().as_millis();

        let mut candidates: Vec<IndexCandidate> = Vec::with_capacity(limit);
        for (score, doc_address) in top_docs.into_iter().skip(offset) {
            let doc = searcher
                .doc::<TantivyDocument>(doc_address)
                .map_err(|e| AppError::internal(format!("retrieve doc: {e}")))?;
            let repo_id = doc
                .get_first(self.fields.repo_id)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let fullpath = doc
                .get_first(self.fields.fullpath)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            candidates.push(IndexCandidate {
                repo_id,
                fullpath,
                score,
                approximate: false,
            });
            if candidates.len() >= limit {
                break;
            }
        }

        tracing::debug!(
            reload_ms,
            build_ms,
            search_ms,
            total,
            limit,
            offset,
            filename_only,
            returned = candidates.len(),
            "indexer search_candidates_sync"
        );
        Ok((candidates, total as u64))
    }

    fn search_fuzzy_sync(
        &self,
        keyword: &str,
        repo_ids: &[String],
        limit: usize,
        filename_only: bool,
    ) -> Result<Vec<IndexCandidate>, AppError> {
        use tantivy::query::{BooleanQuery, FuzzyTermQuery, Occur, TermQuery, TermSetQuery};
        use tantivy::schema::IndexRecordOption;

        if let Err(e) = self.reader.reload() {
            tracing::warn!("fuzzy search: reload failed: {e}");
        }
        let searcher = self.reader.searcher();
        let words: Vec<&str> = keyword.split_whitespace().collect();
        let content_words: Vec<(Occur, Box<dyn tantivy::query::Query>)> = words
            .iter()
            .map(|word| {
                (
                    Occur::Must,
                    Box::new(FuzzyTermQuery::new(
                        tantivy::Term::from_field_text(self.fields.content, word),
                        1,
                        true,
                    )) as Box<dyn tantivy::query::Query>,
                )
            })
            .collect();
        let content_clause: Box<dyn tantivy::query::Query> =
            Box::new(BooleanQuery::new(content_words));
        let content_clause: Box<dyn tantivy::query::Query> = Box::new(BooleanQuery::new(vec![
            (Occur::Must, content_clause),
            (
                Occur::Must,
                Box::new(TermQuery::new(
                    tantivy::Term::from_field_text(self.fields.status, DocStatus::Indexed.as_str()),
                    IndexRecordOption::Basic,
                )),
            ),
        ]));
        let filename_words: Vec<(Occur, Box<dyn tantivy::query::Query>)> = words
            .iter()
            .map(|word| {
                (
                    Occur::Must,
                    Box::new(FuzzyTermQuery::new(
                        tantivy::Term::from_field_text(self.fields.filename, word),
                        1,
                        true,
                    )) as Box<dyn tantivy::query::Query>,
                )
            })
            .collect();
        let filename_fuzzy: Box<dyn tantivy::query::Query> =
            Box::new(BooleanQuery::new(filename_words));
        let text_query: Box<dyn tantivy::query::Query> = if filename_only {
            filename_fuzzy
        } else {
            Box::new(BooleanQuery::new(vec![
                (Occur::Should, content_clause),
                (Occur::Should, filename_fuzzy),
            ]))
        };
        let repo_terms: Vec<tantivy::Term> = repo_ids
            .iter()
            .map(|repo_id| tantivy::Term::from_field_text(self.fields.repo_id, repo_id))
            .collect();
        let query: Box<dyn tantivy::query::Query> = Box::new(BooleanQuery::new(vec![
            (Occur::Must, text_query),
            (Occur::Must, Box::new(TermSetQuery::new(repo_terms))),
        ]));
        let top_docs = searcher
            .search(&query, &TopDocs::with_limit(limit).order_by_score())
            .map_err(|e| AppError::internal(format!("fuzzy search: {e}")))?;
        let mut out = Vec::with_capacity(top_docs.len());
        for (score, address) in top_docs {
            let doc = searcher
                .doc::<TantivyDocument>(address)
                .map_err(|e| AppError::internal(format!("fuzzy retrieve doc: {e}")))?;
            let repo_id = doc
                .get_first(self.fields.repo_id)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let fullpath = doc
                .get_first(self.fields.fullpath)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            out.push(IndexCandidate {
                repo_id,
                fullpath,
                score,
                approximate: true,
            });
        }
        Ok(out)
    }

    /// Whitespace-joined CJK bigrams of a query, for the substring highlighter.
    fn approximate_highlight_terms(&self, keyword: &str) -> String {
        let Ok(mut analyzer) = self.index.tokenizer_for_field(self.fields.content) else {
            return String::new();
        };
        let mut terms: Vec<String> = Vec::new();
        let mut stream = analyzer.token_stream(keyword);
        while let Some(token) = stream.next() {
            let token_chars: Vec<char> = token.text.chars().collect();
            if token_chars.len() >= 2
                && token_chars.iter().all(|c| tokenizer::is_cjk_run_char(*c))
                && !terms.iter().any(|existing| existing == &token.text)
            {
                terms.push(token.text.clone());
            }
        }
        terms.join(" ")
    }

    /// Build the bigram-overlap predicate for an approximate CJK query.
    ///
    /// Only a query that is essentially CJK participates: mixing an ASCII word into
    /// a bigram-OR query would either be ignored or require a different matcher, so
    /// that case stays with the exact and fuzzy paths.
    fn approximate_cjk_query(
        &self,
        keyword: &str,
        filename_only: bool,
    ) -> Option<Box<dyn tantivy::query::Query>> {
        use tantivy::query::{BooleanQuery, Occur, TermQuery};
        use tantivy::schema::IndexRecordOption;

        let cjk_chars = keyword
            .chars()
            .filter(|c| tokenizer::is_cjk_run_char(*c))
            .count();
        if cjk_chars < 4 || keyword.chars().any(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        let field = if filename_only {
            self.fields.filename
        } else {
            self.fields.content
        };
        let mut analyzer = self.index.tokenizer_for_field(field).ok()?;
        let mut terms: Vec<String> = Vec::new();
        let mut stream = analyzer.token_stream(keyword);
        while let Some(token) = stream.next() {
            let token_chars: Vec<char> = token.text.chars().collect();
            if token_chars.len() < 2 || !token_chars.iter().all(|c| tokenizer::is_cjk_run_char(*c))
            {
                continue;
            }
            if !terms.iter().any(|existing| existing == &token.text) {
                terms.push(token.text.clone());
            }
        }
        if terms.len() < 2 {
            return None;
        }
        let clauses: Vec<(Occur, Box<dyn tantivy::query::Query>)> = terms
            .iter()
            .map(|term| {
                (
                    Occur::Should,
                    Box::new(TermQuery::new(
                        tantivy::Term::from_field_text(field, term),
                        IndexRecordOption::WithFreqs,
                    )) as Box<dyn tantivy::query::Query>,
                )
            })
            .collect();
        let mut bigrams = BooleanQuery::new(clauses);
        // One wrong character breaks at most two bigrams; keep the rest.
        bigrams.set_minimum_number_should_match(terms.len().saturating_sub(2).max(1));
        let text_query: Box<dyn tantivy::query::Query> = Box::new(bigrams);
        if filename_only {
            Some(text_query)
        } else {
            Some(Box::new(BooleanQuery::new(vec![
                (Occur::Must, text_query),
                (
                    Occur::Must,
                    Box::new(TermQuery::new(
                        tantivy::Term::from_field_text(
                            self.fields.status,
                            DocStatus::Indexed.as_str(),
                        ),
                        IndexRecordOption::Basic,
                    )),
                ),
            ])))
        }
    }

    fn search_approximate_sync(
        &self,
        keyword: &str,
        repo_ids: &[String],
        limit: usize,
        filename_only: bool,
        filters: &QueryFilters,
    ) -> Result<Vec<IndexCandidate>, AppError> {
        use tantivy::query::{BooleanQuery, Occur, TermSetQuery};

        let Some(text_query) = self.approximate_cjk_query(keyword, filename_only) else {
            return Ok(Vec::new());
        };
        if let Err(e) = self.reader.reload() {
            tracing::warn!("approximate search: reload failed: {e}");
        }
        let searcher = self.reader.searcher();
        let repo_terms: Vec<tantivy::Term> = repo_ids
            .iter()
            .map(|repo_id| tantivy::Term::from_field_text(self.fields.repo_id, repo_id))
            .collect();
        let mut clauses: Vec<(Occur, Box<dyn tantivy::query::Query>)> = vec![
            (Occur::Must, text_query),
            (Occur::Must, Box::new(TermSetQuery::new(repo_terms))),
        ];
        clauses.extend(self.filter_queries(filters)?);
        let query: Box<dyn tantivy::query::Query> = Box::new(BooleanQuery::new(clauses));
        let top_docs = searcher
            .search(&query, &TopDocs::with_limit(limit).order_by_score())
            .map_err(|e| AppError::internal(format!("approximate search: {e}")))?;
        let mut out = Vec::with_capacity(top_docs.len());
        for (score, address) in top_docs {
            let doc = searcher
                .doc::<TantivyDocument>(address)
                .map_err(|e| AppError::internal(format!("approximate retrieve doc: {e}")))?;
            let repo_id = doc
                .get_first(self.fields.repo_id)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let fullpath = doc
                .get_first(self.fields.fullpath)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            out.push(IndexCandidate {
                repo_id,
                fullpath,
                score,
                approximate: true,
            });
        }
        Ok(out)
    }

    fn search_ocr_variants_sync(
        &self,
        keyword: &str,
        repo_ids: &[String],
        limit: usize,
        filename_only: bool,
        filters: &QueryFilters,
    ) -> Result<Vec<IndexCandidate>, AppError> {
        use tantivy::query::{BooleanQuery, Occur, TermSetQuery};

        let variants = ocr_confusions::variants(keyword, 16);
        if variants.is_empty() {
            return Ok(Vec::new());
        }
        if let Err(e) = self.reader.reload() {
            tracing::warn!("OCR variant search: reload failed: {e}");
        }
        let searcher = self.reader.searcher();
        let mut text_clauses: Vec<(Occur, Box<dyn tantivy::query::Query>)> = variants
            .iter()
            .map(|variant| {
                (
                    Occur::Should,
                    self.search_text_query(variant, filename_only),
                )
            })
            .collect();
        if text_clauses.len() == 1 {
            // Keep the Boolean wrapper so scoring stays uniform with the multi-variant
            // case and the minimum-should-match default (1) is explicit.
            text_clauses.push((Occur::Should, Box::new(tantivy::query::EmptyQuery)));
        }
        let repo_terms: Vec<tantivy::Term> = repo_ids
            .iter()
            .map(|repo_id| tantivy::Term::from_field_text(self.fields.repo_id, repo_id))
            .collect();
        let mut clauses: Vec<(Occur, Box<dyn tantivy::query::Query>)> = vec![
            (Occur::Must, Box::new(BooleanQuery::new(text_clauses))),
            (Occur::Must, Box::new(TermSetQuery::new(repo_terms))),
        ];
        clauses.extend(self.filter_queries(filters)?);
        let query: Box<dyn tantivy::query::Query> = Box::new(BooleanQuery::new(clauses));
        let top_docs = searcher
            .search(&query, &TopDocs::with_limit(limit).order_by_score())
            .map_err(|e| AppError::internal(format!("OCR variant search: {e}")))?;
        let mut out = Vec::with_capacity(top_docs.len());
        for (score, address) in top_docs {
            let doc = searcher
                .doc::<TantivyDocument>(address)
                .map_err(|e| AppError::internal(format!("OCR variant retrieve doc: {e}")))?;
            let repo_id = doc
                .get_first(self.fields.repo_id)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let fullpath = doc
                .get_first(self.fields.fullpath)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            out.push(IndexCandidate {
                repo_id,
                fullpath,
                score,
                approximate: true,
            });
        }
        Ok(out)
    }

    fn suggest_filenames_sync(
        &self,
        keyword: &str,
        repo_ids: &[String],
        limit: usize,
    ) -> Result<Vec<FilenameSuggestion>, AppError> {
        use tantivy::query::{BooleanQuery, Occur, PhrasePrefixQuery, TermSetQuery};

        let field = self.fields.filename_chars;
        let Ok(mut analyzer) = self.index.tokenizer_for_field(field) else {
            return Ok(Vec::new());
        };
        let mut terms: Vec<(usize, tantivy::Term)> = Vec::new();
        let mut stream = analyzer.token_stream(keyword);
        while let Some(token) = stream.next() {
            if token.text.is_empty() {
                continue;
            }
            terms.push((
                token.position,
                tantivy::Term::from_field_text(field, &token.text),
            ));
        }
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let mut prefix_query = PhrasePrefixQuery::new_with_offset(terms);
        prefix_query.set_max_expansions(64);
        let repo_terms: Vec<tantivy::Term> = repo_ids
            .iter()
            .map(|repo_id| tantivy::Term::from_field_text(self.fields.repo_id, repo_id))
            .collect();
        let query: Box<dyn tantivy::query::Query> = Box::new(BooleanQuery::new(vec![
            (Occur::Must, Box::new(prefix_query)),
            (Occur::Must, Box::new(TermSetQuery::new(repo_terms))),
        ]));
        if let Err(e) = self.reader.reload() {
            tracing::warn!("suggest: reload failed: {e}");
        }
        let searcher = self.reader.searcher();
        let top_docs = searcher
            .search(&query, &TopDocs::with_limit(limit).order_by_score())
            .map_err(|e| AppError::internal(format!("suggest search: {e}")))?;
        let mut out = Vec::with_capacity(top_docs.len());
        for (_score, address) in top_docs {
            let Some(repo_id) = fast_text(&searcher, address, FIELD_REPO_ID) else {
                continue;
            };
            let Some(fullpath) = fast_text(&searcher, address, FIELD_FULLPATH) else {
                continue;
            };
            let filename = fullpath
                .rsplit_once('/')
                .map_or(fullpath.as_str(), |(_, name)| name)
                .to_string();
            let is_dir = fast_u64(&searcher, address, FIELD_IS_DIR).unwrap_or(0) != 0;
            out.push(FilenameSuggestion {
                repo_id,
                fullpath,
                filename,
                is_dir,
            });
        }
        Ok(out)
    }

    fn content_highlights_sync(
        &self,
        keyword: &str,
        hits: &[(String, String)],
    ) -> Result<Vec<String>, AppError> {
        use tantivy::query::{BooleanQuery, Occur, TermQuery};
        use tantivy::schema::IndexRecordOption;
        use tantivy::snippet::SnippetGenerator;

        let mut out = vec![String::new(); hits.len()];
        if hits.is_empty() {
            return Ok(out);
        }
        if let Err(e) = self.reader.reload() {
            tracing::warn!("highlight: reload failed: {e}");
        }
        let reader = self.reader.clone();
        let searcher = reader.searcher();
        let SchemaFields {
            repo_id: repo_id_field,
            fullpath: fullpath_field,
            content: content_field,
            ..
        } = self.fields;

        let text_query = self.content_terms_query(keyword);
        let generator = SnippetGenerator::create(&searcher, &*text_query, content_field)
            .map_err(|e| AppError::internal(format!("create snippet generator: {e}")))?;
        // When the exact query found nothing, the document may have been recalled
        // through the bigram-overlap fallback; its surviving bigrams still make a
        // useful highlighted fragment.
        let approximate_terms = self.approximate_highlight_terms(keyword);

        // One query per chunk keeps the `should` clause count sane without a
        // round trip per hit. 128 pairs is the same order as `doc_states`.
        const CHUNK: usize = 128;
        for (chunk_index, chunk) in hits.chunks(CHUNK).enumerate() {
            let mut clauses: Vec<(Occur, Box<dyn tantivy::query::Query>)> =
                Vec::with_capacity(chunk.len());
            for (repo_id, fullpath) in chunk {
                let pair: Box<dyn tantivy::query::Query> = Box::new(BooleanQuery::new(vec![
                    (
                        Occur::Must,
                        Box::new(TermQuery::new(
                            tantivy::Term::from_field_text(repo_id_field, repo_id),
                            IndexRecordOption::Basic,
                        )) as Box<dyn tantivy::query::Query>,
                    ),
                    (
                        Occur::Must,
                        Box::new(TermQuery::new(
                            tantivy::Term::from_field_text(fullpath_field, fullpath),
                            IndexRecordOption::Basic,
                        )) as Box<dyn tantivy::query::Query>,
                    ),
                ]));
                clauses.push((Occur::Should, pair));
            }
            let query = BooleanQuery::new(clauses);
            let docs = searcher
                .search(&query, &TopDocs::with_limit(chunk.len()).order_by_score())
                .map_err(|e| AppError::internal(format!("highlight search: {e}")))?;
            let mut contents: std::collections::HashMap<(String, String), String> =
                std::collections::HashMap::new();
            for (_score, doc_address) in docs {
                let doc = searcher
                    .doc::<TantivyDocument>(doc_address)
                    .map_err(|e| AppError::internal(format!("highlight retrieve doc: {e}")))?;
                let Some(repo_id) = doc.get_first(repo_id_field).and_then(|v| v.as_str()) else {
                    continue;
                };
                let Some(fullpath) = doc.get_first(fullpath_field).and_then(|v| v.as_str()) else {
                    continue;
                };
                let content = doc
                    .get_first(content_field)
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                contents.insert(
                    (repo_id.to_string(), fullpath.to_string()),
                    content.to_string(),
                );
            }
            for (offset_in_chunk, key) in chunk.iter().enumerate() {
                if let Some(content) = contents.get(key) {
                    let mut highlight = render_content_highlight(&generator, content, keyword);
                    if highlight.is_empty() && !approximate_terms.is_empty() {
                        highlight = build_content_highlight(content, &approximate_terms);
                    }
                    out[chunk_index * CHUNK + offset_in_chunk] = highlight;
                }
            }
        }
        Ok(out)
    }

    /// Delete the document at `(repo_id, fullpath)`.
    ///
    /// The unique `doc_key` makes this a single term delete instead of a query
    /// over the repo term and the path term.
    fn delete_docs_inner(
        &self,
        writer: &mut tantivy::IndexWriter<TantivyDocument>,
        repo_id: &str,
        fullpath: &str,
    ) -> Result<(), AppError> {
        let key = doc_key(repo_id, fullpath);
        writer.delete_term(tantivy::Term::from_field_text(self.fields.doc_key, &key));
        Ok(())
    }

    /// Every path this repository's index still holds a document for, except
    /// documents whose text was injected by hand (`u32::MAX` extractor version):
    /// those are not derived from a file, so a missing path is no evidence that
    /// the document is stale.
    ///
    /// The backfill compares this against the paths the HEAD tree holds and drops
    /// the difference. That is the only recovery for a delete/rename whose
    /// best-effort index cleanup failed; without it the old document outlives the
    /// file forever (a reindex only ever adds).
    pub fn list_reconcilable_paths(&self, repo_id: &str) -> Result<Vec<String>, AppError> {
        /// Memory guard for enormous libraries: the next pass continues the same
        /// order, so a bounded pass still converges.
        const MAX_PATHS: usize = 500_000;

        if let Err(e) = self.reader.reload() {
            tracing::warn!("list_reconcilable_paths: reload failed: {e}");
        }
        let searcher = self.reader.searcher();
        let mut out = Vec::new();
        // The path set is needed for reconciliation only; reading it from the
        // columnar fast fields avoids decoding every document's stored content.
        for segment_reader in searcher.segment_readers() {
            let fast_fields = segment_reader.fast_fields();
            let repo_column = fast_fields
                .str(FIELD_REPO_ID)
                .map_err(|e| AppError::internal(format!("reconcile repo column: {e}")))?;
            let path_column = fast_fields
                .str(FIELD_FULLPATH)
                .map_err(|e| AppError::internal(format!("reconcile path column: {e}")))?;
            let version_column = fast_fields.str(FIELD_EXTRACTOR_VERSION).ok().flatten();
            let (Some(repo_column), Some(path_column)) = (repo_column, path_column) else {
                continue;
            };
            let mut repo_buf = String::new();
            let mut path_buf = String::new();
            let mut version_buf = String::new();
            for doc_id in segment_reader.doc_ids_alive() {
                if out.len() >= MAX_PATHS {
                    break;
                }
                if !read_str_column(&repo_column, doc_id, &mut repo_buf) || repo_buf != repo_id {
                    continue;
                }
                let manual = version_column.as_ref().is_some_and(|column| {
                    read_str_column(column, doc_id, &mut version_buf)
                        && version_buf.parse::<u32>().ok() == Some(DocMeta::MANUAL_VERSION)
                });
                if manual {
                    continue;
                }
                if read_str_column(&path_column, doc_id, &mut path_buf) && !path_buf.is_empty() {
                    out.push(path_buf.clone());
                }
            }
            if out.len() >= MAX_PATHS {
                break;
            }
        }
        if out.len() >= MAX_PATHS {
            tracing::warn!(
                repo_id,
                paths = out.len(),
                "index reconciliation reads at most {MAX_PATHS} paths per pass"
            );
        }
        Ok(out)
    }

    /// Run [`Self::list_reconcilable_paths`] on a blocking thread.
    pub async fn list_reconcilable_paths_async(
        &self,
        repo_id: &str,
    ) -> Result<Vec<String>, AppError> {
        let idx = self.clone();
        let repo_id = repo_id.to_string();
        tokio::task::spawn_blocking(move || idx.list_reconcilable_paths(&repo_id))
            .await
            .map_err(|e| AppError::internal(format!("indexer path list task failed: {e}")))?
    }

    /// Retrieve the stored indexed text content for a `(repo_id, fullpath)` pair, or
    /// `None` when the file is not indexed (e.g. binary, or not yet processed).
    pub async fn get_indexed_content(
        &self,
        repo_id: &str,
        fullpath: &str,
    ) -> Result<Option<String>, AppError> {
        // Reload so the reader sees documents committed by the debounce or the
        // background committer. Reads never fsync.
        if let Err(e) = self.reader.reload() {
            tracing::warn!("get_indexed_content: reload failed: {e}");
        }

        use tantivy::query::{BooleanQuery, Occur, TermQuery};
        use tantivy::schema::IndexRecordOption;

        let SchemaFields {
            repo_id: repo_id_field,
            fullpath: fullpath_field,
            content: content_field,
            status: status_field,
            ..
        } = self.fields;

        let subqueries: Vec<(Occur, Box<dyn tantivy::query::Query>)> = vec![
            (
                Occur::Must,
                Box::new(TermQuery::new(
                    tantivy::Term::from_field_text(repo_id_field, repo_id),
                    IndexRecordOption::Basic,
                )),
            ),
            (
                Occur::Must,
                Box::new(TermQuery::new(
                    tantivy::Term::from_field_text(fullpath_field, fullpath),
                    IndexRecordOption::Basic,
                )),
            ),
            // A "skipped"/"failed" document has no text; reporting it as empty
            // indexed content would be indistinguishable from a truly empty file.
            (
                Occur::Must,
                Box::new(TermQuery::new(
                    tantivy::Term::from_field_text(status_field, DocStatus::Indexed.as_str()),
                    IndexRecordOption::Basic,
                )),
            ),
        ];
        let query = BooleanQuery::new(subqueries);

        let searcher = self.reader.searcher();
        let top_docs = searcher
            .search(&query, &TopDocs::with_limit(1).order_by_score())
            .map_err(|e| AppError::internal(format!("get_indexed_content search: {e}")))?;

        let Some((_score, doc_address)) = top_docs.into_iter().next() else {
            return Ok(None);
        };

        let doc = searcher
            .doc::<TantivyDocument>(doc_address)
            .map_err(|e| AppError::internal(format!("get_indexed_content retrieve doc: {e}")))?;

        let content = doc
            .get_first(content_field)
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        Ok(content)
    }
}

/// Locate every case-insensitive occurrence of `terms` in `hay`, returning byte
/// ranges guaranteed to be valid char boundaries of `hay` so callers can slice
/// with them.
///
/// `hay_lower` must be `hay.to_lowercase()`. Its byte offsets only map back onto
/// `hay` when lowercasing preserved the byte length; for characters that change
/// length (`İ` → `i̇`, `ẞ` → `ß`, `ﬃ` → `ffi`) they do not, and slicing `hay`
/// with them panics. Fall back there to an ASCII-case-insensitive byte scan,
/// which is length preserving.
fn find_match_ranges(hay: &str, hay_lower: &str, terms: &[String]) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();

    if hay_lower.len() == hay.len() {
        // Equal total length still does not imply equal byte offsets: a character
        // whose lowercase form grows (U+0130 `İ` -> "i" + combining dot) can be
        // compensated by one that shrinks (`ẞ` -> `ß`) in the same string. The
        // offsets then point into the middle of a character, and slicing the
        // original with them panics. Only take this fast path when every range is
        // a valid boundary of `hay`; otherwise fall back to the length-preserving
        // ASCII scan below.
        let mut boundary_safe = true;
        'terms: for term in terms {
            let mut from = 0;
            while let Some(rel) = hay_lower[from..].find(term.as_str()) {
                let s = from + rel;
                let e = s + term.len();
                if e > hay.len() {
                    break;
                }
                if !hay.is_char_boundary(s) || !hay.is_char_boundary(e) {
                    boundary_safe = false;
                    break 'terms;
                }
                ranges.push((s, e));
                from = e;
            }
        }
        if boundary_safe {
            return ranges;
        }
        ranges.clear();
    }

    let hay_bytes = hay.as_bytes();
    for term in terms {
        let term_bytes = term.as_bytes();
        if term_bytes.is_empty() || hay_bytes.len() < term_bytes.len() {
            continue;
        }
        let mut i = 0;
        while i + term_bytes.len() <= hay_bytes.len() {
            let end = i + term_bytes.len();
            // Only accept matches that begin and end on char boundaries, so the
            // resulting range is always sliceable.
            if hay.is_char_boundary(i)
                && hay.is_char_boundary(end)
                && hay_bytes[i..end].eq_ignore_ascii_case(term_bytes)
            {
                ranges.push((i, end));
                i = end;
            } else {
                i += 1;
            }
        }
    }
    ranges
}

/// Locate the earliest case-insensitive occurrence of any term, without
/// collecting every occurrence.
///
/// The highlight needs one position, while [`find_match_ranges`] pushes every
/// occurrence in the document into a vector: on a common word in an 8 MiB
/// document that is millions of ranges allocated only to take their minimum.
fn find_first_match(hay: &str, hay_lower: &str, terms: &[String]) -> Option<usize> {
    let mut best: Option<usize> = None;
    if hay_lower.len() == hay.len() {
        for term in terms {
            let Some(rel) = hay_lower.find(term.as_str()) else {
                continue;
            };
            let end = rel + term.len();
            // A lowercase form that changes length can shift later offsets; only
            // trust the fast path when this match is a boundary in both strings.
            if end <= hay.len()
                && hay.is_char_boundary(rel)
                && hay.is_char_boundary(end)
                && hay_lower.is_char_boundary(rel)
                && hay_lower.is_char_boundary(end)
            {
                best = Some(best.map_or(rel, |current| current.min(rel)));
            }
        }
        if best.is_some() {
            return best;
        }
    }

    // Length-preserving ASCII-case-insensitive fallback, first occurrence only.
    let hay_bytes = hay.as_bytes();
    for term in terms {
        let term_bytes = term.as_bytes();
        if term_bytes.is_empty() || hay_bytes.len() < term_bytes.len() {
            continue;
        }
        let mut i = 0;
        while i + term_bytes.len() <= hay_bytes.len() {
            let end = i + term_bytes.len();
            if hay.is_char_boundary(i)
                && hay.is_char_boundary(end)
                && hay_bytes[i..end].eq_ignore_ascii_case(term_bytes)
            {
                best = Some(best.map_or(i, |current| current.min(i)));
                break;
            }
            i += 1;
        }
    }
    best
}

/// Escape a literal string for the tantivy-fst regex automaton.
fn regex_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len() + 4);
    for c in text.chars() {
        match c {
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
            | '#' => {
                escaped.push('\\');
                escaped.push(c);
            }
            c => escaped.push(c),
        }
    }
    escaped
}

/// A fast-field range query, or `None` when both bounds are open.
fn range_or_none(
    lower: Option<tantivy::Term>,
    upper: Option<tantivy::Term>,
) -> Option<Box<dyn tantivy::query::Query>> {
    use std::ops::Bound;
    use tantivy::query::RangeQuery;

    let lower = lower.map_or(Bound::Unbounded, Bound::Included);
    let upper = upper.map_or(Bound::Unbounded, Bound::Included);
    if matches!(lower, Bound::Unbounded) && matches!(upper, Bound::Unbounded) {
        return None;
    }
    Some(Box::new(RangeQuery::new(lower, upper)))
}

/// The unique document key: `repo_id` and `fullpath` in one term.
fn doc_key(repo_id: &str, fullpath: &str) -> String {
    let mut key = String::with_capacity(repo_id.len() + fullpath.len() + 1);
    key.push_str(repo_id);
    key.push('\u{0}');
    key.push_str(fullpath);
    key
}

/// Lower-cased text after the last dot, or empty. Directories never carry one.
fn file_suffix(filename: &str) -> String {
    match filename.rsplit_once('.') {
        Some((_, suffix)) if !suffix.is_empty() => suffix.to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// Read one string fast-field value for a document id inside a segment.
fn read_str_column(column: &tantivy::columnar::StrColumn, doc_id: u32, out: &mut String) -> bool {
    let Some(term_ord) = column.ords().first(doc_id) else {
        return false;
    };
    column.ord_to_str(term_ord, out).is_ok()
}

/// Read one string fast field for a document address.
fn fast_text(
    searcher: &tantivy::Searcher,
    address: tantivy::DocAddress,
    field_name: &str,
) -> Option<String> {
    let segment = searcher.segment_reader(address.segment_ord);
    let column = segment.fast_fields().str(field_name).ok()??;
    let term_ord = column.ords().first(address.doc_id)?;
    let mut out = String::new();
    column.ord_to_str(term_ord, &mut out).ok()?;
    Some(out)
}

/// Read one u64 fast field for a document address.
fn fast_u64(
    searcher: &tantivy::Searcher,
    address: tantivy::DocAddress,
    field_name: &str,
) -> Option<u64> {
    let segment = searcher.segment_reader(address.segment_ord);
    segment
        .fast_fields()
        .u64(field_name)
        .ok()?
        .first(address.doc_id)
}

/// Read one i64 fast field for a document address.
fn fast_i64(
    searcher: &tantivy::Searcher,
    address: tantivy::DocAddress,
    field_name: &str,
) -> Option<i64> {
    let segment = searcher.segment_reader(address.segment_ord);
    segment
        .fast_fields()
        .i64(field_name)
        .ok()?
        .first(address.doc_id)
}

/// One or more ASCII words, at least one long enough for one edit to be a typo
/// rather than a different word.
fn fuzzy_keyword(keyword: &str) -> Option<String> {
    let keyword = keyword.trim();
    if !(4..=64).contains(&keyword.len()) {
        return None;
    }
    let words: Vec<&str> = keyword.split_whitespace().collect();
    if words.is_empty() {
        return None;
    }
    let valid = words
        .iter()
        .all(|word| !word.is_empty() && word.chars().all(|c| c.is_ascii_alphabetic()));
    valid.then(|| keyword.to_ascii_lowercase())
}

/// The one Han/Kana character a query asks for, if that is all it is.
fn single_cjk_char(keyword: &str) -> Option<char> {
    let mut chars = keyword.trim().chars();
    let first = chars.next()?;
    if chars.next().is_none() && tokenizer::is_cjk_run_char(first) {
        Some(first)
    } else {
        None
    }
}

/// Whether a keyword/repo pair may be handed to the query path at all.
fn search_input_is_usable(keyword: &str, repo_ids: &[String]) -> bool {
    !keyword.trim().is_empty() && !repo_ids.is_empty() && keyword.len() <= MAX_SEARCH_KEYWORD_LEN
}

/// Render one hit's content snippet from the analyzer-aware generator.
///
/// `SnippetGenerator` does not highlight regex-prefix matches (regex queries
/// expose no terms), so an empty snippet falls back to the substring
/// highlighter, which is what the prefix fallback needs. The fragment's byte
/// range decides the `…` markers so a truncated window looks like before.
fn render_content_highlight(
    generator: &tantivy::snippet::SnippetGenerator,
    content: &str,
    keyword: &str,
) -> String {
    let mut snippet = generator.snippet(content);
    if snippet.is_empty() {
        return build_content_highlight(content, keyword);
    }
    snippet.set_snippet_prefix_postfix("<mark>", "</mark>");
    let range = snippet.fragment_range();
    let mut html = snippet.to_html();
    if range.start > 0 {
        html.insert(0, '…');
    }
    if range.end < content.len() {
        html.push('…');
    }
    html
}

/// Build an HTML snippet from `content` highlighting matches of any
/// whitespace-separated term in `query`; empty when no term matches. The output is
/// HTML-escaped except for the injected `<mark>` tags, so it is safe to render as
/// raw HTML.
fn build_content_highlight(content: &str, query: &str) -> String {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if terms.is_empty() || content.is_empty() {
        return String::new();
    }

    // Locate the earliest match (byte offset). `to_lowercase` is byte-length
    // preserving for ASCII/CJK but not for every character (`İ`, `ẞ`, `ﬃ` change
    // length), so the offset only places the window and is snapped to a boundary.
    let lower = content.to_lowercase();
    let Some(start_match) = find_first_match(content, &lower, &terms) else {
        return String::new();
    };

    // A ~120-char window roughly centred on the first match.
    const WINDOW: usize = 120;
    let radius = WINDOW / 2;
    let win_start = snap_char_boundary(content, start_match.saturating_sub(radius));
    let win_end = snap_char_boundary(content, (start_match + radius).min(content.len()));

    let prefix = if win_start > 0 { "…" } else { "" };
    let suffix = if win_end < content.len() { "…" } else { "" };
    let window = &content[win_start..win_end];

    // Collect every match within the window, merge overlaps, then escape segments
    // and wrap matches in <mark>.
    let win_lower = window.to_lowercase();
    let mut ranges: Vec<(usize, usize)> = find_match_ranges(window, &win_lower, &terms);
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in ranges {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
            continue;
        }
        merged.push((s, e));
    }

    let mut out = String::with_capacity(window.len() + merged.len() * 13);
    let mut cursor = 0;
    for (s, e) in merged {
        out.push_str(&html_escape(&window[cursor..s]));
        out.push_str("<mark>");
        out.push_str(&html_escape(&window[s..e]));
        out.push_str("</mark>");
        cursor = e;
    }
    out.push_str(&html_escape(&window[cursor..]));

    format!("{prefix}{out}{suffix}")
}

/// Highlight every case-insensitive occurrence of `query` in a file name.
///
/// Filenames are rendered as HTML with `|safe` for this field, so every segment is
/// escaped here and only the `<mark>` wrapper is injected. Returns an empty string
/// when nothing matches (the caller renders the plain, template-escaped name).
pub fn build_name_highlight(name: &str, query: &str) -> String {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|term| term.to_lowercase())
        .filter(|term| !term.is_empty())
        .collect();
    if terms.is_empty() || name.is_empty() {
        return String::new();
    }
    let lower = name.to_lowercase();
    let mut ranges = find_match_ranges(name, &lower, &terms);
    if ranges.is_empty() {
        return String::new();
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
            continue;
        }
        merged.push((start, end));
    }
    let mut out = String::with_capacity(name.len() + merged.len() * 13);
    let mut cursor = 0;
    for (start, end) in merged {
        out.push_str(&html_escape(&name[cursor..start]));
        out.push_str("<mark>");
        out.push_str(&html_escape(&name[start..end]));
        out.push_str("</mark>");
        cursor = end;
    }
    out.push_str(&html_escape(&name[cursor..]));
    out
}

/// Snap `i` down to the nearest UTF-8 char boundary.
fn snap_char_boundary(s: &str, mut i: usize) -> usize {
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// One entry found by a subtree walk: what the pipeline needs without re-reading the directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    /// Repo-absolute path with a leading `/`.
    pub path: String,
    /// The entry's `fs_id`, i.e. its content identity (or the directory object id).
    pub fs_id: String,
    pub size: i64,
    pub mtime: i64,
    pub is_dir: bool,
}

/// One file found by a subtree walk; directories are filtered out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    /// Repo-absolute path with a leading `/`.
    pub path: String,
    /// The file's `fs_id`, i.e. its content identity.
    pub fs_id: String,
    pub size: i64,
}

/// Collect every entry (files and directories) in the tree rooted at `dir_fs_id`.
///
/// Each entry carries its `fs_id`, size and mtime, which lets the backfill decide
/// "already indexed exactly this content" without a separate lookup per entry.
/// Directories are included so the index can answer a name search and the Pro
/// `obj_type` filter without walking the tree again.
///
/// The walk checks in once per level. A library large enough to be slow here
/// would otherwise spend the whole pass inside this function with no liveness at
/// all, which the watchdog cannot tell from a stalled run.
pub(crate) async fn collect_tree_entries_under(
    repos: &Repositories,
    repo_id: &str,
    dir_fs_id: &str,
    base_path: &str,
    ctx: Option<&crate::tasks::context::JobContext>,
) -> Result<Vec<TreeEntry>, AppError> {
    use base::common::S_IFDIR;

    let join = |prefix: &str, name: &str| {
        if prefix.is_empty() {
            format!("/{name}")
        } else {
            format!("{prefix}/{name}")
        }
    };

    let mut results = Vec::new();
    let mut frontier = vec![(dir_fs_id.to_string(), base_path.to_string())];
    let mut guard = crate::fs::core::traversal::TreeGuard::new();
    while !frontier.is_empty() {
        if let Some(ctx) = ctx {
            ctx.checkpoint().await.map_err(|_| {
                AppError::OperationFailed("indexing stopped at a checkpoint".into())
            })?;
        }
        guard.enter_level()?;
        guard.visit(frontier.len())?;
        let ids: Vec<String> = frontier.iter().map(|(id, _)| id.clone()).collect();
        let dir_map = crate::fs::core::read_fs_dir_data_batch(repos, repo_id, &ids).await?;

        let mut next = Vec::new();
        for (current_id, prefix) in frontier {
            let Some(dir_data) = dir_map.get(&current_id) else {
                continue; // EMPTY_SHA1 or missing directory
            };
            for entry in &dir_data.dirents {
                let path = join(&prefix, &entry.name);
                let is_dir = entry.mode & S_IFDIR != 0;
                results.push(TreeEntry {
                    path: path.clone(),
                    fs_id: entry.id.clone(),
                    size: entry.size,
                    mtime: entry.mtime,
                    is_dir,
                });
                if is_dir {
                    next.push((entry.id.clone(), path));
                }
            }
        }
        frontier = next;
    }
    Ok(results)
}

/// Collect every file in the tree rooted at `dir_fs_id`; directories are dropped.
pub(crate) async fn collect_file_entries_under(
    repos: &Repositories,
    repo_id: &str,
    dir_fs_id: &str,
    base_path: &str,
    ctx: Option<&crate::tasks::context::JobContext>,
) -> Result<Vec<FileEntry>, AppError> {
    Ok(
        collect_tree_entries_under(repos, repo_id, dir_fs_id, base_path, ctx)
            .await?
            .into_iter()
            .filter(|entry| !entry.is_dir)
            .map(|entry| FileEntry {
                path: entry.path,
                fs_id: entry.fs_id,
                size: entry.size,
            })
            .collect(),
    )
}

#[cfg(test)]
mod generation_tests {
    use super::*;

    #[test]
    fn the_same_directory_reuses_the_live_writer() {
        let dir = tempfile::tempdir().unwrap();
        let mut shared = None;
        let first = for_generation(&mut shared, true, dir.path()).expect("first writer");
        let second = for_generation(&mut shared, true, dir.path()).expect("reused writer");
        assert!(
            Arc::ptr_eq(&first.writer, &second.writer),
            "a restart with the same switch and directory must reuse the writer"
        );
    }

    #[test]
    fn switching_the_index_off_drops_the_writer() {
        let dir = tempfile::tempdir().unwrap();
        let mut shared = None;
        let first = for_generation(&mut shared, true, dir.path()).expect("first writer");
        drop(first);

        assert!(for_generation(&mut shared, false, dir.path()).is_none());
        assert!(shared.is_none(), "the shared slot must be released");
        assert!(
            for_generation(&mut shared, true, dir.path()).is_some(),
            "switching it back on opens a new writer"
        );
    }

    #[test]
    fn a_changed_directory_opens_another_writer() {
        let first_dir = tempfile::tempdir().unwrap();
        let second_dir = tempfile::tempdir().unwrap();
        let mut shared = None;
        let first = for_generation(&mut shared, true, first_dir.path()).expect("first writer");
        let second = for_generation(&mut shared, true, second_dir.path()).expect("second writer");

        assert!(!Arc::ptr_eq(&first.writer, &second.writer));
        assert_eq!(
            second.index_dir(),
            std::fs::canonicalize(second_dir.path()).unwrap()
        );
    }

    #[test]
    fn canonical_paths_are_the_same_directory() {
        let dir = tempfile::tempdir().unwrap();
        let mut shared = None;
        let first = for_generation(&mut shared, true, dir.path()).expect("first writer");
        let second = for_generation(&mut shared, true, &dir.path().join(".")).expect("reused");
        assert!(Arc::ptr_eq(&first.writer, &second.writer));
    }

    #[test]
    fn an_unusable_directory_is_reported_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-directory");
        std::fs::write(&file, b"file").unwrap();
        let mut shared = None;

        assert!(for_generation(&mut shared, true, &file).is_none());
        assert!(shared.is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One directory object: its fs id and its `(entry id, is_dir, name)` list.
    type TreeDir<'a> = (&'a str, &'a [(&'a str, bool, &'a str)]);

    /// A minimal `fs_objects` table and one directory object per entry list.
    async fn setup_tree_db(dirs: &[TreeDir<'_>]) -> Arc<crate::repository::Repositories> {
        use sea_orm::{ConnectionTrait, Database, DatabaseBackend, Statement};

        let db = Database::connect("sqlite::memory:").await.unwrap();
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "CREATE TABLE fs_objects (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                repo_id VARCHAR(36) NOT NULL,
                fs_id VARCHAR(40) NOT NULL,
                obj_type TINYINT NOT NULL,
                data TEXT NOT NULL
            );",
        ))
        .await
        .unwrap();

        for (fs_id, entries) in dirs {
            let items: Vec<String> = entries
                .iter()
                .map(|(id, is_dir, name)| {
                    let mode = if *is_dir { 0o40000 } else { 0o100644 };
                    format!(
                        r#"{{"id":"{id}","mode":{mode},"modifier":"u1","mtime":1000,"name":"{name}","size":0}}"#
                    )
                })
                .collect();
            let data = format!(
                r#"{{"dirents":[{}],"type":3,"version":1}}"#,
                items.join(",")
            );
            db.execute_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                format!(
                    "INSERT INTO fs_objects (repo_id, fs_id, obj_type, data) \
                     VALUES ('repo-1', '{fs_id}', 3, '{data}')"
                ),
            ))
            .await
            .unwrap();
        }

        Arc::new(crate::repository::Repositories::new_for_tests(Arc::new(db)))
    }

    /// The walk must produce repo-absolute paths: a subtree's files keep their
    /// parent path, not just their own name.
    #[tokio::test]
    async fn test_collect_file_paths_under_is_repo_absolute() {
        let repos = setup_tree_db(&[
            ("d1", &[("f1", false, "top.txt"), ("d2", true, "sub")]),
            ("d2", &[("f2", false, "nested.txt")]),
        ])
        .await;

        let mut paths: Vec<String> =
            collect_file_entries_under(&repos, "repo-1", "d1", "/docs", None)
                .await
                .unwrap()
                .into_iter()
                .map(|entry| entry.path)
                .collect();
        paths.sort();
        assert_eq!(paths, vec!["/docs/sub/nested.txt", "/docs/top.txt"]);
    }

    #[tokio::test]
    async fn test_collect_file_paths_under_empty_dir() {
        let repos = setup_tree_db(&[("d1", &[])]).await;
        let paths = collect_file_entries_under(&repos, "repo-1", "d1", "/empty", None)
            .await
            .unwrap();
        assert!(paths.is_empty());
    }

    #[tokio::test]
    async fn test_delete_files_batch() {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path()).unwrap();
        for name in ["/a.txt", "/b.txt", "/keep.txt"] {
            indexer
                .index_file("repo-1", name, name, "shared batchdeleteword")
                .unwrap();
        }
        indexer.commit().unwrap();

        indexer
            .delete_files("repo-1", &["/a.txt".to_string(), "/b.txt".to_string()])
            .await
            .unwrap();
        indexer.commit().unwrap();

        let results = indexer
            .search("batchdeleteword", &["repo-1".to_string()], 10, 0, false)
            .await
            .unwrap();
        let paths: Vec<&str> = results.iter().map(|h| h.fullpath.as_str()).collect();
        assert_eq!(paths, vec!["/keep.txt"], "deleted paths must be gone");
    }

    #[test]
    fn test_build_content_highlight_basic() {
        let s = build_content_highlight("Hello World", "hello");
        assert!(s.contains("<mark>Hello</mark>"), "got {s:?}");
    }

    #[test]
    fn test_build_content_highlight_escapes() {
        let s = build_content_highlight("<b>Hello</b> & world", "hello");
        assert!(s.contains("&lt;b&gt;"), "should escape tags, got {s:?}");
        assert!(s.contains("<mark>Hello</mark>"), "got {s:?}");
    }

    #[test]
    fn test_build_content_highlight_no_match() {
        assert_eq!(build_content_highlight("abc def", "zzz"), "");
    }

    #[test]
    fn test_build_content_highlight_cjk() {
        let s = build_content_highlight("这是一个测试文档的内容", "测试文档");
        assert!(s.contains("<mark>测试文档</mark>"), "got {s:?}");
    }

    #[test]
    fn test_build_content_highlight_truncates() {
        let mut content = String::from("aaa ");
        content.push_str(&"x".repeat(200));
        content.push_str(" needle ");
        content.push_str(&"y".repeat(200));
        let s = build_content_highlight(&content, "needle");
        assert!(s.starts_with('…'), "should start with ellipsis, got {s:?}");
        assert!(s.ends_with('…'), "should end with ellipsis, got {s:?}");
        assert!(s.contains("<mark>needle</mark>"), "got {s:?}");
    }

    #[test]
    fn the_first_match_is_found_without_collecting_every_occurrence() {
        let content = "xxx needle xxx needle xxx";
        let lower = content.to_lowercase();
        assert_eq!(
            find_first_match(content, &lower, &["needle".to_string()]),
            Some(4)
        );
        assert_eq!(
            find_first_match(content, &lower, &["absent".to_string()]),
            None
        );
        // The earliest of several terms wins.
        assert_eq!(
            find_first_match(content, &lower, &["absent".to_string(), "xxx".to_string()]),
            Some(0)
        );
    }

    /// The prefix fallback builds a regex over indexed (lowercased) terms; an
    /// uppercase query prefix matched nothing before the term was lowercased.
    #[tokio::test]
    async fn prefix_search_is_case_insensitive() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;
        indexer.index_file(
            "repo-1",
            "/doc.txt",
            "doc.txt",
            "repository maintenance notes",
        )?;
        indexer.commit()?;

        let results = indexer
            .search("Repo", &["repo-1".to_string()], 10, 0, false)
            .await?;
        assert_eq!(
            results.len(),
            1,
            "an uppercase prefix must match the lowercased index: {results:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_index_and_search() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;

        indexer.index_file(
            "repo-1",
            "/hello.txt",
            "hello.txt",
            "Hello World, this is a test file",
        )?;

        indexer.commit()?;

        let results = indexer
            .search("hello", &["repo-1".to_string()], 10, 0, false)
            .await?;
        assert_eq!(
            results.len(),
            1,
            "should find 'hello' in filename, got {:?}",
            results
        );
        assert_eq!(results[0].repo_id.as_str(), "repo-1");
        assert_eq!(results[0].fullpath.as_str(), "/hello.txt");

        let results = indexer
            .search("test file", &["repo-1".to_string()], 10, 0, false)
            .await?;
        assert_eq!(results.len(), 1, "should find 'test file' in content");
        assert_eq!(results[0].repo_id.as_str(), "repo-1");
        assert_eq!(results[0].fullpath.as_str(), "/hello.txt");
        assert!(
            results[0].content_highlight.contains("<mark>"),
            "content match should produce a highlighted snippet, got {:?}",
            results[0].content_highlight
        );

        Ok(())
    }

    #[tokio::test]
    async fn test_cjk_content_search_matches_an_adjacent_phrase() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;
        indexer.index_file("repo-1", "/cn.txt", "cn.txt", "这是一个测试文档的内容")?;
        indexer.commit()?;

        let results = indexer
            .search("测试文档", &["repo-1".to_string()], 10, 0, false)
            .await?;
        assert_eq!(results.len(), 1, "adjacent CJK phrase should match");
        assert!(
            results[0]
                .content_highlight
                .contains("<mark>测试文档</mark>"),
            "CJK match should be highlighted, got {:?}",
            results[0].content_highlight
        );

        Ok(())
    }

    #[tokio::test]
    async fn test_snippet_is_escaped_and_keeps_ellipsis() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;
        let mut content = "x ".repeat(200);
        content.push_str("<b>needle</b>");
        content.push_str(&" y".repeat(200));
        indexer.index_file("repo-1", "/long.txt", "long.txt", &content)?;
        indexer.commit()?;

        let results = indexer
            .search("needle", &["repo-1".to_string()], 10, 0, false)
            .await?;
        assert_eq!(results.len(), 1);
        let highlight = &results[0].content_highlight;
        assert!(
            highlight.starts_with('…') && highlight.ends_with('…'),
            "a truncated snippet keeps both ellipsis markers, got {highlight:?}"
        );
        assert!(
            highlight.contains("&lt;b&gt;") && highlight.contains("&lt;/b&gt;"),
            "document markup must be escaped, got {highlight:?}"
        );
        assert!(
            highlight.contains("<mark>needle</mark>"),
            "the matched term is wrapped in <mark>, got {highlight:?}"
        );

        Ok(())
    }

    /// A single CJK character that ends a run has no bigram starting at it.
    /// The unigram field must make it findable; the old prefix fallback could
    /// only match characters that start a bigram.
    #[tokio::test]
    async fn test_single_cjk_character_at_the_end_of_a_run_matches() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;
        indexer.index_file("repo-1", "/cn.txt", "cn.txt", "这是一个测试文档的内容")?;
        indexer.commit()?;

        let results = indexer
            .search("试", &["repo-1".to_string()], 10, 0, false)
            .await?;
        assert_eq!(
            results.len(),
            1,
            "the last character of a run must be searchable"
        );

        Ok(())
    }

    /// Japanese mixes Han and Kana inside one word; the analyzer has to keep
    /// them in one bigram run or a query that crosses the boundary fails.
    #[tokio::test]
    async fn test_japanese_mixed_script_phrase_matches() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;
        indexer.index_file("repo-1", "/ja.txt", "ja.txt", "東京都に行く")?;
        indexer.commit()?;

        let results = indexer
            .search("都に", &["repo-1".to_string()], 10, 0, false)
            .await?;
        assert_eq!(results.len(), 1, "a mixed Han/Kana phrase should match");

        Ok(())
    }

    /// Full-width input from a CJK input method normalizes to ASCII, so the
    /// indexed and queried spellings meet.
    #[tokio::test]
    async fn test_fullwidth_latin_is_searchable_as_ascii() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;
        indexer.index_file("repo-1", "/fw.txt", "fw.txt", "Ｈｅｌｌｏ 世界")?;
        indexer.commit()?;

        let results = indexer
            .search("hello", &["repo-1".to_string()], 10, 0, false)
            .await?;
        assert_eq!(results.len(), 1, "full-width Latin should fold to ASCII");

        Ok(())
    }

    /// NFC and decomposed spellings have to match: macOS filenames arrive
    /// decomposed, while the query arrives composed.
    #[tokio::test]
    async fn test_decomposed_and_composed_accents_match() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;
        indexer.index_file("repo-1", "/accent.txt", "accent.txt", "café crème")?;
        indexer.commit()?;

        let results = indexer
            .search("cafe\u{301}", &["repo-1".to_string()], 10, 0, false)
            .await?;
        assert_eq!(results.len(), 1, "NFC should make both spellings match");

        Ok(())
    }

    #[tokio::test]
    async fn test_cjk_phrase_requires_adjacent_bigrams() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;
        indexer.index_file("repo-1", "/gap.txt", "gap.txt", "北京 大学")?;
        indexer.index_file("repo-1", "/joined.txt", "joined.txt", "北京大学")?;
        indexer.commit()?;

        let results = indexer
            .search("北京大学", &["repo-1".to_string()], 10, 0, false)
            .await?;
        let paths: Vec<&str> = results.iter().map(|hit| hit.fullpath.as_str()).collect();
        assert_eq!(
            paths,
            vec!["/joined.txt"],
            "separated words are not the adjacent phrase"
        );

        Ok(())
    }

    #[tokio::test]
    async fn test_single_character_cjk_query_uses_prefix_fallback() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;
        indexer.index_file("repo-1", "/cn.txt", "cn.txt", "这是一个测试文档的内容")?;
        indexer.commit()?;

        let results = indexer
            .search("测", &["repo-1".to_string()], 10, 0, false)
            .await?;
        assert_eq!(
            results.len(),
            1,
            "a single CJK character should still find the bigram it starts"
        );

        Ok(())
    }

    #[tokio::test]
    async fn test_search_filter_by_repo() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;

        indexer.index_file("repo-1", "/a.txt", "a.txt", "alpha")?;
        indexer.index_file("repo-2", "/b.txt", "b.txt", "beta")?;

        indexer.commit()?;

        let results = indexer
            .search("alpha", &["repo-1".to_string()], 10, 0, false)
            .await?;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].repo_id.as_str(), "repo-1");

        let results = indexer
            .search("alpha", &["repo-2".to_string()], 10, 0, false)
            .await?;
        assert_eq!(results.len(), 0);

        Ok(())
    }

    #[tokio::test]
    async fn test_delete_file() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;

        indexer.index_file("repo-1", "/hello.txt", "hello.txt", "Hello World")?;
        indexer.commit()?;
        assert_eq!(
            indexer
                .search("hello", &["repo-1".to_string()], 10, 0, false)
                .await?
                .len(),
            1
        );

        indexer.delete_file("repo-1", "/hello.txt")?;
        indexer.commit()?;

        assert_eq!(
            indexer
                .search("hello", &["repo-1".to_string()], 10, 0, false)
                .await?
                .len(),
            0
        );

        Ok(())
    }

    #[tokio::test]
    async fn test_index_update_replaces() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;

        indexer.index_file("repo-1", "/file.txt", "file.txt", "old content")?;
        indexer.commit()?;

        let results = indexer
            .search("old", &["repo-1".to_string()], 10, 0, false)
            .await?;
        assert_eq!(results.len(), 1);

        indexer.index_file("repo-1", "/file.txt", "file.txt", "new content")?;
        indexer.commit()?;

        assert_eq!(
            indexer
                .search("old", &["repo-1".to_string()], 10, 0, false)
                .await?
                .len(),
            0
        );
        assert_eq!(
            indexer
                .search("new", &["repo-1".to_string()], 10, 0, false)
                .await?
                .len(),
            1
        );

        Ok(())
    }

    #[tokio::test]
    async fn test_search_pagination() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;

        for i in 0..10 {
            let name = format!("file-{}.txt", i);
            let content = format!("content number {}", i);
            indexer.index_file("repo-1", &format!("/{}", name), &name, &content)?;
        }

        indexer.commit()?;

        let results = indexer
            .search("content", &["repo-1".to_string()], 3, 0, false)
            .await?;
        assert_eq!(results.len(), 3, "first page should have 3");

        let results = indexer
            .search("content", &["repo-1".to_string()], 3, 3, false)
            .await?;
        assert_eq!(results.len(), 3, "second page should have 3");

        let results = indexer
            .search("content", &["repo-1".to_string()], 3, 9, false)
            .await?;
        assert_eq!(results.len(), 1, "last page should have 1");

        Ok(())
    }

    /// The write-side debounce must make a freshly indexed file searchable
    /// shortly after indexing, without any explicit commit or read-path commit.
    #[tokio::test]
    async fn test_debounce_commit_makes_docs_searchable() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;

        indexer
            .index_file_async("repo-1", "/hello.txt", "hello.txt", "Hello World")
            .await?;
        // No explicit commit: rely on the write-side debounce. Poll instead of sleeping
        // a fixed duration — the commit runs on a dedicated OS thread and Tantivy's first
        // commit has a cold-start cost, so a fixed sleep is flaky on slow CI runners.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let results = indexer
                .search("hello", &["repo-1".to_string()], 10, 0, false)
                .await?;
            if results.len() == 1 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "debounce must commit before search (timed out after 15s)"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        Ok(())
    }

    /// Regression: an empty repo allow-list must mean "no results", not "no filter",
    /// which leaked every repo's filenames and content snippets.
    #[tokio::test]
    async fn test_empty_repo_allow_list_returns_nothing() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;

        indexer.index_file("repo-1", "/secret.txt", "secret.txt", "top secret content")?;
        indexer.commit()?;

        assert_eq!(
            indexer
                .search("secret", &["repo-1".to_string()], 10, 0, false)
                .await?
                .len(),
            1
        );

        // An empty allow-list must not fall back to an unscoped query.
        for keyword in ["secret", "secret.txt", "content"] {
            let results = indexer.search(keyword, &[], 10, 0, false).await?;
            assert!(
                results.is_empty(),
                "empty allow-list must return nothing for {keyword:?}, got {results:?}"
            );
        }

        Ok(())
    }
}

#[cfg(test)]
mod highlight_regression_tests {
    use super::build_content_highlight;

    /// Characters whose lowercase form has a different byte length shift the match
    /// offsets, so slicing the un-lowercased window panics (HTTP 500 on any search
    /// hitting one).
    #[test]
    fn length_changing_lowercase_does_not_panic() {
        for content in [
            "İ abc",       // U+0130 lowercases to 3 bytes from 2
            "ẞ abc",       // U+1E9E lowercases to 2 bytes from 3
            "ﬃ abc",       // U+FB03 lowercases to "ffi"
            "İİİ aaa bbb", // several, before the match
            "abc İ",       // after the match
        ] {
            let out = build_content_highlight(content, "abc");
            // Must not panic; a hit may or may not be marked.
            let _ = out;
        }
    }

    /// `İ` grows by one byte under lowercasing while `ẞ` shrinks by one, so the
    /// total byte length can stay equal even though the offsets no longer line up.
    /// The fast path must notice the invalid boundary and fall back instead of
    /// slicing a character in half.
    #[test]
    fn compensating_length_changes_do_not_panic() {
        for content in ["İẞ i", "İẞ x i", "İẞabc", "aİẞ i"] {
            let out = build_content_highlight(content, "i");
            // Must not panic. The ASCII 'i' may be marked; the important part is
            // that no slice lands inside a multi-byte character.
            let _ = out;
        }
    }

    #[test]
    fn ascii_matching_still_marks() {
        let out = build_content_highlight("Hello World", "hello");
        assert!(out.contains("<mark>Hello</mark>"), "got {out:?}");
    }
}

#[cfg(test)]
mod document_state_tests {
    use super::*;

    #[test]
    fn name_highlight_wraps_matches_and_escapes_the_rest() {
        let highlighted = super::build_name_highlight("Report<Final>.txt", "report");
        assert_eq!(
            highlighted, "<mark>Report</mark>&lt;Final&gt;.txt",
            "only the match is wrapped; the rest is escaped"
        );
        assert_eq!(
            super::build_name_highlight("项目计划.docx", "计划"),
            "项目<mark>计划</mark>.docx"
        );
        assert_eq!(super::build_name_highlight("README.md", "missing"), "");
    }

    #[tokio::test]
    async fn ocr_confusion_variants_find_a_corrected_phrase() -> Result<(), AppError> {
        let (_dir, indexer) = temp_index();
        indexer.index_file("repo-1", "/future.txt", "future.txt", "未来的计划已经完成")?;
        indexer.commit()?;

        let repos = vec!["repo-1".to_string()];
        let filters = QueryFilters::default();
        // Long query: 未 -> 末 (a common OCR confusion).
        let hits = indexer
            .search_ocr_variants("末来的计划", &repos, 10, false, &filters)
            .await?;
        assert_eq!(hits.len(), 1, "the corrected phrase should match");
        assert_eq!(hits[0].fullpath, "/future.txt");

        // Short query: no bigram fallback can help, the confusion table can.
        let hits = indexer
            .search_ocr_variants("己经", &repos, 10, false, &filters)
            .await?;
        assert_eq!(hits.len(), 1, "a two-character confusion should match");
        Ok(())
    }

    #[tokio::test]
    async fn approximate_cjk_search_tolerates_one_wrong_character() -> Result<(), AppError> {
        let (_dir, indexer) = temp_index();
        indexer.index_file("repo-1", "/ml.txt", "ml.txt", "机器学习的应用")?;
        indexer.index_file("repo-1", "/other.txt", "other.txt", "今天天气很好")?;
        indexer.commit()?;

        let repos = vec!["repo-1".to_string()];
        let filters = QueryFilters::default();
        let hits = indexer
            .search_approximate("机械学习", &repos, 10, false, &filters)
            .await?;
        assert_eq!(hits.len(), 1, "one wrong character must still match");
        assert_eq!(hits[0].fullpath, "/ml.txt");
        assert!(hits[0].approximate);

        let hits = indexer
            .search_approximate("经济形势", &repos, 10, false, &filters)
            .await?;
        assert!(hits.is_empty(), "unrelated bigrams must not match");

        // The page still gets a fragment: surviving bigrams are highlighted even
        // though the exact phrase did not match.
        let highlights = indexer
            .content_highlights("机械学习", &[("repo-1".to_string(), "/ml.txt".to_string())])
            .await?;
        assert!(
            highlights[0].contains("<mark>学习</mark>"),
            "approximate highlight was {:?}",
            highlights[0]
        );
        Ok(())
    }

    #[tokio::test]
    async fn fuzzy_search_tolerates_typos_in_multiple_words() -> Result<(), AppError> {
        let (_dir, indexer) = temp_index();
        indexer.index_file(
            "repo-1",
            "/guide.txt",
            "guide.txt",
            "installation guide for the server",
        )?;
        indexer.commit()?;

        let repos = vec!["repo-1".to_string()];
        let hits = indexer
            .search_fuzzy("instalation guilde", &repos, 10, false)
            .await?;
        assert_eq!(hits.len(), 1, "each word may carry its own typo");
        assert_eq!(hits[0].fullpath, "/guide.txt");
        Ok(())
    }

    #[tokio::test]
    async fn fuzzy_search_tolerates_one_typo() -> Result<(), AppError> {
        let (_dir, indexer) = temp_index();
        indexer.index_file(
            "repo-1",
            "/guide.txt",
            "guide.txt",
            "installation instructions",
        )?;
        indexer.commit()?;

        let repos = vec!["repo-1".to_string()];
        let hits = indexer
            .search_fuzzy("instalation", &repos, 10, false)
            .await?;
        assert_eq!(hits.len(), 1, "one missing letter must still match");
        assert_eq!(hits[0].fullpath, "/guide.txt");
        assert!(
            indexer
                .search_fuzzy("完全不同的词", &repos, 10, false)
                .await?
                .is_empty(),
            "the fallback only handles single ASCII words"
        );
        Ok(())
    }

    #[tokio::test]
    async fn query_filters_restrict_candidates() -> Result<(), AppError> {
        let (_dir, indexer) = temp_index();
        indexer.index_file_with_meta(
            "repo-1",
            "/docs/a.txt",
            "a.txt",
            "needle alpha",
            &DocMeta::indexed("f1").with_file_meta(100, 10),
        )?;
        indexer.index_file_with_meta(
            "repo-1",
            "/docs/b.pdf",
            "b.pdf",
            "needle beta",
            &DocMeta::indexed("f2").with_file_meta(200, 20),
        )?;
        indexer.index_directory("repo-1", "/docs", "docs", "d1", 150)?;
        indexer.commit()?;

        let repos = vec!["repo-1".to_string()];
        let search = |filters: QueryFilters| {
            let indexer = indexer.clone();
            let repos = repos.clone();
            async move {
                indexer
                    .search_candidates_with_filters("needle", &repos, 10, 0, false, &filters)
                    .await
            }
        };

        let pdf = QueryFilters {
            suffixes: Some(vec!["pdf".to_string()]),
            ..Default::default()
        };
        let (hits, _) = search(pdf).await?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].fullpath, "/docs/b.pdf");

        let large = QueryFilters {
            size_from: Some(20),
            ..Default::default()
        };
        let (hits, _) = search(large).await?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].fullpath, "/docs/b.pdf");

        let recent = QueryFilters {
            time_from: Some(150),
            time_to: Some(250),
            ..Default::default()
        };
        let (hits, _) = search(recent).await?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].fullpath, "/docs/b.pdf");

        let none = QueryFilters {
            obj_type: Some(FilterObjType::Dir),
            ..Default::default()
        };
        let (hits, _) = search(none).await?;
        assert!(
            hits.is_empty(),
            "a content keyword cannot match a directory"
        );

        // A directory is found by name, then restricted by `obj_type` and path.
        let (hits, _) = indexer
            .search_candidates_with_filters(
                "docs",
                &["repo-1".to_string()],
                10,
                0,
                true,
                &QueryFilters {
                    obj_type: Some(FilterObjType::Dir),
                    path_prefix: Some("/docs".to_string()),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].fullpath, "/docs");
        Ok(())
    }

    #[tokio::test]
    async fn directories_and_pending_documents_are_state_entries() -> Result<(), AppError> {
        let (_dir, indexer) = temp_index();
        indexer.index_directory("repo-1", "/pics", "pics", "dir-fsid", 1_700_000_000)?;
        indexer
            .mark_pending_async("repo-1", "/new.txt", "new.txt", "pending-fsid")
            .await?;
        indexer.commit()?;

        let states =
            indexer.doc_states("repo-1", &["/pics".to_string(), "/new.txt".to_string()])?;
        assert!(states["/pics"].is_dir);
        assert_eq!(states["/pics"].status, DocStatus::Dir);
        assert_eq!(states["/pics"].mtime, 1_700_000_000);
        assert_eq!(states["/new.txt"].status, DocStatus::Pending);
        assert!(
            !states["/new.txt"].is_current("pending-fsid", 0),
            "a pending document is not finished work"
        );

        let mut paths = indexer.list_reconcilable_paths("repo-1")?;
        paths.sort();
        assert_eq!(paths, vec!["/new.txt".to_string(), "/pics".to_string()]);

        indexer
            .move_paths("repo-1", &[("/pics".to_string(), "/photos".to_string())])
            .await?;
        indexer.commit()?;
        let states = indexer.doc_states("repo-1", &["/pics".to_string(), "/photos".to_string()])?;
        assert!(
            !states.contains_key("/pics"),
            "the old directory path is gone"
        );
        assert!(states["/photos"].is_dir, "the document moved with the path");

        indexer.delete_file("repo-1", "/photos")?;
        indexer.commit()?;
        assert!(
            indexer
                .doc_states("repo-1", &["/photos".to_string()])?
                .is_empty(),
            "deleting a directory removes its document"
        );
        Ok(())
    }

    fn temp_index() -> (tempfile::TempDir, TextIndexer) {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path()).unwrap();
        (dir, indexer)
    }

    /// OCR records `NoText` for an image it examined and found nothing in. It is
    /// current at this extractor version (so every pass does not re-read it) and
    /// is not a search hit.
    #[tokio::test]
    async fn a_no_text_document_is_current_but_not_searchable() {
        let (_dir, indexer) = temp_index();
        indexer
            .mark_file(
                "repo-1",
                "/scan.png",
                "scan.png",
                &DocMeta::no_text("fsid-1"),
            )
            .unwrap();
        indexer.commit().unwrap();

        let states = indexer
            .doc_states("repo-1", &["/scan.png".to_string()])
            .unwrap();
        let state = states.get("/scan.png").expect("state recorded");
        assert_eq!(state.status, DocStatus::NoText);
        assert!(state.is_current("fsid-1", 0));
        assert!(!state.is_current("fsid-2", 0));

        let hits = indexer
            .search("anything", &["repo-1".to_string()], 10, 0, false)
            .await
            .unwrap();
        assert!(hits.is_empty(), "a no-text document is not a hit: {hits:?}");
    }

    /// A file the pipeline chose not to index still leaves a document, so the
    /// backfill can tell "examined and unsupported" from "never seen".
    #[tokio::test]
    async fn a_skipped_document_records_state_but_is_not_searchable() {
        let (_dir, indexer) = temp_index();
        indexer
            .mark_file("repo-1", "/pic.png", "pic.png", &DocMeta::skipped("fsid-1"))
            .unwrap();
        indexer.commit().unwrap();

        let states = indexer
            .doc_states("repo-1", &["/pic.png".to_string()])
            .unwrap();
        let state = states.get("/pic.png").expect("state recorded");
        assert_eq!(state.fs_id, "fsid-1");
        assert_eq!(state.status, DocStatus::Skipped);
        assert_eq!(state.extractor_version, extract::EXTRACTOR_VERSION);
        assert!(state.is_current("fsid-1", 0), "same content is done");
        assert!(!state.is_current("fsid-2", 0), "changed content is not");

        // A state-only document has no text, so it cannot match through the
        // content fields — but its filename is still searchable, exactly like the
        // tree walk used to expose binary files by name.
        let hits = indexer
            .search("anything", &["repo-1".to_string()], 10, 0, false)
            .await
            .unwrap();
        assert!(
            hits.is_empty(),
            "a skipped document has no content: {hits:?}"
        );
        let hits = indexer
            .search("pic", &["repo-1".to_string()], 10, 0, false)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "the filename is still searchable");
        assert_eq!(hits[0].fullpath, "/pic.png");
        assert!(
            hits[0].content_highlight.is_empty(),
            "a skipped document has no content snippet"
        );
    }

    /// The extractor version is what makes the backfill re-read a file the pipeline
    /// had already examined: a document written by an *earlier* version is stale
    /// whatever status it recorded.
    #[tokio::test]
    async fn a_document_from_an_older_extractor_is_stale() {
        let (_dir, indexer) = temp_index();
        let previous = DocMeta {
            fs_id: "fsid-1".to_string(),
            extractor_version: extract::EXTRACTOR_VERSION - 1,
            status: DocStatus::Skipped,
            attempted_at: 0,
            is_dir: false,
            mtime: 0,
            size: 0,
        };
        indexer
            .mark_file("repo-1", "/old.pdf", "old.pdf", &previous)
            .unwrap();
        indexer.commit().unwrap();

        let states = indexer
            .doc_states("repo-1", &["/old.pdf".to_string()])
            .unwrap();
        let state = states.get("/old.pdf").expect("state recorded");
        assert_eq!(state.extractor_version, extract::EXTRACTOR_VERSION - 1);
        assert!(
            !state.is_current("fsid-1", 0),
            "the same content at an older extractor version needs re-reading"
        );

        // Text a client pinned by hand is exempt: an automatic pass must not
        // overwrite what somebody supplied deliberately.
        let pinned = DocMeta {
            fs_id: "fsid-1".to_string(),
            extractor_version: DocMeta::MANUAL_VERSION,
            status: DocStatus::Indexed,
            attempted_at: 0,
            is_dir: false,
            mtime: 0,
            size: 0,
        };
        indexer
            .mark_file("repo-1", "/manual.txt", "manual.txt", &pinned)
            .unwrap();
        indexer.commit().unwrap();

        let states = indexer
            .doc_states("repo-1", &["/manual.txt".to_string()])
            .unwrap();
        assert!(
            states.get("/manual.txt").unwrap().is_current("fsid-1", 0),
            "a pinned document is never stale"
        );
    }

    /// Text a client supplied by hand is pinned: no automatic pass may replace
    /// it, whatever content the file has.
    #[tokio::test]
    async fn a_manual_document_is_never_stale() {
        let (_dir, indexer) = temp_index();
        let meta = DocMeta {
            fs_id: "manual".to_string(),
            extractor_version: DocMeta::MANUAL_VERSION,
            status: DocStatus::Indexed,
            attempted_at: 0,
            is_dir: false,
            mtime: 0,
            size: 0,
        };
        indexer
            .index_file_with_meta("repo-1", "/scan.pdf", "scan.pdf", "ocr text", &meta)
            .unwrap();
        indexer.commit().unwrap();

        let states = indexer
            .doc_states("repo-1", &["/scan.pdf".to_string()])
            .unwrap();
        let state = states.get("/scan.pdf").unwrap();
        assert!(state.is_manual());
        assert!(
            state.is_current("anything", 0),
            "a pinned document is current for whatever content is there"
        );
        assert_eq!(
            indexer
                .get_indexed_content("repo-1", "/scan.pdf")
                .await
                .unwrap()
                .as_deref(),
            Some("ocr text")
        );
    }

    /// A failed attempt is retried, but only after the cooldown, so a corrupt
    /// file does not become the whole backfill.
    #[tokio::test]
    async fn a_failed_document_waits_for_its_cooldown() {
        let (_dir, indexer) = temp_index();
        indexer
            .mark_file(
                "repo-1",
                "/broken.txt",
                "broken.txt",
                &DocMeta::failed("fsid-9"),
            )
            .unwrap();
        indexer.commit().unwrap();

        let states = indexer
            .doc_states("repo-1", &["/broken.txt".to_string()])
            .unwrap();
        let state = states.get("/broken.txt").unwrap();
        assert_eq!(state.status, DocStatus::Failed);
        assert!(
            !state.is_current("fsid-9", state.attempted_at + FAILED_RETRY_AFTER_SECS - 1),
            "still inside the cooldown"
        );
        assert!(
            state.is_current("fsid-9", state.attempted_at + FAILED_RETRY_AFTER_SECS),
            "due again once the cooldown has passed"
        );
        // A different content bypasses the cooldown: the file really changed.
        assert!(!state.is_current("fsid-10", state.attempted_at));
    }

    /// The on-disk marker is what turns a schema change into a rebuild instead
    /// of a panic on a field the old documents do not have.
    #[tokio::test]
    async fn a_stale_schema_version_rebuilds_the_index() {
        let dir = tempfile::tempdir().unwrap();
        {
            let indexer = TextIndexer::new(dir.path()).unwrap();
            indexer
                .index_file("repo-1", "/a.txt", "a.txt", "hello")
                .unwrap();
            indexer.commit().unwrap();
        }
        assert!(
            dir.path().join(SCHEMA_VERSION_FILE).exists(),
            "the marker is written"
        );

        std::fs::write(dir.path().join(SCHEMA_VERSION_FILE), "0").unwrap();
        let indexer = TextIndexer::new(dir.path()).unwrap();
        let states = indexer
            .doc_states("repo-1", &["/a.txt".to_string()])
            .unwrap();
        assert!(states.is_empty(), "the stale index was rebuilt empty");
    }

    /// Regression: an index stamped with the current marker version but missing a
    /// required field on disk — the poison the marker-only guard produced — must be
    /// rebuilt, not served: serving it panicked on the read path.
    #[tokio::test]
    async fn an_incompatible_schema_with_current_marker_rebuilds() {
        // Build the schema an older release wrote: every current field except `status`,
        // then stamp the CURRENT marker over it — the old guard never validated it.
        let mut builder = Schema::builder();
        builder.add_text_field(FIELD_REPO_ID, STRING | STORED);
        builder.add_text_field(FIELD_FULLPATH, STRING | STORED);
        builder.add_text_field(FIELD_FILENAME, STRING | STORED);
        builder.add_text_field(FIELD_CONTENT, STRING | STORED);
        builder.add_text_field(FIELD_FS_ID, STRING | STORED);
        builder.add_text_field(FIELD_EXTRACTOR_VERSION, STRING | STORED);
        builder.add_text_field(FIELD_ATTEMPTED_AT, STRING | STORED);
        let old_schema = builder.build();

        let dir = tempfile::tempdir().unwrap();
        Index::create_in_dir(dir.path(), old_schema)
            .unwrap()
            .writer::<TantivyDocument>(50_000_000)
            .unwrap()
            .commit()
            .unwrap();
        std::fs::write(
            dir.path().join(SCHEMA_VERSION_FILE),
            SCHEMA_VERSION.to_string(),
        )
        .unwrap();

        let indexer = TextIndexer::new(dir.path()).unwrap();
        let content = indexer
            .get_indexed_content("repo-1", "/a.txt")
            .await
            .unwrap();
        assert!(content.is_none(), "the poisoned index was rebuilt empty");
    }

    /// A path change moves the document instead of dropping it and re-reading the
    /// file: the stored content and state ride along, the old path stops
    /// resolving, and only paths without a document are reported back.
    #[tokio::test]
    async fn move_paths_carries_the_document_to_the_new_path() {
        let (_dir, indexer) = temp_index();
        indexer
            .index_file_with_meta(
                "repo-1",
                "/docs/note.txt",
                "note.txt",
                "dirrenameword",
                &DocMeta::indexed("fsid-1"),
            )
            .unwrap();
        indexer.commit().unwrap();

        let missing = indexer
            .move_paths(
                "repo-1",
                &[(
                    "/docs/note.txt".to_string(),
                    "/manuals/note.txt".to_string(),
                )],
            )
            .await
            .unwrap();
        assert!(missing.is_empty(), "the document exists: {missing:?}");
        indexer.commit().unwrap();

        assert!(
            indexer
                .get_indexed_content("repo-1", "/docs/note.txt")
                .await
                .unwrap()
                .is_none(),
            "the old path must stop resolving"
        );
        assert_eq!(
            indexer
                .get_indexed_content("repo-1", "/manuals/note.txt")
                .await
                .unwrap()
                .as_deref(),
            Some("dirrenameword"),
            "the content moves with the document"
        );

        // The state moves too, so a later explicit pass sees it as current and
        // skips the extraction instead of re-reading the file.
        let states = indexer
            .doc_states("repo-1", &["/manuals/note.txt".to_string()])
            .unwrap();
        let state = states.get("/manuals/note.txt").expect("state recorded");
        assert_eq!(state.fs_id, "fsid-1");
        assert_eq!(state.status, DocStatus::Indexed);
        assert!(state.is_current("fsid-1", 0));

        // A path the index never saw cannot be moved; the caller schedules it.
        let missing = indexer
            .move_paths(
                "repo-1",
                &[("/absent.txt".to_string(), "/moved.txt".to_string())],
            )
            .await
            .unwrap();
        assert_eq!(missing, vec!["/absent.txt".to_string()]);
    }

    /// The backfill's reverse reconciliation lists the derived documents of one
    /// repository, so it can drop what the HEAD tree no longer holds; manually
    /// injected text is deliberately not listed.
    #[tokio::test]
    async fn list_reconcilable_paths_lists_derived_documents_only() -> Result<(), AppError> {
        let dir = tempfile::tempdir().unwrap();
        let indexer = TextIndexer::new(dir.path())?;
        indexer.index_file("repo-1", "/a.txt", "a.txt", "alpha")?;
        indexer.index_file("repo-1", "/b.txt", "b.txt", "beta")?;
        indexer.index_file("repo-2", "/other.txt", "other.txt", "other")?;
        let manual = DocMeta {
            fs_id: "manual".to_string(),
            extractor_version: DocMeta::MANUAL_VERSION,
            status: DocStatus::Indexed,
            attempted_at: 0,
            is_dir: false,
            mtime: 0,
            size: 0,
        };
        indexer.mark_file("repo-1", "/manual.txt", "manual.txt", &manual)?;
        indexer.commit()?;

        let mut paths = indexer.list_reconcilable_paths("repo-1")?;
        paths.sort();
        assert_eq!(paths, vec!["/a.txt".to_string(), "/b.txt".to_string()]);

        let mut other = indexer.list_reconcilable_paths("repo-2")?;
        other.sort();
        assert_eq!(other, vec!["/other.txt".to_string()]);
        Ok(())
    }
}
