//! Shared helpers for the WebDAV handlers.

use axum::http::{HeaderMap, StatusCode};
use percent_encoding::{AsciiSet, CONTROLS};

pub use infra::common::util::join_path;

/// Characters percent-encoded in `<D:href>` values; `/` stays intact so paths parse.
pub const HREF_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}')
    .add(b'\\')
    .add(b'^')
    .add(b'|')
    .add(b'[')
    .add(b']');

/// The `Depth` header value for PROPFIND / MOVE / COPY.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    Zero,
    One,
    Infinity,
}

/// Parse the `Depth` header; default `infinity` per RFC 4918, invalid → 400.
pub fn parse_depth(headers: &HeaderMap) -> Result<Depth, StatusCode> {
    // RFC 4918's ABNF literals are case-insensitive: `Depth: Infinity` is valid.
    match headers
        .get("depth")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
    {
        None => Ok(Depth::Infinity),
        Some("0") => Ok(Depth::Zero),
        Some("1") => Ok(Depth::One),
        Some(value) if value.eq_ignore_ascii_case("infinity") => Ok(Depth::Infinity),
        Some(_) => Err(StatusCode::BAD_REQUEST),
    }
}

/// Parse the `Overwrite` header. Defaults to `true` (RFC 4918).
/// Parse the `Overwrite` header (RFC 4918 §10.6).
///
/// The ABNF admits only `T` / `F`, case-insensitively; the absent header means
/// `T`. Any other value is a malformed request, not silently `T`: guessing true
/// would delete the target on a header the client meant as a guard.
pub fn parse_overwrite(headers: &HeaderMap) -> Result<bool, StatusCode> {
    let Some(value) = headers.get("overwrite") else {
        return Ok(true);
    };
    let value = value.to_str().map_err(|_| StatusCode::BAD_REQUEST)?;
    match value.trim() {
        value if value.eq_ignore_ascii_case("t") => Ok(true),
        value if value.eq_ignore_ascii_case("f") => Ok(false),
        _ => Err(StatusCode::BAD_REQUEST),
    }
}

pub fn normalize_webdav_path(raw: &str) -> Result<String, StatusCode> {
    let p = format!("/{raw}");
    base::sanitize::safe_normalize_path(&p).map_err(|_| StatusCode::BAD_REQUEST)
}

/// Parse a `Destination` header (an absolute URL or a path) into
/// `(repo_id, normalized_in_repo_path)`.
pub fn parse_destination(dest: &str) -> Result<(String, String), StatusCode> {
    let after_scheme = match dest.split_once("://") {
        Some((_, rest)) => rest,
        None => dest,
    };
    let path_part = if after_scheme.starts_with('/') {
        after_scheme.to_string()
    } else {
        match after_scheme.split_once('/') {
            Some((_authority, path)) => format!("/{path}"),
            None => return Err(StatusCode::BAD_REQUEST),
        }
    };
    let path = path_part.split(['?', '#']).next().unwrap_or("/");
    let decoded = percent_encoding::percent_decode_str(path)
        .decode_utf8_lossy()
        .to_string();
    let rest = decoded
        .strip_prefix("/dav/")
        .ok_or(StatusCode::BAD_REQUEST)?;
    let (repo_id, inner) = match rest.split_once('/') {
        Some((r, p)) => (r.to_string(), p.to_string()),
        None => (rest.to_string(), String::new()),
    };
    if repo_id.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let inner_path = if inner.is_empty() {
        "/".to_string()
    } else {
        format!("/{inner}")
    };
    let normalized =
        base::sanitize::safe_normalize_path(&inner_path).map_err(|_| StatusCode::BAD_REQUEST)?;
    Ok((repo_id, normalized))
}

/// Format a unix timestamp as an HTTP-date (RFC 1123) string.
pub fn http_date(ts: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(ts, 0)
        .map(|dt| dt.format("%a, %d %b %Y %H:%M:%S GMT").to_string())
        .unwrap_or_default()
}

pub fn build_href(repo_id: &str, path: &str) -> String {
    let encoded = percent_encoding::utf8_percent_encode(path, HREF_ENCODE_SET).to_string();
    format!("/dav/{repo_id}{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pair: (&'static str, &'static str)) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(pair.0, pair.1.parse().unwrap());
        headers
    }

    #[test]
    fn webdav_header_literals_are_case_insensitive() {
        assert_eq!(
            parse_depth(&headers(("depth", "Infinity"))),
            Ok(Depth::Infinity)
        );
        assert_eq!(
            parse_depth(&headers(("depth", "infinity"))),
            Ok(Depth::Infinity)
        );
        assert_eq!(parse_overwrite(&headers(("overwrite", "f"))), Ok(false));
        assert_eq!(parse_overwrite(&headers(("overwrite", "F"))), Ok(false));
        assert_eq!(parse_overwrite(&headers(("overwrite", "t"))), Ok(true));
        assert_eq!(parse_overwrite(&HeaderMap::new()), Ok(true));
        assert_eq!(
            parse_overwrite(&headers(("overwrite", "yes"))),
            Err(StatusCode::BAD_REQUEST)
        );
        assert_eq!(
            parse_overwrite(&headers(("overwrite", "T;F"))),
            Err(StatusCode::BAD_REQUEST)
        );
    }
}
