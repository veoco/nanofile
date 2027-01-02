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
use crate::service::fs::search::{
    FileSearchResult, MAX_SEARCH_PAGE, SearchBreadcrumb, SearchFacets, SearchPage, SearchRequest,
};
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
    /// At least one result row is rendered on the current page.
    pub has_results: bool,
    pub total: i32,
    /// The result set hit the shared 200-hit budget.
    pub total_capped: bool,
    pub per_page: i32,
    pub current_page: i32,
    pub total_pages: i32,
    pub page_from: i32,
    pub page_to: i32,
    /// Previous/next page URLs; empty when the control is disabled.
    pub prev_url: String,
    pub next_url: String,
    pub page_links: Vec<PageLink>,
    pub search_filename_only: bool,
    /// Scope filter value: empty for all, or `mine`/`shared`/`public`.
    pub search_scope: String,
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
    /// Sort links for the segmented control; both carry the active filters.
    pub sort_relevance_url: String,
    pub sort_modified_url: String,
    /// At least one returned hit is approximate (OCR-tolerant fallback).
    pub has_approximate: bool,
    /// Accessible libraries with the current query's hit count.
    pub library_filters: Vec<LibraryFilter>,
    /// File-type buckets with the current query's hit count.
    pub file_type_filters: Vec<FileTypeFilter>,
    /// Any non-default filter, scope or folder context is active.
    pub filter_active: bool,
    pub left_panel_repos: Vec<crate::service::repo::service::LeftPanelRepo>,
    pub sharing_enabled: bool,
    pub current_repo_id: Option<String>,
}

/// One numbered page in the result pager.
#[derive(Debug, Clone)]
pub struct PageLink {
    pub number: i32,
    pub url: String,
    pub current: bool,
}

/// One library choice in the right-side filter rail.
#[derive(Debug, Clone)]
pub struct LibraryFilter {
    pub id: String,
    pub name: String,
    pub count: i32,
    pub selected: bool,
}

/// One file-type choice in the right-side filter rail.
#[derive(Debug, Clone)]
pub struct FileTypeFilter {
    pub kind: String,
    pub count: i32,
    pub selected: bool,
}

#[derive(Debug, Serialize, Clone)]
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
    /// HTML snippet with `<mark>` highlighting; empty for a filename-only match.
    pub content_highlight: String,
    /// File name with the matching terms in `<mark>`, or empty when none matched.
    pub name_highlight: String,
    /// `filename`, `content` or `tag`.
    pub match_type: String,
    /// Image thumbnail URL, empty when the result has none.
    pub thumbnail_url: String,
    /// URL that opens the file itself, or the folder for a directory.
    pub open_url: String,
    /// Clickable folder path from the library root to the parent directory.
    pub breadcrumbs: Vec<SearchBreadcrumb>,
}

impl From<FileSearchResult> for SearchResultItem {
    fn from(hit: FileSearchResult) -> Self {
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
            content_highlight: hit.content_highlight,
            name_highlight: hit.name_highlight,
            match_type: hit.match_type,
            thumbnail_url: hit.thumbnail_url,
            open_url: hit.open_url,
            breadcrumbs: hit.breadcrumbs,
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
    /// One-based result page; absent means the first page.
    pub page: Option<i32>,
}

fn normalize_choice(raw: Option<&str>, allowed: &[&str]) -> String {
    let value = raw.unwrap_or_default().trim().to_ascii_lowercase();
    allowed
        .iter()
        .find(|allowed| **allowed == value)
        .map(|allowed| (*allowed).to_string())
        .unwrap_or_default()
}

/// Characters left unencoded in a query-string value (the same conservative
/// set used for path segments). Page links are ordinary anchors, so they must
/// be shareable and must not depend on JavaScript.
const QUERY_VALUE_SAFE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

fn encode_query_value(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, QUERY_VALUE_SAFE).to_string()
}

/// Build a real, shareable search URL from filter parameters. Keeping URL
/// construction in one place means the pager and the sort control cannot drift.
fn search_href(base: &[(String, String)]) -> String {
    let parts: Vec<String> = base
        .iter()
        .map(|(key, value)| format!("{}={}", encode_query_value(key), encode_query_value(value)))
        .collect();
    if parts.is_empty() {
        "/search/".to_string()
    } else {
        format!("/search/?{}", parts.join("&"))
    }
}

/// Build a real, shareable URL for one result page. `page=1` is omitted so the
/// first page has one canonical URL.
fn page_href(base: &[(String, String)], page: i32) -> String {
    if page <= 1 {
        return search_href(base);
    }
    let mut parts = base.to_vec();
    parts.push(("page".to_string(), page.to_string()));
    search_href(&parts)
}

/// GET /search?q=xxx — search page (Web UI).
///
/// The page renders the requested `?page=N` itself, so pager links are real URLs and Back can
/// rebuild the same list; it shares the one
/// [`crate::service::fs::search::SearchService`] pipeline with the JSON endpoint instead of walking
/// the tree a second way.
pub async fn search_page(
    user: WebUser,
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> Result<Html<String>, AppError> {
    let q = query.q.unwrap_or_default();
    let search_filename_only = query.search_filename_only.unwrap_or(false);
    let search_scope = match query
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
    // A path filter needs one explicit library, exactly as the API requires.
    // Ignore a hand-edited search_path when no library is selected instead of
    // applying a directory prefix across every library the caller can read.
    let search_path = if search_repo_id.is_empty() {
        String::new()
    } else {
        search_path
    };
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
    // A specific library wins over the scope shortcut. The UI keeps the two
    // controls mutually exclusive; a hand-edited URL that sets both still has a
    // deterministic meaning.
    let search_repo_owned = if search_repo_id.is_empty() {
        search_scope.clone()
    } else {
        search_repo_id.clone()
    };
    let search_repo = (!search_repo_owned.is_empty()).then_some(search_repo_owned.as_str());
    let search_scope = if search_repo_id.is_empty() {
        search_scope
    } else {
        String::new()
    };
    // The pager is made of real links; every filter that is currently applied
    // must survive a page click.
    let mut base_params: Vec<(String, String)> = Vec::new();
    if !q.trim().is_empty() {
        base_params.push(("q".to_string(), q.clone()));
    }
    if search_filename_only {
        base_params.push(("search_filename_only".to_string(), "true".to_string()));
    }
    for (key, value) in [
        ("search_repo", &search_scope),
        ("search_repo_id", &search_repo_id),
        ("search_path", &search_path),
        ("obj_type", &search_obj_type),
        ("search_ftypes", &search_ftypes),
        ("time_range", &search_time_range),
        ("size_range", &search_size_range),
        ("input_fexts", &search_input_fexts),
    ] {
        if !value.is_empty() {
            base_params.push((key.to_string(), value.clone()));
        }
    }
    // Sort is a result-level choice: switching it returns to page 1 and keeps
    // every active filter. Build both target URLs before the pager's base gets
    // its own applied sort.
    let sort_relevance_url = search_href(&base_params);
    let mut modified_params = base_params.clone();
    modified_params.push(("sort".to_string(), "modified".to_string()));
    let sort_modified_url = search_href(&modified_params);
    if search_sort == "modified" {
        base_params.push(("sort".to_string(), search_sort.clone()));
    }
    let per_page: i32 = 20;
    let mut current_page = query.page.unwrap_or(1).clamp(1, MAX_SEARCH_PAGE);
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

    // The page and `/api2/search/` share one pipeline. Unlike the API, the page
    // renders page N directly from the URL, so pressing Back after opening a
    // result returns to the same numbered page instead of a memory-only scroll
    // position.
    let (results, total, total_capped, facets) = if q.trim().is_empty() {
        current_page = 1;
        (Vec::new(), 0, false, SearchFacets::default())
    } else {
        let request = SearchRequest {
            q: &q,
            user_id: user.user_id,
            sort,
            search_repo,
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
        };
        let mut page_result = svc.search(&request, per_page, current_page).await?;
        if page_result.total == 0 {
            current_page = 1;
        } else if page_result.results.is_empty() && current_page > 1 {
            // A stale or hand-edited page number must land on the last real
            // page instead of an empty list.
            current_page = ((page_result.total + per_page - 1) / per_page).max(1);
            page_result = svc.search(&request, per_page, current_page).await?;
        }
        let SearchPage {
            results,
            total,
            capped,
            facets,
            ..
        } = page_result;
        (results, total, capped, facets)
    };
    let results: Vec<SearchResultItem> = results.into_iter().map(SearchResultItem::from).collect();
    let has_results = !results.is_empty();
    let has_approximate = results.iter().any(|hit| hit.match_type == "approximate");

    let total_pages = if total == 0 {
        0
    } else {
        (total + per_page - 1) / per_page
    };
    let page_from = if total == 0 {
        0
    } else {
        (current_page - 1) * per_page + 1
    };
    let page_to = if results.is_empty() {
        0
    } else {
        ((current_page - 1) * per_page + results.len() as i32).min(total)
    };
    let page_links: Vec<PageLink> = (1..=total_pages)
        .map(|number| PageLink {
            number,
            url: page_href(&base_params, number),
            current: number == current_page,
        })
        .collect();
    let prev_url = if current_page > 1 {
        page_href(&base_params, current_page - 1)
    } else {
        String::new()
    };
    let next_url = if current_page < total_pages {
        page_href(&base_params, current_page + 1)
    } else {
        String::new()
    };
    let ctx = crate::ui::ctx::build_page_ctx(&state, &user).await?;
    let library_counts: std::collections::HashMap<&str, i32> = facets
        .libraries
        .iter()
        .map(|facet| (facet.repo_id.as_str(), facet.count))
        .collect();
    let library_filters: Vec<LibraryFilter> = ctx
        .left_panel_repos
        .iter()
        .map(|repo| LibraryFilter {
            id: repo.id.clone(),
            name: repo.name.clone(),
            count: library_counts.get(repo.id.as_str()).copied().unwrap_or(0),
            selected: repo.id == search_repo_id,
        })
        .collect();
    let type_counts: std::collections::HashMap<&str, i32> = facets
        .file_types
        .iter()
        .map(|facet| (facet.kind.as_str(), facet.count))
        .collect();
    let file_type_filters: Vec<FileTypeFilter> =
        ["text", "document", "image", "video", "audio", "pdf"]
            .into_iter()
            .map(|kind| FileTypeFilter {
                kind: kind.to_string(),
                count: type_counts.get(kind).copied().unwrap_or(0),
                selected: search_ftypes == kind,
            })
            .collect();
    let filter_active = !search_scope.is_empty()
        || !search_repo_id.is_empty()
        || !search_obj_type.is_empty()
        || !search_ftypes.is_empty()
        || !search_time_range.is_empty()
        || !search_size_range.is_empty()
        || !search_input_fexts.is_empty()
        || !search_path.is_empty()
        || search_filename_only;
    let tpl = SearchTemplate {
        urls: ctx.urls,
        t: ctx.t,
        user_email: ctx.user_email,
        is_admin: ctx.is_admin,
        query: q,
        active_page: "search",
        results,
        has_results,
        total,
        total_capped,
        per_page,
        current_page,
        total_pages,
        page_from,
        page_to,
        prev_url,
        next_url,
        page_links,
        search_filename_only,
        search_scope,
        search_obj_type,
        search_ftypes,
        search_time_range,
        search_size_range,
        search_input_fexts,
        search_path,
        search_repo_id,
        search_repo_name,
        search_sort,
        sort_relevance_url,
        sort_modified_url,
        has_approximate,
        library_filters,
        file_type_filters,
        filter_active,
        left_panel_repos: ctx.left_panel_repos,
        sharing_enabled: ctx.sharing_enabled,
        current_repo_id: None,
    };
    let html = tpl
        .render()
        .map_err(|e| AppError::internal(e.to_string()))?;
    Ok(Html(html))
}
