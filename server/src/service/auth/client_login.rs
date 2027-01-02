//! Browser sign-in through the desktop client's one-time "view on website" token.
//!
//! `POST /api2/client-login/` mints a 30-second token for the account that asks
//! for it; the client opens `GET /client-login/?token=…` in a browser, which only
//! renders a confirmation page naming the account. The session is created by the
//! confirmation POST, through [`complete`] — one token, one browser session, and
//! the token can be consumed exactly once (the conditional delete is the gate for
//! two requests racing on the same token).

use crate::domain::session_source::SessionSource;
use crate::repository::Repositories;
use crate::service::auth::session::{self, WebSession};
use base::error::AppError;

/// How long the one-time token stays exchangeable, in seconds (seahub's
/// `CLIENT_LOGIN_TOKEN_EXPIRATION`).
const TOKEN_TTL_SECS: i64 = 30;

/// The raw token is 16 random bytes as hex; anything else can never be a row.
const TOKEN_LEN: usize = 32;

/// Whether a one-time client-login token could be exchanged for a browser session.
pub enum ClientLoginOutcome {
    /// The token was valid and has been consumed; the browser now holds a session.
    SignedIn(WebSession),
    /// Missing, expired, already consumed or the account may no longer sign in.
    /// The caller redirects exactly as for any other unauthorised visitor.
    Invalid,
}

/// A database failure is not a sign-in decision: the page reports the same
/// opaque internal error the handler itself used before the logic moved here.
fn database_error() -> AppError {
    AppError::internal("database error")
}

/// The account a still-valid one-time token signs in as, for the confirmation
/// page. An expired token is deleted; an unknown or stale token has no account
/// to show (the POST refuses it).
pub async fn confirm_page_account(
    repos: &Repositories,
    raw_token: &str,
) -> Result<Option<String>, AppError> {
    if raw_token.len() != TOKEN_LEN {
        return Ok(None);
    }

    let Some(record) = repos
        .client_login_token
        .find_by_token(raw_token)
        .await
        .map_err(|_| database_error())?
    else {
        return Ok(None);
    };

    let now = chrono::Utc::now().timestamp();
    if (0..=TOKEN_TTL_SECS).contains(&(now - record.created_at)) {
        return Ok(Some(record.username));
    }
    let _ = repos.client_login_token.delete(record).await;
    Ok(None)
}

/// Exchange a one-time client-login token for a browser session.
///
/// The conditional delete happens before the account is looked up: two
/// concurrent confirmations both reach it, and only the request whose delete
/// removed the row may sign in.
pub async fn complete(
    repos: &Repositories,
    raw_token: &str,
    user_agent: Option<String>,
    ttl_days: u32,
) -> Result<ClientLoginOutcome, AppError> {
    if raw_token.len() != TOKEN_LEN {
        return Ok(ClientLoginOutcome::Invalid);
    }

    let Some(record) = repos
        .client_login_token
        .find_by_token(raw_token)
        .await
        .map_err(|_| database_error())?
    else {
        return Ok(ClientLoginOutcome::Invalid);
    };

    let now = chrono::Utc::now().timestamp();
    if !(0..=TOKEN_TTL_SECS).contains(&(now - record.created_at)) {
        let _ = repos.client_login_token.delete(record).await;
        return Ok(ClientLoginOutcome::Invalid);
    }

    // The username is read before the delete, which is the one-time-use gate.
    let username = record.username.clone();
    if !repos
        .client_login_token
        .delete_by_token(raw_token)
        .await
        .map_err(|_| database_error())?
    {
        return Ok(ClientLoginOutcome::Invalid);
    }

    // New rows name the account by id; the email fallback only serves rows
    // written before `user_id` existed (the migration backfills them).
    let user = match record.user_id {
        Some(user_id) => repos
            .user
            .find_by_id(user_id)
            .await
            .map_err(|_| database_error())?,
        None => repos
            .user
            .find_by_email(&username)
            .await
            .map_err(|_| database_error())?,
    };
    let Some(user) = user else {
        return Ok(ClientLoginOutcome::Invalid);
    };
    if !user.is_active || !user.email_verified {
        return Ok(ClientLoginOutcome::Invalid);
    }

    // The handoff has no "remember me" choice, so it does not follow the
    // password-form rule: it always expires after the configured lifetime. The
    // lifetime is validated to be positive (0 is rejected); a leaked 0 would
    // still produce an already-expired row and `Max-Age=0`.
    let max_age_seconds = Some(u64::from(ttl_days) * 86400);
    let session = session::create_session_with_max_age(
        repos,
        user.id,
        max_age_seconds,
        SessionSource::WebClientLogin,
        user_agent,
    )
    .await?;

    Ok(ClientLoginOutcome::SignedIn(session))
}
