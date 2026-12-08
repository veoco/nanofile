//! Admin Web UI — the task pages: what is running, and what is registered.
//! Two pages rather than one: the run list is about this moment, the registry
//! about the jobs themselves, which only change when the server does.
//!
//! The read models and the trigger action live in
//! [`crate::service::admin::tasks`], which owns the run store, journal and
//! registry queries: this module parses the query, builds the page shell and
//! renders the templates.
use askama::Template;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use std::sync::Arc;

use crate::AppState;
use crate::i18n::I18n;
use crate::service::admin::tasks as admin_tasks;
use crate::service::admin::{
    ActiveRunRow, FilterChip, LoadRow, RunRow, RunsQuery, SkippedRow, TaskGroup, TriggerError,
};
use base::error::AppError;

use super::auth_extractor::WebUser;

/// `/sysadmin/tasks/` — the runs, and how busy the server is.
#[derive(Template)]
#[template(path = "admintasks/runs.html")]
pub struct RunsTemplate {
    pub urls: &'static crate::static_assets::TemplateUrls,
    pub t: &'static I18n,
    pub user_email: String,
    pub is_admin: bool,
    pub csrf_token: Option<String>,
    pub active_page: &'static str,
    pub active: Vec<ActiveRunRow>,
    pub runs: Vec<RunRow>,
    /// The job filter buttons: "everything", then the jobs the journal holds.
    pub job_filters: Vec<FilterChip>,
    pub outcome_filters: Vec<FilterChip>,
    /// Whether a filter is narrowing the list: an empty list then means
    /// "nothing matches" rather than "nothing has happened".
    pub filtered: bool,
    /// How long a run stays readable, in the reader's words: the journal's
    /// policy, not a per-job setting.
    pub retention_hint: String,
    /// How many finished runs are listed.
    pub recent_limit: u64,
    pub load: LoadRow,
    pub error: Option<String>,
    pub success: Option<String>,
    pub left_panel_repos: Vec<crate::service::repo::service::LeftPanelRepo>,
    pub sharing_enabled: bool,
    pub current_repo_id: Option<String>,
}

/// `/sysadmin/tasks/registered/` — every job and service this server runs.
#[derive(Template)]
#[template(path = "admintasks/registered.html")]
pub struct RegisteredTasksTemplate {
    pub urls: &'static crate::static_assets::TemplateUrls,
    pub t: &'static I18n,
    pub user_email: String,
    pub is_admin: bool,
    pub csrf_token: Option<String>,
    pub active_page: &'static str,
    pub groups: Vec<TaskGroup>,
    /// Jobs the catalog declares that this server did not register, with the
    /// reason, so a missing job reads as switched off rather than forgotten.
    pub skipped: Vec<SkippedRow>,
    /// A saved switch is waiting for the next server generation: the rows below
    /// describe the running server, not the saved configuration.
    pub has_pending_restart: bool,
    pub error: Option<String>,
    pub success: Option<String>,
    pub left_panel_repos: Vec<crate::service::repo::service::LeftPanelRepo>,
    pub sharing_enabled: bool,
    pub current_repo_id: Option<String>,
}

/// What a POST redirect lands with, so the page can confirm the action. An
/// unrecognised value renders no banner rather than echoing it into the page.
#[derive(Deserialize)]
pub struct TasksQuery {
    pub action: Option<String>,
}

/// GET /sysadmin/tasks/ — what has been running (admin only).
pub async fn runs_page(
    user: WebUser,
    State(state): State<Arc<AppState>>,
    Query(query): Query<RunsQuery>,
) -> Response {
    if !user.is_admin {
        return Redirect::to("/libraries/").into_response();
    }
    match render_runs(&state, &user, query).await {
        Ok(resp) => resp,
        Err(e) => e.into_response(),
    }
}

/// GET /sysadmin/tasks/registered/ — every job and service (admin only).
pub async fn registered_page(
    user: WebUser,
    State(state): State<Arc<AppState>>,
    Query(query): Query<TasksQuery>,
) -> Response {
    if !user.is_admin {
        return Redirect::to("/libraries/").into_response();
    }

    let success = match query.action.as_deref() {
        Some("triggered") => Some(
            I18n::get(user.language.as_deref())
                .tr("admin.task_triggered")
                .to_string(),
        ),
        _ => None,
    };

    match render_registered(&state, &user, None, success).await {
        Ok(resp) => resp,
        Err(e) => e.into_response(),
    }
}

/// Build and render the run list.
async fn render_runs(
    state: &Arc<AppState>,
    user: &WebUser,
    query: RunsQuery,
) -> Result<Response, AppError> {
    let t = I18n::get(user.language.as_deref());
    let page = state
        .admin_task_service()
        .runs_page(
            &state.tasks,
            t,
            query.kind.as_deref(),
            query.outcome.as_deref(),
        )
        .await?;

    let (success, error) = match query.action.as_deref() {
        Some("cancel_requested") => (Some(t.tr("admin.task_cancel_requested").to_string()), None),
        Some("cancel_failed") => (None, Some(t.tr("admin.task_cancel_failed").to_string())),
        _ => (None, None),
    };

    let ctx = crate::ui::ctx::build_page_ctx(state, user).await?;

    let tpl = RunsTemplate {
        urls: ctx.urls,
        t: ctx.t,
        user_email: ctx.user_email,
        is_admin: ctx.is_admin,
        csrf_token: Some(ctx.csrf_token),
        active_page: "admintasks",
        active: page.active,
        runs: page.runs,
        job_filters: page.job_filters,
        outcome_filters: page.outcome_filters,
        filtered: page.filtered,
        retention_hint: page.retention_hint,
        recent_limit: page.recent_limit,
        load: page.load,
        error,
        success,
        left_panel_repos: ctx.left_panel_repos,
        sharing_enabled: ctx.sharing_enabled,
        current_repo_id: None,
    };

    let html = tpl
        .render()
        .map_err(|e| AppError::internal(e.to_string()))?;
    Ok(Html(html).into_response())
}

/// Build and render the registry, carrying at most one banner.
async fn render_registered(
    state: &Arc<AppState>,
    user: &WebUser,
    error: Option<String>,
    success: Option<String>,
) -> Result<Response, AppError> {
    let t = I18n::get(user.language.as_deref());
    // The settings service owns this list; the task service only marks the rows
    // it affects, so the caller reads it and hands it over.
    let pending_restart: Vec<String> = state.settings.pending_restart().into_iter().collect();
    let page = admin_tasks::registry_page(&state.tasks, &pending_restart, t);

    let ctx = crate::ui::ctx::build_page_ctx(state, user).await?;

    let tpl = RegisteredTasksTemplate {
        urls: ctx.urls,
        t: ctx.t,
        user_email: ctx.user_email,
        is_admin: ctx.is_admin,
        csrf_token: Some(ctx.csrf_token),
        active_page: "admintasks",
        groups: page.groups,
        skipped: page.skipped,
        has_pending_restart: page.has_pending_restart,
        error,
        success,
        left_panel_repos: ctx.left_panel_repos,
        sharing_enabled: ctx.sharing_enabled,
        current_repo_id: None,
    };

    let html = tpl
        .render()
        .map_err(|e| AppError::internal(e.to_string()))?;
    Ok(Html(html).into_response())
}

/// POST /sysadmin/tasks/runs/{id}/cancel/ — ask a cancellable run to stop.
///
/// The task system owns the decision: a job that did not declare a checkpoint to
/// land on refuses the request, and the page says so rather than pretending.
pub async fn cancel_run(
    user: WebUser,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    axum::Form(form): axum::Form<std::collections::HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !user.is_admin {
        return Ok(Redirect::to("/libraries/").into_response());
    }
    crate::middleware::csrf::check_form_csrf(
        &state,
        &user.session_token,
        form.get("csrf_token").map(|s| s.as_str()),
    )?;

    let action = match state.tasks.cancel(
        &crate::tasks::run::RunId::from_client(id),
        crate::tasks::run::Viewer::admin(user.user_id),
    ) {
        Ok(()) => "cancel_requested",
        Err(error) => {
            tracing::debug!(%error, "a run could not be cancelled");
            "cancel_failed"
        }
    };
    Ok((
        StatusCode::FOUND,
        [("Location", format!("/sysadmin/tasks/?action={action}"))],
    )
        .into_response())
}

/// POST /sysadmin/tasks/{name}/trigger/ — queue a job to run now: the run is
/// submitted, not executed inside this request.
pub async fn trigger_task(
    user: WebUser,
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    axum::Form(form): axum::Form<std::collections::HashMap<String, String>>,
) -> Result<Response, AppError> {
    if !user.is_admin {
        // The two pages redirect a non-admin; the form posts back exactly like
        // the pages it came from, so it lands in the same place.
        return Ok(Redirect::to("/libraries/").into_response());
    }

    crate::middleware::csrf::check_form_csrf(
        &state,
        &user.session_token,
        form.get("csrf_token").map(|s| s.as_str()),
    )?;

    match admin_tasks::trigger(&state.tasks, &name).await {
        Ok(()) => Ok((
            StatusCode::FOUND,
            [("Location", "/sysadmin/tasks/registered/?action=triggered")],
        )
            .into_response()),
        // A browser form gets the page back whatever happened, with the reason
        // as a banner rather than the API's JSON error body.
        Err(error) => {
            let t = I18n::get(user.language.as_deref());
            let message = match error {
                TriggerError::NotFound => t.trf("admin.task_not_found", &[("name", &name)]),
                TriggerError::NotTriggerable => {
                    t.trf("admin.task_not_triggerable", &[("name", &name)])
                }
                TriggerError::SubmitFailed(reason) => t.trf(
                    "admin.task_trigger_failed",
                    &[("name", &name), ("reason", &reason)],
                ),
            };
            render_registered(&state, &user, Some(message), None).await
        }
    }
}
