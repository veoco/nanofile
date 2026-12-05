use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::Request,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;

use crate::AppState;
use crate::handler::{MAX_SMALL_BODY_BYTES, ok_json, read_body_limited};
use crate::middleware::auth::AuthUser;
use crate::middleware::repo_extractor::{RepoPathRead, RepoPathWrite};
use crate::service::fs::trash as trash_service;
use base::error::AppError;
use infra::common::util::timestamp_rfc3339;

#[derive(Deserialize)]
pub struct Trash2Query {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
}

#[derive(Deserialize)]
pub struct TrashQuery {
    pub cursor: Option<i64>,
    pub limit: Option<u32>,
}

#[derive(Deserialize)]
pub struct SearchTrashQuery {
    pub q: Option<String>,
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub op_users: Option<String>,
    pub time_from: Option<i64>,
    pub time_to: Option<i64>,
    pub suffixes: Option<String>,
}

type RevertTrashBody = HashMap<String, Vec<String>>;

#[derive(Deserialize)]
pub struct CleanTrashBody {
    pub keep_days: Option<i64>,
}

#[derive(Deserialize)]
pub struct RestoreDeletedRepoBody {
    pub repo_id: String,
}

pub async fn list_trash2(
    access: RepoPathRead,
    State(state): State<Arc<AppState>>,
    Query(query): Query<Trash2Query>,
) -> Result<Json<serde_json::Value>, AppError> {
    let repo_id = &access.repo_id;

    let page = query.page.unwrap_or(1);
    let per_page = query.per_page.unwrap_or(50);

    let result = serde_json::to_value(
        state
            .trash_service()
            .list_trash2(repo_id, page, per_page)
            .await?,
    )?;

    Ok(Json(result))
}

pub async fn search_trash(
    access: RepoPathRead,
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchTrashQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let repo_id = &access.repo_id;

    let page = query.page.unwrap_or(1);
    let per_page = query.per_page.unwrap_or(50);

    let result = serde_json::to_value(
        trash_service::search_trash(
            state.db.as_ref(),
            repo_id,
            query.q.as_deref().unwrap_or(""),
            page,
            per_page,
            query.op_users.as_deref(),
            query.time_from,
            query.time_to,
            query.suffixes.as_deref(),
        )
        .await?,
    )?;

    Ok(Json(result))
}

pub async fn revert_trash(
    access: RepoPathWrite,
    State(state): State<Arc<AppState>>,
    Json(body): Json<RevertTrashBody>,
) -> Result<Json<serde_json::Value>, AppError> {
    let repo_id = &access.repo_id;

    let result = serde_json::to_value(
        state
            .trash_service()
            .restore_trash_items(
                state.db.as_ref(),
                repo_id,
                &access.user.email,
                access.user.user_id,
                body,
                state.config().storage.default_user_quota_bytes,
            )
            .await?,
    )?;

    Ok(Json(result))
}

pub async fn revert_dirents(
    access: RepoPathWrite,
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Result<Json<serde_json::Value>, AppError> {
    let repo_id = &access.repo_id;

    let (_, body) = req.into_parts();
    let bytes = read_body_limited(body, MAX_SMALL_BODY_BYTES).await?;
    let form: HashMap<String, String> = serde_urlencoded::from_bytes(&bytes)
        .map_err(|_| AppError::BadRequest("invalid form data".into()))?;

    let commit_id = form
        .get("commit_id")
        .ok_or_else(|| AppError::BadRequest("commit_id required".into()))?;
    let file_names_str = form.get("file_names").map(|s| s.as_str()).unwrap_or("");

    let paths: Vec<String> = if file_names_str.is_empty() {
        Vec::new()
    } else {
        file_names_str
            .split(':')
            .filter(|n| !n.is_empty())
            .map(|n| n.to_string())
            .collect()
    };

    let result = serde_json::to_value(
        state
            .trash_service()
            .restore_dirents(
                state.db.as_ref(),
                repo_id,
                &access.user.email,
                access.user.user_id,
                commit_id,
                paths,
                state.config().storage.default_user_quota_bytes,
            )
            .await?,
    )?;

    Ok(Json(result))
}

pub async fn clean_trash(
    access: RepoPathWrite,
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Result<Json<serde_json::Value>, AppError> {
    let repo_id = &access.repo_id;

    let keep_days = parse_clean_trash_body(req).await?;

    state
        .trash_service()
        .clean_trash(state.db.as_ref(), repo_id, access.user.user_id, keep_days)
        .await?;

    Ok(ok_json())
}

async fn parse_clean_trash_body(req: Request<Body>) -> Result<Option<i64>, AppError> {
    let (_, body) = req.into_parts();
    let bytes = read_body_limited(body, MAX_SMALL_BODY_BYTES).await?;
    Ok(serde_json::from_slice::<CleanTrashBody>(&bytes)
        .ok()
        .and_then(|b| b.keep_days))
}

pub async fn list_trash(
    access: RepoPathRead,
    State(state): State<Arc<AppState>>,
    Query(query): Query<TrashQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let repo_id = &access.repo_id;

    let limit = query.limit.unwrap_or(50);

    let result = serde_json::to_value(
        state
            .trash_service()
            .list_trash_cursor(repo_id, query.cursor, limit)
            .await?,
    )?;

    Ok(Json(result))
}

/// GET /api/v2.1/deleted-repos/ — the libraries in the caller's trash, as a bare
/// JSON array matching seahub's `DeletedRepos.get` (`Response(trashs_json)`), which
/// the web UI's deleted-libraries view reads.
pub async fn list_deleted_repos(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let repos = state
        .trash_service()
        .list_deleted_repos(auth.user_id, &auth.repo_scope())
        .await?;

    let owner_name = auth.display_name.clone();

    let items: Vec<serde_json::Value> = repos
        .iter()
        .map(|r| {
            serde_json::json!({
                "repo_id": r.repo_id,
                "repo_name": r.repo_name,
                "owner_email": auth.email,
                "owner_name": &owner_name,
                "owner_contact_email": auth.email,
                "head_commit_id": r.head_id,
                "size": r.size,
                "del_time": timestamp_rfc3339(r.del_time),
                "org_id": -1,
                "encrypted": false,
            })
        })
        .collect();

    Ok(Json(serde_json::Value::Array(items)))
}

/// POST /api/v2.1/deleted-repos/ — restore a library from the trash. seahub posts
/// this as a form (`repo_id=…`) and reads `request.POST`; a JSON body is accepted
/// too.
pub async fn restore_deleted_repo(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Result<Json<serde_json::Value>, AppError> {
    let repo_id = parse_repo_id_body(req).await?;

    // The repo id is in the request body, not the URI, so the route-table
    // library ceiling did not see it. A trashed library is not a normal member
    // repo: the usual membership check rejects it, and the restore service
    // checks that the caller is its owner, so only the key ceiling belongs here.
    auth.ensure_repo_allowed(&repo_id, true)?;

    state
        .trash_service()
        .restore_deleted_repo(
            state.db.as_ref(),
            &repo_id,
            auth.user_id,
            state.config().storage.default_user_quota_bytes,
        )
        .await?;

    Ok(ok_json())
}

/// DELETE /api/v2.1/deleted-repos/{repo_id}/ — permanently delete one library
/// from the trash, reclaiming its blocks.
pub async fn purge_deleted_repo(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(repo_id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    state
        .trash_service()
        .purge_deleted_repo(
            state.db.as_ref(),
            &state.block_store,
            &repo_id,
            auth.user_id,
        )
        .await?;
    if let Some(indexer) = state.indexer.as_ref()
        && let Err(e) = indexer.delete_repo_async(&repo_id).await
    {
        // The library is gone either way; a stale document is an index entry the
        // next schema rebuild drops, so this must not fail the purge response.
        tracing::warn!(repo_id = %repo_id, "could not drop a purged library from the index: {e}");
    }

    Ok(ok_json())
}

/// DELETE /api/v2.1/deleted-repos/ — empty the caller's trash.
pub async fn purge_deleted_repos(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let purged = state
        .trash_service()
        .purge_deleted_repos_of_owner(
            state.db.as_ref(),
            &state.block_store,
            auth.user_id,
            &auth.repo_scope(),
        )
        .await?;
    tracing::info!(
        user_id = auth.user_id,
        purged = purged.len(),
        "emptied the library trash"
    );
    if let Some(indexer) = state.indexer.as_ref() {
        for repo_id in &purged {
            if let Err(e) = indexer.delete_repo_async(repo_id).await {
                tracing::warn!(repo_id = %repo_id, "could not drop a purged library from the index: {e}");
            }
        }
    }

    Ok(ok_json())
}

async fn parse_repo_id_body(req: Request<Body>) -> Result<String, AppError> {
    let (_, body) = req.into_parts();
    let bytes = read_body_limited(body, MAX_SMALL_BODY_BYTES).await?;

    let parsed: RestoreDeletedRepoBody =
        crate::handler::json_or_form::parse_json_or_form(&bytes)
            .map_err(|_| AppError::BadRequest("repo_id can not be empty.".into()))?;
    if parsed.repo_id.is_empty() {
        return Err(AppError::BadRequest("repo_id can not be empty.".into()));
    }
    Ok(parsed.repo_id)
}
