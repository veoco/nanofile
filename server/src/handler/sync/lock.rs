use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

use super::{charge_sync_batch_budget, read_sync_batch};
use crate::AppState;
use crate::middleware::auth::SyncRepoWrite;
use base::error::AppError;

#[derive(Deserialize)]
pub struct LockQuery {
    pub p: Option<String>,
}

#[derive(Serialize)]
pub struct LockResponse {
    pub success: bool,
}

#[derive(Serialize)]
pub struct LockedFileEntry {
    pub path: String,
    /// 1 = current user locked the file, 0 = locked by another user.
    pub by_me: i32,
}

#[derive(Deserialize)]
pub struct LockedFilesReq {
    pub repo_id: String,
    pub token: String,
    pub ts: i64,
}

#[derive(Serialize)]
pub struct LockedFilesRes {
    pub repo_id: String,
    pub ts: i64,
    pub locked_files: Vec<LockedFileEntry>,
}

/// Memoized answer for one `(repo_id, token)` pair: locked paths plus `lock_ts`.
type LockedFilesByRequest = HashMap<(String, String), (Vec<(String, i32)>, i64)>;

/// `PUT /seafhttp/repo/{repo_id}/lock-file?p=path`
pub async fn lock_file(
    _auth: SyncRepoWrite,
    State(state): State<Arc<AppState>>,
    Path(repo_id): Path<String>,
    Query(query): Query<LockQuery>,
) -> Result<Json<LockResponse>, AppError> {
    let path = query
        .p
        .as_deref()
        .ok_or_else(|| AppError::BadRequest("path required".into()))?;

    state
        .file_service()
        .lock_file_sync(&repo_id, path, _auth.user_id)
        .await?;

    Ok(Json(LockResponse { success: true }))
}

/// `PUT /seafhttp/repo/{repo_id}/unlock-file?p=path`
pub async fn unlock_file(
    _auth: SyncRepoWrite,
    State(state): State<Arc<AppState>>,
    Path(repo_id): Path<String>,
    Query(query): Query<LockQuery>,
) -> Result<Json<LockResponse>, AppError> {
    let path = query
        .p
        .as_deref()
        .ok_or_else(|| AppError::BadRequest("path required".into()))?;

    state
        .file_service()
        .unlock_file_sync(&repo_id, path, _auth.user_id)
        .await?;

    Ok(Json(LockResponse { success: true }))
}

/// `POST /seafhttp/repo/locked-files`
///
/// Unauthenticated by design like `folder-perm`; the shared body/entry caps,
/// per-address budget and per-request memoization bound the work a caller can
/// cause with entries that only carry repository tokens.
pub async fn list_locked_files_post(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Result<(StatusCode, Json<Vec<LockedFilesRes>>), AppError> {
    charge_sync_batch_budget(&state, addr, &headers, "locked-files")?;
    let requests: Vec<LockedFilesReq> = read_sync_batch(body).await?;

    let svc = state.file_service();
    // One lookup per distinct (repo, token) pair; duplicates only differ by ts.
    let mut resolved: LockedFilesByRequest = HashMap::new();
    let mut results = Vec::with_capacity(requests.len());
    for req in &requests {
        let key = (req.repo_id.clone(), req.token.clone());
        let (files, lock_ts) = if let Some(cached) = resolved.get(&key) {
            cached.clone()
        } else {
            let result = svc
                .get_locked_files_for_repo(&req.repo_id, &req.token)
                .await?;
            resolved.insert(key, result.clone());
            result
        };
        results.push(LockedFilesRes {
            repo_id: req.repo_id.clone(),
            ts: lock_ts,
            locked_files: files
                .into_iter()
                .map(|(path, by_me)| LockedFileEntry { path, by_me })
                .collect(),
        });
    }

    Ok((StatusCode::OK, Json(results)))
}

pub fn lock_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/{repo_id}/lock-file", axum::routing::put(lock_file))
        .route("/{repo_id}/unlock-file", axum::routing::put(unlock_file))
        .route("/locked-files", axum::routing::post(list_locked_files_post))
}
