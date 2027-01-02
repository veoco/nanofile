//! WebUser extractor — cookie-based auth for the Web UI.
//!
//! Reads the `seahub-session` cookie, validates it against the `api_token`
//! table and returns the user. On failure it redirects to `/accounts/login/`
//! instead of 401, so browsers see the login page rather than a raw error.
use axum::{
    extract::FromRequestParts,
    http::{HeaderMap, request::Parts},
    response::{IntoResponse, Redirect, Response},
};
use std::sync::Arc;

use crate::AppState;
use crate::i18n::I18n;

#[derive(Debug, Clone)]
pub struct WebUser {
    pub user_id: i32,
    pub email: String,
    /// The raw session token (for CSRF generation etc.).
    pub session_token: String,
    /// The `api_tokens` row this session is, so a session list can mark it.
    pub session_id: i32,
    pub is_admin: bool,
    /// The account's display name (`display_name` → `name` → email local part),
    /// resolved with the account so a page does not need a second lookup.
    pub display_name: String,
    /// Preferred UI language from the user profile (None = browser default).
    pub language: Option<String>,
    /// Resolved UI language for this request: saved preference, else
    /// `ui.default_language`, else English. Resolved once from the same session
    /// snapshot every handler sees, so pages, banners and the page context agree.
    pub ui_language: &'static str,
}

/// Rejection type for WebUser — redirects to the login page.
pub enum WebUserRejection {
    RedirectLogin,
}

impl IntoResponse for WebUserRejection {
    fn into_response(self) -> Response {
        Redirect::to("/accounts/login/").into_response()
    }
}

impl FromRequestParts<Arc<AppState>> for WebUser {
    type Rejection = WebUserRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let session_token =
            session_cookie(&parts.headers).ok_or(WebUserRejection::RedirectLogin)?;
        WebUser::from_session_token(state, &session_token)
            .await
            .ok_or(WebUserRejection::RedirectLogin)
    }
}

/// The `seahub-session` cookie from a request's headers, if it carries one.
/// Shared with the error-page middleware, which only has a clone of the headers.
///
/// The parser itself lives beside the API extractor so the two surfaces cannot disagree about
/// which request carries a session.
pub fn session_cookie(headers: &HeaderMap) -> Option<String> {
    crate::middleware::auth::session_cookie_value(headers)
}

impl WebUser {
    /// Resolve a session cookie value to the user it belongs to.
    ///
    /// `None` for unknown or expired tokens, 2FA-pending tokens, deleted or
    /// deactivated users, or a failed lookup. The row interpretation lives in the
    /// session service, so the Web UI and the other browser-session paths cannot
    /// drift apart; this extractor only turns it into the page-facing identity.
    pub async fn from_session_token(state: &Arc<AppState>, session_token: &str) -> Option<Self> {
        let session = state
            .session_service()
            .resolve_browser_session(session_token)
            .await
            .ok()??;

        let display_name = session.user.nickname();
        let ui_language = I18n::for_user(
            session.user.language.as_deref(),
            &state.config().ui.default_language,
        )
        .lang;
        Some(WebUser {
            user_id: session.user.id,
            email: session.user.email,
            session_token: session_token.to_string(),
            session_id: session.session_id,
            is_admin: session.user.is_admin,
            display_name,
            language: session.user.language.clone(),
            ui_language,
        })
    }

    /// Translation table for this signed-in user, using the resolved fallback.
    pub fn i18n(&self) -> &'static I18n {
        I18n::get(Some(self.ui_language))
    }
}
