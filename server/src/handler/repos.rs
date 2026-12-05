use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;

use crate::AppState;
use crate::handler::{MAX_SMALL_BODY_BYTES, read_body_limited};
use crate::middleware::auth::AuthUser;
use crate::service::repo::service;
pub use crate::service::repo::service::{
    DownloadInfoResponse, RepoInfo, V21RepoInfo, V21RepoListResponse,
};
use base::error::AppError;
use infra::common::util::extract_multipart_field;

/// Accept an integer that may arrive as a JSON number or as a string.
///
/// Official clients send form/multipart bodies where every value is a string
/// (the desktop client sends `enc_version` as `"4"` via `QString::number`), so a
/// strict `i32` would reject the request.
fn de_int_or_string<'de, D>(deserializer: D) -> Result<Option<i32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum IntOrString {
        Int(i64),
        Str(String),
    }

    let value = Option::<IntOrString>::deserialize(deserializer)?;
    match value {
        None => Ok(None),
        Some(IntOrString::Int(v)) => i32::try_from(v)
            .map(Some)
            .map_err(|_| serde::de::Error::custom(format!("value out of range: {v}"))),
        Some(IntOrString::Str(s)) => {
            let s = s.trim();
            if s.is_empty() {
                return Ok(None);
            }
            s.parse::<i32>().map(Some).map_err(serde::de::Error::custom)
        }
    }
}

#[derive(Deserialize)]
pub struct CreateRepoRequest {
    pub name: String,
    pub desc: Option<String>,
    pub repo_id: Option<String>,
    #[serde(default, deserialize_with = "de_int_or_string")]
    pub encrypted: Option<i32>,
    #[serde(default, deserialize_with = "de_int_or_string")]
    pub enc_version: Option<i32>,
    pub magic: Option<String>,
    pub random_key: Option<String>,
    /// Per-library random salt for `enc_version` 4 libraries; ignored for v2 (fixed salt).
    pub salt: Option<String>,
    /// `pwd_hash` verifier triple a client pre-computed when `/api2/server-info/`
    /// advertised an algorithm; when `pwd_hash_algo` is present the client omits
    /// `magic` and the library is identified by this triple from then on.
    pub pwd_hash_algo: Option<String>,
    pub pwd_hash_params: Option<String>,
    pub pwd_hash: Option<String>,
    /// Sent by clients that let the server hash the password instead of `magic`.
    pub passwd: Option<String>,
}

pub fn repo_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/{repo_id}/",
            axum::routing::get(get_repo)
                .post(crate::handler::repo_password::repo_post_handler)
                .delete(delete_repo),
        )
        .route(
            "/{repo_id}/download-info/",
            axum::routing::get(download_info),
        )
        .route(
            "/{repo_id}/upload-link/",
            axum::routing::get(get_upload_link),
        )
        .route(
            "/{repo_id}/update-link/",
            axum::routing::get(get_update_link),
        )
}

pub async fn list_repos(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<RepoInfo>>, AppError> {
    let mut repos = state
        .repo_service()
        .list_repos(auth.user_id, &auth.email)
        .await?;
    // A key bound to specific libraries must not enumerate the others.
    let scope = auth.repo_scope();
    repos.retain(|repo| scope.allows_read(&repo.id));
    Ok(Json(repos))
}

pub async fn create_repo(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<(StatusCode, Json<RepoInfo>), AppError> {
    // Support JSON (web), form-encoded (desktop) and multipart/form-data (Android).
    //
    // Both parse failures must be 400; the branch is chosen by content type so a
    // bad form field is reported instead of falling through to the multipart parser.
    let content_type = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let repo_req: CreateRepoRequest = if content_type.contains("json") {
        serde_json::from_slice(&bytes)
            .map_err(|e| AppError::BadRequest(format!("invalid JSON body: {e}")))?
    } else if content_type.contains("multipart/form-data") {
        // The Android client sends multipart/form-data with `name`, optional
        // `desc` and a bare `passwd` for an encrypted library; every field the
        // other encodings accept must be read here too.
        let field = |name: &str| extract_multipart_field(&bytes, name);
        CreateRepoRequest {
            name: field("name").ok_or_else(|| AppError::BadRequest("name required".into()))?,
            desc: field("desc"),
            repo_id: field("repo_id"),
            encrypted: field("encrypted").and_then(|v| v.trim().parse().ok()),
            enc_version: field("enc_version").and_then(|v| v.trim().parse().ok()),
            magic: field("magic"),
            random_key: field("random_key"),
            salt: field("salt"),
            pwd_hash_algo: field("pwd_hash_algo"),
            pwd_hash_params: field("pwd_hash_params"),
            pwd_hash: field("pwd_hash"),
            passwd: field("passwd"),
        }
    } else {
        // Default (and explicit `application/x-www-form-urlencoded`): desktop client.
        serde_urlencoded::from_bytes::<CreateRepoRequest>(&bytes)
            .map_err(|e| AppError::BadRequest(format!("invalid form body: {e}")))?
    };

    let peer = auth.device.as_ref().map(|device| device.peer());
    let repo_info = state
        .repo_service()
        .create_repo(
            state.db.as_ref(),
            auth.user_id,
            &auth.email,
            &repo_req.name,
            &repo_req.desc.clone().unwrap_or_default(),
            repo_req.repo_id.clone(),
            repo_req.encrypted.unwrap_or(0),
            repo_req.enc_version.unwrap_or(0),
            repo_req.magic.clone(),
            repo_req.random_key.clone(),
            repo_req.salt.clone(),
            service::PwdHash::from_request(
                repo_req.pwd_hash.clone(),
                repo_req.pwd_hash_algo.clone(),
                repo_req.pwd_hash_params.clone(),
            ),
            repo_req.passwd.as_deref(),
            &service::EncryptedLibraryPolicy::from_config(&state.config().server),
            peer.as_ref(),
            state.config().auth.sync_token_ttl_days,
        )
        .await?;

    state.left_panel_cache.clear_all();

    // 200, not 201: seahub and the official reference answer 200 here, and the
    // sync daemon checks `status != 200` exactly, so a 201 breaks creating a
    // library from the SeaDrive drive root.
    Ok((StatusCode::OK, Json(repo_info)))
}

pub async fn get_repo(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(repo_id): Path<String>,
) -> Result<Json<RepoInfo>, AppError> {
    let repo_info = state
        .repo_service()
        .get_repo(&repo_id, auth.user_id, &auth.email)
        .await?;
    Ok(Json(repo_info))
}

/// `POST /api2/repos/{repo_id}/?op=rename`
///
/// `repo_name` arrives as JSON, form-urlencoded or multipart (`name="repo_name"`).
pub async fn rename_repo(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(repo_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    req: axum::http::Request<Body>,
) -> Result<Json<serde_json::Value>, AppError> {
    match params.get("op").map(|s| s.as_str()) {
        Some("rename") => {}
        _ => return Err(AppError::BadRequest("invalid operation".into())),
    }

    let (_parts, body) = req.into_parts();
    let bytes = read_body_limited(body, MAX_SMALL_BODY_BYTES).await?;

    let repo_name = parse_body_field(&bytes, "repo_name", "repo_name required")?;

    state
        .repo_service()
        .rename_repo(state.db.as_ref(), &repo_id, auth.user_id, &repo_name)
        .await?;

    state.left_panel_cache.clear_all();

    Ok(Json(serde_json::Value::String("success".to_string())))
}

#[derive(Deserialize)]
struct UpdateRepoRequest {
    repo_name: Option<String>,
    description: Option<String>,
    history_limit: Option<i32>,
    history_ttl_days: Option<i32>,
}

/// `POST /api2/repos/{repo_id}/?op=update` — update name/description (owner only).
pub async fn update_repo(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(repo_id): Path<String>,
    req: axum::http::Request<Body>,
) -> Result<Json<serde_json::Value>, AppError> {
    let (_parts, body) = req.into_parts();
    let bytes = read_body_limited(body, MAX_SMALL_BODY_BYTES).await?;

    let update: UpdateRepoRequest = serde_json::from_slice(&bytes)
        .map_err(|e| AppError::BadRequest(format!("invalid JSON: {e}")))?;

    state
        .repo_service()
        .update_repo(
            state.db.as_ref(),
            &repo_id,
            auth.user_id,
            update.repo_name,
            update.description,
            update.history_limit,
            update.history_ttl_days,
        )
        .await?;

    state.left_panel_cache.clear_all();

    Ok(Json(serde_json::Value::String("success".to_string())))
}

/// Extract a field from a POST body via the JSON → form → multipart probe.
pub(super) fn parse_body_field(
    bytes: &[u8],
    field: &str,
    error_msg: &str,
) -> Result<String, AppError> {
    infra::common::util::extract_body_field(bytes, field)
        .ok_or_else(|| AppError::BadRequest(error_msg.into()))
}

pub async fn delete_repo(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(repo_id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    state
        .repo_service()
        .delete_repo(state.db.as_ref(), &repo_id, auth.user_id)
        .await?;

    state.left_panel_cache.clear_all();

    Ok(Json(serde_json::Value::String("success".to_string())))
}

pub async fn download_info(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(repo_id): Path<String>,
) -> Result<Json<DownloadInfoResponse>, AppError> {
    // Mints a long-lived sync token on a GET; see `repo_tokens`.
    crate::middleware::require_csrf_for_cookie_session(&headers, &state.csrf_secret)?;

    let peer = auth.device.as_ref().map(|device| device.peer());
    let info = state
        .repo_service()
        .download_info(
            &repo_id,
            auth.user_id,
            peer.as_ref(),
            state.config().auth.sync_token_ttl_days,
        )
        .await?;
    Ok(Json(info))
}

#[derive(Deserialize)]
pub struct LinkQuery {
    pub p: Option<String>,
    pub from: Option<String>,
    pub replace: Option<String>,
}

pub async fn get_upload_link(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(repo_id): Path<String>,
    Query(query): Query<LinkQuery>,
) -> Result<Json<String>, AppError> {
    // Mints an upload capability on a GET; see `repo_tokens` in this module.
    crate::middleware::require_csrf_for_cookie_session(&headers, &state.csrf_secret)?;

    let parent_dir = query.p.as_deref().unwrap_or("/");

    // Use the same Host-aware base as download links: with `site_url` left at
    // its built-in loopback default, a LAN client that reached the server by
    // address must be told to upload to *that* address, not to 127.0.0.1.
    let base_url = state.download_base(&headers);

    let url = state
        .repo_service()
        .get_upload_link(
            &state.token_manager,
            &base_url,
            &repo_id,
            auth.user_id,
            &auth.email,
            parent_dir,
            query.from.as_deref(),
            query.replace.as_deref(),
        )
        .await?;

    Ok(Json(url))
}

pub async fn get_update_link(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(repo_id): Path<String>,
    Query(query): Query<LinkQuery>,
) -> Result<Json<String>, AppError> {
    // Mints an update capability on a GET; see `repo_tokens` in this module.
    crate::middleware::require_csrf_for_cookie_session(&headers, &state.csrf_secret)?;

    let parent_dir = query.p.as_deref().unwrap_or("/");

    let base_url = state.download_base(&headers);

    let url = state
        .repo_service()
        .get_update_link(
            &state.token_manager,
            &base_url,
            &repo_id,
            auth.user_id,
            &auth.email,
            parent_dir,
            query.from.as_deref(),
        )
        .await?;

    Ok(Json(url))
}

/// `GET /api2/repo-tokens/?repos=id1,id2` — batch sync tokens for the listed repos.
pub async fn repo_tokens(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<HashMap<String, String>>, AppError> {
    // Minting a long-lived repo token is a state change served on GET, so a
    // cross-site navigation carrying the session cookie must not trigger it;
    // bearer callers are unaffected (cross-site requests cannot set that header).
    crate::middleware::require_csrf_for_cookie_session(&headers, &state.csrf_secret)?;

    let repos_param = params
        .get("repos")
        .ok_or_else(|| AppError::BadRequest("repos parameter required".into()))?;
    // A key bound to specific libraries may only mint tokens for those, and a
    // read-only binding must not mint a token that the sync protocol would treat
    // as write access. Other ids are dropped rather than rejected, matching the
    // service's visibility rules.
    let scope = auth.repo_scope();
    let repo_ids: Vec<&str> = repos_param
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && scope.allows_write(s))
        .collect();

    let peer = auth.device.as_ref().map(|device| device.peer());
    let result = state
        .repo_service()
        .repo_tokens(
            &repo_ids,
            auth.user_id,
            peer.as_ref(),
            state.config().auth.sync_token_ttl_days,
        )
        .await?;

    Ok(Json(result))
}

/// GET /api/v2.1/repos/
pub async fn list_repos_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
) -> Result<Json<V21RepoListResponse>, AppError> {
    let mut response = state
        .repo_service()
        .list_repos_v21(auth.user_id, &auth.email)
        .await?;
    let scope = auth.repo_scope();
    response
        .repos
        .retain(|repo| scope.allows_read(&repo.repo_id));
    Ok(Json(response))
}

/// GET /api/v2.1/repos/{repo_id}/
pub async fn get_repo_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(repo_id): Path<String>,
) -> Result<Json<V21RepoInfo>, AppError> {
    let repo_info = state
        .repo_service()
        .get_repo_v21(&repo_id, auth.user_id, &auth.email)
        .await?;
    Ok(Json(repo_info))
}

pub async fn delete_repo_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(repo_id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    state
        .repo_service()
        .delete_repo(state.db.as_ref(), &repo_id, auth.user_id)
        .await?;

    state.left_panel_cache.clear_all();

    Ok(Json(serde_json::Value::String("success".to_string())))
}

/// `GET /api2/default-repo/` — the user's default (primary) library.
/// Returns `{"exists": bool, "repo_id": <id>}` (matching seahub's `DefaultRepoView`).
pub async fn get_default_repo(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let default_id = state.repo_service().default_repo_id(auth.user_id).await?;
    let scope = auth.repo_scope();
    match default_id.filter(|id| scope.allows_read(id)) {
        Some(id) => Ok(Json(serde_json::json!({"exists": true, "repo_id": id}))),
        None => Ok(Json(serde_json::json!({"exists": false}))),
    }
}

/// `POST /api2/default-repo/` — find-or-create the default library, creating
/// "My Library" when the user owns no repo yet (seahub's default name).
pub async fn create_default_repo(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let default_id = state.repo_service().default_repo_id(auth.user_id).await?;
    let id = match default_id {
        Some(id) if auth.ensure_repo_allowed(&id, false).is_ok() => id,
        // A bound key must not be handed a library id outside its scope. The GET
        // form answers `exists: false`; this route creates state, so it refuses.
        Some(_) => return Err(AppError::Forbidden),
        None => {
            let peer = auth.device.as_ref().map(|device| device.peer());
            let repo_info = state
                .repo_service()
                .create_repo(
                    state.db.as_ref(),
                    auth.user_id,
                    &auth.email,
                    "My Library",
                    "My Library",
                    None,
                    0,
                    0,
                    None,
                    None,
                    None,
                    service::PwdHash::default(),
                    None,
                    &service::EncryptedLibraryPolicy::from_config(&state.config().server),
                    peer.as_ref(),
                    state.config().auth.sync_token_ttl_days,
                )
                .await?;
            repo_info.id
        }
    };
    state.left_panel_cache.clear_all();
    Ok(Json(serde_json::json!({"repo_id": id})))
}
