//! Web UI file activities page.
use crate::filters;
use askama::Template;
use axum::{
    extract::{Query, State},
    response::Html,
};
use serde::Deserialize;
use std::sync::Arc;

use crate::AppState;
use crate::i18n::I18n;
use base::error::AppError;

use super::auth_extractor::WebUser;

/// Events per page on `/activities/`. The API defaults to 25 as well, so the two
/// surfaces paginate alike; the API ceiling (`MAX_ACTIVITY_PER_PAGE`) still applies.
pub const ACTIVITY_PAGE_SIZE: u32 = 25;

/// Detail rows rendered per activity on the page; the full list stays available
/// through the API.
const ACTIVITY_PAGE_DETAIL_LIMIT: usize = 4;

#[derive(Deserialize, Default)]
pub struct ActivityPageQuery {
    pub page: Option<u32>,
    pub repo_id: Option<String>,
    pub op_user: Option<String>,
}

#[derive(Template)]
#[template(path = "activities/list.html")]
pub struct ActivitiesTemplate {
    pub urls: &'static crate::static_assets::TemplateUrls,
    pub t: &'static I18n,
    pub user_email: String,
    pub is_admin: bool,
    pub activities: Vec<ActivityView>,
    pub active_page: &'static str,
    pub left_panel_repos: Vec<crate::service::repo::service::LeftPanelRepo>,
    pub sharing_enabled: bool,
    pub current_repo_id: Option<String>,
    /// 1-based page number.
    pub page: u32,
    pub has_previous: bool,
    pub has_next: bool,
    /// Total events matching the current filters (all pages).
    pub total: u64,
    /// Encoded `repo_id`/`op_user` filter query, empty when neither is set.
    pub filter_query: String,
}

pub struct ActivityView {
    pub op_type: String,
    pub obj_type: String,
    pub repo_id: String,
    pub repo_name: String,
    pub path: String,
    pub name: String,
    pub old_name: Option<String>,
    pub old_path: Option<String>,
    pub old_path_display: String,
    /// Android-style operation label (e.g. "Created file", "Renamed folder").
    pub operation_label: String,
    pub author_email: String,
    pub author_name: String,
    /// Relative avatar URL; empty once the author is deleted.
    pub author_avatar_url: String,
    /// Raw Unix seconds; also the local-day boundary the group headers cut on.
    pub time_ts: i64,
    /// Number of items in a batch operation (1 for single operations).
    pub batch_count: usize,
    pub detail_items: Vec<String>,
    pub old_repo_name: Option<String>,
}

impl ActivityView {
    pub fn has_old_path(&self) -> bool {
        self.old_path.is_some()
    }
}

/// Android-style operation label matching seadroid's `SystemSwitchUtils.obj_type`.
fn operation_label(t: &I18n, op_type: &str, obj_type: &str, count: usize) -> String {
    let plural = count > 1;
    match (op_type, obj_type) {
        ("create", "repo") => t.tr("activity.created_library").to_string(),
        ("create", "dir") => {
            if plural {
                t.trf("activity.created_some_folders", &[("n", count.to_string())])
            } else {
                t.tr("activity.created_new_folder").to_string()
            }
        }
        ("create", "file") => {
            if plural {
                t.trf("activity.created_some_files", &[("n", count.to_string())])
            } else {
                t.tr("activity.created_new_file").to_string()
            }
        }
        ("batch_create", "dir") => {
            t.trf("activity.created_some_folders", &[("n", count.to_string())])
        }
        ("batch_create", "file") => {
            t.trf("activity.created_some_files", &[("n", count.to_string())])
        }
        ("delete", "repo") => t.tr("activity.deleted_library").to_string(),
        ("delete", "dir") => {
            if plural {
                t.trf("activity.deleted_some_folders", &[("n", count.to_string())])
            } else {
                t.tr("activity.deleted_folder").to_string()
            }
        }
        ("delete", "file") => {
            if plural {
                t.trf("activity.deleted_some_files", &[("n", count.to_string())])
            } else {
                t.tr("activity.deleted_file").to_string()
            }
        }
        ("batch_delete", "dir") => {
            t.trf("activity.deleted_some_folders", &[("n", count.to_string())])
        }
        ("batch_delete", "file") => {
            t.trf("activity.deleted_some_files", &[("n", count.to_string())])
        }
        ("edit", "repo") => t.tr("activity.edited_library").to_string(),
        ("edit", "dir") => t.tr("activity.edited_folder").to_string(),
        ("edit", "file") => t.tr("activity.edited_file").to_string(),
        ("rename", "repo") => t.tr("activity.renamed_library").to_string(),
        ("rename", "dir") => t.tr("activity.renamed_folder").to_string(),
        ("rename", "file") => t.tr("activity.renamed_file").to_string(),
        ("move", "dir") => t.tr("activity.moved_folder").to_string(),
        ("move", "file") => t.tr("activity.moved_file").to_string(),
        ("recover", "repo") => t.tr("activity.recovered_library").to_string(),
        ("recover", "dir") => t.tr("activity.recovered_folder").to_string(),
        ("recover", "file") => t.tr("activity.recovered_file").to_string(),
        ("clean-up-trash", _) => t.tr("activity.trash_cleaned").to_string(),
        _ => t.tr("activity.operation").to_string(),
    }
}

/// GET /activities/ — file activity across the libraries the signed-in user can
/// access, matching the `/api/v2.1/activities/` feed. Optional `repo_id` and
/// `op_user` filters and `page` pagination mirror the API's query parameters.
pub async fn activities_page(
    user: WebUser,
    State(state): State<Arc<AppState>>,
    Query(query): Query<ActivityPageQuery>,
) -> Result<Html<String>, AppError> {
    let repo_filter = query
        .repo_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let op_user_filter = query
        .op_user
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let page = query.page.unwrap_or(1);

    // The service resolves visibility, paging, the library and author names in
    // batch; the page keeps labels, avatars and layout. The row renders at most
    // four names.
    let result = state
        .activity_service()
        .load_activity_page(
            user.user_id,
            page,
            ACTIVITY_PAGE_SIZE,
            repo_filter,
            op_user_filter,
            ACTIVITY_PAGE_DETAIL_LIMIT,
        )
        .await?;
    let rows = result.items;

    let t = I18n::get(user.language.as_deref());

    let mut activities = Vec::with_capacity(rows.len());

    for row in &rows {
        let repo_name = row.repo_name.clone();

        let (author_name, email) = (row.author_name.clone(), row.author_email.clone());

        let name = if row.obj_type == "repo" {
            repo_name.clone()
        } else {
            row.path
                .rsplit_once('/')
                .map(|(_, n)| n.to_string())
                .unwrap_or_default()
        };

        let author_avatar_url = crate::service::user::primary_avatar_url(
            if email.is_empty() { "deleted" } else { &email },
            32,
        );

        let old_path_display = row.old_path.as_deref().unwrap_or("").to_string();

        // Detail JSON: batch item names, repo rename info, and the server-side
        // merge markers (see `ActivityItem`); a merged row must not read as a
        // device saving this path.
        let batch_count = row.count;
        // A single event keeps the old link-to-the-file rendering; only a batch
        // (or a batch-op row) lists item names in the row.
        let detail_items: Vec<String> = if batch_count > 1 || row.op_type.starts_with("batch_") {
            row.details
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|d| d.get("path").and_then(|p| p.as_str()))
                .map(|p| {
                    p.rsplit_once('/')
                        .map(|(_, n)| n.to_string())
                        .unwrap_or_else(|| p.to_string())
                })
                .collect()
        } else {
            Vec::new()
        };
        let old_repo_name = row.old_repo_name.clone();
        let merged = row.merged;
        let merge_kept = row.merge_kept;

        let old_name = row
            .old_path
            .as_deref()
            .and_then(|p| p.rsplit_once('/').map(|(_, n)| n.to_string()));

        let operation_label = operation_label(t, &row.op_type, &row.obj_type, batch_count);
        // Say who produced the row when it was not a device saving this path.
        let operation_label = if merge_kept {
            format!("{} · {}", operation_label, t.tr("activity.merge_kept_path"))
        } else if merged {
            format!(
                "{} · {}",
                operation_label,
                t.tr("activity.merged_by_server")
            )
        } else {
            operation_label
        };

        activities.push(ActivityView {
            op_type: row.op_type.clone(),
            obj_type: row.obj_type.clone(),
            repo_id: row.repo_id.clone(),
            repo_name,
            path: row.path.clone(),
            name,
            old_name,
            old_path: row.old_path.clone(),
            old_path_display,
            operation_label,
            author_email: email,
            author_name,
            author_avatar_url,
            time_ts: row.created_at,
            batch_count,
            detail_items,
            old_repo_name,
        });
    }

    let ctx = crate::ui::ctx::build_page_ctx(&state, &user).await?;
    let mut filter_pairs: Vec<(&str, &str)> = Vec::new();
    if let Some(repo_id) = repo_filter {
        filter_pairs.push(("repo_id", repo_id));
    }
    if let Some(op_user) = op_user_filter {
        filter_pairs.push(("op_user", op_user));
    }
    let filter_query = serde_urlencoded::to_string(&filter_pairs).unwrap_or_default();
    let tpl = ActivitiesTemplate {
        urls: ctx.urls,
        t: ctx.t,
        user_email: ctx.user_email,
        is_admin: ctx.is_admin,
        activities,
        active_page: "activities",
        left_panel_repos: ctx.left_panel_repos,
        sharing_enabled: ctx.sharing_enabled,
        current_repo_id: None,
        page: result.page,
        has_previous: result.has_previous,
        has_next: result.has_next,
        total: result.total,
        filter_query,
    };

    let html = tpl
        .render()
        .map_err(|e| AppError::internal(e.to_string()))?;
    Ok(Html(html))
}
