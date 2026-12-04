use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures::TryStreamExt;
use std::collections::HashMap;
use std::sync::Arc;

use base::error::AppError;
use infra::common::util::{basename, parent_path_from};

use crate::AppState;
use crate::fs::core::FileOps;
use crate::webdav::auth::WebDavAuth;
use crate::webdav::util::{
    EntryMeta, HeadContext, entry_metadata_with_head, join_path, normalize_webdav_path,
    parse_destination, parse_overwrite, resolve_head,
};
use crate::webdav::xml::{build_empty_multistatus, build_lock_body};

/// Entry point for `/dav/{repo_id}` and `/dav/{repo_id}/` (library root).
pub async fn dispatch_root(
    auth: WebDavAuth,
    State(state): State<Arc<AppState>>,
    Path(_repo_id): Path<String>,
    request: Request,
) -> Response {
    route_request(state, auth, "/".to_string(), request).await
}

/// Entry point for `/dav/{repo_id}/{*path}`.
pub async fn dispatch_path(
    auth: WebDavAuth,
    State(state): State<Arc<AppState>>,
    Path((_repo_id, raw_path)): Path<(String, String)>,
    request: Request,
) -> Response {
    let path = match normalize_webdav_path(&raw_path) {
        Ok(p) => p,
        Err(code) => return code.into_response(),
    };
    route_request(state, auth, path, request).await
}

/// WebDAV's status for an application error. A full library is 507 Insufficient
/// Storage, not a generic 500: clients distinguish the two and retry/abort
/// differently.
fn webdav_status(error: &AppError) -> StatusCode {
    match error {
        AppError::QuotaExceeded => StatusCode::INSUFFICIENT_STORAGE,
        // A concurrent writer advanced HEAD between this operation's base and its
        // commit; the service refused rather than reverting that change.
        AppError::Conflict(_) => StatusCode::CONFLICT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn route_request(
    state: Arc<AppState>,
    auth: WebDavAuth,
    webdav_path: String,
    request: Request,
) -> Response {
    let method = request.method().clone();
    let (parts, body) = request.into_parts();
    let headers = parts.headers;

    // Resolve the repo + head commit once per request so no handler re-queries
    // them for each path it probes.
    let head = match resolve_head(&state.repos, &auth.repo_id).await {
        Ok(h) => h,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };

    match method.as_str() {
        "OPTIONS" => options_response(),
        "PROPFIND" => {
            crate::webdav::propfind::propfind(state, auth, webdav_path, &headers, body, &head).await
        }
        "GET" => get_handler(&state, &auth, &webdav_path, false, &head, &headers).await,
        "HEAD" => get_handler(&state, &auth, &webdav_path, true, &head, &headers).await,
        "PUT" => put_handler(&state, &auth, &webdav_path, &headers, body, &head).await,
        "MKCOL" => mkcol_handler(&state, &auth, &webdav_path, &head).await,
        "DELETE" => delete_handler(&state, &auth, &webdav_path, &head).await,
        "MOVE" => move_copy_handler(&state, &auth, &webdav_path, &headers, true, &head).await,
        "COPY" => move_copy_handler(&state, &auth, &webdav_path, &headers, false, &head).await,
        "PROPPATCH" => proppatch_response(),
        "LOCK" => lock_response(),
        "UNLOCK" => unlock_response(),
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

async fn get_handler(
    state: &Arc<AppState>,
    auth: &WebDavAuth,
    path: &str,
    is_head: bool,
    head: &HeadContext,
    headers: &HeaderMap,
) -> Response {
    // Resolve fs_id + metadata in one tree walk, then read the fs_object directly.
    let fs_id = match crate::fs::core::resolve_file_entry_with_head(
        &state.repos,
        &auth.repo_id,
        &head.root_id,
        path,
    )
    .await
    {
        Ok(Some((_, true, _, _))) => return StatusCode::METHOD_NOT_ALLOWED.into_response(),
        Ok(Some((fs_id, false, _, _))) => fs_id,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    let file_data =
        match crate::fs::core::FileOps::read_file_fs_object(&state.repos, &auth.repo_id, &fs_id)
            .await
        {
            Ok(d) => d,
            Err(_) => return StatusCode::NOT_FOUND.into_response(),
        };
    let block_ids = file_data.block_ids;
    // The response body comes from the block list, so its size is authoritative; the tree's
    // `size` is only what the entry recorded.
    let total_size = file_data.size.max(0) as u64;

    let filename = path.rsplit_once('/').map(|(_, n)| n).unwrap_or("download");

    // seafdav reports the FS object id as the strong validator (`get_etag()` returns
    // `obj.obj_id`), so `ETag`, `If-None-Match` and the PROPFIND `getetag` property all
    // agree on one value. Encrypted libraries never reach here: `WebDavAuth` refuses
    // them, so the id is the plaintext object's and no key is passed.
    let etag = format!("\"{fs_id}\"");
    let range_header = headers.get(header::RANGE).and_then(|v| v.to_str().ok());

    // The response builder evaluates `If-None-Match` before `Range` (RFC 9110
    // §13.1.2), matching seafdav.
    crate::http::download::file_download_response(
        crate::http::download::FileDownloadParams {
            repo_id: auth.repo_id.clone(),
            block_ids,
            block_store: state.block_store.clone(),
            enc_key: None,
            total_size,
            content_type: base::mime::mime_guess(filename),
            content_disposition: None,
            range_header: range_header.map(str::to_string),
            etag: Some(etag),
            head_only: is_head,
            cache: crate::http::download::CachePolicy::PrivateNoCache,
        },
        headers,
    )
}

async fn put_handler(
    state: &Arc<AppState>,
    auth: &WebDavAuth,
    path: &str,
    headers: &HeaderMap,
    body: Body,
    head: &HeadContext,
) -> Response {
    if auth.permission != "rw" {
        return StatusCode::FORBIDDEN.into_response();
    }
    if path == "/" {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let name = match path.rsplit_once('/') {
        Some((_, n)) if !n.is_empty() => n,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    if base::sanitize::validate_filename(name).is_err() {
        return StatusCode::BAD_REQUEST.into_response();
    }

    let parent = parent_path_from(path);
    // The parent must exist (RFC 4918: 409 Conflict otherwise).
    match entry_metadata_with_head(&state.repos, &auth.repo_id, head, parent).await {
        Ok(Some(m)) if m.is_dir => {}
        _ => return StatusCode::CONFLICT.into_response(),
    }

    let existing = match entry_metadata_with_head(&state.repos, &auth.repo_id, head, path).await {
        Ok(v) => v,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    // RFC 4918: PUT replaces a file, not a collection. Treating a collection as a
    // replace target removed its dirent (and its whole subtree) without a trash
    // record.
    if existing.as_ref().is_some_and(|m| m.is_dir) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let existed = existing.is_some();

    // Stream into CDC-chunked block writes, so a large PUT is never buffered whole.
    let content_length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);

    let stream = body
        .into_data_stream()
        .map_err(|e| std::io::Error::other(format!("WebDAV PUT body read failed: {e}")));

    let mut written = Vec::new();
    let streamed = FileOps::write_stream_blocks(
        &state.block_store,
        &auth.repo_id,
        content_length,
        stream,
        None,
        &mut written,
    )
    .await;
    let (block_ids, total_size) = match streamed {
        Ok(v) => v,
        Err(e) => {
            // Blocks that landed before the body failed are not referenced by
            // anything: drop them now instead of leaving them to the
            // pending-block TTL.
            crate::service::upload::cleanup::cleanup_block_ids(
                &state.repos,
                &state.file_service(),
                &auth.repo_id,
                &written,
                false,
            )
            .await;
            tracing::warn!("WebDAV PUT block write failed for {path}: {e}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    // A failed commit leaves the streamed blocks unreferenced; the guard removes
    // them when this function returns (it is disarmed only on success).
    let mut guard = crate::service::upload::cleanup::UncommittedBlocks::new(
        state.repos.clone(),
        state.file_service(),
        auth.repo_id.clone(),
        written,
        false,
    );

    match state
        .file_service()
        .upload_file_committed_stream(
            &auth.repo_id,
            parent,
            name,
            block_ids,
            total_size,
            &auth.email,
            Some(auth.user_id),
            false,
            // A WebDAV PUT always replaces the resource at the target path. `existed`
            // above is only a pre-check for the status code: the body is streamed
            // before the commit, so a concurrent create would otherwise turn this
            // PUT into an auto-renamed copy (`name (1).ext`) instead of an overwrite.
            true,
            Vec::new(),
        )
        .await
    {
        Ok(_) => {
            guard.disarm();
            if existed {
                StatusCode::NO_CONTENT.into_response()
            } else {
                StatusCode::CREATED.into_response()
            }
        }
        Err(e) => {
            tracing::warn!("WebDAV PUT failed for {path}: {e}");
            webdav_status(&e).into_response()
        }
    }
}

async fn mkcol_handler(
    state: &Arc<AppState>,
    auth: &WebDavAuth,
    path: &str,
    head: &HeadContext,
) -> Response {
    if auth.permission != "rw" {
        return StatusCode::FORBIDDEN.into_response();
    }
    if path == "/" {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let name = match path.rsplit_once('/') {
        Some((_, n)) if !n.is_empty() => n,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    if base::sanitize::validate_filename(name).is_err() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    // Target must not already exist (405).
    if matches!(
        entry_metadata_with_head(&state.repos, &auth.repo_id, head, path).await,
        Ok(Some(_))
    ) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let parent = parent_path_from(path);
    match entry_metadata_with_head(&state.repos, &auth.repo_id, head, parent).await {
        Ok(Some(m)) if m.is_dir => {}
        _ => return StatusCode::CONFLICT.into_response(),
    }
    match state
        .dir_service()
        .create_dir(&auth.repo_id, path, &auth.email, auth.user_id)
        .await
    {
        Ok(()) => StatusCode::CREATED.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn delete_handler(
    state: &Arc<AppState>,
    auth: &WebDavAuth,
    path: &str,
    head: &HeadContext,
) -> Response {
    if auth.permission != "rw" {
        return StatusCode::FORBIDDEN.into_response();
    }
    if path == "/" {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let meta = match entry_metadata_with_head(&state.repos, &auth.repo_id, head, path).await {
        Ok(m) => m,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let Some(meta) = meta else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let obj = if meta.is_dir { "dir" } else { "file" };
    match state
        .dir_service()
        .delete_dirent(&auth.repo_id, obj, path, &auth.email, auth.user_id)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => match e {
            AppError::NotFound(_) => StatusCode::NOT_FOUND.into_response(),
            AppError::Forbidden => StatusCode::FORBIDDEN.into_response(),
            AppError::LockedDelete(_) => StatusCode::LOCKED.into_response(),
            AppError::BadRequest(_) => StatusCode::BAD_REQUEST.into_response(),
            _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
    }
}

/// Memoized `entry_metadata_with_head`; MOVE/COPY probes src and dst twice.
async fn cached_entry_metadata(
    cache: &mut HashMap<String, Option<EntryMeta>>,
    repos: &crate::repository::Repositories,
    repo_id: &str,
    head: &HeadContext,
    path: &str,
) -> Option<Option<EntryMeta>> {
    if let Some(v) = cache.get(path) {
        return Some(v.clone());
    }
    let v = entry_metadata_with_head(repos, repo_id, head, path)
        .await
        .ok()?;
    cache.insert(path.to_string(), v.clone());
    Some(v)
}

async fn move_copy_handler(
    state: &Arc<AppState>,
    auth: &WebDavAuth,
    src_path: &str,
    headers: &HeaderMap,
    is_move: bool,
    head: &HeadContext,
) -> Response {
    // Per-path metadata cache: repeated src/dst probes skip the tree walk.
    let mut meta_cache: HashMap<String, Option<EntryMeta>> = HashMap::new();

    if auth.permission != "rw" {
        return StatusCode::FORBIDDEN.into_response();
    }
    if src_path == "/" {
        return StatusCode::FORBIDDEN.into_response();
    }
    let dest_str = match headers.get("destination").and_then(|v| v.to_str().ok()) {
        Some(d) => d,
        None => return StatusCode::BAD_REQUEST.into_response(),
    };
    let (dst_repo, dst_path) = match parse_destination(dest_str) {
        Ok(v) => v,
        Err(code) => return code.into_response(),
    };
    if dst_repo != auth.repo_id {
        return StatusCode::FORBIDDEN.into_response();
    }
    if dst_path == "/" || dst_path == src_path {
        return StatusCode::FORBIDDEN.into_response();
    }
    // Validate the destination name before any mutation. The cross-directory move
    // is two steps (move, then rename), so an invalid final name used to fail after
    // the source had already left its original path.
    if base::sanitize::validate_filename(basename(&dst_path)).is_err() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    // Moving/copying a directory into its own subtree is invalid.
    if let Some(Some(meta)) =
        cached_entry_metadata(&mut meta_cache, &state.repos, &auth.repo_id, head, src_path).await
        && meta.is_dir
    {
        let prefix = format!("{}/", src_path);
        if dst_path.starts_with(&prefix) {
            return StatusCode::FORBIDDEN.into_response();
        }
    }

    let overwrite = parse_overwrite(headers);

    // Destination parent must exist.
    let dst_parent = parent_path_from(&dst_path);
    match cached_entry_metadata(
        &mut meta_cache,
        &state.repos,
        &auth.repo_id,
        head,
        dst_parent,
    )
    .await
    {
        Some(Some(meta)) if meta.is_dir => {}
        _ => return StatusCode::CONFLICT.into_response(),
    }

    let dst_meta = cached_entry_metadata(
        &mut meta_cache,
        &state.repos,
        &auth.repo_id,
        head,
        &dst_path,
    )
    .await;
    let dst_existed = matches!(dst_meta, Some(Some(_)));
    if dst_existed {
        if !overwrite {
            return StatusCode::PRECONDITION_FAILED.into_response();
        }
        // Remove the target first, else batch_copy/move auto-renames it (Overwrite).
        if let Some(Some(dst)) = dst_meta {
            let obj = if dst.is_dir { "dir" } else { "file" };
            if state
                .dir_service()
                .delete_dirent(&auth.repo_id, obj, &dst_path, &auth.email, auth.user_id)
                .await
                .is_err()
            {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
    }

    let result = if is_move {
        do_move(state, auth, src_path, &dst_path, head).await
    } else {
        do_copy(state, auth, src_path, &dst_path, head).await
    };
    match result {
        Ok(()) => {
            if dst_existed {
                StatusCode::NO_CONTENT.into_response()
            } else {
                StatusCode::CREATED.into_response()
            }
        }
        Err(e) => {
            tracing::warn!("WebDAV MOVE/COPY failed: {e}");
            webdav_status(&e).into_response()
        }
    }
}

async fn do_move(
    state: &Arc<AppState>,
    auth: &WebDavAuth,
    src: &str,
    dst: &str,
    head: &HeadContext,
) -> Result<(), AppError> {
    let src_parent = parent_path_from(src);
    let src_name = basename(src);
    let dst_parent = parent_path_from(dst);
    let dst_name = basename(dst);

    let is_dir = entry_metadata_with_head(&state.repos, &auth.repo_id, head, src)
        .await?
        .map(|m| m.is_dir)
        .unwrap_or(false);

    if src_parent == dst_parent {
        if is_dir {
            state
                .dir_service()
                .rename_dir_entry(&auth.repo_id, src, dst_name, &auth.email, auth.user_id)
                .await?;
        } else {
            state
                .file_service()
                .rename_file(&auth.repo_id, src, dst_name, &auth.email, auth.user_id)
                .await?;
        }
        return Ok(());
    }

    // Move to the destination parent, keeping the name, then rename if needed.
    if is_dir {
        state
            .dir_service()
            .move_dir(&auth.repo_id, src, dst_parent, &auth.email, auth.user_id)
            .await?;
    } else {
        state
            .file_service()
            .move_file(&auth.repo_id, src, dst_parent, &auth.email, auth.user_id)
            .await?;
    }
    if dst_name != src_name {
        let moved_path = join_path(dst_parent, src_name);
        if is_dir {
            state
                .dir_service()
                .rename_dir_entry(
                    &auth.repo_id,
                    &moved_path,
                    dst_name,
                    &auth.email,
                    auth.user_id,
                )
                .await?;
        } else {
            state
                .file_service()
                .rename_file(
                    &auth.repo_id,
                    &moved_path,
                    dst_name,
                    &auth.email,
                    auth.user_id,
                )
                .await?;
        }
    }
    Ok(())
}

async fn do_copy(
    state: &Arc<AppState>,
    auth: &WebDavAuth,
    src: &str,
    dst: &str,
    head: &HeadContext,
) -> Result<(), AppError> {
    let src_parent = parent_path_from(src);
    let src_name = basename(src);
    let dst_parent = parent_path_from(dst);
    let dst_name = basename(dst);

    let names = vec![src_name.to_string()];
    state
        .fileops_service()
        .batch_copy(
            &auth.repo_id,
            src_parent,
            dst_parent,
            &names,
            &auth.email,
            auth.user_id,
        )
        .await?;

    if dst_name != src_name {
        let copied_path = join_path(dst_parent, src_name);
        let is_dir = entry_metadata_with_head(&state.repos, &auth.repo_id, head, &copied_path)
            .await?
            .map(|m| m.is_dir)
            .unwrap_or(false);
        if is_dir {
            state
                .dir_service()
                .rename_dir_entry(
                    &auth.repo_id,
                    &copied_path,
                    dst_name,
                    &auth.email,
                    auth.user_id,
                )
                .await?;
        } else {
            state
                .file_service()
                .rename_file(
                    &auth.repo_id,
                    &copied_path,
                    dst_name,
                    &auth.email,
                    auth.user_id,
                )
                .await?;
        }
    }
    Ok(())
}

fn options_response() -> Response {
    let mut resp = StatusCode::OK.into_response();
    let headers = resp.headers_mut();
    headers.insert(
        HeaderName::from_static("dav"),
        HeaderValue::from_static("1, 2"),
    );
    headers.insert(
        header::ALLOW,
        HeaderValue::from_static(
            "OPTIONS, GET, HEAD, PUT, MKCOL, DELETE, PROPFIND, PROPPATCH, MOVE, COPY, LOCK, UNLOCK",
        ),
    );
    headers.insert(
        HeaderName::from_static("ms-author-via"),
        HeaderValue::from_static("DAV"),
    );
    resp
}

fn proppatch_response() -> Response {
    let xml = build_empty_multistatus();
    (
        StatusCode::MULTI_STATUS,
        [(header::CONTENT_TYPE, "application/xml; charset=\"utf-8\"")],
        xml,
    )
        .into_response()
}

/// No-op LOCK. Always succeeds with a fresh token so Windows/macOS clients
/// can complete their lock handshakes; locks are never enforced.
fn lock_response() -> Response {
    let token = format!("opaquelocktoken:{}", uuid::Uuid::new_v4());
    let body = build_lock_body(&token);
    let mut resp = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/xml; charset=\"utf-8\"")],
        body,
    )
        .into_response();
    if let Ok(v) = HeaderValue::from_str(&format!("<{token}>")) {
        resp.headers_mut()
            .insert(HeaderName::from_static("lock-token"), v);
    }
    resp
}

fn unlock_response() -> Response {
    StatusCode::NO_CONTENT.into_response()
}
