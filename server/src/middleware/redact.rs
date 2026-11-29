//! Path redaction for request logs.
//!
//! Capability URLs carry their credential in the path, so the tracing span and the
//! route-audit warning both go through this one function: a path logged verbatim
//! would be a replay.
/// Path segments immediately preceding a capability token. Routes such as
/// `/f/{token}` and `/zip/{token}` carry the credential itself in the path, and
/// it is deliberately unpaired with a session, so a logged URI is a replay.
const TOKEN_PATH_PREFIXES: &[&str] = &[
    "f",
    "d",
    "u",
    "zip",
    "blks",
    "upload-api",
    "upload-aj",
    "update-api",
    "update-aj",
    "upload-blks-api",
    "update-blks-api",
    "upload-raw-blks-api",
    "client-sso",
    "client-login",
    "client-sso-link",
    // Capability URLs the API itself mints and returns.
    "share-links",
    "upload-links",
    // One-shot account credentials carried in a browser path.
    "reset",
    "verify-email",
    // Web UI share/upload-link management: `/shares/{token}/delete/` and
    // `/sysadmin/shares/share/{token}/delete/`. The token is the credential the
    // delete acts on, so a failed (CSRF/forbidden) request must not print it.
    "shares",
    "share",
];

/// Static segments that follow a redaction prefix but are not credentials.
///
/// `/shares/create/` and `/shares/upload/{token}/delete/` are the paths under
/// `/shares/` whose next segment is a verb rather than a token; redacting them
/// would make the log lie about the route (and the upload-link form's token is
/// handled by its own rule below).
const NON_TOKEN_SEGMENTS: &[&str] = &["create", "upload", "share"];

/// Replace capability-token path segments with `{token}` for logging. The query
/// string is dropped by the caller; it may carry a share-link password or other
/// credentials.
pub fn redact_request_path(path: &str) -> String {
    let segs: Vec<&str> = path.split('/').collect();
    let mut out = String::with_capacity(path.len());
    for (i, seg) in segs.iter().enumerate() {
        if i > 0 {
            out.push('/');
        }
        let prev = if i > 0 { segs[i - 1] } else { "" };
        // `/files/{token}/{filename}` is the fileserver's download URL. The
        // prefix is matched against the leading segment rather than the previous
        // one so a share page's `/d/{token}/files/…` path is not over-redacted.
        let files_token = i == 2 && segs.get(1) == Some(&"files");
        // `/shares/upload/{token}/delete/` is the upload-link delete form: the token
        // follows a static verb, so the prefix rule cannot see it.
        let shares_upload_token = prev == "upload" && i >= 2 && segs[i - 2] == "shares";
        let after_token_prefix =
            TOKEN_PATH_PREFIXES.contains(&prev) && !NON_TOKEN_SEGMENTS.contains(seg);
        if !seg.is_empty() && (after_token_prefix || files_token || shares_upload_token) {
            out.push_str("{token}");
        } else {
            out.push_str(seg);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::redact_request_path;

    /// Web UI share and upload-link management routes carry the credential they act
    /// on in the path; a failed (CSRF/forbidden) request keeps that token valid, so
    /// it must never reach the request log.
    #[test]
    fn ui_token_routes_are_redacted() {
        for (path, expected) in [
            ("/shares/AbCdEf123/delete/", "/shares/{token}/delete/"),
            (
                "/shares/upload/AbCdEf123/delete/",
                "/shares/upload/{token}/delete/",
            ),
            (
                "/sysadmin/shares/share/AbCdEf123/delete/",
                "/sysadmin/shares/share/{token}/delete/",
            ),
            (
                "/sysadmin/shares/upload/AbCdEf123/delete/",
                "/sysadmin/shares/upload/{token}/delete/",
            ),
            (
                "/api/v2.1/share-links/AbCdEf123/",
                "/api/v2.1/share-links/{token}/",
            ),
            (
                "/api/v2.1/upload-links/AbCdEf123/upload/",
                "/api/v2.1/upload-links/{token}/upload/",
            ),
        ] {
            assert_eq!(redact_request_path(path), expected, "{path}");
        }
    }

    /// The one static segment under `/shares/` must not be turned into a token, and
    /// unrelated share pages keep their names.
    #[test]
    fn static_share_verbs_are_not_redacted() {
        assert_eq!(redact_request_path("/shares/"), "/shares/");
        assert_eq!(redact_request_path("/shares/create/"), "/shares/create/");
        assert_eq!(
            redact_request_path("/sysadmin/shares/"),
            "/sysadmin/shares/"
        );
        assert_eq!(
            redact_request_path("/libraries/abc/files/sub/"),
            "/libraries/abc/files/sub/"
        );
    }
}
