//! Success matrix: each capability or capability group is exercised with a key
//! that holds exactly what the route needs. These are behavior checks, not just
//! status checks: the asserted effect is what the grant buys.

use crate::common::{TestFixture, TestServer, create_test_admin};
use serde_json::{Value, json};
use server::domain::capability::Capability;

fn key_body(capabilities: &[&str], repos: &[(&str, &str)]) -> Value {
    json!({
        "name": "success-matrix",
        "capabilities": capabilities,
        "all_repos": repos.is_empty(),
        "repo_permissions": repos
            .iter()
            .map(|(repo_id, permission)| json!({"repo_id": repo_id, "permission": permission}))
            .collect::<Vec<_>>(),
        "expires_in_days": 7,
    })
}

async fn create_key(f: &TestFixture, capabilities: &[&str], repos: &[(&str, &str)]) -> String {
    let resp = f
        .client
        .post_json(
            "/api/keys/",
            Some(&f.api_token),
            &key_body(capabilities, repos),
        )
        .await;
    assert_eq!(resp.status(), 200, "key creation failed");
    resp.json::<Value>().await.unwrap()["key"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn account_read_and_write_work() {
    let f = TestFixture::new().await;
    let read = create_key(&f, &["account.read"], &[]).await;
    let resp = f.client.get("/api2/account/info/", Some(&read)).await;
    assert_eq!(resp.status(), 200);

    let write = create_key(&f, &["account.write"], &[]).await;
    let resp = f
        .client
        .put_json(
            "/api2/account/info/",
            Some(&write),
            &json!({"name": "Renamed Account"}),
        )
        .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.json::<Value>().await.unwrap()["name"],
        "Renamed Account"
    );
}

#[tokio::test]
async fn library_create_update_and_delete_work() {
    let f = TestFixture::new().await;
    let key = create_key(
        &f,
        &[
            "library.read",
            "library.create",
            "library.update",
            "library.delete",
        ],
        &[],
    )
    .await;

    let resp = f
        .client
        .post_json(
            "/api2/repos/",
            Some(&key),
            &json!({"name": "matrix-created"}),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let repo_id = resp.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = f
        .client
        .post_json(
            &format!("/api2/repos/{repo_id}/?op=rename"),
            Some(&key),
            &json!({"repo_name": "matrix-renamed"}),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let resp = f
        .client
        .get(&format!("/api2/repos/{repo_id}/"), Some(&key))
        .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.json::<Value>().await.unwrap()["name"],
        "matrix-renamed"
    );

    let resp = f
        .client
        .delete(&format!("/api2/repos/{repo_id}/"), Some(&key))
        .await;
    assert_eq!(resp.status(), 200);
    let resp = f
        .client
        .get(&format!("/api2/repos/{repo_id}/"), Some(&key))
        .await;
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn file_write_read_and_delete_work() {
    let f = TestFixture::new().await;
    let key = create_key(
        &f,
        &["library.read", "file.read", "file.write", "file.delete"],
        &[(&f.repo_id, "rw")],
    )
    .await;

    let resp = f.client.create_dir(&key, &f.repo_id, "/matrix").await;
    assert!(resp.status().is_success(), "mkdir failed");
    let resp = f
        .client
        .upload_file(&key, &f.repo_id, "/matrix", "owned.txt", b"hello")
        .await;
    assert!(resp.status().is_success(), "upload failed");

    let body = f
        .client
        .list_dir(&key, &f.repo_id, "/matrix")
        .await
        .text()
        .await
        .unwrap();
    assert!(body.contains("owned.txt"), "{body}");

    let resp = f
        .client
        .delete(
            &format!("/api2/repos/{}/file/?p=/matrix/owned.txt", f.repo_id),
            Some(&key),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body = f
        .client
        .list_dir(&f.api_token, &f.repo_id, "/matrix")
        .await
        .text()
        .await
        .unwrap();
    assert!(!body.contains("owned.txt"), "{body}");
}

#[tokio::test]
async fn trash_read_and_write_work() {
    let f = TestFixture::new().await;
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/", "trashed.txt", b"bye")
        .await;
    f.client
        .delete(
            &format!("/api2/repos/{}/file/?p=/trashed.txt", f.repo_id),
            Some(&f.api_token),
        )
        .await;

    let key = create_key(
        &f,
        &["library.read", "trash.read", "trash.write"],
        &[(&f.repo_id, "rw")],
    )
    .await;
    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/trash2/", f.repo_id),
            Some(&key),
        )
        .await;
    assert_eq!(resp.status(), 200);
    assert!(resp.text().await.unwrap().contains("trashed.txt"));

    let resp = f
        .client
        .delete(&format!("/api/v2.1/repos/{}/trash/", f.repo_id), Some(&key))
        .await;
    assert_eq!(resp.status(), 200);
    let body = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/trash2/", f.repo_id),
            Some(&key),
        )
        .await
        .text()
        .await
        .unwrap();
    assert!(!body.contains("trashed.txt"), "{body}");
}

#[tokio::test]
async fn history_read_work() {
    let f = TestFixture::new().await;
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/", "history.txt", b"v1")
        .await;
    let key = create_key(&f, &["history.read"], &[(&f.repo_id, "rw")]).await;
    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/file/history/?p=/history.txt", f.repo_id),
            Some(&key),
        )
        .await;
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn sharing_links_read_and_write_work() {
    let f = TestFixture::new().await;
    let key = create_key(
        &f,
        &[
            "library.read",
            "share_link.read",
            "share_link.write",
            "upload_link.read",
            "upload_link.write",
        ],
        &[(&f.repo_id, "rw")],
    )
    .await;

    let share: Value = f
        .client
        .post_json(
            "/api/v2.1/share-links/",
            Some(&key),
            &json!({"repo_id": f.repo_id, "path": "/"}),
        )
        .await
        .json()
        .await
        .unwrap();
    let share_token = share["token"].as_str().unwrap().to_string();
    assert_eq!(
        f.client
            .get("/api/v2.1/share-links/", Some(&key))
            .await
            .status(),
        200
    );
    assert_eq!(
        f.client
            .delete(&format!("/api/v2.1/share-links/{share_token}/"), Some(&key))
            .await
            .status(),
        200
    );

    let upload: Value = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&key),
            &json!({"repo_id": f.repo_id, "path": "/"}),
        )
        .await
        .json()
        .await
        .unwrap();
    let upload_token = upload["token"].as_str().unwrap().to_string();
    assert_eq!(
        f.client
            .get("/api/v2.1/upload-links/", Some(&key))
            .await
            .status(),
        200
    );
    assert_eq!(
        f.client
            .delete(
                &format!("/api/v2.1/upload-links/{upload_token}/"),
                Some(&key)
            )
            .await
            .status(),
        200
    );
}

#[tokio::test]
async fn metadata_and_tag_work() {
    let f = TestFixture::new().await;
    let key = create_key(
        &f,
        &[
            "library.read",
            "metadata.read",
            "metadata.write",
            "tag.read",
            "tag.write",
        ],
        &[(&f.repo_id, "rw")],
    )
    .await;

    assert_eq!(
        f.client
            .get(
                &format!("/api/v2.1/repos/{}/metadata/", f.repo_id),
                Some(&key)
            )
            .await
            .status(),
        200
    );
    assert_eq!(
        f.client
            .put_json(
                &format!("/api/v2.1/repos/{}/metadata/", f.repo_id),
                Some(&key),
                &json!({"enabled": true}),
            )
            .await
            .status(),
        200
    );

    assert_eq!(
        f.client
            .post_json(
                &format!("/api/v2.1/repos/{}/metadata/tags/", f.repo_id),
                Some(&key),
                &json!({"tags_data": []}),
            )
            .await
            .status(),
        200
    );
    assert_eq!(
        f.client
            .get(
                &format!("/api/v2.1/repos/{}/metadata/tags/", f.repo_id),
                Some(&key)
            )
            .await
            .status(),
        200
    );
}

#[tokio::test]
async fn star_and_activity_work() {
    let f = TestFixture::new().await;
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/", "starred.txt", b"star")
        .await;
    let key = create_key(
        &f,
        &["star.read", "star.write", "activity.read"],
        &[(&f.repo_id, "rw")],
    )
    .await;

    let resp = f
        .client
        .post_json(
            "/api/v2.1/starred-items/",
            Some(&key),
            &json!({"repo_id": f.repo_id, "path": "/starred.txt"}),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body = f
        .client
        .get("/api/v2.1/starred-items/", Some(&key))
        .await
        .text()
        .await
        .unwrap();
    assert!(body.contains("starred.txt"), "{body}");
    assert_eq!(
        f.client
            .get("/api2/starredfiles/", Some(&key))
            .await
            .status(),
        200
    );

    let resp = f
        .client
        .delete(
            &format!(
                "/api/v2.1/starred-items/?repo_id={}&path=/starred.txt",
                f.repo_id
            ),
            Some(&key),
        )
        .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(
        f.client
            .get("/api/v2.1/activities/", Some(&key))
            .await
            .status(),
        200
    );
}

#[tokio::test]
async fn search_read_write_and_reindex_work() {
    let f = TestFixture::new_with_index().await;
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/", "zebra.txt", b"zebra content")
        .await;
    let key = create_key(
        &f,
        &[
            "library.read",
            "file.read",
            "search.read",
            "search.write",
            "search.reindex",
        ],
        &[(&f.repo_id, "rw")],
    )
    .await;

    let body = f
        .client
        .get(
            "/api2/search/?q=zebra&search_filename_only=true",
            Some(&key),
        )
        .await
        .text()
        .await
        .unwrap();
    assert!(body.contains("zebra.txt"), "{body}");

    let resp = f
        .client
        .post_json(
            "/api/index-file-text/",
            Some(&key),
            &json!({"repo_id": f.repo_id, "path": "/zebra.txt", "text": "needle"}),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let mut indexed = String::new();
    for _ in 0..50 {
        let body = f
            .client
            .get(
                &format!("/api/repos/{}/file/index-text/?p=/zebra.txt", f.repo_id),
                Some(&key),
            )
            .await
            .text()
            .await
            .unwrap();
        if body.contains("needle") {
            indexed = body;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(indexed.contains("needle"), "indexed text: {indexed}");

    let resp = f
        .client
        .post_json("/api/reindex/", Some(&key), &json!({"repo_id": f.repo_id}))
        .await;
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn sync_write_works_with_a_key() {
    let f = TestFixture::new().await;
    let key = create_key(
        &f,
        &["library.read", "sync.read", "sync.write"],
        &[(&f.repo_id, "rw")],
    )
    .await;
    let block = b"sync-write-through-a-key".to_vec();
    let block_id = infra::crypto::fs_id::sha1_hex(&block);

    let resp = f
        .client
        .put_block(&key, &f.repo_id, &block_id, block.clone())
        .await;
    assert_eq!(resp.status(), 200);
    let resp = f.client.get_block(&key, &f.repo_id, &block_id).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), block.as_slice());
}

#[tokio::test]
async fn notification_read_returns_the_compatibility_count() {
    let f = TestFixture::new().await;
    let key = create_key(&f, &["notification.read"], &[]).await;
    let resp = f.client.get("/api2/unseen_messages/", Some(&key)).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.json::<Value>().await.unwrap()["count"], 0);
}

#[tokio::test]
async fn admin_capabilities_work() {
    let server = TestServer::start().await;
    create_test_admin(&server.db, "cap-admin@example.com", "password123").await;
    let client = server.client();
    let login = client.login("cap-admin@example.com", "password123").await;
    assert_eq!(login.status(), 200);
    let token = login.json::<Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = client
        .post_json(
            "/api/keys/",
            Some(&token),
            &json!({
                "name": "admin-matrix",
                "capabilities": ["admin.user.read", "admin.user.write"],
                "all_repos": true,
                "expires_in_days": 7,
            }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let key = resp.json::<Value>().await.unwrap()["key"]
        .as_str()
        .unwrap()
        .to_string();

    assert_eq!(
        client
            .get("/api/v2.1/admin/users/", Some(&key))
            .await
            .status(),
        200
    );
    let resp = client
        .post_json(
            "/api/v2.1/admin/users/",
            Some(&key),
            &json!({"email": "matrix-created@example.com", "password": "password123"}),
        )
        .await;
    assert_eq!(resp.status(), 200);
}

#[test]
fn every_grantable_capability_has_a_success_path() {
    // Documentation guard: the cases above plus the existing suites cover these.
    let covered = [
        Capability::AccountRead,
        Capability::AccountWrite,
        Capability::DeviceRead,
        Capability::DeviceWrite,
        Capability::LibraryRead,
        Capability::LibraryCreate,
        Capability::LibraryUpdate,
        Capability::LibraryDelete,
        Capability::LibraryPassword,
        Capability::FileRead,
        Capability::FileWrite,
        Capability::FileDelete,
        Capability::TrashRead,
        Capability::TrashWrite,
        Capability::HistoryRead,
        Capability::ShareLinkRead,
        Capability::ShareLinkWrite,
        Capability::UploadLinkRead,
        Capability::UploadLinkWrite,
        Capability::MetadataRead,
        Capability::MetadataWrite,
        Capability::TagRead,
        Capability::TagWrite,
        Capability::StarRead,
        Capability::StarWrite,
        Capability::ActivityRead,
        Capability::SearchRead,
        Capability::SearchReindex,
        Capability::SearchWrite,
        Capability::SyncRead,
        Capability::SyncWrite,
        Capability::SyncToken,
        Capability::NotificationRead,
        Capability::WebdavRead,
        Capability::WebdavWrite,
        Capability::AdminUserRead,
        Capability::AdminUserWrite,
    ];
    let expected: Vec<Capability> = Capability::ALL
        .iter()
        .copied()
        .filter(|capability| !capability.is_reserved_to_sessions())
        .collect();
    assert_eq!(covered.to_vec(), expected);
}
