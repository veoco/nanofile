//! Browser sessions: the raw token and lifetime a Web sign-in leaves in a cookie.
//!
//! Three surfaces mint one: the password form, its 2FA completion step, and the
//! automatic sign-in after an invitation registration. They share the lifetime
//! rule below so the cookie and the stored row cannot drift apart. The desktop
//! client's "view on website" handoff also stores a browser session, but with
//! its own lifetime rule, so it passes an explicit lifetime instead.

use crate::domain::session_source::SessionSource;
use crate::repository::Repositories;
use crate::repository::api_token::CreateSessionTokenParams;
use crate::service::auth::token::generate_api_token;
use base::error::AppError;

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

/// How long a browser session lasts. An unchecked "remember me" gives a one-day
/// session; a remembered one keeps the configured lifetime. A configured
/// lifetime of 0 means no expiry, which a session cookie (no `Max-Age`)
/// expresses.
pub fn web_session_seconds(ttl_days: u32, remember_me: bool) -> Option<u64> {
    if remember_me {
        configured_web_session_seconds(ttl_days)
    } else {
        Some(UNREMEMBERED_WEB_SESSION_SECONDS)
    }
}

/// The configured browser-session lifetime, or `None` when the setting is 0
/// (no expiry).
fn configured_web_session_seconds(ttl_days: u32) -> Option<u64> {
    (ttl_days > 0).then(|| u64::from(ttl_days).saturating_mul(86400))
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
/// The invitation registration path has no "remember me" choice and keeps its
/// historical lifetime rule: `api_token_ttl_days` is applied verbatim, so a
/// configured 0 stores an already-expired row and a `Max-Age=0` cookie.
pub async fn create_web_session_with_lifetime(
    repos: &Repositories,
    user_id: i32,
    max_age_seconds: Option<u64>,
    source: SessionSource,
    user_agent: Option<String>,
) -> Result<WebSession, AppError> {
    create_session_with_max_age(repos, user_id, max_age_seconds, source, user_agent).await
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
        // A configured lifetime of 0 still gives the one-day default when the
        // visitor did not ask to be remembered.
        assert_eq!(web_session_seconds(0, false), Some(86400));
    }

    #[test]
    fn remembered_sessions_use_the_configured_lifetime() {
        assert_eq!(web_session_seconds(7, true), Some(7 * 86400));
        // 0 means "no expiry": the cookie lives as long as the browser session.
        assert_eq!(web_session_seconds(0, true), None);
    }
}
