//! Integration tests for the file-tag feature (metadata-service API).

use crate::common;

use common::{TestFixture, create_test_user};

fn metadata_base(repo_id: &str) -> String {
    format!("/api/v2.1/repos/{repo_id}/metadata/")
}

fn tags_url(repo_id: &str) -> String {
    format!("{}tags/", metadata_base(repo_id))
}

fn file_tags_url(repo_id: &str) -> String {
    format!("{}file-tags/", metadata_base(repo_id))
}

fn record_url(repo_id: &str, parent_dir: &str, file_name: &str) -> String {
    format!(
        "{}record/?parent_dir={}&name={}&file_name={}",
        metadata_base(repo_id),
        parent_dir,
        file_name,
        file_name
    )
}

/// Log in through the Web UI. The file browser reads the language from the user
/// profile, so the UI client has to carry the session cookie, not the API token.
async fn login_ui(server: &common::TestServer) -> reqwest::Client {
    let client = reqwest::Client::builder()
        .cookie_store(true)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap();
    let resp = client
        .post(format!("{}/accounts/login/", server.base_url))
        .form(&[("email", "test@example.com"), ("password", "password")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "web login should redirect on success");
    client
}

/// Create a tag and return its `_id` string.
async fn create_tag(f: &TestFixture, name: &str, color: &str) -> String {
    let resp = f
        .client
        .post_json(
            &tags_url(&f.repo_id),
            Some(&f.api_token),
            &serde_json::json!({ "tags_data": [{ "_tag_name": name, "_tag_color": color }] }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    body["tags"][0]["_id"].as_str().unwrap().to_string()
}

/// GET /metadata/ exposes `tags_enabled` (mobile clients read this flag).
#[tokio::test]
async fn test_metadata_config_includes_tags_enabled() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .get(&metadata_base(&f.repo_id), Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["enabled"], true,
        "metadata enabled should default true"
    );
    assert_eq!(
        body["tags_enabled"], true,
        "tags_enabled should default true"
    );
}

#[tokio::test]
async fn test_tag_crud() {
    let f = TestFixture::new().await;
    let url = tags_url(&f.repo_id);

    let resp = f
        .client
        .post_json(
            &url,
            Some(&f.api_token),
            &serde_json::json!({ "tags_data": [{ "_tag_name": "important", "_tag_color": "#ff0000" }] }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let tag_id = body["tags"][0]["_id"].as_str().unwrap().to_string();
    assert_eq!(body["tags"][0]["_tag_name"], "important");
    assert_eq!(body["tags"][0]["_tag_color"], "#ff0000");

    let resp = f
        .client
        .post_json(
            &url,
            Some(&f.api_token),
            &serde_json::json!({ "tags_data": [{ "_tag_name": "important", "_tag_color": "#0000ff" }] }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["tags"].as_array().unwrap().len(),
        1,
        "duplicate name must not create a second tag"
    );
    assert_eq!(body["tags"][0]["_id"], tag_id);

    let resp = f.client.get(&url, Some(&f.api_token)).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let results = body["results"].as_array().unwrap();
    assert!(
        results
            .iter()
            .any(|t| t["_id"] == tag_id && t["_tag_name"] == "important"),
        "tag should appear in the repo tag list"
    );

    let resp = f
        .client
        .put_json(
            &url,
            Some(&f.api_token),
            &serde_json::json!({ "tags_data": [{ "tag_id": tag_id, "tag": { "_tag_name": "urgent", "_tag_color": "#00ff00" } }] }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["success"], true);

    let resp = f.client.get(&url, Some(&f.api_token)).await;
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(
        body["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["_id"] == tag_id
                && t["_tag_name"] == "urgent"
                && t["_tag_color"] == "#00ff00")
    );

    let del_client = reqwest::Client::builder().no_proxy().build().unwrap();
    let resp = del_client
        .delete(format!("{}{}", f.server.base_url, url))
        .bearer_auth(&f.api_token)
        .json(&serde_json::json!({ "tag_ids": [tag_id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let resp = f.client.get(&url, Some(&f.api_token)).await;
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["results"].as_array().unwrap().len(),
        0,
        "tag should be gone after delete"
    );
}

/// The mobile flow: record → set tags → verify → clear.
#[tokio::test]
async fn test_file_tags_flow() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "photo.jpg", b"jpeg-data")
        .await;
    assert_eq!(resp.status(), 200);

    let tag_id = create_tag(&f, "人物", "#ff9800").await;

    let rec_url = record_url(&f.repo_id, "/", "photo.jpg");
    let resp = f.client.get(&rec_url, Some(&f.api_token)).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let rec = &body["results"][0];
    let record_id = rec["_id"].as_str().unwrap().to_string();
    assert_eq!(rec["_name"], "photo.jpg");
    assert_eq!(rec["_parent_dir"], "/");
    assert_eq!(rec["_tags"].as_array().unwrap().len(), 0);

    let ft_url = file_tags_url(&f.repo_id);
    let resp = f
        .client
        .put_json(
            &ft_url,
            Some(&f.api_token),
            &serde_json::json!({ "file_tags_data": [{ "record_id": record_id, "tags": [tag_id] }] }),
        )
        .await;
    assert_eq!(resp.status(), 200);

    let resp = f.client.get(&rec_url, Some(&f.api_token)).await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let tags = body["results"][0]["_tags"].as_array().unwrap();
    assert_eq!(tags.len(), 1);
    assert_eq!(
        tags[0]["row_id"], tag_id,
        "record _tags must link the tag id"
    );
    assert_eq!(tags[0]["display_value"], "人物");

    let resp = f
        .client
        .put_json(
            &ft_url,
            Some(&f.api_token),
            &serde_json::json!({ "file_tags_data": [{ "record_id": record_id, "tags": [] }] }),
        )
        .await;
    assert_eq!(resp.status(), 200);

    let resp = f.client.get(&rec_url, Some(&f.api_token)).await;
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["results"][0]["_tags"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn test_file_tags_invalid_record_id() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .put_json(
            &file_tags_url(&f.repo_id),
            Some(&f.api_token),
            &serde_json::json!({ "file_tags_data": [{ "record_id": "zzz-not-hex", "tags": [] }] }),
        )
        .await;
    assert_eq!(resp.status(), 400, "invalid record_id must be rejected");
}

#[tokio::test]
async fn test_file_tags_unknown_tag_rejected() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .put_json(
            &file_tags_url(&f.repo_id),
            Some(&f.api_token),
            &serde_json::json!({ "file_tags_data": [{ "record_id": "2f612e6a7067", "tags": ["99999"] }] }),
        )
        .await;
    assert_eq!(
        resp.status(),
        400,
        "a tag id not in the repo must be rejected"
    );
}

#[tokio::test]
async fn test_tags_require_membership() {
    let f = TestFixture::new().await;
    create_test_user(&f.server.db, "other@example.com", "password123").await;
    let resp = f.client.login("other@example.com", "password123").await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let b_token = body["token"].as_str().unwrap().to_string();

    let resp = f.client.get(&tags_url(&f.repo_id), Some(&b_token)).await;
    assert_eq!(resp.status(), 403, "listing tags must require membership");

    let resp = f
        .client
        .put_json(
            &file_tags_url(&f.repo_id),
            Some(&b_token),
            &serde_json::json!({ "file_tags_data": [] }),
        )
        .await;
    assert_eq!(resp.status(), 403, "setting tags must require write access");
}

#[tokio::test]
async fn test_tagged_files() {
    let f = TestFixture::new().await;
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/", "a.pdf", b"pdf-a")
        .await;
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/", "b.pdf", b"pdf-b")
        .await;

    let tag_id = create_tag(&f, "文档", "#2196f3").await;

    let rec_url = record_url(&f.repo_id, "/", "a.pdf");
    let resp = f.client.get(&rec_url, Some(&f.api_token)).await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let record_id = body["results"][0]["_id"].as_str().unwrap().to_string();
    f.client
        .put_json(
            &file_tags_url(&f.repo_id),
            Some(&f.api_token),
            &serde_json::json!({ "file_tags_data": [{ "record_id": record_id, "tags": [tag_id] }] }),
        )
        .await;

    let resp = f
        .client
        .get(
            &format!("{}tag-files/{}/", metadata_base(&f.repo_id), tag_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 1, "only one file should carry the tag");
    assert_eq!(results[0]["_name"], "a.pdf");
}

#[tokio::test]
async fn test_tags_status_toggle() {
    let f = TestFixture::new().await;
    let url = format!("{}tags-status/", metadata_base(&f.repo_id));

    let resp = f.client.get(&url, Some(&f.api_token)).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["enabled"], true);

    let resp = f.client.delete(&url, Some(&f.api_token)).await;
    assert_eq!(resp.status(), 200);
    let resp = f.client.get(&url, Some(&f.api_token)).await;
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["enabled"], false,
        "tags should be disabled after DELETE"
    );

    let resp = f
        .client
        .put_json(
            &url,
            Some(&f.api_token),
            &serde_json::json!({ "lang": "en" }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let resp = f.client.get(&url, Some(&f.api_token)).await;
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["enabled"], true);
}

/// Tags follow rename and are cleaned up on delete.
#[tokio::test]
async fn test_tag_path_sync_on_rename_and_delete() {
    let f = TestFixture::new().await;
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/", "old.txt", b"data")
        .await;

    let tag_id = create_tag(&f, "sync", "#ff5722").await;
    let rec_url = record_url(&f.repo_id, "/", "old.txt");
    let resp = f.client.get(&rec_url, Some(&f.api_token)).await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let record_id = body["results"][0]["_id"].as_str().unwrap().to_string();
    f.client
        .put_json(
            &file_tags_url(&f.repo_id),
            Some(&f.api_token),
            &serde_json::json!({ "file_tags_data": [{ "record_id": record_id, "tags": [tag_id] }] }),
        )
        .await;

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/file/?p=/old.txt", f.repo_id),
            Some(&f.api_token),
            &[("operation", "rename"), ("newname", "new.txt")],
        )
        .await;
    assert_eq!(resp.status(), 200);

    let new_rec = record_url(&f.repo_id, "/", "new.txt");
    let resp = f.client.get(&new_rec, Some(&f.api_token)).await;
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["results"][0]["_tags"].as_array().unwrap().len(),
        1,
        "tag must follow the file to its new path"
    );
    let old_rec = record_url(&f.repo_id, "/", "old.txt");
    let resp = f.client.get(&old_rec, Some(&f.api_token)).await;
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["results"][0]["_tags"].as_array().unwrap().len(),
        0,
        "old path must no longer carry the tag"
    );

    let del_client = reqwest::Client::builder().no_proxy().build().unwrap();
    let resp = del_client
        .delete(format!(
            "{}/api2/repos/{}/file/?p=/new.txt",
            f.server.base_url, f.repo_id
        ))
        .bearer_auth(&f.api_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let resp = f
        .client
        .get(
            &format!("{}tag-files/{}/", metadata_base(&f.repo_id), tag_id),
            Some(&f.api_token),
        )
        .await;
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["results"].as_array().unwrap().len(),
        0,
        "deleted file's tag rows must be cleaned up"
    );
}

/// The web browser's folder-level tag filter (sort-bar) shows only tagged files.
#[tokio::test]
async fn test_folder_tag_filter_in_browser() {
    let f = TestFixture::new().await;
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/", "a.jpg", b"a-img")
        .await;
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/", "b.jpg", b"b-img")
        .await;

    let tag_id = create_tag(&f, "人物", "#ff9800").await;
    let rec_url = record_url(&f.repo_id, "/", "a.jpg");
    let resp = f.client.get(&rec_url, Some(&f.api_token)).await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let record_id = body["results"][0]["_id"].as_str().unwrap().to_string();
    f.client
        .put_json(
            &file_tags_url(&f.repo_id),
            Some(&f.api_token),
            &serde_json::json!({ "file_tags_data": [{ "record_id": record_id, "tags": [tag_id] }] }),
        )
        .await;

    let ui = reqwest::Client::builder()
        .cookie_store(true)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap();
    let resp = ui
        .post(format!("{}/accounts/login/", f.server.base_url))
        .form(&[("email", "test@example.com"), ("password", "password")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "web login should redirect on success");

    let list_url = reqwest::Url::parse_with_params(
        &format!("{}/libraries/{}/files", f.server.base_url, f.repo_id),
        &[("partial", "1"), ("view", "all")],
    )
    .unwrap();
    let html = ui.get(list_url).send().await.unwrap().text().await.unwrap();
    assert!(html.contains("a.jpg"), "full listing must include a.jpg");
    assert!(html.contains("b.jpg"), "full listing must include b.jpg");

    let filter_url = reqwest::Url::parse_with_params(
        &format!("{}/libraries/{}/files", f.server.base_url, f.repo_id),
        &[("partial", "1"), ("view", "all"), ("tag", "人物")],
    )
    .unwrap();
    let html = ui
        .get(filter_url)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("a.jpg"),
        "tag filter must keep the tagged file"
    );
    assert!(
        !html.contains("b.jpg"),
        "tag filter must hide the untagged file"
    );
}

/// Automatic tags store the language of the scanner's default, but the browser
/// must render them in the viewer's language and keep filtering by the stored
/// name (the token that page state and old links use).
#[tokio::test]
async fn test_automatic_tag_labels_follow_the_user_language() {
    use server::repository::repo_tag::TagInput;

    let f = TestFixture::new().await;
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/", "photo.jpg", b"jpeg")
        .await;
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/", "other.txt", b"text")
        .await;

    let tags = f
        .server
        .repos
        .repo_tag
        .create_many(
            &f.repo_id,
            &[
                TagInput::automatic(
                    "People".to_string(),
                    "#3b82f6".to_string(),
                    "person_any".to_string(),
                ),
                TagInput::automatic(
                    "合影".to_string(),
                    "#8b5cf6".to_string(),
                    "person_group".to_string(),
                ),
            ],
        )
        .await
        .expect("create automatic tags");
    let ids: Vec<i32> = tags.iter().map(|tag| tag.id).collect();
    f.server
        .repos
        .file_tag
        .set_for_path(&f.repo_id, "/photo.jpg", &ids)
        .await
        .expect("attach automatic tags");

    // The details drawer translates from this field, not from the stored name.
    let resp = f
        .client
        .get(&tags_url(&f.repo_id), Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(
        body["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tag| tag["_tag_key"] == "person_any"),
        "the tag list must expose the stable label key"
    );

    f.server
        .repos
        .user
        .update_language(f.user_id, Some("zh".to_string()))
        .await
        .expect("set the UI language");

    let ui = login_ui(&f.server).await;
    let base = format!("{}/libraries/{}/files", f.server.base_url, f.repo_id);
    let list_url =
        reqwest::Url::parse_with_params(&base, &[("partial", "1"), ("view", "all")]).unwrap();
    let html = ui.get(list_url).send().await.unwrap().text().await.unwrap();
    // One filter pill plus the list, grid and gallery chips.
    assert_eq!(
        html.matches("按标签 人物 筛选").count(),
        4,
        "the automatic tag must be translated in every browser surface"
    );
    assert_eq!(html.matches("按标签 合影 筛选").count(), 4);
    assert_eq!(
        html.matches("data-tag=\"People\"").count(),
        4,
        "the filter token must stay the stored tag name"
    );
    assert_eq!(html.matches("data-tag=\"合影\"").count(), 4);

    for stored in ["People", "合影"] {
        let filter_url = reqwest::Url::parse_with_params(
            &base,
            &[("partial", "1"), ("view", "all"), ("tag", stored)],
        )
        .unwrap();
        let html = ui
            .get(filter_url)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            html.contains("photo.jpg"),
            "the stored name {stored} must still select the tagged file"
        );
        assert!(
            !html.contains("other.txt"),
            "the stored name {stored} must still hide the untagged file"
        );
    }

    f.server
        .repos
        .user
        .update_language(f.user_id, Some("en".to_string()))
        .await
        .unwrap();
    let html = ui
        .get(reqwest::Url::parse_with_params(&base, &[("partial", "1"), ("view", "all")]).unwrap())
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(html.matches("Filter by tag People").count(), 4);
    assert_eq!(html.matches("Filter by tag Group photo").count(), 4);
    assert!(!html.contains("按标签 人物 筛选"));
}

/// Attach `tag_id` to the file (or directory) at `parent_dir/name`.
async fn set_file_tag(f: &TestFixture, parent_dir: &str, name: &str, tag_id: &str) {
    let rec_url = record_url(&f.repo_id, parent_dir, name);
    let resp = f.client.get(&rec_url, Some(&f.api_token)).await;
    assert_eq!(resp.status(), 200, "record for {parent_dir}/{name}");
    let body: serde_json::Value = resp.json().await.unwrap();
    let record_id = body["results"][0]["_id"]
        .as_str()
        .unwrap_or_else(|| panic!("no record id for {parent_dir}/{name}: {body}"))
        .to_string();
    let resp = f
        .client
        .put_json(
            &file_tags_url(&f.repo_id),
            Some(&f.api_token),
            &serde_json::json!({ "file_tags_data": [{ "record_id": record_id, "tags": [tag_id] }] }),
        )
        .await;
    assert_eq!(resp.status(), 200, "tagging {parent_dir}/{name}");
}

/// Tag rows currently stored at `parent_dir/name`.
async fn tag_row_ids_at(f: &TestFixture, parent_dir: &str, name: &str) -> Vec<String> {
    let resp = f
        .client
        .get(
            &record_url(&f.repo_id, parent_dir, name),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    body["results"][0]["_tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tag| tag["row_id"].as_str().unwrap().to_string())
        .collect()
}

/// Every path carrying `tag_id`, sorted.
async fn tagged_paths(f: &TestFixture, tag_id: &str) -> Vec<String> {
    let resp = f
        .client
        .get(
            &format!("{}tag-files/{}/", metadata_base(&f.repo_id), tag_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let mut paths: Vec<String> = body["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let parent = entry["_parent_dir"].as_str().unwrap();
            let name = entry["_name"].as_str().unwrap();
            if parent == "/" {
                format!("/{name}")
            } else {
                format!("{parent}/{name}")
            }
        })
        .collect();
    paths.sort();
    paths
}

/// Deleting `/report` must remove tags for `/report` and its real descendants
/// only; same-prefix siblings (`/report.pdf`, `/report2`, `/report-extra`) stay.
#[tokio::test]
async fn test_tag_prefix_delete_keeps_same_prefix_siblings() {
    let f = TestFixture::new().await;
    assert_eq!(
        f.client
            .create_dir(&f.api_token, &f.repo_id, "/report")
            .await
            .status(),
        201
    );
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/report", "sub.txt", b"sub")
        .await;
    for name in ["report.pdf", "report2", "report-extra"] {
        let resp = f
            .client
            .upload_file(&f.api_token, &f.repo_id, "/", name, b"sibling")
            .await;
        assert_eq!(resp.status(), 200);
    }

    let tag_id = create_tag(&f, "boundary", "#123456").await;
    set_file_tag(&f, "/", "report", &tag_id).await;
    set_file_tag(&f, "/report", "sub.txt", &tag_id).await;
    for name in ["report.pdf", "report2", "report-extra"] {
        set_file_tag(&f, "/", name, &tag_id).await;
    }

    let resp = f
        .client
        .delete(
            &format!("/api2/repos/{}/dir/?p=/report", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200, "delete /report failed");

    assert!(tag_row_ids_at(&f, "/", "report").await.is_empty());
    assert!(tag_row_ids_at(&f, "/report", "sub.txt").await.is_empty());
    for name in ["report.pdf", "report2", "report-extra"] {
        assert_eq!(
            tag_row_ids_at(&f, "/", name).await,
            vec![tag_id.clone()],
            "deleting /report must not clear the tag on /{name}"
        );
    }
    assert_eq!(
        tagged_paths(&f, &tag_id).await,
        vec!["/report-extra", "/report.pdf", "/report2"]
    );
}

/// Renaming `/alpha` to `/omega` moves tags for `/alpha` and its descendants,
/// while `/alpha.pdf`, `/alpha2.txt` and `/alpha-extra.txt` keep their tags.
#[tokio::test]
async fn test_tag_prefix_rename_moves_descendants_only() {
    let f = TestFixture::new().await;
    assert_eq!(
        f.client
            .create_dir(&f.api_token, &f.repo_id, "/alpha")
            .await
            .status(),
        201
    );
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/alpha", "child.txt", b"child")
        .await;
    for name in ["alpha.pdf", "alpha2.txt", "alpha-extra.txt"] {
        let resp = f
            .client
            .upload_file(&f.api_token, &f.repo_id, "/", name, b"sibling")
            .await;
        assert_eq!(resp.status(), 200);
    }

    let tag_id = create_tag(&f, "rename-boundary", "#654321").await;
    set_file_tag(&f, "/", "alpha", &tag_id).await;
    set_file_tag(&f, "/alpha", "child.txt", &tag_id).await;
    for name in ["alpha.pdf", "alpha2.txt", "alpha-extra.txt"] {
        set_file_tag(&f, "/", name, &tag_id).await;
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
        tag_row_ids_at(&f, "/", "omega").await,
        vec![tag_id.clone()],
        "the directory's own tag follows the rename"
    );
    assert_eq!(
        tag_row_ids_at(&f, "/omega", "child.txt").await,
        vec![tag_id.clone()],
        "descendant tags follow the rename"
    );
    assert!(tag_row_ids_at(&f, "/", "alpha").await.is_empty());
    assert!(tag_row_ids_at(&f, "/alpha", "child.txt").await.is_empty());
    for name in ["alpha.pdf", "alpha2.txt", "alpha-extra.txt"] {
        assert_eq!(
            tag_row_ids_at(&f, "/", name).await,
            vec![tag_id.clone()],
            "renaming /alpha must not move the tag on /{name}"
        );
    }
    for ghost in ["omega.pdf", "omega2.txt", "omega-extra.txt"] {
        assert!(
            tag_row_ids_at(&f, "/", ghost).await.is_empty(),
            "/{ghost} must not inherit a sibling's tag"
        );
    }
    assert_eq!(
        tagged_paths(&f, &tag_id).await,
        vec![
            "/alpha-extra.txt",
            "/alpha.pdf",
            "/alpha2.txt",
            "/omega",
            "/omega/child.txt"
        ]
    );
}
