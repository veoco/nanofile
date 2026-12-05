//! Trash use cases behind the v2.1 trash and deleted-library endpoints.
//!
//! The handlers only parse their request shape. Wrapping the `fs::core::trash`
//! operations here keeps the last direct filesystem dependency out of `handler`,
//! and it puts the activity entry for a cleanup next to the cleanup it describes.
//! The web pages in `ui` read their rows through the page-level facade at the
//! bottom, so they never import `fs` either.

use sea_orm::DatabaseConnection;
use std::collections::HashMap;

use crate::domain::permission::RepoScope;
use crate::fs::core::trash as core;
use crate::repository::Repositories;
use crate::repository::activity_log;
use base::error::AppError;
use infra::entity::deleted_repo;
use infra::storage::DynBlockStorage;

/// One page of trashed entries for a library (`/api/v2.1/repos/{id}/trash/`).
pub(crate) async fn list_trash2(
    repos: &Repositories,
    repo_id: &str,
    page: u32,
    per_page: u32,
) -> Result<core::TrashListResult, AppError> {
    core::list_trash2(repos, repo_id, page, per_page).await
}

/// Search inside one library's trash.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn search_trash(
    db: &DatabaseConnection,
    repo_id: &str,
    query: &str,
    page: u32,
    per_page: u32,
    op_users: Option<&str>,
    time_from: Option<i64>,
    time_to: Option<i64>,
    suffixes: Option<&str>,
) -> Result<core::TrashListResult, AppError> {
    core::search_trash(
        db, repo_id, query, page, per_page, op_users, time_from, time_to, suffixes,
    )
    .await
}

/// Cursor-based trash listing used by the web trash page.
pub(crate) async fn list_trash_cursor(
    repos: &Repositories,
    repo_id: &str,
    cursor: Option<i64>,
    limit: u32,
) -> Result<core::CursorTrashResult, AppError> {
    core::list_trash_cursor(repos, repo_id, cursor, limit).await
}

/// Restore a map of `commit_id -> paths` from one library's trash.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn restore_trash_items(
    db: &DatabaseConnection,
    repos: &Repositories,
    repo_id: &str,
    modifier: &str,
    user_id: i32,
    restore_map: HashMap<String, Vec<String>>,
    default_quota: u64,
) -> Result<core::RevertResult, AppError> {
    core::restore_trash_items(
        db,
        repos,
        repo_id,
        modifier,
        user_id,
        restore_map,
        default_quota,
    )
    .await
}

/// Restore the named entries of one commit from the trash.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn restore_dirents(
    db: &DatabaseConnection,
    repos: &Repositories,
    repo_id: &str,
    modifier: &str,
    user_id: i32,
    commit_id: &str,
    paths: Vec<String>,
    default_quota: u64,
) -> Result<core::RevertResult, AppError> {
    core::restore_dirents(
        db,
        repos,
        repo_id,
        modifier,
        user_id,
        commit_id,
        paths,
        default_quota,
    )
    .await
}

/// Empty the entries older than `keep_days` and record the cleanup in the
/// activity log. Logging happens here so a caller cannot clean without it.
pub(crate) async fn clean_trash(
    db: &DatabaseConnection,
    repos: &Repositories,
    repo_id: &str,
    user_id: i32,
    keep_days: Option<i64>,
) -> Result<u64, AppError> {
    let cleaned = core::clean_trash(repos, repo_id, keep_days).await?;
    activity_log::log_activity(
        db,
        repo_id,
        "clean-up-trash",
        "repo",
        "/",
        user_id,
        None,
        None,
        None,
        None,
        keep_days,
    )
    .await;
    Ok(cleaned)
}

/// The libraries in the caller's trash.
pub(crate) async fn list_deleted_repos(
    repos: &Repositories,
    user_id: i32,
    scope: &RepoScope,
) -> Result<Vec<deleted_repo::Model>, AppError> {
    core::list_deleted_repos(repos, user_id, scope).await
}

/// Restore one library from the trash.
pub(crate) async fn restore_deleted_repo(
    db: &DatabaseConnection,
    repos: &Repositories,
    repo_id: &str,
    user_id: i32,
    default_quota: u64,
) -> Result<(), AppError> {
    core::restore_deleted_repo(db, repos, repo_id, user_id, default_quota).await
}

/// Permanently delete one library from the trash and reclaim its blocks.
pub(crate) async fn purge_deleted_repo(
    db: &DatabaseConnection,
    repos: &Repositories,
    block_store: &DynBlockStorage,
    repo_id: &str,
    user_id: i32,
) -> Result<(), AppError> {
    core::purge_deleted_repo(db, repos, block_store, repo_id, user_id).await
}

/// Empty every library in the caller's trash that this credential may write to.
pub(crate) async fn purge_deleted_repos_of_owner(
    db: &DatabaseConnection,
    repos: &Repositories,
    block_store: &DynBlockStorage,
    user_id: i32,
    scope: &RepoScope,
) -> Result<Vec<String>, AppError> {
    core::purge_deleted_repos_of_owner(db, repos, block_store, user_id, scope).await
}

// The web trash page is a read-only consumer of the account-wide queries above.
// It gets its own row types so `ui` can render a page without importing `fs`.

/// One page of the caller's trash for the web trash page.
///
/// The row shape mirrors the filesystem engine's `TrashListResult`, minus its
/// `can_search` flag: the engine reports that as a constant `true` and no caller
/// reads it, so the page facade only carries what the page renders.
#[derive(Debug)]
pub struct TrashPage {
    pub items: Vec<TrashRow>,
    pub total_count: i64,
}

/// One trashed file or directory on the web trash page.
#[derive(Debug)]
pub struct TrashRow {
    pub obj_name: String,
    pub parent_dir: String,
    /// Unix seconds; the page renders it in the viewer's timezone.
    pub deleted_time_ts: i64,
    pub commit_id: String,
    pub is_dir: bool,
    pub size: i64,
    pub repo_id: String,
    pub repo_name: String,
}

/// One library in the caller's trash, as the deleted-libraries tab lists it.
#[derive(Debug)]
pub struct TrashRepoRow {
    pub repo_id: String,
    pub repo_name: String,
    pub size: i64,
    pub del_time: i64,
}

/// One page of the caller's trash across every library they can access.
///
/// Pagination and the page-size clamp stay in the filesystem engine; only the
/// row shape is adapted here.
pub async fn list_for_user(
    db: &DatabaseConnection,
    repos: &Repositories,
    user_id: i32,
    page: u32,
    per_page: u32,
) -> Result<TrashPage, AppError> {
    let result = core::list_trash_for_user(db, repos, user_id, page, per_page).await?;
    Ok(page_from_result(result))
}

/// Search the caller's trash across every library they can access.
///
/// The page has a free-text query only, so the endpoint's optional time and
/// suffix filters stay unset.
pub async fn search_for_user(
    db: &DatabaseConnection,
    repos: &Repositories,
    user_id: i32,
    query: &str,
    page: u32,
    per_page: u32,
) -> Result<TrashPage, AppError> {
    let result =
        core::search_trash_for_user(db, repos, user_id, query, page, per_page, None, None, None)
            .await?;
    Ok(page_from_result(result))
}

/// The libraries in the caller's trash, newest deletion first.
pub async fn deleted_repos(
    repos: &Repositories,
    user_id: i32,
    scope: &RepoScope,
) -> Result<Vec<TrashRepoRow>, AppError> {
    let rows = core::list_deleted_repos(repos, user_id, scope).await?;
    Ok(rows
        .into_iter()
        .map(|row| TrashRepoRow {
            repo_id: row.repo_id,
            repo_name: row.repo_name,
            size: row.size,
            del_time: row.del_time,
        })
        .collect())
}

fn page_from_result(result: core::TrashListResult) -> TrashPage {
    TrashPage {
        items: result
            .items
            .into_iter()
            .map(|entry| TrashRow {
                obj_name: entry.obj_name,
                parent_dir: entry.parent_dir,
                deleted_time_ts: entry.deleted_time_ts,
                commit_id: entry.commit_id,
                is_dir: entry.is_dir,
                size: entry.size,
                repo_id: entry.repo_id,
                repo_name: entry.repo_name,
            })
            .collect(),
        total_count: result.total_count,
    }
}
