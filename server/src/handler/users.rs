//! Administrator user management: the seahub `/api/v2.1/admin/users/` API.
//!
//! The route segment is the account's email (seahub matches `(?P<email>[^/]+@[^/]+)`
//! even though the reference names the parameter `{user_id}`). The list answer is
//! seahub's `{"data": [...], "total_count": n}` envelope; the item fields follow
//! `get_user_info()` with the parts Nanofile stores (no login id, no contact-email
//! profile, no social auth, and `role` is always `default`).

use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::AppState;
use crate::handler::json_or_form::JsonOrForm;
use crate::middleware::auth::AuthUser;
use crate::service::admin::{AdminUserUpdate, UserAdminInfo};
use crate::service::user::{effective_quota_total, primary_avatar_url};
use base::error::AppError;

/// seahub's list query parameters. `role` and `source` are accepted for shape
/// compatibility; Nanofile has no roles and no LDAP, so a non-default role
/// filters everything out and `ldapimport` answers an empty page.
#[derive(Deserialize)]
pub struct UserListQuery {
    page: Option<i64>,
    per_page: Option<i64>,
    is_active: Option<String>,
    role: Option<String>,
    source: Option<String>,
    order_by: Option<String>,
    direction: Option<String>,
}

fn get_str(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Parse a boolean that may arrive as a JSON bool or as a form string.
fn get_bool(v: &Value, key: &str, label: &str) -> Result<Option<bool>, AppError> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(Value::String(s)) => infra::settings::parse_bool(s)
            .map(Some)
            .map_err(|_| AppError::BadRequest(format!("{label} invalid."))),
        _ => Err(AppError::BadRequest(format!("{label} invalid."))),
    }
}

/// A numeric field that may arrive as a JSON number or as a form string.
fn get_i64(v: &Value, key: &str, label: &str) -> Result<Option<i64>, AppError> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .map(Some)
            .ok_or_else(|| AppError::BadRequest(format!("{label} invalid."))),
        Some(Value::String(s)) => s
            .trim()
            .parse::<i64>()
            .map(Some)
            .map_err(|_| AppError::BadRequest(format!("{label} invalid."))),
        _ => Err(AppError::BadRequest(format!("{label} invalid."))),
    }
}

fn account_item(
    email: &str,
    name: &str,
    is_staff: bool,
    is_active: bool,
    storage_quota: Option<i64>,
    created_at: i64,
    last_login_at: Option<i64>,
    usage: i64,
    default_quota: u64,
    site_origin: &str,
) -> Value {
    let last_login = last_login_at
        .map(infra::common::util::timestamp_rfc3339)
        .unwrap_or_default();
    json!({
        "avatar_url": format!("{site_origin}{}", primary_avatar_url(email, 80)),
        "email": email,
        "name": name,
        "contact_email": email,
        "login_id": "",
        "is_staff": is_staff,
        "is_active": is_active,
        "quota_usage": usage,
        "quota_total": effective_quota_total(storage_quota, default_quota),
        "role": "default",
        "create_time": infra::common::util::timestamp_rfc3339(created_at),
        "last_login": last_login,
        "last_access_time": last_login,
        "social_auth": [],
    })
}

fn item_from_admin_info(state: &AppState, user: &UserAdminInfo) -> Value {
    let config = state.config();
    account_item(
        &user.email,
        &user.name,
        user.is_admin,
        user.is_active,
        user.storage_quota,
        user.created_at,
        user.last_login_at,
        user.usage,
        config.storage.default_user_quota_bytes,
        &config.server.site_url_origin(),
    )
}

/// The `nickname()` fallback when no display name is set: the email local part.
fn email_local_part(email: &str) -> String {
    email
        .split('@')
        .next()
        .map(str::to_string)
        .unwrap_or_default()
}

/// Reflect a display-name write in an already-read answer, instead of reading
/// the account a second time. Setting a name makes it the nickname; clearing it
/// falls back to the address's local part (the `name` column is not exposed by
/// this API and is not written, so it cannot shadow that fallback here).
fn apply_display_name(info: &mut UserAdminInfo, name: Option<String>) {
    info.name = name.unwrap_or_else(|| email_local_part(&info.email));
}

/// `GET /api/v2.1/admin/users/` — list all accounts in seahub's envelope.
pub async fn list_users(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Query(query): Query<UserListQuery>,
) -> Result<Json<Value>, AppError> {
    auth.require_admin(&state).await?;

    let page = query.page.filter(|p| *p > 0).unwrap_or(1);
    let per_page = query
        .per_page
        .filter(|p| *p > 0)
        .map(|p| p.min(500))
        .unwrap_or(25);
    let source = query
        .source
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "db".to_string());
    if source != "db" && source != "ldapimport" {
        return Err(AppError::BadRequest(format!("source {source} invalid.")));
    }
    let order_by = query
        .order_by
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !order_by.is_empty() && order_by != "quota_usage" {
        return Err(AppError::BadRequest("order_by invalid.".into()));
    }
    let direction = query
        .direction
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "desc".to_string());
    if direction != "asc" && direction != "desc" {
        return Err(AppError::BadRequest("direction invalid.".into()));
    }

    // No LDAP backend: `source=ldapimport` is a valid seahub value that answers
    // an empty page here.
    if source == "ldapimport" {
        return Ok(Json(json!({"data": [], "total_count": 0})));
    }

    let mut users = state.admin_user_service().list_users().await?;
    let total_count = users.len();

    if let Some(is_active) = query.is_active.as_deref() {
        match is_active {
            "1" => users.retain(|u| u.is_active),
            "0" => users.retain(|u| !u.is_active),
            _ => {}
        }
    }
    // Nanofile has one role, so any other value matches no account.
    if let Some(role) = query.role.as_deref()
        && !role.is_empty()
        && role != "default"
    {
        users.clear();
    }

    if !order_by.is_empty() {
        if total_count > 500 {
            return Err(AppError::BadRequest(
                "There are more than 500 users, and sort is not offered.".into(),
            ));
        }
        users.sort_by_key(|u| u.usage);
        if direction != "asc" {
            users.reverse();
        }
    }

    let start = ((page - 1) as usize).saturating_mul(per_page as usize);
    let data: Vec<Value> = users
        .into_iter()
        .skip(start)
        .take(per_page as usize)
        .map(|u| item_from_admin_info(&state, &u))
        .collect();
    Ok(Json(json!({"data": data, "total_count": total_count})))
}

/// `GET /api/v2.1/admin/users/{user_id}/` — one account; the segment is the email.
pub async fn get_user(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(email): Path<String>,
) -> Result<Json<Value>, AppError> {
    auth.require_admin(&state).await?;
    let user = state
        .admin_user_service()
        .find_by_email(&email)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("User {email} not found.")))?;
    Ok(Json(item_from_admin_info(&state, &user)))
}

/// `POST /api/v2.1/admin/users/` — create an account.
pub async fn create_user(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    JsonOrForm(body): JsonOrForm,
) -> Result<Json<Value>, AppError> {
    auth.require_admin(&state).await?;

    let email = match get_str(&body, "email") {
        Some(email) if crate::service::mail::settings::is_valid_address(&email) => email,
        _ => return Err(AppError::BadRequest("email invalid.".into())),
    };
    let password = get_str(&body, "password")
        .ok_or_else(|| AppError::BadRequest("password required.".into()))?;
    let config = state.config();
    crate::service::auth::password::validate_password(
        &password,
        config.auth.password_min_length,
        config.auth.require_strong_password,
    )
    .map_err(AppError::BadRequest)?;

    let is_admin = get_bool(&body, "is_staff", "is_staff")?.unwrap_or(false);
    let is_active = get_bool(&body, "is_active", "is_active")?.unwrap_or(true);
    let name = validate_name(get_str(&body, "name"))?;
    let quota_total = get_i64(&body, "quota_total", "quota_total")?;
    let storage_quota = quota_total_to_bytes(quota_total)?;
    validate_role(get_str(&body, "role"))?;

    let password_hash = crate::service::auth::password::hash_password_async(
        password,
        config.auth.password_hash_iterations,
    )
    .await;
    let svc = state.admin_user_service();
    let mut created = match svc
        .create_user(
            email.clone(),
            password_hash,
            is_admin,
            is_active,
            storage_quota,
        )
        .await
    {
        Ok(created) => created,
        // The admin API keeps seahub's 400 shape for a duplicate address even
        // though the service reports the race as a conflict.
        Err(AppError::Conflict(_)) => {
            return Err(AppError::BadRequest(format!(
                "User {email} already exists."
            )));
        }
        Err(error) => return Err(error),
    };
    if let Some(name) = name {
        svc.update_display_name(created.id, name.clone()).await?;
        apply_display_name(&mut created, name);
    }
    Ok(Json(item_from_admin_info(&state, &created)))
}

/// `PUT /api/v2.1/admin/users/{user_id}/` — partial update, seahub style.
pub async fn update_user(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(email): Path<String>,
    JsonOrForm(body): JsonOrForm,
) -> Result<Json<Value>, AppError> {
    auth.require_admin(&state).await?;

    let svc = state.admin_user_service();
    let existing = svc
        .find_account_by_email(&email)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("User {email} not found.")))?;

    // Parse and validate every field, and hash a new password, before any
    // database write. A rejected request must leave the account untouched.
    let is_admin = get_bool(&body, "is_staff", "is_staff")?.unwrap_or(existing.is_admin);
    let is_active = get_bool(&body, "is_active", "is_active")?.unwrap_or(existing.is_active);
    let quota_total = get_i64(&body, "quota_total", "quota_total")?;
    let storage_quota = match quota_total {
        Some(_) => quota_total_to_bytes(quota_total)?,
        None => existing.storage_quota,
    };
    let name = validate_name(get_str(&body, "name"))?;
    validate_role(get_str(&body, "role"))?;
    let password_hash = match get_str(&body, "password") {
        Some(password) => {
            let config = state.config();
            crate::service::auth::password::validate_password(
                &password,
                config.auth.password_min_length,
                config.auth.require_strong_password,
            )
            .map_err(AppError::BadRequest)?;
            Some(
                crate::service::auth::password::hash_password_async(
                    password,
                    config.auth.password_hash_iterations,
                )
                .await,
            )
        }
        None => None,
    };

    // Flags, quota, display name and password are one transaction in the
    // service: the whole update succeeds or the account stays as it was.
    let updated = svc
        .update_user(
            existing.id,
            AdminUserUpdate {
                is_admin,
                is_active,
                storage_quota,
                display_name: name,
                password_hash,
            },
        )
        .await?;

    let mut item = item_from_admin_info(&state, &updated);
    item["update_status_tip"] = Value::String(String::new());
    Ok(Json(item))
}

/// `DELETE /api/v2.1/admin/users/{user_id}/` — delete an account.
pub async fn delete_user(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(email): Path<String>,
) -> Result<Json<Value>, AppError> {
    auth.require_admin(&state).await?;
    let svc = state.admin_user_service();
    // Deleting only needs the id: skip the usage aggregate the single-user read
    // would compute.
    let user = svc
        .find_account_by_email(&email)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("User {email} not found.")))?;
    svc.delete_user(user.id).await?;
    Ok(Json(json!({"success": true})))
}

/// seahub accepts a nickname of at most 64 characters without `/`; an empty
/// value clears it.
fn validate_name(name: Option<String>) -> Result<Option<Option<String>>, AppError> {
    let Some(name) = name else {
        return Ok(None);
    };
    let name = name.trim().to_string();
    if name.len() > 64 {
        return Err(AppError::BadRequest(
            "Name is too long (maximum is 64 characters).".into(),
        ));
    }
    if name.contains('/') {
        return Err(AppError::BadRequest("Name should not include '/'.".into()));
    }
    Ok(Some(if name.is_empty() { None } else { Some(name) }))
}

/// `quota_total` arrives in MB (seahub's unit) and is stored in bytes. `0` means
/// unlimited, matching seahub's "0 = default/unlimited" reading.
fn quota_total_to_bytes(mb: Option<i64>) -> Result<Option<i64>, AppError> {
    let Some(mb) = mb else {
        return Ok(None);
    };
    if mb < 0 {
        return Err(AppError::BadRequest(
            "Space quota is too low (minimum value is 0).".into(),
        ));
    }
    Ok(Some(mb.saturating_mul(1024 * 1024)))
}

/// Nanofile has no custom roles: only an empty value or `default` is accepted.
fn validate_role(role: Option<String>) -> Result<(), AppError> {
    match role.as_deref() {
        None | Some("") | Some("default") => Ok(()),
        Some(_) => Err(AppError::BadRequest("role must be in ['default'].".into())),
    }
}
