use axum::{Json, Router, extract::State};
use std::sync::Arc;

use crate::AppState;
use crate::middleware::auth::SyncAuth;
use base::error::AppError;

/// `GET /seafhttp/accessible-repos`
///
/// The response shape is the fileserver's, not the REST repo shape: SeaDrive
/// parses it with `parse_repo_list()` (see [`crate::service::sync::AccessibleRepo`]).
pub async fn accessible_repos(
    auth: SyncAuth,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<crate::service::sync::AccessibleRepo>>, AppError> {
    // The answer is the presenting token *user's* accessible list, including
    // libraries the token itself is not bound to. That is what the fileserver
    // answers (`server/http-server.c`, `get_accessible_repo_list_cb` walks the
    // user's personal, shared, group and public libraries), and SeaDrive depends
    // on it: it deliberately presents a repository token here
    // (`seadrive-fuse/src/sync-mgr.c`, `update_account_repo_list`) and treats
    // every local library missing from the answer as deleted on the server.
    // Narrowing this to the token's own library would hide every other library.
    let repos = state
        .sync_service()
        .accessible_repos(auth.user_id, &auth.repo_scope())
        .await?;
    Ok(Json(repos))
}

pub fn accessible_repos_routes() -> Router<Arc<AppState>> {
    // The daemon calls `/seafhttp/accessible-repos/?repo_id=…` with a trailing
    // slash (seadrive-fuse sync-mgr.c), while the fileserver also serves the
    // slash-less form. Register both; Axum matches paths exactly.
    Router::new()
        .route("/accessible-repos", axum::routing::get(accessible_repos))
        .route("/accessible-repos/", axum::routing::get(accessible_repos))
}
