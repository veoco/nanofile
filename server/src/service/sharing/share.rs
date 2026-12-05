use serde::Serialize;

use crate::Config;
use crate::domain::permission::RepoScope;
use crate::fs::core::tree::{read_fs_dir_data, resolve_fs_id};
use crate::repository::Repositories;
use crate::service::auth::password::hash_password_async;
use crate::service::auth::token::generate_share_link_token;
use base::error::AppError;
use infra::entity::share_link;

pub async fn resolve_entry_type_raw(
    repos: &Repositories,
    repo_id: &str,
    path: &str,
) -> Result<String, AppError> {
    let path = base::sanitize::safe_normalize_path(path)
        .map_err(|e| AppError::BadRequest(format!("invalid path: {e}")))?;
    if path == "/" {
        return Ok("d".to_string());
    }

    let head = crate::fs::core::repo_head(repos, repo_id).await?;
    if head.head_commit_id.is_none() {
        return Err(AppError::BadRequest("repo has no commits".into()));
    }

    let (parent_path, entry_name) = path.rsplit_once('/').unwrap_or(("/", &path));

    let parent_fs_id = if parent_path.is_empty() {
        head.root_id.clone()
    } else {
        resolve_fs_id(repos, repo_id, &head.root_id, parent_path)
            .await
            .map_err(|_| AppError::NotFound("path not found".into()))?
    };

    let dir_data = read_fs_dir_data(repos, repo_id, &parent_fs_id)
        .await
        .map_err(|_| AppError::NotFound("path not found".into()))?;

    // The target must exist: defaulting to "f" minted a link that answered 404
    // for the rest of its life, and a trailing slash (a missing name) turned a
    // directory into a file link.
    let entry = dir_data
        .dirents
        .iter()
        .find(|d| d.name == entry_name)
        .ok_or_else(|| AppError::NotFound("path not found".into()))?;

    Ok(if crate::fs::core::tree::is_dir_mode(entry.mode) {
        "d".to_string()
    } else {
        "f".to_string()
    })
}

#[derive(Serialize)]
pub struct ShareLinkInfo {
    pub token: String,
    pub link: String,
    pub repo_id: String,
    pub path: String,
    pub created_at: i64,
    pub has_password: bool,
    pub expire_at: Option<i64>,
    pub s_type: String,
    pub view_cnt: i64,
    pub description: Option<String>,
}

/// Absolute share-link URL matching seahub's `gen_shared_link()`; clients copy the `link` field verbatim.
fn share_link_url(s_type: &str, token: &str, base_url: &str) -> String {
    crate::service::urls::share_page(base_url, token, s_type == "d")
}

/// Final path segment (`obj_name` on the wire); `"/"` keeps the whole path.
fn share_link_obj_name(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit_once('/')
        .map(|(_, n)| n)
        .unwrap_or(path)
}

/// v2.1 list item and update response for a share link.
pub fn share_link_json(info: &ShareLinkInfo) -> serde_json::Value {
    serde_json::json!({
        "token": info.token,
        "link": info.link,
        "repo_id": info.repo_id,
        "path": info.path,
        "created_at": info.created_at,
        "has_password": info.has_password,
        "expire_at": info.expire_at,
        "s_type": info.s_type,
        "view_cnt": info.view_cnt,
        "description": info.description,
    })
}

/// v2.1 single-link response (`GET`/`POST` share-links).
pub fn share_link_detail_json(info: &ShareLinkInfo) -> serde_json::Value {
    serde_json::json!({
        "token": info.token,
        "link": info.link,
        "repo_id": info.repo_id,
        "repo_name": null,
        "path": info.path,
        "obj_name": share_link_obj_name(&info.path),
        "is_dir": info.s_type == "d",
        "username": null,
        "view_cnt": info.view_cnt,
        "ctime": info.created_at,
        "expire_date": info.expire_at,
        "is_expired": info.expire_at.is_some_and(|exp| chrono::Utc::now().timestamp() > exp),
        "has_password": info.has_password,
        "permissions": serde_json::json!({
            "can_edit": false,
            "can_download": true,
            "can_upload": false,
        }),
        "password": null,
        "description": info.description,
    })
}

/// v2.1 create response: the detail shape plus `s_type` (seahub's create
/// serializer always includes it, the get one does not).
pub fn share_link_created_json(info: &ShareLinkInfo) -> serde_json::Value {
    let mut value = share_link_detail_json(info);
    value["s_type"] = serde_json::json!(info.s_type);
    value
}

fn share_link_info_from_model(l: &share_link::Model, base_url: &str) -> ShareLinkInfo {
    ShareLinkInfo {
        token: l.token.clone(),
        link: share_link_url(&l.s_type, &l.token, base_url),
        repo_id: l.repo_id.clone(),
        path: l.path.clone(),
        created_at: l.created_at,
        has_password: l.password.is_some(),
        expire_at: l.expires_at,
        s_type: l.s_type.clone(),
        view_cnt: l.view_cnt,
        description: l.description.clone(),
    }
}

pub async fn list_share_links(
    repos: &Repositories,
    base_url: &str,
    user_id: i32,
) -> Result<Vec<ShareLinkInfo>, AppError> {
    let links = repos.share_link.find_by_creator_id(user_id).await?;

    let infos: Vec<ShareLinkInfo> = links
        .iter()
        .map(|l| share_link_info_from_model(l, base_url))
        .collect();

    Ok(infos)
}

pub async fn list_share_links_for_path(
    repos: &Repositories,
    base_url: &str,
    repo_id: &str,
    path: &str,
    creator_id: i32,
) -> Result<Vec<ShareLinkInfo>, AppError> {
    let links = repos
        .share_link
        .find_by_repo_and_path(repo_id, path)
        .await?;

    // Only the caller's own links: share tokens are unauthenticated bearer
    // URLs, so a read-only member must not learn other members' tokens.
    let infos: Vec<ShareLinkInfo> = links
        .into_iter()
        .filter(|l| l.creator_id == creator_id)
        .map(|l| share_link_info_from_model(&l, base_url))
        .collect();

    Ok(infos)
}

/// Shared implementation for creating a share link (v2, v2.1 and the web UI form handler). Routing
/// every creation path through it is what keeps the encrypted-library block, the membership check and
/// the path validation from being bypassed by a caller that forgets them.
pub(crate) async fn create_share_link_impl(
    repos: &Repositories,
    config: &Config,
    repo_id: &str,
    path: &str,
    password: Option<&str>,
    expires_at: Option<i64>,
    description: Option<String>,
    creator_id: i32,
    scope: &RepoScope,
) -> Result<ShareLinkInfo, AppError> {
    if !scope.allows_write(repo_id) {
        return Err(AppError::Forbidden);
    }

    let repo_model = repos
        .repo
        .find_by_id(repo_id)
        .await?
        .ok_or_else(|| AppError::NotFound("repo not found".into()))?;
    if repo_model.encrypted != 0 {
        return Err(AppError::BadRequest(
            "cannot create share link for encrypted library".into(),
        ));
    }

    crate::service::permission::check_repo_member_read_permission(
        repos.member.as_ref(),
        repo_id,
        creator_id,
    )
    .await?;

    // One canonical spelling from here on: the type resolver, the stored row and
    // the returned info must agree on the path, and a trailing slash must not make
    // a directory look like a file.
    let path = base::sanitize::safe_normalize_path(path)
        .map_err(|e| AppError::BadRequest(format!("invalid path: {e}")))?;
    let s_type = resolve_entry_type_raw(repos, repo_id, &path).await?;

    let token = generate_share_link_token();
    let now = chrono::Utc::now().timestamp();

    let password_hash = match password {
        Some(p) => {
            Some(hash_password_async(p.to_string(), config.auth.password_hash_iterations).await)
        }
        None => None,
    };

    repos
        .share_link
        .create_share_link(crate::repository::share_link::CreateShareLinkParams {
            repo_id: repo_id.to_string(),
            creator_id,
            path: path.clone(),
            token: token.clone(),
            password: password_hash,
            expires_at,
            created_at: now,
            s_type: s_type.clone(),
            description: description.clone(),
        })
        .await?;

    let link = share_link_url(&s_type, &token, &config.server.site_url);

    Ok(ShareLinkInfo {
        token: token.clone(),
        link,
        repo_id: repo_id.to_string(),
        path: path.clone(),
        created_at: now,
        has_password: password.is_some(),
        expire_at: expires_at,
        s_type,
        view_cnt: 0,
        description,
    })
}

pub async fn create_share_link(
    repos: &Repositories,
    config: &Config,
    repo_id: &str,
    path: &str,
    password: Option<&str>,
    expires_at: Option<i64>,
    creator_id: i32,
    scope: &RepoScope,
) -> Result<ShareLinkInfo, AppError> {
    create_share_link_impl(
        repos, config, repo_id, path, password, expires_at, None, creator_id, scope,
    )
    .await
}

pub async fn delete_share_link(
    repos: &Repositories,
    token: &str,
    user_id: i32,
    scope: &RepoScope,
) -> Result<(), AppError> {
    // Idempotent like seahub: a token that no longer resolves is already deleted.
    super::owned_share_link_for_delete(repos, token, user_id, scope).await?;
    repos
        .share_link
        .delete_by_token_and_user(token, user_id)
        .await?;
    Ok(())
}

/// Delete any share link by token, for the admin page.
///
/// Unlike [`delete_share_link`] this does not check the creator: an administrator
/// may remove every link. Idempotent like seahub — a token that no longer
/// resolves is already gone, reported as `Ok(false)`.
pub async fn delete_share_link_as_admin(
    repos: &Repositories,
    token: &str,
) -> Result<bool, AppError> {
    if repos.share_link.find_by_token(token).await?.is_none() {
        return Ok(false);
    }
    let result = repos.share_link.delete_by_token(token).await?;
    Ok(result.rows_affected > 0)
}

pub async fn create_share_link_v21(
    repos: &Repositories,
    config: &Config,
    repo_id: &str,
    path: &str,
    password: Option<&str>,
    expire_days: Option<i64>,
    description: Option<&str>,
    creator_id: i32,
    scope: &RepoScope,
) -> Result<ShareLinkInfo, AppError> {
    let now = chrono::Utc::now().timestamp();
    let expires_at = expire_days.map(|d| now + d * 86400);
    create_share_link_impl(
        repos,
        config,
        repo_id,
        path,
        password,
        expires_at,
        description.map(|s| s.to_string()),
        creator_id,
        scope,
    )
    .await
}

/// GET /api/v2.1/share-links/{token}/ — retrieve share link details
pub async fn get_share_link_v21(
    repos: &Repositories,
    base_url: &str,
    token: &str,
    user_id: i32,
    scope: &RepoScope,
) -> Result<ShareLinkInfo, AppError> {
    let link = super::resolve_owned_share_link(repos, token, user_id, scope).await?;
    Ok(share_link_info_from_model(&link, base_url))
}

pub async fn delete_share_link_v21(
    repos: &Repositories,
    token: &str,
    user_id: i32,
    scope: &RepoScope,
) -> Result<bool, AppError> {
    let Some(_link) = super::owned_share_link_for_delete(repos, token, user_id, scope).await?
    else {
        return Ok(false);
    };
    let result = repos
        .share_link
        .delete_by_token_and_user(token, user_id)
        .await?;
    Ok(result.rows_affected > 0)
}

pub async fn update_share_link_v21(
    config: &Config,
    repos: &Repositories,
    token: &str,
    user_id: i32,
    password: Option<Option<String>>,
    expire_days: Option<Option<i64>>,
    description: Option<Option<String>>,
    scope: &RepoScope,
) -> Result<ShareLinkInfo, AppError> {
    let now = chrono::Utc::now().timestamp();

    let link = super::resolve_owned_share_link(repos, token, user_id, scope).await?;

    let new_password = match password {
        Some(Some(p)) => Some(Some(
            hash_password_async(p, config.auth.password_hash_iterations).await,
        )),
        Some(None) => Some(None),
        None => None,
    };
    let new_expire_at = expire_days.map(|days| days.map(|d| now + d * 86400));
    let new_description = description.clone();

    repos
        .share_link
        .update_share_link_fields(
            link.id,
            new_password.clone(),
            new_expire_at,
            new_description,
        )
        .await?;

    // Effective values for the response: the requested change, else the stored one.
    let effective_password = new_password.flatten().or(link.password);
    let effective_expire_at = new_expire_at.flatten().or(link.expires_at);
    let effective_description = description.flatten().or(link.description);

    let link_url = share_link_url(&link.s_type, &link.token, &config.server.site_url);

    Ok(ShareLinkInfo {
        token: link.token,
        link: link_url,
        repo_id: link.repo_id,
        path: link.path,
        created_at: link.created_at,
        has_password: effective_password.is_some(),
        expire_at: effective_expire_at,
        s_type: link.s_type,
        view_cnt: link.view_cnt,
        description: effective_description,
    })
}

/// How long the "may the creator still act on this library" answer is cached: this runs on every
/// anonymous link request and only changes when an administrator revokes access or the library changes
/// hands, so a short TTL keeps the common path free of two extra queries while bounding how long a
/// revoked account's links still resolve.
const LINK_CREATOR_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// Hard cap on the cache, so a flood of distinct links cannot grow it forever.
const LINK_CREATOR_CACHE_MAX: usize = 10_000;

type LinkCreatorCache =
    std::sync::Mutex<std::collections::HashMap<(i32, String, bool), (bool, std::time::Instant)>>;

static LINK_CREATOR_CACHE: std::sync::LazyLock<LinkCreatorCache> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Drop every cached creator decision for one library, for a visibility change
/// that affects every account at once.
pub fn invalidate_link_creator_cache_for_repo(repo_id: &str) {
    let mut cache = LINK_CREATOR_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.retain(|(_, cached_repo, _), _| cached_repo != repo_id);
}

/// Whether the user who created a link may still act on `repo_id`.
///
/// A share/upload link is a capability handed to third parties, but it acts **as its creator**: it
/// exposes library content (share link) or accepts new content (upload link) in a library the creator
/// may since have lost, or whose account may have been deactivated. Resolving a link therefore
/// re-checks the creator rather than trusting the link alone — the same rule the download and upload
/// tokens already apply, where "the token outlives the grant". Cached for `LINK_CREATOR_CACHE_TTL`, so
/// the revocation window is at most that long.
pub async fn link_creator_may_access(
    repos: &Repositories,
    creator_id: i32,
    repo_id: &str,
    need_write: bool,
) -> bool {
    let key = (creator_id, repo_id.to_string(), need_write);
    {
        let cache = LINK_CREATOR_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((allowed, checked_at)) = cache.get(&key)
            && checked_at.elapsed() < LINK_CREATOR_CACHE_TTL
        {
            return *allowed;
        }
    }

    let allowed = match repos.user.find_by_id(creator_id).await {
        Ok(Some(user)) if user.is_active && user.email_verified => {
            let member = repos.member.as_ref();
            if need_write {
                crate::service::permission::check_repo_write_permission(member, repo_id, creator_id)
                    .await
                    .is_ok()
            } else {
                crate::service::permission::check_repo_read_permission(member, repo_id, creator_id)
                    .await
                    .is_ok()
            }
        }
        // Deactivated or deleted creator: the link stops working.
        _ => false,
    };

    let mut cache = LINK_CREATOR_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= LINK_CREATOR_CACHE_MAX {
        cache.retain(|_, (_, checked_at)| checked_at.elapsed() < LINK_CREATOR_CACHE_TTL);
        if cache.len() >= LINK_CREATOR_CACHE_MAX {
            cache.clear();
        }
    }
    cache.insert(key, (allowed, std::time::Instant::now()));
    allowed
}

/// Drop cached "creator may access" decisions.
///
/// Called whenever membership or account state changes so revoking access takes effect immediately
/// instead of after `LINK_CREATOR_CACHE_TTL`; `repo_id = None` drops every entry for that user.
pub fn invalidate_link_creator_cache(user_id: i32, repo_id: Option<&str>) {
    let mut cache = LINK_CREATOR_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|(creator_id, cached_repo, _), _| {
        if *creator_id != user_id {
            return true;
        }
        match repo_id {
            Some(repo) => cached_repo != repo,
            None => false,
        }
    });
}

/// The wire-protocol message for a link that does not resolve. Exposed so the HTML page can tell
/// "turned off" apart from "expired" without matching a literal it does not own.
pub const LINK_NOT_FOUND: &str = "Link not found";

/// The wire-protocol message for a link that ran out of time.
pub const LINK_EXPIRED: &str = "Link has expired";

pub const UPLOAD_LINK_NOT_FOUND: &str = "Upload link not found";

pub const UPLOAD_LINK_EXPIRED: &str = "Upload link has expired";

/// Why a link stopped resolving.
///
/// The wire protocol flattens both into one 404 — every Seafile client only distinguishes
/// "resolves" from "does not" — but an HTML page should not tell the holder of an expired link the
/// same thing as the holder of a link the owner switched off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkFailure {
    /// Unknown token, revoked link, deleted library, or a creator who lost access. Kept
    /// indistinguishable on purpose: the wire response must not confirm that a token exists.
    Unknown,
    Expired,
}

/// Classify the result of a share- or upload-link lookup for the HTML pages.
///
/// Only a lookup's own `NotFound` is classified: for those calls it always means "this link does not
/// resolve", so a database or IO failure stays a 500 rather than being dressed up as a dead link.
/// `None` means "not a link failure — propagate it unchanged".
pub fn classify_link_failure(err: &AppError) -> Option<LinkFailure> {
    match err {
        AppError::NotFound(msg) if msg == LINK_EXPIRED || msg == UPLOAD_LINK_EXPIRED => {
            Some(LinkFailure::Expired)
        }
        AppError::NotFound(_) => Some(LinkFailure::Unknown),
        _ => None,
    }
}

/// Look up a share link row by token, without any expiry or ownership policy.
///
/// Unlike [`resolve_share_link`] this checks neither expiry nor the creator, and
/// it does not hide a foreign link. It exists for callers that must learn the
/// link's library before delegating a write (the write itself applies the
/// ownership and expiry rules), so such an adapter never reads the repository
/// handle for this one row.
pub async fn find_share_link_by_token(
    repos: &Repositories,
    token: &str,
) -> Result<Option<infra::entity::share_link::Model>, AppError> {
    repos.share_link.find_by_token(token).await
}

/// Look up a share link, check expiry and that its creator still has access.
pub async fn resolve_share_link(
    repos: &Repositories,
    token: &str,
) -> Result<infra::entity::share_link::Model, AppError> {
    let link = repos
        .share_link
        .find_by_token(token)
        .await?
        .ok_or_else(|| AppError::NotFound(LINK_NOT_FOUND.into()))?;

    if let Some(expires_at) = link.expires_at
        && chrono::Utc::now().timestamp() > expires_at
    {
        return Err(AppError::NotFound(LINK_EXPIRED.into()));
    }

    // The link acts as its creator, so it must stop resolving once the creator
    // loses access (member removed, account deactivated). "Not found" keeps the
    // response indistinguishable from an unknown token.
    if !link_creator_may_access(repos, link.creator_id, &link.repo_id, false).await {
        return Err(AppError::NotFound(LINK_NOT_FOUND.into()));
    }

    Ok(link)
}

/// Check whether the password in the request matches a link's stored hash.
///
/// One implementation for share links and upload links: a link without a stored
/// password is open (upstream's `check_share_link_common` returns before reading
/// the request), and a supplied password is verified against the hash.
pub async fn verify_link_password(
    stored: Option<&str>,
    provided: Option<&str>,
    password_hash_iterations: u32,
) -> Result<bool, AppError> {
    let Some(stored) = stored else {
        return Ok(true);
    };
    let Some(provided) = provided else {
        return Ok(false);
    };
    Ok(crate::service::auth::password::verify_password_async(
        provided.to_string(),
        stored.to_string(),
        password_hash_iterations,
    )
    .await)
}

/// Fire-and-forget view count increment.
///
/// Takes the repository aggregate so a page adapter passes `&state.repos` as
/// plumbing; the spawned task owns the cloned facade it needs.
pub fn increment_view_cnt(repos: &Repositories, link_id: i32) {
    let share_link_repo = repos.share_link.clone();
    tokio::spawn(async move {
        let _ = share_link_repo.increment_view_cnt(link_id).await;
    });
}

#[cfg(test)]
mod link_failure_tests {
    use super::*;

    #[test]
    fn a_link_failure_is_told_apart_from_a_real_error() {
        assert_eq!(
            classify_link_failure(&AppError::NotFound(LINK_EXPIRED.into())),
            Some(LinkFailure::Expired)
        );
        assert_eq!(
            classify_link_failure(&AppError::NotFound(UPLOAD_LINK_EXPIRED.into())),
            Some(LinkFailure::Expired)
        );
        // Every other NotFound from a lookup is the link itself being gone.
        assert_eq!(
            classify_link_failure(&AppError::NotFound("Repo not found".into())),
            Some(LinkFailure::Unknown)
        );
        // A lookup that failed for another reason must stay a 500.
        assert_eq!(
            classify_link_failure(&AppError::Internal("db down".into())),
            None
        );
        assert_eq!(classify_link_failure(&AppError::Forbidden), None);
    }
}
