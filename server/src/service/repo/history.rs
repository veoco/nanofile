use sea_orm::DatabaseConnection;
use serde::Serialize;
use std::collections::{HashMap, HashSet};

use crate::fs::core::file_ops::FileOps;
use crate::fs::core::quota::QuotaGuard;
use crate::fs::core::{
    read_fs_dir_data_batch, read_fs_file_data, read_fs_file_data_batch, resolve_dir_fs_id,
    resolve_fs_id, resolve_fs_ids_batch,
};
use crate::repository::Repositories;
use crate::repository::activity_log;
use base::common::{DirEntryData, EMPTY_SHA1, FsFileData};
use base::error::AppError;
use infra::common::util::parent_path_from;
use infra::serialization::S_IFREG;

#[derive(Serialize)]
pub struct HistoryChangesResponse {
    pub new_files: Vec<FileChange>,
    pub deleted_files: Vec<FileChange>,
    pub modified_files: Vec<FileChange>,
    pub renamed_files: Vec<FileChange>,
    pub new_dirs: Vec<DirChange>,
    pub deleted_dirs: Vec<DirChange>,
}

#[derive(Serialize)]
pub struct FileChange {
    pub path: String,
    pub size: i64,
}

#[derive(Serialize)]
pub struct DirChange {
    pub path: String,
}

async fn collect_files(
    repos: &Repositories,
    repo_id: &str,
    root_id: &str,
    prefix: &str,
    files: &mut HashMap<String, i64>,
    visited: &mut HashSet<String>,
) -> Result<(), AppError> {
    // EMPTY_SHA1 is the sentinel for empty directories — no fs_object record.
    if root_id == EMPTY_SHA1 {
        return Ok(());
    }
    if !visited.insert(root_id.to_string()) {
        return Ok(()); // Already visited this dir
    }

    // Level frontier: each level reads all its dirs in one batched IN query.
    let mut frontier: Vec<(String, String)> = vec![(root_id.to_string(), prefix.to_string())];
    let mut guard = crate::fs::core::traversal::TreeGuard::new();
    while !frontier.is_empty() {
        guard.enter_level()?;
        guard.visit(frontier.len())?;
        let ids: Vec<String> = frontier.iter().map(|(id, _)| id.clone()).collect();
        let dir_map = read_fs_dir_data_batch(repos, repo_id, &ids).await?;
        let mut next: Vec<(String, String)> = Vec::new();

        for (fs_id, dir_prefix) in &frontier {
            // Missing/EMPTY dirs are absent from the batch map → skip.
            let Some(dir_data) = dir_map.get(fs_id) else {
                continue;
            };
            for entry in &dir_data.dirents {
                let child_path = if dir_prefix == "/" {
                    format!("/{}", entry.name)
                } else {
                    format!("{}/{}", dir_prefix, entry.name)
                };

                // Classify the type bits, not the whole mode: dirents written by
                // clients may carry permission bits (`0o040755` for a directory).
                if crate::fs::core::tree::is_dir_mode(entry.mode) {
                    if visited.insert(entry.id.clone()) {
                        next.push((entry.id.clone(), child_path));
                    }
                } else if entry.mode == S_IFREG || entry.size > 0 {
                    files.insert(child_path.clone(), entry.size);
                } else {
                    // Skip — could be a symlink or other type
                }
            }
        }

        frontier = next;
    }

    Ok(())
}

pub struct HistoryService;

impl HistoryService {
    /// Returns the file changes introduced by a specific commit.
    ///
    /// Compares the FS objects of the commit's root against its parent's, or
    /// returns every file for the initial commit.
    pub async fn get_history_changes(
        repos: &Repositories,
        repo_id: &str,
        commit_id: &str,
    ) -> Result<HistoryChangesResponse, AppError> {
        let c = repos
            .commit
            .find_by_repo_and_commit_id(repo_id, commit_id)
            .await?
            .ok_or_else(|| AppError::NotFound("commit not found".into()))?;

        let mut new_files = Vec::new();
        let mut deleted_files = Vec::new();
        let mut modified_files = Vec::new();
        let renamed_files = Vec::new();

        let mut current_files: HashMap<String, i64> = HashMap::new();
        Box::pin(collect_files(
            repos,
            repo_id,
            &c.root_id,
            "/",
            &mut current_files,
            &mut HashSet::new(),
        ))
        .await?;

        if let Some(parent_id) = &c.parent_id {
            let parent_commit = repos
                .commit
                .find_by_repo_and_commit_id(repo_id, parent_id)
                .await?
                .ok_or_else(|| AppError::NotFound("parent commit not found".into()))?;

            let mut parent_files: HashMap<String, i64> = HashMap::new();
            Box::pin(collect_files(
                repos,
                repo_id,
                &parent_commit.root_id,
                "/",
                &mut parent_files,
                &mut HashSet::new(),
            ))
            .await?;

            for (path, size) in &current_files {
                match parent_files.get(path) {
                    None => {
                        new_files.push(FileChange {
                            path: path.clone(),
                            size: *size,
                        });
                    }
                    Some(old_size) if old_size != size => {
                        modified_files.push(FileChange {
                            path: path.clone(),
                            size: *size,
                        });
                    }
                    _ => {}
                }
            }

            for (path, size) in &parent_files {
                if !current_files.contains_key(path) {
                    deleted_files.push(FileChange {
                        path: path.clone(),
                        size: *size,
                    });
                }
            }
        } else {
            for (path, size) in &current_files {
                new_files.push(FileChange {
                    path: path.clone(),
                    size: *size,
                });
            }
        }

        Ok(HistoryChangesResponse {
            new_files,
            deleted_files,
            modified_files,
            renamed_files,
            new_dirs: Vec::new(),
            deleted_dirs: Vec::new(),
        })
    }
}

/// A single version of a file, in the seahub `FileHistoryItem` field layout.
#[derive(Serialize)]
pub struct FileHistoryItem {
    pub commit_id: String,
    pub path: String,
    pub size: i64,
    pub mtime: i64,
    pub last_modified_by: String,
    pub rev_file_id: String,
    pub rev_file_name: String,
    pub rev_desc: String,
    pub file_name: String,
    pub file_size: i64,
    pub file_mtime: i64,
    pub file_type: String,
}

impl HistoryService {
    /// Return the version history of a single file, newest first.
    ///
    /// Walks commits newest→oldest and records each one whose file content
    /// (`fs_id`) differs from the previously recorded one; stops as soon as the
    /// path no longer resolves (the file's creation commit).
    pub async fn get_file_history(
        repos: &Repositories,
        repo_id: &str,
        path: &str,
        limit: u64,
    ) -> Result<Vec<FileHistoryItem>, AppError> {
        // Fetch a conservative multiple of `limit`: the walk skips commits where
        // this path's content did not change, so `limit` commits may not yield
        // `limit` revisions.
        let commits = repos
            .commit
            .find_by_repo_id_ordered_by_ctime_desc(repo_id, Some(limit.saturating_mul(2)))
            .await?;

        let file_name = path
            .rsplit_once('/')
            .map(|(_, n)| n)
            .unwrap_or(path)
            .to_string();

        // Resolve the same path against every commit root in one batched walk.
        let targets: Vec<(String, String)> = commits
            .iter()
            .map(|c| (c.root_id.clone(), path.to_string()))
            .collect();
        let resolved = resolve_fs_ids_batch(repos, repo_id, &targets).await?;

        let mut kept: Vec<(usize, String)> = Vec::new(); // (commit index, fs_id)
        let mut last_fs_id: Option<String> = None;
        for (idx, fs_id_opt) in resolved.into_iter().enumerate() {
            if kept.len() >= limit as usize {
                break;
            }
            let Some(fs_id) = fs_id_opt else {
                break; // path doesn't exist in this commit or earlier ones
            };
            if last_fs_id.as_deref() == Some(fs_id.as_str()) {
                continue; // content unchanged in this commit
            }
            last_fs_id = Some(fs_id.clone());
            kept.push((idx, fs_id));
        }

        let fs_ids: Vec<String> = kept.iter().map(|(_, fs_id)| fs_id.clone()).collect();
        let size_map = read_fs_file_data_batch(repos, repo_id, &fs_ids).await?;

        let mut result = Vec::with_capacity(kept.len());
        for (idx, fs_id) in kept {
            let c = &commits[idx];
            let size = size_map.get(&fs_id).map(|f| f.size).unwrap_or(0);
            result.push(FileHistoryItem {
                commit_id: c.commit_id.clone(),
                path: path.to_string(),
                size,
                mtime: c.ctime,
                last_modified_by: c.creator_name.clone(),
                rev_file_id: fs_id.clone(),
                rev_file_name: file_name.clone(),
                rev_desc: c.description.clone(),
                file_name: file_name.clone(),
                file_size: size,
                file_mtime: c.ctime,
                file_type: "file".to_string(),
            });
        }
        Ok(result)
    }

    /// Resolve a file's `(fs_id, FsFileData)` at a specific historical commit.
    pub async fn get_file_revision(
        repos: &Repositories,
        repo_id: &str,
        commit_id: &str,
        path: &str,
    ) -> Result<(String, FsFileData), AppError> {
        let c = repos
            .commit
            .find_by_repo_and_commit_id(repo_id, commit_id)
            .await?
            .ok_or_else(|| AppError::NotFound("commit not found".into()))?;

        let fs_id = resolve_fs_id(repos, repo_id, &c.root_id, path)
            .await
            .map_err(|_| AppError::NotFound("file not found in this version".into()))?;
        let file_data = read_fs_file_data(repos, repo_id, &fs_id).await?;
        Ok((fs_id, file_data))
    }

    /// Restore a file to one of its historical versions by pointing the file's
    /// dirent at the target commit's `fs_id` and committing the change.
    pub async fn restore_file_revision(
        db: &DatabaseConnection,
        repos: &Repositories,
        repo_id: &str,
        commit_id: &str,
        path: &str,
        modifier: &str,
        user_id: i32,
        default_quota: u64,
    ) -> Result<(), AppError> {
        let c = repos
            .commit
            .find_by_repo_and_commit_id(repo_id, commit_id)
            .await?
            .ok_or_else(|| AppError::NotFound("commit not found".into()))?;

        let target_fs_id = resolve_fs_id(repos, repo_id, &c.root_id, path)
            .await
            .map_err(|_| AppError::NotFound("file not found in target version".into()))?;
        // Fails with NotFound if the old fs_object was already garbage-collected.
        let target_file = read_fs_file_data(repos, repo_id, &target_fs_id).await?;

        let name = path
            .rsplit_once('/')
            .map(|(_, n)| n)
            .unwrap_or(path)
            .to_string();
        let parent_path = parent_path_from(path);
        let head_root_id = crate::fs::core::repo_head(repos, repo_id)
            .await?
            .require_root()?;
        let parent_fs_id = resolve_dir_fs_id(repos, repo_id, &head_root_id, parent_path).await?;

        let now = chrono::Utc::now().timestamp();
        let target_size = target_file.size;

        // The dirent's current size is the "old" side of the delta. Read it from
        // the same parent snapshot the update is based on, then commit the change
        // and the size in one statement.
        let parent_data = crate::fs::core::read_fs_dir_data(repos, repo_id, &parent_fs_id).await?;
        let existing = parent_data.dirents.iter().find(|d| d.name == name);
        // The target version is a file, so the path must still be a file. A path
        // that became a directory keeps its dirent mode (`S_IFDIR`) while the id
        // would be overwritten with a file object — a tree both readers and sync
        // clients choke on — so refuse instead of writing it.
        if existing.is_some_and(|d| crate::fs::core::tree::is_dir_mode(d.mode)) {
            return Err(AppError::BadRequest(
                "cannot revert a path that is now a directory".into(),
            ));
        }
        let current_size = existing.map(|d| d.size).unwrap_or(0);
        // A file that another user locked must not be reverted (seahub's revert
        // case answers 403 `File is locked`); a deleted path has no lock to
        // honour, so the check only applies while the dirent exists.
        if existing.is_some() {
            crate::fs::core::lock::check_file_locked(repos, repo_id, path, user_id).await?;
        }
        let size_delta = target_size - current_size;
        let creating = existing.is_none();

        let quota = QuotaGuard::begin(repos, repo_id, default_quota).await?;
        FileOps::update_dir_tree_and_commit_sized(
            db,
            repos,
            repo_id,
            &head_root_id,
            parent_path,
            &parent_fs_id,
            modifier,
            &format!("Reverted {name} to version from {commit_id}"),
            crate::fs::core::file_ops::EMPTY_ANCESTOR_CHAIN,
            |dirents| {
                if let Some(d) = dirents.iter_mut().find(|d| d.name == name) {
                    d.id = target_fs_id.clone();
                    d.size = target_size;
                    d.mtime = now;
                    d.modifier = modifier.to_string();
                } else if creating {
                    // The path was deleted after that version; reverting it
                    // recreates the entry, like seahub's `revert_file` does.
                    dirents.push(DirEntryData {
                        id: target_fs_id.clone(),
                        mode: S_IFREG,
                        modifier: modifier.to_string(),
                        mtime: now,
                        name: name.clone(),
                        size: target_size,
                    });
                }
                Ok(())
            },
            size_delta,
            quota.scope(),
            quota.default_quota(),
        )
        .await?;
        drop(quota);

        activity_log::log_activity(
            db,
            repo_id,
            "recover",
            "file",
            path,
            user_id,
            None,
            Some(target_size),
            Some(&target_fs_id),
            None,
            None,
        )
        .await;

        Ok(())
    }
}
