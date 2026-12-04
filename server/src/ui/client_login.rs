use askama::Template;
/// GET /client-login/ — confirmation gate for a one-time token minted by
/// POST /api2/client-login/; the sync client opens the browser here.
use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Redirect},
};
use std::collections::HashMap;
use std::sync::Arc;

use crate::AppState;
use crate::domain::session_source::SessionSource;
use crate::i18n::I18n;
use crate::repository::api_token::CreateSessionTokenParams;
use crate::service::auth::token::generate_api_token;
use base::error::AppError;

const TOKEN_TTL_SECS: i64 = 30;

/// Confirmation page for a one-time client-login token. It is always the GET's
/// output: the POST is the only request that can create the session.
#[derive(Template)]
#[template(path = "web/client_login_confirm.html")]
struct ClientLoginConfirmTemplate {
    pub t: &'static I18n,
    pub urls: &'static crate::static_assets::TemplateUrls,
    /// The one-time token being confirmed (echoed into the form).
    pub token: String,
    /// The account this one-time token signs the browser in as, when it is still
    /// valid. The point of the confirmation page is that the visitor can see (and
    /// refuse) that identity; without it the "confirm" click is blind.
    pub account: Option<String>,
    /// Optional post-login destination, preserved across the confirmation.
    pub next: Option<String>,
}

/// GET /client-login/ — render the confirmation page for a one-time token.
///
/// The token is minted by `POST /api2/client-login/` for the account that asks
/// for it, but opening the URL proves nothing about who owns the browser. A
/// silent login here would let anyone plant such a link and switch a victim's
/// browser — and every subsequent upload — to the attacker's account. So a GET
/// never signs in, whatever `Sec-Fetch-Site` or the peer address says: the POST
/// below is the decision point, because a cross-site form POST cannot suppress
/// its `Origin`.
pub async fn client_token_login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<impl IntoResponse, AppError> {
    let token_str = match params.get("token") {
        Some(t) if t.len() == 32 => t.clone(),
        _ => return Ok(Redirect::to("/libraries/").into_response()),
    };

    // The page must name the account the token signs in as: a silent link-login
    // would let anyone switch the visitor's browser to their own account, and a
    // blind confirm click would not reveal that. An unknown or expired token still
    // renders the page (the POST refuses it), with no account to show.
    let record = state
        .repos
        .client_login_token
        .find_by_token(&token_str)
        .await
        .map_err(|_| AppError::internal("database error"))?;
    let account = match record {
        Some(record) => {
            let now = chrono::Utc::now().timestamp();
            if (0..=TOKEN_TTL_SECS).contains(&(now - record.created_at)) {
                Some(record.username)
            } else {
                let _ = state.repos.client_login_token.delete(record).await;
                None
            }
        }
        None => None,
    };

    let allowed_origin = state.config().server.site_url_origin();
    let html = ClientLoginConfirmTemplate {
        t: I18n::from_headers(&headers, &state.config().ui.default_language),
        urls: crate::static_assets::template_urls(),
        token: token_str,
        account,
        next: params
            .get("next")
            .filter(|n| resolve_next(Some(n), &allowed_origin) == **n)
            .cloned(),
    }
    .render()
    .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Html(html).into_response())
}

/// POST /client-login/ — the confirmation form rendered above. A cross-site form
/// POST always carries `Origin`, so `validate_origin` is a real control here.
pub async fn client_token_login_confirm(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Result<impl IntoResponse, AppError> {
    let origin = state.config().server.site_url_origin();
    if !crate::middleware::csrf::validate_origin(&headers, &origin) {
        return Ok(Redirect::to("/libraries/").into_response());
    }

    let token_str = match form.get("token") {
        Some(t) if t.len() == 32 => t.clone(),
        _ => return Ok(Redirect::to("/libraries/").into_response()),
    };

    complete_login(
        &state,
        &token_str,
        form.get("next").map(String::as_str),
        crate::ui::user_agent::from_headers(&headers),
    )
    .await
}

/// Exchange a one-time client-login token for a browser session.
async fn complete_login(
    state: &Arc<AppState>,
    token_str: &str,
    next: Option<&str>,
    // The browser's `User-Agent`; this token has no device fields, so it identifies the session.
    user_agent: Option<String>,
) -> Result<axum::response::Response, AppError> {
    let allowed_origin = state.config().server.site_url_origin();
    let record = state
        .repos
        .client_login_token
        .find_by_token(token_str)
        .await
        .map_err(|_| AppError::internal("database error"))?;

    let record = match record {
        Some(r) => r,
        None => {
            let next = resolve_next(next, &allowed_origin);
            return Ok(Redirect::to(&next).into_response());
        }
    };

    // Check 30-second expiry
    let now = chrono::Utc::now().timestamp();
    let elapsed = now - record.created_at;
    if !(0..=TOKEN_TTL_SECS).contains(&elapsed) {
        let _ = state.repos.client_login_token.delete(record).await;
        let next = resolve_next(next, &allowed_origin);
        return Ok(Redirect::to(&next).into_response());
    }

    // Token is valid — get the username before deleting. The delete is the
    // one-time-use gate: two concurrent confirmations both reach this line, and
    // only the request whose conditional delete rows the token may sign in.
    let username = record.username.clone();
    if !state
        .repos
        .client_login_token
        .delete_by_token(token_str)
        .await
        .map_err(|_| AppError::internal("database error"))?
    {
        let next = resolve_next(next, &allowed_origin);
        return Ok(Redirect::to(&next).into_response());
    }

    let user_record = state
        .repos
        .user
        .find_by_email(&username)
        .await
        .map_err(|_| AppError::internal("database error"))?;

    let user_record = match user_record {
        Some(u) if u.is_active && u.email_verified => u,
        _ => {
            let next = resolve_next(next, &allowed_origin);
            return Ok(Redirect::to(&next).into_response());
        }
    };

    let api_token = generate_api_token();
    let ttl_days = state.config().auth.api_token_ttl_days;
    let expires_at = now + (ttl_days as i64 * 86400);

    state
        .repos
        .api_token
        .create_session_token(CreateSessionTokenParams {
            user_id: user_record.id,
            token: api_token.clone(),
            created_at: now,
            expires_at: Some(expires_at),
            device_id: None,
            platform: None,
            device_name: None,
            client_version: None,
            is_pending: false,
            // The desktop client opened this in a browser and it sets the session
            // cookie, but the user did not sign in to get it — hence the label.
            source: SessionSource::WebClientLogin,
            user_agent,
        })
        .await
        .map_err(|e| AppError::internal(format!("failed to create session token: {e}")))?;

    let secure = if state.config().server.secure_cookies() {
        "; Secure"
    } else {
        ""
    };
    let cookie = format!(
        "seahub-session={}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}{}",
        api_token,
        ttl_days * 86400,
        secure,
    );

    let next = resolve_next(next, &allowed_origin);

    let csrf_cookie = crate::middleware::csrf::csrf_cookie_header(
        &state.csrf_secret,
        &api_token,
        state.config().server.secure_cookies(),
        Some(ttl_days * 86400),
    );

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        axum::http::header::LOCATION,
        axum::http::HeaderValue::from_str(&next)
            .map_err(|_| AppError::internal("Failed to create location header"))?,
    );
    resp_headers.append(
        axum::http::header::SET_COOKIE,
        cookie
            .parse::<axum::http::HeaderValue>()
            .map_err(|_| AppError::internal("Failed to create session cookie header"))?,
    );
    resp_headers.append(
        axum::http::header::SET_COOKIE,
        csrf_cookie
            .parse::<axum::http::HeaderValue>()
            .map_err(|_| AppError::internal("Failed to create CSRF cookie header"))?,
    );

    Ok((StatusCode::FOUND, resp_headers).into_response())
}

/// Resolve the `next` URL to redirect to, or `/libraries/` when it is unsafe.
///
/// Validation is by **origin**, not a path allowlist: the desktop client asks for
/// `/library/<repo-id>/<name>/` on "view on website" (`repo-tree-view.cpp:578`),
/// `/` from the account view and `/notification/list/` from the notification
/// monitor, and strips the scheme/host before sending. What matters for an
/// open-redirect is where the browser ends up:
///
/// * a relative path is accepted unless it is protocol-relative (`//evil.example`);
/// * a backslash or any ASCII control character anywhere is refused: browsers
///   normalise `\` to `/` (so `/\evil` becomes `//evil` after validation), and
///   control characters are where URL and header parsers start to disagree;
/// * an absolute URL only when its host matches this server's own origin.
pub(crate) fn resolve_next(next: Option<&str>, allowed_origin: &str) -> String {
    const FALLBACK: &str = "/libraries/";

    let Some(url) = next else {
        return FALLBACK.to_string();
    };
    if url.is_empty() {
        return FALLBACK.to_string();
    }
    // Strip surrounding whitespace; the value is compared below, so normalise it
    // first. Interior control characters and backslashes are never acceptable.
    let url = url.trim();
    if url.is_empty() {
        return FALLBACK.to_string();
    }
    if url.chars().any(|c| c.is_ascii_control() || c == '\\') {
        return FALLBACK.to_string();
    }

    if url.starts_with('/') {
        // `//host` is protocol-relative, i.e. a different origin.
        if url.starts_with("//") {
            return FALLBACK.to_string();
        }
        return url.to_string();
    }

    let Some((scheme, rest)) = url.split_once("://") else {
        return FALLBACK.to_string();
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return FALLBACK.to_string();
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return FALLBACK.to_string();
    }

    let allowed = allowed_origin.trim().trim_end_matches('/');
    let candidate = format!("{}://{}", scheme.to_ascii_lowercase(), authority);
    if candidate.eq_ignore_ascii_case(allowed) {
        url.to_string()
    } else {
        FALLBACK.to_string()
    }
}

#[cfg(test)]
mod resolve_next_tests {
    use super::resolve_next;

    const ORIGIN: &str = "https://files.example.com";

    #[test]
    fn relative_paths_are_kept() {
        // The desktop client asks for `/library/<id>/<name>/` on "view on website".
        for path in [
            "/library/abc/name/",
            "/libraries/",
            "/",
            "/notification/list/",
            "/shares/",
        ] {
            assert_eq!(resolve_next(Some(path), ORIGIN), path, "path {path}");
        }
    }

    #[test]
    fn protocol_relative_and_escaped_paths_are_rejected() {
        for hostile in [
            "//evil.example/x",
            "/\\evil.example",
            "/\\/evil.example",
            // A backslash anywhere is refused: browsers normalise it to `/`, so a
            // mid-path `\` can turn into a protocol-relative prefix after the check.
            "/library\\evil",
            "\\\\evil.example/x",
        ] {
            assert_eq!(
                resolve_next(Some(hostile), ORIGIN),
                "/libraries/",
                "{hostile} must not be honoured"
            );
        }
    }

    #[test]
    fn absolute_same_origin_urls_are_kept() {
        assert_eq!(
            resolve_next(Some("https://files.example.com/library/x/y/"), ORIGIN),
            "https://files.example.com/library/x/y/"
        );
    }

    #[test]
    fn other_origins_schemes_and_junk_fall_back() {
        for hostile in [
            "https://evil.example/",
            "https://files.example.com.evil.example/",
            "http://files.example.com/", // scheme downgrade is a different origin
            "javascript:alert(1)",
            "data:text/html,x",
            "",
            "   ",
        ] {
            assert_eq!(
                resolve_next(Some(hostile), ORIGIN),
                "/libraries/",
                "{hostile} must not be honoured"
            );
        }
        assert_eq!(resolve_next(None, ORIGIN), "/libraries/");
    }

    #[test]
    fn control_characters_are_rejected() {
        for hostile in [
            "/library/x\r\nLocation: https://evil",
            "/library/x\ty",
            "/library/x\0y",
            "/library/x\x0by",
            "https://files.example.com/\tx",
        ] {
            assert_eq!(
                resolve_next(Some(hostile), ORIGIN),
                "/libraries/",
                "{hostile:?} must not be honoured"
            );
        }
    }
}
