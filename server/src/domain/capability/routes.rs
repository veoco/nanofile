//! Route-to-capability classification and the enforcement-point inventory.

use super::Capability;

/// What a route requires of the caller; consulted for every credential, not only
/// keys (see `Credential::allows_route`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteAccess {
    /// No credential: a public endpoint, or a handler that authenticates the
    /// request itself (e.g. `POST /api2/device-wiped/`).
    Public,
    /// Any valid credential is enough; used for probes such as `/api2/auth/ping/`.
    AnyAuthenticated,
    /// The account itself; API keys are rejected. Covers login/logout, SSO and key
    /// management: a key that can mint keys could grant itself more than it holds.
    SessionOnly,
    /// A key needs this capability; a session satisfies it because it *is* the
    /// account, not a subset of it.
    Capability(Capability),
}

/// Route classification table.
///
/// `{name}` matches exactly one non-empty segment; the table covers every `/api2`,
/// `/api/v2.1` and `/api` route (see `server/tests/capability_coverage_test.rs`).
/// A route missing here is denied to every credential, the intended failure.
///
/// A route whose library id arrives in the query or body cannot be classified by
/// the path alone: its handler must call `AuthUser::require_repo_read/write` or
/// use a `RepoScope` read/write filter, and the case belongs in
/// `server/tests/scope_escape_test.rs`.
type RouteEntry = (&'static str, &'static str, RouteAccess);

pub(crate) const ROUTES: &[RouteEntry] = &[
    ("POST", "/api2/auth-token/", RouteAccess::Public),
    ("GET", "/api2/auth/ping/", RouteAccess::AnyAuthenticated),
    ("POST", "/api2/logout-device/", RouteAccess::SessionOnly),
    ("GET", "/api2/ping/", RouteAccess::Public),
    ("GET", "/api2/server-info/", RouteAccess::Public),
    // device-wiped reads its token from the form or header, never reaching `AuthUser`.
    ("POST", "/api2/device-wiped/", RouteAccess::Public),
    ("POST", "/api2/client-sso-link/", RouteAccess::Public),
    ("GET", "/api2/client-sso-link/{token}/", RouteAccess::Public),
    ("POST", "/api2/client-login/", RouteAccess::SessionOnly),
    (
        "GET",
        "/api2/account/info/",
        RouteAccess::Capability(Capability::AccountRead),
    ),
    (
        "PUT",
        "/api2/account/info/",
        RouteAccess::Capability(Capability::AccountWrite),
    ),
    (
        "GET",
        "/api2/avatars/user/{email}/resized/{size}/",
        RouteAccess::Capability(Capability::AccountRead),
    ),
    (
        "POST",
        "/api/v2.1/user-avatar/",
        RouteAccess::Capability(Capability::AccountWrite),
    ),
    (
        "GET",
        "/api2/devices/",
        RouteAccess::Capability(Capability::DeviceRead),
    ),
    (
        "DELETE",
        "/api2/devices/",
        RouteAccess::Capability(Capability::DeviceWrite),
    ),
    // Credential inventory: wider than `/api2/devices/` (sessions and sync tokens
    // are not devices) but the same management surface, so the same capability.
    (
        "GET",
        "/api/credentials/",
        RouteAccess::Capability(Capability::DeviceRead),
    ),
    (
        "DELETE",
        "/api/credentials/{kind}/{id}/",
        RouteAccess::Capability(Capability::DeviceWrite),
    ),
    (
        "GET",
        "/api2/unseen_messages/",
        RouteAccess::Capability(Capability::NotificationRead),
    ),
    (
        "GET",
        "/api2/repos/",
        RouteAccess::Capability(Capability::LibraryRead),
    ),
    (
        "POST",
        "/api2/repos/",
        RouteAccess::Capability(Capability::LibraryCreate),
    ),
    (
        "GET",
        "/api/v2.1/repos/",
        RouteAccess::Capability(Capability::LibraryRead),
    ),
    (
        "GET",
        "/api2/repos/{repo_id}/",
        RouteAccess::Capability(Capability::LibraryRead),
    ),
    (
        "POST",
        "/api2/repos/{repo_id}/",
        RouteAccess::Capability(Capability::LibraryUpdate),
    ),
    (
        "DELETE",
        "/api2/repos/{repo_id}/",
        RouteAccess::Capability(Capability::LibraryDelete),
    ),
    (
        "GET",
        "/api/v2.1/repos/{repo_id}/",
        RouteAccess::Capability(Capability::LibraryRead),
    ),
    (
        "DELETE",
        "/api/v2.1/repos/{repo_id}/",
        RouteAccess::Capability(Capability::LibraryDelete),
    ),
    (
        "GET",
        "/api2/default-repo/",
        RouteAccess::Capability(Capability::LibraryRead),
    ),
    (
        "POST",
        "/api2/default-repo/",
        RouteAccess::Capability(Capability::LibraryCreate),
    ),
    (
        "GET",
        "/api2/repos/{repo_id}/dir/sub_repo/",
        RouteAccess::Capability(Capability::LibraryCreate),
    ),
    (
        "POST",
        "/api/v2.1/repos/{repo_id}/set-password/",
        RouteAccess::Capability(Capability::LibraryPassword),
    ),
    (
        "PUT",
        "/api/v2.1/repos/{repo_id}/set-password/",
        RouteAccess::Capability(Capability::LibraryPassword),
    ),
    (
        "GET",
        "/api/v2.1/deleted-repos/",
        RouteAccess::Capability(Capability::LibraryRead),
    ),
    (
        "POST",
        "/api/v2.1/deleted-repos/",
        RouteAccess::Capability(Capability::LibraryDelete),
    ),
    (
        "DELETE",
        "/api/v2.1/deleted-repos/",
        RouteAccess::Capability(Capability::LibraryDelete),
    ),
    (
        "DELETE",
        "/api/v2.1/deleted-repos/{repo_id}/",
        RouteAccess::Capability(Capability::LibraryDelete),
    ),
    (
        "GET",
        "/api2/repos/{repo_id}/dir/",
        RouteAccess::Capability(Capability::FileRead),
    ),
    (
        "POST",
        "/api2/repos/{repo_id}/dir/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "DELETE",
        "/api2/repos/{repo_id}/dir/",
        RouteAccess::Capability(Capability::FileDelete),
    ),
    (
        "GET",
        "/api/v2.1/repos/{repo_id}/dir/",
        RouteAccess::Capability(Capability::FileRead),
    ),
    (
        "POST",
        "/api/v2.1/repos/{repo_id}/dir/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "DELETE",
        "/api/v2.1/repos/{repo_id}/dir/",
        RouteAccess::Capability(Capability::FileDelete),
    ),
    (
        "GET",
        "/api/v2.1/repos/{repo_id}/dir/detail/",
        RouteAccess::Capability(Capability::FileRead),
    ),
    (
        "GET",
        "/api2/repos/{repo_id}/dir/shared_items/",
        RouteAccess::Capability(Capability::LibraryRead),
    ),
    (
        "PUT",
        "/api2/repos/{repo_id}/dir/shared_items/",
        RouteAccess::Capability(Capability::LibraryUpdate),
    ),
    (
        "POST",
        "/api2/repos/{repo_id}/dir/shared_items/",
        RouteAccess::Capability(Capability::LibraryUpdate),
    ),
    (
        "DELETE",
        "/api2/repos/{repo_id}/dir/shared_items/",
        RouteAccess::Capability(Capability::LibraryUpdate),
    ),
    (
        "DELETE",
        "/api2/beshared-repos/{repo_id}/",
        RouteAccess::Capability(Capability::LibraryUpdate),
    ),
    (
        "GET",
        "/api2/search-user/",
        RouteAccess::Capability(Capability::AdminUserRead),
    ),
    (
        "PUT",
        "/api/repos/{repo_id}/visibility/",
        RouteAccess::Capability(Capability::LibraryUpdate),
    ),
    (
        "GET",
        "/api2/repos/{repo_id}/file/",
        RouteAccess::Capability(Capability::FileRead),
    ),
    (
        "POST",
        "/api2/repos/{repo_id}/file/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "PUT",
        "/api2/repos/{repo_id}/file/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "DELETE",
        "/api2/repos/{repo_id}/file/",
        RouteAccess::Capability(Capability::FileDelete),
    ),
    (
        "POST",
        "/api/v2.1/repos/{repo_id}/file/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "DELETE",
        "/api/v2.1/repos/{repo_id}/file/",
        RouteAccess::Capability(Capability::FileDelete),
    ),
    (
        "GET",
        "/api2/repos/{repo_id}/file/detail/",
        RouteAccess::Capability(Capability::FileRead),
    ),
    (
        "GET",
        "/api/repos/{repo_id}/file/exif/",
        RouteAccess::Capability(Capability::FileRead),
    ),
    (
        "GET",
        "/api/repos/{repo_id}/file/index-text/",
        RouteAccess::Capability(Capability::FileRead),
    ),
    (
        "POST",
        "/api/repos/{repo_id}/file/reindex/",
        RouteAccess::Capability(Capability::SearchReindex),
    ),
    (
        "GET",
        "/api2/repos/{repo_id}/thumbnail/",
        RouteAccess::Capability(Capability::FileRead),
    ),
    (
        "GET",
        "/api/v2.1/repos/{repo_id}/file-uploaded-bytes/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "POST",
        "/api/v2.1/repos/{repo_id}/zip-task/",
        RouteAccess::Capability(Capability::FileRead),
    ),
    // Outside the API namespaces, but serves the same bytes as `/api2/.../file/`.
    (
        "GET",
        "/repos/{repo_id}/files/{*path}",
        RouteAccess::Capability(Capability::FileRead),
    ),
    // These answer with a bearer URL (or a block link), so they are write-level
    // even on GET: a read-only key must not be able to mint an upload credential.
    (
        "GET",
        "/api2/repos/{repo_id}/upload-link/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "GET",
        "/api2/repos/{repo_id}/update-link/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "GET",
        "/api2/repos/{repo_id}/upload-blks-link/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "POST",
        "/api2/repos/{repo_id}/upload-blks-link/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "GET",
        "/api2/repos/{repo_id}/update-blks-link/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "GET",
        "/api2/repos/{repo_id}/files/{file_id}/blks/{block_id}/download-link/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "POST",
        "/api2/repos/{repo_id}/fileops/delete/",
        RouteAccess::Capability(Capability::FileDelete),
    ),
    (
        "POST",
        "/api2/repos/{repo_id}/fileops/copy/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "POST",
        "/api2/repos/{repo_id}/fileops/move/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "POST",
        "/api/v2.1/repos/sync-batch-move-item/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "POST",
        "/api/v2.1/repos/sync-batch-copy-item/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "POST",
        "/api/v2.1/repos/batch-delete-item/",
        RouteAccess::Capability(Capability::FileDelete),
    ),
    (
        "DELETE",
        "/api/v2.1/repos/batch-delete-item/",
        RouteAccess::Capability(Capability::FileDelete),
    ),
    (
        "POST",
        "/api/v2.1/repos/async-batch-copy-item/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "POST",
        "/api/v2.1/repos/async-batch-move-item/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "POST",
        "/api/v2.1/copy-move-task/",
        RouteAccess::Capability(Capability::FileWrite),
    ),
    (
        "GET",
        "/api/v2.1/query-copy-move-progress/",
        RouteAccess::Capability(Capability::FileRead),
    ),
    (
        "GET",
        "/api/v2.1/repos/{repo_id}/trash/",
        RouteAccess::Capability(Capability::TrashRead),
    ),
    (
        "DELETE",
        "/api/v2.1/repos/{repo_id}/trash/",
        RouteAccess::Capability(Capability::TrashWrite),
    ),
    (
        "POST",
        "/api/v2.1/repos/{repo_id}/trash/revert-dirents/",
        RouteAccess::Capability(Capability::TrashWrite),
    ),
    (
        "GET",
        "/api/v2.1/repos/{repo_id}/trash2/",
        RouteAccess::Capability(Capability::TrashRead),
    ),
    (
        "GET",
        "/api/v2.1/repos/{repo_id}/trash2/search/",
        RouteAccess::Capability(Capability::TrashRead),
    ),
    (
        "POST",
        "/api/v2.1/repos/{repo_id}/trash2/revert/",
        RouteAccess::Capability(Capability::TrashWrite),
    ),
    (
        "GET",
        "/api2/repo_history_changes/{repo_id}/",
        RouteAccess::Capability(Capability::HistoryRead),
    ),
    (
        "GET",
        "/api/v2.1/repos/{repo_id}/file/history/",
        RouteAccess::Capability(Capability::HistoryRead),
    ),
    (
        "GET",
        "/api2/repos/{repo_id}/file/revision/",
        RouteAccess::Capability(Capability::HistoryRead),
    ),
    (
        "GET",
        "/api2/shared-links",
        RouteAccess::Capability(Capability::ShareLinkRead),
    ),
    (
        "POST",
        "/api2/shared-links",
        RouteAccess::Capability(Capability::ShareLinkWrite),
    ),
    (
        "GET",
        "/api/v2.1/share-links/",
        RouteAccess::Capability(Capability::ShareLinkRead),
    ),
    (
        "POST",
        "/api/v2.1/share-links/",
        RouteAccess::Capability(Capability::ShareLinkWrite),
    ),
    (
        "POST",
        "/api/v2.1/multi-share-links/",
        RouteAccess::Capability(Capability::ShareLinkWrite),
    ),
    (
        "GET",
        "/api/v2.1/share-links/{token}/",
        RouteAccess::Capability(Capability::ShareLinkRead),
    ),
    (
        "PUT",
        "/api/v2.1/share-links/{token}/",
        RouteAccess::Capability(Capability::ShareLinkWrite),
    ),
    (
        "DELETE",
        "/api/v2.1/share-links/{token}/",
        RouteAccess::Capability(Capability::ShareLinkWrite),
    ),
    (
        "GET",
        "/api/v2.1/upload-links/",
        RouteAccess::Capability(Capability::UploadLinkRead),
    ),
    (
        "POST",
        "/api/v2.1/upload-links/",
        RouteAccess::Capability(Capability::UploadLinkWrite),
    ),
    (
        "DELETE",
        "/api/v2.1/upload-links/clean-invalid/",
        RouteAccess::Capability(Capability::UploadLinkWrite),
    ),
    (
        "GET",
        "/api/v2.1/upload-links/{token}/",
        RouteAccess::Capability(Capability::UploadLinkRead),
    ),
    (
        "PUT",
        "/api/v2.1/upload-links/{token}/",
        RouteAccess::Capability(Capability::UploadLinkWrite),
    ),
    (
        "DELETE",
        "/api/v2.1/upload-links/{token}/",
        RouteAccess::Capability(Capability::UploadLinkWrite),
    ),
    // Token-authenticated: the link token is the credential, and the handler
    // never extracts `AuthUser`, so no capability applies.
    (
        "GET",
        "/api/v2.1/upload-links/{token}/upload/",
        RouteAccess::Public,
    ),
    (
        "GET",
        "/api/v2.1/repos/{repo_id}/upload-links/",
        RouteAccess::Capability(Capability::UploadLinkRead),
    ),
    (
        "GET",
        "/api2/groups/",
        RouteAccess::Capability(Capability::LibraryRead),
    ),
    (
        "GET",
        "/api/v2.1/groups/",
        RouteAccess::Capability(Capability::LibraryRead),
    ),
    (
        "GET",
        "/api/v2.1/repos/{repo_id}/related-users/",
        RouteAccess::Capability(Capability::LibraryRead),
    ),
    (
        "GET",
        "/api/v2.1/repos/{repo_id}/metadata/",
        RouteAccess::Capability(Capability::MetadataRead),
    ),
    (
        "PUT",
        "/api/v2.1/repos/{repo_id}/metadata/",
        RouteAccess::Capability(Capability::MetadataWrite),
    ),
    (
        "GET",
        "/api/v2.1/repos/{repo_id}/metadata/record/",
        RouteAccess::Capability(Capability::MetadataRead),
    ),
    (
        "PUT",
        "/api/v2.1/repos/{repo_id}/metadata/record/",
        RouteAccess::Capability(Capability::MetadataWrite),
    ),
    (
        "GET",
        "/api/v2.1/repos/{repo_id}/metadata/tags/",
        RouteAccess::Capability(Capability::TagRead),
    ),
    (
        "POST",
        "/api/v2.1/repos/{repo_id}/metadata/tags/",
        RouteAccess::Capability(Capability::TagWrite),
    ),
    (
        "PUT",
        "/api/v2.1/repos/{repo_id}/metadata/tags/",
        RouteAccess::Capability(Capability::TagWrite),
    ),
    (
        "DELETE",
        "/api/v2.1/repos/{repo_id}/metadata/tags/",
        RouteAccess::Capability(Capability::TagWrite),
    ),
    (
        "GET",
        "/api/v2.1/repos/{repo_id}/metadata/tags-status/",
        RouteAccess::Capability(Capability::TagRead),
    ),
    (
        "PUT",
        "/api/v2.1/repos/{repo_id}/metadata/tags-status/",
        RouteAccess::Capability(Capability::TagWrite),
    ),
    (
        "DELETE",
        "/api/v2.1/repos/{repo_id}/metadata/tags-status/",
        RouteAccess::Capability(Capability::TagWrite),
    ),
    (
        "GET",
        "/api/v2.1/repos/{repo_id}/metadata/tag-files/{tag_id}/",
        RouteAccess::Capability(Capability::TagRead),
    ),
    (
        "PUT",
        "/api/v2.1/repos/{repo_id}/metadata/file-tags/",
        RouteAccess::Capability(Capability::TagWrite),
    ),
    (
        "GET",
        "/api2/starredfiles/",
        RouteAccess::Capability(Capability::StarRead),
    ),
    (
        "GET",
        "/api/v2.1/starred-items/",
        RouteAccess::Capability(Capability::StarRead),
    ),
    (
        "POST",
        "/api/v2.1/starred-items/",
        RouteAccess::Capability(Capability::StarWrite),
    ),
    (
        "DELETE",
        "/api/v2.1/starred-items/",
        RouteAccess::Capability(Capability::StarWrite),
    ),
    (
        "GET",
        "/api/v2.1/activities/",
        RouteAccess::Capability(Capability::ActivityRead),
    ),
    (
        "GET",
        "/api2/search/",
        RouteAccess::Capability(Capability::SearchRead),
    ),
    (
        "GET",
        "/api/v2.1/search-file/",
        RouteAccess::Capability(Capability::SearchRead),
    ),
    (
        "GET",
        "/api/v2.1/search-file",
        RouteAccess::Capability(Capability::SearchRead),
    ),
    (
        "POST",
        "/api/reindex/",
        RouteAccess::Capability(Capability::SearchReindex),
    ),
    (
        "GET",
        "/api/search/suggest/",
        RouteAccess::Capability(Capability::SearchRead),
    ),
    (
        "GET",
        "/api/reindex-progress/",
        RouteAccess::Capability(Capability::SearchReindex),
    ),
    (
        "POST",
        "/api/index-file-text/",
        RouteAccess::Capability(Capability::SearchWrite),
    ),
    // The minted sync token is a full read/write library credential, so issuance
    // is write-level: a read-only key must not be able to obtain one.
    (
        "GET",
        "/api2/repo-tokens/",
        RouteAccess::Capability(Capability::SyncToken),
    ),
    (
        "GET",
        "/api2/repos/{repo_id}/download-info/",
        RouteAccess::Capability(Capability::SyncToken),
    ),
    (
        "GET",
        "/api/v2.1/smart-link/",
        RouteAccess::Capability(Capability::FileRead),
    ),
    (
        "GET",
        "/api/v2.1/admin/users/",
        RouteAccess::Capability(Capability::AdminUserRead),
    ),
    (
        "POST",
        "/api/v2.1/admin/users/",
        RouteAccess::Capability(Capability::AdminUserWrite),
    ),
    (
        "GET",
        "/api/v2.1/admin/users/{user_id}/",
        RouteAccess::Capability(Capability::AdminUserRead),
    ),
    (
        "PUT",
        "/api/v2.1/admin/users/{user_id}/",
        RouteAccess::Capability(Capability::AdminUserWrite),
    ),
    (
        "DELETE",
        "/api/v2.1/admin/users/{user_id}/",
        RouteAccess::Capability(Capability::AdminUserWrite),
    ),
    // Session-only, catalog included: a key that can mint keys could grant itself
    // more than it holds, so no part of this surface accepts key authentication.
    ("GET", "/api/keys/catalog/", RouteAccess::SessionOnly),
    ("GET", "/api/keys/", RouteAccess::SessionOnly),
    ("POST", "/api/keys/", RouteAccess::SessionOnly),
    ("GET", "/api/keys/{id}/", RouteAccess::SessionOnly),
    ("PUT", "/api/keys/{id}/", RouteAccess::SessionOnly),
    ("DELETE", "/api/keys/{id}/", RouteAccess::SessionOnly),
];

/// Every classified route as a `(method, path pattern)` pair.
///
/// Exposed for the documentation coverage test
/// (`server/tests/docs_api_reference_test.rs`), which asserts that the API
/// reference documents every route and that it documents no route that does not
/// exist. The table itself stays private so nothing can bypass classification.
pub fn route_inventory() -> impl Iterator<Item = (&'static str, &'static str)> {
    ROUTES
        .iter()
        .map(|(method, pattern, _)| (*method, *pattern))
}

/// Classify a request path for the credential guard.
///
/// `None` means the path is outside the classified surface or absent from
/// `ROUTES`; callers must treat that as denied, so a new unclassified route fails
/// closed instead of accepting every credential.
pub fn required_access(method: &str, path: &str) -> Option<RouteAccess> {
    if !is_classified_prefix(path) {
        return None;
    }
    // Preflights are answered by the CORS layer; classifying them as "any
    // credential" keeps a stray OPTIONS from being reported as an unknown route.
    if method == "OPTIONS" {
        return Some(RouteAccess::AnyAuthenticated);
    }
    // A HEAD request is served by the matching GET route.
    let method = if method == "HEAD" { "GET" } else { method };

    ROUTES
        .iter()
        .filter(|(m, pattern, _)| *m == method && pattern_matches(pattern, path))
        .max_by_key(|(_, pattern, _)| specificity(pattern))
        .map(|(_, _, access)| *access)
}

/// Human-readable list of the enforcement points that consult `capability`.
///
/// The management UI renders it as a tooltip and `/api/keys/catalog/` returns
/// it, so "what does granting this buy?" is answered by the route table itself.
/// Every capability in [`Capability::ALL`] has at least one entry.
pub fn enforced_by(capability: Capability) -> Vec<String> {
    // Two surfaces authenticate on their own and never reach the route table:
    // WebDAV's Basic-auth extractor and the sync protocol's `/seafhttp` guard.
    match capability {
        Capability::WebdavRead => {
            return vec!["GET|HEAD|PROPFIND|REPORT /dav/{repo_id}/…".to_string()];
        }
        Capability::WebdavWrite => {
            return vec!["PUT|POST|DELETE|MKCOL|COPY|MOVE /dav/{repo_id}/…".to_string()];
        }
        Capability::SyncRead => return vec!["GET or read-only POST /seafhttp/…".to_string()],
        Capability::SyncWrite => return vec!["POST|PUT /seafhttp/…".to_string()],
        _ => {}
    }
    ROUTES
        .iter()
        .filter(|(_, _, access)| matches!(access, RouteAccess::Capability(c) if *c == capability))
        .map(|(method, pattern, _)| format!("{method} {pattern}"))
        .collect()
}

fn is_classified_prefix(path: &str) -> bool {
    path == "/api2"
        || path.starts_with("/api2/")
        || path == "/api/v2.1"
        || path.starts_with("/api/v2.1/")
        // Nanofile's own namespace: same fail-closed contract as the Seafile
        // prefixes. `/api2` is not caught by this arm (`/api/` requires the
        // slash), so the two checks stay independent.
        || path == "/api"
        || path.starts_with("/api/")
        // The web file-content endpoint is outside the API namespaces but accepts
        // an API key, so it must be classified rather than fall through to "deny".
        || path.starts_with("/repos/")
}

/// Whether `path` matches a `{name}`-style pattern.
///
/// `{name}` matches one non-empty segment; `{*name}` matches the remaining ones.
pub(crate) fn pattern_matches(pattern: &str, path: &str) -> bool {
    let pattern_segments: Vec<&str> = pattern.trim_matches('/').split('/').collect();
    let path_segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    for (index, segment) in pattern_segments.iter().enumerate() {
        if let Some(_rest) = segment.strip_prefix("{*").and_then(|s| s.strip_suffix('}')) {
            // A catch-all must consume at least one segment, matching axum.
            return path_segments.len() > index;
        }
        let Some(actual) = path_segments.get(index) else {
            return false;
        };
        if segment.starts_with('{') && segment.ends_with('}') {
            // A placeholder never matches an empty segment (doubled slash).
            if actual.is_empty() {
                return false;
            }
        } else if segment != actual {
            return false;
        }
    }
    pattern_segments.len() == path_segments.len()
}

/// Prefer the pattern with more literal characters, so a specific route wins.
pub(crate) fn specificity(pattern: &str) -> usize {
    pattern
        .trim_matches('/')
        .split('/')
        .filter(|segment| !(segment.starts_with('{') && segment.ends_with('}')))
        .map(str::len)
        .sum()
}

/// Whether a `/seafhttp/...` request mutates repository state.
///
/// The sync protocol has no route table here (paths arrive both in full and
/// prefix-stripped form), so this classifies by method plus an explicit list of
/// read-only POSTs; anything unrecognised is a write, so a read-only key fails
/// closed on a new endpoint.
///
/// The read-only list must mirror the handler extractors: `pack-fs`, `check-fs`
/// and `check-blocks` only read the object store (`SyncRepoRead`), so refusing
/// them to a `sync.read` key breaks read-only sync even though the key carries
/// every capability it needs. `recv-fs` and block/file writes stay unlisted and
/// therefore require `sync.write`.
pub fn requires_sync_write(method: &str, path: &str) -> bool {
    if method == "GET" || method == "HEAD" {
        return false;
    }
    // `folder-perm` and the batch `locked-files` query carry their token in the
    // body and only read; `head-commits-multi` is a batch metadata read; the
    // three object-store probes only check existence and pack what is present.
    const READ_ONLY_POST_SUFFIXES: [&str; 6] = [
        "/head-commits-multi",
        "/folder-perm",
        "/locked-files",
        "/pack-fs",
        "/check-fs",
        "/check-blocks",
    ];
    if method != "POST" {
        return true;
    }
    let trimmed = path.trim_end_matches('/');
    !READ_ONLY_POST_SUFFIXES
        .iter()
        .any(|suffix| trimmed.ends_with(suffix))
}

/// Whether a WebDAV method mutates repository state.
///
/// `PROPFIND`/`REPORT` are reads; every other method, including unimplemented
/// ones, counts as a write so a read-only key fails closed.
pub fn webdav_requires_write(method: &str) -> bool {
    !matches!(method, "GET" | "HEAD" | "OPTIONS" | "PROPFIND" | "REPORT")
}

#[cfg(test)]
mod tests {
    use super::requires_sync_write;

    /// The three object-store probes read only; a `sync.read` key must be able
    /// to call them with or without the trailing slash clients use.
    #[test]
    fn read_only_sync_posts_are_classified_as_reads() {
        for path in [
            "/seafhttp/repo/head-commits-multi",
            "/seafhttp/repo/head-commits-multi/",
            "/seafhttp/repo/folder-perm",
            "/seafhttp/repo/folder-perm/",
            "/seafhttp/repo/locked-files",
            "/seafhttp/repo/locked-files/",
            "/seafhttp/repo/abc/pack-fs",
            "/seafhttp/repo/abc/pack-fs/",
            "/seafhttp/repo/abc/check-fs",
            "/seafhttp/repo/abc/check-fs/",
            "/seafhttp/repo/abc/check-blocks",
            "/seafhttp/repo/abc/check-blocks/",
        ] {
            assert!(!requires_sync_write("POST", path), "{path} only reads");
        }
    }

    /// A read-only key must still be refused every mutating sync call, including
    /// methods and paths that are not part of today's protocol.
    #[test]
    fn sync_writes_stay_writes_for_a_read_only_key() {
        for (method, path) in [
            ("POST", "/seafhttp/repo/abc/recv-fs"),
            ("POST", "/seafhttp/repo/abc/recv-fs/"),
            ("PUT", "/seafhttp/repo/abc/block/0000"),
            ("PUT", "/seafhttp/repo/abc/commit/0000"),
            ("PUT", "/seafhttp/repo/abc/commit/HEAD"),
            ("PUT", "/seafhttp/repo/abc/lock-file"),
            ("PUT", "/seafhttp/repo/abc/unlock-file"),
            ("POST", "/seafhttp/repo/abc/unknown-write"),
            ("DELETE", "/seafhttp/repo/abc/pack-fs"),
        ] {
            assert!(
                requires_sync_write(method, path),
                "{method} {path} mutates repository state"
            );
        }
    }

    #[test]
    fn sync_reads_by_get_or_head_never_need_write() {
        for method in ["GET", "HEAD"] {
            assert!(!requires_sync_write(
                method,
                "/seafhttp/repo/abc/fs-id-list/"
            ));
            assert!(!requires_sync_write(
                method,
                "/seafhttp/repo/abc/block/0000"
            ));
        }
    }
}
