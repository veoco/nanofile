use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use std::sync::Arc;

use crate::AppState;
use crate::handler::ok_json;
use base::error::AppError;

/// POST /api2/device-wiped/
///
/// A wiped device reports itself so the server drops the credentials it holds. Both
/// official shapes must work: desktop Qt sends `application/x-www-form-urlencoded` with
/// a `token` field and no `Authorization` header
/// (`seafile-client/src/api/requests.cpp:1225-1235`), Android an empty multipart POST
/// with `Authorization: Token <token>` (`AccountService.java:24-26`). Scoping by the
/// reporting token's owner prevents cross-user session revocation.
pub async fn device_wiped(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: String,
) -> Result<Json<serde_json::Value>, AppError> {
    let token = match crate::middleware::auth::bearer_token(&headers) {
        crate::middleware::auth::BearerToken::Token(token) => token.to_string(),
        // A header that names our scheme but has no token is a failed credential,
        // not "no header": do not silently switch to the body field.
        crate::middleware::auth::BearerToken::Malformed => return Err(AppError::Unauthorized),
        crate::middleware::auth::BearerToken::Missing => {
            infra::common::util::extract_body_field(body.as_bytes(), "token")
                .ok_or_else(|| AppError::BadRequest("token required".into()))?
        }
    };

    // The token rules (exists, unexpired, not 2FA-pending, reported a device) and
    // the revocation itself belong to the service; a bad token is a 400 with the
    // same wording it has always used.
    let svc = state.sso_service();
    let user_id = svc.device_wiped_with_token(&token).await?;
    // The device's `/files/…` and `/upload-api/…` capability
    // URLs are credentials too, and they are not addressed by device id, so drop
    // all of the user's outstanding ones.
    state.token_manager.revoke_user(user_id);

    Ok(ok_json())
}
