//! One delete path for files, directories and batch requests.
//!
//! The four delete entrypoints (v1 file, v1 directory, v2.1/WebDAV dirent, batch)
//! had each grown their own copy of the same sequence: resolve the parent, size
//! the victim(s), record the trash rows, commit under the owner's quota lock,
//! then clean the search index and the path-based tags. The copies had already
//! drifted (v2.1/WebDAV skipped tag cleanup, batch skipped it too, and batch
//! turned every commit error into a 500), so this module owns the sequence and
//! the entrypoints only decide their HTTP shape.

use sea_orm::{DatabaseConnection, Set};
use std::collections::HashSet;

use crate::fs::core::RepoHead;
use crate::fs::core::file_ops::FileOps;
use crate::fs::core::quota::QuotaGuard;
use crate::fs::core::{compute_tree_size_and_files, repo_head};
use crate::repository::Repositories;
use base::error::AppError;
use infra::common::util::{join_path, parent_path_from};
use infra::entity::file_trash;

/// What the caller needs from the repository graph to perform a delete.
pub(crate) struct DeleteDeps<'a> {
    pub db: &'a DatabaseConnection,
    pub repos: &'a Repositories,
    pub indexer: Option<&'a crate::indexer::TextIndexer>,
    pub default_quota: u64,
    pub thumbnail_dir: &'a std::path::Path,
}

/// How a missing repository/parent directory is reported.
#[derive(Clone, Copy)]
pub(crate) enum ParentPolicy {
    /// A file delete is idempotent: a library with no commits is a success.
    Ok,
    /// A directory delete (and batch deletes) answers 404 for a missing parent.
    NotFound,
}

/// How a missing named entry is reported.
#[derive(Clone, Copy)]
pub(crate) enum EntryPolicy {
    /// A single-file delete is idempotent.
    Ok,
    /// A directory/requested dirent must exist.
    NotFound,
}

pub(crate) struct DeleteRequest<'a> {
    pub repo_id: &'a str,
    pub parent_dir: &'a str,
    pub names: &'a [String],
    pub email: &'a str,
    pub user_id: i32,
    pub description: String,
    pub parent_policy: ParentPolicy,
    pub entry_policy: EntryPolicy,
    /// Batch logging records the deleted size and object id; single deletes did not.
    pub activity_detail: bool,
}

struct Victim {
    name: String,
    full_path: String,
    is_dir: bool,
    obj_id: String,
    /// The dirent size (0 for directories), which is what the trash row and the
    /// activity detail have always recorded.
    dirent_size: i64,
    /// The quota delta for this entry: the whole subtree for a directory.
    total_size: i64,
    /// File paths below this entry; one entry per file, so the index delete does
    /// not need a second tree walk.
    files: Vec<String>,
}

/// Delete entries below `parent_dir` with one commit and one cleanup pass.
///
/// `names` are dirent names, not paths. A missing name is skipped under
/// [`EntryPolicy::Ok`] (file delete, batch delete) or reported as 404 under
/// [`EntryPolicy::NotFound`] (directory delete).
pub(crate) async fn delete_entries(
    deps: &DeleteDeps<'_>,
    request: DeleteRequest<'_>,
) -> Result<(), AppError> {
    let head = repo_head(deps.repos, request.repo_id).await?;
    if head.head_commit_id.is_none() {
        return match request.parent_policy {
            ParentPolicy::Ok => Ok(()),
            ParentPolicy::NotFound => Err(AppError::NotFound("repo has no commits".into())),
        };
    }
    let root_id = head.root_id.clone();

    // Resolve the parent and its ancestor chain in one walk: the chain keeps the
    // commit's ancestor rewrite O(d), and resolving it here (against the captured
    // head root) avoids a second tree walk per level.
    let (parent_fs_id, ancestor_chain) = match FileOps::resolve_fs_id_chain_from_root(
        deps.repos,
        request.repo_id,
        &root_id,
        request.parent_dir,
    )
    .await
    {
        Ok(resolved) => resolved,
        Err(e) => {
            return match request.parent_policy {
                // A file delete is idempotent only for "not found": a database
                // or corrupt-object failure must stay a 500, not a fake success.
                ParentPolicy::Ok => match e {
                    AppError::NotFound(_) => Ok(()),
                    other => Err(crate::service::fs::resolve_parent_error(
                        other,
                        "resolve parent failed",
                    )),
                },
                ParentPolicy::NotFound => Err(crate::service::fs::resolve_parent_error(
                    e,
                    "resolve parent failed",
                )),
            };
        }
    };

    let parent_data =
        match crate::fs::core::read_fs_dir_data(deps.repos, request.repo_id, &parent_fs_id).await {
            Ok(data) => data,
            Err(e) => {
                return match request.parent_policy {
                    ParentPolicy::Ok => match e {
                        AppError::NotFound(_) => Ok(()),
                        other => Err(AppError::internal(format!(
                            "read parent dir failed: {other}"
                        ))),
                    },
                    ParentPolicy::NotFound => {
                        Err(AppError::internal(format!("read parent dir failed: {e}")))
                    }
                };
            }
        };

    let mut victims: Vec<Victim> = Vec::new();
    for name in request.names {
        let Some(entry) = parent_data.dirents.iter().find(|d| &d.name == name) else {
            match request.entry_policy {
                EntryPolicy::Ok => continue,
                EntryPolicy::NotFound => {
                    return Err(AppError::NotFound(format!("entry not found: {name}")));
                }
            }
        };
        let is_dir = entry.mode & infra::serialization::S_IFDIR != 0;
        let full_path = join_path(request.parent_dir, name);
        let (total_size, files) = if is_dir {
            let (size, files) =
                compute_tree_size_and_files(deps.repos, request.repo_id, &entry.id, &full_path)
                    .await?;
            (size, files)
        } else {
            (entry.size, vec![full_path.clone()])
        };
        victims.push(Victim {
            name: entry.name.clone(),
            full_path,
            is_dir,
            obj_id: entry.id.clone(),
            dirent_size: entry.size,
            total_size,
            files,
        });
    }

    if victims.is_empty() {
        return Ok(());
    }

    // A file locked by another user cannot be deleted through the REST/WebDAV
    // surfaces; the sync commit path enforces the same rule, and a lock on a file
    // inside a deleted directory has to be caught as well.
    let locked_paths: Vec<String> = victims
        .iter()
        .flat_map(|victim| victim.files.iter().cloned())
        .collect();
    crate::fs::core::lock::check_delete_locked_paths(
        deps.repos,
        request.repo_id,
        &locked_paths,
        request.user_id,
    )
    .await?;

    let total_deleted: i64 = victims.iter().map(|v| v.total_size).sum();
    let names: HashSet<&str> = victims.iter().map(|v| v.name.as_str()).collect();
    let quota = QuotaGuard::begin(deps.repos, request.repo_id, deps.default_quota).await?;
    // Record the trash rows before the commit, then remove exactly these rows
    // if the commit fails: a failed delete never leaves a row pointing at a
    // file that still exists, and a committed delete never loses its row.
    let trash_ids = record_trash(deps, &request, &head, &victims).await?;
    let committed = FileOps::update_dir_tree_and_commit_sized(
        deps.db,
        deps.repos,
        request.repo_id,
        &root_id,
        request.parent_dir,
        &parent_fs_id,
        request.email,
        &request.description,
        &ancestor_chain,
        |dirents| {
            dirents.retain(|d| !names.contains(d.name.as_str()));
            Ok(())
        },
        -total_deleted,
        quota.scope(),
        quota.default_quota(),
    )
    .await;
    if let Err(e) = committed {
        if !trash_ids.is_empty()
            && let Err(cleanup) = deps.repos.file_trash.delete_by_ids(&trash_ids).await
        {
            tracing::warn!(
                "Failed to remove {} trash row(s) after a failed delete commit: {cleanup}",
                trash_ids.len()
            );
        }
        // The sync protocol needs its 403 plain-text lock body, but a delete is a
        // REST/WebDAV request: Seafile answers 423 there.
        return Err(match e {
            AppError::Locked(path) => AppError::LockedDelete(path),
            other => other,
        });
    }
    drop(quota);

    cleanup_index(deps, request.repo_id, &victims).await;
    let deleted_paths: Vec<String> = victims
        .iter()
        .map(|victim| victim.full_path.clone())
        .collect();
    crate::service::fs::path_attachments::delete_paths(
        deps.db,
        request.repo_id,
        &deleted_paths,
        Some(deps.thumbnail_dir),
    )
    .await;
    log_deleted_activity(deps, &request, &victims).await;
    Ok(())
}

/// Record one trash row per victim before the commit removes the dirents.
/// Returns the inserted row ids so a failed commit can remove exactly these rows.
async fn record_trash(
    deps: &DeleteDeps<'_>,
    request: &DeleteRequest<'_>,
    head: &RepoHead,
    victims: &[Victim],
) -> Result<Vec<i32>, AppError> {
    let Some(parent_commit_id) = head.head_commit_id.as_deref() else {
        return Ok(Vec::new());
    };
    let now = chrono::Utc::now().timestamp();
    let models: Vec<file_trash::ActiveModel> = victims
        .iter()
        .map(|victim| file_trash::ActiveModel {
            id: sea_orm::NotSet,
            user: Set(request.email.to_string()),
            obj_type: Set(if victim.is_dir { "dir" } else { "file" }.to_string()),
            obj_id: Set(victim.obj_id.clone()),
            obj_name: Set(victim.name.clone()),
            delete_time: Set(now),
            repo_id: Set(request.repo_id.to_string()),
            commit_id: Set(parent_commit_id.to_string()),
            path: Set(parent_path_from(&victim.full_path).to_string()),
            size: Set(victim.dirent_size),
        })
        .collect();
    deps.repos
        .file_trash
        .insert_many_returning_ids(models)
        .await
}

/// Remove the deleted files from the full-text index, one chunk per commit.
async fn cleanup_index(deps: &DeleteDeps<'_>, repo_id: &str, victims: &[Victim]) {
    let Some(indexer) = deps.indexer else {
        return;
    };
    // The victim directory itself carries a document now; its descendants are
    // covered by `files` (files) and by the backfill's reconciliation (nested
    // directories), so this list does not need a second tree walk.
    let mut paths: Vec<String> = victims
        .iter()
        .flat_map(|victim| victim.files.iter().cloned())
        .collect();
    paths.extend(
        victims
            .iter()
            .filter(|victim| victim.is_dir)
            .map(|victim| victim.full_path.clone()),
    );
    // A directory delete can remove a large subtree; one commit per 4096 paths
    // bounds the index commit size without a second tree walk.
    for chunk in paths.chunks(4096) {
        if let Err(e) = indexer.delete_files(repo_id, chunk).await {
            tracing::warn!("Failed to delete index entries for deleted paths: {e}");
        }
    }
}

/// Log one activity row per victim; `delete` op rows aggregate into
/// `batch_delete` inside `log_activity`, which is what the batch endpoint relied on.
async fn log_deleted_activity(
    deps: &DeleteDeps<'_>,
    request: &DeleteRequest<'_>,
    victims: &[Victim],
) {
    for victim in victims {
        let size = request.activity_detail.then_some(victim.dirent_size);
        let obj_id = request.activity_detail.then_some(victim.obj_id.as_str());
        crate::repository::activity_log::log_activity(
            deps.db,
            request.repo_id,
            "delete",
            if victim.is_dir { "dir" } else { "file" },
            &victim.full_path,
            request.user_id,
            None,
            size,
            obj_id,
            None,
            None,
        )
        .await;
    }
}
