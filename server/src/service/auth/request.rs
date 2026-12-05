//! Credential resolution shared by the request extractors.
//!
//! The API and sync extractors used to read the repository handle directly and
//! repeat the token lookups. Both decisions now live here: the middleware keeps
//! only the protocol details (headers, cookies, URL shapes) and calls in with the
//! token and the client hints it can observe.

use crate::domain::api_key::ApiKeyLookup;
use crate::domain::capability::{Capability, requires_sync_write};
use crate::domain::credential::Credential;
use crate::domain::device::DeviceIdentity;
use crate::domain::token::is_token_expired;
use crate::repository::Repositories;
use crate::service::auth::account_state::{AccountState, load_account_state};
use crate::service::auth::api_key::{ApiKeyFailure, note_key_usage, session_from_lookup};
use crate::service::permission::check_repo_read_permission;
use base::error::AppError;
use infra::entity::{api_token, sync_token};

/// The account credential behind an API request: who it is and what it carries.
pub struct ResolvedAccountCredential {
    pub user_id: i32,
    pub credential: Credential,
    pub device: Option<DeviceIdentity>,
}

/// Why an account credential could not be resolved.
///
/// The extractor maps both variants to the wire answers the inline code produced:
/// a missing or invalid credential is 401, and an internal lookup failure is 500.
pub enum AccountCredentialError {
    Unauthorized,
    Internal,
}

/// Resolve an `Authorization`/cookie token to the account credential it is.
///
/// A unified API key and a session token cannot share a value (both are 160-bit
/// random), so the two lookups run together, exactly like the extractor did.
pub async fn resolve_account_credential(
    repos: &Repositories,
    token_str: &str,
) -> Result<ResolvedAccountCredential, AccountCredentialError> {
    let (key_lookup, api_record) = tokio::join!(
        repos.api_key.find_by_presented(token_str),
        repos.api_token.find_by_token(token_str),
    );
    let key_lookup = key_lookup.map_err(|_| AccountCredentialError::Internal)?;
    let api_record = api_record.map_err(|_| AccountCredentialError::Internal)?;

    if let Some(lookup) = key_lookup {
        let session = session_from_lookup(lookup).map_err(|failure| match failure {
            ApiKeyFailure::Internal => AccountCredentialError::Internal,
            _ => AccountCredentialError::Unauthorized,
        })?;
        // Note the key as used before the route guard decides, as before.
        note_key_usage(repos, session.key_id).await;
        return Ok(ResolvedAccountCredential {
            user_id: session.user_id,
            credential: Credential::Key(session.authority),
            // A unified API key belongs to no device.
            device: None,
        });
    }

    if let Some(record) = api_record {
        if is_token_expired(record.expires_at) {
            return Err(AccountCredentialError::Unauthorized);
        }
        // A 2FA pending token must not be usable as a full session.
        if record.is_pending {
            return Err(AccountCredentialError::Unauthorized);
        }
        return Ok(ResolvedAccountCredential {
            user_id: record.user_id,
            credential: Credential::Session,
            device: device_from_api_token(&record),
        });
    }

    Err(AccountCredentialError::Unauthorized)
}

/// The identity resolved from a sync request credential (`/seafhttp/`, WebDAV).
pub struct SyncIdentity {
    pub user_id: i32,
    pub repo_id: String,
    pub credential: Credential,
    pub device: Option<DeviceIdentity>,
}

/// What the request reveals about the calling device, for the sync token's peer
/// columns: the identity parsed from the URL query and the client's address.
pub struct SyncRequestHints<'a> {
    pub device: Option<&'a DeviceIdentity>,
    pub peer_ip: Option<&'a str>,
}

/// Resolve the sync credential of a request.
///
/// The sync token is looked up first (and its peer columns are recorded against
/// the request), then a unified API key and finally a session token. The statuses
/// are the ones the `/seafhttp/` protocol expects: an invalid sync token is 403,
/// a repository whose row is gone answers 444 (`RepoDeleted`), and a failed
/// fallback lookup is 403.
pub async fn resolve_sync_identity(
    repos: &Repositories,
    token_str: &str,
    url_repo_id: Option<&str>,
    method: &str,
    path: &str,
    hints: SyncRequestHints<'_>,
) -> Result<SyncIdentity, AppError> {
    let sync_record = repos.sync_token.find_by_token(token_str).await?;

    if let Some(record) = sync_record {
        // seaf-daemon only understands 403 (permission) and 400 (malformed), so
        // an invalid or cross-repo token is 403 — matching seafile's fileserver
        // (`server/http-server.c`, `fileserver/sync_api.go`).
        if is_token_expired(record.expires_at) {
            return Err(AppError::Forbidden);
        }
        if let Some(url_repo) = url_repo_id
            && record.repo_id.as_str() != url_repo
        {
            return Err(AppError::Forbidden);
        }

        let user_id = record.user_id;
        // A deactivated or unverified account must not keep syncing.
        if !crate::service::auth::account_state::is_active_account(repos, user_id).await? {
            return Err(AppError::Forbidden);
        }

        // Peer info is insert-once, so one device can never take another's token
        // over (upstream's `RepoTokenPeerInfo` behaves the same).
        if let Some(device) = hints.device
            && record.peer_id.as_deref().is_none_or(str::is_empty)
        {
            let _ = repos
                .sync_token
                .attach_peer_if_unset(record.id, &device.peer())
                .await;
        }

        // Volatile columns follow each request, throttled per token.
        if let Some(device) = hints.device
            && repos.peer_info_writes.allows_now(record.id)
        {
            let now = chrono::Utc::now().timestamp();
            let _ = repos
                .sync_token
                .touch_peer(
                    record.id,
                    hints.peer_ip.map(str::to_string),
                    device.client_version.clone(),
                    now,
                )
                .await;
        }

        let device = device_from_sync_token(&record).or_else(|| hints.device.cloned());
        return Ok(SyncIdentity {
            user_id,
            repo_id: record.repo_id,
            credential: Credential::SyncToken,
            device,
        });
    }

    // No sync token: try a unified API key and a session token. The sync-token
    // lookup above is reused, so the request never queries that table twice.
    let (key_result, api_result) = tokio::join!(
        repos.api_key.find_by_presented(token_str),
        repos.api_token.find_by_token(token_str),
    );

    match resolve_fallback_credential(repos, key_result, api_result, url_repo_id, method, path)
        .await
    {
        Ok(mut identity) => {
            if identity.device.is_none() {
                identity.device = hints.device.cloned();
            }
            Ok(identity)
        }
        Err(()) => {
            // A repo token dies with its library: seafile's file server checks
            // that the library still exists *before* answering 403, and the
            // desktop client turns 444 into SYNC_ERROR_ID_SERVER_REPO_DELETED.
            if let Some(url_repo) = url_repo_id
                && repos.repo.find_by_id(url_repo).await?.is_none()
            {
                return Err(AppError::RepoDeleted);
            }
            Err(AppError::Forbidden)
        }
    }
}

/// The API-key or session-token half of [`resolve_sync_identity`].
///
/// Any failure is collapsed to `Err(())`: the caller answers 403 (or 444 when the
/// URL's library is gone), exactly like the shim that replaced the inline code.
async fn resolve_fallback_credential(
    repos: &Repositories,
    key_result: Result<Option<ApiKeyLookup>, AppError>,
    api_result: Result<Option<api_token::Model>, AppError>,
    url_repo_id: Option<&str>,
    method: &str,
    path: &str,
) -> Result<SyncIdentity, ()> {
    // A unified API key: it must carry the sync capability this request needs,
    // and cover the library in the URL.
    if let Some(lookup) = key_result.map_err(|_| ())? {
        let session = session_from_lookup(lookup).map_err(|_| ())?;
        let needed = if requires_sync_write(method, path) {
            Capability::SyncWrite
        } else {
            Capability::SyncRead
        };
        // A sync client makes many small requests, so throttle this write.
        note_key_usage(repos, session.key_id).await;
        if !session.authority.has(needed) {
            return Err(());
        }
        if let Some(url_repo) = url_repo_id {
            if !session.authority.allows_repo(url_repo, needed.is_write()) {
                return Err(());
            }
            // The key's scope is a ceiling, not a grant: the permission check
            // still decides, so a revoked account loses access at once.
            check_repo_read_permission(repos.member.as_ref(), url_repo, session.user_id)
                .await
                .map_err(|_| ())?;
        }

        ensure_active_user(repos, session.user_id).await?;

        return Ok(SyncIdentity {
            user_id: session.user_id,
            repo_id: url_repo_id.unwrap_or("").to_string(),
            credential: Credential::Key(session.authority),
            device: None,
        });
    }

    // Fall back to a session API token — check expiration like the API extractor.
    if let Some(record) = api_result.map_err(|_| ())? {
        if is_token_expired(record.expires_at) {
            return Err(());
        }
        // A 2FA pending token must not be usable as a full session.
        if record.is_pending {
            return Err(());
        }

        // Session tokens are not repo-scoped. On repo-scoped endpoints the caller
        // must be a member of the URL repo, closing the cross-repo IDOR while
        // keeping seaf-daemon's API-token logon working.
        if let Some(url_repo) = url_repo_id {
            check_repo_read_permission(repos.member.as_ref(), url_repo, record.user_id)
                .await
                .map_err(|_| ())?;
        }

        ensure_active_user(repos, record.user_id).await?;

        let device = device_from_api_token(&record);
        return Ok(SyncIdentity {
            user_id: record.user_id,
            repo_id: url_repo_id.unwrap_or("").to_string(),
            credential: Credential::Session,
            device,
        });
    }

    Err(())
}

/// Ensure the user behind a sync/API token still exists and is active, so a
/// deactivated or unverified account cannot keep syncing through a token issued
/// earlier.
async fn ensure_active_user(repos: &Repositories, user_id: i32) -> Result<(), ()> {
    match load_account_state(repos, user_id).await.map_err(|_| ())? {
        AccountState::Active(_) => Ok(()),
        AccountState::Missing | AccountState::Inactive => Err(()),
    }
}

/// The device an account token was issued to, when its login reported one.
fn device_from_api_token(record: &api_token::Model) -> Option<DeviceIdentity> {
    DeviceIdentity::new(
        record.platform.clone(),
        record.device_id.clone(),
        record.device_name.clone(),
        record.client_version.clone(),
    )
}

/// The device a sync token is already attributed to.
fn device_from_sync_token(record: &sync_token::Model) -> Option<DeviceIdentity> {
    DeviceIdentity::new(
        None,
        record.peer_id.clone(),
        record.peer_name.clone(),
        record.client_version.clone(),
    )
}
