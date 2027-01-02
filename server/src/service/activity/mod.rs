//! Activity and notification services.
//!
//! # Activity feed policy
//!
//! Activities are a **live library feed, not a compliance audit log**. The
//! `/activities/` page and `/api/v2.1/activities/` show the same events: the
//! libraries a user owns or belongs to (including the user's own operations in
//! libraries they have since left), newest first.
//!
//! * **Public libraries are not included.** A library marked `public` is
//!   readable by every active account, but its activity is not broadcast into
//!   every account's feed; only owners and members see it.
//! * **Deletion cascades.** Deleting a library removes its activities, and
//!   deleting a user removes that user's activities from every library's feed.
//!   That is deliberate for a live feed — there is no retained actor snapshot.
//!   Deployments that need an auditable history need a separate, immutable audit
//!   design; this feed must not be treated as one.
//! * **Retention is bounded.** Activities older than
//!   [`ACTIVITY_RETENTION_DAYS`] are pruned by `ExpiredDataCleanup`; detail rows
//!   in `activity_items` follow by foreign-key cascade.

use std::collections::{HashMap, HashSet};

use crate::repository::Repositories;
use base::error::AppError;
use infra::common::util::timestamp_rfc3339;
use infra::entity::{activity, activity_item};

/// Largest page size the activity list accepts. The endpoint's own Web UI asks for 25; the ceiling
/// exists so one authenticated request cannot ask the database for the entire activity table.
pub const MAX_ACTIVITY_PER_PAGE: u32 = 100;

/// How long an activity row is kept before `ExpiredDataCleanup` prunes it.
/// Activity is recent history for the feed; it is not an archive or an audit log.
pub const ACTIVITY_RETENTION_DAYS: i64 = 90;

/// Delete activity rows older than [`ACTIVITY_RETENTION_DAYS`] relative to `now`,
/// returning how many summaries were removed. The cleanup task calls this once
/// per pass; older detail rows cascade with their summary.
pub async fn prune_activities(repos: &Repositories, now: i64) -> Result<u64, AppError> {
    let cutoff = now.saturating_sub(ACTIVITY_RETENTION_DAYS.saturating_mul(86_400));
    repos.activity.delete_older_than(cutoff).await
}

/// Detail rows returned per activity. The summary's `item_count` remains exact
/// for larger operations, matching seafevents' 200-item detail cap.
pub const ACTIVITY_DETAIL_LIMIT: usize = 200;

/// Hydrated view of one activity summary: the detail objects and count that the
/// seahub-compatible API and the Web UI render. New rows read `activity_items`;
/// rows written before the split (item_count = 0) fall back to `detail` JSON.
///
/// Upgrade compatibility: those rows were written up to 0.1.22; see
/// `docs/dev/upgrade-compatibility.md`.
pub struct ActivityDisplay {
    pub detail_value: serde_json::Value,
    pub details: serde_json::Value,
    pub count: usize,
    pub repo_name: String,
    pub old_repo_name: Option<String>,
    pub merged: bool,
    pub merge_kept: bool,
}

fn detail_repo_name(detail: &serde_json::Value) -> String {
    match detail {
        serde_json::Value::Object(obj) => obj
            .get("repo_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        serde_json::Value::Array(arr) => arr
            .first()
            .and_then(|d| d.get("repo_name"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

fn detail_old_repo_name(detail: &serde_json::Value) -> Option<String> {
    let value = match detail {
        serde_json::Value::Object(obj) => obj.get("old_repo_name"),
        serde_json::Value::Array(arr) => arr.first().and_then(|d| d.get("old_repo_name")),
        _ => None,
    };
    value.and_then(|v| v.as_str()).map(str::to_string)
}

fn detail_flag(detail: &serde_json::Value, key: &str) -> bool {
    match detail {
        serde_json::Value::Object(obj) => obj.get(key).and_then(|v| v.as_bool()).unwrap_or(false),
        serde_json::Value::Array(arr) => arr
            .iter()
            .any(|d| d.get(key).and_then(|v| v.as_bool()).unwrap_or(false)),
        _ => false,
    }
}

/// Load `activity_items` for a page and shape each summary for the API/UI.
pub async fn load_activity_displays(
    repos: &Repositories,
    activities: &[activity::Model],
    detail_limit: usize,
) -> Result<HashMap<i32, ActivityDisplay>, AppError> {
    // Rows written before the split carry no item rows; skip their lookups.
    let ids: Vec<i32> = activities
        .iter()
        .filter(|a| a.item_count > 0)
        .map(|a| a.id)
        .collect();
    let items = repos
        .activity
        .find_items_by_activity_ids(&ids, detail_limit as u64)
        .await?;
    let mut by_activity: HashMap<i32, Vec<activity_item::Model>> = HashMap::new();
    for item in items {
        by_activity.entry(item.activity_id).or_default().push(item);
    }

    let mut out = HashMap::with_capacity(activities.len());
    for a in activities {
        let detail_value: serde_json::Value = serde_json::from_str(&a.detail).unwrap_or_default();
        let repo_name = detail_repo_name(&detail_value);
        let old_repo_name = detail_old_repo_name(&detail_value);
        let items = by_activity.get(&a.id);

        let (details, count, merged, merge_kept) = if a.item_count > 0 || items.is_some() {
            let count = if a.item_count > 0 {
                a.item_count as usize
            } else {
                items.map_or(0, Vec::len)
            };
            let details: Vec<serde_json::Value> = items
                .into_iter()
                .flatten()
                .take(detail_limit)
                .map(|item| {
                    let mut entry = serde_json::json!({ "path": item.path });
                    if let Some(old_path) = &item.old_path {
                        entry["old_path"] = serde_json::json!(old_path);
                    }
                    if let Some(size) = item.size {
                        entry["size"] = serde_json::json!(size);
                    }
                    if let Some(obj_id) = &item.obj_id {
                        entry["obj_id"] = serde_json::json!(obj_id);
                    }
                    if !repo_name.is_empty() {
                        entry["repo_name"] = serde_json::json!(repo_name);
                    }
                    if item.merge {
                        entry["merge"] = serde_json::json!(true);
                    }
                    if item.merge_kept {
                        entry["merge_kept"] = serde_json::json!(true);
                    }
                    entry
                })
                .collect();
            let merged = detail_flag(&detail_value, "merge")
                || items.into_iter().flatten().any(|item| item.merge);
            let merge_kept = detail_flag(&detail_value, "merge_kept")
                || items.into_iter().flatten().any(|item| item.merge_kept);
            (serde_json::Value::Array(details), count, merged, merge_kept)
        } else {
            match &detail_value {
                serde_json::Value::Array(arr) => (
                    detail_value.clone(),
                    arr.len(),
                    detail_flag(&detail_value, "merge"),
                    detail_flag(&detail_value, "merge_kept"),
                ),
                serde_json::Value::Object(_) => (
                    serde_json::json!([detail_value]),
                    1,
                    detail_flag(&detail_value, "merge"),
                    detail_flag(&detail_value, "merge_kept"),
                ),
                _ => (serde_json::json!([]), 0, false, false),
            }
        };

        out.insert(
            a.id,
            ActivityDisplay {
                detail_value,
                details,
                count,
                repo_name,
                old_repo_name,
                merged,
                merge_kept,
            },
        );
    }
    Ok(out)
}

/// One row of the Web UI activity page: the event summary, its hydrated detail
/// rows, and the library/author names the page shows next to the operation
/// label. Everything is a view DTO; the page keeps labels, avatars and layout.
pub struct ActivityPageItem {
    pub op_type: String,
    pub obj_type: String,
    pub repo_id: String,
    /// Current library name; empty once the library row is gone.
    pub repo_name: String,
    pub path: String,
    pub old_path: Option<String>,
    /// Unix seconds of the event.
    pub created_at: i64,
    pub author_name: String,
    pub author_email: String,
    /// Detail rows (batch item paths and their metadata) and the exact item
    /// count of the operation.
    pub details: serde_json::Value,
    pub count: usize,
    pub old_repo_name: Option<String>,
    pub merged: bool,
    pub merge_kept: bool,
}

/// One page of the Web UI activity feed, scoped exactly like the
/// `/api/v2.1/activities/` endpoint: every library the user owns or belongs to,
/// plus the user's own history in libraries they have since left.
pub struct ActivityPage {
    pub items: Vec<ActivityPageItem>,
    pub total: u64,
    pub page: u32,
    pub per_page: u32,
    pub has_previous: bool,
    pub has_next: bool,
}

/// Libraries the user may read: owned plus member libraries. Public libraries are
/// deliberately not included — the feed is scoped to libraries the account owns or
/// belongs to, just like the activity API.
async fn readable_repo_ids(repos: &Repositories, user_id: i32) -> Result<Vec<String>, AppError> {
    let mut repo_ids: Vec<String> = repos
        .repo
        .find_by_owner_id(user_id)
        .await?
        .into_iter()
        .map(|r| r.id)
        .collect();
    for m in &repos.member.find_by_user_id(user_id).await? {
        if !repo_ids.contains(&m.repo_id) {
            repo_ids.push(m.repo_id.clone());
        }
    }
    Ok(repo_ids)
}

/// Load one page of the activity feed visible to a signed-in Web user.
///
/// This uses the same visibility rules as [`ActivityService::get_activities`]:
/// activities in libraries the user owns or is a member of (filtered by the
/// optional library and operator filters), plus the user's own operations in
/// libraries they no longer belong to. The Web page and the API therefore show
/// the same set of events for the same account.
pub async fn load_activity_page(
    repos: &Repositories,
    user_id: i32,
    page: u32,
    per_page: u32,
    repo_id: Option<&str>,
    op_user: Option<&str>,
    detail_limit: usize,
) -> Result<ActivityPage, AppError> {
    let page = page.clamp(1, MAX_ACTIVITY_PAGE);
    let per_page = per_page.clamp(1, MAX_ACTIVITY_PER_PAGE);
    let offset = u64::from(page - 1) * u64::from(per_page);

    let repo_ids = readable_repo_ids(repos, user_id).await?;
    // An email that matches no user yields an empty page, as in the API.
    let op_user_id = match op_user {
        Some(email) => match repos.user.find_by_email(email).await? {
            Some(u) => Some(u.id),
            None => {
                return Ok(ActivityPage {
                    items: Vec::new(),
                    total: 0,
                    page,
                    per_page,
                    has_previous: page > 1,
                    has_next: false,
                });
            }
        },
        None => None,
    };

    let activities = repos
        .activity
        .find_by_repo_ids_filtered(
            repo_ids.clone(),
            op_user_id,
            repo_id,
            offset,
            u64::from(per_page),
            Some(user_id),
        )
        .await?;
    let total = repos
        .activity
        .count_by_repo_ids_filtered(repo_ids, op_user_id, repo_id, Some(user_id))
        .await?;
    let items = hydrate_activity_page(repos, &activities, detail_limit).await?;
    let has_next = offset + (activities.len() as u64) < total;
    Ok(ActivityPage {
        items,
        total,
        page,
        per_page,
        has_previous: page > 1,
        has_next,
    })
}

/// Resolve library and author names for a page of summaries in two batch queries
/// instead of one lookup per row; `detail_limit` caps the detail names kept per
/// activity.
async fn hydrate_activity_page(
    repos: &Repositories,
    activities: &[activity::Model],
    detail_limit: usize,
) -> Result<Vec<ActivityPageItem>, AppError> {
    let displays = load_activity_displays(repos, activities, detail_limit).await?;

    // Events repeat libraries and authors; look each distinct id up once.
    let mut seen_repos = HashSet::new();
    let repo_ids: Vec<String> = activities
        .iter()
        .filter(|a| seen_repos.insert(a.repo_id.clone()))
        .map(|a| a.repo_id.clone())
        .collect();
    let mut seen_users = HashSet::new();
    let user_ids: Vec<i32> = activities
        .iter()
        .filter(|a| seen_users.insert(a.user_id))
        .map(|a| a.user_id)
        .collect();
    let repo_names: HashMap<String, String> = repos
        .repo
        .find_by_ids(&repo_ids)
        .await?
        .into_iter()
        .map(|r| (r.id, r.name))
        .collect();
    let authors: HashMap<i32, (String, String)> = repos
        .user
        .find_by_ids(&user_ids)
        .await?
        .into_iter()
        .map(|u| (u.id, (u.nickname(), u.email)))
        .collect();

    let mut rows = Vec::with_capacity(activities.len());
    for a in activities {
        let Some(display) = displays.get(&a.id) else {
            continue;
        };
        let repo_name = repo_names.get(&a.repo_id).cloned().unwrap_or_default();
        let (author_name, author_email) = authors.get(&a.user_id).cloned().unwrap_or_default();
        rows.push(ActivityPageItem {
            op_type: a.op_type.clone(),
            obj_type: a.obj_type.clone(),
            repo_id: a.repo_id.clone(),
            repo_name,
            path: a.path.clone(),
            old_path: a.old_path.clone(),
            created_at: a.created_at,
            author_name,
            author_email,
            details: display.details.clone(),
            count: display.count,
            old_repo_name: display.old_repo_name.clone(),
            merged: display.merged,
            merge_kept: display.merge_kept,
        });
    }
    Ok(rows)
}

pub const MAX_ACTIVITY_PAGE: u32 = 10_000;

pub struct ActivityService;

impl ActivityService {
    /// `base_url` is the site origin (`scheme://host[:port]`) used to build the absolute `avatar_url`
    /// (matching seahub's `api_avatar_url`).
    pub async fn get_activities(
        repos: &Repositories,
        base_url: &str,
        user_id: i32,
        page: u32,
        per_page: u32,
        repo_id: Option<&str>,
        op_user: Option<&str>,
        repo_scope: &crate::domain::permission::RepoScope,
    ) -> Result<serde_json::Value, AppError> {
        // Clamp defensively: `per_page` becomes the SQL LIMIT, so an unbounded
        // value pulls the whole filtered table into memory.
        let page = page.clamp(1, MAX_ACTIVITY_PAGE);
        let per_page = per_page.clamp(1, MAX_ACTIVITY_PER_PAGE);
        let offset = u64::from(page - 1) * u64::from(per_page);

        // Shared with the Web feed so the two surfaces cannot drift apart.
        let mut repo_ids = readable_repo_ids(repos, user_id).await?;
        // A key bound to specific libraries must not learn about the others
        // through the activity feed.
        repo_ids.retain(|id| repo_scope.allows_read(id));

        // The repository's second branch also returns the caller's own activity
        // in repositories outside `repo_ids`; that is useful for a session (its
        // own history survives leaving a library) but would cross a bound key's
        // library scope. Suppress it for any restricted scope.
        let restricted = !repo_scope.is_unrestricted();
        if restricted && repo_ids.is_empty() {
            return Ok(serde_json::json!({"events": [], "total_count": 0}));
        }
        let direct_user_id = if restricted { None } else { Some(user_id) };

        // An email that matches no user yields an empty page.
        let op_user_id = match op_user {
            Some(email) => match repos.user.find_by_email(email).await? {
                Some(u) => Some(u.id),
                None => {
                    return Ok(serde_json::json!({"events": [], "total_count": 0}));
                }
            },
            None => None,
        };

        let activities = repos
            .activity
            .find_by_repo_ids_filtered(
                repo_ids.clone(),
                op_user_id,
                repo_id,
                offset,
                per_page as u64,
                direct_user_id,
            )
            .await?;

        // Also fetch total count (separate query to avoid counting paginated results).
        let total = repos
            .activity
            .count_by_repo_ids_filtered(repo_ids, op_user_id, repo_id, direct_user_id)
            .await?;

        // Batch-fetch the distinct users referenced by this page (avoid N+1).
        let ids: Vec<i32> = activities.iter().map(|a| a.user_id).collect();
        let users_by_id: std::collections::HashMap<i32, (String, String)> = repos
            .user
            .find_by_ids(&ids)
            .await?
            .into_iter()
            .map(|u| (u.id, (u.nickname(), u.email)))
            .collect();

        let displays = load_activity_displays(repos, &activities, ACTIVITY_DETAIL_LIMIT).await?;

        let mut items: Vec<serde_json::Value> = Vec::new();
        for a in &activities {
            let Some(display) = displays.get(&a.id) else {
                continue;
            };

            let (user_name, user_email) = users_by_id.get(&a.user_id).cloned().unwrap_or_default();

            // Absolute avatar URL (seahub's `api_avatar_url`; the Android client loads this field
            // directly with Glide). When the author no longer exists (empty email), a placeholder
            // keeps the URL well-formed; the avatar route then serves the default.
            let avatar_url = format!(
                "{}{}",
                base_url,
                crate::service::user::primary_avatar_url(
                    if user_email.is_empty() {
                        "deleted"
                    } else {
                        &user_email
                    },
                    256
                )
            );

            let details = display.details.clone();
            let count = display.count;
            let old_repo_name = display.old_repo_name.clone();
            // repo_name from detail, set at event time by log_activity, so it reflects the name when
            // the activity occurred.
            let repo_name = display.repo_name.clone();
            let detail_value = &display.detail_value;

            // name is the basename of path. Official seahub: repo events always have path="/", so
            // name="". Exception: nanofile's own repo-rename events (no seahub equivalent) keep the
            // new repo name so the Android client renders "old_name => name" correctly.
            let name = if a.obj_type == "repo" {
                if a.op_type == "rename" {
                    repo_name.clone()
                } else {
                    String::new()
                }
            } else {
                a.path
                    .rsplit_once('/')
                    .map(|(_, n)| n.to_string())
                    .unwrap_or_default()
            };

            // old_name = basename of old_path. Rename events recorded by older builds carry a null
            // old_path; fall back to old_repo_name so the Android client (which renders rename as
            // "old_name => name") never receives a null old_name.
            let old_name = a
                .old_path
                .as_deref()
                .and_then(|p| p.rsplit_once('/').map(|(_, n)| n.to_string()))
                .or_else(|| {
                    if a.obj_type == "repo" && a.op_type == "rename" {
                        old_repo_name.clone()
                    } else {
                        None
                    }
                });

            // Official seahub conditionally emits old_path (move/rename), old_name (rename) and
            // old_repo_name (rename+repo). We emit them on every event because seadroid renders
            // renames as "old_name => name" and NPEs on a missing old_name (an official client-side
            // bug). Aligning would break the Android client; revisit in a future major version.
            let mut ev = serde_json::json!({
                "id": a.id,
                "op_type": a.op_type,
                "obj_type": a.obj_type,
                "repo_id": a.repo_id,
                "repo_name": repo_name,
                "path": a.path,
                "old_path": a.old_path,
                "commit_id": a.commit_id,
                "name": name,
                "old_name": old_name,
                "author_email": user_email,
                "author_name": user_name,
                "author_contact_email": user_email,
                // nanofile has no login_id/profile concept; official seahub returns "" when the
                // author has none.
                "login_id": "",
                "avatar_url": avatar_url,
                "user_name": user_name,
                "user_email": user_email,
                "details": details,
                "count": count,
                "old_repo_name": old_repo_name,
                "time": timestamp_rfc3339(a.created_at),
            });

            // Official seahub emits a top-level days field only for clean-up-trash events.
            if a.op_type == "clean-up-trash"
                && let Some(days) = detail_value.get("days").and_then(|v| v.as_i64())
            {
                ev["days"] = serde_json::json!(days);
            }

            items.push(ev);
        }

        Ok(serde_json::json!({"events": items, "total_count": total}))
    }
}

pub fn get_unseen_messages() -> i32 {
    0
}
