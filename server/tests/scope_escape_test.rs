//! Scope-escape table: every account-wide route that carries a repository id in
//! its query or body must refuse a bound key's out-of-scope library.

use crate::common::TestFixture;
use serde_json::{Value, json};

async fn second_repo(f: &TestFixture) -> String {
    let resp = f.client.create_repo(&f.api_token, "second").await;
    assert_eq!(resp.status(), 200);
    resp.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn scoped_key(f: &TestFixture, capabilities: &[&str]) -> String {
    let body = json!({
        "name": "scope-escape",
        "capabilities": capabilities,
        "all_repos": false,
        "repo_permissions": [{"repo_id": f.repo_id, "permission": "rw"}],
        "expires_in_days": 7,
    });
    let resp = f
        .client
        .post_json("/api/keys/", Some(&f.api_token), &body)
        .await;
    assert_eq!(resp.status(), 200);
    resp.json::<Value>().await.unwrap()["key"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn body_and_query_repository_ids_cannot_escape_a_bound_key() {
    let f = TestFixture::new().await;
    let other = second_repo(&f).await;
    let key = scoped_key(
        &f,
        &[
            "library.read",
            "library.delete",
            "file.read",
            "share_link.read",
            "share_link.write",
            "upload_link.read",
            "upload_link.write",
            "star.read",
            "star.write",
            "activity.read",
            "search.read",
            "search.write",
            "search.reindex",
        ],
    )
    .await;

    for path in [
        format!("/api/v2.1/search-file/?repo_id={other}&q=anything"),
        format!("/api/v2.1/smart-link/?repo_id={other}&path=/"),
        format!("/api/v2.1/share-links/?repo_id={other}&path=/"),
        format!("/api/v2.1/upload-links/?repo_id={other}&path=/"),
    ] {
        let resp = f.client.get(&path, Some(&key)).await;
        assert_eq!(resp.status(), 403, "{path} leaked another library");
    }

    let resp = f
        .client
        .get(
            &format!("/api2/search/?q=anything&search_repo={other}"),
            Some(&key),
        )
        .await;
    // A key bound to other libraries is rejected for a named library it cannot
    // read, rather than silently returning an empty page.
    assert_eq!(resp.status(), 403);

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/activities/?repo_id={other}"),
            Some(&key),
        )
        .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.json::<Value>().await.unwrap()["events"],
        json!([]),
        "activity feed crossed the key scope"
    );

    for body in [
        json!({"repo_id": other, "path": "/"}),
        json!({"repo_id": other, "path": "/", "share_type": "personal"}),
    ] {
        let resp = f
            .client
            .post_json("/api/v2.1/share-links/", Some(&key), &body)
            .await;
        assert_eq!(resp.status(), 403, "share link for another library");
        let resp = f
            .client
            .post_json("/api/v2.1/upload-links/", Some(&key), &body)
            .await;
        assert_eq!(resp.status(), 403, "upload link for another library");
    }

    let resp = f
        .client
        .post_json(
            "/api/v2.1/starred-items/",
            Some(&key),
            &json!({"repo_id": other, "path": "/"}),
        )
        .await;
    assert_eq!(resp.status(), 403, "star for another library");

    let resp = f
        .client
        .post_json("/api/reindex/", Some(&key), &json!({"repo_id": other}))
        .await;
    assert_eq!(resp.status(), 403, "reindex for another library");

    let resp = f
        .client
        .post_json(
            "/api/index-file-text/",
            Some(&key),
            &json!({"repo_id": other, "path": "/x.txt", "text": "x"}),
        )
        .await;
    assert_eq!(resp.status(), 403, "index text for another library");

    let resp = f
        .client
        .post_json(
            "/api/v2.1/deleted-repos/",
            Some(&key),
            &json!({"repo_id": other}),
        )
        .await;
    assert_eq!(resp.status(), 403, "restore for another library");

    let resp = f
        .client
        .delete("/api/v2.1/deleted-repos/", Some(&key))
        .await;
    assert_eq!(resp.status(), 200);
}
