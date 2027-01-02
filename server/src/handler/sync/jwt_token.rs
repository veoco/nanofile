use axum::{
    Json, Router,
    extract::{Path, State},
};
use serde::Serialize;
use std::sync::Arc;

use crate::AppState;
use crate::middleware::auth::SyncRepoRead;
use base::error::AppError;

/// Seafile format: `{"jwt_token": "..."}`
#[derive(Serialize)]
pub struct JwtTokenResponse {
    pub jwt_token: String,
}

/// GET /seafhttp/repo/{repo_id}/jwt-token
///
/// A JWT for the notification server, encoding the repo_id, username (email) and
/// expiry and signed HS256 with the configured notification private key. seaf-cli
/// calls this before connecting to the notification WebSocket.
pub async fn get_jwt_token(
    State(state): State<Arc<AppState>>,
    auth: SyncRepoRead,
    Path(repo_id): Path<String>,
) -> Result<Json<JwtTokenResponse>, AppError> {
    if state.notification_manager.is_none() {
        return Err(AppError::NotFound("notification not configured".into()));
    }

    let private_key = &state.config().notification.private_key;
    if private_key.is_empty() {
        return Err(AppError::Internal(
            "notification private key not configured".into(),
        ));
    }

    let user = match state
        .account_state_service()
        .load_account_state(auth.user_id)
        .await?
    {
        crate::service::auth::account_state::AccountState::Active(user) => user,
        _ => return Err(AppError::NotFound("user not found".into())),
    };
    let user_email = user.email;

    let now = chrono::Utc::now().timestamp();
    // Seafile uses 3 days (259200 seconds) for the notification JWT expiration.
    let exp = now + 259200;

    let claims = serde_json::json!({
        "repo_id": repo_id,
        "username": user_email,
        "exp": exp,
        // Binds the three-day token to the account's current credential
        // generation: a password change/reset, 2FA enablement, deactivation or
        // device wipe bumps it and the token stops validating.
        "credential_epoch": user.credential_epoch,
    });

    // Sign with the subscription-specific subkey, never the raw notification key: the
    // raw key also authorises posting events, and this token goes to every member.
    let sub_key = crate::notification::keys::subscription_key(private_key);

    let token = crate::service::auth::hs256::encode(&claims, &sub_key)
        .map_err(|e| AppError::Internal(format!("JWT encoding error: {e}")))?;

    Ok(Json(JwtTokenResponse { jwt_token: token }))
}

pub fn jwt_token_routes() -> Router<Arc<AppState>> {
    Router::new().route("/{repo_id}/jwt-token", axum::routing::get(get_jwt_token))
}
