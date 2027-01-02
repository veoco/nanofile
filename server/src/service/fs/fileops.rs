use std::sync::Arc;

use sea_orm::DatabaseConnection;

use crate::fs::core::file_ops::FileOps;
use crate::fs::core::quota::QuotaGuard;
use crate::repository::Repositories;
use crate::repository::activity_log;
use crate::service::index::{IndexMode, IndexScheduler, IndexTarget};
use base::common::DirEntryData;
use base::error::AppError;
use infra::common::util::{generate_unique_filename, join_path};
use infra::serialization::S_IFDIR;
use infra::settings::RuntimeConfig;

pub fn parse_file_names(s: &str) -> Vec<String> {
    if s.is_empty() {
        return vec![];
    }
    s.split(':')
        .filter(|n| !n.is_empty())
        .map(|n| n.to_string())
        .collect()
}

/// Called once the operation's commit is durable, before the bookkeeping that
/// follows it. The async task uses it to record that a later timeout or
/// generation boundary cannot undo the change.
pub type CommitHook = Arc<dyn Fn() + Send + Sync>;

pub struct FileOpsService {
    db: Arc<DatabaseConnection>,
    repos: Arc<Repositories>,
    indexer: Option<crate::indexer::TextIndexer>,
    /// Where a copy or move submits the index work it implies.
    scheduler: IndexScheduler,
    config: RuntimeConfig,
    /// `None` for the request path: only a background run has supervision whose
    /// verdict would need the commit point.
    commit_hook: Option<CommitHook>,
}

impl FileOpsService {
    pub fn new(
        db: Arc<DatabaseConnection>,
        repos: Arc<Repositories>,
        indexer: Option<crate::indexer::TextIndexer>,
        scheduler: IndexScheduler,
        config: RuntimeConfig,
    ) -> Self {
        Self {
            db,
            repos,
            indexer,
            scheduler,
            config,
            commit_hook: None,
        }
    }

    /// Notify `hook` once a copy or move has committed its tree update.
    pub fn with_commit_hook(mut self, hook: CommitHook) -> Self {
        self.commit_hook = Some(hook);
        self
    }

    /// Move or copy one entry for the WebDAV surface in a single commit.
    ///
    /// Returns `true` when an existing destination was replaced. See
    /// [`crate::service::fs::transfer`] for the atomicity and lock rules.
    #[allow(clippy::too_many_arguments)]
    pub async fn transfer_entry(
        &self,
        repo_id: &str,
        src_path: &str,
        dst_path: &str,
        is_move: bool,
        overwrite: bool,
        email: &str,
        user_id: i32,
    ) -> Result<bool, AppError> {
        let thumbnail_dir = self.config.get().storage.thumbnail_dir.clone();
        let ctx = crate::service::fs::transfer::TransferContext {
            db: self.db(),
            repos: &self.repos,
            indexer: self.indexer.as_ref(),
            scheduler: &self.scheduler,
            default_quota: self.config.get().storage.default_user_quota_bytes,
            thumbnail_dir: Some(thumbnail_dir.as_path()),
        };
        crate::service::fs::transfer::transfer_entry(
            &ctx,
            &crate::service::fs::transfer::TransferRequest {
                repo_id,
                src_path,
                dst_path,
                is_move,
                overwrite,
                email,
                user_id,
            },
        )
        .await
    }

    fn committed(&self) {
        if let Some(hook) = &self.commit_hook {
            hook();
        }
    }

    fn db(&self) -> &DatabaseConnection {
        self.db.as_ref()
    }

    /// Batch delete files/directories from a parent directory.
    pub async fn batch_delete(
        &self,
        repo_id: &str,
        parent_dir: &str,
        file_names: &[String],
        email: &str,
        user_id: i32,
    ) -> Result<(), AppError> {
        if file_names.is_empty() {
            return Ok(());
        }

        // A repeated name must not subtract its bytes twice (nor add two trash
        // rows for the same deletion).
        let mut names = file_names.to_vec();
        names.sort();
        names.dedup();

        let thumbnail_dir = self.config.get().storage.thumbnail_dir.clone();
        crate::service::fs::delete::delete_entries(
            &crate::service::fs::delete::DeleteDeps {
                db: self.db(),
                repos: &self.repos,
                indexer: self.indexer.as_ref(),
                default_quota: self.config.get().storage.default_user_quota_bytes,
                thumbnail_dir: thumbnail_dir.as_path(),
            },
            crate::service::fs::delete::DeleteRequest {
                repo_id,
                parent_dir,
                names: &names,
                email,
                user_id,
                description: format!("Deleted {} items", names.len()),
                parent_policy: crate::service::fs::delete::ParentPolicy::NotFound,
                entry_policy: crate::service::fs::delete::EntryPolicy::Ok,
                trash: crate::service::fs::delete::TrashMode::Batch,
                activity_detail: true,
            },
        )
        .await
    }

    /// Batch copy files/directories within the same repo; returns the
    /// `(obj_name, parent_dir, repo_id)` results.
    pub async fn batch_copy(
        &self,
        repo_id: &str,
        src_parent_dir: &str,
        dst_dir: &str,
        file_names: &[String],
        email: &str,
        user_id: i32,
    ) -> Result<Vec<BatchOpResult>, AppError> {
        if file_names.is_empty() {
            return Ok(Vec::new());
        }

        let db = self.db();
        // Capture the base before resolving either side; see batch_delete.
        let base_root_id = crate::fs::core::repo_head(&self.repos, repo_id)
            .await?
            .require_root()?;

        // Resolve the source parent dir; its chain is unused, the destination
        // tree update below carries the ancestor chain.
        let (src_parent_fs_id, _) =
            FileOps::resolve_fs_id_chain(&self.repos, repo_id, src_parent_dir).await?;

        let src_parent_data =
            crate::fs::core::read_fs_dir_data(&self.repos, repo_id, &src_parent_fs_id)
                .await
                .map_err(|e| AppError::Internal(format!("read source dir failed: {e}")))?;

        let mut new_entries: Vec<DirEntryData> = Vec::new();
        let now = chrono::Utc::now().timestamp();

        for name in file_names {
            let entry = src_parent_data
                .dirents
                .iter()
                .find(|d| d.name == *name)
                .ok_or_else(|| AppError::NotFound(format!("source file not found: {name}")))?;

            new_entries.push(DirEntryData {
                id: entry.id.clone(),
                mode: entry.mode,
                modifier: email.to_string(),
                mtime: now,
                name: entry.name.clone(),
                size: entry.size,
            });
        }

        let (dst_parent_fs_id, dst_ancestor_chain) =
            FileOps::resolve_fs_id_chain(&self.repos, repo_id, dst_dir).await?;

        // Reject copying a directory into its own subtree: the copy is a
        // reference copy (the new entry points at the source's fs_id), so
        // `/a` -> `/a/b` would create a cycle every tree walk recurses through
        // forever. WebDAV's COPY rejects this; the REST/sync paths did not.
        for entry in &new_entries {
            if entry.mode & S_IFDIR == 0 {
                continue;
            }
            let copied_dir_path = join_path(src_parent_dir, &entry.name);
            if crate::domain::fs::is_self_or_subpath(&copied_dir_path, dst_dir) {
                return Err(AppError::BadRequest(format!(
                    "cannot copy directory \"{}\" into itself",
                    entry.name
                )));
            }
        }

        // The destination is read again inside the commit's write lock: a name
        // can be taken between this read and the commit, and the names the
        // activity log and the index see must be the ones the tree got.
        let mut results: Vec<BatchOpResult> = Vec::new();
        let mut entries_to_add: Vec<DirEntryData> = Vec::new();

        // A directory dirent carries `size = 0`; the copied subtree's logical
        // size is what the copy must add to the library. Summing `entry.size`
        // alone made directory copies free and let a copy/delete cycle reset the
        // account's usage while the original data stayed on disk.
        let mut total_copied: i64 = 0;
        for entry in &new_entries {
            if entry.mode & S_IFDIR != 0 {
                total_copied +=
                    crate::fs::core::compute_tree_size(&self.repos, repo_id, &entry.id).await?;
            } else {
                total_copied += entry.size;
            }
        }

        let description = if new_entries.len() == 1 {
            format!("Added \"{}\"", new_entries[0].name)
        } else {
            format!(
                "Added \"{}\" and {} more files",
                new_entries[0].name,
                new_entries.len() - 1
            )
        };

        let quota = QuotaGuard::begin(
            &self.repos,
            repo_id,
            self.config.get().storage.default_user_quota_bytes,
        )
        .await?;
        let new_root = FileOps::update_dir_tree_and_commit_sized(
            db,
            &self.repos,
            repo_id,
            &base_root_id,
            dst_dir,
            &dst_parent_fs_id,
            email,
            &description,
            &dst_ancestor_chain,
            |dirents| {
                for entry in &new_entries {
                    let obj_name = if dirents.iter().any(|d| d.name == entry.name) {
                        generate_unique_filename(dirents, &entry.name)
                    } else {
                        entry.name.clone()
                    };
                    let added = DirEntryData {
                        name: obj_name.clone(),
                        ..entry.clone()
                    };
                    dirents.push(added.clone());
                    results.push(BatchOpResult {
                        repo_id: repo_id.to_string(),
                        parent_dir: dst_dir.to_string(),
                        obj_name,
                    });
                    entries_to_add.push(added);
                }
                Ok(())
            },
            total_copied,
            quota.scope(),
            quota.default_quota(),
        )
        .await?;
        // The tree and HEAD are durable here; everything after this point is
        // bookkeeping that a timeout may interrupt without undoing the copy.
        self.committed();
        drop(quota);

        for entry in &entries_to_add {
            let fp = join_path(dst_dir, &entry.name);
            let obj_type = if entry.mode & S_IFDIR != 0 {
                "dir"
            } else {
                "file"
            };
            activity_log::log_activity(
                db,
                repo_id,
                "create",
                obj_type,
                &fp,
                user_id,
                None,
                Some(entry.size),
                Some(entry.id.as_str()),
                None,
                None,
            )
            .await;
        }

        // Copied entries share the source's fs objects, so the new paths carry
        // the same content identity; reading it back is the index job's business.
        // A directory stands for every file under it and the batch only named
        // the directory itself, so its subtree is scheduled explicitly: a single
        // target for the directory resolves to "not a file" and indexes nothing.
        if self.scheduler.is_enabled() {
            let mut targets = Vec::new();
            for entry in &entries_to_add {
                let copied_path = join_path(dst_dir, &entry.name);
                if entry.mode & S_IFDIR != 0 {
                    if let Err(e) = crate::service::fs::index_sync::reindex_dir_change(
                        &self.repos,
                        self.indexer.as_ref(),
                        &self.scheduler,
                        repo_id,
                        None,
                        Some(&copied_path),
                        None,
                        &new_root,
                    )
                    .await
                    {
                        tracing::warn!("failed to index the copied directory {copied_path}: {e}");
                    }
                } else {
                    targets.push(IndexTarget::new(copied_path, Some(entry.id.clone())));
                }
            }
            if !targets.is_empty() {
                self.scheduler
                    .schedule(repo_id, targets, "copy", IndexMode::Explicit)
                    .await;
            }
        }

        Ok(results)
    }

    /// Batch move files/directories within the same repo.
    ///
    /// Both tree mutations run under one repo lock and produce one commit;
    /// returns the batch results.
    pub async fn batch_move(
        &self,
        repo_id: &str,
        src_parent_dir: &str,
        dst_dir: &str,
        file_names: &[String],
        email: &str,
        user_id: i32,
    ) -> Result<Vec<BatchOpResult>, AppError> {
        if file_names.is_empty() {
            return Ok(Vec::new());
        }

        let db = self.db();

        // One lock across both phases and the commit: taking it per phase let a
        // concurrent writer advance HEAD between the removal and the re-add, and
        // the then-unchecked commit dropped that writer's change.
        let lock = crate::fs::core::file_ops::acquire_repo_lock(repo_id).await;

        // The HEAD root the source and destination are resolved against. The
        // commit re-checks it, so a concurrent writer is reported instead of
        // reverted.
        let base_root_id = crate::fs::core::repo_head(&self.repos, repo_id)
            .await?
            .require_root()?;

        // Resolve the source parent dir and its ancestor chain once, so the
        // step-1 tree update walks ancestors in O(d).
        let (src_parent_fs_id, src_ancestor_chain) =
            FileOps::resolve_fs_id_chain(&self.repos, repo_id, src_parent_dir).await?;

        let src_parent_data =
            crate::fs::core::read_fs_dir_data(&self.repos, repo_id, &src_parent_fs_id)
                .await
                .map_err(|e| AppError::Internal(format!("read source dir failed: {e}")))?;

        let mut entries_to_move: Vec<DirEntryData> = Vec::new();
        let now = chrono::Utc::now().timestamp();

        for name in file_names {
            let entry = src_parent_data
                .dirents
                .iter()
                .find(|d| d.name == *name)
                .ok_or_else(|| AppError::NotFound(format!("source file not found: {name}")))?;

            entries_to_move.push(DirEntryData {
                id: entry.id.clone(),
                mode: entry.mode,
                modifier: email.to_string(),
                mtime: now,
                name: entry.name.clone(),
                size: entry.size,
            });
        }

        // Reject destinations that remove-then-add would destroy before phase 2:
        //
        // * `dst_dir == src_parent_dir`: a no-op that only invites conflict
        //   renaming; report it instead of silently rewriting names.
        // * a moved directory's own subtree: phase 1 commits the removal, so the
        //   destination no longer resolves in phase 2 — the subtree would vanish
        //   from HEAD with no trash entry and a 500 to the client (WebDAV guards
        //   this; the REST/sync paths did not).
        if dst_dir == src_parent_dir {
            return Err(AppError::BadRequest(
                "cannot move items into their current directory".into(),
            ));
        }
        for entry in &entries_to_move {
            if entry.mode & S_IFDIR == 0 {
                continue;
            }
            let moved_dir_path = join_path(src_parent_dir, &entry.name);
            if crate::domain::fs::is_self_or_subpath(&moved_dir_path, dst_dir) {
                return Err(AppError::BadRequest(format!(
                    "cannot move directory \"{}\" into itself",
                    entry.name
                )));
            }
        }

        // Pre-validate the destination exists before mutating the source tree.
        let _ = FileOps::resolve_fs_id_chain(&self.repos, repo_id, dst_dir).await?;

        // Both tree mutations are stored without committing, then one commit moves
        // HEAD. Committing the removal first lost every moved entry whenever the
        // destination update failed (CAS conflict, database error), and a move
        // writes no trash entry to recover from.
        let src_names_for_closure: std::collections::HashSet<&str> =
            entries_to_move.iter().map(|e| e.name.as_str()).collect();

        let intermediate_root = FileOps::update_dir_tree_no_commit_locked(
            db,
            &self.repos,
            repo_id,
            src_parent_dir,
            &src_parent_fs_id,
            &src_ancestor_chain,
            None,
            |dirents| {
                dirents.retain(|d| !src_names_for_closure.contains(d.name.as_str()));
                Ok(())
            },
        )
        .await?;

        let remove_desc = if entries_to_move.len() == 1 {
            format!("Moved \"{}\"", entries_to_move[0].name)
        } else {
            format!(
                "Moved \"{}\" and {} more items",
                entries_to_move[0].name,
                entries_to_move.len() - 1
            )
        };

        // Step 2: add the entries to the destination. Resolve it in the uncommitted
        // tree: a destination that is an ancestor of the source directory was just
        // rewritten by step 1, and HEAD still points at the pre-removal tree.
        let (new_dst_fs_id, dst_ancestor_chain) = FileOps::resolve_fs_id_chain_from_root(
            &self.repos,
            repo_id,
            &intermediate_root,
            dst_dir,
        )
        .await?;

        let new_dst_data = crate::fs::core::read_fs_dir_data(&self.repos, repo_id, &new_dst_fs_id)
            .await
            .map_err(|e| AppError::Internal(format!("read dest dir failed: {e}")))?;

        // Plan the final names against the destination plus the entries planned
        // before them, so the response and the tree agree even when one batch holds
        // two names that both collide with an existing entry.
        let mut planned_dirents = new_dst_data.dirents;
        let mut results: Vec<BatchOpResult> = Vec::new();
        let mut entries_to_add: Vec<DirEntryData> = Vec::new();

        for entry in &entries_to_move {
            let obj_name = if planned_dirents.iter().any(|d| d.name == entry.name) {
                generate_unique_filename(&planned_dirents, &entry.name)
            } else {
                entry.name.clone()
            };

            results.push(BatchOpResult {
                repo_id: repo_id.to_string(),
                parent_dir: dst_dir.to_string(),
                obj_name: obj_name.clone(),
            });

            let added = DirEntryData {
                name: obj_name,
                ..entry.clone()
            };
            planned_dirents.push(added.clone());
            entries_to_add.push(added);
        }

        let new_root = FileOps::update_dir_tree_no_commit_locked(
            db,
            &self.repos,
            repo_id,
            dst_dir,
            &new_dst_fs_id,
            &dst_ancestor_chain,
            Some(&intermediate_root),
            |dirents| {
                dirents.extend(entries_to_add.iter().cloned());
                Ok(())
            },
        )
        .await?;

        FileOps::create_commit_checked(
            &self.repos,
            repo_id,
            &base_root_id,
            &new_root,
            email,
            &remove_desc,
        )
        .await?;
        // See `batch_copy`: the move is durable, the index cleanup below is not.
        self.committed();
        drop(lock);

        for (source, added) in entries_to_move.iter().zip(&entries_to_add) {
            let old_fp = join_path(src_parent_dir, &source.name);
            let new_fp = join_path(dst_dir, &added.name);
            let obj_type = if added.mode & S_IFDIR != 0 {
                "dir"
            } else {
                "file"
            };
            activity_log::log_activity(
                db,
                repo_id,
                "move",
                obj_type,
                &new_fp,
                user_id,
                Some(&old_fp),
                Some(added.size),
                Some(added.id.as_str()),
                None,
                None,
            )
            .await;
        }

        // The index is keyed by path, so a move is a rename there too: move the
        // documents instead of deleting and re-extracting them. That keeps a
        // hand-pinned text and the failed-document cooldown, and a batch of
        // unchanged files costs no block read. Whatever the move cannot find is
        // left to the scheduled batch, which runs in backfill mode so it only
        // fills the gaps. A moved directory stands for its whole subtree, which
        // the per-file list never names, so it takes the subtree pass.
        if self.scheduler.is_enabled() {
            let mut document_moves: Vec<(String, String)> = Vec::new();
            let mut scheduled: Vec<IndexTarget> = Vec::new();
            for (source, added) in entries_to_move.iter().zip(&entries_to_add) {
                let old_fp = join_path(src_parent_dir, &source.name);
                let new_fp = join_path(dst_dir, &added.name);
                if added.mode & S_IFDIR != 0 {
                    if let Err(e) = crate::service::fs::index_sync::reindex_dir_change(
                        &self.repos,
                        self.indexer.as_ref(),
                        &self.scheduler,
                        repo_id,
                        Some(&old_fp),
                        Some(&new_fp),
                        Some(&base_root_id),
                        &new_root,
                    )
                    .await
                    {
                        tracing::warn!("Failed to move directory index on batch move: {e}");
                    }
                } else {
                    document_moves.push((old_fp, new_fp.clone()));
                    scheduled.push(IndexTarget::new(new_fp, Some(added.id.clone())));
                }
            }
            if let Some(indexer) = &self.indexer
                && !document_moves.is_empty()
                && let Err(e) = indexer.move_paths(repo_id, &document_moves).await
            {
                tracing::warn!("Failed to move index entries on batch move: {e}");
            }
            if !scheduled.is_empty() {
                self.scheduler
                    .schedule(repo_id, scheduled, "move", IndexMode::Backfill)
                    .await;
            }
        }

        // Path-keyed stars, tags, face rows, metadata and thumbnail caches
        // follow the move, exactly as they do for a single rename/move.
        let attachment_moves: Vec<(String, String)> = entries_to_move
            .iter()
            .zip(&entries_to_add)
            .map(|(source, added)| {
                (
                    join_path(src_parent_dir, &source.name),
                    join_path(dst_dir, &added.name),
                )
            })
            .collect();
        let thumbnail_dir = self.config.get().storage.thumbnail_dir.clone();
        crate::service::fs::path_attachments::move_paths(
            db,
            repo_id,
            &attachment_moves,
            Some(thumbnail_dir.as_path()),
        )
        .await;

        Ok(results)
    }
}

/// Result of a batch copy/move operation.
#[derive(Clone)]
pub struct BatchOpResult {
    pub repo_id: String,
    pub parent_dir: String,
    pub obj_name: String,
}
