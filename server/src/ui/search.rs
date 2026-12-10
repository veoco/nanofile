use crate::filters;
use askama::Template;
use axum::{
    extract::{Query, State},
    response::Html,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::AppState;
use crate::domain::permission::RepoScope;
use crate::i18n::I18n;
use crate::service::fs::search::{FileSearchResult, SearchRequest};
use crate::ui::files::format_size;
use base::error::AppError;

use super::auth_extractor::WebUser;

#[derive(Template)]
#[template(path = "search.html")]
pub struct SearchTemplate {
    pub urls: &'static crate::static_assets::TemplateUrls,
    pub t: &'static I18n,
    pub user_email: String,
    pub is_admin: bool,
    pub query: String,
    pub active_page: &'static str,
    pub results: Vec<SearchResultItem>,
    pub total: i32,
    pub has_more: bool,
    /// The result set hit the shared 200-hit budget.
    pub total_capped: bool,
    pub per_page: i32,
    pub current_page: i32,
    pub search_filename_only: bool,
    /// Scope filter value: empty for all, or `mine`/`shared`/`public`.
    pub search_repo: String,
    /// Type filter value: empty for all, or `file`/`dir`.
    pub search_obj_type: String,
    /// File-type category: empty for all, or text/image/video/audio/document/pdf.
    pub search_ftypes: String,
    /// Time preset: empty for any, or day/week/month/year.
    pub search_time_range: String,
    /// Size preset: empty for any, or small/medium/large.
    pub search_size_range: String,
    /// Extra extensions typed into the advanced panel.
    pub search_input_fexts: String,
    /// Repo-absolute directory the page is scoped to, when entered from a folder.
    pub search_path: String,
    /// Library id the page is scoped to, when entered from a library/folder.
    pub search_repo_id: String,
    /// Display name of `search_repo_id`, empty when there is no library scope.
    pub search_repo_name: String,
    /// Result order: empty for relevance, or `modified`.
    pub search_sort: String,
    /// At least one returned hit is approximate (OCR-tolerant fallback).
    pub has_approximate: bool,
    pub left_panel_repos: Vec<crate::service::repo::service::LeftPanelRepo>,
    pub sharing_enabled: bool,
    pub current_repo_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SearchResultItem {
    pub repo_id: String,
    pub repo_name: String,
    pub name: String,
    pub oid: String,
    pub last_modified: i64,
    #[serde(skip)]
    pub size_display: String,
    pub fullpath: String,
    pub size: i64,
    pub is_dir: bool,
    /// URL for the directory containing this file (or the directory itself).
    #[serde(skip)]
    pub dir_url: String,
    /// HTML snippet with `<mark>` highlighting; empty for a filename-only match.
    pub content_highlight: String,
    /// File name with the matching terms in `<mark>`, or empty when none matched.
    pub name_highlight: String,
    /// `filename`, `content` or `tag`.
    pub match_type: String,
    /// Image thumbnail URL, empty when the result has none.
    pub thumbnail_url: String,
    /// URL for the directory containing the file (the folder itself for a directory).
    pub parent_url: String,
    /// Direct download URL for a file result; empty for a folder.
    #[serde(skip)]
    pub download_url: String,
}

impl From<FileSearchResult> for SearchResultItem {
    fn from(hit: FileSearchResult) -> Self {
        let target_path = if hit.is_dir {
            hit.fullpath.as_str()
        } else {
            infra::common::util::parent_path_from(&hit.fullpath)
        };
        let parent_url = format!("/libraries/{}/files{}", hit.repo_id, target_path);
        let download_url = if hit.is_dir {
            String::new()
        } else {
            format!(
                "/repos/{}/files/{}?dl=1",
                hit.repo_id,
                crate::service::urls::encode_repo_path(&hit.fullpath)
            )
        };
        Self {
            repo_id: hit.repo_id,
            repo_name: hit.repo_name,
            name: hit.name,
            oid: hit.oid,
            last_modified: hit.last_modified,
            // Only the page renders a human-readable size; the JSON endpoints send bytes.
            size_display: format_size(hit.size),
            fullpath: hit.fullpath,
            size: hit.size,
            is_dir: hit.is_dir,
            dir_url: hit.dir_url,
            content_highlight: hit.content_highlight,
            name_highlight: hit.name_highlight,
            match_type: hit.match_type,
            thumbnail_url: hit.thumbnail_url,
            parent_url,
            download_url,
        }
    }
}

#[derive(Deserialize)]
pub struct SearchQuery {
    pub q: Option<String>,
    /// When true, search filenames only; absent or false searches content too.
    pub search_filename_only: Option<bool>,
    /// Library scope: empty/all, mine, shared or public.
    pub search_repo: Option<String>,
    /// Object type: empty/all, file or dir.
    pub obj_type: Option<String>,
    /// File-type category; see [`crate::service::fs::search_filters`].
    pub search_ftypes: Option<String>,
    /// Named time preset (day/week/month/year).
    pub time_range: Option<String>,
    /// Named size preset (small/medium/large).
    pub size_range: Option<String>,
    /// Comma/space separated custom extensions.
    pub input_fexts: Option<String>,
    /// Repo-absolute directory filter, used together with `search_repo_id`.
    pub search_path: Option<String>,
    /// A single library id the search is scoped to (context entry point).
    pub search_repo_id: Option<String>,
    /// Result order: relevance or modified.
    pub sort: Option<String>,
}

fn normalize_choice(raw: Option<&str>, allowed: &[&str]) -> String {
    let value = raw.unwrap_or_default().trim().to_ascii_lowercase();
    allowed
        .iter()
        .find(|allowed| **allowed == value)
        .map(|allowed| (*allowed).to_string())
        .unwrap_or_default()
}

/// GET /search?q=xxx — search page (Web UI).
///
/// The page renders the first page itself and appends further pages from `/api2/search/`, so it
/// shares the one [`crate::service::fs::search::SearchService`] pipeline with that endpoint instead
/// of walking the tree a second way.
pub async fn search_page(
    user: WebUser,
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> Result<Html<String>, AppError> {
    let q = query.q.unwrap_or_default();
    let search_filename_only = query.search_filename_only.unwrap_or(false);
    let search_repo = match query
        .search_repo
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
    {
        "" | "all" => String::new(),
        value @ ("mine" | "shared" | "public" | "group") => value.to_string(),
        _ => String::new(),
    };
    let search_obj_type = normalize_choice(query.obj_type.as_deref(), &["file", "dir", "folder"]);
    let search_obj_type = if search_obj_type == "folder" {
        "dir".to_string()
    } else {
        search_obj_type
    };
    let obj_type = match search_obj_type.as_str() {
        "file" => Some(crate::indexer::FilterObjType::File),
        "dir" => Some(crate::indexer::FilterObjType::Dir),
        _ => None,
    };
    let search_ftypes = normalize_choice(
        query.search_ftypes.as_deref(),
        &["text", "image", "video", "audio", "document", "pdf"],
    );
    let search_time_range = normalize_choice(
        query.time_range.as_deref(),
        &["day", "week", "month", "year"],
    );
    let search_size_range =
        normalize_choice(query.size_range.as_deref(), &["small", "medium", "large"]);
    let search_input_fexts = query
        .input_fexts
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_string();
    let search_repo_id = query
        .search_repo_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or_default()
        .to_string();
    let search_path = query
        .search_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|value| base::sanitize::canonicalize_path(value).ok())
        .map(|value| value.trim_end_matches('/').to_string())
        .filter(|value| !value.is_empty() && value != "/")
        .unwrap_or_default();
    let suffixes = crate::service::fs::search_filters::parse_suffixes(
        Some(search_ftypes.as_str()),
        None,
        Some(search_input_fexts.as_str()),
    )
    .unwrap_or(None);
    let time_from = crate::service::fs::search_filters::time_range_to_from(
        Some(search_time_range.as_str()),
        chrono::Utc::now().timestamp(),
    )
    .unwrap_or(None);
    let (size_from, size_to) =
        crate::service::fs::search_filters::size_range_to_bounds(Some(search_size_range.as_str()))
            .unwrap_or((None, None));
    let search_sort = normalize_choice(query.sort.as_deref(), &["relevance", "modified"]);
    let sort = crate::service::fs::search_filters::parse_sort(Some(search_sort.as_str()))
        .unwrap_or_default();
    let search_repo = if search_repo_id.is_empty() {
        search_repo
    } else {
        search_repo_id.clone()
    };
    let per_page: i32 = 20;
    let current_page: i32 = 1;
    let svc = state.search_service();
    let search_repo_name = if search_repo_id.is_empty()
        || state
            .permission_service()
            .check_repo_read(&search_repo_id, user.user_id)
            .await
            .is_err()
    {
        // No name for a library the caller cannot read: the id came from the URL
        // and must not turn into a name-disclosure oracle.
        String::new()
    } else {
        svc.repo_name(&search_repo_id).await?.unwrap_or_default()
    };

    // The page and `/api2/search/` share one pipeline: the page renders the first
    // page of the same request the JSON endpoint serves, and its infinite scroll
    // appends the following pages. Snippets are materialized by the service only
    // for the page it returns.
    let (results, total, has_more, total_capped) = if q.trim().is_empty() {
        (Vec::new(), 0, false, false)
    } else {
        let page = svc
            .search(
                &SearchRequest {
                    q: &q,
                    user_id: user.user_id,
                    sort,
                    search_repo: (!search_repo.is_empty()).then_some(search_repo.as_str()),
                    filename_only: search_filename_only,
                    // A browser session is not narrowed by a bound API key.
                    repo_scope: &RepoScope::all(),
                    path_prefix: (!search_path.is_empty()).then_some(search_path.as_str()),
                    obj_type,
                    suffixes: suffixes.as_deref(),
                    time_from,
                    time_to: None,
                    size_from,
                    size_to,
                    with_permission: false,
                },
                per_page,
                current_page,
            )
            .await?;
        (page.results, page.total, page.has_more, page.capped)
    };
    let results: Vec<SearchResultItem> = results.into_iter().map(SearchResultItem::from).collect();
    let has_approximate = results.iter().any(|hit| hit.match_type == "approximate");

    let ctx = crate::ui::ctx::build_page_ctx(&state, &user).await?;
    let tpl = SearchTemplate {
        urls: ctx.urls,
        t: ctx.t,
        user_email: ctx.user_email,
        is_admin: ctx.is_admin,
        query: q,
        active_page: "search",
        results,
        total,
        has_more,
        total_capped,
        per_page,
        current_page,
        search_filename_only,
        search_repo,
        search_obj_type,
        search_ftypes,
        search_time_range,
        search_size_range,
        search_input_fexts,
        search_path,
        search_repo_id,
        search_repo_name,
        search_sort,
        has_approximate,
        left_panel_repos: ctx.left_panel_repos,
        sharing_enabled: ctx.sharing_enabled,
        current_repo_id: None,
    };
    let html = tpl
        .render()
        .map_err(|e| AppError::internal(e.to_string()))?;
    Ok(Html(html))
}
