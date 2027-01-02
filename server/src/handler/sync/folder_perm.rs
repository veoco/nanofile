use axum::{
    Json, Router,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

use super::{charge_sync_batch_budget, read_sync_batch};
use crate::AppState;
use base::error::AppError;

/// Individual permission entry (path + permission level).
#[derive(Serialize, Deserialize)]
pub struct PermEntry {
    pub path: String,
    pub permission: String,
}

/// A single request from the daemon for a specific repo.
#[derive(Deserialize)]
pub struct FolderPermReq {
    pub repo_id: String,
    pub token: String,
    pub ts: i64,
}

/// A single response entry — mirrors original seafile-server format.
#[derive(Serialize)]
pub struct FolderPermRes {
    pub repo_id: String,
    pub ts: i64,
    #[serde(rename = "user_perms")]
    pub user_perms: Vec<PermEntry>,
    #[serde(rename = "group_perms")]
    pub group_perms: Vec<PermEntry>,
}

/// `POST /seafhttp/repo/folder-perm`
///
/// Unauthenticated by design: seaf-daemon sends one `(repo_id, token)` pair per
/// library in the body. The body cap, entry cap, per-address budget and
/// per-request memoization keep that from becoming anonymous database work.
pub async fn folder_perm_post(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Result<(StatusCode, Json<Vec<FolderPermRes>>), AppError> {
    charge_sync_batch_budget(&state, addr, &headers, "folder-perm")?;
    let requests: Vec<FolderPermReq> = read_sync_batch(body).await?;

    let svc = state.sync_service();
    // Repeated (repo, token) pairs in one batch yield the same answer; ask the
    // resolver once instead of once per entry.
    let mut resolved: HashMap<(String, String), (bool, String)> = HashMap::new();
    let mut results = Vec::with_capacity(requests.len());
    for req in &requests {
        let key = (req.repo_id.clone(), req.token.clone());
        let (valid, permission) = if let Some(cached) = resolved.get(&key) {
            cached.clone()
        } else {
            let result = svc.folder_perm_for_repo(&req.repo_id, &req.token).await?;
            let value = (result.valid, result.permission);
            resolved.insert(key, value.clone());
            value
        };
        let user_perms = if valid {
            vec![PermEntry {
                path: "/".to_string(),
                permission,
            }]
        } else {
            vec![]
        };

        results.push(FolderPermRes {
            repo_id: req.repo_id.clone(),
            ts: req.ts,
            user_perms,
            group_perms: vec![],
        });
    }

    Ok((StatusCode::OK, Json(results)))
}

pub fn folder_perm_routes() -> Router<Arc<AppState>> {
    Router::new().route("/folder-perm", axum::routing::post(folder_perm_post))
}
