use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;

use crate::AppState;
use crate::handler::ok_json;
use crate::middleware::auth::AuthUser;
use crate::middleware::repo_extractor::RepoPathRead;
use crate::service::repo::password::PasswordService;
use base::error::AppError;

#[derive(Deserialize)]
pub struct SetPasswordRequest {
    pub password: Option<String>,
}

#[derive(Deserialize)]
pub struct ChangePasswordRequest {
    pub old_password: Option<String>,
    pub new_password: Option<String>,
}

/// POST /api/v2.1/repos/{repo_id}/set-password/
///
/// The endpoint the Android client uses before downloading from an encrypted library.
/// It verifies the same password as `POST /api2/repos/{id}/?op=setpassword`, so it must
/// share that endpoint's per-(user, repo) failed-attempt meter: otherwise it is an
/// unmetered oracle against a KDF whose iteration count the wire protocol fixes at 1000.
pub async fn set_password_v21(
    path: RepoPathRead,
    State(state): State<Arc<AppState>>,
    Json(body): Json<SetPasswordRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let repo_id = &path.repo_id;
    let user_id = path.user.user_id;

    // Reserve the attempt budget before the KDF: the reservation is atomic, so a
    // concurrent burst cannot all pass the check and then run their library-chosen
    // derivations at once.
    if !state
        .auth_limiters
        .begin_repo_password_attempt(user_id, repo_id)
    {
        return Err(AppError::TooManyRequests);
    }

    let password = body
        .password
        .ok_or_else(|| AppError::BadRequest("password required".into()))?;

    PasswordService::set_password(
        &state.password_manager,
        &state.repos,
        repo_id,
        user_id,
        &password,
    )
    .await?;

    state
        .auth_limiters
        .clear_repo_password_failures(user_id, repo_id);

    Ok(ok_json())
}

/// PUT .../set-password/?operation=change-password — change an encrypted repo's
/// password.
pub async fn change_password_v21(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Path(repo_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    Json(body): Json<ChangePasswordRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let operation = params.get("operation").map(|s| s.as_str());

    match operation {
        Some("change-password") => {
            // Rotating the password rewrites the repo-wide `magic` and `random_key`,
            // locking out every other member who only knew the old password. That is
            // a library-wide cryptographic operation, hence owner-only.
            crate::service::permission::check_repo_owner(
                state.repos.member.as_ref(),
                &repo_id,
                auth.user_id,
            )
            .await?;

            let old_password = body
                .old_password
                .ok_or_else(|| AppError::BadRequest("old_password required".into()))?;
            let new_password = body
                .new_password
                .ok_or_else(|| AppError::BadRequest("new_password required".into()))?;

            // The old password is verified by the library's stored verifier, so this
            // shares the same per-(user, repo) budget as `?op=setpassword`; reserve
            // it before either KDF runs.
            if !state
                .auth_limiters
                .begin_repo_password_attempt(auth.user_id, &repo_id)
            {
                return Err(AppError::TooManyRequests);
            }

            match PasswordService::change_password(
                &state.password_manager,
                &state.repos,
                &repo_id,
                auth.user_id,
                &old_password,
                &new_password,
            )
            .await
            {
                Ok(()) => {
                    state
                        .auth_limiters
                        .clear_repo_password_failures(auth.user_id, &repo_id);
                    Ok(ok_json())
                }
                // The failed attempt was already recorded by the reservation.
                Err(e) => Err(e),
            }
        }
        Some("check-password") => {
            let is_set = state
                .password_manager
                .is_password_set(&repo_id, auth.user_id)
                .await;
            Ok(Json(serde_json::json!({"is_set": is_set})))
        }
        _ => Err(AppError::BadRequest(
            "unknown operation; use change-password or check-password".into(),
        )),
    }
}
