//! Data assembly for the Web UI file browser.
//!
//! The browser page used to read the repository rows and the filesystem tree
//! itself, which made `ui` reach into `fs` and `repository`. Everything this
//! module returns is a view DTO: a page load does one permission check, one repo
//! lookup, one tree listing and (optionally) one tag query, and the page only
//! keeps pagination, sorting, filtering and rendering.

use std::collections::HashSet;

use crate::fs::core::download::Downloader;
use crate::repository::Repositories;
use crate::service::permission::check_repo_read_permission;
use base::error::AppError;
use infra::common::DirEntry;
use infra::common::util::{basename, parent_path_from};
use infra::storage::DynBlockStorage;

/// One stored tag on one path.
///
/// `label_key` is the stable key of an automatic tag; translating it for the
/// viewer is presentation and stays in the page. `name` is the stored name, which
/// is both the filter token and the tag-editor API value.
#[derive(Clone, Debug)]
pub struct BrowseTag {
    pub path: String,
    pub name: String,
    pub label_key: Option<String>,
    pub color: String,
    /// `vision` marks an automatic people tag.
    pub source: String,
}

/// Everything the browser shell needs for one directory: the library name, the
/// listing, and (when the caller asked for them) the folder's tag rows.
pub struct BrowserPage {
    pub repo_name: String,
    pub entries: Vec<DirEntry>,
    /// Tag rows for the listed entries; empty when tags were not requested.
    pub tags: Vec<BrowseTag>,
}

/// The data a preview page needs about the file it shows.
pub struct PreviewMeta {
    pub repo_name: String,
    /// `None` when the size could not be read from the tree: the page shows "?"
    /// and still renders, exactly like the old best-effort lookup.
    pub size: Option<i64>,
}

/// Why a [`load_page`] call did not return a listing.
#[derive(Debug)]
pub enum LoadPageError {
    /// The path is not a directory (a file, or a name that does not resolve):
    /// the page falls back to serving it as a file, as it always did.
    NotADirectory,
    /// Any other failure (permission, missing library, database/I/O) is the
    /// page's own error response.
    Failed(AppError),
}

impl From<AppError> for LoadPageError {
    fn from(e: AppError) -> Self {
        Self::Failed(e)
    }
}

/// Load one browser page: read permission, library name, directory listing and,
/// if `need_tags`, the tag rows of the listing.
///
/// A path that is not a directory is `NotADirectory`, which the page turns into
/// file serving; a broken tree at the library root keeps the page with an empty
/// listing, since a root listing error is how an empty or partially initialised
/// library shows up.
pub async fn load_page(
    repos: &Repositories,
    user_id: i32,
    repo_id: &str,
    path: &str,
    need_tags: bool,
) -> Result<BrowserPage, LoadPageError> {
    check_repo_read_permission(repos.member.as_ref(), repo_id, user_id).await?;
    let repo_name = repo_name(repos, repo_id).await?;

    let entries = match crate::service::fs::dir::list_dir_from_fs_tree(repos, repo_id, path).await {
        Ok((_dir_id, entries)) => entries,
        Err(_) if path == "/" => Vec::new(),
        Err(AppError::NotFound(_)) => return Err(LoadPageError::NotADirectory),
        Err(e) => return Err(e.into()),
    };

    let tags = if need_tags {
        let paths: Vec<String> = entries
            .iter()
            .map(|e| entry_full_path(path, &e.name))
            .collect();
        tags_for_paths(repos, repo_id, &paths).await?
    } else {
        Vec::new()
    };

    Ok(BrowserPage {
        repo_name,
        entries,
        tags,
    })
}

/// The library display name, or 404 when the id names no library.
async fn repo_name(repos: &Repositories, repo_id: &str) -> Result<String, AppError> {
    Ok(repos
        .repo
        .find_by_id(repo_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Repository not found".to_string()))?
        .name)
}

/// Tag details for exactly these paths, as stored.
pub async fn tags_for_paths(
    repos: &Repositories,
    repo_id: &str,
    paths: &[String],
) -> Result<Vec<BrowseTag>, AppError> {
    let details = repos
        .file_tag
        .find_tag_details_by_paths(repo_id, paths)
        .await?;
    Ok(details
        .into_iter()
        .map(|d| BrowseTag {
            path: d.file_path,
            name: d.tag_name,
            label_key: d.tag_label_key,
            color: d.tag_color,
            source: d.tag_source,
        })
        .collect())
}

/// Starred paths of this user/repo among `paths`, normalised without a trailing
/// slash so they compare equal to the paths the browser builds.
pub async fn starred_paths(
    repos: &Repositories,
    user_id: i32,
    repo_id: &str,
    paths: &[String],
) -> Result<HashSet<String>, AppError> {
    Ok(repos
        .starred
        .find_by_user_repo_and_paths(user_id, repo_id, paths)
        .await?
        .into_iter()
        .map(|s| s.path.trim_end_matches('/').to_string())
        .collect())
}

/// Data for a file preview page: the library name and the file's tree size.
///
/// A size lookup failure is not fatal: the preview still renders with "?", which
/// is what the page did when it swallowed the same error inline.
pub async fn load_preview(
    repos: &Repositories,
    repo_id: &str,
    path: &str,
) -> Result<PreviewMeta, AppError> {
    // A missing file is a 404 page, not a preview page whose embedded content
    // request fails afterwards: the page would claim a size of "?" and only the
    // download link would say what is wrong.
    let size = Some(file_size(repos, repo_id, path).await?);
    let repo_name = repo_name(repos, repo_id).await?;
    Ok(PreviewMeta { repo_name, size })
}

/// Resolve a file's size from the FS tree without downloading its content.
pub async fn file_size(repos: &Repositories, repo_id: &str, path: &str) -> Result<i64, AppError> {
    let head_root_id = crate::fs::core::repo_head(repos, repo_id)
        .await?
        .require_root()?;
    let parent_path = parent_path_from(path);
    let file_name = basename(path);

    if parent_path == "/" {
        let dir_data = crate::fs::core::read_fs_dir_data(repos, repo_id, &head_root_id)
            .await
            .map_err(|e| AppError::Internal(format!("read parent failed: {e}")))?;
        return dir_data
            .dirents
            .iter()
            .find(|d| d.name == file_name)
            .map(|d| d.size)
            .ok_or_else(|| AppError::NotFound("File not found".to_string()));
    }

    let parent_fs_id =
        match crate::fs::core::resolve_fs_id(repos, repo_id, &head_root_id, parent_path).await {
            Ok(id) => id,
            // Match the variant, not its `Display` text: `AppError::NotFound`
            // renders with a "not found: " prefix, so a prefix test on the string
            // turns every missing parent into a 500.
            Err(AppError::NotFound(_)) => {
                return Err(AppError::NotFound("File not found".to_string()));
            }
            Err(e) => {
                return Err(AppError::Internal(format!("resolve parent failed: {e}")));
            }
        };

    let dir_data = crate::fs::core::read_fs_dir_data(repos, repo_id, &parent_fs_id)
        .await
        .map_err(|e| AppError::Internal(format!("read parent failed: {e}")))?;
    dir_data
        .dirents
        .iter()
        .find(|d| d.name == file_name)
        .map(|d| d.size)
        .ok_or_else(|| AppError::NotFound("File not found".to_string()))
}

/// Read at most `max_bytes` of a file for a text preview, through the same
/// truncating block reader thumbnails use.
pub async fn read_preview(
    repos: &Repositories,
    block_store: &DynBlockStorage,
    repo_id: &str,
    path: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, AppError> {
    Downloader::download_file_limited(repos, repo_id, path, block_store, None, max_bytes).await
}

/// Full path of one dirent in a listing: `dir_path` joined with the entry name,
/// root as `/name`.
pub fn entry_full_path(dir_path: &str, name: &str) -> String {
    if dir_path == "/" {
        format!("/{name}")
    } else {
        format!("{}/{}", dir_path.trim_end_matches('/'), name)
    }
}
