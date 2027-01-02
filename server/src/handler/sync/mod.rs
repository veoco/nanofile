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

use axum::{Router, http::HeaderMap};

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

/// Largest JSON batch accepted by the unauthenticated metadata reads
/// (`folder-perm`, `locked-files`). Both take one entry per library the client
/// syncs, so a thousand is far beyond any real batch while bounding the token
/// lookups an anonymous caller can trigger in one request.
pub(crate) const MAX_SYNC_BATCH_ENTRIES: usize = 1000;

/// Per-client-address request budget for those two reads, per minute.
///
/// They are intentionally unauthenticated (seaf-daemon sends its repository
/// tokens in the body), so without a budget one address can keep a stream of
/// thousand-entry token probes running. The limit is generous for a client that
/// batches once per sync cycle and independent of the login/search budgets.
pub(crate) const SYNC_BATCH_PER_IP_PER_MINUTE: u32 = 120;

/// Read and parse an unauthenticated JSON batch under the shared body and entry
/// caps. Callers pass their own `(repo_id, token, ts)` element type.
pub(crate) async fn read_sync_batch<T: serde::de::DeserializeOwned>(
    body: axum::body::Body,
) -> Result<Vec<T>, AppError> {
    let bytes =
        crate::handler::read_body_limited(body, crate::handler::MAX_SMALL_BODY_BYTES).await?;
    let entries: Vec<T> = serde_json::from_slice(&bytes)
        .map_err(|e| AppError::BadRequest(format!("invalid JSON: {e}")))?;
    if entries.len() > MAX_SYNC_BATCH_ENTRIES {
        return Err(AppError::BadRequest(format!(
            "too many entries in one request: {} (limit {MAX_SYNC_BATCH_ENTRIES})",
            entries.len()
        )));
    }
    Ok(entries)
}

/// Charge one request to the caller's address budget for an unauthenticated
/// sync batch read. Keyed by endpoint and client address, so the two lists do
/// not consume each other's budget and a forwarded client is charged separately.
pub(crate) fn charge_sync_batch_budget(
    state: &AppState,
    addr: std::net::SocketAddr,
    headers: &HeaderMap,
    endpoint: &str,
) -> Result<(), AppError> {
    let client_ip = crate::middleware::effective_client_ip(
        &addr,
        headers,
        &state.config().server.trusted_proxies,
        state.config().server.trust_cf_connecting_ip,
    );
    if state
        .sync_batch_limiter
        .check_and_record(&format!("{endpoint}:{client_ip}"))
    {
        Ok(())
    } else {
        Err(AppError::TooManyRequests)
    }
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
