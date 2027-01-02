//! Browser sessions: the raw token and lifetime a Web sign-in leaves in a cookie.
//!
//! Three surfaces mint one: the password form, its 2FA completion step, and the
//! automatic sign-in after an invitation registration. They share the lifetime
//! rule below so the cookie and the stored row cannot drift apart. The desktop
//! client's "view on website" handoff also stores a browser session, but with
//! its own lifetime rule, so it passes an explicit lifetime instead.
//!
//! Reading a cookie back (the Web UI extractor) and dropping one (logout) live
//! here too, so the `api_token` row behind a session is only ever interpreted in
//! one place.

use crate::domain::session_source::SessionSource;
use crate::repository::Repositories;
use crate::repository::api_token::CreateSessionTokenParams;
use crate::service::auth::token::generate_api_token;
use base::error::AppError;
use infra::entity::user;

/// A browser session that did not ask to be remembered lasts one day.
const UNREMEMBERED_WEB_SESSION_SECONDS: u64 = 86400;

/// A freshly created browser session.
pub struct WebSession {
    /// The raw token for the `seahub-session` cookie. Only its hash is stored.
    pub token: String,
    /// Lifetime shared by the session and CSRF cookies (`None` = browser-session
    /// cookie: the token never expires, so no `Max-Age` may be written).
    pub max_age_seconds: Option<u64>,
}

/// The account a live browser-session cookie resolves to.
pub struct BrowserSession {
    /// The account that owns the session; only an active, verified account is
    /// returned.
    pub user: user::Model,
    /// The `api_token` row id, so a session list can mark the current one.
    pub session_id: i32,
}

/// How long a browser session lasts. An unchecked "remember me" gives a one-day
/// session; a remembered one keeps the configured lifetime. The configured
/// lifetime must be positive (0 is rejected by config validation); a leaked 0
/// still fails closed to an immediately-expired session instead of a permanent
/// one.
pub fn web_session_seconds(ttl_days: u32, remember_me: bool) -> Option<u64> {
    if remember_me {
        configured_web_session_seconds(ttl_days)
    } else {
        Some(UNREMEMBERED_WEB_SESSION_SECONDS)
    }
}

/// The configured browser-session lifetime in seconds. Never `None`: `0` is
/// rejected by configuration validation and, defensively, would expire at once
/// rather than create a session cookie with no expiry.
fn configured_web_session_seconds(ttl_days: u32) -> Option<u64> {
    Some(u64::from(ttl_days).saturating_mul(86400))
}

/// Create a `SessionSource::Web`-style browser session for a password-form
/// sign-in (or the registration auto-login), following the "remember me" rule.
///
/// `source` distinguishes a password sign-in from the desktop client's
/// "view on website" handoff; only the former has a "remember me" choice, but
/// both store a browser session.
pub async fn create_web_session(
    repos: &Repositories,
    user_id: i32,
    ttl_days: u32,
    remember_me: bool,
    source: SessionSource,
    user_agent: Option<String>,
) -> Result<WebSession, AppError> {
    let max_age_seconds = web_session_seconds(ttl_days, remember_me);
    create_session_with_max_age(repos, user_id, max_age_seconds, source, user_agent).await
}

/// Create a browser session with an already-decided lifetime.
///
/// The invitation registration path has no "remember me" choice and applies
/// `api_token_ttl_days` verbatim. The configured lifetime is always positive
/// (0 is rejected), so a zero would only arise from a bypassed config and
/// still stores an already-expired row and a `Max-Age=0` cookie rather than a
/// permanent session.
pub async fn create_web_session_with_lifetime(
    repos: &Repositories,
    user_id: i32,
    max_age_seconds: Option<u64>,
    source: SessionSource,
    user_agent: Option<String>,
) -> Result<WebSession, AppError> {
    create_session_with_max_age(repos, user_id, max_age_seconds, source, user_agent).await
}

/// Resolve a raw `seahub-session` cookie to the account it belongs to.
///
/// `None` for an unknown or expired token, a 2FA-pending token (never a full
/// session), a deleted or deactivated account, or a failed lookup. The Web UI
/// answers every one of those the same way — with the login page — so the
/// extractor that calls this keeps no finer distinction.
pub async fn resolve_browser_session(
    repos: &Repositories,
    session_token: &str,
) -> Result<Option<BrowserSession>, AppError> {
    let Some(token_record) = repos.api_token.find_by_token(session_token).await? else {
        return Ok(None);
    };

    if let Some(expires_at) = token_record.expires_at
        && chrono::Utc::now().timestamp() > expires_at
    {
        return Ok(None);
    }

    // A 2FA pending token must not be usable as a full session.
    if token_record.is_pending {
        return Ok(None);
    }

    let Some(user) = repos.user.find_by_id(token_record.user_id).await? else {
        return Ok(None);
    };
    if !crate::service::auth::account_state::user_is_active(&user) {
        return Ok(None);
    }

    Ok(Some(BrowserSession {
        user,
        session_id: token_record.id,
    }))
}

/// Delete the browser session a raw cookie token names.
///
/// Idempotent: an unknown or already-revoked token is not an error, and a logout
/// must clear the cookie either way, so the caller may ignore the result.
pub async fn delete_browser_session(
    repos: &Repositories,
    session_token: &str,
) -> Result<(), AppError> {
    repos.api_token.delete_by_token(session_token).await
}

/// Record that `user_id` just signed in.
///
/// The password and 2FA paths do this inside `LoginService`; the invitation
/// auto-login creates its session separately, then records the sign-in here.
pub async fn record_login(repos: &Repositories, user_id: i32) -> Result<(), AppError> {
    repos
        .user
        .touch_last_login(user_id, chrono::Utc::now().timestamp())
        .await
}

/// Whether a Web sign-in is the first from this browser, for the owner's
/// "new login" notification.
///
/// `exclude_token` names the session row that was just created: the Web paths
/// insert it before they ask, and counting it would make every sign-in look new.
/// An unknown `User-Agent` is never "new" — see [`crate::service::mail::detect`].
pub async fn is_new_browser_login(
    repos: &Repositories,
    user_id: i32,
    agent: Option<&str>,
    exclude_token: Option<&str>,
) -> Result<bool, AppError> {
    let mut prior = repos.api_token.list_sessions(user_id).await?;
    if let Some(excluded) = exclude_token {
        let excluded_hash = infra::crypto::token_hash::sha256_hex(excluded);
        prior.retain(|session| session.token != excluded_hash);
    }
    Ok(crate::service::mail::detect::is_new_browser(&prior, agent))
}

/// Create a browser session whose lifetime is already decided.
///
/// The client-login handoff has no "remember me" checkbox, so it does not use
/// [`web_session_seconds`]: it always sets a `Max-Age` from the configured
/// lifetime, even when that lifetime is 0 (an already-expired row and
/// `Max-Age=0`). Keeping the lifetime explicit preserves that behaviour.
pub(crate) async fn create_session_with_max_age(
    repos: &Repositories,
    user_id: i32,
    max_age_seconds: Option<u64>,
    source: SessionSource,
    user_agent: Option<String>,
) -> Result<WebSession, AppError> {
    let token = generate_api_token();
    let now = chrono::Utc::now().timestamp();
    let expires_at = max_age_seconds.map(|seconds| now + seconds as i64);

    repos
        .api_token
        .create_session_token(CreateSessionTokenParams {
            user_id,
            token: token.clone(),
            created_at: now,
            expires_at,
            device_id: None,
            platform: None,
            device_name: None,
            client_version: None,
            is_pending: false,
            source,
            user_agent,
        })
        .await
        .map_err(|e| AppError::internal(format!("failed to create session token: {e}")))?;

    Ok(WebSession {
        token,
        max_age_seconds,
    })
}

#[cfg(test)]
mod tests {
    use super::web_session_seconds;

    #[test]
    fn unanswered_remember_me_is_one_day() {
        assert_eq!(web_session_seconds(180, false), Some(86400));
        // The unchecked default does not depend on the configured lifetime.
        assert_eq!(web_session_seconds(0, false), Some(86400));
    }

    #[test]
    fn remembered_sessions_use_the_configured_lifetime() {
        assert_eq!(web_session_seconds(7, true), Some(7 * 86400));
        // Config validation rejects 0; if it ever reached this helper it must
        // fail closed to an immediately-expired session, never a permanent one.
        assert_eq!(web_session_seconds(0, true), Some(0));
    }
}
