//! WebDAV-facing tree reads over one repository.
//!
//! WebDAV resolves the head commit once per request and then probes several
//! paths: metadata for the target and its parent, listings for PROPFIND, and the
//! file object for a GET. Those reads belong to the service layer; the protocol
//! adapter passes paths in and gets plain values back, instead of holding the
//! repository handle its own helpers used to require.

use std::sync::Arc;

use base::common::FsFileData;
use base::error::AppError;
use infra::common::DirEntry;
use infra::common::util::{basename, parent_path_from};
use infra::serialization::S_IFDIR;

use crate::fs::core::{read_fs_dir_data, resolve_fs_id};
use crate::repository::Repositories;

/// A tree reader bound to one application state's repository aggregate.
///
/// Construction is an `Arc` clone, so a request can build one per dispatch and
/// hand it to the handlers without touching `AppState.repos` itself.
#[derive(Clone)]
pub struct RepoTree {
    repos: Arc<Repositories>,
}

impl RepoTree {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    /// Resolve the repository record and its head commit once. A repo with no
    /// head commit gets an empty `root_id` (root probes still work; other paths
    /// are not found); a missing repo is an error.
    pub async fn head(&self, repo_id: &str) -> Result<HeadContext, AppError> {
        let repo_record = self
            .repos
            .repo
            .find_by_id(repo_id)
            .await?
            .ok_or_else(|| AppError::NotFound("repo not found".into()))?;
        let root_id = match repo_record.head_commit_id {
            Some(head_commit_id) => {
                self.repos
                    .commit
                    .find_by_repo_and_commit_id(repo_id, &head_commit_id)
                    .await?
                    .ok_or_else(|| AppError::NotFound("head commit not found".into()))?
                    .root_id
            }
            None => String::new(),
        };
        Ok(HeadContext { root_id })
    }

    /// The library's display name, for the root collection's `displayname`.
    pub async fn repo_name(&self, repo_id: &str) -> Result<Option<String>, AppError> {
        Ok(self
            .repos
            .repo
            .find_by_id(repo_id)
            .await?
            .map(|repo| repo.name))
    }

    /// Resolve a path's metadata from the FS tree, reusing a resolved head
    /// context; `None` when the path does not exist.
    pub async fn metadata(
        &self,
        repo_id: &str,
        head: &HeadContext,
        path: &str,
    ) -> Result<Option<EntryMeta>, AppError> {
        if path == "/" || path.is_empty() {
            let Some(repo) = self.repos.repo.find_by_id(repo_id).await? else {
                return Err(AppError::NotFound("repo not found".into()));
            };
            return Ok(Some(EntryMeta {
                is_dir: true,
                size: repo.size,
                mtime: repo.updated_at,
                fs_id: head.root_id.clone(),
            }));
        }

        let parent = parent_path_from(path);
        let name = basename(path);
        let parent_fs_id = match resolve_fs_id(&self.repos, repo_id, &head.root_id, parent).await {
            Ok(id) => id,
            Err(_) => return Ok(None),
        };
        let dir_data = match read_fs_dir_data(&self.repos, repo_id, &parent_fs_id).await {
            Ok(data) => data,
            Err(_) => return Ok(None),
        };
        let Some(entry) = dir_data.dirents.iter().find(|entry| entry.name == name) else {
            return Ok(None);
        };
        Ok(Some(EntryMeta {
            is_dir: entry.mode & S_IFDIR != 0,
            size: entry.size,
            mtime: entry.mtime,
            fs_id: entry.id.clone(),
        }))
    }

    /// A file's fs id plus type/size/mtime, for the GET path.
    pub async fn resolve_file(
        &self,
        repo_id: &str,
        head: &HeadContext,
        path: &str,
    ) -> Result<Option<(String, bool, i64, i64)>, AppError> {
        crate::fs::core::resolve_file_entry_with_head(&self.repos, repo_id, &head.root_id, path)
            .await
    }

    /// Read the stored file object a metadata probe resolved.
    pub async fn read_file(&self, repo_id: &str, fs_id: &str) -> Result<FsFileData, AppError> {
        crate::fs::core::FileOps::read_file_fs_object(&self.repos, repo_id, fs_id).await
    }

    /// One directory's entries, resolving it from the request's head context.
    pub async fn list_dir(
        &self,
        repo_id: &str,
        head: &HeadContext,
        path: &str,
    ) -> Result<(String, Vec<DirEntry>), AppError> {
        crate::service::fs::dir::list_dir_from_root(&self.repos, repo_id, &head.root_id, path).await
    }

    /// A directory's entries, recursively, stopping at `budget` when given.
    pub async fn list_dir_recursive(
        &self,
        repo_id: &str,
        head: &HeadContext,
        path: &str,
        include_modifier_names: bool,
        budget: Option<usize>,
    ) -> Result<(String, Vec<DirEntry>, bool), AppError> {
        crate::service::fs::dir::list_dir_recursive_from_root(
            &self.repos,
            repo_id,
            &head.root_id,
            path,
            include_modifier_names,
            budget,
        )
        .await
    }
}

/// Per-request head context, resolved once and reused by all handlers so one
/// request does not re-query the repo record and head commit per probed path.
pub struct HeadContext {
    pub root_id: String,
}

/// A path's metadata, as the WebDAV handlers need it.
#[derive(Clone, Debug)]
pub struct EntryMeta {
    pub is_dir: bool,
    pub size: i64,
    pub mtime: i64,
    /// The FS object id: seafdav reports it as the resource's `ETag` and so does
    /// the `getetag` property, so both must come from here.
    pub fs_id: String,
}
