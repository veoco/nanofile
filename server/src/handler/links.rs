use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::sync::Arc;

use crate::AppState;
use crate::handler::json_or_form::JsonOrForm;
use crate::handler::ok_json;
use crate::middleware::auth::AuthUser;
use crate::service::sharing::{link, share};
use base::error::AppError;

/// Map JSON `null` to `Some(None)` and a value to `Some(Some(v))`; a missing
/// field stays `None` (via `#[serde(default)]`) — "don't update" vs "set null".
fn deserialize_nullable<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: DeserializeOwned,
{
    Ok(Some(Option::<T>::deserialize(d)?))
}

#[derive(Deserialize)]
pub struct CreateLinkRequest {
    pub repo_id: String,
    pub path: String,
    pub password: Option<String>,
    pub expire_days: Option<i64>,
    /// ISO 8601 datetime (desktop client sends this instead of `expire_days`).
    #[serde(default)]
    pub expiration_time: Option<String>,
    pub description: Option<String>,
}

/// Upper bound for `expire_days`: one hundred years. Anything larger is a client
/// bug (or an overflow attempt on `now + days * 86400`), and links that should
/// never expire use `0` or omit the field.
pub(crate) const MAX_EXPIRE_DAYS: i64 = 36_500;

/// Parse one non-null `expire_days` value strictly.
///
/// JSON integers and decimal-integer strings (the form encoding the desktop
/// client uses) are accepted; `0` means "never expires" and yields `None`.
/// Fractional numbers, non-numeric strings, booleans, objects, arrays, negative
/// values and values above [`MAX_EXPIRE_DAYS`] are a 400 — never silently "no
/// expiry", which would turn a typo into a permanent anonymous capability.
fn parse_expire_days_value(value: &serde_json::Value) -> Result<Option<i64>, AppError> {
    let days = match value {
        serde_json::Value::Number(n) => n.as_i64(),
        // A form field submitted empty means "not set", like an omitted field.
        serde_json::Value::String(s) if s.is_empty() => return Ok(None),
        serde_json::Value::String(s) => s.parse::<i64>().ok(),
        _ => None,
    }
    .ok_or_else(|| {
        AppError::BadRequest(format!(
            "expire_days invalid, should be an integer between 0 and {MAX_EXPIRE_DAYS}"
        ))
    })?;

    if !(0..=MAX_EXPIRE_DAYS).contains(&days) {
        return Err(AppError::BadRequest(format!(
            "expire_days invalid, should be between 0 and {MAX_EXPIRE_DAYS}"
        )));
    }
    Ok((days > 0).then_some(days))
}

fn parse_link_request(v: &serde_json::Value) -> Result<CreateLinkRequest, AppError> {
    let get_str = |k: &str| v.get(k).and_then(|x| x.as_str()).map(|s| s.to_string());

    let repo_id = get_str("repo_id")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::BadRequest("repo_id invalid".into()))?;
    let path = get_str("path")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::BadRequest("path invalid".into()))?;

    // Missing and JSON `null` both mean "no expiry"; any other value is validated.
    let expire_days = match v.get("expire_days") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => parse_expire_days_value(value)?,
    };
    let expiration_time = match v.get("expiration_time") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(AppError::BadRequest(
                "expiration_time invalid, should be a string".into(),
            ));
        }
    };

    Ok(CreateLinkRequest {
        repo_id,
        path,
        password: get_str("password"),
        expire_days,
        expiration_time,
        description: get_str("description"),
    })
}

/// Normalize `expiration_time` into `expire_days` when absent (seahub parity).
fn resolve_expire_days(req: &CreateLinkRequest) -> Result<Option<i64>, AppError> {
    if req.expire_days.is_some() {
        return Ok(req.expire_days);
    }
    match &req.expiration_time {
        Some(et) => {
            let dt = chrono::DateTime::parse_from_rfc3339(et).map_err(|_| {
                AppError::BadRequest(
                    "expiration_time invalid, should be ISO format e.g. 2020-05-17T10:26:22+08:00"
                        .into(),
                )
            })?;
            let now = chrono::Utc::now();
            let days = dt.timestamp() - now.timestamp();
            Ok(Some((days + 86399).max(1) / 86400))
        }
        None => Ok(None),
    }
}

#[derive(Deserialize)]
pub struct ListShareLinksQuery {
    pub repo_id: Option<String>,
    pub path: Option<String>,
}

#[derive(Deserialize)]
pub struct ListUploadLinksQuery {
    pub repo_id: Option<String>,
    pub path: Option<String>,
}

#[derive(Deserialize)]
pub struct UpdateLinkRequest {
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub password: Option<Option<String>>,
    /// Raw value so an invalid shape is answered by the same strict parser (400)
    /// as creation instead of axum's extractor rejection (422 and no `error_msg`).
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub expire_days: Option<Option<serde_json::Value>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub description: Option<Option<String>>,
}

/// Validate the update form of `expire_days`: missing = keep, `null` or `0` =
/// clear (never expires), a positive integer in range = set; anything else 400.
fn parse_update_expire_days(
    raw: Option<Option<serde_json::Value>>,
) -> Result<Option<Option<i64>>, AppError> {
    match raw {
        None => Ok(None),
        Some(None) => Ok(Some(None)),
        Some(Some(value)) => Ok(Some(parse_expire_days_value(&value)?)),
    }
}

/// GET /api/v2.1/share-links/
///
/// Optional filters: `repo_id`, and `path` (exact path, used with `repo_id`).
pub async fn list_share_links_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListShareLinksQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let base_url = &state.config().server.site_url;
    let scope = auth.repo_scope();
    let infos = if let (Some(repo_id), Some(path)) = (&query.repo_id, &query.path) {
        // Filtering by a repo requires membership of that repo, and — for a
        // key — that the repo is inside its library scope.
        if !scope.allows_read(repo_id) {
            return Err(AppError::Forbidden);
        }
        state
            .permission_service()
            .check_repo_read(repo_id, auth.user_id)
            .await?;
        state
            .share_link_service()
            .list_share_links_for_path(base_url, repo_id, path, auth.user_id)
            .await?
    } else {
        let mut links = state
            .share_link_service()
            .list_share_links(base_url, auth.user_id)
            .await?;
        // A share token is a capability URL, so listing one for a library
        // outside the key's scope would hand the key that library.
        links.retain(|link| scope.allows_read(&link.repo_id));
        links
    };
    let items: Vec<serde_json::Value> = infos.iter().map(share::share_link_json).collect();

    Ok(Json(serde_json::Value::Array(items)))
}

/// POST /api/v2.1/share-links/
pub async fn create_share_link_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    JsonOrForm(v): JsonOrForm,
) -> Result<Json<serde_json::Value>, AppError> {
    crate::middleware::ensure_share_download_enabled(&state)?;
    let req = parse_link_request(&v)?;
    let expire_days = resolve_expire_days(&req)?;
    // A share link is a capability URL granting anonymous read access, so a
    // read-ceiling key must not mint one for its library.
    auth.ensure_repo_allowed(&req.repo_id, true)?;
    let info = state
        .share_link_service()
        .create_share_link_v21(
            &state.config(),
            &req.repo_id,
            &req.path,
            req.password.as_deref(),
            expire_days,
            req.description.as_deref(),
            auth.user_id,
            &auth.repo_scope(),
        )
        .await?;

    Ok(Json(share::share_link_created_json(&info)))
}

/// GET /api/v2.1/share-links/{token}/
pub async fn get_share_link_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    let info = state
        .share_link_service()
        .get_share_link_v21(
            &state.config().server.site_url,
            &token,
            auth.user_id,
            &auth.repo_scope(),
        )
        .await?;

    Ok(Json(share::share_link_detail_json(&info)))
}

/// POST /api/v2.1/multi-share-links/
///
/// Identical to POST /api/v2.1/share-links/; used by the Android client.
pub async fn create_multi_share_link_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    JsonOrForm(v): JsonOrForm,
) -> Result<Json<serde_json::Value>, AppError> {
    crate::middleware::ensure_share_download_enabled(&state)?;
    let req = parse_link_request(&v)?;
    let expire_days = resolve_expire_days(&req)?;
    // Same capability URL as POST /share-links/: the caller needs write access
    // to the library, not merely its read ceiling.
    auth.ensure_repo_allowed(&req.repo_id, true)?;
    let info = state
        .share_link_service()
        .create_share_link_v21(
            &state.config(),
            &req.repo_id,
            &req.path,
            req.password.as_deref(),
            expire_days,
            req.description.as_deref(),
            auth.user_id,
            &auth.repo_scope(),
        )
        .await?;

    Ok(Json(share::share_link_created_json(&info)))
}

/// DELETE /api/v2.1/share-links/{token}/
pub async fn delete_share_link_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    // The service applies the caller's per-library write ceiling (the token
    // names its library only in the database) before revoking the link.
    let _ = state
        .share_link_service()
        .delete_share_link_v21(&token, auth.user_id, &auth.repo_scope())
        .await?;
    // seahub's delete is idempotent: a token that no longer resolves still
    // answers success, so a stale page or a double submit is not an error.
    Ok(ok_json())
}

/// PUT /api/v2.1/share-links/{token}/
pub async fn update_share_link_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
    Json(req): Json<UpdateLinkRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let expire_days = parse_update_expire_days(req.expire_days)?;
    let info = state
        .share_link_service()
        .update_share_link_v21(
            &state.config(),
            &token,
            auth.user_id,
            req.password,
            expire_days,
            req.description,
            &auth.repo_scope(),
        )
        .await?;

    Ok(Json(share::share_link_json(&info)))
}

/// GET /api/v2.1/upload-links/
///
/// Optional filters: `repo_id`, and `path` (exact path, used with `repo_id`).
pub async fn list_upload_links_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListUploadLinksQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let scope = auth.repo_scope();
    let items = if let (Some(repo_id), Some(path)) = (&query.repo_id, &query.path) {
        // Filtering by a repo requires membership of that repo, and — for a
        // key — that the repo is inside its library scope.
        if !scope.allows_read(repo_id) {
            return Err(AppError::Forbidden);
        }
        state
            .permission_service()
            .check_repo_read(repo_id, auth.user_id)
            .await?;
        state
            .upload_link_service()
            .list_upload_links_for_path(repo_id, path, auth.user_id)
            .await?
    } else {
        let mut items = state
            .upload_link_service()
            .list_upload_links_v21(auth.user_id)
            .await?;
        items.retain(|item| {
            item.get("repo_id")
                .and_then(|value| value.as_str())
                .is_some_and(|repo_id| scope.allows_read(repo_id))
        });
        items
    };
    Ok(Json(serde_json::Value::Array(items)))
}

/// POST /api/v2.1/upload-links/
pub async fn create_upload_link_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    JsonOrForm(v): JsonOrForm,
) -> Result<Json<serde_json::Value>, AppError> {
    crate::middleware::ensure_share_upload_enabled(&state)?;
    let req = parse_link_request(&v)?;
    let expire_days = resolve_expire_days(&req)?;
    let has_password = req.password.is_some();
    // An upload link is anonymous write access: a read-ceiling key must not
    // mint one even though it is bound to the library.
    auth.ensure_repo_allowed(&req.repo_id, true)?;

    let info = state
        .upload_link_service()
        .create_upload_link_v21(
            &state.config(),
            &req.repo_id,
            &req.path,
            req.password,
            expire_days,
            req.description,
            auth.user_id,
            &auth.repo_scope(),
        )
        .await?;

    Ok(Json(link::upload_link_created_json(&info, has_password)))
}

/// DELETE /api/v2.1/upload-links/clean-invalid/
pub async fn clean_invalid_upload_links_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let scope = auth.repo_scope();
    // Cleaning is a write on the links' libraries, so the service applies the
    // scope's write ceiling and skips read-only bindings.
    let count = state
        .upload_link_service()
        .clean_invalid_upload_links_v21(auth.user_id, &scope)
        .await?;
    Ok(Json(serde_json::json!({"success": true, "deleted": count})))
}

/// GET /api/v2.1/upload-links/{token}/
pub async fn get_upload_link_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    let info = state
        .upload_link_service()
        .get_upload_link_v21(
            &state.config().server.site_url,
            &token,
            auth.user_id,
            &auth.repo_scope(),
        )
        .await?;
    Ok(Json(info))
}

/// PUT /api/v2.1/upload-links/{token}/
pub async fn update_upload_link_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
    Json(req): Json<UpdateLinkRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let expire_days = parse_update_expire_days(req.expire_days)?;
    // The service applies the caller's per-library write ceiling before writing
    // the row and returns the old id so the tokens minted from the link can be
    // revoked below.
    let (updated, old_link_id) = state
        .upload_link_service()
        .update_upload_link_v21(
            &state.config(),
            &token,
            auth.user_id,
            expire_days,
            req.password,
            req.description,
            &auth.repo_scope(),
        )
        .await?;

    if !updated {
        return Err(AppError::NotFound("upload link not found".into()));
    }
    // The link's password and expiry gate the anonymous upload tokens already
    // minted from it; a successful update must invalidate them, or a visitor
    // holding a one-hour token keeps uploading under the terms just changed.
    let revoked = state.token_manager.revoke_upload_link(old_link_id);
    if revoked > 0 {
        tracing::debug!(
            link_id = old_link_id,
            revoked,
            "revoked upload-link tokens after link update"
        );
    }
    Ok(ok_json())
}

/// DELETE /api/v2.1/upload-links/{token}/
///
/// Returns bare `true` (not an object): the Android client parses this as `Single<Boolean>`.
pub async fn delete_upload_link_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    // Revoking an anonymous write capability is a write on its library; the
    // service applies that ceiling and also revokes the minted upload tokens.
    let _ = state
        .upload_link_service()
        .delete_upload_link_v21_by_token(
            &token,
            auth.user_id,
            Some(&state.token_manager),
            &auth.repo_scope(),
        )
        .await?;
    // seahub's delete is idempotent (see the share-link variant).
    Ok(Json(serde_json::Value::Bool(true)))
}

/// GET /api/v2.1/upload-links/{token}/upload/
///
/// Returns a short-lived upload URL for anyone holding the token.
pub async fn get_upload_link_upload_url_v21(
    headers: axum::http::HeaderMap,
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    // The server-wide kill switch must gate this token mint too: otherwise a
    // shared token still yields an upload URL while anonymous links are disabled.
    crate::middleware::ensure_share_upload_enabled(&state)?;

    // No CSRF guard on purpose: the capability is the link token itself, which a
    // holder can already exchange, and `public-upload.js` legitimately calls this
    // with `credentials: same-origin` and no CSRF header.

    let link = crate::handler::web::link_gate::resolve_upload_link(&state, &token).await?;

    // Password-protected links need the `visited_ufs_{token}` session flag set
    // by the web password form (matching seahub), or the password is bypassed.
    // The signature covers the link's current password version, so a cookie
    // issued before a password change no longer mints an upload token.
    if link.password.is_some()
        && !crate::middleware::csrf::has_valid_upload_link_cookie(
            &headers,
            &token,
            link.password.as_deref().unwrap_or(""),
            &state.csrf_secret,
        )
    {
        return Err(AppError::Forbidden);
    }

    // An anonymous upload link cannot write ciphertext into an encrypted library
    // (no per-user key cache entry for the visitor), so refuse to mint a token;
    // official clients never offer this action for encrypted libraries. Minting
    // also requires that the link's creator still has write access (the token
    // endpoint re-checks this too).
    let identity = state
        .upload_link_service()
        .upload_link_token_identity(&link.repo_id, link.creator_id)
        .await?;

    let upload_token = state.token_manager.generate(
        &link.repo_id,
        link.creator_id,
        &identity.creator_email,
        "upload",
        &link.path,
    );

    // Link the upload token back to the upload link so we can count uploads, and
    // carry the link's own expiry: the token's one-hour lifetime must not outlive
    // a link that expires in five minutes.
    state
        .token_manager
        .set_upload_link(&upload_token, link.id, link.expires_at);

    let upload_url = format!("/upload-aj/{}", upload_token);

    Ok(Json(serde_json::json!({"upload_link": upload_url})))
}

/// GET /api/v2.1/repos/{repo_id}/upload-links/
pub async fn list_repo_upload_links_v21(
    path: crate::middleware::repo_extractor::RepoPathRead,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let repo_id = path.repo_id;
    let items = state
        .upload_link_service()
        .list_upload_links_for_repo_v21(
            &state.config().server.site_url,
            &repo_id,
            path.user.user_id,
        )
        .await?;
    Ok(Json(serde_json::Value::Array(items)))
}
