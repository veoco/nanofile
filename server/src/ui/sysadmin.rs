//! Web UI admin page — user management.
use askama::Template;
use axum::{
    Form,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use std::sync::Arc;

use crate::AppState;
use crate::i18n::I18n;
use base::error::AppError;

use super::auth_extractor::WebUser;

#[derive(Template)]
#[template(path = "sysadmin/index.html")]
pub struct SysAdminTemplate {
    pub urls: &'static crate::static_assets::TemplateUrls,
    pub t: &'static I18n,
    pub user_email: String,
    pub is_admin: bool,
    pub csrf_token: Option<String>,
    pub active_page: &'static str,
    pub users: Vec<UserRow>,
    pub error: Option<String>,
    pub success: Option<String>,
    pub left_panel_repos: Vec<crate::service::repo::service::LeftPanelRepo>,
    pub sharing_enabled: bool,
    pub current_repo_id: Option<String>,
}

pub struct UserRow {
    pub id: i32,
    pub email: String,
    pub is_active: bool,
    pub is_admin: bool,
    pub email_verified: bool,
    pub storage_quota_display: String,
    pub usage_formatted: String,
    pub quota_formatted: String,
    pub created_at_ts: i64,
    pub last_login_at_ts: Option<i64>,
}

/// POST-redirect action; unknown values render no banner instead of echoing back.
#[derive(Deserialize)]
pub struct SysAdminQuery {
    pub action: Option<String>,
}

fn success_message(t: &I18n, action: Option<&str>) -> Option<String> {
    let key = match action {
        Some("created") => "admin.user_created",
        Some("updated") => "admin.user_updated",
        Some("deleted") => "admin.user_deleted",
        _ => return None,
    };
    Some(t.tr(key).to_string())
}

/// GET /sysadmin/users/ — user management page (admin only).
pub async fn sysadmin_page(
    user: WebUser,
    State(state): State<Arc<AppState>>,
    Query(query): Query<SysAdminQuery>,
) -> Response {
    if !user.is_admin {
        return Redirect::to("/libraries/").into_response();
    }

    let success = success_message(I18n::get(user.language.as_deref()), query.action.as_deref());
    match render_page(&state, &user, None, success).await {
        Ok(resp) => resp,
        Err(e) => e.into_response(),
    }
}

async fn render_page(
    state: &Arc<AppState>,
    user: &WebUser,
    error: Option<String>,
    success: Option<String>,
) -> Result<Response, AppError> {
    let svc = state.admin_user_service();
    let users_data = svc.list_users().await?;

    let ctx = crate::ui::ctx::build_page_ctx(state, user).await?;

    let users: Vec<UserRow> = users_data
        .into_iter()
        .map(|u| {
            let quota_display = match u.storage_quota {
                Some(0) => I18n::get(user.language.as_deref())
                    .tr("common.unlimited")
                    .to_string(),
                Some(q) => crate::ui::files::format_size(q),
                None => {
                    let g = crate::ui::files::format_size(
                        state.config().storage.default_user_quota_bytes as i64,
                    );
                    I18n::get(user.language.as_deref()).trf("admin.default_quota", &[("size", &g)])
                }
            };
            UserRow {
                id: u.id,
                email: u.email,
                is_active: u.is_active,
                is_admin: u.is_admin,
                email_verified: u.email_verified,
                storage_quota_display: u.storage_quota.map(|q| q.to_string()).unwrap_or_default(),
                usage_formatted: crate::ui::files::format_size(u.usage),
                quota_formatted: quota_display,
                created_at_ts: u.created_at,
                last_login_at_ts: u.last_login_at,
            }
        })
        .collect();

    let tpl = SysAdminTemplate {
        urls: ctx.urls,
        t: ctx.t,
        user_email: ctx.user_email,
        is_admin: ctx.is_admin,
        csrf_token: Some(ctx.csrf_token),
        active_page: "sysadmin",
        users,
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

#[derive(Deserialize)]
pub struct CreateUserForm {
    pub email: String,
    pub password: String,
    pub is_admin: Option<String>,      // "on" or absent
    pub is_active: Option<String>,     // "on" or absent (default on)
    pub storage_quota: Option<String>, // empty = the default space quota, "0" = unlimited
    pub csrf_token: Option<String>,
}

/// POST /sysadmin/users/create/ — create a new user.
pub async fn create_user(
    user: WebUser,
    State(state): State<Arc<AppState>>,
    Form(form): Form<CreateUserForm>,
) -> Result<impl IntoResponse, AppError> {
    if !user.is_admin {
        return Err(AppError::Forbidden);
    }

    crate::middleware::csrf::check_form_csrf(
        &state,
        &user.session_token,
        form.csrf_token.as_deref(),
    )?;

    let svc = state.admin_user_service();

    let storage_quota = parse_quota(form.storage_quota.as_deref());
    let is_admin = form.is_admin.is_some();
    let is_active = form.is_active.is_some();

    // Same policy as every other account-creation path; the banner re-renders the
    // page, so the administrator sees the reason instead of a generic failure.
    if let Err(message) = crate::service::auth::password::validate_password(
        &form.password,
        state.config().auth.password_min_length,
        state.config().auth.require_strong_password,
    ) {
        return render_sysadmin_error(&state, &user, AppError::BadRequest(message)).await;
    }

    let iterations = state.config().auth.password_hash_iterations;
    let password_hash =
        crate::service::auth::password::hash_password_async(form.password.clone(), iterations)
            .await;

    if let Err(e) = svc
        .create_user(
            form.email,
            password_hash,
            is_admin,
            is_active,
            storage_quota,
        )
        .await
    {
        return render_sysadmin_error(&state, &user, e).await;
    }

    Ok((
        StatusCode::FOUND,
        [("Location", "/sysadmin/users/?action=created")],
    )
        .into_response())
}

#[derive(Deserialize)]
pub struct UpdateUserForm {
    pub is_admin: Option<String>,
    pub is_active: Option<String>,
    pub storage_quota: Option<String>,
    pub csrf_token: Option<String>,
}

/// POST /sysadmin/users/{user_id}/update/ — update a user.
pub async fn update_user(
    user: WebUser,
    State(state): State<Arc<AppState>>,
    Path(user_id): Path<i32>,
    Form(form): Form<UpdateUserForm>,
) -> Result<impl IntoResponse, AppError> {
    if !user.is_admin {
        return Err(AppError::Forbidden);
    }

    crate::middleware::csrf::check_form_csrf(
        &state,
        &user.session_token,
        form.csrf_token.as_deref(),
    )?;

    let svc = state.admin_user_service();

    let storage_quota = parse_quota(form.storage_quota.as_deref());
    let is_admin = form.is_admin.is_some();
    let is_active = form.is_active.is_some();

    if let Err(e) = svc
        .update_user(
            user_id,
            crate::service::admin::AdminUserUpdate {
                is_admin,
                is_active,
                storage_quota,
                ..Default::default()
            },
        )
        .await
    {
        return render_sysadmin_error(&state, &user, e).await;
    }

    Ok((
        StatusCode::FOUND,
        [("Location", "/sysadmin/users/?action=updated")],
    )
        .into_response())
}

#[derive(Deserialize)]
pub struct DeleteUserForm {
    pub csrf_token: Option<String>,
}

/// POST /sysadmin/users/{user_id}/delete/ — delete a user.
pub async fn delete_user(
    user: WebUser,
    State(state): State<Arc<AppState>>,
    Path(user_id): Path<i32>,
    Form(form): Form<DeleteUserForm>,
) -> Result<impl IntoResponse, AppError> {
    if !user.is_admin {
        return Err(AppError::Forbidden);
    }

    crate::middleware::csrf::check_form_csrf(
        &state,
        &user.session_token,
        form.csrf_token.as_deref(),
    )?;

    let svc = state.admin_user_service();

    if let Err(e) = svc.delete_user(user_id).await {
        return render_sysadmin_error(&state, &user, e).await;
    }

    Ok((
        StatusCode::FOUND,
        [("Location", "/sysadmin/users/?action=deleted")],
    )
        .into_response())
}

/// Parse an optional storage quota string.
/// Empty string → None (the default space quota); "0" → Some(0) (unlimited).
fn parse_quota(s: Option<&str>) -> Option<i64> {
    match s {
        None | Some("") => None,
        Some(q) => q.parse::<i64>().ok(),
    }
}

/// Re-render the page with the error banner, so a failed write says so.
async fn render_sysadmin_error(
    state: &Arc<AppState>,
    user: &WebUser,
    error: AppError,
) -> Result<Response, AppError> {
    // Only our own client-facing errors are shown verbatim; an internal failure
    // keeps its detail in the log and shows the translated generic message.
    let msg = crate::ui::banner::action_error(I18n::get(user.language.as_deref()), &error);
    render_page(state, user, Some(msg), None).await
}
