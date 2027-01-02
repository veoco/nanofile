use std::collections::HashSet;
use std::sync::Arc;

use sea_orm::DatabaseConnection;

use crate::fs::core::file_ops::FileOps;
use crate::notification::events::FileLockEvent;
use crate::repository::Repositories;
use crate::repository::activity_log;
use crate::service::index::IndexMode;
use base::common::{DirEntryData, EMPTY_SHA1, FsDirData, FsFileData, SEAF_METADATA_TYPE_DIR};
use base::error::AppError;
use infra::common::util::{basename, join_path, parent_path_from, timestamp_rfc3339};
use infra::serialization::{S_IFDIR, S_IFREG};

/// Rename a file or directory entry in place.
///
/// `is_dir` controls the commit description, activity type and error wording. The new name is
/// validated for both kinds, so a directory cannot be renamed to a value containing `/` or `..`.
pub(crate) async fn rename_entry(
    db: &DatabaseConnection,
    repos: &Repositories,
    repo_id: &str,
    path: &str,
    new_name: &str,
    modifier: &str,
    user_id: i32,
    is_dir: bool,
    indexer: Option<&crate::indexer::TextIndexer>,
    scheduler: &crate::service::index::IndexScheduler,
) -> Result<(), AppError> {
    base::sanitize::validate_filename(new_name)
        .map_err(|e| AppError::BadRequest(format!("invalid filename: {e}")))?;

    let parent_path = parent_path_from(path);
    let old_name = basename(path);

    let head_root_id = crate::fs::core::repo_head(repos, repo_id)
        .await?
        .require_root()?;
    let parent_fs_id =
        crate::fs::core::resolve_dir_fs_id(repos, repo_id, &head_root_id, parent_path)
            .await
            .map_err(|e| crate::service::fs::resolve_parent_error(e, "resolve parent failed"))?;

    let parent_data = crate::fs::core::read_fs_dir_data(repos, repo_id, &parent_fs_id)
        .await
        .map_err(|e| AppError::Internal(format!("read parent failed: {e}")))?;
    let child_id = parent_data
        .dirents
        .iter()
        .find(|d| d.name == old_name)
        .map(|d| d.id.clone())
        .ok_or_else(|| {
            AppError::NotFound(if is_dir {
                "directory not found".into()
            } else {
                "file not found".into()
            })
        })?;

    // A rename to the current name is a no-op, not a tree mutation: committing it
    // would still skip the commit but would log an activity and schedule index work.
    // Checked after resolution so a missing source still answers 404.
    if new_name == old_name {
        return Ok(());
    }

    // A rename moves the path entry (and, for a directory, every path below it);
    // another user's lock must reject it the same way the sync commit and delete
    // paths already do.
    if crate::fs::core::lock::has_any_lock(repos, repo_id).await? {
        let mut locked_paths = vec![path.to_string()];
        if is_dir {
            let (_, files) =
                crate::fs::core::size::compute_tree_size_and_files(repos, repo_id, &child_id, path)
                    .await?;
            locked_paths.extend(files);
        }
        crate::fs::core::lock::check_delete_locked_paths(repos, repo_id, &locked_paths, user_id)
            .await?;
    }

    let new_root = FileOps::update_dir_tree_and_commit(
        db,
        repos,
        repo_id,
        &head_root_id,
        parent_path,
        &parent_fs_id,
        modifier,
        &if is_dir {
            format!("Renamed directory {old_name}")
        } else {
            format!("Renamed {old_name}")
        },
        crate::fs::core::file_ops::EMPTY_ANCESTOR_CHAIN,
        |dirents| {
            // Names are unique within a directory. Renaming onto an existing name
            // used to write a second entry with that name: listings showed it twice
            // and every lookup picked an arbitrary one of the two. Refuse instead.
            if dirents.iter().any(|d| d.name == new_name) {
                return Err(AppError::Conflict(format!(
                    "a file or directory named {new_name:?} already exists in {parent_path}"
                )));
            }
            // Match on the name, not on `child_id`: `EMPTY_SHA1` is the id of every empty
            // directory *and* every zero-byte file, so an id match can rename a sibling that
            // shares it. Names are unique within a directory, and `old_name` is the entry asked for.
            let entry = dirents
                .iter_mut()
                .find(|d| d.name == old_name)
                .ok_or_else(|| AppError::NotFound(format!("{old_name} not found")))?;
            entry.name = new_name.to_string();
            Ok(())
        },
    )
    .await?;

    let new_path = join_path(parent_path, new_name);
    activity_log::log_activity(
        db,
        repo_id,
        "rename",
        if is_dir { "dir" } else { "file" },
        &new_path,
        user_id,
        Some(path),
        None,
        None,
        None,
        None,
    )
    .await;

    update_index_on_path_change(
        repos,
        indexer,
        scheduler,
        repo_id,
        path,
        &new_path,
        &head_root_id,
        &new_root,
        is_dir,
        &child_id,
    )
    .await;

    if let Err(e) = repos
        .starred
        .update_paths_for_rename(path, &new_path, repo_id)
        .await
    {
        tracing::warn!("Failed to update starred path for {path}: {e}");
    }

    if let Err(e) = repos
        .file_tag
        .update_paths_for_rename(path, &new_path, repo_id)
        .await
    {
        tracing::warn!("Failed to update file tag paths for {path}: {e}");
    }

    if let Err(e) = repos
        .face_tags
        .update_paths_for_rename(path, &new_path, repo_id)
        .await
    {
        tracing::warn!("Failed to update face-tag paths for {path}: {e}");
    }

    Ok(())
}

/// Update the full-text index after a path changed.
///
/// A file needs its old document dropped and a new one at the new path; a directory stands for
/// every file underneath it, so it needs a subtree walk. No-op when indexing is disabled.
pub(crate) async fn update_index_on_path_change(
    repos: &Repositories,
    indexer: Option<&crate::indexer::TextIndexer>,
    scheduler: &crate::service::index::IndexScheduler,
    repo_id: &str,
    old_path: &str,
    new_path: &str,
    old_root: &str,
    new_root: &str,
    is_dir: bool,
    fs_id: &str,
) {
    if !scheduler.is_enabled() {
        return;
    }
    if is_dir {
        if let Err(e) = crate::service::fs::index_sync::reindex_dir_change(
            repos,
            indexer,
            scheduler,
            repo_id,
            Some(old_path),
            Some(new_path),
            Some(old_root),
            new_root,
        )
        .await
        {
            tracing::warn!("failed to update index for {old_path} -> {new_path}: {e}");
        }
        return;
    }

    // The path changed but the content did not, so the document can move: one
    // commit rewrites its path and no block is read or tokenized again. A file
    // the index has no document for was never indexed, and still needs the
    // extraction the schedule below asks for.
    let mut needs_extraction = true;
    if let Some(indexer) = indexer {
        match indexer
            .move_paths(repo_id, &[(old_path.to_string(), new_path.to_string())])
            .await
        {
            Ok(missing) => needs_extraction = !missing.is_empty(),
            Err(e) => {
                // The move is the only thing that drops the old document, so a
                // failure puts the delete back on this path.
                tracing::warn!("failed to move index entry for {old_path}: {e}");
                if let Err(e) = indexer.delete_file_async(repo_id, old_path).await {
                    tracing::warn!("failed to delete old index entry for {old_path}: {e}");
                }
            }
        }
    }
    if !needs_extraction {
        return;
    }
    scheduler
        .schedule(
            repo_id,
            vec![crate::service::index::IndexTarget::new(
                new_path,
                Some(fs_id.to_string()),
            )],
            "path-change",
            IndexMode::Backfill,
        )
        .await;
}

/// Move a file or directory to a new parent directory using the two-phase tree
/// update (remove from the old parent, re-add under the new one) and one commit.
///
/// `is_dir` controls the commit description, activity type and error wording. A moved directory's
/// subtree is re-indexed here; a moved file's index update is left to the caller.
pub(crate) async fn move_entry(
    db: &DatabaseConnection,
    repos: &Repositories,
    repo_id: &str,
    path: &str,
    new_parent_dir: &str,
    email: &str,
    user_id: i32,
    is_dir: bool,
    indexer: Option<&crate::indexer::TextIndexer>,
    scheduler: &crate::service::index::IndexScheduler,
) -> Result<String, AppError> {
    // One lock covers both tree mutations and the commit. Taking it per phase
    // let another writer advance HEAD between the removal and the re-add; the
    // unchecked commit then recorded a root computed from the old tree.
    let lock = crate::fs::core::file_ops::acquire_repo_lock(repo_id).await;

    let head_root_id = crate::fs::core::repo_head(repos, repo_id)
        .await?
        .require_root()?;
    let entry_name = basename(path);
    let parent_path = parent_path_from(path);

    let old_parent_fs_id =
        crate::fs::core::resolve_dir_fs_id(repos, repo_id, &head_root_id, parent_path)
            .await
            .map_err(|e| {
                crate::service::fs::resolve_parent_error(e, "resolve old parent failed")
            })?;

    let old_parent_data = crate::fs::core::read_fs_dir_data(repos, repo_id, &old_parent_fs_id)
        .await
        .map_err(|e| AppError::Internal(format!("read old parent failed: {e}")))?;
    let entry = old_parent_data
        .dirents
        .iter()
        .find(|d| d.name == entry_name)
        .ok_or_else(|| {
            AppError::NotFound(if is_dir {
                "directory not found".into()
            } else {
                "file not found".into()
            })
        })?;

    let entry_fs_id = entry.id.clone();
    let entry_mode = entry.mode;
    let entry_size = entry.size;

    // The handler validates `new_parent_dir`, but normalize it defensively; failure is an internal
    // error (handler bug).
    let new_parent_path = base::sanitize::safe_normalize_path(new_parent_dir)
        .map_err(|e| AppError::Internal(format!("path normalization failed: {e}")))?;

    // A move into the current parent is a no-op. Rewriting the directory anyway
    // would make the unchecked commit path look like a change and re-run the
    // index/path bookkeeping for an entry that did not move.
    if parent_path == new_parent_path {
        drop(lock);
        return Ok(path.to_string());
    }

    // Reject a move into the entry itself or its own subtree *before* any mutation: the
    // destination would be removed by the source-side update, so the destination could no
    // longer resolve when the entry is added back.
    if crate::domain::fs::is_self_or_subpath(path, &new_parent_path) {
        return Err(AppError::BadRequest(if is_dir {
            "cannot move a directory into itself".into()
        } else {
            "cannot move a file onto itself".into()
        }));
    }

    // Validate the destination before touching the tree.
    crate::fs::core::resolve_dir_fs_id(repos, repo_id, &head_root_id, &new_parent_path)
        .await
        .map_err(|_| AppError::BadRequest("destination directory not found".into()))?;

    // A move removes the old paths and creates the new one; both sides are changes
    // the sync path would check against locks, so the REST/WebDAV path must too.
    if crate::fs::core::lock::has_any_lock(repos, repo_id).await? {
        let mut locked_paths = vec![path.to_string(), join_path(&new_parent_path, entry_name)];
        if is_dir {
            let (_, files) = crate::fs::core::size::compute_tree_size_and_files(
                repos,
                repo_id,
                &entry_fs_id,
                path,
            )
            .await?;
            locked_paths.extend(files);
        }
        crate::fs::core::lock::check_delete_locked_paths(repos, repo_id, &locked_paths, user_id)
            .await?;
    }

    let description = if is_dir {
        format!("Moved directory {entry_name}")
    } else {
        format!("Moved {entry_name}")
    };

    // Both tree mutations are stored without committing, then a single commit moves
    // HEAD. Committing the removal first left the entry out of HEAD whenever the
    // destination update failed (a CAS conflict or a database error), and a move
    // never writes a trash entry, so that failure lost the file.
    let intermediate_root = FileOps::update_dir_tree_no_commit_locked(
        db,
        repos,
        repo_id,
        parent_path,
        &old_parent_fs_id,
        crate::fs::core::file_ops::EMPTY_ANCESTOR_CHAIN,
        None,
        |dirents| {
            dirents.retain(|d| d.name != entry_name);
            Ok(())
        },
    )
    .await?;

    // Resolve the destination in the uncommitted tree: when it is the entry's own
    // directory or one of its ancestors, the removal just rewrote that path. HEAD
    // still points at the pre-removal tree, so resolving from it would either be
    // stale (leaving the entry at both paths) or fail.
    let (new_dst_fs_id, dst_ancestor_chain) = FileOps::resolve_fs_id_chain_from_root(
        repos,
        repo_id,
        &intermediate_root,
        &new_parent_path,
    )
    .await
    .map_err(|_| AppError::BadRequest("destination directory not found".into()))?;

    let now = chrono::Utc::now().timestamp();
    let email_clone = email.to_string();
    let entry_name_clone = entry_name.to_string();
    let new_parent_path_for_error = new_parent_path.clone();
    let new_root = FileOps::update_dir_tree_no_commit_locked(
        db,
        repos,
        repo_id,
        &new_parent_path,
        &new_dst_fs_id,
        &dst_ancestor_chain,
        Some(&intermediate_root),
        |dirents| {
            // The destination already has an entry with this name. Pushing the
            // moved entry regardless would leave two entries sharing a name;
            // skipping it (the old behaviour) dropped the moved file from the
            // tree entirely, with no trash record to recover it from.
            if dirents.iter().any(|d| d.name == entry_name_clone) {
                return Err(AppError::Conflict(format!(
                    "a file or directory named {entry_name_clone:?} already exists in {new_parent_path_for_error}"
                )));
            }
            dirents.push(DirEntryData {
                id: entry_fs_id.clone(),
                mode: entry_mode,
                modifier: email_clone.clone(),
                mtime: now,
                name: entry_name_clone.clone(),
                size: entry_size,
            });
            Ok(())
        },
    )
    .await?;

    FileOps::create_commit_checked(
        repos,
        repo_id,
        &head_root_id,
        &new_root,
        email,
        &description,
    )
    .await?;
    drop(lock);

    let new_path = join_path(&new_parent_path, entry_name);
    activity_log::log_activity(
        db,
        repo_id,
        "move",
        if is_dir { "dir" } else { "file" },
        &new_path,
        user_id,
        Some(path),
        None,
        None,
        None,
        None,
    )
    .await;

    update_index_on_path_change(
        repos,
        indexer,
        scheduler,
        repo_id,
        path,
        &new_path,
        &head_root_id,
        &new_root,
        is_dir,
        &entry_fs_id,
    )
    .await;

    if let Err(e) = repos
        .file_tag
        .update_paths_for_rename(path, &new_path, repo_id)
        .await
    {
        tracing::warn!("Failed to update file tag paths for {path}: {e}");
    }
    if let Err(e) = repos
        .face_tags
        .update_paths_for_rename(path, &new_path, repo_id)
        .await
    {
        tracing::warn!("Failed to update face-tag paths for {path}: {e}");
    }

    Ok(new_path)
}

#[derive(Clone)]
pub struct FileService {
    repos: Arc<Repositories>,
    db: Arc<DatabaseConnection>,
    block_store: infra::storage::DynBlockStorage,
    indexer: Option<crate::indexer::TextIndexer>,
    scheduler: crate::service::index::IndexScheduler,
    token_manager: Arc<crate::AccessTokenManager>,
    config: infra::settings::RuntimeConfig,
    notification_manager: Option<crate::notification::manager::NotificationManager>,
}

impl FileService {
    pub fn new(
        repos: Arc<Repositories>,
        db: Arc<DatabaseConnection>,
        block_store: infra::storage::DynBlockStorage,
        indexer: Option<crate::indexer::TextIndexer>,
        scheduler: crate::service::index::IndexScheduler,
        token_manager: Arc<crate::AccessTokenManager>,
        config: infra::settings::RuntimeConfig,
        notification_manager: Option<crate::notification::manager::NotificationManager>,
    ) -> Self {
        Self {
            repos,
            db,
            block_store,
            indexer,
            scheduler,
            token_manager,
            config,
            notification_manager,
        }
    }

    fn db(&self) -> &DatabaseConnection {
        self.db.as_ref()
    }

    /// Delete blocks that a failed upload wrote and that nothing references.
    ///
    /// A block reported as new by `write_block_with_id_tracked` can still be referenced by a
    /// concurrent upload of identical content, so deleting unconditionally would remove a block a
    /// committed file needs. Each candidate is checked against the FS objects; a false positive (an
    /// id that merely appears as a substring elsewhere) only leaves an orphan for GC, the safe side.
    pub(crate) async fn cleanup_uncommitted_blocks(&self, repo_id: &str, ids: &[String]) {
        for id in ids {
            match self.fs_object_references_block(repo_id, id).await {
                Ok(true) => {
                    tracing::debug!(
                        "keeping block {id} in repo {repo_id}: another file references it"
                    );
                    continue;
                }
                Ok(false) => {}
                Err(e) => {
                    // Unknown: keep the block rather than risk deleting data.
                    tracing::warn!("could not check references for block {id}: {e}");
                    continue;
                }
            }
            if let Err(e) = self.block_store.remove_block(repo_id, id).await {
                tracing::warn!("failed to cleanup orphaned block {id}: {e}");
            }
        }
        // The blocks are gone (or proven referenced), so their restart guard is
        // spent. A row that survives here — a database hiccup — is picked up by the
        // expiry sweep, which re-checks references before deleting anything.
        if let Err(e) = self.repos.pending_block.forget(repo_id, ids).await {
            tracing::warn!(
                repo_id,
                "could not clear pending-block rows after a cleanup: {e}"
            );
        }
    }

    async fn fs_object_references_block(
        &self,
        repo_id: &str,
        block_id: &str,
    ) -> Result<bool, AppError> {
        self.repos
            .fs_object
            .references_block(repo_id, block_id)
            .await
    }

    /// Raw stored JSON of one FS object; `None` when the library has no such object.
    ///
    /// Protocol adapters (block lists, block maps) parse the object themselves and
    /// accept more than a file object, so the service hands back the stored payload
    /// instead of a decoded DTO.
    pub async fn fs_object_data(
        &self,
        repo_id: &str,
        fs_id: &str,
    ) -> Result<Option<String>, AppError> {
        Ok(self
            .repos
            .fs_object
            .find_by_repo_and_fs_id(repo_id, fs_id)
            .await?
            .map(|obj| obj.data))
    }

    /// Subset of `fs_ids` stored in `repo_id`, projected to the id column only.
    pub async fn existing_fs_ids(
        &self,
        repo_id: &str,
        fs_ids: &[String],
    ) -> Result<HashSet<String>, AppError> {
        self.repos
            .fs_object
            .find_existing_fs_ids(repo_id, fs_ids)
            .await
    }

    pub async fn get_download_info(
        &self,
        repo_id: &str,
        path: &str,
        user_id: i32,
        email: &str,
        host_header: Option<&str>,
    ) -> Result<(String, String), AppError> {
        let head_root_id = crate::fs::core::repo_head(&self.repos, repo_id)
            .await?
            .require_root()?;
        let file_fs_id = crate::fs::core::resolve_fs_id(&self.repos, repo_id, &head_root_id, path)
            .await
            .map_err(|_| AppError::NotFound("file not found".into()))?;

        let filename = path.rsplit_once('/').map(|(_, n)| n).unwrap_or("download");
        let download_token = self.token_manager.generate_download(
            repo_id,
            user_id,
            email,
            path,
            &file_fs_id,
            filename,
        );

        let url = crate::service::urls::file_download(
            self.config
                .get()
                .server
                .download_url_base(host_header)
                .as_str(),
            &download_token,
            filename,
        );
        Ok((file_fs_id, url))
    }

    pub async fn get_block_download_link(
        &self,
        repo_id: &str,
        file_id: &str,
        block_id: &str,
        parent_dir: &str,
        user_id: i32,
        email: &str,
        host_header: Option<&str>,
    ) -> Result<String, AppError> {
        let token =
            self.token_manager
                .generate(repo_id, user_id, email, "downloadblks", parent_dir);
        // Seafile's block URL is `/blks/{token}/{block_id}`; the file id lives in
        // the token (the fileserver's own access-token shape), so the served URL
        // matches the one upstream mints.
        self.token_manager.set_block_file(&token, file_id);
        let base = self.config.get().server.download_url_base(host_header);
        Ok(crate::service::urls::capability_rest(
            &base, "blks", &token, block_id,
        ))
    }

    /// Commit a file whose blocks are already in the block store (e.g. from a streaming uploader):
    /// old-size detection, quota, directory creation, repo-size adjustment, activity log and
    /// background indexing, with the block I/O already done by the caller.
    ///
    /// `new_block_ids` is the subset newly written by this upload (not deduped); on quota failure
    /// they are removed so they don't linger as orphan blocks — safe because no other file
    /// references them yet. Deduped blocks are never deleted.
    pub async fn upload_file_committed_stream(
        &self,
        repo_id: &str,
        target_dir: &str,
        filename: &str,
        block_ids: Vec<String>,
        total_size: i64,
        modifier: &str,
        user_id: Option<i32>,
        ensure_dir: bool,
        replace: bool,
        new_block_ids: Vec<String>,
    ) -> Result<(String, String), AppError> {
        self.upload_file_committed_stream_at(
            repo_id,
            target_dir,
            filename,
            block_ids,
            total_size,
            modifier,
            user_id,
            ensure_dir,
            replace,
            new_block_ids,
            None,
        )
        .await
    }

    /// [`Self::upload_file_committed_stream`] with an optional client-supplied
    /// mtime (`last_modify` / `file_mtime` in the upload protocols). `None`
    /// keeps the server's commit time.
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_file_committed_stream_at(
        &self,
        repo_id: &str,
        target_dir: &str,
        filename: &str,
        block_ids: Vec<String>,
        total_size: i64,
        modifier: &str,
        user_id: Option<i32>,
        ensure_dir: bool,
        replace: bool,
        new_block_ids: Vec<String>,
        mtime: Option<i64>,
    ) -> Result<(String, String), AppError> {
        base::sanitize::validate_filename(filename)
            .map_err(|e| AppError::BadRequest(format!("invalid filename: {e}")))?;
        // `replace` overwrites the file at this path, which is the same change the
        // sync commit path checks against locks. Without `replace` the upload lands
        // under a fresh name and cannot touch a locked entry.
        if replace
            && let Some(uid) = user_id
            && crate::fs::core::lock::has_any_lock(&self.repos, repo_id).await?
        {
            let target = base::sanitize::safe_join_path(target_dir, filename)
                .map_err(|e| AppError::BadRequest(format!("invalid path: {e}")))?;
            crate::fs::core::lock::check_delete_locked_paths(&self.repos, repo_id, &[target], uid)
                .await?;
        }
        // The restart guard these blocks carried ends with this commit; the ids are
        // cloned because `create_file_from_blocks` takes the list by value.
        let committed_block_ids = block_ids.clone();

        // The old size and the delta are resolved inside `create_file_from_blocks`
        // under the repository lock, so they describe the same parent the commit
        // is based on even if a concurrent rename moved the target in between.
        let owner = self.repos.repo_owner_id(repo_id).await?;
        let scope = self.repos.lock_quota(owner).await;
        let default_quota = self.config.get().storage.default_user_quota_bytes;

        // Ensure the target directory exists (folder uploads with missing subdirs).
        // These are delta-0 commits, so they do not need the quota scope themselves;
        // holding it here keeps the lock order quota → repository.
        if ensure_dir && let Some(uid) = user_id {
            self.ensure_dir_recursive(repo_id, target_dir, modifier, uid)
                .await?;
        }

        let committed = FileOps::create_file_from_blocks(
            self.db(),
            &self.repos,
            repo_id,
            target_dir,
            filename,
            block_ids,
            total_size,
            modifier,
            replace,
            &scope,
            default_quota,
            mtime,
        )
        .await;

        let (fs_id, effective_name, existed) = match committed {
            Ok(v) => v,
            Err(e) => {
                if matches!(e, AppError::QuotaExceeded) {
                    // The blocks were written before the commit was refused; remove
                    // only those this upload created, and re-check references first.
                    self.cleanup_uncommitted_blocks(repo_id, &new_block_ids)
                        .await;
                }
                return Err(e);
            }
        };
        drop(scope);

        // The blocks are referenced by a commit now. A failure here leaves rows for
        // live blocks; the expiry sweep re-checks references before deleting, so the
        // worst case is a row that lives until the sweep instead of until now.
        if let Err(e) = self
            .repos
            .pending_block
            .forget(repo_id, &committed_block_ids)
            .await
        {
            tracing::warn!(
                repo_id,
                "could not clear pending-block rows after a commit: {e}"
            );
        }

        // Without `replace` the commit lands under a unique name (`name (1).ext`), so the activity
        // entry and the search index must use the effective path, not the requested one.
        let effective_fp = base::sanitize::safe_join_path(target_dir, &effective_name)
            .map_err(|e| AppError::BadRequest(format!("invalid filename: {e}")))?;

        if let Some(uid) = user_id {
            // `existed` was resolved under the commit's repo lock. Using the
            // caller's `replace` alone mislabelled a WebDAV PUT that raced a
            // create as an edit (and vice versa) in the activity feed.
            let op_type = if existed && replace { "edit" } else { "create" };
            activity_log::log_activity(
                self.db(),
                repo_id,
                op_type,
                "file",
                &effective_fp,
                uid,
                None,
                Some(total_size),
                Some(&fs_id),
                None,
                None,
            )
            .await;
        }

        // The file is saved; indexing it is separate work, scheduled as an `index-files` run so the
        // content read happens off this request (the job also owns extraction and the index write,
        // and the backfill picks the file up if the run is lost).
        if self.scheduler.is_enabled() {
            let target =
                crate::service::index::IndexTarget::new(effective_fp.clone(), Some(fs_id.clone()));
            self.scheduler
                .schedule(repo_id, vec![target], "upload", IndexMode::Explicit)
                .await;
        }

        Ok((fs_id, effective_name))
    }

    /// Recursively create any missing directory components below `path`: resolve the root once and
    /// walk down a level at a time, instead of re-resolving the whole prefix per level (O(d²) → O(d)).
    async fn ensure_dir_recursive(
        &self,
        repo_id: &str,
        path: &str,
        email: &str,
        user_id: i32,
    ) -> Result<(), AppError> {
        if path == "/" {
            return Ok(());
        }

        // Only `Ok(None)` means "the repo is empty". A failed lookup must be
        // propagated: continuing here would create the directory chain on top of
        // an empty tree and drop the library's existing entries. An empty library
        // starts from the `EMPTY_SHA1` sentinel, which reads as an empty directory,
        // so the first upload into a nested path still creates its parents.
        let root_id = crate::fs::core::repo_head(&self.repos, repo_id)
            .await?
            .root_id;

        let parts: Vec<&str> = path
            .trim_start_matches('/')
            .split('/')
            .filter(|p| !p.is_empty())
            .collect();

        let mut current_fs_id = root_id;
        let mut current = String::from("/");
        for part in parts {
            let next = if current == "/" {
                format!("/{part}")
            } else {
                format!("{current}/{part}")
            };

            let dir_data =
                crate::fs::core::read_fs_dir_data(&self.repos, repo_id, &current_fs_id).await?;
            match dir_data.dirents.iter().find(|e| e.name == part) {
                Some(entry) => {
                    current_fs_id = entry.id.clone();
                }
                None => {
                    crate::service::fs::dir::create_dir_by_path(
                        self.db(),
                        &self.repos,
                        email,
                        user_id,
                        repo_id,
                        &next,
                    )
                    .await?;
                    if let Err(e) = crate::service::fs::index_sync::reindex_created_dir(
                        &self.repos,
                        self.indexer.as_ref(),
                        &self.scheduler,
                        repo_id,
                        &next,
                    )
                    .await
                    {
                        tracing::warn!("failed to index created directory {next}: {e}");
                    }
                    // A freshly created directory has no fs_object yet (the EMPTY_SHA1 sentinel);
                    // read_fs_dir_data treats it as an empty dir, so the walk can continue into it.
                    current_fs_id = EMPTY_SHA1.to_string();
                }
            }
            current = next;
        }

        Ok(())
    }

    /// Delete a file (v2 API).
    pub async fn delete_file(
        &self,
        repo_id: &str,
        path: &str,
        email: &str,
        user_id: i32,
    ) -> Result<(), AppError> {
        let name = basename(path);
        let parent_path = parent_path_from(path);
        let names = [name.to_string()];
        crate::service::fs::delete::delete_entries(
            &crate::service::fs::delete::DeleteDeps {
                db: self.db(),
                repos: &self.repos,
                indexer: self.indexer.as_ref(),
                default_quota: self.config.get().storage.default_user_quota_bytes,
            },
            crate::service::fs::delete::DeleteRequest {
                repo_id,
                parent_dir: parent_path,
                names: &names,
                email,
                user_id,
                description: format!("Deleted {name}"),
                parent_policy: crate::service::fs::delete::ParentPolicy::Ok,
                entry_policy: crate::service::fs::delete::EntryPolicy::Ok,
                trash: crate::service::fs::delete::TrashMode::Single,
                activity_detail: false,
            },
        )
        .await
    }

    /// Rename a file (v2 API form + JSON, plus indexer update).
    pub async fn rename_file(
        &self,
        repo_id: &str,
        path: &str,
        new_name: &str,
        email: &str,
        user_id: i32,
    ) -> Result<(), AppError> {
        rename_entry(
            self.db(),
            &self.repos,
            repo_id,
            path,
            new_name,
            email,
            user_id,
            false,
            self.indexer.as_ref(),
            &self.scheduler,
        )
        .await?;

        Ok(())
    }

    pub async fn move_file(
        &self,
        repo_id: &str,
        path: &str,
        dst_dir: &str,
        email: &str,
        user_id: i32,
    ) -> Result<(), AppError> {
        let _new_path = move_entry(
            self.db(),
            &self.repos,
            repo_id,
            path,
            dst_dir,
            email,
            user_id,
            false,
            self.indexer.as_ref(),
            &self.scheduler,
        )
        .await?;

        Ok(())
    }

    pub async fn file_detail(
        &self,
        repo_id: &str,
        path: &str,
        user_id: i32,
    ) -> Result<serde_json::Value, AppError> {
        let head_root_id = crate::fs::core::repo_head(&self.repos, repo_id)
            .await?
            .require_root()?;

        let parent_path = parent_path_from(path);
        let file_name = basename(path);

        let parent_fs_id =
            crate::fs::core::resolve_dir_fs_id(&self.repos, repo_id, &head_root_id, parent_path)
                .await
                .map_err(|e| {
                    crate::service::fs::resolve_parent_error(e, "resolve parent failed")
                })?;
        let parent_data = crate::fs::core::read_fs_dir_data(&self.repos, repo_id, &parent_fs_id)
            .await
            .map_err(|e| AppError::Internal(format!("read parent failed: {e}")))?;
        let entry = parent_data
            .dirents
            .iter()
            .find(|e| e.name == file_name)
            .ok_or_else(|| AppError::NotFound("file not found".into()))?;

        // The dirent's mode tells the type, so the separate resolve_fs_id + fs_object read is
        // unnecessary.
        if entry.mode & S_IFDIR != 0 {
            return Err(AppError::BadRequest(
                "path is a directory, not a file".into(),
            ));
        }
        let file_fs_id = entry.id.clone();

        // The dirent stores the modifier as written by the writer (AuthUser.email), so the
        // value is already the canonical address; a user lookup cannot improve it.
        let modifier_email = entry.modifier.clone();

        // Read access is guaranteed by the handler; `permission` distinguishes write from read-only
        // (matching seahub's FileDetailView).
        let permission = if crate::service::permission::check_repo_write_permission(
            self.repos.member.as_ref(),
            repo_id,
            user_id,
        )
        .await
        .is_ok()
        {
            "rw"
        } else {
            "r"
        };

        let starred = self
            .repos
            .starred
            .find_by_user_repo_and_path(user_id, repo_id, path)
            .await?
            .is_some();

        // Absolute avatar URL (seahub returns a full URL via api_avatar_url).
        let origin = self.config.get().server.site_url_origin();
        let last_modifier_avatar = format!(
            "{}{}",
            origin,
            crate::service::user::primary_avatar_url(&modifier_email, 72)
        );

        Ok(serde_json::json!({
            "id": file_fs_id,
            "type": "file",
            "name": entry.name,
            "permission": permission,
            "mtime": entry.mtime,
            "size": entry.size,
            "last_modified": timestamp_rfc3339(entry.mtime),
            "last_modifier_name": entry.modifier,
            "last_modifier_email": modifier_email,
            "last_modifier_contact_email": modifier_email,
            "last_modifier_avatar": last_modifier_avatar,
            "starred": starred,
            "comment_total": 0,
            "can_edit": permission == "rw",
        }))
    }

    /// Find a lock row by its canonical path or by the legacy `/`-prefixed
    /// form written by older versions or by the other protocol surface.
    ///
    /// Upgrade compatibility: see `docs/dev/upgrade-compatibility.md`.
    async fn find_lock(
        &self,
        repo_id: &str,
        path: &str,
    ) -> Result<Option<infra::entity::locked_file::Model>, AppError> {
        if let Some(record) = self
            .repos
            .locked_file
            .find_by_repo_and_path(repo_id, path)
            .await?
        {
            return Ok(Some(record));
        }
        self.repos
            .locked_file
            .find_by_repo_and_path(repo_id, &format!("/{path}"))
            .await
    }

    /// Remove both the canonical and the legacy leading-slash row, so a file
    /// locked before paths were normalized is actually released.
    async fn delete_lock(&self, repo_id: &str, path: &str) -> Result<(), AppError> {
        self.repos
            .locked_file
            .delete_by_repo_and_path(repo_id, path)
            .await?;
        self.repos
            .locked_file
            .delete_by_repo_and_path(repo_id, &format!("/{path}"))
            .await?;
        Ok(())
    }

    /// A lock must name an entry that exists in the library's current HEAD.
    ///
    /// A lock on a missing path does not protect anything, is swept by the next
    /// commit, and shows up on clients as a lock on a file they cannot open;
    /// answer 404 up front instead of creating it.
    async fn ensure_lock_target_exists(&self, repo_id: &str, path: &str) -> Result<(), AppError> {
        let head = crate::fs::core::repo_head(&self.repos, repo_id).await?;
        if head.head_commit_id.is_none() {
            return Err(AppError::NotFound(format!("path not found: {path}")));
        }
        crate::fs::core::resolve_fs_id(&self.repos, repo_id, &head.root_id, path)
            .await
            .map_err(|e| match e {
                AppError::NotFound(_) => AppError::NotFound(format!("path not found: {path}")),
                other => other,
            })?;
        Ok(())
    }

    /// Lock or unlock a file through the REST surface.
    ///
    /// Privileges follow the sync protocol: a lock belongs to its creator, a
    /// second user cannot re-lock (403 `Locked`, the same body the sync client
    /// parses) or unlock (403) a file someone else holds, and the owner's own
    /// repeated lock/unlock is idempotent.
    ///
    /// The handler has already resolved the caller through `RepoPathWrite`, so
    /// it passes the identity in rather than making the service look it up by
    /// email again.
    pub async fn lock_file(
        &self,
        repo_id: &str,
        path: &str,
        operation: &str,
        user_id: i32,
        email: &str,
    ) -> Result<(), AppError> {
        // The REST surface takes an absolute repo path (`/dir/file`); the lock
        // table, the sync tree walk and the clients' indexes use `dir/file`.
        let path = crate::fs::core::canonical_lock_path(path)?;

        match operation {
            "lock" => {
                self.ensure_lock_target_exists(repo_id, &path).await?;

                // Name the row's actual owner in the event: only the owner can
                // reach the notification below, so that is the caller.
                match self.find_lock(repo_id, &path).await? {
                    None => {
                        self.repos
                            .locked_file
                            .create(
                                repo_id,
                                &path,
                                user_id,
                                chrono::Utc::now().timestamp(),
                                email,
                            )
                            .await?;
                    }
                    Some(record) if record.user_id != user_id => {
                        // Never hand another user's lock to the caller.
                        return Err(AppError::Locked(path));
                    }
                    // Migrate a legacy absolute row to the canonical key while
                    // keeping its original owner (the caller).
                    Some(record) if record.path != path => {
                        self.repos
                            .locked_file
                            .delete_by_repo_and_path(repo_id, &record.path)
                            .await?;
                        self.repos
                            .locked_file
                            .create(
                                repo_id,
                                &path,
                                record.user_id,
                                record.locked_at,
                                &record.lock_owner_name,
                            )
                            .await?;
                    }
                    // Same owner, canonical row: idempotent.
                    Some(_) => {}
                }

                if let Some(mgr) = &self.notification_manager {
                    let event = FileLockEvent {
                        repo_id: repo_id.to_string(),
                        path: path.clone(),
                        change_event: "locked".to_string(),
                        lock_user: email.to_string(),
                    };
                    mgr.notify(event).await;
                }
            }
            "unlock" => {
                // Only the owner may release a lock; a missing row means the
                // file is already unlocked, which is the caller's goal too.
                match self.find_lock(repo_id, &path).await? {
                    Some(record) if record.user_id != user_id => {
                        return Err(AppError::Forbidden);
                    }
                    Some(_) => self.delete_lock(repo_id, &path).await?,
                    None => {}
                }

                if let Some(mgr) = &self.notification_manager {
                    let event = FileLockEvent {
                        repo_id: repo_id.to_string(),
                        path: path.clone(),
                        change_event: "unlocked".to_string(),
                        lock_user: email.to_string(),
                    };
                    mgr.notify(event).await;
                }
            }
            _ => {
                return Err(AppError::BadRequest(format!(
                    "unknown operation: {operation}"
                )));
            }
        }

        // Sync clients invalidate their cached lock list from this timestamp;
        // the sync protocol already updates it, so the REST surface must too.
        crate::fs::core::upsert_lock_timestamp(self.db.as_ref(), repo_id).await?;

        Ok(())
    }

    /// Lock a file via the sync protocol (includes lock timestamp update).
    pub async fn lock_file_sync(
        &self,
        repo_id: &str,
        path: &str,
        user_id: i32,
    ) -> Result<(), AppError> {
        let path = crate::fs::core::canonical_lock_path(path)?;
        self.ensure_lock_target_exists(repo_id, &path).await?;
        let now = chrono::Utc::now().timestamp();

        match self.find_lock(repo_id, &path).await? {
            Some(record) if record.user_id != user_id => {
                // A lock is exclusive: a different user must unlock first (or
                // the owner must be edited through the REST endpoint).
                return Err(AppError::Locked(path));
            }
            Some(record) if record.path == path => {
                self.repos
                    .locked_file
                    .update_locked_file_owner(record.id, user_id, now)
                    .await?;
            }
            // Migrate a legacy absolute row to the canonical key. The sync
            // protocol hands the lock to the caller, as a re-lock always did.
            Some(record) => {
                self.repos
                    .locked_file
                    .delete_by_repo_and_path(repo_id, &record.path)
                    .await?;
                self.repos
                    .locked_file
                    .create(repo_id, &path, user_id, now, "")
                    .await?;
            }
            None => {
                self.repos
                    .locked_file
                    .create(repo_id, &path, user_id, now, "")
                    .await?;
            }
        }

        crate::fs::core::upsert_lock_timestamp(self.db.as_ref(), repo_id).await?;
        self.notify_file_lock(repo_id, &path, "locked", user_id)
            .await;
        Ok(())
    }

    /// Unlock a file via the sync protocol (includes lock timestamp update).
    ///
    /// Only the lock owner may unlock it; unlocking an already-unlocked file is
    /// a no-op so a retried request stays successful.
    pub async fn unlock_file_sync(
        &self,
        repo_id: &str,
        path: &str,
        user_id: i32,
    ) -> Result<(), AppError> {
        let path = crate::fs::core::canonical_lock_path(path)?;
        match self.find_lock(repo_id, &path).await? {
            Some(record) if record.user_id != user_id => return Err(AppError::Forbidden),
            Some(_) => {
                self.delete_lock(repo_id, &path).await?;
                crate::fs::core::upsert_lock_timestamp(self.db.as_ref(), repo_id).await?;
                self.notify_file_lock(repo_id, &path, "unlocked", user_id)
                    .await;
            }
            None => {}
        }
        Ok(())
    }

    async fn notify_file_lock(&self, repo_id: &str, path: &str, change_event: &str, user_id: i32) {
        if let Some(mgr) = &self.notification_manager
            && let Ok(Some(user)) = self.repos.user.find_by_id(user_id).await
        {
            let event = FileLockEvent {
                repo_id: repo_id.to_string(),
                path: path.to_string(),
                change_event: change_event.to_string(),
                lock_user: user.email,
            };
            mgr.notify(event).await;
        }
    }

    /// Batch query locked files for a single repo + token pair.
    pub async fn get_locked_files_for_repo(
        &self,
        repo_id: &str,
        token: &str,
    ) -> Result<(Vec<(String, i32)>, i64), AppError> {
        // The token arrives in the request body, so this path never sees `SyncAuth`; apply the same
        // rules (repo binding, expiry, active user) instead of merely checking that a row exists.
        let token_valid =
            crate::service::auth::token::verify_body_sync_token(&self.repos, repo_id, token)
                .await?;
        let token_user_id = if token_valid {
            self.repos
                .sync_token
                .find_by_token_and_repo(token, repo_id)
                .await?
                .map(|t| t.user_id)
        } else {
            None
        };

        // The token proves it was issued for this repo, not that its owner is still a member:
        // someone removed while the token was still valid (up to a year) would keep reading the
        // library's locked-file paths. This path never sees `SyncAuth`, so it re-checks membership.
        if let Some(user_id) = token_user_id {
            crate::service::permission::check_repo_read_permission(
                self.repos.member.as_ref(),
                repo_id,
                user_id,
            )
            .await?;
        }

        let lock_ts = if token_valid {
            self.repos
                .file_lock_timestamp
                .find_by_repo(repo_id)
                .await?
                .map(|t| t.update_time)
                .unwrap_or(0)
        } else {
            0
        };

        let files = if token_valid {
            let locked = self.repos.locked_file.find_by_repo(repo_id).await?;
            // Report one entry per canonical path: a legacy absolute row and a
            // canonical row address the same file, and "locked by someone
            // else" must win when both exist so a client never mistakes a
            // shared lock for its own.
            let mut by_path: std::collections::BTreeMap<String, i32> =
                std::collections::BTreeMap::new();
            for entry in locked {
                let path = entry.path.trim_start_matches('/');
                if path.is_empty() {
                    continue;
                }
                let mine = token_user_id == Some(entry.user_id);
                let by_me = by_path.entry(path.to_string()).or_insert(1);
                if !mine {
                    *by_me = 0;
                }
            }
            by_path.into_iter().collect()
        } else {
            vec![]
        };

        Ok((files, lock_ts))
    }

    /// Create an empty file (v21 API).
    pub async fn create_empty_file(
        &self,
        repo_id: &str,
        path: &str,
        email: &str,
        user_id: i32,
    ) -> Result<(String, i64), AppError> {
        let db = self.db();
        let (parent_path, file_name) = infra::common::util::parent_and_name(path);

        if file_name.is_empty() {
            return Err(AppError::BadRequest("invalid path".into()));
        }

        let mtime = chrono::Utc::now().timestamp();

        let file_fs_data = FsFileData {
            block_ids: vec![],
            size: 0,
            obj_type: 1,
            version: 1,
        };
        let file_fs_id = crate::fs::core::store_fs_file_object(db, repo_id, &file_fs_data).await?;

        let head = crate::fs::core::repo_head(&self.repos, repo_id).await?;
        let base_root_id = head.root_id.clone();

        let parent_fs_id = if parent_path == "/" {
            if head.head_commit_id.is_some() {
                head.root_id.clone()
            } else {
                let empty_dir = FsDirData {
                    dirents: vec![],
                    obj_type: SEAF_METADATA_TYPE_DIR,
                    version: 1,
                };
                crate::fs::core::store_fs_dir_object(db, repo_id, &empty_dir).await?
            }
        } else {
            crate::fs::core::resolve_dir_fs_id(&self.repos, repo_id, &head.root_id, parent_path)
                .await
                .map_err(|e| crate::service::fs::resolve_parent_error(e, "resolve parent failed"))?
        };

        let email_clone = email.to_string();
        let file_name_clone = file_name.to_string();
        FileOps::update_dir_tree_and_commit(
            db,
            &self.repos,
            repo_id,
            &base_root_id,
            parent_path,
            &parent_fs_id,
            email,
            &format!("Created empty file {file_name}"),
            crate::fs::core::file_ops::EMPTY_ANCESTOR_CHAIN,
            |dirents| {
                if !dirents.iter().any(|d| d.name == file_name_clone) {
                    dirents.push(DirEntryData {
                        id: file_fs_id.clone(),
                        mode: S_IFREG,
                        modifier: email_clone.clone(),
                        mtime,
                        name: file_name_clone.clone(),
                        size: 0,
                    });
                }
                Ok(())
            },
        )
        .await?;

        activity_log::log_activity(
            db, repo_id, "create", "file", path, user_id, None, None, None, None, None,
        )
        .await;

        Ok((file_fs_id, mtime))
    }

    /// Check uploaded bytes for resumable upload: count how many of the client-supplied block ids
    /// already exist **in this repository**. Scoping the lookup to the repo is what keeps the
    /// endpoint from being a cross-library existence oracle.
    pub async fn check_uploaded_bytes(&self, repo_id: &str, blockids: Option<&str>) -> i64 {
        let Some(blockids_str) = blockids else {
            return 0;
        };
        let ids: Vec<String> = blockids_str
            .split(',')
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty())
            .collect();
        use futures::StreamExt;
        let present: Vec<bool> = futures::stream::iter(ids)
            .map(|bid| {
                let store = self.block_store.clone();
                async move { store.has_block(repo_id, &bid).await }
            })
            .buffered(16)
            .collect()
            .await;
        present.into_iter().filter(|&ok| ok).count() as i64
    }
}
