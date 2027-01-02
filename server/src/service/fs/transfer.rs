//! Atomic WebDAV MOVE/COPY between entries in one library.
//!
//! The WebDAV surface used to delete an existing destination first and only then
//! move or copy the source. A source-side failure (missing source, lock, commit
//! conflict) left the destination gone, and a destination that was an ancestor
//! of the source took the source with it. Both are replaced here by one service
//! operation whose whole tree change lands in a single commit: preconditions are
//! checked under the repository lock before anything is written, and a failed
//! commit leaves HEAD exactly where it was.

use sea_orm::DatabaseConnection;

use crate::fs::core::file_ops::FileOps;
use crate::fs::core::quota::QuotaGuard;
use crate::repository::Repositories;
use crate::repository::activity_log;
use crate::service::fs::file::update_index_on_path_change;
use crate::service::index::{IndexMode, IndexScheduler, IndexTarget};
use base::common::DirEntryData;
use base::error::AppError;
use infra::common::util::{basename, parent_path_from};
use infra::serialization::S_IFDIR;

/// Whether `ancestor` is a strict ancestor directory of `path`.
pub(crate) fn is_strict_ancestor(ancestor: &str, path: &str) -> bool {
    if ancestor == "/" {
        path != "/" && path.starts_with('/')
    } else {
        path.len() > ancestor.len()
            && path.starts_with(ancestor)
            && path.as_bytes().get(ancestor.len()) == Some(&b'/')
    }
}

pub(crate) struct TransferContext<'a> {
    pub db: &'a DatabaseConnection,
    pub repos: &'a Repositories,
    pub indexer: Option<&'a crate::indexer::TextIndexer>,
    pub scheduler: &'a IndexScheduler,
    pub default_quota: u64,
}

pub(crate) struct TransferRequest<'a> {
    pub repo_id: &'a str,
    pub src_path: &'a str,
    pub dst_path: &'a str,
    pub is_move: bool,
    pub overwrite: bool,
    pub email: &'a str,
    pub user_id: i32,
}

/// Move or copy one entry to `dst_path` in a single commit.
///
/// Returns whether the destination existed before the operation (the WebDAV
/// status is 204 for a replacement, 201 otherwise). An existing destination is
/// replaced only when `overwrite` is set; a target that appears between the
/// handler's precondition check and this call is reported as a conflict.
pub(crate) async fn transfer_entry(
    ctx: &TransferContext<'_>,
    req: &TransferRequest<'_>,
) -> Result<bool, AppError> {
    if req.src_path == "/" || req.dst_path == "/" {
        return Err(AppError::Forbidden);
    }
    if req.dst_path == req.src_path || is_strict_ancestor(req.dst_path, req.src_path) {
        return Err(AppError::Forbidden);
    }

    let src_name = basename(req.src_path).to_string();
    let dst_name = basename(req.dst_path).to_string();
    if src_name.is_empty() || dst_name.is_empty() {
        return Err(AppError::BadRequest("invalid path".into()));
    }
    base::sanitize::validate_filename(&dst_name)
        .map_err(|e| AppError::BadRequest(format!("invalid filename: {e}")))?;

    // Same order as the delete/copy paths: quota first, then the repo lock.
    let quota = QuotaGuard::begin(ctx.repos, req.repo_id, ctx.default_quota).await?;
    let _lock = crate::fs::core::file_ops::acquire_repo_lock(req.repo_id).await;

    let head = crate::fs::core::repo_head(ctx.repos, req.repo_id).await?;
    let base_root = head.root_id.clone();
    if head.head_commit_id.is_none() {
        return Err(AppError::NotFound("source not found".into()));
    }

    let src_parent = parent_path_from(req.src_path).to_string();
    let dst_parent = parent_path_from(req.dst_path).to_string();
    let (src_parent_fs_id, src_chain) =
        FileOps::resolve_fs_id_chain_from_root(ctx.repos, req.repo_id, &base_root, &src_parent)
            .await
            .map_err(|_| AppError::NotFound("source not found".into()))?;
    let src_parent_data =
        crate::fs::core::read_fs_dir_data(ctx.repos, req.repo_id, &src_parent_fs_id).await?;
    let src_entry: DirEntryData = src_parent_data
        .dirents
        .iter()
        .find(|d| d.name == src_name)
        .cloned()
        .ok_or_else(|| AppError::NotFound(format!("source not found: {}", req.src_path)))?;
    let src_is_dir = src_entry.mode & S_IFDIR != 0;
    // Moving/copying a directory into its own subtree would create a cycle.
    if src_is_dir && crate::domain::fs::is_self_or_subpath(req.src_path, req.dst_path) {
        return Err(AppError::Forbidden);
    }

    let (dst_parent_fs_id, dst_chain) = match FileOps::resolve_fs_id_chain_from_root(
        ctx.repos,
        req.repo_id,
        &base_root,
        &dst_parent,
    )
    .await
    {
        Ok(v) => v,
        Err(AppError::NotFound(_)) => {
            return Err(AppError::Conflict("destination directory not found".into()));
        }
        Err(e) => return Err(e),
    };
    // A path component that names a file resolves to that file's fs id; reading
    // it as a directory fails and is reported as a missing destination parent.
    let dst_parent_data =
        crate::fs::core::read_fs_dir_data(ctx.repos, req.repo_id, &dst_parent_fs_id)
            .await
            .map_err(|_| AppError::Conflict("destination directory not found".into()))?;
    let dst_entry = dst_parent_data
        .dirents
        .iter()
        .find(|d| d.name == dst_name)
        .cloned();
    if dst_entry.is_some() && !req.overwrite {
        // A target that appeared after the handler checked `Overwrite: F` is a
        // concurrent change, not a precondition the request started with.
        return Err(AppError::Conflict("destination exists".into()));
    }
    let dst_existed = dst_entry.is_some();
    let dst_is_dir = dst_entry.as_ref().is_some_and(|d| d.mode & S_IFDIR != 0);

    // Locks: a MOVE changes both the source subtree and the destination; a COPY
    // only writes the destination. A lock owned by the caller does not block.
    if crate::fs::core::lock::has_any_lock(ctx.repos, req.repo_id).await? {
        let mut locked_paths = vec![req.dst_path.to_string()];
        if let Some(dst) = &dst_entry
            && dst_is_dir
        {
            let (_, files) = crate::fs::core::compute_tree_size_and_files(
                ctx.repos,
                req.repo_id,
                &dst.id,
                req.dst_path,
            )
            .await?;
            locked_paths.extend(files);
        }
        if req.is_move {
            locked_paths.push(req.src_path.to_string());
            if src_is_dir {
                let (_, files) = crate::fs::core::compute_tree_size_and_files(
                    ctx.repos,
                    req.repo_id,
                    &src_entry.id,
                    req.src_path,
                )
                .await?;
                locked_paths.extend(files);
            }
        }
        crate::fs::core::lock::check_delete_locked_paths(
            ctx.repos,
            req.repo_id,
            &locked_paths,
            req.user_id,
        )
        .await?;
    }

    let src_total = if src_is_dir {
        crate::fs::core::compute_tree_size(ctx.repos, req.repo_id, &src_entry.id).await?
    } else {
        src_entry.size
    };
    let dst_total = match &dst_entry {
        Some(dst) if dst_is_dir => {
            crate::fs::core::compute_tree_size(ctx.repos, req.repo_id, &dst.id).await?
        }
        Some(dst) => dst.size,
        None => 0,
    };
    // A MOVE keeps the source's bytes in the library and drops the replaced
    // target; a COPY adds the source's bytes and drops the target.
    let size_delta = if req.is_move {
        -dst_total
    } else {
        src_total - dst_total
    };
    // Check quota before writing any tree object; the commit re-checks under the
    // same quota scope, so a concurrent spend cannot slip between the two.
    if size_delta > 0 {
        ctx.repos
            .check_repo_quota_locked(quota.scope(), req.repo_id, size_delta, ctx.default_quota)
            .await?;
    }

    let now = chrono::Utc::now().timestamp();
    let new_root = if src_parent == dst_parent {
        // One parent directory is rewritten once: drop the old target and
        // rename (MOVE) or add a copy entry (COPY) in the same update.
        let parent = src_parent.clone();
        let parent_fs_id = src_parent_fs_id.clone();
        let chain = src_chain.clone();
        let src_name = src_name.clone();
        let dst_name = dst_name.clone();
        let src_entry = src_entry.clone();
        let email = req.email.to_string();
        FileOps::update_dir_tree_no_commit_locked(
            ctx.db,
            ctx.repos,
            req.repo_id,
            &parent,
            &parent_fs_id,
            &chain,
            None,
            |dirents| {
                if dst_existed {
                    dirents.retain(|d| d.name != dst_name);
                }
                if req.is_move {
                    let entry = dirents
                        .iter_mut()
                        .find(|d| d.name == src_name)
                        .ok_or_else(|| AppError::NotFound("source not found".into()))?;
                    // Keep the historical same-parent rename semantics: the
                    // entry only changes its name.
                    entry.name = dst_name.clone();
                } else {
                    if dirents.iter().any(|d| d.name == dst_name) {
                        return Err(AppError::Conflict("destination exists".into()));
                    }
                    let mut added = src_entry.clone();
                    added.name = dst_name.clone();
                    added.mtime = now;
                    added.modifier = email.clone();
                    dirents.push(added);
                }
                Ok(())
            },
        )
        .await?
    } else if req.is_move {
        // Phase 1: remove the source from its parent. Nothing is committed yet,
        // so a failure in phase 2 or at the commit leaves HEAD untouched.
        let src_name = src_name.clone();
        let intermediate_root = FileOps::update_dir_tree_no_commit_locked(
            ctx.db,
            ctx.repos,
            req.repo_id,
            &src_parent,
            &src_parent_fs_id,
            &src_chain,
            None,
            |dirents| {
                let before = dirents.len();
                dirents.retain(|d| d.name != src_name);
                if dirents.len() == before {
                    return Err(AppError::NotFound("source not found".into()));
                }
                Ok(())
            },
        )
        .await?;

        // Phase 2: add to the destination parent resolved in the uncommitted
        // tree. The destination parent is either unrelated to the source or an
        // ancestor of it (a descendant would have been rejected above), so its
        // current fs id comes from the intermediate root.
        let (new_dst_fs_id, new_dst_chain) = FileOps::resolve_fs_id_chain_from_root(
            ctx.repos,
            req.repo_id,
            &intermediate_root,
            &dst_parent,
        )
        .await
        .map_err(|_| AppError::Conflict("destination directory not found".into()))?;
        let mut added = src_entry.clone();
        added.name = dst_name.clone();
        added.mtime = now;
        added.modifier = req.email.to_string();
        let dst_name = dst_name.clone();
        FileOps::update_dir_tree_no_commit_locked(
            ctx.db,
            ctx.repos,
            req.repo_id,
            &dst_parent,
            &new_dst_fs_id,
            &new_dst_chain,
            Some(&intermediate_root),
            |dirents| {
                if dst_existed {
                    dirents.retain(|d| d.name != dst_name);
                }
                if dirents.iter().any(|d| d.name == dst_name) {
                    return Err(AppError::Conflict("destination exists".into()));
                }
                dirents.push(added.clone());
                Ok(())
            },
        )
        .await?
    } else {
        // A copy only writes the destination parent; the source tree is untouched.
        let mut added = src_entry.clone();
        added.name = dst_name.clone();
        added.mtime = now;
        added.modifier = req.email.to_string();
        let dst_name = dst_name.clone();
        FileOps::update_dir_tree_no_commit_locked(
            ctx.db,
            ctx.repos,
            req.repo_id,
            &dst_parent,
            &dst_parent_fs_id,
            &dst_chain,
            None,
            |dirents| {
                if dst_existed {
                    dirents.retain(|d| d.name != dst_name);
                }
                if dirents.iter().any(|d| d.name == dst_name) {
                    return Err(AppError::Conflict("destination exists".into()));
                }
                dirents.push(added.clone());
                Ok(())
            },
        )
        .await?
    };

    let description = if req.is_move {
        format!("Moved {src_name}")
    } else {
        format!("Added \"{src_name}\"")
    };
    let committed = FileOps::create_commit_sized(
        ctx.repos,
        req.repo_id,
        &base_root,
        &new_root,
        req.email,
        &description,
        size_delta,
        quota.scope(),
        ctx.default_quota,
    )
    .await;
    drop(_lock);
    drop(quota);
    committed?;

    // Bookkeeping below is best effort: the tree change is already durable.
    if dst_existed {
        if let Some(dst) = &dst_entry {
            let obj_type = if dst_is_dir { "dir" } else { "file" };
            activity_log::log_activity(
                ctx.db,
                req.repo_id,
                "delete",
                obj_type,
                req.dst_path,
                req.user_id,
                None,
                Some(dst.size),
                Some(dst.id.as_str()),
                None,
                None,
            )
            .await;
        }
        // The replaced target's path-attached data belongs to the old resource,
        // not to the entry that now occupies the path.
        if let Err(e) = ctx
            .repos
            .file_tag
            .delete_by_path_prefix(req.repo_id, req.dst_path)
            .await
        {
            tracing::warn!(
                "Failed to clear replaced target tags at {}: {e}",
                req.dst_path
            );
        }
        if let Err(e) = ctx
            .repos
            .face_tags
            .delete_by_path_prefix(req.repo_id, req.dst_path)
            .await
        {
            tracing::warn!(
                "Failed to clear replaced target face tags at {}: {e}",
                req.dst_path
            );
        }
    }

    if req.is_move {
        activity_log::log_activity(
            ctx.db,
            req.repo_id,
            "move",
            if src_is_dir { "dir" } else { "file" },
            req.dst_path,
            req.user_id,
            Some(req.src_path),
            None,
            None,
            None,
            None,
        )
        .await;
        if let Err(e) = ctx
            .repos
            .file_tag
            .update_paths_for_rename(req.src_path, req.dst_path, req.repo_id)
            .await
        {
            tracing::warn!("Failed to update file tag paths for {}: {e}", req.src_path);
        }
        if let Err(e) = ctx
            .repos
            .face_tags
            .update_paths_for_rename(req.src_path, req.dst_path, req.repo_id)
            .await
        {
            tracing::warn!("Failed to update face-tag paths for {}: {e}", req.src_path);
        }
    } else {
        activity_log::log_activity(
            ctx.db,
            req.repo_id,
            "create",
            if src_is_dir { "dir" } else { "file" },
            req.dst_path,
            req.user_id,
            None,
            Some(src_entry.size),
            Some(src_entry.id.as_str()),
            None,
            None,
        )
        .await;
    }

    // The full-text index is derived data. Drop the replaced target's documents
    // first, then move the source's (MOVE) or index the new path (COPY).
    cleanup_target_index(ctx, req.repo_id, req.dst_path, dst_entry.as_ref()).await;
    if req.is_move {
        update_index_on_path_change(
            ctx.repos,
            ctx.indexer,
            ctx.scheduler,
            req.repo_id,
            req.src_path,
            req.dst_path,
            &base_root,
            &new_root,
            src_is_dir,
            &src_entry.id,
        )
        .await;
    } else if ctx.scheduler.is_enabled() {
        if src_is_dir {
            if let Err(e) = crate::service::fs::index_sync::reindex_dir_change(
                ctx.repos,
                ctx.indexer,
                ctx.scheduler,
                req.repo_id,
                None,
                Some(req.dst_path),
                None,
                &new_root,
            )
            .await
            {
                tracing::warn!("failed to index copied directory {}: {e}", req.dst_path);
            }
        } else {
            ctx.scheduler
                .schedule(
                    req.repo_id,
                    vec![IndexTarget::new(req.dst_path, Some(src_entry.id.clone()))],
                    "copy",
                    IndexMode::Explicit,
                )
                .await;
        }
    }

    Ok(dst_existed)
}

/// Drop index documents for the destination tree that is about to be replaced.
/// Best effort: the index is rebuilt from the committed tree.
async fn cleanup_target_index(
    ctx: &TransferContext<'_>,
    repo_id: &str,
    dst_path: &str,
    dst_entry: Option<&DirEntryData>,
) {
    let Some(indexer) = ctx.indexer else {
        return;
    };
    let Some(dst) = dst_entry else {
        return;
    };
    let mut paths = vec![dst_path.to_string()];
    if dst.mode & S_IFDIR != 0
        && let Ok(entries) =
            crate::indexer::collect_tree_entries_under(ctx.repos, repo_id, &dst.id, dst_path, None)
                .await
    {
        paths.extend(entries.into_iter().map(|entry| entry.path));
    }
    if let Err(e) = indexer.delete_files(repo_id, &paths).await {
        tracing::warn!("failed to drop index documents for replaced target {dst_path}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::is_strict_ancestor;

    #[test]
    fn strict_ancestor_matches_only_complete_segments() {
        assert!(is_strict_ancestor("/nest", "/nest/child.txt"));
        assert!(is_strict_ancestor("/a/b", "/a/b/c/d"));
        assert!(is_strict_ancestor("/", "/a"));
        assert!(!is_strict_ancestor("/nest", "/nest"));
        assert!(!is_strict_ancestor("/nest", "/nest2/child.txt"));
        assert!(!is_strict_ancestor("/a/b", "/a/bc"));
        assert!(!is_strict_ancestor("/", "/"));
        assert!(!is_strict_ancestor("/a", "/"));
    }
}
