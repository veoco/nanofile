use axum::{
    Json,
    extract::{Query, State},
};
use serde::Deserialize;
use std::sync::Arc;

use crate::AppState;
use crate::middleware::auth::AuthUser;
use crate::service::fs::search::{MAX_SEARCH_PAGE, MAX_SEARCH_PER_PAGE, SearchRequest};
use base::error::AppError;

#[derive(Deserialize)]
pub struct SearchQuery {
    pub q: Option<String>,
    pub per_page: Option<i32>,
    pub page: Option<i32>,
    pub search_repo: Option<String>,
    pub search_filename_only: Option<bool>,
}

#[derive(serde::Serialize)]
pub struct SearchResponse {
    pub results: Vec<serde_json::Value>,
    pub total: i32,
    pub has_more: bool,
}

#[derive(Deserialize)]
pub struct SearchFileQuery {
    pub repo_id: String,
    pub q: String,
}

/// `GET /api/v2.1/search-file/` — files/folders within one repo, in the
/// seahub-compatible `{"data": [{"path","size","mtime","type"}]}` shape where `type`
/// is `"file"`/`"folder"` and `mtime` an ISO-8601 string. Distinct from the legacy
/// repo-spanning `/api2/search/`.
pub async fn search_file(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchFileQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let q = query.q.trim().to_string();
    if q.is_empty() {
        return Err(AppError::BadRequest("q invalid.".into()));
    }

    let rl_key = format!("search:{}", auth.user_id);
    if !state.auth_limiters.search.check_and_record(&rl_key) {
        return Err(AppError::TooManyRequests);
    }

    let svc = state.search_service();
    // The reference server checks the library first (404) and only then the
    // caller's permission (403). Do the same: the repo id arrives in the query
    // string, so the path-based key guard never sees it.
    if !svc.repo_exists(&query.repo_id).await? {
        return Err(AppError::NotFound("Library not found.".into()));
    }
    auth.ensure_repo_allowed(&query.repo_id, false)?;
    // Filename-only, single-repo: collect the whole (budgeted) match set and shape it below,
    // rather than asking for a "page" merely to discard its pagination.
    let hits = svc
        .collect_hits(&SearchRequest {
            q: &q,
            user_id: auth.user_id,
            search_repo: Some(&query.repo_id),
            filename_only: true,
            repo_scope: &auth.repo_scope(),
        })
        .await?;

    let mut data: Vec<serde_json::Value> = hits
        .iter()
        .map(|hit| {
            serde_json::json!({
                "path": hit.fullpath,
                "size": hit.size,
                "mtime": infra::common::util::timestamp_rfc3339(hit.mtime),
                "type": if hit.is_dir { "folder" } else { "file" },
            })
        })
        .collect();

    // Folders first, then files, each sorted by mtime descending (seahub order).
    data.sort_by(|a, b| {
        let (ad, bd) = (a["type"] == "folder", b["type"] == "folder");
        bd.cmp(&ad).then_with(|| {
            b["mtime"]
                .as_str()
                .unwrap_or("")
                .cmp(a["mtime"].as_str().unwrap_or(""))
        })
    });

    Ok(Json(serde_json::json!({ "data": data })))
}

pub async fn search(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<SearchResponse>, AppError> {
    let q = query.q.unwrap_or_default().trim().to_string();
    // Clamp both bounds: `per_page` is client-controlled and feeds an offset
    // calculation, so an unbounded value makes the server do maximal work per request.
    let per_page = query.per_page.unwrap_or(10).clamp(1, MAX_SEARCH_PER_PAGE);
    let page = query.page.unwrap_or(1).clamp(1, MAX_SEARCH_PAGE);
    let search_filename_only = query.search_filename_only.unwrap_or(false);

    let rl_key = format!("search:{}", auth.user_id);
    if !state.auth_limiters.search.check_and_record(&rl_key) {
        return Err(AppError::TooManyRequests);
    }

    let svc = state.search_service();
    let page_result = svc
        .search(
            &SearchRequest {
                q: &q,
                user_id: auth.user_id,
                search_repo: query.search_repo.as_deref(),
                filename_only: search_filename_only,
                repo_scope: &auth.repo_scope(),
            },
            per_page,
            page,
        )
        .await?;

    Ok(Json(SearchResponse {
        // The JSON shape is a client contract (iOS reads `mtime`, the desktop client
        // `last_modified`), so the entry is serialized as-is rather than reshaped.
        results: page_result
            .results
            .into_iter()
            .map(|hit| serde_json::json!(hit))
            .collect(),
        total: page_result.total,
        has_more: page_result.has_more,
    }))
}
