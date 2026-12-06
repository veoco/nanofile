pub mod accessible_repos;
pub mod block;
pub mod commit;
pub mod folder_perm;
pub mod fs;
pub mod head_commits;
pub mod jwt_token;
pub mod lock;
pub mod permission;
pub mod protocol;
pub mod quota;

use axum::Router;

use crate::AppState;
use base::error::AppError;
use std::sync::Arc;

/// Largest id list one sync request may name. The `recv-fs` entry budget is the
/// same order, so no real client asks for more objects than one pack carries.
pub(crate) const MAX_SYNC_ID_LIST: usize = 32_768;

/// Cap and deduplicate an id list before any per-id work.
///
/// Sync clients post lists of content-addressed ids as plain JSON or form data.
/// A repeated id is legal input but would multiply the work of every caller that
/// loops over the list (`pack-fs` compresses each listed id) while the database
/// `IN` folds the duplicates into a single row.
pub(crate) fn cap_and_dedupe_ids(ids: Vec<String>) -> Result<Vec<String>, AppError> {
    if ids.len() > MAX_SYNC_ID_LIST {
        return Err(AppError::BadRequest(format!(
            "too many ids in one request: {} (limit {MAX_SYNC_ID_LIST})",
            ids.len()
        )));
    }
    let mut seen = std::collections::HashSet::with_capacity(ids.len());
    Ok(ids
        .into_iter()
        .filter(|id| seen.insert(id.clone()))
        .collect())
}

pub fn sync_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/seafhttp/protocol-version",
            axum::routing::get(protocol::protocol_version),
        )
        .nest("/seafhttp/repo", commit::commit_routes())
        .nest("/seafhttp/repo", fs::fs_routes())
        .nest("/seafhttp/repo", block::block_routes())
        .nest("/seafhttp/repo", permission::permission_routes())
        .nest("/seafhttp/repo", jwt_token::jwt_token_routes())
        .nest("/seafhttp/repo", quota::quota_routes())
        .nest("/seafhttp/repo", lock::lock_routes())
        .nest("/seafhttp/repo", folder_perm::folder_perm_routes())
        .nest("/seafhttp", accessible_repos::accessible_repos_routes())
        .route(
            "/seafhttp/repo/head-commits-multi/",
            axum::routing::post(head_commits::head_commits_multi),
        )
}

#[cfg(test)]
mod tests {
    use super::cap_and_dedupe_ids;

    #[test]
    fn id_lists_are_deduped_in_order() {
        let ids =
            cap_and_dedupe_ids(vec!["a".to_string(), "b".to_string(), "a".to_string()]).unwrap();
        assert_eq!(ids, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn id_lists_over_the_cap_are_refused() {
        let ids = vec!["a".to_string(); super::MAX_SYNC_ID_LIST + 1];
        assert!(cap_and_dedupe_ids(ids).is_err());
    }
}
