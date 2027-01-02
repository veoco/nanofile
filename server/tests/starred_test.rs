use crate::common;

use common::TestFixture;

/// Upload a small file to a repo.
async fn upload_file(f: &TestFixture, name: &str) {
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", name, b"content")
        .await;
    assert_eq!(
        resp.status(),
        200,
        "upload {} failed: {:?}",
        name,
        resp.text().await
    );
}

/// Create a subdirectory.
async fn create_subdir(f: &TestFixture, path: &str) {
    let resp = f.client.create_dir(&f.api_token, &f.repo_id, path).await;
    // seahub answers 201 Created for mkdir.
    assert_eq!(
        resp.status(),
        201,
        "mkdir {} failed: {:?}",
        path,
        resp.text().await
    );
}

#[tokio::test]
async fn test_starred_files_empty() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .get("/api2/starredfiles/", Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn test_starred_files_unauthorized() {
    let f = TestFixture::new().await;

    let resp = f.client.get("/api2/starredfiles/", None).await;
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn test_v21_starred_items_star_and_unstar() {
    let f = TestFixture::new().await;

    upload_file(&f, "star-me.txt").await;

    let resp = f
        .client
        .post_json(
            "/api/v2.1/starred-items/",
            Some(&f.api_token),
            &serde_json::json!({"repo_id": f.repo_id, "path": "/star-me.txt"}),
        )
        .await;
    assert_eq!(resp.status(), 200, "star failed: {:?}", resp.text().await);

    let resp = f
        .client
        .get("/api/v2.1/starred-items/", Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let items = body["starred_item_list"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["repo_id"], f.repo_id);
    assert_eq!(items[0]["path"], "/star-me.txt");

    let resp = f
        .client
        .get("/api2/starredfiles/", Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let legacy: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(legacy.as_array().unwrap().len(), 1);

    let resp = f
        .client
        .unstar_item(&f.api_token, &f.repo_id, "/star-me.txt")
        .await;
    assert_eq!(resp.status(), 200);

    let resp = f.client.list_starred(&f.api_token).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["starred_item_list"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn test_star_directory() {
    let f = TestFixture::new().await;
    create_subdir(&f, "/subdir").await;

    let resp = f
        .client
        .star_item(&f.api_token, &f.repo_id, "/subdir/")
        .await;
    assert_eq!(
        resp.status(),
        200,
        "star dir failed: {:?}",
        resp.text().await
    );

    let body: serde_json::Value = f
        .client
        .list_starred(&f.api_token)
        .await
        .json()
        .await
        .unwrap();
    let items = body["starred_item_list"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["is_dir"], true);
    assert_eq!(items[0]["path"], "/subdir");
    assert_eq!(items[0]["obj_name"], "subdir");
}

#[tokio::test]
async fn test_star_root_repo() {
    let f = TestFixture::new().await;

    let resp = f.client.star_item(&f.api_token, &f.repo_id, "/").await;
    assert_eq!(
        resp.status(),
        200,
        "star root failed: {:?}",
        resp.text().await
    );

    let body: serde_json::Value = f
        .client
        .list_starred(&f.api_token)
        .await
        .json()
        .await
        .unwrap();
    let items = body["starred_item_list"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item["path"], "/");
    assert_eq!(item["is_dir"], true);
    assert_eq!(item["obj_name"], item["repo_name"]);
}

#[tokio::test]
async fn test_star_nonexistent_path() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .star_item(&f.api_token, &f.repo_id, "/nonexistent.txt")
        .await;
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn test_star_nonexistent_repo() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .star_item(
            &f.api_token,
            "0000000000000000000000000000000000000000",
            "/file.txt",
        )
        .await;
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn test_star_duplicate() {
    let f = TestFixture::new().await;
    upload_file(&f, "dup.txt").await;

    let resp = f
        .client
        .star_item(&f.api_token, &f.repo_id, "/dup.txt")
        .await;
    assert_eq!(resp.status(), 200);

    let resp = f
        .client
        .star_item(&f.api_token, &f.repo_id, "/dup.txt")
        .await;
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = f
        .client
        .list_starred(&f.api_token)
        .await
        .json()
        .await
        .unwrap();
    let items = body["starred_item_list"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["path"], "/dup.txt");
}

#[tokio::test]
async fn test_unstar_nonexistent() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .unstar_item(&f.api_token, &f.repo_id, "/no-such-file.txt")
        .await;
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn test_star_unauthorized() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .post_json(
            "/api/v2.1/starred-items/",
            None,
            &serde_json::json!({"repo_id": f.repo_id, "path": "/file.txt"}),
        )
        .await;
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn test_star_multipart() {
    let f = TestFixture::new().await;
    upload_file(&f, "multi.txt").await;

    let form = reqwest::multipart::Form::new()
        .text("repo_id", f.repo_id.clone())
        .text("path", "/multi.txt");
    let resp = f
        .client
        .post_multipart("/api/v2.1/starred-items/", Some(&f.api_token), form)
        .await;
    assert_eq!(
        resp.status(),
        200,
        "multipart star failed: {:?}",
        resp.text().await
    );
}

#[tokio::test]
async fn test_star_file_in_subdir() {
    let f = TestFixture::new().await;
    create_subdir(&f, "/sub").await;

    let resp = f
        .client
        .post_json(
            &format!("/api/v2.1/repos/{}/file/", f.repo_id),
            Some(&f.api_token),
            &serde_json::json!({"p": "/sub/deep.txt"}),
        )
        .await;
    assert_eq!(resp.status(), 200);

    let resp = f
        .client
        .star_item(&f.api_token, &f.repo_id, "/sub/deep.txt")
        .await;
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = f
        .client
        .list_starred(&f.api_token)
        .await
        .json()
        .await
        .unwrap();
    let items = body["starred_item_list"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["path"], "/sub/deep.txt");
    assert_eq!(items[0]["obj_name"], "deep.txt");
}

#[tokio::test]
async fn test_star_response_fields() {
    let f = TestFixture::new().await;
    upload_file(&f, "field-test.txt").await;

    let resp = f
        .client
        .star_item(&f.api_token, &f.repo_id, "/field-test.txt")
        .await;
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = f
        .client
        .list_starred(&f.api_token)
        .await
        .json()
        .await
        .unwrap();
    let item = &body["starred_item_list"].as_array().unwrap()[0];

    assert_eq!(item["repo_id"], f.repo_id);
    assert!(!item["repo_name"].as_str().unwrap_or("").is_empty());
    assert_eq!(item["path"], "/field-test.txt");
    assert_eq!(item["obj_name"], "field-test.txt");
    assert_eq!(item["is_dir"], false);
    assert!(
        !item["mtime"].as_str().unwrap_or("").is_empty(),
        "mtime should be a non-empty ISO string"
    );
    assert_eq!(item["deleted"], false);
    assert_eq!(item["user_email"], f.email);
    assert!(!item["user_name"].as_str().unwrap_or("").is_empty());
    assert_eq!(item["repo_encrypted"], false);
}

#[tokio::test]
async fn test_star_deleted_repo() {
    let f = TestFixture::new().await;
    upload_file(&f, "gone.txt").await;
    f.client
        .star_item(&f.api_token, &f.repo_id, "/gone.txt")
        .await;

    let body: serde_json::Value = f
        .client
        .list_starred(&f.api_token)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(body["starred_item_list"].as_array().unwrap().len(), 1);

    let resp = f.client.delete_repo(&f.api_token, &f.repo_id).await;
    assert_eq!(
        resp.status(),
        200,
        "delete repo failed: {:?}",
        resp.text().await
    );

    let body: serde_json::Value = f
        .client
        .list_starred(&f.api_token)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(body["starred_item_list"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn test_star_legacy_list_after_star() {
    let f = TestFixture::new().await;
    upload_file(&f, "legacy.txt").await;

    f.client
        .star_item(&f.api_token, &f.repo_id, "/legacy.txt")
        .await;

    let resp = f
        .client
        .get("/api2/starredfiles/", Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let legacy: serde_json::Value = resp.json().await.unwrap();
    let items = legacy.as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["repo_id"], f.repo_id);
    assert_eq!(items[0]["is_dir"], false);
}

#[tokio::test]
async fn test_v21_star_sort_order() {
    let f = TestFixture::new().await;
    create_subdir(&f, "/a").await;
    upload_file(&f, "first.txt").await;
    upload_file(&f, "second.txt").await;

    // Star in order: second.txt, /a/, first.txt
    // Use 1-second delays because created_at has second granularity
    f.client
        .star_item(&f.api_token, &f.repo_id, "/second.txt")
        .await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    f.client.star_item(&f.api_token, &f.repo_id, "/a/").await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    f.client
        .star_item(&f.api_token, &f.repo_id, "/first.txt")
        .await;

    let body: serde_json::Value = f
        .client
        .list_starred(&f.api_token)
        .await
        .json()
        .await
        .unwrap();
    let items = body["starred_item_list"].as_array().unwrap();
    assert_eq!(items.len(), 3);

    // Items are grouped: repos → folders → files. Each group sorted by mtime desc.
    // Our items: "first.txt" (file), "second.txt" (file), "/a/" (dir after uploads).
    // Expected order: ["a/" (folder), "first.txt" or "second.txt" (files)]
    let names: Vec<&str> = items
        .iter()
        .map(|i| i["obj_name"].as_str().unwrap_or(""))
        .collect();
    eprintln!("sort order names: {:?}", names);

    assert_eq!(
        items[0]["obj_name"], "a",
        "expected directory first in grouped output"
    );
    assert_eq!(items[0]["is_dir"], true);
    assert_eq!(items[1]["is_dir"], false);
    assert_eq!(items[2]["is_dir"], false);
}

#[tokio::test]
async fn test_ui_starred_page() {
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
        .get(format!("{}/starred/", f.server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "starred page failed: {:?}",
        resp.text().await
    );
    let html = resp.text().await.unwrap();
    assert!(
        html.contains("Starred"),
        "page should contain 'Starred', got first 300 chars: {:?}",
        &html[..html.len().min(300)]
    );
}

#[tokio::test]
async fn test_ui_unstar_form() {
    let f = TestFixture::new().await;
    upload_file(&f, "ui-unstar.txt").await;
    f.client
        .star_item(&f.api_token, &f.repo_id, "/ui-unstar.txt")
        .await;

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

    let _ = f
        .client
        .delete(
            &format!(
                "/api/v2.1/starred-items/?repo_id={}&path=/ui-unstar.txt",
                f.repo_id
            ),
            Some(&f.api_token),
        )
        .await;

    let body: serde_json::Value = f
        .client
        .list_starred(&f.api_token)
        .await
        .json()
        .await
        .unwrap();
    assert!(body["starred_item_list"].as_array().unwrap().is_empty());
}

/// Starred rows are the user's own bookkeeping and outlive membership, so the
/// listing must intersect them with the libraries the caller can still access.
/// Without this, a member who was removed from a library keeps an ongoing oracle
/// on it: the response reports the library's name, encryption flag, per-file
/// path, modification time and whether the file still exists.
#[tokio::test]
async fn test_starred_items_are_filtered_by_current_access() {
    let f = TestFixture::new().await;
    upload_file(&f, "shared-star.txt").await;

    let resp = f
        .client
        .post_json(
            "/api/v2.1/starred-items/",
            Some(&f.api_token),
            &serde_json::json!({"repo_id": f.repo_id, "path": "/shared-star.txt"}),
        )
        .await;
    assert_eq!(resp.status(), 200, "owner star failed");

    let starrer_id =
        common::create_test_user(f.server.db.as_ref(), "starrer@example.com", "password").await;
    common::add_repo_member(f.server.db.as_ref(), &f.repo_id, starrer_id, "rw").await;
    let resp = f.client.login("starrer@example.com", "password").await;
    let member_token = resp.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = f
        .client
        .post_json(
            "/api/v2.1/starred-items/",
            Some(&member_token),
            &serde_json::json!({"repo_id": f.repo_id, "path": "/shared-star.txt"}),
        )
        .await;
    assert_eq!(resp.status(), 200, "starring failed");

    let starred_repos = |token: &str| {
        let base = f.server.base_url.clone();
        let token = token.to_string();
        async move {
            let client = reqwest::Client::new();
            let resp = client
                .get(format!("{base}/api/v2.1/starred-items/"))
                .bearer_auth(&token)
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 200);
            let body: serde_json::Value = resp.json().await.unwrap();
            body["starred_item_list"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|i| i["repo_id"].as_str().map(str::to_string))
                .collect::<Vec<_>>()
        }
    };

    assert!(
        starred_repos(&member_token).await.contains(&f.repo_id),
        "the member must see the library while they are a member"
    );

    common::remove_repo_member(f.server.db.as_ref(), &f.repo_id, starrer_id).await;

    assert!(
        !starred_repos(&member_token).await.contains(&f.repo_id),
        "a removed member must not keep seeing the library in their starred items"
    );
    assert!(
        starred_repos(&f.api_token).await.contains(&f.repo_id),
        "the owner's starred view must be unaffected"
    );
}

async fn star(f: &TestFixture, path: &str) {
    let resp = f.client.star_item(&f.api_token, &f.repo_id, path).await;
    assert_eq!(resp.status(), 200, "starring {path} failed");
}

async fn starred_paths(f: &TestFixture) -> Vec<String> {
    let resp = f
        .client
        .get("/api/v2.1/starred-items/", Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let mut paths: Vec<String> = body["starred_item_list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["path"].as_str().unwrap().to_string())
        .collect();
    paths.sort();
    paths
}

/// Renaming `/alpha` must move stars for `/alpha` and its descendants, while
/// `/alpha.pdf`, `/alpha2.txt` and `/alpha-extra.txt` keep the stars they had.
/// The root star is also untouched.
#[tokio::test]
async fn test_star_prefix_rename_keeps_same_prefix_siblings() {
    let f = TestFixture::new().await;
    create_subdir(&f, "/alpha").await;
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/alpha", "child.txt", b"child")
        .await;
    assert_eq!(resp.status(), 200);
    for name in ["alpha.pdf", "alpha2.txt", "alpha-extra.txt"] {
        let resp = f
            .client
            .upload_file(&f.api_token, &f.repo_id, "/", name, b"sibling")
            .await;
        assert_eq!(resp.status(), 200);
    }

    star(&f, "/").await;
    star(&f, "/alpha/").await;
    star(&f, "/alpha/child.txt").await;
    for name in ["alpha.pdf", "alpha2.txt", "alpha-extra.txt"] {
        star(&f, &format!("/{name}")).await;
    }

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/dir/?p=/alpha", f.repo_id),
            Some(&f.api_token),
            &[("operation", "rename"), ("newname", "omega")],
        )
        .await;
    assert_eq!(resp.status(), 200, "rename /alpha failed");

    assert_eq!(
        starred_paths(&f).await,
        vec![
            "/",
            "/alpha-extra.txt",
            "/alpha.pdf",
            "/alpha2.txt",
            "/omega",
            "/omega/child.txt"
        ],
        "only /alpha and real descendants move; same-prefix siblings and the root stay"
    );
}
