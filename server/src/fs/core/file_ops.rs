use crate::domain;
use crate::fs::core::upload_activity;
use crate::repository::Repositories;
use base::common::{DirEntryData, EMPTY_SHA1, FsDirData, FsFileData, SEAF_METADATA_TYPE_DIR};
use base::error::AppError;
use futures::StreamExt;
use infra::crypto::fs_id::sha1_hex;
use infra::crypto::random_key::encrypt_block;
use infra::entity::commit;
use infra::events;
use infra::quota_cache::QuotaScope;
use infra::storage::DynBlockStorage;
use sea_orm::DatabaseConnection;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::LazyLock;
use tokio::sync::Mutex;

/// Per-repo mutexes serializing FS tree read-modify-write. Without them two
/// concurrent requests on one directory can lose entries before a commit lands.
static REPO_WRITE_LOCKS: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Acquire the per-repo write lock, blocking until no other FS tree mutation is
/// in progress for that repo.
pub(crate) async fn acquire_repo_lock(repo_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
    // Only the map lookup/insert runs under the global lock. The wait for the
    // per-repo lock must happen *after* it is released: a writer queued on one
    // contended repository would otherwise hold the map lock while it waits, and
    // every other repository's writes would stall behind the holder's whole
    // tree-update + commit.
    let lock = {
        let mut map = REPO_WRITE_LOCKS.lock().await;
        map.entry(repo_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }; // global map lock released here, before the per-repo wait
    lock.lock_owned().await
}

/// Sentinel for "no pre-computed ancestor chain": `walk_up_ancestors` then
/// resolves each ancestor level on demand.
pub(crate) const EMPTY_ANCESTOR_CHAIN: &[(String, String)] = &[];

pub struct FileOps;

impl FileOps {
    /// Stream bytes through the CDC chunker, write each block to the
    /// content-addressed store, and return `(block_ids, total_size)`.
    ///
    /// `new_block_ids` receives every block this call **newly wrote** (deduped
    /// blocks are excluded) as soon as its write completes, including when the
    /// call fails. That is what lets an upload handler delete the blocks of a
    /// request that died before validation or commit: the error return alone
    /// cannot carry them, and leaving them to the garbage collector would let a
    /// caller with no quota charge hold disk for the pending-block TTL.
    ///
    /// `enc_key` encrypts each block with a deterministic IV (matching
    /// `create_file`), yielding `block_id == sha1(encrypted_block)` so Seafile
    /// sync clients can re-derive the ids for encrypted repos. `producer` feeds
    /// `(idx, chunk)` pairs to a bounded concurrent writer; two blocks in flight
    /// plus a two-slot channel keep the per-upload buffer near three blocks
    /// (roughly 24–30 MiB at Seafile's 8–10 MiB block sizes) instead of growing
    /// with the number of concurrent uploads.
    pub(crate) async fn stream_blocks_pipelined<F, Fut>(
        store: &DynBlockStorage,
        repo_id: &str,
        enc_key: Option<(&[u8], &[u8])>,
        new_block_ids: &mut Vec<String>,
        producer: F,
    ) -> Result<(Vec<String>, i64), AppError>
    where
        F: FnOnce(tokio::sync::mpsc::Sender<(usize, Vec<u8>)>) -> Fut,
        Fut: futures::Future<Output = Result<i64, AppError>>,
    {
        // Two writes in flight: enough to overlap a block's fsync with the next
        // decrypt/hash, without holding four 8–10 MiB blocks per upload.
        const CONCURRENCY: usize = 2;

        let store = store.clone();
        let repo_id = repo_id.to_string();
        let enc_key_owned: Option<(Vec<u8>, Vec<u8>)> =
            enc_key.map(|(key, iv)| (key.to_vec(), iv.to_vec()));

        // One queued block per writer slot; `buffered` already keeps two payloads
        // alive, so a wider channel only adds memory without buying throughput.
        let (tx, rx) = tokio::sync::mpsc::channel::<(usize, Vec<u8>)>(CONCURRENCY);

        let writer = tokio::spawn(async move {
            futures::stream::unfold(rx, |mut rx| async move {
                rx.recv().await.map(|item| (item, rx))
            })
            .map(|(idx, blk)| {
                let store = store.clone();
                let repo_id = repo_id.clone();
                let enc_key = enc_key_owned.clone();
                async move {
                    let (block_id, was_new) = match &enc_key {
                        Some((key, iv)) => {
                            // AES-CBC is CPU-bound: keep it off the async worker.
                            let key = key.clone();
                            let iv = iv.clone();
                            let blk = blk.clone();
                            let encrypted =
                                tokio::task::spawn_blocking(move || encrypt_block(&blk, &key, &iv))
                                    .await
                                    .map_err(|e| AppError::internal(e.to_string()))?;
                            let id = sha1_hex(&encrypted);
                            store
                                .write_block_with_id_tracked(&repo_id, &id, &encrypted)
                                .await?
                        }
                        None => {
                            let id = sha1_hex(&blk);
                            store
                                .write_block_with_id_tracked(&repo_id, &id, &blk)
                                .await?
                        }
                    };
                    Ok((idx, block_id, was_new))
                }
            })
            .buffered(CONCURRENCY)
            .collect::<Vec<_>>()
            .await
        });

        let producer_result = producer(tx).await;

        let results: Vec<Result<(usize, String, bool), AppError>> = writer
            .await
            .map_err(|e| AppError::Internal(format!("block writer join failed: {e}")))?;

        let mut block_ids = Vec::with_capacity(results.len());
        let mut newly_written = Vec::with_capacity(results.len());
        let mut writer_error: Option<AppError> = None;
        for r in results {
            let (idx, block_id, was_new) = match r {
                Ok(v) => v,
                Err(e) => {
                    // A later block failed to write; the blocks that did land are
                    // still reported to the caller below so it can remove them.
                    if writer_error.is_none() {
                        writer_error = Some(e);
                    }
                    continue;
                }
            };
            if writer_error.is_some() {
                continue;
            }
            debug_assert_eq!(idx, block_ids.len(), "buffered preserves input order");
            if was_new {
                newly_written.push(block_id.clone());
            }
            block_ids.push(block_id);
        }

        // Hand the caller every block this call created, even when it is about to
        // return an error. This is the request-scoped cleanup list.
        new_block_ids.extend(newly_written);

        if let Some(error) = writer_error {
            return Err(error);
        }
        let total_size = producer_result?;
        Ok((block_ids, total_size))
    }

    pub async fn write_stream_blocks<S>(
        store: &DynBlockStorage,
        repo_id: &str,
        file_size: usize,
        stream: S,
        enc_key: Option<(&[u8], &[u8])>,
        new_block_ids: &mut Vec<String>,
    ) -> Result<(Vec<String>, i64), AppError>
    where
        S: futures::Stream<Item = std::io::Result<bytes::Bytes>> + Unpin,
    {
        Self::feed_cdc(store, repo_id, file_size, enc_key, new_block_ids, stream).await
    }

    /// CDC a byte stream whose errors are already [`AppError`]s (multipart fields,
    /// staged files): the same chunk-feed loop as [`Self::write_stream_blocks`],
    /// with seafile's fixed block sizes.
    pub async fn ingest_chunk_stream<S>(
        store: &DynBlockStorage,
        repo_id: &str,
        stream: S,
        enc_key: Option<(&[u8], &[u8])>,
        new_block_ids: &mut Vec<String>,
    ) -> Result<(Vec<String>, i64), AppError>
    where
        S: futures::Stream<Item = Result<bytes::Bytes, AppError>> + Unpin,
    {
        Self::feed_cdc(store, repo_id, 0, enc_key, new_block_ids, stream).await
    }

    /// Feed `stream` through the CDC chunker into the block writer pipeline.
    ///
    /// `Chunker::new` ignores its `file_size` argument (the boundary scan only
    /// needs the rolling window), so the callers' `file_size`/0 split is
    /// behaviourally identical; the parameter is kept for API symmetry.
    async fn feed_cdc<S, E>(
        store: &DynBlockStorage,
        repo_id: &str,
        chunker_size: usize,
        enc_key: Option<(&[u8], &[u8])>,
        new_block_ids: &mut Vec<String>,
        stream: S,
    ) -> Result<(Vec<String>, i64), AppError>
    where
        S: futures::Stream<Item = Result<bytes::Bytes, E>> + Unpin,
        E: Into<AppError>,
    {
        let mut stream = stream;
        Self::stream_blocks_pipelined(
            store,
            repo_id,
            enc_key,
            new_block_ids,
            move |tx| async move {
                let mut chunker = infra::storage::cdc::Chunker::new(chunker_size);
                let mut total_size: i64 = 0;
                let mut idx = 0usize;
                while let Some(chunk) = stream.next().await {
                    let chunk: bytes::Bytes = chunk.map_err(Into::into)?;
                    for blk in chunker.feed(chunk.as_ref()) {
                        total_size += blk.len() as i64;
                        tx.send((idx, blk))
                            .await
                            .map_err(|_| AppError::Internal("block writer stopped".into()))?;
                        idx += 1;
                    }
                }
                let tail = chunker.finish();
                if !tail.is_empty() {
                    total_size += tail.len() as i64;
                    tx.send((idx, tail))
                        .await
                        .map_err(|_| AppError::Internal("block writer stopped".into()))?;
                }
                Ok(total_size)
            },
        )
        .await
    }

    /// Commit a file whose blocks are already in the block store: create the
    /// fs_object, then read-modify-write the FS tree and the commit. The
    /// streaming uploader writes blocks straight from the wire and never holds
    /// the whole file in memory.
    ///
    /// Returns `(file_id, effective_name, existed)`. `existed` says whether the
    /// requested name was already in the directory when the repo lock was taken,
    /// so a caller can log the operation as a create or an edit without racing a
    /// concurrent request.
    pub async fn create_file_from_blocks(
        db: &DatabaseConnection,
        repos: &Repositories,
        repo_id: &str,
        parent_path: &str,
        name: &str,
        block_ids: Vec<String>,
        total_size: i64,
        modifier: &str,
        replace: bool,
        quota: &QuotaScope,
        default_quota: u64,
        mtime: Option<i64>,
    ) -> Result<(String, String, bool), AppError> {
        upload_activity::touch(repo_id);
        let now = mtime.unwrap_or_else(|| chrono::Utc::now().timestamp());

        let file_fs_data = FsFileData {
            block_ids,
            size: total_size,
            obj_type: 1,
            version: 1,
        };
        // Compute the content id without writing the row yet: a quota refusal must
        // not leave an orphan fs_object that references the blocks and defeats the
        // block cleanup (`references_block` sees every fs_object, not just HEAD).
        let file_fs_id = domain::fs::compute_file(&file_fs_data)
            .map(|(id, _)| id)
            .unwrap_or_else(|| EMPTY_SHA1.to_string());

        // Serialize the FS tree mutation (read-modify-write + commit).
        let _lock = acquire_repo_lock(repo_id).await;

        // Capture the head this tree is built from. The commit helper re-checks it
        // and applies the size delta in the same statement, so a concurrent delta-0
        // rename cannot make the delta describe a different parent.
        let repo_model = repos.repo.find_by_id(repo_id).await?;
        let head_commit_id = repo_model.as_ref().and_then(|r| r.head_commit_id.clone());
        let base_root_id = match head_commit_id.as_deref() {
            Some(head_id) => {
                repos
                    .commit
                    .find_by_repo_and_commit_id(repo_id, head_id)
                    .await?
                    .ok_or_else(|| AppError::NotFound("head commit not found".into()))?
                    .root_id
            }
            None => EMPTY_SHA1.to_string(),
        };

        // Resolve the parent, pre-computing the ancestor chain to avoid O(d²) re-resolution.
        let (parent_fs_id, ancestor_chain) = if parent_path == "/" {
            if head_commit_id.is_some() {
                (base_root_id.clone(), Vec::new())
            } else {
                let empty_dir = FsDirData {
                    dirents: vec![],
                    obj_type: SEAF_METADATA_TYPE_DIR,
                    version: 1,
                };
                (
                    crate::fs::core::store_fs_dir_object(db, repo_id, &empty_dir).await?,
                    Vec::new(),
                )
            }
        } else {
            Self::resolve_fs_id_chain(repos, repo_id, parent_path).await?
        };

        let parent_data = Self::read_dir_fs_object(repos, repo_id, &parent_fs_id).await?;

        let mut dirents = parent_data.dirents;

        // Whether the target name already exists is resolved here, under the repo
        // lock, and returned to the caller: a caller's pre-check can race with the
        // streamed upload, and the activity type must describe what the commit
        // actually did rather than what the request expected.
        let existed = dirents.iter().any(|d| d.name == name);

        // `replace` means "replace the file at this path", never "delete the
        // directory at this path": a replace must never drop a subtree without a
        // trash record.
        if replace
            && dirents
                .iter()
                .find(|d| d.name == name)
                .is_some_and(|d| d.mode & infra::serialization::S_IFDIR != 0)
        {
            return Err(AppError::Conflict(format!(
                "cannot replace directory {name:?} with a file"
            )));
        }

        // An identical replace (same fs_id and size) leaves the old entry
        // untouched, so the directory hash — and thus the commit id — is
        // unchanged and no spurious commit appears when the re-upload lands in a
        // different second.
        let mut identical_replace = false;
        let mut old_size: i64 = 0;
        if replace {
            identical_replace = dirents
                .iter()
                .any(|d| d.name == name && d.id == file_fs_id && d.size == total_size);
            if !identical_replace {
                // Replacing a directory frees its whole subtree, not the dirent's
                // (always zero) size; the delta has to subtract those bytes.
                if let Some(existing) = dirents.iter().find(|d| d.name == name) {
                    old_size = if existing.mode & infra::serialization::S_IFDIR != 0 {
                        crate::fs::core::compute_tree_size(repos, repo_id, &existing.id).await?
                    } else {
                        existing.size
                    };
                }
                dirents.retain(|d| d.name != name);
            }
        }
        let size_delta = if identical_replace {
            0
        } else {
            total_size - old_size
        };

        if size_delta > 0 {
            // Check before writing the file object or mutating the tree, so a refusal
            // leaves no orphan object behind. The commit below is told the check is
            // already done under this same quota scope.
            repos
                .check_repo_quota_locked(quota, repo_id, size_delta, default_quota)
                .await?;
        }

        // Only now persist the file object: a quota refusal must not leave an
        // fs_object that references the blocks and makes `references_block` treat
        // them as live during cleanup.
        let file_fs_id = crate::fs::core::store_fs_file_object(db, repo_id, &file_fs_data).await?;

        // Name this upload is stored under. `replace=0` is the official default
        // (Android/iOS "keep both", the desktop uploader, a plain POST) and must
        // keep the existing entry, storing the new file under a unique name like
        // seafile's `genUniqueName()` (`server/fileserver/fileop.go:2407-2434`);
        // overwriting in place is reserved for `replace=1` / the update endpoints.
        let effective_name = if identical_replace {
            name.to_string()
        } else if !replace && dirents.iter().any(|d| d.name == name) {
            infra::common::util::generate_unique_filename(&dirents, name)
        } else {
            name.to_string()
        };

        if !identical_replace {
            dirents.push(DirEntryData {
                id: file_fs_id.clone(),
                mode: infra::serialization::S_IFREG,
                modifier: modifier.to_string(),
                mtime: now,
                name: effective_name.clone(),
                size: total_size,
            });
        }

        let new_dir_data = FsDirData {
            dirents,
            obj_type: SEAF_METADATA_TYPE_DIR,
            version: 1,
        };
        let new_dir_fs_id =
            crate::fs::core::store_fs_dir_object(db, repo_id, &new_dir_data).await?;

        let root_fs_id = if parent_path == "/" {
            new_dir_fs_id.clone()
        } else {
            Self::walk_up_ancestors(
                repos,
                db,
                repo_id,
                parent_path,
                &new_dir_fs_id,
                &ancestor_chain,
                None,
            )
            .await?
        };

        // The effective name is the one actually stored (`name (1).ext` when the
        // upload kept both). The commit helper applies `size_delta` in the same
        // statement that moves HEAD and checks the owner's quota under `quota`.
        let description = format!("Added {effective_name}");
        Self::create_commit_inner(
            repos,
            repo_id,
            Some(&base_root_id),
            &root_fs_id,
            modifier,
            &description,
            size_delta,
            Some((quota, default_quota)),
            false,
        )
        .await?;

        Ok((file_fs_id, effective_name, existed))
    }

    /// Walk from the immediate parent up to root, rewriting each ancestor's
    /// `FsDirData` to reference the new child fs_id; returns the new root fs_id.
    /// `ancestor_chain` (root-down `(path, fs_id)` pairs) turns each level's
    /// `resolve_fs_id` into a lookup, reducing O(d²) to O(d).
    ///
    /// `root_override` replaces the root object read from HEAD when this walk
    /// continues a tree update that has not been committed yet (see
    /// [`Self::update_dir_tree_no_commit_locked`]); `None` resolves the root from HEAD.
    pub(crate) async fn walk_up_ancestors(
        repos: &Repositories,
        db: &DatabaseConnection,
        repo_id: &str,
        immediate_parent_path: &str,
        new_immediate_parent_fs_id: &str,
        ancestor_chain: &[(String, String)],
        root_override: Option<&str>,
    ) -> Result<String, AppError> {
        let mut current_child_fs_id = new_immediate_parent_fs_id.to_string();
        let mut current_child_path = immediate_parent_path.to_string();

        // Path→fs_id map for O(1) lookups; an empty chain falls through to
        // on-demand `resolve_fs_id` per level.
        let chain_map: std::collections::HashMap<&str, &str> = ancestor_chain
            .iter()
            .map(|(p, id)| (p.as_str(), id.as_str()))
            .collect();

        loop {
            let (parent_path, child_name) = match current_child_path.rsplit_once('/') {
                Some(("", name)) => ("/".to_string(), name.to_string()),
                Some((parent, name)) => (parent.to_string(), name.to_string()),
                None => {
                    return Ok(current_child_fs_id);
                }
            };

            // Use the chain when it has this level, else resolve from root.
            let ancestor_fs_id = if parent_path == "/" {
                match root_override {
                    Some(root) => root.to_string(),
                    None => Self::resolve_root_fs_id(repos, repo_id).await?,
                }
            } else {
                match chain_map.get(parent_path.as_str()) {
                    Some(id) => id.to_string(),
                    None => Self::resolve_fs_id(repos, repo_id, &parent_path).await?,
                }
            };

            let mut ancestor_data =
                Self::read_dir_fs_object(repos, repo_id, &ancestor_fs_id).await?;

            let mut found = false;
            for entry in &mut ancestor_data.dirents {
                if entry.name == child_name {
                    entry.id = current_child_fs_id.clone();
                    found = true;
                    break;
                }
            }

            if !found {
                // `create_dir` always records the child, so this is a defensive
                // fallback using S_IFDIR defaults.
                ancestor_data.dirents.push(DirEntryData {
                    id: current_child_fs_id.clone(),
                    mode: infra::serialization::S_IFDIR,
                    modifier: String::new(),
                    mtime: chrono::Utc::now().timestamp(),
                    name: child_name.clone(),
                    size: 0,
                });
            }

            let new_ancestor_fs_id =
                crate::fs::core::store_fs_dir_object(db, repo_id, &ancestor_data).await?;

            if parent_path == "/" {
                return Ok(new_ancestor_fs_id);
            }

            current_child_fs_id = new_ancestor_fs_id;
            current_child_path = parent_path;
        }
    }

    /// Find the root fs_id via the repo's head commit.
    async fn resolve_root_fs_id(repos: &Repositories, repo_id: &str) -> Result<String, AppError> {
        let head = crate::fs::core::repo_head(repos, repo_id).await?;
        if head.head_commit_id.is_none() {
            return Err(AppError::NotFound("repo has no head commit".into()));
        }
        Ok(head.root_id)
    }

    /// Resolve a path to its fs_id by walking the FS tree from root.
    async fn resolve_fs_id(
        repos: &Repositories,
        repo_id: &str,
        path: &str,
    ) -> Result<String, AppError> {
        let root_fs_id = Self::resolve_root_fs_id(repos, repo_id).await?;
        if path == "/" {
            return Ok(root_fs_id);
        }
        crate::fs::core::resolve_fs_id(repos, repo_id, &root_fs_id, path).await
    }

    /// Resolve a path to its fs_id, also returning the fs_id of every
    /// intermediate directory root-down, e.g. for `"/a/b/c"`:
    /// `[("/a", fs_a), ("/a/b", fs_b), ("/a/b/c", fs_c)]`. Feeding this to
    /// `walk_up_ancestors` reduces O(d²) to O(d).
    pub(crate) async fn resolve_fs_id_chain(
        repos: &Repositories,
        repo_id: &str,
        path: &str,
    ) -> Result<(String, Vec<(String, String)>), AppError> {
        let root_fs_id = Self::resolve_root_fs_id(repos, repo_id).await?;
        Self::resolve_fs_id_chain_from_root(repos, repo_id, &root_fs_id, path).await
    }

    /// Same as [`Self::resolve_fs_id_chain`], but walks from an explicit root.
    ///
    /// A multi-step tree update that stores objects before committing (move)
    /// must resolve its second path in the *uncommitted* tree, which HEAD does
    /// not point at yet; passing the root the first step returned does that.
    pub(crate) async fn resolve_fs_id_chain_from_root(
        repos: &Repositories,
        repo_id: &str,
        root_fs_id: &str,
        path: &str,
    ) -> Result<(String, Vec<(String, String)>), AppError> {
        if path == "/" || path.is_empty() {
            return Ok((root_fs_id.to_string(), Vec::new()));
        }

        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let mut current_fs_id = root_fs_id.to_string();
        let mut chain = Vec::with_capacity(parts.len());
        let mut accumulated = String::new();

        for part in &parts {
            accumulated.push('/');
            accumulated.push_str(part);

            let dir_data = Self::read_dir_fs_object(repos, repo_id, &current_fs_id).await?;
            let found = dir_data
                .dirents
                .iter()
                .find(|e| e.name == *part)
                .ok_or_else(|| {
                    AppError::NotFound(format!("path component '{}' not found in '{}'", part, path))
                })?;
            // Every component of a directory path must be a directory: a
            // zero-byte file's id is `EMPTY_SHA1`, which `read_fs_dir_data` reads
            // back as an empty directory, so a file name would otherwise resolve.
            if !crate::fs::core::tree::is_dir_mode(found.mode) {
                return Err(AppError::NotFound(format!(
                    "not a directory: '{}' in '{}'",
                    part, path
                )));
            }
            current_fs_id = found.id.clone();
            chain.push((accumulated.clone(), current_fs_id.clone()));
        }

        Ok((current_fs_id, chain))
    }

    /// Apply `update_fn` to the parent directory's entries, persist the tree up
    /// to the root, create a commit and update HEAD. `parent_fs_id` is the parent
    /// id **before** modification; `base_root_id` is the HEAD root it was
    /// resolved from, so a concurrent commit is reported as a conflict instead of
    /// silently reverting the other writer's change.
    ///
    /// The repo lock is held across the tree update *and* the commit: releasing it
    /// between the two let another writer advance HEAD, and the unchecked commit
    /// then recorded a root computed from the old tree as the child of the new
    /// HEAD — a lost update.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn update_dir_tree_and_commit(
        db: &DatabaseConnection,
        repos: &Repositories,
        repo_id: &str,
        base_root_id: &str,
        parent_path: &str,
        parent_fs_id: &str,
        modifier: &str,
        description: &str,
        ancestor_chain: &[(String, String)],
        update_fn: impl FnOnce(&mut Vec<DirEntryData>) -> Result<(), AppError>,
    ) -> Result<String, AppError> {
        let _lock = acquire_repo_lock(repo_id).await;
        let root_fs_id = Self::apply_tree_update_locked(
            db,
            repos,
            repo_id,
            parent_path,
            parent_fs_id,
            ancestor_chain,
            None,
            update_fn,
        )
        .await?;

        Self::create_commit_checked(
            repos,
            repo_id,
            base_root_id,
            &root_fs_id,
            modifier,
            description,
        )
        .await?;

        Ok(root_fs_id)
    }

    /// Commit a tree update that changes the library size.
    ///
    /// `base_root_id` is the HEAD root the caller resolved the parent from. The
    /// commit helper re-checks it and applies `size_delta` in the same SQL that
    /// moves HEAD; a positive delta is checked against the owner's quota under
    /// `quota`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn update_dir_tree_and_commit_sized(
        db: &DatabaseConnection,
        repos: &Repositories,
        repo_id: &str,
        base_root_id: &str,
        parent_path: &str,
        parent_fs_id: &str,
        modifier: &str,
        description: &str,
        ancestor_chain: &[(String, String)],
        update_fn: impl FnOnce(&mut Vec<DirEntryData>) -> Result<(), AppError>,
        size_delta: i64,
        quota: &QuotaScope,
        default_quota: u64,
    ) -> Result<String, AppError> {
        let _lock = acquire_repo_lock(repo_id).await;
        let root_fs_id = Self::apply_tree_update_locked(
            db,
            repos,
            repo_id,
            parent_path,
            parent_fs_id,
            ancestor_chain,
            None,
            update_fn,
        )
        .await?;

        Self::create_commit_sized(
            repos,
            repo_id,
            base_root_id,
            &root_fs_id,
            modifier,
            description,
            size_delta,
            quota,
            default_quota,
        )
        .await?;

        Ok(root_fs_id)
    }

    /// Apply a tree update without committing, for a multi-step operation (e.g.
    /// move) that commits once at the end. The caller must already hold the repo
    /// lock so the steps and their commit stay atomic.
    ///
    /// `root_override` names the root the update is layered on: after a first
    /// no-commit step this is the root that step returned, so the ancestor walk
    /// rewrites *that* tree instead of re-reading HEAD (which still points at
    /// the pre-update tree). `None` resolves the root from HEAD.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn update_dir_tree_no_commit_locked(
        db: &DatabaseConnection,
        repos: &Repositories,
        repo_id: &str,
        parent_path: &str,
        parent_fs_id: &str,
        ancestor_chain: &[(String, String)],
        root_override: Option<&str>,
        update_fn: impl FnOnce(&mut Vec<DirEntryData>) -> Result<(), AppError>,
    ) -> Result<String, AppError> {
        Self::apply_tree_update_locked(
            db,
            repos,
            repo_id,
            parent_path,
            parent_fs_id,
            ancestor_chain,
            root_override,
            update_fn,
        )
        .await
    }

    /// Shared body of the `update_dir_tree_*` helpers: apply `update_fn`, persist
    /// and walk up the ancestors to get the root fs_id. The caller owns the repo
    /// lock.
    #[allow(clippy::too_many_arguments)]
    async fn apply_tree_update_locked(
        db: &DatabaseConnection,
        repos: &Repositories,
        repo_id: &str,
        parent_path: &str,
        parent_fs_id: &str,
        ancestor_chain: &[(String, String)],
        root_override: Option<&str>,
        update_fn: impl FnOnce(&mut Vec<DirEntryData>) -> Result<(), AppError>,
    ) -> Result<String, AppError> {
        let mut parent_data = Self::read_dir_fs_object(repos, repo_id, parent_fs_id).await?;
        update_fn(&mut parent_data.dirents)?;

        let new_parent_fs_id =
            crate::fs::core::store_fs_dir_object(db, repo_id, &parent_data).await?;

        if parent_path == "/" {
            Ok(new_parent_fs_id)
        } else {
            Self::walk_up_ancestors(
                repos,
                db,
                repo_id,
                parent_path,
                &new_parent_fs_id,
                ancestor_chain,
                root_override,
            )
            .await
        }
    }

    /// Create a delta-zero commit (rename, move, mkdir, empty file) and update
    /// HEAD only if HEAD is still the tree the mutation was based on.
    ///
    /// The base check is what makes a concurrent write visible as a conflict
    /// instead of being silently reverted by a root computed from the old tree.
    /// Size-changing paths use [`Self::create_commit_sized`], which applies the
    /// same check together with the size delta.
    pub(crate) async fn create_commit_checked(
        repos: &Repositories,
        repo_id: &str,
        base_root_id: &str,
        root_fs_id: &str,
        creator_name: &str,
        description: &str,
    ) -> Result<bool, AppError> {
        Self::create_commit_inner(
            repos,
            repo_id,
            Some(base_root_id),
            root_fs_id,
            creator_name,
            description,
            0,
            None,
            false,
        )
        .await
    }

    /// Commit a tree that changes the library size by `size_delta`.
    ///
    /// `base_root_id` is the HEAD root the tree was built from. It is checked again
    /// here: if HEAD moved between resolution and commit, the delta and the tree do
    /// not describe the same parent, so the commit is refused instead of being
    /// applied to the wrong base.
    pub(crate) async fn create_commit_sized(
        repos: &Repositories,
        repo_id: &str,
        base_root_id: &str,
        root_fs_id: &str,
        creator_name: &str,
        description: &str,
        size_delta: i64,
        quota: &QuotaScope,
        default_quota: u64,
    ) -> Result<bool, AppError> {
        Self::create_commit_inner(
            repos,
            repo_id,
            Some(base_root_id),
            root_fs_id,
            creator_name,
            description,
            size_delta,
            Some((quota, default_quota)),
            true,
        )
        .await
    }

    /// Build the commit row for one tree update.
    ///
    /// The commit id is the SHA-1 of the serialized [`CommitData`](base::common::CommitData),
    /// so every writer must construct this exact record; the online commit path
    /// and the offline `verify-dir-order --repair` tool both call this builder
    /// instead of each spelling out every field of the record.
    pub(crate) fn build_commit_model(
        repo_id: &str,
        root_fs_id: &str,
        creator_name: &str,
        description: &str,
        parent_id: Option<&str>,
        repo_version: i32,
        ctime: i64,
    ) -> (String, commit::ActiveModel) {
        let commit_data = base::common::CommitData {
            commit_id: String::new(),
            repo_id: repo_id.to_string(),
            root_id: root_fs_id.to_string(),
            creator_name: creator_name.to_string(),
            creator: EMPTY_SHA1.to_string(),
            description: description.to_string(),
            ctime,
            parent_id: parent_id.map(str::to_string),
            second_parent_id: None,
            repo_name: None,
            repo_desc: None,
            repo_category: None,
            encrypted: None,
            enc_version: None,
            magic: None,
            salt: None,
            pwd_hash: None,
            pwd_hash_algo: None,
            pwd_hash_params: None,
            key: None,
            version: repo_version,
            conflict: None,
            new_merge: None,
        };
        let commit_id = domain::commit::compute_commit_id(&commit_data);

        let model = commit::ActiveModel {
            id: sea_orm::NotSet,
            repo_id: sea_orm::Set(repo_id.to_string()),
            commit_id: sea_orm::Set(commit_id.clone()),
            root_id: sea_orm::Set(root_fs_id.to_string()),
            parent_id: sea_orm::Set(parent_id.map(str::to_string)),
            second_parent_id: sea_orm::NotSet,
            creator_name: sea_orm::Set(creator_name.to_string()),
            creator: sea_orm::Set(EMPTY_SHA1.to_string()),
            description: sea_orm::Set(description.to_string()),
            ctime: sea_orm::Set(ctime),
            version: sea_orm::Set(repo_version as i8),
            new_merge: sea_orm::NotSet,
            conflict: sea_orm::NotSet,
        };
        (commit_id, model)
    }

    /// Build the model of the commit a server-side merge records, without inserting
    /// it: the caller inserts the commit and swaps HEAD in one transaction, so a
    /// lost CAS rolls the commit row back instead of leaving it unreferenced.
    ///
    /// Field for field upstream's `seaf_commit_new(...)` plus `seaf_repo_to_commit()`:
    /// attributed to whoever uploaded the commit being merged, parented on the HEAD
    /// it was merged with and second-parented on the upload. Only identity and the
    /// two merge flags matter; `get_commit` re-synthesises the encryption block.
    pub(crate) fn build_merge_commit_model(
        repo_id: &str,
        merged_root: &str,
        uploaded: &commit::Model,
        head_id: &str,
        repo_version: i32,
        ctime: i64,
        conflict: bool,
        description: &str,
    ) -> (String, commit::ActiveModel) {
        let data = base::common::CommitData {
            commit_id: String::new(),
            repo_id: repo_id.to_string(),
            root_id: merged_root.to_string(),
            creator_name: uploaded.creator_name.clone(),
            creator: EMPTY_SHA1.to_string(),
            description: description.to_string(),
            ctime,
            parent_id: Some(head_id.to_string()),
            second_parent_id: Some(uploaded.commit_id.clone()),
            repo_name: None,
            repo_desc: None,
            repo_category: None,
            encrypted: None,
            enc_version: None,
            magic: None,
            salt: None,
            pwd_hash: None,
            pwd_hash_algo: None,
            pwd_hash_params: None,
            key: None,
            version: repo_version,
            conflict: if conflict { Some(1) } else { None },
            new_merge: Some(1),
        };
        let commit_id = domain::commit::compute_commit_id(&data);
        let model = commit::ActiveModel {
            id: sea_orm::NotSet,
            repo_id: sea_orm::Set(repo_id.to_string()),
            commit_id: sea_orm::Set(commit_id.clone()),
            root_id: sea_orm::Set(merged_root.to_string()),
            parent_id: sea_orm::Set(Some(head_id.to_string())),
            second_parent_id: sea_orm::Set(Some(uploaded.commit_id.clone())),
            creator_name: sea_orm::Set(uploaded.creator_name.clone()),
            creator: sea_orm::Set(EMPTY_SHA1.to_string()),
            description: sea_orm::Set(description.to_string()),
            ctime: sea_orm::Set(ctime),
            version: sea_orm::Set(repo_version as i8),
            new_merge: sea_orm::Set(Some(true)),
            conflict: sea_orm::Set(if conflict { Some(true) } else { None }),
        };
        (commit_id, model)
    }

    async fn create_commit_inner(
        repos: &Repositories,
        repo_id: &str,
        base_root_id: Option<&str>,
        root_fs_id: &str,
        creator_name: &str,
        description: &str,
        size_delta: i64,
        quota: Option<(&QuotaScope, u64)>,
        check_quota: bool,
    ) -> Result<bool, AppError> {
        upload_activity::touch(repo_id);
        let now = chrono::Utc::now().timestamp();

        let repo_model = repos.repo.find_by_id(repo_id).await?;
        let parent_commit_id = repo_model.as_ref().and_then(|r| r.head_commit_id.clone());
        let owner_id = repo_model
            .as_ref()
            .map(|r| r.owner_id)
            .ok_or_else(|| AppError::NotFound("repo not found".into()))?;

        // The tree and the delta must describe the same base. Reading the head root
        // again under the caller's quota scope (and, for tree updates, after the
        // per-repo lock) turns a stale delta into a conflict rather than a silent
        // over/under-charge.
        if let Some(base_root_id) = base_root_id {
            let current_root = match parent_commit_id.as_deref() {
                Some(head_id) => {
                    repos
                        .commit
                        .find_by_repo_and_commit_id(repo_id, head_id)
                        .await?
                        .ok_or_else(|| AppError::NotFound("head commit not found".into()))?
                        .root_id
                }
                None => EMPTY_SHA1.to_string(),
            };
            if current_root != base_root_id {
                return Err(AppError::Conflict(format!(
                    "HEAD of {repo_id} advanced while this change was being prepared"
                )));
            }
        }

        // Skip a commit when the tree didn't change: a no-op delete/move/rename
        // would otherwise collide on the unique (repo_id, commit_id) key.
        if let Some(head_id) = parent_commit_id.as_deref() {
            let head_commit = repos
                .commit
                .find_by_repo_and_commit_id(repo_id, head_id)
                .await?;
            if head_commit.is_some_and(|c| c.root_id == root_fs_id) {
                return Ok(false);
            }
        }

        if check_quota && size_delta > 0 {
            let (scope, default_quota) = quota
                .ok_or_else(|| AppError::internal("positive size commit without a quota scope"))?;
            repos
                .check_repo_quota_locked(scope, repo_id, size_delta, default_quota)
                .await?;
        }

        let (commit_id, commit_model) = Self::build_commit_model(
            repo_id,
            root_fs_id,
            creator_name,
            description,
            parent_commit_id.as_deref(),
            1,
            now,
        );
        // Insert the commit and move HEAD in one transaction: a lost CAS must not
        // leave an unreferenced commit row behind.
        if !repos
            .head_commit
            .insert_and_advance(
                commit_model,
                repo_id,
                parent_commit_id.as_deref(),
                now,
                size_delta,
            )
            .await?
        {
            return Err(AppError::Conflict(format!(
                "HEAD of {repo_id} advanced while this change was being committed"
            )));
        }
        if size_delta != 0 {
            repos.invalidate_quota(owner_id);
        }
        events::publish_repo_update(repo_id, commit_id);

        Ok(true)
    }

    pub async fn read_dir_fs_object(
        repos: &Repositories,
        repo_id: &str,
        fs_id: &str,
    ) -> Result<FsDirData, AppError> {
        crate::fs::core::read_fs_dir_data(repos, repo_id, fs_id).await
    }

    pub async fn read_file_fs_object(
        repos: &Repositories,
        repo_id: &str,
        fs_id: &str,
    ) -> Result<FsFileData, AppError> {
        crate::fs::core::read_fs_file_data(repos, repo_id, fs_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Block operations are repo-scoped; the pipeline itself is what is under test.
    const REPO: &str = "cfcab3e0-9eb4-4c4f-92d0-87db2cd8290d";

    fn temp_store() -> (tempfile::TempDir, DynBlockStorage) {
        let dir = tempfile::tempdir().unwrap();
        let store = infra::storage::new_block_store(dir.path());
        (dir, store)
    }

    /// A deterministic pseudo-random byte vector (no rand dependency).
    fn pseudo_data(len: usize) -> Vec<u8> {
        let mut x: u64 = 0x9E3779B97F4A7C15;
        (0..len)
            .map(|_| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (x >> 33) as u8
            })
            .collect()
    }

    fn bytes_stream(
        data: Vec<u8>,
        chunk_size: usize,
    ) -> impl futures::Stream<Item = std::io::Result<bytes::Bytes>> {
        let items: Vec<std::io::Result<bytes::Bytes>> = data
            .chunks(chunk_size)
            .map(|c| Ok(bytes::Bytes::copy_from_slice(c)))
            .collect();
        futures::stream::iter(items)
    }

    /// The streaming path must emit exactly the ids the whole-buffer
    /// `create_file` chunking produces, in order, for a multi-block file.
    #[tokio::test]
    async fn test_write_stream_blocks_matches_create_file_chunking() {
        let (_dir, store) = temp_store();
        // 12 MiB spans two CDC blocks at seafile's 8/6/10 MiB defaults (the first
        // hits the 10 MiB max).
        let data = pseudo_data(12 * 1024 * 1024 + 123);

        // Reference: create_file's whole-buffer chunking.
        let chunks = infra::storage::cdc::file_chunk_cdc(&data);
        assert!(chunks.len() > 1, "fixture must span multiple blocks");
        let mut expected_ids = Vec::new();
        for (offset, size) in &chunks {
            let id = store
                .write_block(REPO, &data[*offset..offset + size])
                .await
                .unwrap();
            expected_ids.push(id);
        }

        let stream = bytes_stream(data.clone(), 8192);
        let mut new_ids = Vec::new();
        let (ids, total) =
            FileOps::write_stream_blocks(&store, REPO, data.len(), stream, None, &mut new_ids)
                .await
                .unwrap();
        assert_eq!(ids, expected_ids);
        assert_eq!(total as usize, data.len());
        // The reference pass above already stored every block, so the streaming
        // pass deduplicates all of them and reports no newly written ids.
        assert!(new_ids.is_empty());
    }

    /// More blocks than the channel capacity plus the in-flight window (8 + 4),
    /// so full-load ordering and content addressing are both verified.
    #[tokio::test]
    async fn test_stream_blocks_pipelined_many_blocks_in_order() {
        let (_dir, store) = temp_store();
        let mut new_ids = Vec::new();
        let (ids, total) = FileOps::stream_blocks_pipelined(
            &store,
            REPO,
            None,
            &mut new_ids,
            move |tx| async move {
                for i in 0..12u8 {
                    tx.send((i as usize, vec![i; 128]))
                        .await
                        .map_err(|_| AppError::Internal("block writer stopped".into()))?;
                }
                Ok(12i64 * 128)
            },
        )
        .await
        .unwrap();
        assert_eq!(ids.len(), 12);
        assert_eq!(total, 12 * 128);
        assert_eq!(new_ids.len(), 12);
        // Content addressing: each block id round-trips to its bytes in order.
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(
                store.read_block(REPO, id).await.unwrap(),
                vec![i as u8; 128]
            );
        }
    }

    #[tokio::test]
    async fn test_write_stream_blocks_error_propagation() {
        let (_dir, store) = temp_store();
        let stream = futures::stream::iter(vec![
            Ok(bytes::Bytes::from_static(b"hello")),
            Err(std::io::Error::other("boom")),
        ]);
        let mut new_ids = Vec::new();
        let result =
            FileOps::write_stream_blocks(&store, REPO, 10, stream, None, &mut new_ids).await;
        assert!(result.is_err(), "stream error must propagate");
    }

    /// A failure after a block has landed must still report that block's id, or
    /// the handler has no way to delete it (the bug this out-parameter fixes).
    #[tokio::test]
    async fn test_a_failed_stream_reports_the_blocks_it_already_wrote() {
        let (_dir, store) = temp_store();
        // More than one CDC maximum block, so the chunker emits a finished block
        // before the producer fails.
        let data = pseudo_data(11 * 1024 * 1024);
        let mut new_ids = Vec::new();
        let result = FileOps::stream_blocks_pipelined(
            &store,
            REPO,
            None,
            &mut new_ids,
            move |tx| async move {
                tx.send((0usize, data))
                    .await
                    .map_err(|_| AppError::Internal("block writer stopped".into()))?;
                Err(AppError::Internal(
                    "producer failed after a full block".into(),
                ))
            },
        )
        .await;
        assert!(result.is_err(), "the producer error must propagate");
        assert!(
            !new_ids.is_empty(),
            "blocks written before the failure must be reported for cleanup"
        );
        for id in &new_ids {
            assert!(
                store.has_block(REPO, id).await,
                "reported block {id} must exist so cleanup can delete it"
            );
        }
    }

    /// The multipart/staged-file ingest and the WebDAV/temp-file path must
    /// produce identical block ids for the same bytes: both feed one CDC loop.
    #[tokio::test]
    async fn test_ingest_chunk_stream_matches_write_stream_blocks() {
        let (_dir, store) = temp_store();
        let data = pseudo_data(12 * 1024 * 1024 + 77);

        let io_stream = bytes_stream(data.clone(), 65536);
        let mut io_new_ids = Vec::new();
        let (io_ids, io_total) = FileOps::write_stream_blocks(
            &store,
            REPO,
            data.len(),
            io_stream,
            None,
            &mut io_new_ids,
        )
        .await
        .unwrap();

        let items: Vec<Result<bytes::Bytes, AppError>> = data
            .chunks(4096)
            .map(|c| Ok(bytes::Bytes::copy_from_slice(c)))
            .collect();
        let app_stream = futures::stream::iter(items);
        let mut app_new_ids = Vec::new();
        let (app_ids, app_total) =
            FileOps::ingest_chunk_stream(&store, REPO, app_stream, None, &mut app_new_ids)
                .await
                .unwrap();

        assert_eq!(
            io_ids, app_ids,
            "both CDC entry points must chunk identically"
        );
        assert_eq!(io_total, app_total);
        assert_eq!(io_total as usize, data.len());
        // Deduplicated blocks are not "new" on the second pass: the first ingest
        // wrote every block, so the second reports none and yet both see the same
        // content ids.
        assert_eq!(io_new_ids.len(), io_ids.len());
        assert!(
            app_new_ids.is_empty(),
            "both passes store the same bytes, so the second writes nothing new"
        );
    }

    /// Waiting for one repository's write lock must not hold the global map lock:
    /// otherwise a writer queued on a contended repository stalls every other
    /// repository's writes for as long as the holder's tree update + commit runs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_waiter_on_one_repo_does_not_block_other_repos() {
        use std::time::Duration;

        let held = acquire_repo_lock("__lock_order_a").await;

        // A second writer queues on repo A. With the old ordering it also holds
        // the global map lock while blocked, so nothing else can acquire a lock.
        let waiter = tokio::spawn(async move {
            let _guard = acquire_repo_lock("__lock_order_a").await;
        });
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Same-repo writes must still serialize; the timeout drops this future.
        let same_repo = tokio::time::timeout(
            Duration::from_millis(100),
            acquire_repo_lock("__lock_order_a"),
        )
        .await;
        assert!(
            same_repo.is_err(),
            "same-repo writers must still serialize behind the held lock"
        );

        // Another repository must not wait behind repo A's waiter.
        let other_repo = tokio::time::timeout(
            Duration::from_millis(200),
            acquire_repo_lock("__lock_order_b"),
        )
        .await;
        assert!(
            other_repo.is_ok(),
            "acquiring another repo's lock must not block on repo A's waiter"
        );

        drop(held);
        waiter.await.expect("waiter task must finish");
    }
}
