use axum::{
    Json,
    extract::FromRequestParts,
    http::{HeaderMap, StatusCode, request::Parts},
    response::{IntoResponse, Response},
};

use crate::AppState;
use crate::domain::capability::{Capability, RouteAccess, required_access};
use crate::domain::credential::Credential;
use crate::domain::device::DeviceIdentity;
use crate::domain::permission::{RepoCeiling, RepoScope};
use crate::domain::repo_path;
use base::error::AppError;

#[derive(Debug, Clone)]
pub struct AuthUser {
    pub user_id: i32,
    pub email: String,
    /// Whether the account held the administrator role when the credential was
    /// resolved. Handlers read the role from here instead of reloading the
    /// account row for every admin request.
    pub is_admin: bool,
    /// The account's display name (`display_name` → `name` → email local part),
    /// resolved with the account so a handler does not need a second lookup.
    pub display_name: String,
    /// What authenticated the request; never [`Credential::SyncToken`], which
    /// only [`SyncAuth`] accepts.
    pub credential: Credential,
    /// The device the credential carries: a client API token records the
    /// `device_id` its login reported, while sessions have none. Sync-token
    /// issuance attaches the token to it instead of waiting for the first sync.
    pub device: Option<DeviceIdentity>,
}

impl AuthUser {
    /// The libraries an account-wide query may return.
    pub fn repo_scope(&self) -> RepoScope {
        self.credential.repo_scope()
    }

    /// Enforce a key's library scope for a repo id the path guard cannot see,
    /// as some endpoints carry the library in a query parameter or JSON body.
    pub fn ensure_repo_allowed(&self, repo_id: &str, need_write: bool) -> Result<(), AppError> {
        if self.credential.allows_repo(repo_id, need_write) {
            Ok(())
        } else {
            Err(AppError::Forbidden)
        }
    }

    /// Require a capability on a route whose operation is chosen at runtime, so
    /// the route table cannot name the capability itself (for example the
    /// `op` selector on `POST /api2/repos/{repo_id}/`). A session satisfies
    /// every capability; this only narrows API keys.
    pub fn require_capability(&self, capability: Capability) -> Result<(), AppError> {
        if self
            .credential
            .allows_route(RouteAccess::Capability(capability))
        {
            Ok(())
        } else {
            Err(AppError::Forbidden)
        }
    }

    /// Require read access to a library named outside the URL path.
    ///
    /// The key's library ceiling and the caller's membership are one check:
    /// body/query handlers used to spell out one, the other, or both, so a
    /// missing line was invisible to the route table and to review.
    pub async fn require_repo_read(&self, state: &AppState, repo_id: &str) -> Result<(), AppError> {
        self.ensure_repo_allowed(repo_id, false)?;
        state
            .permission_service()
            .check_repo_read(repo_id, self.user_id)
            .await
    }

    /// Require the account behind this credential to be an administrator.
    ///
    /// Sessions satisfy every capability, so an admin-only endpoint cannot rely
    /// on the route table alone; this is the account-level check that goes with
    /// it.
    pub async fn require_admin(&self, _state: &AppState) -> Result<(), AppError> {
        if !self.is_admin {
            return Err(AppError::Forbidden);
        }
        Ok(())
    }

    /// [`Self::require_repo_read`] for a write on a library named outside the URL path.
    pub async fn require_repo_write(
        &self,
        state: &AppState,
        repo_id: &str,
    ) -> Result<(), AppError> {
        self.ensure_repo_allowed(repo_id, true)?;
        state
            .permission_service()
            .check_repo_write(repo_id, self.user_id)
            .await
    }
}

#[derive(Debug, Clone)]
pub struct SyncAuth {
    pub user_id: i32,
    pub repo_id: String,
    /// What authenticated the request: a repository sync token, an account
    /// token, or a unified API key.
    pub credential: Credential,
    /// The device behind the request when it is known: the presented sync
    /// token's peer, the account token's `device_id`, or the URL's `client_id`.
    pub device: Option<DeviceIdentity>,
}

impl SyncAuth {
    pub fn repo_scope(&self) -> RepoScope {
        self.credential.repo_scope()
    }

    /// Scope for an account-wide listing.
    ///
    /// A sync token is bound to one library by construction, but the extractor
    /// only checks that binding when the URL names a repo; the account-wide sync
    /// endpoints (`accessible-repos`) have no repo segment, so the binding has to
    /// narrow the listing here rather than fall through to "everything".
    pub fn account_repo_scope(&self) -> RepoScope {
        match &self.credential {
            Credential::SyncToken => {
                RepoScope::from_bindings([(self.repo_id.clone(), RepoCeiling::Write)])
            }
            other => other.repo_scope(),
        }
    }
}

/// Resolve the sync credential and the caller's membership permission for
/// `auth.repo_id` in one extractor. The sync protocol classifies every endpoint
/// as read (`checkPermission(..., "download")`) or write (`upload`), so handlers
/// that spell this prelude out by hand can silently miss a check.
async fn sync_auth_with_permission(
    parts: &mut Parts,
    state: &std::sync::Arc<AppState>,
    write: bool,
) -> Result<SyncAuth, AppError> {
    let auth = SyncAuth::from_request_parts(parts, state).await?;
    let permission = state.permission_service();
    if write {
        permission
            .check_repo_write(&auth.repo_id, auth.user_id)
            .await?;
    } else {
        permission
            .check_repo_read(&auth.repo_id, auth.user_id)
            .await?;
    }
    Ok(auth)
}

/// A sync request whose caller may read the library.
#[derive(Debug, Clone)]
pub struct SyncRepoRead(pub SyncAuth);

impl std::ops::Deref for SyncRepoRead {
    type Target = SyncAuth;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl FromRequestParts<std::sync::Arc<AppState>> for SyncRepoRead {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &std::sync::Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self(sync_auth_with_permission(parts, state, false).await?))
    }
}

/// A sync request whose caller may write the library.
#[derive(Debug, Clone)]
pub struct SyncRepoWrite(pub SyncAuth);

impl std::ops::Deref for SyncRepoWrite {
    type Target = SyncAuth;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl FromRequestParts<std::sync::Arc<AppState>> for SyncRepoWrite {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &std::sync::Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self(sync_auth_with_permission(parts, state, true).await?))
    }
}

impl FromRequestParts<std::sync::Arc<AppState>> for SyncAuth {
    type Rejection = base::error::AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &std::sync::Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let token = extract_sync_token(&parts.headers)?;

        // Repo id embedded in the URL path, if any (`/seafhttp/repo/{repo_id}/…`).
        // Endpoints without a repo segment (accessible-repos, head-commits-multi)
        // skip the binding check. A present but non-UUID segment is rejected
        // outright (see `extract_url_repo_id`): axum's `Path` hands the handler
        // the *decoded* value, so treating it as "no repo" would let a
        // percent-encoded id (`%63cab3e0-…`) bypass the binding check.
        let url_repo_id =
            extract_url_repo_id(parts.uri.path()).map_err(|_| base::error::AppError::Forbidden)?;

        // The protocol names the device in the URL query (`seaf-daemon` adds it
        // to `permission-check`; see `fileserver/sync_api.go`), and the peer
        // columns are recorded against the request when it is known.
        let hint = client_hint(parts);
        let peer_ip = parts
            .extensions
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|ci| {
                crate::middleware::effective_client_ip(
                    &ci.0,
                    &parts.headers,
                    &state.config().server.trusted_proxies,
                    state.config().server.trust_cf_connecting_ip,
                )
            });

        let identity = state
            .request_auth_service()
            .resolve_sync_identity(
                &token,
                url_repo_id.as_deref(),
                parts.method.as_str(),
                parts.uri.path(),
                crate::service::auth::request::SyncRequestHints {
                    device: hint.as_ref(),
                    peer_ip: peer_ip.as_deref(),
                },
            )
            .await?;

        Ok(SyncAuth {
            user_id: identity.user_id,
            repo_id: identity.repo_id,
            credential: identity.credential,
            device: identity.device,
        })
    }
}

/// The only `/seafhttp/` endpoints allowed to skip the token↔repo binding check.
const NON_REPO_SYNC_ENDPOINTS: [&str; 3] =
    ["accessible-repos", "head-commits-multi", "protocol-version"];

/// Extract the repo id from a `/seafhttp/repo/{repo_id}/…` URL path.
///
/// `nest` strips the matched prefix and `SyncAuth` runs at several depths, so
/// both the full form and the stripped form (`/{id}/…`) are accepted.
///
/// The path is percent-decoded **before** the UUID check because axum's `Path`
/// extractor also decodes it. Without this, `/seafhttp/repo/%63cab3e0-…/commit`
/// would look like a non-UUID segment (→ `None` → binding check skipped) while
/// the handler saw the victim's real repo id — letting any sync token read any
/// repo. The check is fail-closed: only the explicit
/// [`NON_REPO_SYNC_ENDPOINTS`] allow-list may return `Ok(None)`.
fn extract_url_repo_id(path: &str) -> Result<Option<String>, ()> {
    let decoded = percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .map_err(|_| ())?;
    let trimmed = decoded.trim_start_matches('/');
    let candidates = crate::domain::repo_path::candidates(trimmed);

    if let Some(repo_id) = candidates
        .iter()
        .find(|c| crate::domain::repo_path::is_uuid(c))
    {
        return Ok(Some((*repo_id).to_string()));
    }

    // No UUID anywhere: this is only legitimate for a known non-repo endpoint.
    if NON_REPO_SYNC_ENDPOINTS.contains(&candidates[0]) {
        return Ok(None);
    }

    Err(())
}

/// Rejection for [`AuthUser`]: the status, plus the JSON error document every other API surface
/// returns.
///
/// This used to be a bare [`StatusCode`], so an unauthenticated `/api2/…` request got a 401 with an
/// empty body while every other error on the same endpoint carried `{"error_msg": …}`. Clients that
/// surface the server's message showed nothing.
pub struct AuthRejection(StatusCode);

impl From<StatusCode> for AuthRejection {
    fn from(status: StatusCode) -> Self {
        Self(status)
    }
}

impl AuthRejection {
    /// The status this rejection answers with, for extractors that wrap [`AuthUser`] and carry
    /// their own error shape.
    pub fn status(&self) -> StatusCode {
        self.0
    }
}

impl IntoResponse for AuthRejection {
    fn into_response(self) -> Response {
        let status = self.0;
        // A 5xx must not describe the failure; the cause is logged where it happens.
        let message = match status {
            StatusCode::UNAUTHORIZED => {
                "Authentication credentials were not provided or are invalid."
            }
            StatusCode::FORBIDDEN => "You do not have permission to perform this action.",
            _ => "Internal server error",
        };
        // Both spellings on purpose: seahub's DRF layer answers an authentication
        // failure with `{"detail": …}` while its functional errors use `{"error_msg":
        // …}`, and every official client reads `error_msg` at least somewhere
        // (`seahub/api2/authentication.py`, `seafile-client`'s requests). Emitting the
        // same text under both keys is a superset of either shape.
        (
            status,
            Json(serde_json::json!({ "detail": message, "error_msg": message })),
        )
            .into_response()
    }
}

impl FromRequestParts<std::sync::Arc<AppState>> for AuthUser {
    type Rejection = AuthRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &std::sync::Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        // Authorization header (external API clients).
        let token_str = match bearer_token(&parts.headers) {
            BearerToken::Missing => None,
            // A header that names our scheme but carries no usable token is a
            // credential failure, not "no credentials": falling through to the
            // cookie session would let a malformed header silently switch the
            // credential the request is authenticated with.
            BearerToken::Malformed => return Err(StatusCode::UNAUTHORIZED.into()),
            BearerToken::Token(token) => Some(token.to_string()),
        };

        // CSRF check is skipped for safe methods (GET, HEAD): browsers cannot
        // attach custom headers for <img>, <link>, <script> etc.
        let token_str = match token_str {
            Some(t) => t,
            None => match try_extract_cookie_session(&parts.headers, state, &parts.method) {
                Some(t) => t,
                None => return Err(StatusCode::UNAUTHORIZED.into()),
            },
        };

        // Only account credentials authenticate `/api2/*` and the Web UI: unified
        // API keys and session API tokens. Repository-scoped sync tokens are
        // accepted only by [`SyncAuth`], mirroring seahub's `TokenAuthentication`;
        // treating one as an account session would let a leaked library
        // credential read the whole account.
        let resolved = match state
            .request_auth_service()
            .resolve_account_credential(&token_str)
            .await
        {
            Ok(resolved) => resolved,
            Err(crate::service::auth::request::AccountCredentialError::Internal) => {
                return Err(StatusCode::INTERNAL_SERVER_ERROR.into());
            }
            Err(_) => return Err(StatusCode::UNAUTHORIZED.into()),
        };
        enforce_route_access(&resolved.credential, parts)?;

        let user_record = match state
            .account_state_service()
            .load_account_state(resolved.user_id)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        {
            crate::service::auth::account_state::AccountState::Active(user) => user,
            crate::service::auth::account_state::AccountState::Missing => {
                return Err(StatusCode::UNAUTHORIZED.into());
            }
            crate::service::auth::account_state::AccountState::Inactive => {
                return Err(StatusCode::FORBIDDEN.into());
            }
        };

        let display_name = user_record.nickname();
        Ok(AuthUser {
            user_id: user_record.id,
            email: user_record.email,
            is_admin: user_record.is_admin,
            display_name,
            credential: resolved.credential,
            device: resolved.device,
        })
    }
}

/// The device the sync protocol named in the request URL.
///
/// `seaf-daemon` appends `client_id`/`client_name`/`client_ver` (upstream's
/// fileserver reads them in `permissionCheckCB`), so they identify the device
/// even when the credential carries none.
fn client_hint(parts: &Parts) -> Option<DeviceIdentity> {
    let params: std::collections::HashMap<String, String> =
        serde_urlencoded::from_str(parts.uri.query().unwrap_or_default()).ok()?;
    DeviceIdentity::new(
        None,
        params.get("client_id").cloned(),
        params.get("client_name").cloned(),
        params.get("client_ver").cloned(),
    )
}

/// Apply a credential's capability and library limits to a request.
///
/// Every credential goes through here, so the route table is the single place
/// that decides which caller may reach which route; a session satisfies every
/// capability but is still classified, so an unclassified route fails closed for
/// everyone and a new endpoint stays unreachable until it is classified.
///
/// Classification uses the router's matched path *template*, not the raw URI
/// (`nest` leaves the raw path as `/{repo_id}/dir/` where the template is
/// `/api2/repos/{repo_id}/dir/`); library binding uses the raw path, where the
/// concrete id lives.
fn enforce_route_access(credential: &Credential, parts: &Parts) -> Result<(), StatusCode> {
    let matched = parts
        .extensions
        .get::<axum::extract::MatchedPath>()
        .map(axum::extract::MatchedPath::as_str);
    let uri_path = parts.uri.path();
    route_decision(
        credential,
        &parts.method,
        matched.unwrap_or(uri_path),
        uri_path,
    )
}

/// The policy half of [`enforce_route_access`], split out so the branch that
/// denies an unclassified route is testable without a real router.
fn route_decision(
    credential: &Credential,
    method: &axum::http::Method,
    route: &str,
    uri_path: &str,
) -> Result<(), StatusCode> {
    let Some(access) = required_access(method.as_str(), route) else {
        // Fail closed and leave a trace: a gap in the table is a bug, so it must
        // be observable. `record` answers true only for a route's first hit.
        let safe_path = crate::middleware::redact::redact_request_path(uri_path);
        if super::route_audit::record(method.as_str(), &safe_path) {
            tracing::warn!(
                %method,
                path = %safe_path,
                credential = credential.kind_id(),
                "credential used on a route with no classification"
            );
        }
        return Err(StatusCode::FORBIDDEN);
    };
    if !credential.allows_route(access) {
        return Err(StatusCode::FORBIDDEN);
    }
    // A key carries a per-library ceiling on top of the route requirement; every
    // other credential is the account itself, so `allows_repo` accepts.
    if let RouteAccess::Capability(capability) = access
        && let Some(repo_id) = repo_path::find_repo_id(uri_path)
        && !credential.allows_repo(&repo_id, capability.is_write())
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}

/// What an `Authorization` header carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BearerToken<'a> {
    /// No `Authorization` header, or one for an unrelated scheme.
    Missing,
    /// `Token`/`Bearer` with no token, an empty token or extra fields.
    Malformed,
    /// A usable token.
    Token(&'a str),
}

/// Parse `Authorization: Bearer <token>` / `Authorization: Token <token>`.
///
/// One parser for every surface: the extractor, the logout endpoint and the
/// device-wipe endpoint each split this header themselves before, and they
/// disagreed on whether an empty token was "absent" or "invalid".
pub fn bearer_token(headers: &HeaderMap) -> BearerToken<'_> {
    let Some(raw) = headers.get("authorization").and_then(|v| v.to_str().ok()) else {
        return BearerToken::Missing;
    };
    // A header that was present but blanked by a proxy carries no credentials;
    // falling through to the session cookie is what the pre-parser code did and
    // what a browser session needs.
    if raw.trim().is_empty() {
        return BearerToken::Missing;
    }
    let mut parts = raw.split_whitespace();
    let Some(scheme) = parts.next() else {
        return BearerToken::Malformed;
    };
    if !scheme.eq_ignore_ascii_case("token") && !scheme.eq_ignore_ascii_case("bearer") {
        // Some other authentication scheme: not ours, so callers may still use a
        // cookie session.
        return BearerToken::Missing;
    }
    match (parts.next(), parts.next()) {
        (Some(token), None) => BearerToken::Token(token),
        _ => BearerToken::Malformed,
    }
}

/// The value of one cookie from a request's `Cookie` headers.
///
/// Kept as a re-export so existing callers inside this module and the UI
/// extractor do not have to know where the parser lives; the implementation is
/// shared with the CSRF checks ([`crate::middleware::cookies::cookie_value`]).
pub use crate::middleware::cookies::cookie_value;

/// The `seahub-session` cookie's value, if the request carries one.
pub fn session_cookie_value(headers: &HeaderMap) -> Option<String> {
    cookie_value(headers, "seahub-session")
}

/// Authenticate via the `seahub-session` cookie plus an `X-CSRFToken` header:
/// JavaScript reads `sfcsrftoken` from its non-HttpOnly cookie and echoes it,
/// while the browser sends the HttpOnly session cookie automatically.
fn try_extract_cookie_session(
    headers: &HeaderMap,
    state: &std::sync::Arc<AppState>,
    method: &axum::http::Method,
) -> Option<String> {
    let session_token = session_cookie_value(headers)?;

    // CSRF applies to state-changing methods only. Safe methods are idempotent
    // and come from tags that cannot attach custom headers.
    if *method != axum::http::Method::GET
        && *method != axum::http::Method::HEAD
        && !crate::middleware::csrf::validate_csrf_header(
            headers,
            &state.csrf_secret,
            &session_token,
        )
    {
        return None;
    }

    Some(session_token)
}

/// Extract a sync/API token from headers: `Seafile-Repo-Token` first, then `Authorization`.
pub fn extract_sync_token(
    headers: &axum::http::HeaderMap,
) -> Result<String, base::error::AppError> {
    use base::error::AppError;

    if let Some(token) = headers
        .get("Seafile-Repo-Token")
        .and_then(|v| v.to_str().ok())
    {
        return Ok(token.to_string());
    }

    if let Some(auth) = headers.get("Authorization").and_then(|v| v.to_str().ok())
        && let Some(token) = auth.strip_prefix("Token ")
    {
        return Ok(token.to_string());
    }

    // Missing credentials are malformed: seafile's fileserver answers 400 here.
    Err(AppError::BadRequest("token is null".into()))
}
#[cfg(test)]
mod tests {
    use super::{AuthRejection, BearerToken, bearer_token, extract_url_repo_id, route_decision};
    use crate::domain::api_key::{KeyAuthority, RepoCeiling};
    use crate::domain::capability::{Capability, CapabilitySet};
    use crate::domain::credential::Credential;
    use axum::http::HeaderMap;
    use axum::http::{Method, StatusCode};
    use axum::response::IntoResponse;
    use std::collections::HashMap;

    /// A rejected API request carries the same error document every other endpoint sends, so a
    /// client can show the reason instead of an empty body.
    #[tokio::test]
    async fn an_auth_rejection_carries_the_error_document() {
        let response = AuthRejection::from(StatusCode::UNAUTHORIZED).into_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(
            response
                .headers()
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.starts_with("application/json")),
            "the rejection must be JSON"
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(
            body["error_msg"].as_str().is_some_and(|m| !m.is_empty()),
            "a rejection must name the reason: {body:?}"
        );
    }

    const REPO: &str = "cfcab3e0-9eb4-4c4f-92d0-87db2cd8290d";
    const OTHER_REPO: &str = "11111111-1111-1111-1111-111111111111";

    /// A key carrying exactly `capabilities`, bound to `repos`.
    fn key(capabilities: &[Capability], repos: &[(&str, RepoCeiling)]) -> Credential {
        let mut set = CapabilitySet::EMPTY;
        for capability in capabilities {
            set.insert(*capability);
        }
        Credential::Key(KeyAuthority {
            key_id: 1,
            capabilities: set,
            all_repos: repos.is_empty(),
            repos: repos
                .iter()
                .map(|(id, ceiling)| ((*id).to_string(), *ceiling))
                .collect::<HashMap<_, _>>(),
        })
    }

    /// A session satisfies every capability, so classification must not block it.
    #[test]
    fn a_session_passes_every_classified_route() {
        for (method, route) in [
            (Method::GET, "/api2/repos/"),
            (Method::POST, "/api2/repos/"),
            (Method::DELETE, "/api2/repos/{repo_id}/"),
            (Method::GET, "/api2/repos/{repo_id}/dir/"),
            (Method::POST, "/api/v2.1/repos/{repo_id}/file/"),
            (Method::GET, "/api/v2.1/admin/users/"),
            // Session-only routes are exactly where a session is required.
            (Method::GET, "/api/keys/"),
            (Method::POST, "/api/keys/"),
            // The Nanofile namespace (`/api/`) is classified like the Seafile ones.
            (Method::GET, "/api/repos/{repo_id}/file/exif/"),
        ] {
            assert_eq!(
                route_decision(
                    &Credential::Session,
                    &method,
                    route,
                    &route.replace("{repo_id}", REPO)
                ),
                Ok(()),
                "session must reach {method} {route}"
            );
        }
    }

    /// A route that nobody classified is denied to *every* credential, so adding
    /// an endpoint without classifying it cannot leave a silently open door.
    #[test]
    fn an_unclassified_route_is_denied_to_every_credential() {
        let session = Credential::Session;
        let key = key(&[Capability::FileRead], &[(REPO, RepoCeiling::Write)]);

        // Inside a classified namespace but absent from the table.
        for (method, route) in [
            (Method::GET, "/api2/not-a-route/"),
            (Method::GET, "/api/not-a-route/"),
        ] {
            for credential in [&session, &key] {
                assert_eq!(
                    route_decision(credential, &method, route, route),
                    Err(StatusCode::FORBIDDEN)
                );
            }
        }
        // Outside every classified namespace: the fallback uses the raw URI,
        // which is what a request to an unknown path looks like.
        assert_eq!(
            route_decision(
                &session,
                &Method::GET,
                "/not-an-api/route",
                "/not-an-api/route"
            ),
            Err(StatusCode::FORBIDDEN)
        );
    }

    /// A denied request must leave a trace; the classified route in the same test
    /// is the control, since reaching it must not be reported as a gap.
    #[test]
    fn an_unclassified_route_is_recorded_and_a_classified_one_is_not() {
        use crate::middleware::route_audit;

        let gap = "/api2/control-gap-probe/";
        assert_eq!(
            route_decision(&Credential::Session, &Method::GET, gap, gap),
            Err(StatusCode::FORBIDDEN)
        );
        assert!(
            route_audit::recorded().contains(&("GET".to_string(), gap.to_string())),
            "the gap must be recorded so the end-to-end run can fail on it"
        );

        let classified = ("GET".to_string(), "/api2/repos/".to_string());
        assert_eq!(
            route_decision(
                &Credential::Session,
                &Method::GET,
                "/api2/repos/",
                "/api2/repos/"
            ),
            Ok(())
        );
        assert!(
            !route_audit::recorded().contains(&classified),
            "a classified route is not a gap"
        );
    }

    /// The key half of the policy: the route is matched on the template while the
    /// library ceiling is checked against the concrete id in the raw path.
    #[test]
    fn a_key_is_limited_by_its_capabilities_and_its_library_ceiling() {
        let read_only_here = key(
            &[Capability::FileRead, Capability::FileWrite],
            &[(REPO, RepoCeiling::Read)],
        );
        let template = "/api2/repos/{repo_id}/dir/";
        let uri = format!("/api2/repos/{REPO}/dir/");

        // A read goes through the read ceiling...
        assert_eq!(
            route_decision(&read_only_here, &Method::GET, template, &uri),
            Ok(())
        );
        // ...and a write does not.
        assert_eq!(
            route_decision(&read_only_here, &Method::POST, template, &uri),
            Err(StatusCode::FORBIDDEN),
            "a read ceiling must block the write"
        );

        // An unbound library is out of scope even though the capability is held.
        assert_eq!(
            route_decision(
                &read_only_here,
                &Method::GET,
                template,
                &format!("/api2/repos/{OTHER_REPO}/dir/")
            ),
            Err(StatusCode::FORBIDDEN)
        );

        // Key management stays closed to keys however wide they are.
        assert_eq!(
            route_decision(&read_only_here, &Method::GET, "/api/keys/", "/api/keys/"),
            Err(StatusCode::FORBIDDEN)
        );
    }

    #[test]
    fn plain_repo_id_is_extracted() {
        assert_eq!(
            extract_url_repo_id(&format!("/seafhttp/repo/{REPO}/commit/HEAD")),
            Ok(Some(REPO.to_string()))
        );
        // The nested router strips the prefix, so the handler-side form works too.
        assert_eq!(
            extract_url_repo_id(&format!("/{REPO}/commit/HEAD")),
            Ok(Some(REPO.to_string()))
        );
        // Trailing slash variants.
        assert_eq!(
            extract_url_repo_id(&format!("/seafhttp/repo/{REPO}")),
            Ok(Some(REPO.to_string()))
        );
    }

    #[test]
    fn endpoints_without_a_repo_segment_return_none() {
        // `nest` strips the prefix, so the middleware sees `/accessible-repos`
        // for `/seafhttp/accessible-repos`; only the allow-list may skip the
        // binding check.
        for path in [
            "/accessible-repos",
            "/head-commits-multi/",
            "/protocol-version",
        ] {
            assert_eq!(extract_url_repo_id(path), Ok(None), "path={path}");
        }
    }

    /// Any other path that does not yield a UUID must fail closed rather than
    /// being treated as "this endpoint has no repo".
    #[test]
    fn unknown_non_uuid_paths_fail_closed() {
        for path in ["/whatever/commit/HEAD", "/seafhttp/whatever", "/not-a-uuid"] {
            assert_eq!(extract_url_repo_id(path), Err(()), "path={path}");
        }
    }

    /// Regression: the binding value must be derived by percent-decoding, as
    /// axum's `Path` does. The bug compared the *undecoded* segment, so a `%XX`
    /// id failed the UUID test and skipped the binding check entirely.
    #[test]
    fn percent_encoded_repo_id_is_decoded_before_the_binding_check() {
        // '%63' == 'c' — the exact encoding shape used in the PoC.
        let encoded = format!("%63{}", &REPO[1..]);
        assert_ne!(encoded, REPO);
        assert_eq!(
            extract_url_repo_id(&format!("/seafhttp/repo/{encoded}/commit/HEAD")),
            Ok(Some(REPO.to_string())),
            "the decoded value must be used for the binding comparison"
        );
        // Every hex char must decode consistently, in both path forms.
        for (i, ch) in REPO.char_indices().filter(|(_, c)| c.is_ascii_hexdigit()) {
            let mut buf = String::new();
            buf.push_str(&REPO[..i]);
            buf.push_str(&format!("%{:02x}", ch as u8));
            buf.push_str(&REPO[i + ch.len_utf8()..]);
            for path in [
                format!("/seafhttp/repo/{buf}/commit/HEAD"),
                format!("/{buf}/commit/HEAD"),
            ] {
                assert_eq!(
                    extract_url_repo_id(&path),
                    Ok(Some(REPO.to_string())),
                    "encoded char {ch} at {i} must decode to the real repo id (path={path})"
                );
            }
        }
    }

    /// Regression: double encoding (`%2563` → `%63`) must also fail.
    #[test]
    fn double_encoded_repo_id_is_rejected() {
        // One decode yields "…%63…", which is not a UUID ⇒ fail closed.
        let encoded = format!("%2563{}", &REPO[1..]);
        assert_eq!(
            extract_url_repo_id(&format!("/seafhttp/repo/{encoded}/commit/HEAD")),
            Err(())
        );
    }

    #[test]
    fn malformed_segments_fail_closed() {
        for path in [
            "/seafhttp/repo/not-a-uuid/commit/HEAD",
            "/seafhttp/repo/../../etc/commit/HEAD",
            "/seafhttp/repo/cfcab3e0-9eb4-4c4f-92d0-87db2cd8290/commit/HEAD", // 35 chars
            "/seafhttp/repo/cfcab3e0_9eb4_4c4f_92d0_87db2cd8290d/commit/HEAD",
            // Encoded non-UUID: decodes to something that is still not a UUID.
            "/seafhttp/repo/%6eot-a-uuid/commit/HEAD",
        ] {
            assert_eq!(extract_url_repo_id(path), Err(()), "path={path}");
        }
    }

    #[test]
    fn uppercase_uuid_is_accepted() {
        let upper = REPO.to_uppercase();
        assert_eq!(
            extract_url_repo_id(&format!("/seafhttp/repo/{upper}/commit/HEAD")),
            Ok(Some(upper))
        );
    }

    #[test]
    fn a_blank_authorization_header_is_no_credential() {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "".parse().unwrap());
        assert!(matches!(bearer_token(&headers), BearerToken::Missing));

        headers.insert("authorization", "   ".parse().unwrap());
        assert!(matches!(bearer_token(&headers), BearerToken::Missing));

        // A scheme without a token is still malformed (and must not fall through
        // to the cookie session, which would silently switch credentials).
        headers.insert("authorization", "Bearer".parse().unwrap());
        assert!(matches!(bearer_token(&headers), BearerToken::Malformed));

        headers.insert("authorization", "Bearer abc".parse().unwrap());
        assert!(matches!(bearer_token(&headers), BearerToken::Token("abc")));
    }
}
