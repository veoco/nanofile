//! The legacy repository POST path and its password operations.
//!
//! `POST /api2/repos/{repo_id}/` multiplexes the `op` query parameter, so the
//! route table can only require the broad `library.update`; the password
//! branches add `library.password` here.

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use std::collections::HashMap;
use std::sync::Arc;

use crate::AppState;
use crate::domain::capability::Capability;
use crate::handler::{MAX_SMALL_BODY_BYTES, ok_json, read_body_limited};
use crate::middleware::auth::AuthUser;
use crate::service::repo::password::PasswordService;
use base::error::AppError;

use super::repos::{parse_body_field, rename_repo, update_repo};
/// `POST /api2/repos/{repo_id}/` — dispatch on the `op` query parameter.
pub async fn repo_post_handler(
    auth: AuthUser,
    state: State<Arc<AppState>>,
    Path(repo_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    req: axum::http::Request<Body>,
) -> Result<Json<serde_json::Value>, AppError> {
    match params.get("op").map(|s| s.as_str()) {
        Some("rename") => rename_repo(auth, state, Path(repo_id), Query(params), req).await,
        Some("update") => update_repo(auth, state, Path(repo_id), req).await,
        Some("setpassword") => set_repo_password_v2(auth, state, Path(repo_id), req).await,
        Some("checkpassword") => check_repo_password_v2(auth, state, Path(repo_id), req).await,
        // The official desktop client sets a library password with a bare
        // `POST /api2/repos/{id}/` carrying form field `password` and no `op`
        // (`requests.cpp:701-711`); route that to the same service as `?op=setpassword`.
        _ => set_repo_password_bare(auth, state, Path(repo_id), req).await,
    }
}

/// A wrong library password, in the shape each client recognises.
///
/// The desktop Qt client branches on the 400 status (`set-repo-password-dialog.cpp:57-60`)
/// while iOS matches `error_msg == "Incorrect password"` (`SeafRepos.m:250-256`);
/// both are satisfied by this. The v2.1 endpoint keeps its 440 because Android
/// maps that status (`ExceptionUtils.java:209-217`).
fn incorrect_password() -> AppError {
    AppError::BadRequest("Incorrect password".into())
}

/// `POST /api2/repos/{repo_id}/` — the desktop client's password-set form.
///
/// Differs from [`set_repo_password_v2`] only in returning "invalid operation"
/// when no `password` field is present.
pub async fn set_repo_password_bare(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(repo_id): Path<String>,
    req: axum::http::Request<Body>,
) -> Result<Json<serde_json::Value>, AppError> {
    // This path multiplexes rename/update/delete-style operations, so the route
    // table can only require `library.update`; the password branches add the
    // finer capability here.
    auth.require_capability(Capability::LibraryPassword)?;

    let (_parts, body) = req.into_parts();
    let bytes = read_body_limited(body, MAX_SMALL_BODY_BYTES).await?;

    if infra::common::util::extract_body_field(&bytes, "password").is_none() {
        return Err(AppError::BadRequest(
            "invalid operation; use rename, update, setpassword, or checkpassword".into(),
        ));
    }

    set_repo_password_with_body(&state, auth.user_id, &repo_id, &bytes).await
}

/// `POST /api2/repos/{repo_id}/?op=setpassword` — set an encrypted repo's password
/// (v2 API). iOS calls this form and reads `error_msg` on failure.
pub async fn set_repo_password_v2(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(repo_id): Path<String>,
    req: axum::http::Request<Body>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth.require_capability(Capability::LibraryPassword)?;

    let (_parts, body) = req.into_parts();
    let bytes = read_body_limited(body, MAX_SMALL_BODY_BYTES).await?;

    set_repo_password_with_body(&state, auth.user_id, &repo_id, &bytes).await
}

/// Shared body of the v2 set-password surfaces.
///
/// Membership is checked first, otherwise this is a password oracle for any
/// authenticated non-member; the per-(user, repo) budget is reserved *before* the
/// KDF runs, so a concurrent burst cannot all pass the check and then execute
/// their (library-chosen, possibly expensive) derivations at once.
async fn set_repo_password_with_body(
    state: &Arc<AppState>,
    user_id: i32,
    repo_id: &str,
    bytes: &[u8],
) -> Result<Json<serde_json::Value>, AppError> {
    crate::service::permission::check_repo_read_permission(
        state.repos.member.as_ref(),
        repo_id,
        user_id,
    )
    .await?;

    if !state
        .auth_limiters
        .begin_repo_password_attempt(user_id, repo_id)
    {
        return Err(AppError::TooManyRequests);
    }

    let password = parse_body_field(bytes, "password", "password required")?;

    if let Err(e) = PasswordService::set_password(
        &state.password_manager,
        &state.repos,
        repo_id,
        user_id,
        &password,
    )
    .await
    {
        // The attempt was reserved before the KDF ran, so a wrong password needs no
        // second record here. Non-guess failures (unknown repo, not encrypted) spend
        // one slot; that is acceptable and keeps the common path lock-free.
        if matches!(e, base::error::AppError::RepoPasswdRequired) {
            return Err(incorrect_password());
        }
        return Err(e);
    }

    // A correct password clears the budget: clients re-submit the cached password
    // repeatedly (Android's download worker per download), so successes must not
    // accumulate.
    state
        .auth_limiters
        .clear_repo_password_failures(user_id, repo_id);

    Ok(ok_json())
}

/// `POST /api2/repos/{repo_id}/?op=checkpassword` — check an encrypted repo's
/// password (v2 API).
///
/// Verifies a caller-supplied `magic` (the password-equivalent the client derives
/// locally), so it is a password oracle and is metered with the same per-(user,
/// repo) limiter as `?op=setpassword`.
///
/// A `pwd_hash` library has no `magic` and is answered with a 400; upstream cannot
/// check one either (`strcmp` against an empty `repo->magic` always fails and
/// surfaces as a 500), and no official client calls this operation.
pub async fn check_repo_password_v2(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(repo_id): Path<String>,
    req: axum::http::Request<Body>,
) -> Result<Json<serde_json::Value>, AppError> {
    auth.require_capability(Capability::LibraryPassword)?;

    // Check user has access to this repo (matching seahub's check_folder_permission).
    crate::service::permission::check_repo_read_permission(
        state.repos.member.as_ref(),
        &repo_id,
        auth.user_id,
    )
    .await?;

    let (_parts, body) = req.into_parts();
    let bytes = read_body_limited(body, MAX_SMALL_BODY_BYTES).await?;

    let magic = parse_body_field(&bytes, "magic", "magic required")?;

    let repo_model = state
        .repos
        .repo
        .find_by_id(&repo_id)
        .await?
        .ok_or_else(|| AppError::NotFound("repo not found".into()))?;

    if repo_model.encrypted == 0 {
        return Err(AppError::BadRequest("repo is not encrypted".into()));
    }

    let stored_magic = repo_model
        .magic
        .as_deref()
        .ok_or_else(|| AppError::BadRequest("repo has no stored magic".into()))?;

    // Reserve the attempt budget before the comparison: only genuine guesses are
    // counted, and the reservation is atomic, so a concurrent burst cannot all pass
    // the check at once.
    if !state
        .auth_limiters
        .begin_repo_password_attempt(auth.user_id, &repo_id)
    {
        return Err(AppError::TooManyRequests);
    }

    use infra::crypto::verify::verify_magic;
    if verify_magic(stored_magic, &magic) {
        state
            .auth_limiters
            .clear_repo_password_failures(auth.user_id, &repo_id);
        Ok(ok_json())
    } else {
        // The attempt was already recorded by `begin_repo_password_attempt`.
        Err(AppError::RepoPasswdMagicRequired)
    }
}
