use crate::common;

use common::TestFixture;
use common::create_test_user;
use common::sync_commit;
use reqwest::Method;
use sea_orm::ActiveModelTrait;
use sea_orm::ColumnTrait;
use sea_orm::ConnectionTrait;
use sea_orm::DatabaseBackend;
use sea_orm::EntityTrait;
use sea_orm::PaginatorTrait;
use sea_orm::QueryFilter;
use sea_orm::Set;
use sea_orm::Statement;
use serde_json::Value;

async fn upload_file(f: &TestFixture, name: &str) {
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", name, b"content")
        .await;
    assert_eq!(resp.status(), 200, "upload failed: {:?}", resp.text().await);
}

async fn create_dir(f: &TestFixture, path: &str) {
    let resp = f.client.create_dir(&f.api_token, &f.repo_id, path).await;
    // seahub answers 201 Created for mkdir.
    assert_eq!(resp.status(), 201, "mkdir failed: {:?}", resp.text().await);
}

async fn create_file(f: &TestFixture, path: &str) {
    let resp = f
        .client
        .post_json(
            &format!("/api/v2.1/repos/{}/file/", f.repo_id),
            Some(&f.api_token),
            &serde_json::json!({"p": path}),
        )
        .await;
    assert_eq!(
        resp.status(),
        200,
        "create_file failed: {:?}",
        resp.text().await
    );
}

async fn get_activities(f: &TestFixture, page: u32, per_page: u32) -> (Vec<Value>, usize) {
    let resp = f
        .client
        .get(
            &format!("/api/v2.1/activities/?page={}&per_page={}", page, per_page),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let events = body["events"].as_array().unwrap().clone();
    let total = body["total_count"].as_u64().unwrap_or(0) as usize;
    (events, total)
}

fn find_event<'a>(events: &'a [Value], op_type: &str) -> Option<&'a Value> {
    events.iter().find(|ev| ev["op_type"] == op_type)
}

async fn create_second_user(f: &TestFixture) -> (i32, String) {
    let db = &*f.server.db;
    let uid = create_test_user(db, "user2@test.com", "password2").await;
    let resp = f.client.login("user2@test.com", "password2").await;
    assert_eq!(resp.status(), 200);
    let tv: Value = resp.json().await.unwrap();
    (uid, tv["token"].as_str().unwrap().to_string())
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn dav_url(base: &str, repo_id: &str, path: &str) -> String {
    format!("{base}/dav/{repo_id}{path}")
}

async fn gen_webdav_key(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    repo_id: &str,
) -> String {
    // WebDAV keys are unified API keys carrying `webdav.*` and bound to one
    // library.
    let resp = client
        .post(format!("{base}/api/keys/"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "name": "test-key",
            "capabilities": ["webdav.read", "webdav.write"],
            "repo_permissions": [{ "repo_id": repo_id, "permission": "rw" }],
            "never": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "generate webdav key failed");
    let body: Value = resp.json().await.unwrap();
    body["key"].as_str().unwrap().to_string()
}

async fn webdav_put(
    client: &reqwest::Client,
    base: &str,
    repo_id: &str,
    path: &str,
    email: &str,
    key: &str,
    data: &[u8],
) -> reqwest::Response {
    let m = Method::from_bytes(b"PUT").unwrap();
    client
        .request(m, dav_url(base, repo_id, path))
        .basic_auth(email, Some(key))
        .body(data.to_vec())
        .send()
        .await
        .unwrap()
}

/// Initial fixture creation produces exactly one event: repo creation.
#[tokio::test]
async fn test_activities_initial_state() {
    let f = TestFixture::new().await;
    let (events, total) = get_activities(&f, 1, 10).await;
    assert_eq!(total, 1, "expected 1 event (repo create), got {total}");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["op_type"], "create");
    assert_eq!(events[0]["obj_type"], "repo");
}

#[tokio::test]
async fn test_activity_after_file_create() {
    let f = TestFixture::new().await;
    create_file(&f, "/created.txt").await;

    let (events, _) = get_activities(&f, 1, 10).await;
    assert_eq!(events.len(), 2, "expected 2 events (repo + file create)");
    let ev = events
        .iter()
        .find(|e| e["obj_type"] == "file")
        .expect("file create event should exist");
    assert_eq!(ev["op_type"], "create");
    assert_eq!(ev["obj_type"], "file");
    assert_eq!(ev["name"], "created.txt");
    assert_eq!(ev["author_email"], f.email);
    assert!(
        ev["time"].as_str().unwrap_or("").contains('T'),
        "time should be ISO 8601"
    );
    assert!(
        !ev["commit_id"].as_str().unwrap_or("").is_empty(),
        "commit_id should not be empty"
    );
}

#[tokio::test]
async fn test_activity_after_file_upload() {
    let f = TestFixture::new().await;
    upload_file(&f, "uploaded.txt").await;

    let (events, _) = get_activities(&f, 1, 10).await;
    assert_eq!(
        events.len(),
        2,
        "expected 2 events (repo + upload), got: {events:?}"
    );
}

#[tokio::test]
async fn test_activity_after_file_rename() {
    let f = TestFixture::new().await;
    create_file(&f, "/old_name.txt").await;

    let resp = f
        .client
        .rename_file(&f.api_token, &f.repo_id, "/old_name.txt", "new_name.txt")
        .await;
    assert_eq!(resp.status(), 200, "rename failed: {:?}", resp.text().await);

    let (events, _) = get_activities(&f, 1, 10).await;
    assert_eq!(
        events.len(),
        3,
        "expected 3 events (repo + create + rename), got: {events:?}"
    );

    let rename_ev = find_event(&events, "rename").expect("rename event should exist");
    assert_eq!(rename_ev["path"], "/new_name.txt");
    assert_eq!(rename_ev["old_path"], "/old_name.txt");
    assert_eq!(rename_ev["name"], "new_name.txt");
}

#[tokio::test]
async fn test_activity_after_file_move() {
    let f = TestFixture::new().await;
    create_dir(&f, "/dest").await;
    create_file(&f, "/moveme.txt").await;

    let resp = f
        .client
        .move_file(&f.api_token, &f.repo_id, "/moveme.txt", &f.repo_id, "/dest")
        .await;
    assert_eq!(resp.status(), 200, "move failed: {:?}", resp.text().await);

    let (events, _) = get_activities(&f, 1, 10).await;
    assert_eq!(
        events.len(),
        4,
        "expected 4 events (repo + mkdir + create + move), got: {events:?}"
    );

    let move_ev = find_event(&events, "move").expect("move event should exist");
    assert_eq!(move_ev["path"], "/dest/moveme.txt");
    assert_eq!(move_ev["old_path"], "/moveme.txt");
}

#[tokio::test]
async fn test_activity_after_file_delete() {
    let f = TestFixture::new().await;
    create_file(&f, "/deleteme.txt").await;

    let resp = f
        .client
        .delete(
            &format!("/api/v2.1/repos/{}/file/?p=/deleteme.txt", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200, "delete failed: {:?}", resp.text().await);

    let (events, _) = get_activities(&f, 1, 10).await;
    assert_eq!(
        events.len(),
        3,
        "expected 3 events (repo + create + delete)"
    );

    let delete_ev = find_event(&events, "delete").expect("delete event should exist");
    assert_eq!(delete_ev["obj_type"], "file");
    assert_eq!(delete_ev["path"], "/deleteme.txt");
}

#[tokio::test]
async fn test_activity_after_dir_create() {
    let f = TestFixture::new().await;
    create_dir(&f, "/newfolder").await;

    let (events, _) = get_activities(&f, 1, 10).await;
    assert_eq!(
        events.len(),
        2,
        "expected 2 events (repo + mkdir), got: {events:?}"
    );
    // Use find_event because repo-create and dir-create may share the same
    // second-precision timestamp, making ordering non-deterministic.
    let dir_ev = events
        .iter()
        .find(|e| e["obj_type"] == "dir")
        .expect("dir create event should exist");
    assert_eq!(dir_ev["op_type"], "create");
    assert_eq!(dir_ev["obj_type"], "dir");
}

#[tokio::test]
async fn test_activity_after_dir_delete() {
    let f = TestFixture::new().await;
    create_dir(&f, "/killdir").await;

    let resp = f
        .client
        .delete(
            &format!("/api/v2.1/repos/{}/dir/?p=/killdir", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(
        resp.status(),
        200,
        "delete dir failed: {:?}",
        resp.text().await
    );

    let (events, _) = get_activities(&f, 1, 10).await;
    assert_eq!(events.len(), 3, "expected 3 events (repo + mkdir + delete)");

    let delete_ev = find_event(&events, "delete").expect("delete event should exist");
    assert_eq!(delete_ev["obj_type"], "dir");
}

#[tokio::test]
async fn test_activity_after_dir_rename() {
    let f = TestFixture::new().await;
    create_dir(&f, "/olddirname").await;

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/dir/?p=/olddirname", f.repo_id),
            Some(&f.api_token),
            &[("operation", "rename"), ("newname", "newdirname")],
        )
        .await;
    assert_eq!(
        resp.status(),
        200,
        "rename dir failed: {:?}",
        resp.text().await
    );

    let (events, _) = get_activities(&f, 1, 10).await;
    assert_eq!(events.len(), 3, "expected 3 events (repo + mkdir + rename)");

    let rename_ev = find_event(&events, "rename").expect("rename event should exist");
    assert_eq!(rename_ev["obj_type"], "dir");
    assert_eq!(rename_ev["path"], "/newdirname");
    assert_eq!(rename_ev["old_path"], "/olddirname");
}

#[tokio::test]
async fn test_activity_after_dir_move() {
    let f = TestFixture::new().await;
    create_dir(&f, "/sourcedir").await;
    create_dir(&f, "/target").await;

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/fileops/move/?p=/", f.repo_id),
            Some(&f.api_token),
            &[
                ("file_names", "sourcedir"),
                ("dst_repo", f.repo_id.as_str()),
                ("dst_dir", "/target"),
            ],
        )
        .await;
    assert_eq!(
        resp.status(),
        200,
        "move dir failed: {:?}",
        resp.text().await
    );

    let (events, _) = get_activities(&f, 1, 10).await;
    assert_eq!(
        events.len(),
        3,
        "expected 3 events (repo + 2 mkdir aggregated into batch_create + move)"
    );

    let move_ev = find_event(&events, "move").expect("move event should exist");
    assert_eq!(move_ev["obj_type"], "dir");
    assert_eq!(move_ev["path"], "/target/sourcedir");
    assert_eq!(move_ev["old_path"], "/sourcedir");
}

#[tokio::test]
async fn test_activity_pagination() {
    let f = TestFixture::new().await;

    // Create 5 files. Order within the same second is undefined,
    // but pagination should still work correctly.
    for i in 1..=5 {
        create_file(&f, &format!("/file{i}.txt")).await;
    }

    // 5 file creates → aggregated into 1 batch_create event.
    // Total = repo(1) + batch_create(1) = 2
    let (events, total) = get_activities(&f, 1, 2).await;
    assert_eq!(events.len(), 2, "expected 2 events on page 1");
    assert_eq!(total, 2, "expected total=2 (repo + batch_create)");

    let (events_page3, _) = get_activities(&f, 3, 2).await;
    assert_eq!(
        events_page3.len(),
        0,
        "expected 0 events on page 3 (only 2 total)"
    );
}

#[tokio::test]
async fn test_activity_repo_id_filter() {
    let f = TestFixture::new().await;

    create_file(&f, "/repo1-file.txt").await;

    let resp = f.client.create_repo(&f.api_token, "second-repo").await;
    assert!(
        resp.status().is_success(),
        "create repo failed: {:?}",
        resp.text().await
    );
    let body: Value = resp.json().await.unwrap();
    let repo2_id = body["repo_id"].as_str().unwrap_or("").to_string();

    let resp = f
        .client
        .post_json(
            &format!("/api/v2.1/repos/{}/file/", repo2_id),
            Some(&f.api_token),
            &serde_json::json!({"p": "/repo2-file.txt"}),
        )
        .await;
    assert_eq!(resp.status(), 200);

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/activities/?repo_id={}", repo2_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let events = body["events"].as_array().unwrap();
    assert_eq!(
        events.len(),
        2,
        "expected 2 events for repo2 (repo create + file create)"
    );
    assert_eq!(events[0]["repo_id"], repo2_id);
}

#[tokio::test]
async fn test_activity_unauthorized() {
    let f = TestFixture::new().await;
    let resp = f.client.get("/api/v2.1/activities/", None).await;
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn test_activity_response_fields() {
    let f = TestFixture::new().await;
    create_file(&f, "/fields-test.txt").await;

    let (events, _) = get_activities(&f, 1, 10).await;
    let ev = events
        .iter()
        .find(|e| e["op_type"] == "create" && e["obj_type"] == "file")
        .expect("file create event should exist");

    assert_eq!(ev["op_type"], "create");
    assert_eq!(ev["repo_id"], f.repo_id);
    assert!(!ev["repo_name"].as_str().unwrap_or("").is_empty());
    assert!(!ev["commit_id"].as_str().unwrap_or("").is_empty());
    assert_eq!(ev["path"], "/fields-test.txt");
    assert_eq!(ev["name"], "fields-test.txt");
    assert_eq!(ev["author_email"], f.email);
    assert_eq!(ev["author_name"], f.email.split('@').next().unwrap_or(""));
    assert_eq!(ev["author_contact_email"], f.email);
    assert_eq!(
        ev["login_id"], "",
        "login_id should be an empty string (no profile/login_id concept)"
    );
    // avatar_url must be an absolute URL (Android loads it directly with Glide).
    let avatar_url = ev["avatar_url"].as_str().unwrap_or("");
    assert!(
        avatar_url.starts_with("http://") || avatar_url.starts_with("https://"),
        "avatar_url should be absolute, got: {avatar_url}"
    );
    assert!(ev["time"].as_str().unwrap_or("").contains('T'));
    let details = ev["details"].as_array().unwrap();
    assert_eq!(details.len(), 1, "details should have 1 item");
    assert_eq!(details[0]["path"], "/fields-test.txt");
    assert!(
        details[0]["repo_name"]
            .as_str()
            .unwrap_or("")
            .contains("test-repo")
    );
    assert_eq!(ev["count"], 1);
}

/// A rename through the sync protocol (`PUT /commit/HEAD`) must produce exactly one
/// activity record — the rename — not a rename plus a delete; seafevents' CommitDiffer
/// folds the delete into the rename, and this is the path that regressed.
#[tokio::test]
async fn test_sync_rename_activity_has_no_delete() {
    let f = TestFixture::new().await;

    let c1 = sync_commit(
        &f.client,
        &f.sync_token,
        &f.repo_id,
        &[("old.txt", b"rename me", 0o100644)],
        &[],
        None,
    )
    .await;
    let c2 = sync_commit(
        &f.client,
        &f.sync_token,
        &f.repo_id,
        &[("old.txt", b"rename me", 0o100644)],
        &[],
        Some(&c1),
    )
    .await;
    let c3 = sync_commit(
        &f.client,
        &f.sync_token,
        &f.repo_id,
        &[("new.txt", b"rename me", 0o100644)],
        &[],
        Some(&c2),
    )
    .await;

    let (events, _) = get_activities(&f, 1, 20).await;
    let file_events: Vec<&Value> = events
        .iter()
        .filter(|e| e["obj_type"] == "file" && e["commit_id"].as_str() == Some(&c3))
        .collect();
    assert_eq!(
        file_events.len(),
        1,
        "a sync rename must record exactly one activity, got: {file_events:?}"
    );
    assert_eq!(file_events[0]["op_type"], "rename");
    assert_eq!(file_events[0]["path"], "/new.txt");
    assert_eq!(file_events[0]["old_path"], "/old.txt");

    assert!(
        events
            .iter()
            .all(|e| e["op_type"] != "delete" && e["op_type"] != "batch_delete"),
        "rename must not leave a delete record behind: {events:?}"
    );
}

/// A sync commit is the operation boundary: all file creates from one commit
/// become one `batch_create` summary, and a second commit does not merge into
/// the first just because it arrived within five minutes.
#[tokio::test]
async fn test_sync_commit_groups_creates_into_one_batch() {
    let f = TestFixture::new().await;

    let c1 = sync_commit(
        &f.client,
        &f.sync_token,
        &f.repo_id,
        &[
            ("a.txt", b"a", 0o100644),
            ("b.txt", b"b", 0o100644),
            ("c.txt", b"c", 0o100644),
        ],
        &[],
        None,
    )
    .await;
    let c2 = sync_commit(
        &f.client,
        &f.sync_token,
        &f.repo_id,
        &[("d.txt", b"d", 0o100644), ("e.txt", b"e", 0o100644)],
        &[],
        Some(&c1),
    )
    .await;

    let (events, _) = get_activities(&f, 1, 25).await;
    let first = events
        .iter()
        .find(|e| {
            e["commit_id"].as_str() == Some(c1.as_str())
                && e["obj_type"] == "file"
                && e["op_type"] == "batch_create"
        })
        .unwrap_or_else(|| panic!("first commit's file group missing: {events:?}"));
    assert_eq!(first["count"], 3);
    let mut paths: Vec<&str> = first["details"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["path"].as_str())
        .collect();
    paths.sort();
    assert_eq!(paths, vec!["/a.txt", "/b.txt", "/c.txt"]);

    let second = events
        .iter()
        .find(|e| {
            e["commit_id"].as_str() == Some(c2.as_str())
                && e["obj_type"] == "file"
                && e["op_type"] == "batch_create"
        })
        .unwrap_or_else(|| panic!("second commit's file group missing: {events:?}"));
    assert_eq!(second["count"], 2, "commits must not merge across a window");
    assert_ne!(
        first["id"], second["id"],
        "each commit keeps its own summary row"
    );
}

/// A row written before `activity_items` existed has `item_count = 0` and a JSON
/// detail; it must keep rendering through the legacy fallback.
#[tokio::test]
async fn test_legacy_activity_detail_still_renders() {
    let f = TestFixture::new().await;
    let now = chrono::Utc::now().timestamp();
    let detail = serde_json::json!([
        {"path": "/legacy-a.txt", "repo_name": "test-repo"},
        {"path": "/legacy-b.txt", "repo_name": "test-repo"}
    ])
    .to_string();
    infra::entity::activity::Entity::insert(infra::entity::activity::ActiveModel {
        id: sea_orm::NotSet,
        repo_id: Set(f.repo_id.clone()),
        commit_id: Set("legacy-activity-commit".to_string()),
        op_type: Set("batch_create".to_string()),
        obj_type: Set("file".to_string()),
        path: Set("/legacy-a.txt".to_string()),
        old_path: Set(None),
        user_id: Set(f.user_id),
        created_at: Set(now),
        detail: Set(detail),
        item_count: Set(0),
        group_kind: Set("session".to_string()),
    })
    .exec(f.server.db.as_ref())
    .await
    .unwrap();

    let (events, _) = get_activities(&f, 1, 10).await;
    let event = events
        .iter()
        .find(|e| e["commit_id"] == "legacy-activity-commit")
        .unwrap_or_else(|| panic!("legacy activity missing: {events:?}"));
    assert_eq!(event["count"], 2);
    assert_eq!(event["details"].as_array().unwrap().len(), 2);
}

/// A single commit with more items than the detail cap keeps the exact count
/// while returning only the bounded detail slice.
#[tokio::test]
async fn test_large_group_keeps_exact_count_and_caps_details() {
    let f = TestFixture::new().await;
    let items: Vec<server::repository::activity_log::ActivityItem> = (0..250)
        .map(|i| server::repository::activity_log::ActivityItem {
            op_type: "create",
            obj_type: "file",
            path: format!("/large-{i}.txt"),
            old_path: None,
            size: Some(1),
            obj_id: None,
            merged: false,
            merge_kept: false,
        })
        .collect();
    server::repository::activity_log::log_activity_batch(
        f.server.db.as_ref(),
        &f.repo_id,
        "large-activity-commit",
        "test-repo",
        f.user_id,
        items,
    )
    .await;

    let (events, _) = get_activities(&f, 1, 10).await;
    let event = events
        .iter()
        .find(|e| e["commit_id"] == "large-activity-commit")
        .unwrap_or_else(|| panic!("large activity missing: {events:?}"));
    assert_eq!(event["count"], 250);
    assert_eq!(
        event["details"].as_array().unwrap().len(),
        server::service::activity::ACTIVITY_DETAIL_LIMIT
    );

    let summary = infra::entity::activity::Entity::find()
        .filter(infra::entity::activity::Column::CommitId.eq("large-activity-commit"))
        .one(f.server.db.as_ref())
        .await
        .unwrap()
        .expect("summary row");
    assert_eq!(summary.item_count, 250);
    let stored = infra::entity::activity_item::Entity::find()
        .filter(infra::entity::activity_item::Column::ActivityId.eq(summary.id))
        .count(f.server.db.as_ref())
        .await
        .unwrap();
    assert_eq!(stored, 250, "all item rows must be stored");
}

/// The 5-minute Web-session aggregation must not append to a sync commit's
/// summary: they are different `group_kind`s even when they happen seconds apart.
#[tokio::test]
async fn test_web_upload_does_not_join_sync_commit_group() {
    let f = TestFixture::new().await;

    let commit = sync_commit(
        &f.client,
        &f.sync_token,
        &f.repo_id,
        &[
            ("sync-a.txt", b"a", 0o100644),
            ("sync-b.txt", b"b", 0o100644),
        ],
        &[],
        None,
    )
    .await;
    upload_file(&f, "web.txt").await;

    let (events, _) = get_activities(&f, 1, 25).await;
    let commit_event = events
        .iter()
        .find(|e| {
            e["commit_id"].as_str() == Some(commit.as_str())
                && e["obj_type"] == "file"
                && e["op_type"] == "batch_create"
        })
        .unwrap_or_else(|| panic!("sync commit group missing: {events:?}"));
    assert_eq!(commit_event["count"], 2);
    let paths: Vec<&str> = commit_event["details"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["path"].as_str())
        .collect();
    assert!(
        !paths.contains(&"/web.txt"),
        "a Web upload must not join the commit summary: {paths:?}"
    );

    let web_event = events
        .iter()
        .find(|e| e["path"] == "/web.txt" && e["op_type"] == "create")
        .unwrap_or_else(|| panic!("Web upload event missing: {events:?}"));
    assert_eq!(web_event["count"], 1);
    assert_ne!(commit_event["id"], web_event["id"]);
}

#[tokio::test]
async fn test_activity_old_path_in_response() {
    let f = TestFixture::new().await;
    create_file(&f, "/original.txt").await;

    let resp = f
        .client
        .rename_file(&f.api_token, &f.repo_id, "/original.txt", "renamed.txt")
        .await;
    assert_eq!(resp.status(), 200);

    let (events, _) = get_activities(&f, 1, 10).await;

    let rename_ev = find_event(&events, "rename").expect("rename event should exist");
    assert_eq!(rename_ev["op_type"], "rename");
    assert!(
        rename_ev.get("old_path").is_some(),
        "rename event should have old_path"
    );
    assert_eq!(rename_ev["old_path"], "/original.txt");
}

#[tokio::test]
async fn test_activity_multiple_operations() {
    let f = TestFixture::new().await;
    let name = "multi.txt";

    create_file(&f, &format!("/{name}")).await;

    let _ = f
        .client
        .rename_file(
            &f.api_token,
            &f.repo_id,
            &format!("/{name}"),
            "multi_v2.txt",
        )
        .await;

    let _ = f
        .client
        .delete(
            &format!("/api/v2.1/repos/{}/file/?p=/multi_v2.txt", f.repo_id),
            Some(&f.api_token),
        )
        .await;

    let (events, total) = get_activities(&f, 1, 10).await;
    assert_eq!(
        total, 4,
        "expected 4 total events (repo + create + rename + delete)"
    );
    assert!(
        find_event(&events, "create").is_some(),
        "expected a create event"
    );
    assert!(
        find_event(&events, "rename").is_some(),
        "expected a rename event"
    );
    assert!(
        find_event(&events, "delete").is_some(),
        "expected a delete event"
    );
}

#[tokio::test]
async fn test_activity_op_user_filter() {
    let f = TestFixture::new().await;

    create_file(&f, "/opuser-test.txt").await;

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/activities/?op_user={}", f.email),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let events = body["events"].as_array().unwrap();
    assert!(
        events.len() >= 2,
        "filtering by own email should show own events, got {}",
        events.len()
    );
}

#[tokio::test]
async fn test_activity_op_user_nonexistent() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .get(
            "/api/v2.1/activities/?op_user=nobody@nowhere.com",
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let events = body["events"].as_array().unwrap();
    assert_eq!(events.len(), 0, "nonexistent user should have 0 events");
    assert_eq!(body["total_count"], 0);
}

#[tokio::test]
async fn test_activity_cross_user_visibility() {
    let f = TestFixture::new().await;

    let (user2_id, api_token2) = create_second_user(&f).await;

    // Give user2 access to the library directly: there is no share API any
    // more, but the permission predicates still read `repo_members`.
    common::add_repo_member(&f.server.db, &f.repo_id, user2_id, "rw").await;

    create_file(&f, "/shared-file.txt").await;

    let resp = f
        .client
        .get("/api/v2.1/activities/", Some(&api_token2))
        .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let events = body["events"].as_array().unwrap();
    assert!(
        !events.is_empty(),
        "user2 should see activities in shared repo"
    );

    let file_create = events
        .iter()
        .find(|e| e["op_type"] == "create" && e["obj_type"] == "file");
    assert!(
        file_create.is_some(),
        "user2 should see user1's file create event"
    );
}

/// Verify that a user can see their own activities even when repo membership
/// is missing (direct_user_id fallback).
/// This tests our fix for the API query — the original seahub uses a
/// UserActivity fan-out table, while nanofile adds `OR user_id = current_user`
/// to ensure users always see their own actions regardless of membership.
#[tokio::test]
async fn test_activity_own_visible_without_membership() {
    let f = TestFixture::new().await;

    let (events_before, total_before) = get_activities(&f, 1, 10).await;
    assert!(
        total_before >= 1,
        "should see repo-create before removing member"
    );

    let db = &*f.server.db;
    use sea_orm::QueryFilter;
    infra::entity::repo_member::Entity::delete_many()
        .filter(infra::entity::repo_member::Column::RepoId.eq(&f.repo_id))
        .filter(infra::entity::repo_member::Column::UserId.eq(f.user_id))
        .exec(db)
        .await
        .unwrap();

    let (events_after, total_after) = get_activities(&f, 1, 10).await;
    assert_eq!(
        total_after, total_before,
        "user should still see own repo-create activity without membership"
    );
    assert_eq!(events_after.len(), events_before.len());
}

#[tokio::test]
async fn test_activity_repo_created_logged() {
    let f = TestFixture::new().await;
    let (events, total) = get_activities(&f, 1, 10).await;
    assert!(total >= 1, "should have at least one event");

    let create_ev = find_event(&events, "create").expect("create event should exist");
    assert_eq!(create_ev["obj_type"], "repo");
    assert_eq!(create_ev["repo_id"], f.repo_id);
    assert!(!create_ev["repo_name"].as_str().unwrap_or("").is_empty());
    assert_eq!(
        create_ev["name"], "",
        "repo create event name should be empty (official semantics)"
    );
}

#[tokio::test]
async fn test_activity_repo_deleted_logged() {
    let f = TestFixture::new().await;
    let repo_id1 = f.repo_id.clone();

    let resp = f.client.create_repo(&f.api_token, "survivor-repo").await;
    assert!(resp.status().is_success());
    let body: Value = resp.json().await.unwrap();
    let repo_id2 = body["repo_id"].as_str().unwrap().to_string();

    let (_events_before, total_before) = get_activities(&f, 1, 10).await;
    assert_eq!(
        total_before, 2,
        "should have 2 repo create events before delete"
    );

    let resp = f
        .client
        .delete(&format!("/api2/repos/{}/", repo_id1), Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200, "delete repo failed");

    let (events_after, total_after) = get_activities(&f, 1, 10).await;
    assert_eq!(
        total_after, 1,
        "only survivor repo's create activity should remain"
    );
    assert_eq!(events_after[0]["repo_id"], repo_id2);
    assert_eq!(events_after[0]["op_type"], "create");
    assert_eq!(events_after[0]["obj_type"], "repo");
}

#[tokio::test]
async fn test_activity_repo_deleted_v21_logged() {
    let f = TestFixture::new().await;
    let repo_id1 = f.repo_id.clone();

    let resp = f
        .client
        .create_repo(&f.api_token, "survivor-repo-v21")
        .await;
    assert!(resp.status().is_success());
    let body: Value = resp.json().await.unwrap();
    let repo_id2 = body["repo_id"].as_str().unwrap().to_string();

    let (_events_before, total_before) = get_activities(&f, 1, 10).await;
    assert_eq!(
        total_before, 2,
        "should have 2 repo create events before delete"
    );

    let resp = f
        .client
        .delete(
            &format!("/api/v2.1/repos/{}/", repo_id1),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200, "delete repo via v2.1 failed");

    let (events_after, total_after) = get_activities(&f, 1, 10).await;
    assert_eq!(
        total_after, 1,
        "only survivor repo's create activity should remain"
    );
    assert_eq!(events_after[0]["repo_id"], repo_id2);
    assert_eq!(events_after[0]["op_type"], "create");
    assert_eq!(events_after[0]["obj_type"], "repo");
}

#[tokio::test]
async fn test_ui_activities_page() {
    let f = TestFixture::new().await;

    let ui_client = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap();
    let login_resp = ui_client
        .post(format!("{}/accounts/login/", f.server.base_url))
        .form(&[("email", f.email.as_str()), ("password", "password")])
        .send()
        .await
        .unwrap();
    assert!(
        login_resp.status() == 302 || login_resp.status() == 200,
        "login failed with status {}: {:?}",
        login_resp.status(),
        login_resp.text().await
    );

    let resp = ui_client
        .get(format!("{}/activities/", f.server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let html = resp.text().await.unwrap();
    assert!(
        html.contains("Activities"),
        "page should contain 'Activities', got first 300 chars: {:?}",
        &html[..html.len().min(300)]
    );
}

/// Batch delete via v2 API → each deleted file has a delete activity
#[tokio::test]
async fn test_activity_batch_delete() {
    let f = TestFixture::new().await;

    for i in 1..=3 {
        upload_file(&f, &format!("batch_del_{i}.txt")).await;
    }

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/fileops/delete/?p=/", f.repo_id),
            Some(&f.api_token),
            &[(
                "file_names",
                "batch_del_1.txt:batch_del_2.txt:batch_del_3.txt",
            )],
        )
        .await;
    assert_eq!(
        resp.status(),
        200,
        "batch delete failed: {:?}",
        resp.text().await
    );

    let (events, _) = get_activities(&f, 1, 25).await;
    let batch_delete: Vec<_> = events
        .iter()
        .filter(|e| e["op_type"] == "batch_delete")
        .collect();
    assert_eq!(
        batch_delete.len(),
        1,
        "expected 1 batch_delete event (aggregated from 3 files), got {}",
        batch_delete.len()
    );
    assert_eq!(
        batch_delete[0]["count"].as_u64().unwrap_or(0),
        3,
        "batch_delete should have count=3"
    );
    let details = batch_delete[0]["details"].as_array().unwrap();
    assert_eq!(details.len(), 3, "batch_delete details should have 3 items");
    let paths: Vec<&str> = details.iter().filter_map(|d| d["path"].as_str()).collect();
    for name in &["batch_del_1.txt", "batch_del_2.txt", "batch_del_3.txt"] {
        assert!(
            paths.iter().any(|p| p.contains(name)),
            "detail should contain path with {name}"
        );
    }
}

/// Batch copy via v2 API → each copied file has a create activity at target path
#[tokio::test]
async fn test_activity_batch_copy() {
    let f = TestFixture::new().await;

    for i in 1..=2 {
        upload_file(&f, &format!("batch_copy_src_{i}.txt")).await;
    }

    create_dir(&f, "/copy_dest").await;

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/fileops/copy/?p=/", f.repo_id),
            Some(&f.api_token),
            &[
                ("file_names", "batch_copy_src_1.txt:batch_copy_src_2.txt"),
                ("dst_repo", &f.repo_id),
                ("dst_dir", "/copy_dest"),
            ],
        )
        .await;
    assert_eq!(
        resp.status(),
        200,
        "batch copy failed: {:?}",
        resp.text().await
    );

    let (events, _) = get_activities(&f, 1, 25).await;
    // New uploads are `create` events too, so the feed aggregates them with the
    // copies; what matters is that both copy targets appear in the details.
    let batch_create: Vec<_> = events
        .iter()
        .filter(|e| e["op_type"] == "batch_create")
        .collect();
    assert_eq!(
        batch_create.len(),
        1,
        "expected 1 batch_create event, got {}",
        batch_create.len()
    );
    let details = batch_create[0]["details"].as_array().unwrap();
    let copied: Vec<&str> = details
        .iter()
        .filter_map(|d| d["path"].as_str())
        .filter(|p| p.starts_with("/copy_dest/"))
        .collect();
    assert_eq!(
        copied.len(),
        2,
        "each copied file must have a create detail at its target path: {details:?}"
    );
}

/// Batch move via v2 API → each moved file has a move activity with old_path
#[tokio::test]
async fn test_activity_batch_move() {
    let f = TestFixture::new().await;

    upload_file(&f, "batch_move_1.txt").await;
    upload_file(&f, "batch_move_2.txt").await;

    create_dir(&f, "/move_dest").await;

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/fileops/move/?p=/", f.repo_id),
            Some(&f.api_token),
            &[
                ("file_names", "batch_move_1.txt:batch_move_2.txt"),
                ("dst_repo", &f.repo_id),
                ("dst_dir", "/move_dest"),
            ],
        )
        .await;
    assert_eq!(
        resp.status(),
        200,
        "batch move failed: {:?}",
        resp.text().await
    );

    let (events, _) = get_activities(&f, 1, 25).await;
    let move_events: Vec<_> = events.iter().filter(|e| e["op_type"] == "move").collect();
    assert_eq!(
        move_events.len(),
        2,
        "expected 2 move events, got {}",
        move_events.len()
    );

    for ev in &move_events {
        assert!(
            ev["old_path"]
                .as_str()
                .unwrap_or("")
                .starts_with("/batch_move_"),
            "move event should have old_path in source dir, got: {:?}",
            ev["old_path"]
        );
    }
}

async fn poll_until_done(f: &TestFixture, task_id: &str) {
    for _ in 0..20 {
        let resp = f
            .client
            .query_copy_move_progress(&f.api_token, task_id)
            .await;
        let body: Value = resp.json().await.unwrap();
        if body["done"].as_bool().unwrap_or(false) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    panic!("async task {task_id} did not complete within 20 polls");
}

/// Async batch copy → each copied file has a create activity at target path
#[tokio::test]
async fn test_activity_async_batch_copy() {
    let f = TestFixture::new().await;

    upload_file(&f, "async_copy_1.txt").await;
    upload_file(&f, "async_copy_2.txt").await;

    create_dir(&f, "/async_copy_dest").await;

    let resp = f
        .client
        .async_batch_copy(
            &f.api_token,
            &f.repo_id,
            "/",
            &["async_copy_1.txt", "async_copy_2.txt"],
            &f.repo_id,
            "/async_copy_dest",
        )
        .await;
    assert_eq!(resp.status(), 200, "async batch copy failed");
    let body: Value = resp.json().await.unwrap();
    let task_id = body["task_id"].as_str().unwrap();
    poll_until_done(&f, task_id).await;

    let (events, _) = get_activities(&f, 1, 25).await;
    let batch_create: Vec<_> = events
        .iter()
        .filter(|e| e["op_type"] == "batch_create")
        .collect();
    assert_eq!(
        batch_create.len(),
        1,
        "expected 1 batch_create event for async copy, got {}",
        batch_create.len()
    );
    let details = batch_create[0]["details"].as_array().unwrap();
    let copied: Vec<&str> = details
        .iter()
        .filter_map(|d| d["path"].as_str())
        .filter(|p| p.starts_with("/async_copy_dest/"))
        .collect();
    assert_eq!(
        copied.len(),
        2,
        "each asynchronously copied file must have a create detail at its target path: {details:?}"
    );
}

/// Async batch move → each moved file has a move activity with old_path
#[tokio::test]
async fn test_activity_async_batch_move() {
    let f = TestFixture::new().await;

    upload_file(&f, "async_move_1.txt").await;
    upload_file(&f, "async_move_2.txt").await;

    create_dir(&f, "/async_move_dest").await;

    let resp = f
        .client
        .async_batch_move(
            &f.api_token,
            &f.repo_id,
            "/",
            &["async_move_1.txt", "async_move_2.txt"],
            &f.repo_id,
            "/async_move_dest",
        )
        .await;
    assert_eq!(resp.status(), 200, "async batch move failed");
    let body: Value = resp.json().await.unwrap();
    let task_id = body["task_id"].as_str().unwrap();
    poll_until_done(&f, task_id).await;

    let (events, _) = get_activities(&f, 1, 25).await;
    let move_events: Vec<_> = events.iter().filter(|e| e["op_type"] == "move").collect();
    assert_eq!(
        move_events.len(),
        2,
        "expected 2 move events for async moved files, got {}",
        move_events.len()
    );
    for ev in &move_events {
        assert!(
            ev["old_path"]
                .as_str()
                .unwrap_or("")
                .starts_with("/async_move_"),
            "move event should have old_path in source dir, got: {:?}",
            ev["old_path"]
        );
    }
}

/// Async copy respects the configured active-task cap: a concurrent second
/// copy is rejected with 429 while the first is still running.
#[tokio::test]
async fn test_async_copy_rejects_when_active_limit_reached() {
    let f = TestFixture::new_with_task_limits(1).await;

    // Upload enough files that a copy task stays active while a concurrent
    // second request is handled, so the active-task cap is hit deterministically.
    let file_names: Vec<String> = (0..200).map(|i| format!("cap_file_{i}.txt")).collect();
    for name in &file_names {
        let resp = f
            .client
            .upload_file(&f.api_token, &f.repo_id, "/", name, b"content")
            .await;
        assert_eq!(resp.status(), 200, "upload failed for {name}");
    }
    create_dir(&f, "/cap_dst").await;

    let dirents: Vec<&str> = file_names.iter().map(|s| s.as_str()).collect();

    // Fire two copies concurrently; exactly one is accepted, the other hits the
    // active-task cap and is rejected with 429 (order independent).
    let (r1, r2) = tokio::join!(
        f.client.async_batch_copy(
            &f.api_token,
            &f.repo_id,
            "/",
            &dirents,
            &f.repo_id,
            "/cap_dst",
        ),
        f.client.async_batch_copy(
            &f.api_token,
            &f.repo_id,
            "/",
            &dirents,
            &f.repo_id,
            "/cap_dst",
        ),
    );

    let mut statuses = [r1.status().as_u16(), r2.status().as_u16()];
    statuses.sort_unstable();
    assert_eq!(
        statuses,
        [200, 429],
        "expected one accepted async copy (200) and one rejected by the active-task cap (429)"
    );
}

/// Batch delete of mixed files + directories → verify obj_type is correct
#[tokio::test]
async fn test_activity_batch_delete_mixed_types() {
    let f = TestFixture::new().await;

    upload_file(&f, "mixed_file.txt").await;
    create_dir(&f, "/mixed_dir").await;

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/fileops/delete/?p=/", f.repo_id),
            Some(&f.api_token),
            &[("file_names", "mixed_file.txt:mixed_dir")],
        )
        .await;
    assert_eq!(resp.status(), 200, "batch delete failed");

    let (events, _) = get_activities(&f, 1, 25).await;
    let delete_events: Vec<_> = events.iter().filter(|e| e["op_type"] == "delete").collect();
    assert_eq!(
        delete_events.len(),
        2,
        "expected 2 delete events, got {}",
        delete_events.len()
    );

    let file_del: Vec<_> = delete_events
        .iter()
        .filter(|e| e["obj_type"] == "file")
        .collect();
    let dir_del: Vec<_> = delete_events
        .iter()
        .filter(|e| e["obj_type"] == "dir")
        .collect();
    assert_eq!(
        file_del.len(),
        1,
        "expected 1 file delete event, got {}",
        file_del.len()
    );
    assert_eq!(
        dir_del.len(),
        1,
        "expected 1 dir delete event, got {}",
        dir_del.len()
    );

    assert!(
        file_del[0]["path"]
            .as_str()
            .unwrap_or("")
            .contains("mixed_file"),
        "file delete path should contain 'mixed_file'"
    );
    assert!(
        dir_del[0]["path"]
            .as_str()
            .unwrap_or("")
            .contains("mixed_dir"),
        "dir delete path should contain 'mixed_dir'"
    );
}

/// Batch copy of a directory → verify obj_type is "dir"
#[tokio::test]
async fn test_activity_batch_copy_dir() {
    let f = TestFixture::new().await;

    create_dir(&f, "/batch_copy_src_dir").await;
    let resp = f
        .client
        .upload_file(
            &f.api_token,
            &f.repo_id,
            "/batch_copy_src_dir",
            "file_inside.txt",
            b"content",
        )
        .await;
    assert_eq!(resp.status(), 200, "upload inside dir failed");

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/fileops/copy/?p=/", f.repo_id),
            Some(&f.api_token),
            &[
                ("file_names", "batch_copy_src_dir"),
                ("dst_repo", &f.repo_id),
                ("dst_dir", "/"),
            ],
        )
        .await;
    assert_eq!(resp.status(), 200, "batch copy failed");

    let (events, _) = get_activities(&f, 1, 25).await;
    let batch_create_events: Vec<_> = events
        .iter()
        .filter(|e| {
            e["op_type"] == "batch_create"
                && e["obj_type"] == "dir"
                && e["path"]
                    .as_str()
                    .unwrap_or("")
                    .ends_with("batch_copy_src_dir")
        })
        .collect();
    assert_eq!(
        batch_create_events.len(),
        1,
        "expected 1 batch_create(dir) event for copied directory, got {}",
        batch_create_events.len()
    );
    assert_eq!(
        batch_create_events[0]["count"].as_u64().unwrap_or(0),
        2,
        "batch_create should have count=2 (original + copy)"
    );
}

/// Rename file → API response includes old_name field
#[tokio::test]
async fn test_activity_rename_old_name() {
    let f = TestFixture::new().await;
    create_file(&f, "/oldname_test.txt").await;

    let resp = f
        .client
        .rename_file(&f.api_token, &f.repo_id, "/oldname_test.txt", "newname.txt")
        .await;
    assert_eq!(resp.status(), 200, "rename failed");

    let (events, _) = get_activities(&f, 1, 25).await;
    let rename_ev = find_event(&events, "rename").expect("rename event should exist");
    assert_eq!(rename_ev["old_path"], "/oldname_test.txt");
    assert_eq!(rename_ev["old_name"], "oldname_test.txt");
    assert_eq!(rename_ev["path"], "/newname.txt");
}

/// Repo rename → creates a rename+repo activity event
#[tokio::test]
async fn test_activity_repo_rename_logged() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .rename_repo(&f.api_token, &f.repo_id, "renamed-repo")
        .await;
    assert_eq!(resp.status(), 200, "rename repo failed");

    let (events, _) = get_activities(&f, 1, 25).await;
    let rename_event = find_event(&events, "rename").expect("rename event should exist");
    assert_eq!(rename_event["obj_type"], "repo");
    assert_eq!(rename_event["path"], "/");
    // The Android client renders renames as "old_name => name" and crashes on a null
    // old_name, so old_repo_name and repo_name must both be populated.
    assert_eq!(rename_event["old_name"], "test-repo");
    assert_eq!(rename_event["old_path"], "test-repo");
    assert_eq!(rename_event["name"], "renamed-repo");
    assert_eq!(rename_event["repo_name"], "renamed-repo");
}

/// Repo rename → response includes old_repo_name field
#[tokio::test]
async fn test_activity_repo_rename_old_repo_name() {
    let f = TestFixture::new().await;
    let old_name = "test-repo"; // TestFixture default repo name
    let new_name = "renamed-repo-2";

    let resp = f
        .client
        .rename_repo(&f.api_token, &f.repo_id, new_name)
        .await;
    assert_eq!(resp.status(), 200, "rename repo failed");

    let (events, _) = get_activities(&f, 1, 25).await;
    let rename_event = find_event(&events, "rename").expect("rename event should exist");
    assert_eq!(
        rename_event["old_repo_name"].as_str().unwrap_or(""),
        old_name,
        "old_repo_name should be the original repo name"
    );
    // old_name must not be null (Android client crashes on rename with a null
    // old_name), so it should fall back to the original repo name.
    assert_eq!(
        rename_event["old_name"].as_str().unwrap_or(""),
        old_name,
        "old_name should be the original repo name"
    );
    // repo_name is the name at event time, i.e. after the rename.
    assert_eq!(
        rename_event["repo_name"].as_str().unwrap_or(""),
        new_name,
        "repo_name should reflect the name after rename (new name)"
    );
}

/// POST /api2/repos/{repo_id}/?op=update echoing the current name must NOT
/// log a rename activity — clients (e.g. HarmonyOS/Android) commonly send the
/// name back when updating a repo's description, and doing so previously made
/// a freshly created library show up as "renamed" in the activity feed.
#[tokio::test]
async fn test_activity_update_same_name_no_rename_event() {
    let f = TestFixture::new().await;

    let (events_before, _) = get_activities(&f, 1, 25).await;
    let count_before = events_before.len();

    let resp = f
        .client
        .update_repo(&f.api_token, &f.repo_id, "test-repo")
        .await;
    assert_eq!(resp.status(), 200, "update repo failed");

    let (events_after, _) = get_activities(&f, 1, 25).await;
    assert_eq!(
        events_after.len(),
        count_before,
        "same-name update must not add an activity"
    );
    assert!(
        find_event(&events_after, "rename").is_none(),
        "no rename event expected for a same-name update"
    );
}

/// op=update with an actually different name logs a rename+repo event with the
/// old name carried in old_name/old_path/old_repo_name.
#[tokio::test]
async fn test_activity_update_renames_when_name_changes() {
    let f = TestFixture::new().await;
    let new_name = "updated-repo-name";

    let resp = f
        .client
        .update_repo(&f.api_token, &f.repo_id, new_name)
        .await;
    assert_eq!(resp.status(), 200, "update repo failed");

    let (events, _) = get_activities(&f, 1, 25).await;
    let rename_event = find_event(&events, "rename").expect("rename event should exist");
    assert_eq!(rename_event["obj_type"], "repo");
    assert_eq!(rename_event["old_name"], "test-repo");
    assert_eq!(rename_event["old_repo_name"], "test-repo");
    assert_eq!(rename_event["name"], new_name);
}

/// Repeated overwrites of the same path within 30 minutes collapse into a
/// single edit activity (matching seafevents' `save_user_activities`).
#[tokio::test]
async fn test_activity_edit_dedup() {
    let f = TestFixture::new().await;
    // Distinct contents per overwrite avoid content-address collisions.
    for i in 0..3u32 {
        let data = format!("content-{i}").into_bytes();
        let resp = f
            .client
            .upload_file(&f.api_token, &f.repo_id, "/", "dedup.txt", &data)
            .await;
        assert_eq!(
            resp.status(),
            200,
            "upload {i} failed: {:?}",
            resp.text().await
        );
    }

    let (events, _) = get_activities(&f, 1, 25).await;
    let edits: Vec<&Value> = events.iter().filter(|ev| ev["op_type"] == "edit").collect();
    assert_eq!(
        edits.len(),
        1,
        "expected exactly 1 edit event for repeated overwrites, got {edits:?}"
    );
}

/// Overwrites of distinct paths each produce their own edit activity.
#[tokio::test]
async fn test_activity_edit_distinct_paths() {
    let f = TestFixture::new().await;
    for name in ["a.txt", "b.txt"] {
        for i in 0..2u32 {
            let data = format!("{name}-{i}").into_bytes();
            let resp = f
                .client
                .upload_file(&f.api_token, &f.repo_id, "/", name, &data)
                .await;
            assert_eq!(
                resp.status(),
                200,
                "upload {name} {i} failed: {:?}",
                resp.text().await
            );
        }
    }

    let (events, _) = get_activities(&f, 1, 25).await;
    let edits: Vec<&Value> = events.iter().filter(|ev| ev["op_type"] == "edit").collect();
    assert_eq!(
        edits.len(),
        2,
        "expected 2 edit events (a.txt, b.txt), got {edits:?}"
    );
}

/// avatar_url must stay well-formed even when the author has been deleted
/// (empty email in the activity row).
#[tokio::test]
async fn test_activity_avatar_deleted_user() {
    let f = TestFixture::new().await;
    let (user2_id, api_token2) = create_second_user(&f).await;

    // Give user2 access so their activity is visible to user1.
    common::add_repo_member(&f.server.db, &f.repo_id, user2_id, "rw").await;

    // user2 uploads a file in the shared repo (upload path logs an activity).
    let resp = f
        .client
        .upload_file(
            &api_token2,
            &f.repo_id,
            "/",
            "user2-file.txt",
            b"user2-content",
        )
        .await;
    assert_eq!(
        resp.status(),
        200,
        "user2 upload failed: {:?}",
        resp.text().await
    );

    // Delete user2's row directly with FK enforcement off, so the cascade does not remove
    // their activity: this simulates a residual activity for a deleted author.
    let db = &*f.server.db;
    db.execute_raw(Statement::from_string(
        DatabaseBackend::Sqlite,
        "PRAGMA foreign_keys = OFF".to_owned(),
    ))
    .await
    .unwrap();
    infra::entity::user::Entity::delete_many()
        .filter(infra::entity::user::Column::Email.eq("user2@test.com"))
        .exec(db)
        .await
        .unwrap();
    db.execute_raw(Statement::from_string(
        DatabaseBackend::Sqlite,
        "PRAGMA foreign_keys = ON".to_owned(),
    ))
    .await
    .unwrap();

    let (events, _) = get_activities(&f, 1, 25).await;
    let ev = events
        .iter()
        .find(|e| e["obj_type"] == "file")
        .expect("user2 file-create event should exist");
    let avatar = ev["avatar_url"].as_str().unwrap_or("");
    assert!(
        avatar.starts_with("http"),
        "avatar_url should be absolute, got: {avatar}"
    );
    assert!(
        !avatar.contains("user//resized"),
        "avatar_url must not contain an empty email segment, got: {avatar}"
    );
}

/// Uploading identical content twice to the same path must succeed and create no second
/// commit — the head already reflects that state (a same-second duplicate write collided
/// on (repo_id, commit_id) and returned 500).
#[tokio::test]
async fn test_upload_identical_content_no_500() {
    let f = TestFixture::new().await;
    let data = b"same-content-123";

    let resp1 = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "dup.txt", data)
        .await;
    assert_eq!(
        resp1.status(),
        200,
        "first upload failed: {:?}",
        resp1.text().await
    );

    // Force the uploads into different seconds: without this the test silently passes on
    // fast machines and only fails on slow CI runners, while dedup must hold regardless.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let resp2 = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "dup.txt", data)
        .await;
    assert_eq!(
        resp2.status(),
        200,
        "identical re-upload must not 500: {:?}",
        resp2.text().await
    );

    let db = &*f.server.db;
    let commits = infra::entity::commit::Entity::find()
        .filter(infra::entity::commit::Column::RepoId.eq(&f.repo_id))
        .all(db)
        .await
        .unwrap();
    assert_eq!(
        commits.len(),
        1,
        "expected a single commit for identical re-upload, got {}",
        commits.len()
    );
    let head = infra::entity::repo::Entity::find_by_id(&f.repo_id)
        .one(db)
        .await
        .unwrap()
        .expect("repo should exist");
    assert_eq!(
        commits[0].commit_id,
        head.head_commit_id.expect("repo should have a head commit"),
        "head commit must be unchanged"
    );
}

/// clean-up-trash events carry a top-level days field (official seahub emits
/// `days` only for this op type).
#[tokio::test]
async fn test_activity_cleanup_trash_days() {
    let f = TestFixture::new().await;

    let resp = reqwest::Client::new()
        .delete(format!(
            "{}/api/v2.1/repos/{}/trash/",
            f.server.base_url, f.repo_id
        ))
        .bearer_auth(&f.api_token)
        .json(&serde_json::json!({"keep_days": 30}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "clean trash failed");

    let (events, _) = get_activities(&f, 1, 10).await;
    let ev = events
        .iter()
        .find(|e| e["op_type"] == "clean-up-trash")
        .expect("clean-up-trash event should exist");
    assert_eq!(ev["obj_type"], "repo");
    assert_eq!(ev["days"], 30, "top-level days should be emitted");
}

/// WebDAV PUT for a new file should log a "create" activity.
#[tokio::test]
async fn test_activity_webdav_upload_new_file() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http_client();
    let key = gen_webdav_key(&client, base, &f.api_token, &f.repo_id).await;

    let resp = webdav_put(
        &client,
        base,
        &f.repo_id,
        "/newfile.txt",
        &f.email,
        &key,
        b"content",
    )
    .await;
    assert_eq!(resp.status(), 201, "WebDAV PUT should return 201 CREATED");

    let (events, _) = get_activities(&f, 1, 10).await;
    let file_ev = events
        .iter()
        .find(|e| e["obj_type"] == "file")
        .expect("file activity should exist");
    assert_eq!(
        file_ev["op_type"], "create",
        "new file upload should be logged as 'create', not 'edit'"
    );
    assert_eq!(file_ev["name"], "newfile.txt");
}

/// WebDAV PUT overwriting an existing file should log an "edit" activity.
#[tokio::test]
async fn test_activity_webdav_upload_overwrite() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http_client();
    let key = gen_webdav_key(&client, base, &f.api_token, &f.repo_id).await;

    let resp = webdav_put(
        &client,
        base,
        &f.repo_id,
        "/editme.txt",
        &f.email,
        &key,
        b"original",
    )
    .await;
    assert_eq!(resp.status(), 201);

    let resp = webdav_put(
        &client,
        base,
        &f.repo_id,
        "/editme.txt",
        &f.email,
        &key,
        b"modified",
    )
    .await;
    assert_eq!(resp.status(), 204, "overwrite should return 204 NO_CONTENT");

    let (events, _) = get_activities(&f, 1, 10).await;
    let file_events: Vec<_> = events.iter().filter(|e| e["obj_type"] == "file").collect();
    assert_eq!(file_events.len(), 2, "should have 2 file events");

    // So the edit (most recent) comes before the create
    assert_eq!(
        file_events[0]["op_type"], "edit",
        "most recent should be edit"
    );
    assert_eq!(
        file_events[1]["op_type"], "create",
        "older should be create"
    );
    assert_eq!(file_events[0]["name"], "editme.txt");
}

/// A huge `per_page` must be clamped: it is passed straight to SQL as the
/// LIMIT, so an unbounded value pulls the whole filtered activity table into
/// memory for a single authenticated request.
#[tokio::test]
async fn test_activity_pagination_is_clamped() {
    let f = TestFixture::new().await;
    for i in 1..=3 {
        create_file(&f, &format!("/clamp{i}.txt")).await;
    }

    let resp = f
        .client
        .get(
            "/api/v2.1/activities/?page=1&per_page=4294967295",
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let events = body["events"].as_array().unwrap();
    assert!(
        events.len() <= 100,
        "per_page must be clamped to 100, got {}",
        events.len()
    );

    let resp = f
        .client
        .get(
            "/api/v2.1/activities/?page=4294967295&per_page=50",
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert!(body["events"].as_array().unwrap().is_empty());
}

/// Copy/move progress must only be visible to the user who created the task.
/// The task id is an unguessable UUID, but the endpoint previously accepted any
/// authenticated caller: a task id leaked through a log, a screenshot or a
/// shared terminal exposed another user's file names and failure text.
#[tokio::test]
async fn test_copy_move_progress_is_owner_only() {
    let f = TestFixture::new().await;
    for i in 1..=2 {
        create_file(&f, &format!("/owned{i}.txt")).await;
    }
    let (_, other_token) = create_second_user(&f).await;

    create_dir(&f, "/owner_only_dest").await;
    let resp = f
        .client
        .async_batch_copy(
            &f.api_token,
            &f.repo_id,
            "/",
            &["owned1.txt"],
            &f.repo_id,
            "/owner_only_dest",
        )
        .await;
    assert_eq!(resp.status(), 200);
    let task_id = resp.json::<Value>().await.unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = f
        .client
        .query_copy_move_progress(&f.api_token, &task_id)
        .await;
    assert_eq!(resp.status(), 200);

    let resp = f
        .client
        .query_copy_move_progress(&other_token, &task_id)
        .await;
    assert_eq!(resp.status(), 404);

    let resp = f
        .client
        .query_copy_move_progress(&f.api_token, "00000000-0000-4000-8000-000000000000")
        .await;
    assert_eq!(resp.status(), 404);
}

/// Failed WebDAV authentications are throttled per client address, and a
/// successful request clears the counter so a working client is never locked
/// out by its own occasional typos.
#[tokio::test]
async fn test_webdav_failed_auth_is_throttled() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http_client();
    let key = gen_webdav_key(&client, base, &f.api_token, &f.repo_id).await;

    let bad_put = |path: &'static str| {
        let client = client.clone();
        let base = base.clone();
        let repo_id = f.repo_id.clone();
        let email = f.email.clone();
        async move {
            let m = Method::from_bytes(b"PUT").unwrap();
            client
                .request(m, dav_url(&base, &repo_id, path))
                .basic_auth(&email, Some("not-a-valid-webdav-key"))
                .body(b"x".to_vec())
                .send()
                .await
                .unwrap()
        }
    };

    let resp = webdav_put(&client, base, &f.repo_id, "/ok.txt", &f.email, &key, b"ok").await;
    assert_eq!(resp.status(), 201);

    // The fixture configures 30 failures per 5 minutes.
    for i in 0..30 {
        let resp = bad_put("/denied.txt").await;
        assert_eq!(
            resp.status(),
            401,
            "failure {i} should be an auth rejection"
        );
    }
    let resp = bad_put("/denied.txt").await;
    assert_eq!(
        resp.status(),
        429,
        "the address should be throttled after 30 failures"
    );

    // Correct credentials from the same address are throttled too — the limit
    // is per address, and only a *successful* request clears it.
    let resp = webdav_put(
        &client,
        base,
        &f.repo_id,
        "/later.txt",
        &f.email,
        &key,
        b"x",
    )
    .await;
    assert_eq!(resp.status(), 429);
}

/// Concurrent aggregation must not lose an item: `create`/`delete` append one row to
/// `activity_items` and bump the summary's count, so two calls in the same window used
/// to overwrite each other's read-then-write pair (the activity page then under-counts,
/// permanently).
#[tokio::test]
async fn concurrent_creates_are_all_aggregated() {
    const CALLS: usize = 8;

    let f = TestFixture::new().await;

    let mut tasks = Vec::new();
    for index in 0..CALLS {
        let db = f.server.db.clone();
        let repo_id = f.repo_id.clone();
        let user_id = f.user_id;
        tasks.push(tokio::spawn(async move {
            server::repository::activity_log::log_activity(
                db.as_ref(),
                &repo_id,
                "create",
                "file",
                &format!("/concurrent-{index}.txt"),
                user_id,
                None,
                Some(1),
                Some("0000000000000000000000000000000000000000"),
                None,
                None,
            )
            .await;
        }));
    }
    for task in tasks {
        task.await.expect("the logging task must not panic");
    }

    let rows = infra::entity::activity::Entity::find()
        .filter(infra::entity::activity::Column::RepoId.eq(&f.repo_id))
        .all(f.server.db.as_ref())
        .await
        .unwrap();
    let batch = rows
        .iter()
        .find(|row| row.op_type == "batch_create")
        .unwrap_or_else(|| panic!("expected one aggregated batch_create row, got {rows:?}"));
    assert_eq!(
        batch.item_count, CALLS as i32,
        "summary count must be exact"
    );
    let detail = infra::entity::activity_item::Entity::find()
        .filter(infra::entity::activity_item::Column::ActivityId.eq(batch.id))
        .all(f.server.db.as_ref())
        .await
        .unwrap();
    assert_eq!(
        detail.len(),
        CALLS,
        "an aggregated activity item was lost: {detail:?}"
    );
}

/// Log a Web UI session for `email`.
async fn ui_login(base_url: &str, email: &str, password: &str) -> reqwest::Client {
    let client = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap();
    let resp = client
        .post(format!("{base_url}/accounts/login/"))
        .form(&[("email", email), ("password", password)])
        .send()
        .await
        .unwrap();
    assert!(
        resp.status() == 302 || resp.status() == 200,
        "login for {email} failed with {}",
        resp.status()
    );
    client
}

/// AUD-UI-01: the Web activity page uses the same library visibility as the
/// activity API. A member of a shared library sees other members' operations,
/// not only their own; a non-member sees none of them.
#[tokio::test]
async fn test_ui_activities_page_shows_accessible_library_activity() {
    let f = TestFixture::new().await;
    let (user2_id, api_token2) = create_second_user(&f).await;
    common::add_repo_member(&f.server.db, &f.repo_id, user2_id, "rw").await;
    let _outsider_id = create_test_user(&f.server.db, "outsider@test.com", "password3").await;

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "owner-file.txt", b"owner")
        .await;
    assert_eq!(resp.status(), 200);
    let resp = f
        .client
        .upload_file(&api_token2, &f.repo_id, "/", "member-file.txt", b"member")
        .await;
    assert_eq!(resp.status(), 200);

    // The member's page shows the owner's upload and their own, like the API.
    let member = ui_login(&f.server.base_url, "user2@test.com", "password2").await;
    let html = member
        .get(format!("{}/activities/", f.server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("owner-file.txt"),
        "a member must see the owner's activity in the shared library"
    );
    assert!(
        html.contains("member-file.txt"),
        "a member must see their own activity too"
    );
    assert!(
        html.contains(&f.email),
        "the page names the member who performed the operation"
    );

    // The owner's page shows the member's upload as well.
    let owner = ui_login(&f.server.base_url, &f.email, &f.password).await;
    let html = owner
        .get(format!("{}/activities/", f.server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("member-file.txt"),
        "the owner must see the member's activity"
    );

    // The API for the same member reports the same library events.
    let resp = f
        .client
        .get("/api/v2.1/activities/?per_page=100", Some(&api_token2))
        .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let paths: Vec<&str> = body["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|ev| ev["path"].as_str())
        .collect();
    assert!(paths.contains(&"/owner-file.txt"), "{paths:?}");
    assert!(paths.contains(&"/member-file.txt"), "{paths:?}");

    // A signed-in user with no access to the library sees none of it.
    let outsider = ui_login(&f.server.base_url, "outsider@test.com", "password3").await;
    let html = outsider
        .get(format!("{}/activities/", f.server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!html.contains("owner-file.txt"), "outsider must not see it");
    assert!(
        !html.contains("member-file.txt"),
        "outsider must not see it"
    );
}

/// AUD-UI-01: the Web feed paginates over the visible set instead of stopping
/// at a fixed 50 rows, and accepts the same repo_id/op_user filters as the API.
#[tokio::test]
async fn test_ui_activities_page_paginates_and_filters() {
    let f = TestFixture::new().await;
    let now = chrono::Utc::now().timestamp();
    for i in 0..30i32 {
        infra::entity::activity::ActiveModel {
            id: sea_orm::NotSet,
            repo_id: Set(f.repo_id.clone()),
            commit_id: Set("0000000000000000000000000000000000000000".to_string()),
            op_type: Set("create".to_string()),
            obj_type: Set("file".to_string()),
            path: Set(format!("/bulk-{i}.txt")),
            old_path: Set(None),
            user_id: Set(f.user_id),
            created_at: Set(now + 100 + i as i64),
            detail: Set("{}".to_string()),
            item_count: Set(0),
            group_kind: Set("session".to_string()),
        }
        .insert(f.server.db.as_ref())
        .await
        .unwrap();
    }

    let owner = ui_login(&f.server.base_url, &f.email, &f.password).await;
    let page1 = owner
        .get(format!("{}/activities/", f.server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page1.contains("bulk-29.txt"), "newest event is on page 1");
    assert!(page1.contains("page=2"), "page 1 links to the next page");
    assert!(
        !page1.contains("bulk-0.txt"),
        "the oldest bulk event is beyond the first page"
    );

    let page2 = owner
        .get(format!("{}/activities/?page=2", f.server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page2.contains("bulk-0.txt"), "page 2 reaches older events");
    assert!(page2.contains("page=1"), "page 2 links back to page 1");
    assert!(
        !page2.contains("bulk-29.txt"),
        "the newest event is not repeated on page 2"
    );

    // Filters are accepted on the page just like on the API.
    let filtered = owner
        .get(format!(
            "{}/activities/?repo_id=missing-library",
            f.server.base_url
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!filtered.contains("bulk-29.txt"));

    let by_operator = owner
        .get(format!(
            "{}/activities/?op_user=test%40example.com",
            f.server.base_url
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(by_operator.contains("bulk-29.txt"));
    assert!(
        by_operator.contains("activities/?page=2&op_user=test%40example.com"),
        "pagination links keep the active filter"
    );
}

/// D-27: activities are a retention-bounded live feed. Rows older than the
/// retention window are pruned with their detail rows; newer rows survive.
#[tokio::test]
async fn test_activity_retention_prunes_only_rows_past_the_window() {
    let f = TestFixture::new().await;
    let now = chrono::Utc::now().timestamp();
    let day = 86_400i64;
    let old = infra::entity::activity::ActiveModel {
        id: sea_orm::NotSet,
        repo_id: Set(f.repo_id.clone()),
        commit_id: Set("0000000000000000000000000000000000000000".to_string()),
        op_type: Set("create".to_string()),
        obj_type: Set("file".to_string()),
        path: Set("/expired.txt".to_string()),
        old_path: Set(None),
        user_id: Set(f.user_id),
        created_at: Set(now - 91 * day),
        detail: Set("{}".to_string()),
        item_count: Set(1),
        group_kind: Set("session".to_string()),
    }
    .insert(f.server.db.as_ref())
    .await
    .unwrap();
    infra::entity::activity_item::ActiveModel {
        id: sea_orm::NotSet,
        activity_id: Set(old.id),
        path: Set("/expired.txt".to_string()),
        old_path: Set(None),
        size: Set(Some(1)),
        obj_id: Set(None),
        merge: Set(false),
        merge_kept: Set(false),
    }
    .insert(f.server.db.as_ref())
    .await
    .unwrap();
    let recent = infra::entity::activity::ActiveModel {
        id: sea_orm::NotSet,
        repo_id: Set(f.repo_id.clone()),
        commit_id: Set("0000000000000000000000000000000000000000".to_string()),
        op_type: Set("create".to_string()),
        obj_type: Set("file".to_string()),
        path: Set("/recent.txt".to_string()),
        old_path: Set(None),
        user_id: Set(f.user_id),
        created_at: Set(now - 89 * day),
        detail: Set("{}".to_string()),
        item_count: Set(0),
        group_kind: Set("session".to_string()),
    }
    .insert(f.server.db.as_ref())
    .await
    .unwrap();

    let removed = server::service::activity::prune_activities(&f.server.repos, now)
        .await
        .unwrap();
    assert_eq!(removed, 1, "only the row past 90 days is pruned");
    assert!(
        infra::entity::activity::Entity::find_by_id(old.id)
            .one(f.server.db.as_ref())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        infra::entity::activity_item::Entity::find()
            .filter(infra::entity::activity_item::Column::ActivityId.eq(old.id))
            .all(f.server.db.as_ref())
            .await
            .unwrap()
            .is_empty(),
        "detail rows cascade with their activity"
    );
    assert!(
        infra::entity::activity::Entity::find_by_id(recent.id)
            .one(f.server.db.as_ref())
            .await
            .unwrap()
            .is_some(),
        "a row inside the retention window is kept"
    );
}

/// D-27: public libraries stay out of the activity feed. A library marked
/// `public` is readable by every account, but its activity is only shown to
/// owners and members; other accounts get no events or page rows for it.
#[tokio::test]
async fn test_public_library_activity_is_not_broadcast_to_every_account() {
    let f = TestFixture::new().await;
    let _reader_id = create_test_user(&f.server.db, "reader@test.com", "password3").await;
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "public-file.txt", b"public")
        .await;
    assert_eq!(resp.status(), 200);
    f.server
        .db
        .execute_unprepared(&format!(
            "UPDATE repos SET visibility = 'public' WHERE id = '{}'",
            f.repo_id
        ))
        .await
        .unwrap();

    let login = f.client.login("reader@test.com", "password3").await;
    assert_eq!(login.status(), 200);
    let body: Value = login.json().await.unwrap();
    let reader_token = body["token"].as_str().unwrap().to_string();
    let resp = f
        .client
        .get("/api/v2.1/activities/", Some(&reader_token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let events = body["events"].as_array().unwrap();
    assert!(
        !events.iter().any(|e| e["repo_id"] == f.repo_id),
        "a non-member must not see a public library's activity: {events:?}"
    );

    let reader = ui_login(&f.server.base_url, "reader@test.com", "password3").await;
    let html = reader
        .get(format!("{}/activities/", f.server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!html.contains("public-file.txt"));

    // The owner still sees the library's own activity.
    let (events, _) = get_activities(&f, 1, 50).await;
    assert!(events.iter().any(|e| e["path"] == "/public-file.txt"));
}

/// D-27: the feed is not an audit log. Deleting a user removes their activity
/// from every library's feed, including libraries owned by other accounts;
/// the library's own events and other members' events remain.
#[tokio::test]
async fn test_deleting_a_user_removes_their_activity_from_other_libraries() {
    let f = TestFixture::new().await;
    let (user2_id, api_token2) = create_second_user(&f).await;
    common::add_repo_member(&f.server.db, &f.repo_id, user2_id, "rw").await;
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "owner-file.txt", b"o")
        .await;
    assert_eq!(resp.status(), 200);
    let resp = f
        .client
        .upload_file(&api_token2, &f.repo_id, "/", "member-file.txt", b"m")
        .await;
    assert_eq!(resp.status(), 200);
    let (events, _) = get_activities(&f, 1, 50).await;
    assert!(
        events.iter().any(|e| e["path"] == "/member-file.txt"),
        "the member's operation is in the shared feed before deletion"
    );

    common::create_test_admin(&f.server.db, "root@test.local", "password123").await;
    let login = f.client.login("root@test.local", "password123").await;
    assert_eq!(login.status(), 200);
    let body: Value = login.json().await.unwrap();
    let admin_token = body["token"].as_str().unwrap().to_string();
    let resp = f
        .client
        .delete("/api/v2.1/admin/users/user2@test.com/", Some(&admin_token))
        .await;
    assert_eq!(resp.status(), 200, "delete user failed");

    let (events, _) = get_activities(&f, 1, 50).await;
    assert!(
        !events.iter().any(|e| e["path"] == "/member-file.txt"),
        "the deleted user's activity is removed from the other account's library: {events:?}"
    );
    assert!(
        events.iter().any(|e| e["path"] == "/owner-file.txt"),
        "the library's other activity remains"
    );

    let owner = ui_login(&f.server.base_url, &f.email, &f.password).await;
    let html = owner
        .get(format!("{}/activities/", f.server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!html.contains("member-file.txt"));
    assert!(html.contains("owner-file.txt"));
}
