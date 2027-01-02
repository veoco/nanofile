use axum::{
    Json,
    extract::{Query, State},
};
use serde::Deserialize;
use std::sync::Arc;

use crate::AppState;
use crate::middleware::auth::AuthUser;
use crate::service::fs::search::{MAX_SEARCH_PAGE, MAX_SEARCH_PER_PAGE, SearchRequest};
use crate::service::fs::search_filters::{
    parse_obj_type, parse_optional_i64, parse_optional_u64, parse_sort, parse_suffixes,
};
use base::error::AppError;

#[derive(Deserialize)]
pub struct SearchQuery {
    pub q: Option<String>,
    pub per_page: Option<i32>,
    pub page: Option<i32>,
    pub search_repo: Option<String>,
    pub search_filename_only: Option<bool>,
    /// Repo-absolute directory to restrict the search to; requires `search_repo`
    /// to name one library.
    pub search_path: Option<String>,
    /// `file` or `dir`.
    pub obj_type: Option<String>,
    /// Seahub file-type category: `all`, `text`, `image`, `video`, `audio`,
    /// `document`, `pdf` or `custom`.
    pub search_ftypes: Option<String>,
    /// File extension filter as sent by some clients (comma-separated).
    pub ftype: Option<String>,
    /// Custom extension list for `search_ftypes=custom` (comma-separated).
    pub input_fexts: Option<String>,
    pub time_from: Option<String>,
    pub time_to: Option<String>,
    pub size_from: Option<String>,
    pub size_to: Option<String>,
    pub with_permission: Option<bool>,
    /// `relevance` (default) or `modified`.
    pub sort: Option<String>,
}

#[derive(serde::Serialize)]
pub struct SearchResponse {
    pub results: Vec<serde_json::Value>,
    pub total: i32,
    pub has_more: bool,
    /// The shared 200-hit budget was reached; `total` is a lower bound.
    pub total_capped: bool,
    /// Library and file-type counts used by the grouped UI and filter rail.
    pub facets: crate::service::fs::search::SearchFacets,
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
    state
        .permission_service()
        .check_repo_read(&query.repo_id, auth.user_id)
        .await?;
    // Filename-only, single-repo: collect the whole (budgeted) match set and shape it below,
    // rather than asking for a "page" merely to discard its pagination.
    let hits = svc
        .collect_hits(&SearchRequest {
            q: &q,
            user_id: auth.user_id,
            sort: crate::service::fs::search::SearchSort::Relevance,
            search_repo: Some(&query.repo_id),
            filename_only: true,
            repo_scope: &auth.repo_scope(),
            path_prefix: None,
            obj_type: None,
            suffixes: None,
            time_from: None,
            time_to: None,
            size_from: None,
            size_to: None,
            with_permission: false,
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

    let obj_type = parse_obj_type(query.obj_type.as_deref())?;
    let time_from = parse_optional_i64(query.time_from.as_deref(), "time_from")?;
    let time_to = parse_optional_i64(query.time_to.as_deref(), "time_to")?;
    let size_from = parse_optional_u64(query.size_from.as_deref(), "size_from")?;
    let size_to = parse_optional_u64(query.size_to.as_deref(), "size_to")?;
    let suffixes = parse_suffixes(
        query.search_ftypes.as_deref(),
        query.ftype.as_deref(),
        query.input_fexts.as_deref(),
    )?;
    let sort = parse_sort(query.sort.as_deref())?;

    let rl_key = format!("search:{}", auth.user_id);
    if !state.auth_limiters.search.check_and_record(&rl_key) {
        return Err(AppError::TooManyRequests);
    }

    let svc = state.search_service();
    let scope = auth.repo_scope();
    let search_repo = query
        .search_repo
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let scope_keyword = search_repo
        .map(str::to_ascii_lowercase)
        .filter(|s| matches!(s.as_str(), "all" | "mine" | "shared" | "group" | "public"));
    let single_repo = match search_repo {
        Some(repo_id) if scope_keyword.is_none() => Some(repo_id),
        _ => None,
    };

    // The reference server checks the library first (404) and only then the
    // caller's permission (403).
    if let Some(repo_id) = single_repo {
        if !svc.repo_exists(repo_id).await? {
            return Err(AppError::NotFound("Library not found.".into()));
        }
        auth.ensure_repo_allowed(repo_id, false)?;
        state
            .permission_service()
            .check_repo_read(repo_id, auth.user_id)
            .await?;
    }

    let path_prefix = match query
        .search_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(path) => {
            let Some(repo_id) = single_repo else {
                return Err(AppError::BadRequest(
                    "search_path requires a single library.".into(),
                ));
            };
            let normalized = base::sanitize::canonicalize_path(path)
                .map_err(|e| AppError::BadRequest(format!("Invalid search_path: {e}")))?;
            let normalized = normalized.trim_end_matches('/').to_string();
            if normalized.is_empty() || normalized == "/" {
                None
            } else {
                if !svc.dir_exists(repo_id, &normalized).await? {
                    return Err(AppError::NotFound("Directory not found.".into()));
                }
                Some(normalized)
            }
        }
    };

    // An empty query is a valid, empty result (seahub answers 200, not 400), but
    // it is still a search for every other purpose: filter parsing, rate
    // limiting and the library/path checks above all run first, so a malformed
    // filter or an exhausted budget cannot be hidden behind `q=`. Only the
    // actual index query is skipped.
    if q.is_empty() {
        return Ok(Json(SearchResponse {
            results: Vec::new(),
            total: 0,
            has_more: false,
            total_capped: false,
            facets: crate::service::fs::search::SearchFacets::default(),
        }));
    }

    let page_result = svc
        .search(
            &SearchRequest {
                q: &q,
                user_id: auth.user_id,
                sort,
                search_repo,
                filename_only: search_filename_only,
                repo_scope: &scope,
                path_prefix: path_prefix.as_deref(),
                obj_type,
                suffixes: suffixes.as_deref(),
                time_from,
                time_to,
                size_from,
                size_to,
                with_permission: query.with_permission.unwrap_or(false),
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
        total_capped: page_result.capped,
        facets: page_result.facets,
    }))
}

#[derive(Deserialize)]
pub struct SearchSuggestQuery {
    pub q: Option<String>,
    /// Restrict suggestions to one library; absent searches every accessible library.
    pub repo_id: Option<String>,
    pub limit: Option<i32>,
}

/// `GET /api/search/suggest/` — filename suggestions for the search box.
///
/// This is a Nanofile-only route: it reads only the filename field, never content,
/// so it stays cheap enough for a debounced keystroke.
pub async fn suggest(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchSuggestQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let q = query.q.unwrap_or_default().trim().to_string();
    if q.is_empty() {
        return Ok(Json(serde_json::json!({ "suggestions": [] })));
    }
    let limit = query.limit.unwrap_or(8).clamp(1, 10);
    let rl_key = format!("search:{}", auth.user_id);
    if !state.auth_limiters.search.check_and_record(&rl_key) {
        return Err(AppError::TooManyRequests);
    }

    let svc = state.search_service();
    if let Some(repo_id) = query.repo_id.as_deref().filter(|id| !id.is_empty()) {
        if !svc.repo_exists(repo_id).await? {
            return Err(AppError::NotFound("Library not found.".into()));
        }
        auth.ensure_repo_allowed(repo_id, false)?;
        state
            .permission_service()
            .check_repo_read(repo_id, auth.user_id)
            .await?;
    }
    let suggestions = svc
        .suggest(
            &q,
            auth.user_id,
            query.repo_id.as_deref().filter(|id| !id.is_empty()),
            &auth.repo_scope(),
            limit as usize,
        )
        .await?;
    Ok(Json(serde_json::json!({ "suggestions": suggestions })))
}
