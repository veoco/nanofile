//! Async batch copy/move, and the progress endpoint the desktop client polls.
//!
//! Compatibility surface: the web UI uses the *synchronous* batch endpoints, so the only
//! consumer is the official client and the lifecycle belongs to the task system.

use axum::{
    Json,
    extract::{Query, State},
};
use serde::Deserialize;
use std::sync::Arc;

use crate::AppState;
use crate::handler::{ensure_same_batch_repo, normalize_batch_dir};
use crate::middleware::auth::AuthUser;
use crate::tasks::compat::copy_move_progress;
use crate::tasks::run::Viewer;
use crate::tasks::spec::JobKey;
use base::error::AppError;

pub async fn async_batch_copy_item(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Json(mut body): Json<super::batch::SyncBatchCopyRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    // The task below only carries one repo id, so a cross-repo copy would run
    // against the source library with the destination path and silently copy to
    // the wrong place. Fail closed exactly like the synchronous endpoint.
    ensure_same_batch_repo(&body.src_repo_id, &body.dst_repo_id, "copy")?;

    auth.require_repo_write(&state, &body.src_repo_id).await?;

    crate::handler::sanitize_dirent_list(&mut body.src_dirents)?;
    // The description indexes `src_dirents[0]`, so an empty list must be rejected here
    // rather than panicking inside the handler.
    if body.src_dirents.is_empty() {
        return Err(AppError::BadRequest("no dirents specified".into()));
    }

    let src_dir = normalize_batch_dir(&body.src_parent_dir, "source path")?;
    let dst_dir = normalize_batch_dir(&body.dst_parent_dir, "destination path")?;

    let description = describe("Copy", &body.src_dirents);
    let total = body.src_dirents.len() as u64;
    let task_id = state
        .tasks
        .submit(
            JobKey::Copy,
            Some(auth.user_id),
            serde_json::json!({
                "repo_id": body.src_repo_id,
                "src_dir": src_dir,
                "dst_dir": dst_dir,
                "file_names": body.src_dirents,
                "email": auth.email,
            }),
            description,
            Some(total),
        )
        .await?;

    Ok(Json(serde_json::json!({"task_id": task_id.as_str()})))
}

pub async fn async_batch_move_item(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Json(mut body): Json<super::batch::BatchMoveRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    // SeaDrive sends every cross-library drag here. The task payload carries only
    // `src_repo_id`, so accepting it would move the entries within the source
    // library to `dst_parent_dir` (or fail there) instead of moving them to the
    // destination library. Reject it the same way the synchronous endpoint does.
    ensure_same_batch_repo(&body.src_repo_id, &body.dst_repo_id, "move")?;

    auth.require_repo_write(&state, &body.src_repo_id).await?;

    crate::handler::sanitize_dirent_list(&mut body.src_dirents)?;
    if body.src_dirents.is_empty() {
        return Err(AppError::BadRequest("no dirents specified".into()));
    }

    let src_dir = normalize_batch_dir(&body.src_parent_dir, "source path")?;
    let dst_dir = normalize_batch_dir(&body.dst_parent_dir, "destination path")?;

    let description = describe("Move", &body.src_dirents);
    let total = body.src_dirents.len() as u64;
    let task_id = state
        .tasks
        .submit(
            JobKey::Move,
            Some(auth.user_id),
            serde_json::json!({
                "repo_id": body.src_repo_id,
                "src_dir": src_dir,
                "dst_dir": dst_dir,
                "file_names": body.src_dirents,
                "email": auth.email,
            }),
            description,
            Some(total),
        )
        .await?;

    Ok(Json(serde_json::json!({"task_id": task_id.as_str()})))
}

/// The normalized body of `POST /api/v2.1/copy-move-task/`.
struct CopyMoveRequest {
    src_repo_id: String,
    src_parent_dir: String,
    dst_repo_id: String,
    dst_parent_dir: String,
    dirents: Vec<String>,
    operation: String,
}

/// Accept both request shapes `/api/v2.1/copy-move-task/` has to serve:
///
/// * JSON with `src_dirents: [...]` — seahub's own frontend and this project's web
///   UI use the batch endpoints, but the rich clients also send this list shape;
/// * `application/x-www-form-urlencoded` with the upstream single-item fields
///   `src_dirent_name`, `dirent_type` and `operation` — what the official desktop
///   client's `AsyncCopyAndMoveOneItemRequest` posts (`requests.cpp`). The previous
///   `Json<...>` extractor answered that request with `415`, so desktop single-item
///   copy/move never worked against this server.
fn copy_move_from_value(value: serde_json::Value) -> Result<CopyMoveRequest, AppError> {
    let object = value
        .as_object()
        .ok_or_else(|| AppError::BadRequest("request body must be an object".into()))?;
    let string = |key: &str| object.get(key).and_then(|v| v.as_str()).map(str::to_string);
    let required =
        |key: &str| string(key).ok_or_else(|| AppError::BadRequest(format!("{key} required")));

    let src_repo_id = required("src_repo_id")?;
    let src_parent_dir = required("src_parent_dir")?;
    let dst_repo_id = required("dst_repo_id")?;
    let dst_parent_dir = required("dst_parent_dir")?;

    // The upstream single-item shape names one dirent; the JSON shape names a list.
    let mut dirents: Vec<String> = match object.get("src_dirents") {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string))
            .collect::<Option<Vec<String>>>()
            .ok_or_else(|| AppError::BadRequest("src_dirents must contain only strings".into()))?,
        Some(serde_json::Value::String(single)) => vec![single.clone()],
        Some(_) => {
            return Err(AppError::BadRequest(
                "src_dirents must be an array of names".into(),
            ));
        }
        None => vec![string("src_dirent_name").ok_or_else(|| {
            AppError::BadRequest("src_dirents or src_dirent_name required".into())
        })?],
    };
    crate::handler::sanitize_dirent_list(&mut dirents)?;
    if dirents.is_empty() {
        return Err(AppError::BadRequest("no dirents specified".into()));
    }

    // Upstream validates the type; this server detects file/dir itself, so a
    // provided value is checked for validity and otherwise ignored.
    if let Some(kind) = string("dirent_type") {
        let kind = kind.trim().to_ascii_lowercase();
        if kind != "file" && kind != "dir" {
            return Err(AppError::BadRequest(
                "dirent_type can only be 'file' or 'dir'".into(),
            ));
        }
    }

    Ok(CopyMoveRequest {
        src_repo_id,
        src_parent_dir,
        dst_repo_id,
        dst_parent_dir,
        dirents,
        operation: string("operation").unwrap_or_else(|| "copy".to_string()),
    })
}

pub async fn copy_move_task(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    crate::handler::json_or_form::JsonOrForm(body): crate::handler::json_or_form::JsonOrForm,
) -> Result<Json<serde_json::Value>, AppError> {
    let body = copy_move_from_value(body)?;

    // Like the two batch endpoints: the submitted task has one repo id, so a
    // cross-library request must be rejected instead of running in the source.
    ensure_same_batch_repo(&body.src_repo_id, &body.dst_repo_id, "copy or move")?;

    auth.require_repo_write(&state, &body.src_repo_id).await?;

    let src_dir = normalize_batch_dir(&body.src_parent_dir, "source path")?;
    let dst_dir = normalize_batch_dir(&body.dst_parent_dir, "destination path")?;

    let operation = body.operation.as_str();
    let key = match operation {
        "copy" => JobKey::Copy,
        "move" => JobKey::Move,
        other => {
            return Err(AppError::BadRequest(format!("unknown operation: {other}")));
        }
    };

    let first = body.dirents.first().cloned().unwrap_or_else(|| "?".into());
    let description = format!(
        "{} \"{first}\"",
        if key == JobKey::Copy { "Copy" } else { "Move" }
    );
    let total = body.dirents.len().max(1) as u64;

    let task_id = state
        .tasks
        .submit(
            key,
            Some(auth.user_id),
            serde_json::json!({
                "repo_id": body.src_repo_id,
                "src_dir": src_dir,
                "dst_dir": dst_dir,
                "file_names": body.dirents,
                "email": auth.email,
            }),
            description,
            Some(total),
        )
        .await?;

    Ok(Json(serde_json::json!({"task_id": task_id.as_str()})))
}

#[derive(Deserialize)]
pub struct QueryProgressQuery {
    pub task_id: Option<String>,
}

/// `GET /api/v2.1/query-copy-move-progress/`
pub async fn query_copy_move_progress(
    auth: AuthUser,
    State(state): State<Arc<AppState>>,
    Query(query): Query<QueryProgressQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let task_id = query.task_id.unwrap_or_default();
    // Only the owner may read a task: its description carries file names and its failure
    // text can carry paths. Missing, expired and foreign tasks look identical, so the
    // response cannot probe which ids exist.
    let run = state
        .tasks
        .store()
        .get_for(
            &crate::tasks::run::RunId::from_client(task_id),
            Viewer::user(auth.user_id),
        )
        .ok_or_else(|| AppError::NotFound("task not found or expired".into()))?;

    Ok(Json(copy_move_progress(&run)))
}

fn describe(verb: &str, names: &[String]) -> String {
    match names {
        [only] => format!("{verb} \"{only}\""),
        [first, rest @ ..] => format!("{verb} \"{first}\" and {} more items", rest.len()),
        [] => format!("{verb} 0 items"),
    }
}
