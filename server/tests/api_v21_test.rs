use crate::common;

use common::TestFixture;

#[tokio::test]
async fn test_v21_repos_list() {
    let f = TestFixture::new().await;
    let resp = f.client.get("/api/v2.1/repos/", Some(&f.api_token)).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(!body["repos"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_v21_repos_detail() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["repo_id"], f.repo_id);
}

#[tokio::test]
async fn test_v21_repos_delete() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .delete(
            &format!("/api/v2.1/repos/{}/", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_v21_dir_delete_file() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "file.txt", b"data")
        .await;
    assert!(resp.status().is_success());

    let resp = f
        .client
        .delete(
            &format!("/api/v2.1/repos/{}/file/?p=/file.txt", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    assert_eq!(status, 200, "delete failed ({}): {}", status, text);
}

/// Regression: DELETE /api/v2.1/repos/{repo_id}/dir/?p=path must return 200
/// (Android client sends this to delete a folder; a 405 would be a regression).
#[tokio::test]
async fn test_v21_dir_delete_directory() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .create_dir(&f.api_token, &f.repo_id, "/dir_to_delete")
        .await;
    assert_eq!(resp.status(), 201);

    let resp = f
        .client
        .delete(
            &format!("/api/v2.1/repos/{}/dir/?p=/dir_to_delete", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    assert_eq!(status, 200, "delete dir failed ({}): {}", status, text);

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/dir/?p=/dir_to_delete", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert!(
        !resp.status().is_success(),
        "deleted dir listing should fail, got status {}",
        resp.status()
    );
}

#[tokio::test]
async fn test_v21_dir_list_with_thumbnails() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "a.txt", b"abc")
        .await;
    assert!(resp.status().is_success());

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/dir/?p=/&with_thumbnail=true", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["dirent_list"].is_array());
    let entries = body["dirent_list"].as_array().unwrap();
    assert!(
        !entries.is_empty(),
        "v2.1 listing must contain the uploaded file"
    );
    assert!(
        entries.iter().any(|e| e["name"] == "a.txt"),
        "v2.1 listing must include 'a.txt', got: {:?}",
        entries
    );

    let resp = f
        .client
        .create_dir(&f.api_token, &f.repo_id, "/subdir")
        .await;
    assert_eq!(resp.status(), 201, "create subdir failed");

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/dir/?p=/subdir", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let entries = body["dirent_list"].as_array().unwrap();
    assert!(
        entries.is_empty(),
        "empty subdir listing should be empty, got: {:?}",
        entries
    );
}

/// D-10: `encoded_thumbnail_src` is emitted only for file entries of a
/// non-recursive v2.1 listing requested with `with_thumbnail=true`, and it is
/// the empty string. Directories, default listings and recursive listings must
/// not carry the field; clients rely on its presence to decide it is safe to
/// request thumbnails.
#[tokio::test]
async fn test_v21_encoded_thumbnail_src_appears_only_with_with_thumbnail() {
    let f = TestFixture::new().await;
    let up = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "a.txt", b"abc")
        .await;
    assert!(up.status().is_success(), "upload failed");
    let dir = f.client.create_dir(&f.api_token, &f.repo_id, "/sub").await;
    assert_eq!(dir.status(), 201, "create dir failed");

    async fn list(f: &TestFixture, query: &str) -> Vec<serde_json::Value> {
        let resp = f
            .client
            .get(
                &format!("/api/v2.1/repos/{}/dir/?p=/{query}", f.repo_id),
                Some(&f.api_token),
            )
            .await;
        assert_eq!(resp.status(), 200, "listing with query {query:?}");
        resp.json::<serde_json::Value>().await.unwrap()["dirent_list"]
            .as_array()
            .unwrap()
            .clone()
    }

    let entries = list(&f, "&with_thumbnail=true").await;
    let file = entries
        .iter()
        .find(|e| e["name"] == "a.txt")
        .expect("a.txt must be listed");
    assert_eq!(
        file.get("encoded_thumbnail_src"),
        Some(&serde_json::json!("")),
        "file entries carry the empty-string placeholder, got {file}"
    );
    let directory = entries
        .iter()
        .find(|e| e["name"] == "sub")
        .expect("sub must be listed");
    assert!(
        directory.get("encoded_thumbnail_src").is_none(),
        "directory entries must not carry the field, got {directory}"
    );

    for query in [
        "",
        "&with_thumbnail=false",
        "&with_thumbnail=true&recursive=1",
    ] {
        let entries = list(&f, query).await;
        assert!(
            entries
                .iter()
                .all(|e| e.get("encoded_thumbnail_src").is_none()),
            "query {query:?} must not emit encoded_thumbnail_src: {entries:?}"
        );
    }
}

/// v2.1 list_dir must return entries after creating a directory.
#[tokio::test]
async fn test_v21_dir_list_after_create_dir() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .create_dir(&f.api_token, &f.repo_id, "/my_folder")
        .await;
    assert_eq!(resp.status(), 201);

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/dir/?p=/", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let entries = body["dirent_list"].as_array().unwrap();
    assert!(
        entries.iter().any(|e| e["name"] == "my_folder"),
        "v2.1 listing must contain 'my_folder', got: {:?}",
        entries
    );
}

#[tokio::test]
async fn test_v21_dir_list_chinese_name() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "readme.txt", b"hello")
        .await;
    assert_eq!(resp.status(), 200);

    let resp = f
        .client
        .create_dir(&f.api_token, &f.repo_id, "/未命名文件夹")
        .await;
    assert_eq!(resp.status(), 201, "create dir with Chinese name failed");

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/dir/?p=/", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let entries = body["dirent_list"].as_array().unwrap();
    assert!(
        entries.iter().any(|e| e["name"] == "未命名文件夹"),
        "v2.1 listing must contain '未命名文件夹', got: {:?}",
        entries
    );
    assert!(
        entries.iter().any(|e| e["name"] == "readme.txt"),
        "v2.1 listing must contain 'readme.txt', got: {:?}",
        entries
    );
}

#[tokio::test]
async fn test_v21_share_links_create() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .post_json(
            "/api/v2.1/share-links/",
            Some(&f.api_token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/",
            }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(!body["token"].as_str().unwrap_or("").is_empty());
}

#[tokio::test]
async fn test_v21_share_links_list() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .get("/api/v2.1/share-links/", Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_v21_upload_links_create() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/",
            }),
        )
        .await;
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_v21_activities_not_empty() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .get("/api/v2.1/activities/", Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(
        !body["events"].as_array().unwrap().is_empty(),
        "should have at least the repo creation event"
    );
}

#[tokio::test]
async fn test_v21_batch_move_empty_source() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .post_json(
            "/api/v2.1/repos/sync-batch-move-item/",
            Some(&f.api_token),
            &serde_json::json!({
                "src_repo_id": f.repo_id,
                "src_parent_dir": "/",
                "src_dirents": [],
                "dst_repo_id": f.repo_id,
                "dst_parent_dir": "/dest/",
            }),
        )
        .await;
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_v21_file_create() {
    let f = TestFixture::new().await;

    let up = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "dummy.txt", b"seed")
        .await;
    assert!(up.status().is_success());

    let resp = f
        .client
        .post_json(
            &format!("/api/v2.1/repos/{}/file/", f.repo_id),
            Some(&f.api_token),
            &serde_json::json!({
                "p": "/newfile.txt",
            }),
        )
        .await;
    assert_eq!(resp.status(), 200, "create empty file should succeed");

    let detail = f
        .client
        .get(
            &format!("/api2/repos/{}/file/detail/?p=/newfile.txt", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(detail.status(), 200, "file should exist after creation");
    let body: serde_json::Value = detail.json().await.unwrap();
    assert_eq!(body["name"], "newfile.txt");
    assert_eq!(body["size"], 0, "empty file should have size 0");
    assert_eq!(body["type"], "file");

    let mkdir = f
        .client
        .create_dir(&f.api_token, &f.repo_id, "/subdir")
        .await;
    assert_eq!(mkdir.status(), 201);

    let resp2 = f
        .client
        .post_json(
            &format!("/api/v2.1/repos/{}/file/", f.repo_id),
            Some(&f.api_token),
            &serde_json::json!({
                "p": "/subdir/child.txt",
            }),
        )
        .await;
    assert_eq!(resp2.status(), 200, "create file in subdir");

    let detail2 = f
        .client
        .get(
            &format!("/api2/repos/{}/file/detail/?p=/subdir/child.txt", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(detail2.status(), 200, "child file should exist");
}

/// v2.1 file create via multipart/form-data (simulating Android client).
#[tokio::test]
async fn test_v21_file_create_multipart() {
    let f = TestFixture::new().await;

    let up = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "dummy.txt", b"seed")
        .await;
    assert!(up.status().is_success());

    // Create an empty file using multipart body (Android client pattern:
    // @Multipart + @PartMap).
    use reqwest::multipart::Form;
    let form = Form::new().text("operation", "mkfile");
    let path = format!(
        "{}/api/v2.1/repos/{}/file/?p=/multipart-created.txt",
        f.server.base_url, f.repo_id
    );
    let resp = reqwest::Client::new()
        .post(&path)
        .bearer_auth(&f.api_token)
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "multipart file create failed");

    let detail = f
        .client
        .get(
            &format!(
                "/api2/repos/{}/file/detail/?p=/multipart-created.txt",
                f.repo_id
            ),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(
        detail.status(),
        200,
        "file should exist after multipart create"
    );
}

#[tokio::test]
async fn test_v21_dir_detail_returns_metadata() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", ".seed", b".")
        .await;
    assert!(resp.status().is_success());

    let resp = f
        .client
        .create_dir(&f.api_token, &f.repo_id, "/mydir")
        .await;
    assert_eq!(resp.status(), 201);

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/dir/detail/?path=/mydir", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["repo_id"], f.repo_id);
    assert_eq!(body["name"], "mydir");
    assert_eq!(body["path"], "/mydir");
    assert!(body["mtime"].as_i64().unwrap_or(0) > 0);
    assert!(body["permission"].as_str().unwrap_or("") == "rw");

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/dir/detail/?path=/", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 400, "root path should be rejected");

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/dir/detail/", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 400, "missing path should be rejected");

    let resp = f
        .client
        .get(
            &format!(
                "/api/v2.1/repos/{}/dir/detail/?path=/nonexistent",
                f.repo_id
            ),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 404, "nonexistent path should 404");
}

/// Simulate the seadroid photo-backup flow and verify the v2.1 directory
/// listing response contains all fields expected by the Seafile mobile clients.
/// Flow: multipart mkdir → upload-blks (block upload + commit) → v2.1 GET.
#[tokio::test]
async fn test_v21_dir_list_after_photo_backup_flow() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", ".seed", b".")
        .await;
    assert!(resp.status().is_success(), "seed upload failed");

    let resp = f
        .client
        .create_dir_multipart(&f.api_token, &f.repo_id, "/photos")
        .await;
    assert_eq!(
        resp.status(),
        201,
        "multipart mkdir failed: {:?}",
        resp.text().await
    );

    let file_data = b"This is a test photo file content";
    let file_size: i64 = file_data.len() as i64;

    let block_id = {
        use sha1::{Digest, Sha1};
        let mut hasher = Sha1::new();
        hasher.update(file_data);
        hex::encode(hasher.finalize())
    };

    let link_resp = f.client.upload_blks_link(&f.api_token, &f.repo_id).await;
    assert_eq!(link_resp.status(), 200);
    let upload_url: String = link_resp.json().await.unwrap();
    assert!(!upload_url.is_empty(), "upload URL should not be empty");

    let block_part =
        reqwest::multipart::Part::bytes(file_data.to_vec()).file_name(block_id.clone());
    let form = reqwest::multipart::Form::new().part("file", block_part);
    let resp = f.client.post_multipart_url(&upload_url, form).await;
    assert_eq!(
        resp.status(),
        200,
        "block upload failed: {:?}",
        resp.text().await
    );

    let blockids_json = serde_json::to_string(&vec![block_id]).unwrap();
    let commit_form = reqwest::multipart::Form::new()
        .text("commitonly", "true")
        .text("parent_dir", "/photos")
        .text("file_name", "IMG_2024.jpg")
        .text("blockids", blockids_json)
        .text("file_size", file_size.to_string());
    let resp = f.client.post_multipart_url(&upload_url, commit_form).await;
    assert_eq!(
        resp.status(),
        200,
        "upload-blks commit failed: {:?}",
        resp.text().await
    );

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/dir/?p=/&with_thumbnail=true", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let root_body: serde_json::Value = resp.json().await.unwrap();
    let root_entries = root_body["dirent_list"].as_array().unwrap();

    eprintln!(
        "=== Root directory listing ===\n{}",
        serde_json::to_string_pretty(&root_body).unwrap()
    );

    assert!(root_body.get("user_perm").is_some(), "missing user_perm");
    assert!(root_body.get("dir_id").is_some(), "missing dir_id");
    assert!(
        !root_entries.is_empty(),
        "root dirent_list should not be empty"
    );

    let photos = root_entries.iter().find(|e| e["name"] == "photos").unwrap();
    assert_eq!(photos["type"], "dir", "photos should be a directory");
    assert!(
        photos
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .len()
            >= 40,
        "dir id should be a SHA1"
    );
    assert!(
        photos.get("mtime").and_then(|v| v.as_i64()).unwrap_or(0) > 0,
        "dir mtime should be positive"
    );
    assert_eq!(photos["permission"], "rw");
    assert_eq!(photos["parent_dir"], "/");
    assert_eq!(photos["starred"], false);
    // Directories must NOT have a "size" field (seahub compatibility)
    assert!(
        photos.get("size").is_none(),
        "directory entry should NOT have size field"
    );

    let resp = f
        .client
        .get(
            &format!(
                "/api/v2.1/repos/{}/dir/?p=/photos&with_thumbnail=true",
                f.repo_id
            ),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let photos_body: serde_json::Value = resp.json().await.unwrap();
    let photos_entries = photos_body["dirent_list"].as_array().unwrap();

    eprintln!(
        "=== /photos/ directory listing ===\n{}",
        serde_json::to_string_pretty(&photos_body).unwrap()
    );

    let file_entry = photos_entries
        .iter()
        .find(|e| e["name"] == "IMG_2024.jpg")
        .expect("IMG_2024.jpg should be in /photos/ listing");
    assert_eq!(file_entry["type"], "file");
    assert!(
        file_entry
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .len()
            >= 40,
        "file id should be a SHA1"
    );
    assert_eq!(file_entry["size"], file_size);
    assert!(
        file_entry
            .get("mtime")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            > 0,
        "file mtime should be positive"
    );
    assert_eq!(file_entry["permission"], "rw");
    // parent_dir must have trailing slash for non-root (seahub protocol contract)
    assert_eq!(file_entry["parent_dir"], "/photos/");
    assert_eq!(file_entry["starred"], false);
    assert!(
        file_entry.get("modifier_email").is_some(),
        "missing modifier_email"
    );
    assert!(
        file_entry.get("modifier_name").is_some(),
        "missing modifier_name"
    );
    assert!(
        file_entry.get("modifier_contact_email").is_some(),
        "missing modifier_contact_email"
    );
}

/// Regression: multipart mkdir via the v2 API must return the JSON string
/// "success" because Android's SupportResponseConverter uses
/// TypeAdapter<String>.fromJson() for Call<String> responses, which throws
/// on a JSON object (it expects a JSON string literal like "\"success\"").
#[tokio::test]
async fn test_v21_mkdir_response_format() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", ".seed_mkdir_resp", b".")
        .await;
    assert!(resp.status().is_success());

    let resp = f
        .client
        .create_dir_multipart(&f.api_token, &f.repo_id, "/resp_format_test")
        .await;
    assert_eq!(resp.status(), 201);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body,
        serde_json::Value::String("success".to_string()),
        "mkdir must return the JSON string \"success\" (SupportResponseConverter)"
    );

    let resp = f
        .client
        .create_dir_multipart(&f.api_token, &f.repo_id, "/resp_format_test/child")
        .await;
    assert_eq!(resp.status(), 201);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body,
        serde_json::Value::String("success".to_string()),
        "subdir mkdir must also return \"success\""
    );
}

#[tokio::test]
async fn test_v21_unauthorized() {
    let server = common::TestServer::start().await;
    let client = server.client();
    for path in &[
        "/api/v2.1/repos/",
        "/api/v2.1/share-links/",
        "/api/v2.1/upload-links/",
        "/api/v2.1/activities/",
    ] {
        let resp = client.get(path, None).await;
        assert_eq!(resp.status(), 401, "{} should be 401", path);
    }
}

/// Test block download link API endpoint (GET /api2/repos/{repo_id}/files/{file_id}/blks/{block_id}/download-link/).
#[tokio::test]
async fn test_v21_block_download_link() {
    let f = TestFixture::new().await;

    let data = b"hello block download test data";
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "test.txt", data)
        .await;
    assert!(resp.status().is_success());

    let detail = f
        .client
        .get(
            &format!("/api2/repos/{}/file/detail/?p=/test.txt", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(detail.status(), 200);
    let detail_body: serde_json::Value = detail.json().await.unwrap();
    let file_id = detail_body["id"].as_str().unwrap().to_string();

    let block_id = {
        use sha1::{Digest, Sha1};
        let mut hasher = Sha1::new();
        hasher.update(data);
        hex::encode(hasher.finalize())
    };

    let resp = f
        .client
        .get(
            &format!(
                "/api2/repos/{}/files/{}/blks/{}/download-link/",
                f.repo_id, file_id, block_id
            ),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200, "block download link should return 200");
    let body: serde_json::Value = resp.json().await.unwrap();
    let url = body.as_str().unwrap_or("");
    assert!(
        !url.is_empty(),
        "block download link should be a non-empty URL"
    );
    assert!(url.contains(&block_id), "URL should contain block_id");

    let resp = f
        .client
        .get(
            &format!(
                "/api2/repos/{}/files/{}/blks/{}/download-link/",
                f.repo_id, file_id, block_id
            ),
            None,
        )
        .await;
    assert_eq!(
        resp.status(),
        401,
        "block download link without auth should 401"
    );
}

#[tokio::test]
async fn test_v21_dir_recursive_basic() {
    let f = TestFixture::new().await;

    f.client
        .upload_file(&f.api_token, &f.repo_id, "/", "a.txt", b"aaa")
        .await;
    f.client
        .create_dir(&f.api_token, &f.repo_id, "/subdir")
        .await;
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/subdir", "b.txt", b"bbb")
        .await;

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/dir/?p=/&recursive=1", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();

    assert!(body.get("user_perm").is_some());
    assert!(body.get("dir_id").is_some());
    let entries = body["dirent_list"].as_array().unwrap();

    assert_eq!(entries.len(), 3);

    let a_txt = entries.iter().find(|e| e["name"] == "a.txt").unwrap();
    assert_eq!(a_txt["type"], "file");
    assert_eq!(a_txt["parent_dir"], "/");

    let b_txt = entries.iter().find(|e| e["name"] == "b.txt").unwrap();
    assert_eq!(b_txt["type"], "file");
    assert_eq!(b_txt["parent_dir"], "/subdir");

    let subdir = entries.iter().find(|e| e["name"] == "subdir").unwrap();
    assert_eq!(subdir["type"], "dir");
    assert_eq!(subdir["parent_dir"], "/");
}

#[tokio::test]
async fn test_v21_dir_recursive_type_filter_file() {
    let f = TestFixture::new().await;

    f.client
        .upload_file(&f.api_token, &f.repo_id, "/", "a.txt", b"aaa")
        .await;
    f.client
        .create_dir(&f.api_token, &f.repo_id, "/subdir")
        .await;
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/subdir", "b.txt", b"bbb")
        .await;

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/dir/?p=/&recursive=1&t=f", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let entries = body["dirent_list"].as_array().unwrap();

    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|e| e["type"] == "file"));
}

#[tokio::test]
async fn test_v21_dir_recursive_type_filter_dir() {
    let f = TestFixture::new().await;

    f.client
        .upload_file(&f.api_token, &f.repo_id, "/", "a.txt", b"aaa")
        .await;
    f.client
        .create_dir(&f.api_token, &f.repo_id, "/subdir")
        .await;
    f.client
        .upload_file(&f.api_token, &f.repo_id, "/subdir", "b.txt", b"bbb")
        .await;

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/dir/?p=/&recursive=1&t=d", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let entries = body["dirent_list"].as_array().unwrap();

    assert_eq!(entries.len(), 1);
    assert!(entries.iter().all(|e| e["type"] == "dir"));
    assert_eq!(entries[0]["name"], "subdir");
}

#[tokio::test]
async fn test_v21_dir_recursive_invalid_params() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/dir/?p=/&recursive=invalid", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 400);

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/dir/?p=/&recursive=1&t=x", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 400);
}

/// A missing library is a 404, matching the reference server: the route takes a
/// library id, not a search scope keyword.
#[tokio::test]
async fn test_search_file_missing_library_is_404() {
    let f = TestFixture::new().await;

    for repo_id in [
        "00000000-0000-0000-0000-000000000000",
        // A scope keyword is not a library id.
        "all",
    ] {
        let resp = f
            .client
            .get(
                &format!("/api/v2.1/search-file/?repo_id={repo_id}&q=anything"),
                Some(&f.api_token),
            )
            .await;
        assert_eq!(resp.status(), 404, "repo_id={repo_id} must be a 404");
    }
}

/// `/api/v2.1/search-file/` collects the whole budgeted match set, not one page of it: it used to
/// ask the search service for a "page" and then discard the pagination, which clamped the result at
/// the 100-entry page size instead of the 200-entry search budget.
#[tokio::test]
async fn test_search_file_returns_more_than_one_page_of_matches() {
    let f = TestFixture::new().await;

    // One sync commit carrying every file, rather than 120 uploads and 120 commits.
    let names: Vec<String> = (0..120).map(|i| format!("bulk-{i:03}.txt")).collect();
    let entries: Vec<common::SyncFileSpec<'_>> = names
        .iter()
        .map(|name| (name.as_str(), b"bulk\n".as_slice(), 0o100644))
        .collect();
    common::sync_commit(&f.client, &f.sync_token, &f.repo_id, &entries, &[], None).await;

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/search-file/?repo_id={}&q=bulk-", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let data = body["data"].as_array().expect("data must be an array");
    assert_eq!(
        data.len(),
        120,
        "search-file must use the search budget, not one page of it"
    );
    assert!(
        data.iter()
            .any(|entry| entry["path"].as_str() == Some("/bulk-000.txt")),
        "every match must be reported: {} entries",
        data.len()
    );
}

/// iOS (`SeafDir.handleResponse:`) and Android (`DirentWrapperModel`) read the folder's
/// permission from the body's `user_perm` and each entry's `permission`; a hardcoded
/// `"rw"` made a read-only library look editable in both.
#[tokio::test]
async fn test_v21_dir_listing_reports_read_only_permission() {
    let f = TestFixture::new().await;
    let up = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "readme.txt", b"x")
        .await;
    assert!(up.status().is_success());
    assert_eq!(
        f.client
            .create_dir(&f.api_token, &f.repo_id, "/folder")
            .await
            .status(),
        201
    );

    let reader = "reader@example.com";
    let reader_id = common::create_test_user(&f.server.db, reader, "password").await;
    common::add_repo_member(&f.server.db, &f.repo_id, reader_id, "r").await;
    let resp = f.client.login(reader, "password").await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let token = body["token"].as_str().unwrap();

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/dir/?p=/", f.repo_id),
            Some(token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["user_perm"], "r");
    let dir_id = body["dir_id"].as_str().unwrap();
    assert_eq!(dir_id.len(), 40, "dir_id must be a SHA-1: {body}");
    let entries = body["dirent_list"].as_array().unwrap();
    assert!(entries.len() >= 2, "got {body}");
    for entry in entries {
        assert_eq!(
            entry["permission"], "r",
            "every entry must report the real permission: {entry}"
        );
    }
}

/// A headless library's v2.1 listing still needs a `dir_id` (iOS/Android keep it as
/// the directory's oid); the empty-directory sentinel is what every other endpoint
/// answers for such a library.
#[tokio::test]
async fn test_v21_headless_library_listing_uses_empty_dir_id() {
    let f = TestFixture::new().await;
    let repo_id = common::create_test_repo(&f.client, &f.api_token, "Headless v21").await;

    let resp = f
        .client
        .get(
            &format!("/api/v2.1/repos/{repo_id}/dir/?p=/&with_thumbnail=true"),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["dir_id"], "0000000000000000000000000000000000000000");
    assert_eq!(body["user_perm"], "rw");
    assert_eq!(body["dirent_list"].as_array().unwrap().len(), 0);
}

/// Poll the copy/move progress endpoint until the task reports done.
async fn poll_copy_move_task(f: &TestFixture, task_id: &str) {
    for _ in 0..50 {
        let resp = f
            .client
            .query_copy_move_progress(&f.api_token, task_id)
            .await;
        let body: serde_json::Value = resp.json().await.unwrap();
        if body["done"].as_bool().unwrap_or(false) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("copy/move task {task_id} did not finish");
}

/// The official desktop client posts the upstream single-item shape
/// (`src_dirent_name` + `dirent_type`, form-encoded) to `/api/v2.1/copy-move-task/`.
/// The endpoint used to require a JSON `src_dirents` list and answered the client
/// with 415, so desktop copy/move never worked.
#[tokio::test]
async fn copy_move_task_accepts_the_desktop_form_shape() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "single.txt", b"data")
        .await;
    assert!(resp.status().is_success());

    let resp = reqwest::Client::new()
        .post(format!("{}/api/v2.1/copy-move-task/", f.server.base_url))
        .bearer_auth(&f.api_token)
        .form(&[
            ("src_repo_id", f.repo_id.as_str()),
            ("src_parent_dir", "/"),
            ("src_dirent_name", "single.txt"),
            ("dst_repo_id", f.repo_id.as_str()),
            ("dst_parent_dir", "/"),
            ("operation", "copy"),
            ("dirent_type", "file"),
        ])
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let text = resp.text().await.unwrap();
    assert_eq!(status, 200, "desktop form body rejected: {text}");
    let body: serde_json::Value = serde_json::from_str(&text).unwrap();
    let task_id = body["task_id"].as_str().expect("task id");
    poll_copy_move_task(&f, task_id).await;
}

/// The JSON list shape keeps working (seahub's frontend and this project's UI send
/// lists to the batch endpoints; the rich clients also use it here).
#[tokio::test]
async fn copy_move_task_accepts_the_json_list_shape() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "listed.txt", b"data")
        .await;
    assert!(resp.status().is_success());

    let resp = reqwest::Client::new()
        .post(format!("{}/api/v2.1/copy-move-task/", f.server.base_url))
        .bearer_auth(&f.api_token)
        .json(&serde_json::json!({
            "src_repo_id": f.repo_id,
            "src_parent_dir": "/",
            "src_dirents": ["listed.txt"],
            "dst_repo_id": f.repo_id,
            "dst_parent_dir": "/",
            "operation": "copy"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    poll_copy_move_task(&f, body["task_id"].as_str().expect("task id")).await;
}

/// The single-item endpoint must be held to the same dirent budget as its two
/// batch siblings: without it, one request could queue hundreds of thousands of
/// linear tree scans.
#[tokio::test]
async fn copy_move_task_rejects_too_many_dirents() {
    let f = TestFixture::new().await;
    let names: Vec<String> = (0..1001).map(|i| format!("f{i}.txt")).collect();
    let resp = reqwest::Client::new()
        .post(format!("{}/api/v2.1/copy-move-task/", f.server.base_url))
        .bearer_auth(&f.api_token)
        .json(&serde_json::json!({
            "src_repo_id": f.repo_id,
            "src_parent_dir": "/",
            "src_dirents": names,
            "dst_repo_id": f.repo_id,
            "dst_parent_dir": "/",
            "operation": "copy"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
}
