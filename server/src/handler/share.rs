use axum::{Json, Router, extract::State};
use serde::Deserialize;
use std::sync::Arc;

use crate::AppState;
use crate::middleware::auth::AuthUser;
use crate::service::sharing::share;
use base::error::AppError;

#[derive(Deserialize)]
pub struct CreateShareLinkRequest {
    pub repo_id: String,
    pub path: String,
    pub password: Option<String>,
    pub expires_at: Option<i64>,
}

pub fn share_routes() -> Router<Arc<AppState>> {
    Router::new().route(
        "/",
        axum::routing::get(list_share_links).post(create_share_link),
    )
}

pub async fn list_share_links(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<share::ShareLinkInfo>>, AppError> {
    let mut infos = state
        .share_link_service()
        .list_share_links(&state.config().server.site_url, auth.user_id)
        .await?;
    // A share token is a capability URL: never hand one out for a library
    // outside the key's scope.
    let scope = auth.repo_scope();
    infos.retain(|link| scope.allows_read(&link.repo_id));
    Ok(Json(infos))
}

pub async fn create_share_link(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateShareLinkRequest>,
) -> Result<Json<share::ShareLinkInfo>, AppError> {
    crate::middleware::ensure_share_download_enabled(&state)?;
    // The library arrives in the body, so the route-table ceiling never sees it;
    // a read-ceiling key must not mint an anonymous read capability here.
    auth.ensure_repo_allowed(&req.repo_id, true)?;
    let info = state
        .share_link_service()
        .create_share_link(
            &state.config(),
            &req.repo_id,
            &req.path,
            req.password.as_deref(),
            req.expires_at,
            auth.user_id,
            &auth.repo_scope(),
        )
        .await?;
    Ok(Json(info))
}
