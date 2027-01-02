use crate::common;

use common::TestFixture;
use common::create_test_user;

/// Insert a `repo_members` row granting `user_id` the given permission.
async fn add_member(f: &TestFixture, user_id: i32, permission: &str) {
    use sea_orm::ActiveModelTrait;
    infra::entity::repo_member::ActiveModel {
        id: sea_orm::NotSet,
        repo_id: sea_orm::Set(f.repo_id.clone()),
        user_id: sea_orm::Set(user_id),
        permission: sea_orm::Set(permission.to_string()),
        created_at: sea_orm::Set(chrono::Utc::now().timestamp()),
    }
    .insert(f.server.db.as_ref())
    .await
    .unwrap();
}

#[tokio::test]
async fn test_upload_link_create_basic() {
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
    assert_eq!(resp.status(), 200, "create upload link failed");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(
        !body["token"].as_str().unwrap_or("").is_empty(),
        "token must not be empty"
    );
}

/// The target directory must exist and be a directory when the link is created.
/// Previously a typo returned 200 and the first upload silently created the
/// directory, while a link aimed at a file only failed later on upload.
#[tokio::test]
async fn upload_link_requires_an_existing_directory_target() {
    let f = TestFixture::new().await;
    let up = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "file.txt", b"x")
        .await;
    assert!(up.status().is_success(), "seed upload failed");
    let dir = f.client.create_dir(&f.api_token, &f.repo_id, "/sub").await;
    assert!(dir.status().is_success(), "creating /sub failed");

    // Missing directory: 404 and no row.
    let resp = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/definitely-not-here",
            }),
        )
        .await;
    assert_eq!(
        resp.status(),
        404,
        "a missing target directory must not mint a link"
    );
    let links: serde_json::Value = f
        .client
        .get("/api/v2.1/upload-links/", Some(&f.api_token))
        .await
        .json()
        .await
        .unwrap();
    assert!(
        links.as_array().unwrap().is_empty(),
        "a failed creation must not leave a link behind: {links}"
    );

    // Existing file: 400 and no row.
    let resp = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/file.txt",
            }),
        )
        .await;
    assert_eq!(resp.status(), 400, "a file is not an upload directory");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(
        body["error_msg"]
            .as_str()
            .unwrap_or("")
            .contains("directory"),
        "unexpected error body: {body}"
    );
    let links: serde_json::Value = f
        .client
        .get("/api/v2.1/upload-links/", Some(&f.api_token))
        .await
        .json()
        .await
        .unwrap();
    assert!(
        links.as_array().unwrap().is_empty(),
        "a file target must not leave a link behind: {links}"
    );

    // An existing directory works; the stored path is the canonical spelling.
    for path in ["/sub", "/sub/"] {
        let resp = f
            .client
            .post_json(
                "/api/v2.1/upload-links/",
                Some(&f.api_token),
                &serde_json::json!({"repo_id": f.repo_id, "path": path}),
            )
            .await;
        assert_eq!(resp.status(), 200, "creating a link for {path} failed");
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["path"], "/sub", "the path must be normalized");
    }
}

/// The creation response reports the deadline actually stored on the link. It
/// used to hard-code `expire_date: null` / `is_expired: false` regardless.
#[tokio::test]
async fn upload_link_create_response_reports_the_real_expiry() {
    let f = TestFixture::new().await;
    let now = chrono::Utc::now().timestamp();

    let resp = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/",
                "expire_days": 7,
            }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let created: serde_json::Value = resp.json().await.unwrap();
    let expire = created["expire_date"]
        .as_i64()
        .expect("create response must carry expire_date");
    assert!(
        (now + 7 * 86400 - 5..=now + 7 * 86400 + 5).contains(&expire),
        "expire_date {expire} should be about {}",
        now + 7 * 86400
    );
    assert_eq!(created["is_expired"], false);

    let token = created["token"].as_str().unwrap().to_string();
    let detail: serde_json::Value = f
        .client
        .get(
            &format!("/api/v2.1/upload-links/{token}/"),
            Some(&f.api_token),
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        created["expire_date"], detail["expire_date"],
        "create and detail responses must agree"
    );

    // Omitting the field and sending 0 both mean "never expires" and report null.
    for body in [
        serde_json::json!({"repo_id": f.repo_id, "path": "/"}),
        serde_json::json!({"repo_id": f.repo_id, "path": "/", "expire_days": 0}),
    ] {
        let resp = f
            .client
            .post_json("/api/v2.1/upload-links/", Some(&f.api_token), &body)
            .await;
        assert_eq!(resp.status(), 200);
        let created: serde_json::Value = resp.json().await.unwrap();
        assert!(created["expire_date"].is_null(), "{created}");
        assert_eq!(created["is_expired"], false);
    }
}

#[tokio::test]
async fn test_upload_link_create_with_password() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/",
                "password": "uploadpass",
            }),
        )
        .await;
    assert_eq!(
        resp.status(),
        200,
        "create upload link with password failed"
    );
    let body: serde_json::Value = resp.json().await.unwrap();
    let token = body["token"].as_str().unwrap().to_string();
    assert!(!token.is_empty());

    let list = f
        .client
        .get("/api/v2.1/upload-links/", Some(&f.api_token))
        .await;
    assert_eq!(list.status(), 200);
    let list_body: serde_json::Value = list.json().await.unwrap();
    let links = list_body.as_array().unwrap();
    let ul = links.iter().find(|l| l["token"] == token).unwrap();
    assert_eq!(
        ul["has_password"], true,
        "upload link should have has_password=true"
    );
}

/// The upload-link password is never taken from the query string: `?password=`
/// must not unlock the page (it would otherwise leak into browser history,
/// referrers and access logs), while the header does unlock it.
#[tokio::test]
async fn test_upload_link_password_ignores_query_string() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/",
                "password": "uploadpass",
            }),
        )
        .await;
    assert_eq!(resp.status(), 200, "create upload link with password");
    let token = resp.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let raw = reqwest::Client::builder().no_proxy().build().unwrap();

    // Correct password in the query string is ignored → still the form.
    let ignored = raw
        .get(format!(
            "{}/u/{}/?password=uploadpass",
            f.server.base_url, token
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(ignored.status(), 200);
    let body = ignored.text().await.unwrap();
    assert!(
        body.contains("Password Required"),
        "a query-string password must not unlock the upload link"
    );

    // The header does unlock it, and marks the session with a cookie so the
    // upload-URL API subsequently grants a token.
    let browser = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .cookie_store(true)
        .build()
        .unwrap();
    let ok = browser
        .get(format!("{}/u/{}/", f.server.base_url, token))
        .header("X-Seafile-Sharelink-Password", "uploadpass")
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    assert!(
        ok.headers().get(reqwest::header::SET_COOKIE).is_some(),
        "a valid header password must set the unlock cookie"
    );
    let body = ok.text().await.unwrap();
    assert!(
        !body.contains("Password Required"),
        "the header password must unlock the upload link"
    );

    let url_resp = browser
        .get(format!(
            "{}/api/v2.1/upload-links/{}/upload/",
            f.server.base_url, token
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        url_resp.status(),
        200,
        "the unlock cookie must authorise the upload URL"
    );
}

#[tokio::test]
async fn test_upload_link_create_with_description() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/",
                "description": "test description",
            }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let token = body["token"].as_str().unwrap().to_string();

    let list = f
        .client
        .get("/api/v2.1/upload-links/", Some(&f.api_token))
        .await;
    assert_eq!(list.status(), 200);
    let list_body: serde_json::Value = list.json().await.unwrap();
    let links = list_body.as_array().unwrap();
    let ul = links.iter().find(|l| l["token"] == token).unwrap();
    assert_eq!(ul["description"], "test description");
}

#[tokio::test]
async fn test_upload_link_list_filter_by_repo_and_path() {
    let f = TestFixture::new().await;

    let _resp = f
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

    let list = f
        .client
        .get(
            &format!("/api/v2.1/upload-links/?repo_id={}&path=/", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(list.status(), 200);
    let body: serde_json::Value = list.json().await.unwrap();
    let links = body.as_array().unwrap();
    assert!(!links.is_empty(), "should find upload link for this path");

    let list2 = f
        .client
        .get(
            &format!(
                "/api/v2.1/upload-links/?repo_id={}&path=/nonexistent",
                f.repo_id
            ),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(list2.status(), 200);
    let body2: serde_json::Value = list2.json().await.unwrap();
    let links2 = body2.as_array().unwrap();
    assert!(
        links2.is_empty(),
        "should not find upload link for non-matching path"
    );
}

#[tokio::test]
async fn test_upload_link_list_response_fields() {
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

    let list = f
        .client
        .get("/api/v2.1/upload-links/", Some(&f.api_token))
        .await;
    assert_eq!(list.status(), 200);
    let body: serde_json::Value = list.json().await.unwrap();
    let links = body.as_array().unwrap();
    assert!(!links.is_empty(), "should have at least one upload link");

    let link = &links[0];
    assert!(
        !link["token"].as_str().unwrap_or("").is_empty(),
        "token missing"
    );
    assert!(
        link["has_password"].is_boolean(),
        "has_password should be boolean"
    );
    assert!(
        link.get("expire_at").is_some(),
        "expire_at should be present"
    );
    assert!(link.get("view_cnt").is_some(), "view_cnt should be present");
}

#[tokio::test]
async fn test_upload_link_get_detail() {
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
    let token = resp.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let detail = f
        .client
        .get(
            &format!("/api/v2.1/upload-links/{}/", token),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(detail.status(), 200);
    let body: serde_json::Value = detail.json().await.unwrap();
    assert_eq!(body["token"], token);
    assert_eq!(body["repo_id"], f.repo_id);
    assert_eq!(body["path"], "/");
    assert!(body["view_cnt"].is_number(), "view_cnt should be a number");
    assert_eq!(body["has_password"], false);
}

#[tokio::test]
async fn test_upload_link_update_password() {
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
    let body: serde_json::Value = resp.json().await.unwrap();
    let token = body["token"].as_str().unwrap().to_string();

    let upd = f
        .client
        .put_json(
            &format!("/api/v2.1/upload-links/{}/", token),
            Some(&f.api_token),
            &serde_json::json!({"password": "newpass"}),
        )
        .await;
    assert_eq!(upd.status(), 200, "update password should succeed");

    let detail = f
        .client
        .get(
            &format!("/api/v2.1/upload-links/{}/", token),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(detail.status(), 200);
    let body: serde_json::Value = detail.json().await.unwrap();
    assert_eq!(body["has_password"], true, "password should be set");
}

#[tokio::test]
async fn test_upload_link_clear_password() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/",
                "password": "secret",
            }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let token = body["token"].as_str().unwrap().to_string();

    let upd = f
        .client
        .put_json(
            &format!("/api/v2.1/upload-links/{}/", token),
            Some(&f.api_token),
            &serde_json::json!({"password": null}),
        )
        .await;
    assert_eq!(upd.status(), 200, "clear password should succeed");

    let detail = f
        .client
        .get(
            &format!("/api/v2.1/upload-links/{}/", token),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(detail.status(), 200);
    let body: serde_json::Value = detail.json().await.unwrap();
    assert_eq!(body["has_password"], false, "password should be cleared");
}

#[tokio::test]
async fn test_upload_link_update_description() {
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
    let body: serde_json::Value = resp.json().await.unwrap();
    let token = body["token"].as_str().unwrap().to_string();

    let upd = f
        .client
        .put_json(
            &format!("/api/v2.1/upload-links/{}/", token),
            Some(&f.api_token),
            &serde_json::json!({"description": "updated desc"}),
        )
        .await;
    assert_eq!(upd.status(), 200, "update description should succeed");

    let detail = f
        .client
        .get(
            &format!("/api/v2.1/upload-links/{}/", token),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(detail.status(), 200);
    let body: serde_json::Value = detail.json().await.unwrap();
    assert_eq!(body["description"], "updated desc");
}

#[tokio::test]
async fn test_upload_link_update_other_fails() {
    let f = TestFixture::new().await;
    let db = &*f.server.db;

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
    let body: serde_json::Value = resp.json().await.unwrap();
    let token = body["token"].as_str().unwrap().to_string();

    let _user2_id = create_test_user(db, "user2-ul@test.com", "password2").await;
    let resp2 = f.client.login("user2-ul@test.com", "password2").await;
    assert_eq!(resp2.status(), 200);
    let token2_val: serde_json::Value = resp2.json().await.unwrap();
    let api_token2 = token2_val["token"].as_str().unwrap().to_string();

    let upd = f
        .client
        .put_json(
            &format!("/api/v2.1/upload-links/{}/", token),
            Some(&api_token2),
            &serde_json::json!({"description": "hacked"}),
        )
        .await;
    assert_eq!(upd.status(), 404, "non-owner update must return 404");
}

#[tokio::test]
async fn test_upload_link_update_nonexistent() {
    let f = TestFixture::new().await;

    let upd = f
        .client
        .put_json(
            "/api/v2.1/upload-links/nonexistent-token/",
            Some(&f.api_token),
            &serde_json::json!({"description": "test"}),
        )
        .await;
    assert_eq!(upd.status(), 404, "non-existent token must return 404");
}

#[tokio::test]
async fn test_upload_link_delete_own() {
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
    let body: serde_json::Value = resp.json().await.unwrap();
    let token = body["token"].as_str().unwrap().to_string();

    let list = f
        .client
        .get("/api/v2.1/upload-links/", Some(&f.api_token))
        .await;
    assert_eq!(list.status(), 200);
    let list_body: serde_json::Value = list.json().await.unwrap();
    assert_eq!(list_body.as_array().unwrap().len(), 1);

    let del = f
        .client
        .delete(
            &format!("/api/v2.1/upload-links/{}/", token),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(del.status(), 200, "delete should succeed");

    let detail = f
        .client
        .get(
            &format!("/api/v2.1/upload-links/{}/", token),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(detail.status(), 404, "deleted link should be gone");
}

#[tokio::test]
async fn test_upload_link_delete_other_fails() {
    let f = TestFixture::new().await;
    let db = &*f.server.db;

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
    let body: serde_json::Value = resp.json().await.unwrap();
    let token = body["token"].as_str().unwrap().to_string();

    let _user2_id = create_test_user(db, "user2-del@test.com", "password2").await;
    let resp2 = f.client.login("user2-del@test.com", "password2").await;
    assert_eq!(resp2.status(), 200);
    let token2_val: serde_json::Value = resp2.json().await.unwrap();
    let api_token2 = token2_val["token"].as_str().unwrap().to_string();

    let del = f
        .client
        .delete(
            &format!("/api/v2.1/upload-links/{}/", token),
            Some(&api_token2),
        )
        .await;
    assert_eq!(del.status(), 403, "other user's delete must return 403");

    let detail = f
        .client
        .get(
            &format!("/api/v2.1/upload-links/{}/", token),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(detail.status(), 200, "link should still be valid");
}

#[tokio::test]
async fn test_upload_link_get_upload_url() {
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
    let body: serde_json::Value = resp.json().await.unwrap();
    let token = body["token"].as_str().unwrap().to_string();

    let url_resp = f
        .client
        .get(
            &format!("/api/v2.1/upload-links/{}/upload/", token),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(url_resp.status(), 200, "should return upload URL");
    let url_body: serde_json::Value = url_resp.json().await.unwrap();
    let upload_link = url_body["upload_link"].as_str().unwrap();
    assert!(
        upload_link.starts_with("/upload-aj/"),
        "upload link should start with /upload-aj/"
    );
    assert!(
        upload_link.len() > "/upload-aj/".len(),
        "upload link should contain a token"
    );
}

/// Security: a non-member must not be able to create an upload link into
/// someone else's repo.
#[tokio::test]
async fn test_upload_link_create_non_member_forbidden() {
    let f = TestFixture::new().await;
    create_test_user(f.server.db.as_ref(), "other@example.com", "password123").await;
    let resp = f.client.login("other@example.com", "password123").await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let b_token = body["token"].as_str().unwrap().to_string();

    let resp = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&b_token),
            &serde_json::json!({ "repo_id": f.repo_id, "path": "/" }),
        )
        .await;
    assert_eq!(resp.status(), 403);
}

/// Security: a read-only member must not be able to create an anonymous
/// *write* upload link into the repo (previously only read permission was
/// checked, letting read-only members mint links that bypass their role).
#[tokio::test]
async fn test_upload_link_create_readonly_member_forbidden() {
    let f = TestFixture::new().await;
    let b_id = create_test_user(f.server.db.as_ref(), "ro@example.com", "password123").await;
    add_member(&f, b_id, "r").await;

    let resp = f.client.login("ro@example.com", "password123").await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let b_token = body["token"].as_str().unwrap().to_string();

    let resp = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&b_token),
            &serde_json::json!({ "repo_id": f.repo_id, "path": "/" }),
        )
        .await;
    assert_eq!(resp.status(), 403);
}

/// Security: a password-protected upload link must not yield an upload URL
/// without the password (previously the password was never checked).
#[tokio::test]
async fn test_upload_link_upload_url_requires_password() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({ "repo_id": f.repo_id, "path": "/", "password": "uploadpass" }),
        )
        .await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let token = body["token"].as_str().unwrap().to_string();

    let url_resp = f
        .client
        .get(&format!("/api/v2.1/upload-links/{}/upload/", token), None)
        .await;
    assert_eq!(url_resp.status(), 403);
}

/// The official flow: submitting the password via the web form sets a session
/// flag; the upload URL is then granted to that session.
#[tokio::test]
async fn test_upload_link_upload_url_after_password_form() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({ "repo_id": f.repo_id, "path": "/", "password": "uploadpass" }),
        )
        .await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let token = body["token"].as_str().unwrap().to_string();

    // Browser session with cookie store.
    let browser = common::client::TestClient::new_with_cookies(&f.server.base_url);

    // Submit the password via the web form. The cookie-enabled client follows
    // the redirect, so we accept either the redirect or the final page.
    let resp = browser
        .post_ui_form(&format!("/u/{}/", token), &[("password", "uploadpass")])
        .await;
    assert!(
        resp.status().is_redirection() || resp.status().is_success(),
        "password POST should redirect or succeed, got {}",
        resp.status()
    );

    let url_resp = browser
        .get(&format!("/api/v2.1/upload-links/{}/upload/", token), None)
        .await;
    assert_eq!(
        url_resp.status(),
        200,
        "upload URL should be granted after password"
    );

    let fresh = common::client::TestClient::new_with_cookies(&f.server.base_url);
    let url_resp = fresh
        .get(&format!("/api/v2.1/upload-links/{}/upload/", token), None)
        .await;
    assert_eq!(url_resp.status(), 403);
}

#[tokio::test]
async fn test_upload_link_get_nonexistent() {
    let f = TestFixture::new().await;

    let detail = f
        .client
        .get(
            "/api/v2.1/upload-links/nonexistent-token/",
            Some(&f.api_token),
        )
        .await;
    assert_eq!(
        detail.status(),
        404,
        "non-existent upload link must return 404"
    );
}

#[tokio::test]
async fn test_upload_link_list_repo_links() {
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

    let list = f
        .client
        .get(
            &format!("/api/v2.1/repos/{}/upload-links/", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(list.status(), 200);
    let body: serde_json::Value = list.json().await.unwrap();
    let links = body.as_array().unwrap();
    assert!(!links.is_empty(), "should find upload link for this repo");
    assert_eq!(links[0]["repo_id"], f.repo_id);
}

#[tokio::test]
async fn test_upload_link_view_page_expired() {
    let f = TestFixture::new().await;

    // Negative expire_days is rejected now, so create a valid link and move its
    // stored deadline into the past to exercise expiry on the page.
    let resp = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/",
                "expire_days": 1,
            }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let token = body["token"].as_str().unwrap().to_string();
    let expired = f
        .server
        .repos
        .upload_link
        .update(
            &token,
            f.user_id,
            Some(Some(chrono::Utc::now().timestamp() - 1)),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(expired, "the upload link row must be updated");

    let page = f.client.get(&format!("/u/{}/", token), None).await;
    assert_eq!(page.status(), 404, "expired upload link must return 404");
}

/// U.18 — DELETE /api/v2.1/upload-links/clean-invalid/ — removes expired
/// links while keeping valid ones.
#[tokio::test]
async fn test_upload_link_clean_invalid_removes_expired() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({"repo_id": f.repo_id, "path": "/"}),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let keep_token = body["token"].as_str().unwrap().to_string();

    let resp2 = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({"repo_id": f.repo_id, "path": "/", "expire_days": 1}),
        )
        .await;
    assert_eq!(resp2.status(), 200);
    let body2: serde_json::Value = resp2.json().await.unwrap();
    let expired_token = body2["token"].as_str().unwrap().to_string();
    let expired = f
        .server
        .repos
        .upload_link
        .update(
            &expired_token,
            f.user_id,
            Some(Some(chrono::Utc::now().timestamp() - 1)),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(expired, "the upload link row must be updated");

    let clean = f
        .client
        .delete("/api/v2.1/upload-links/clean-invalid/", Some(&f.api_token))
        .await;
    assert_eq!(clean.status(), 200);
    let clean_body: serde_json::Value = clean.json().await.unwrap();
    assert_eq!(clean_body["deleted"], 1);

    let keep = f
        .client
        .get(
            &format!("/api/v2.1/upload-links/{}/", keep_token),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(keep.status(), 200);
    let gone = f
        .client
        .get(
            &format!("/api/v2.1/upload-links/{}/", expired_token),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(gone.status(), 404);
}

/// An upload link is an add-only capability: the public page never sends
/// `replace=1`, and a hand-crafted request must not turn it into an overwrite
/// primitive for files the link creator already had in the directory.
#[tokio::test]
async fn upload_link_replace_does_not_overwrite_existing_file() {
    let f = TestFixture::new().await;

    let seed = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "link.txt", b"original")
        .await;
    assert!(seed.status().is_success(), "seed the original file");

    let created = f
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
    assert_eq!(created.status(), 200, "create upload link");
    let token = created.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let url_resp = f
        .client
        .get(
            &format!("/api/v2.1/upload-links/{token}/upload/"),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(url_resp.status(), 200, "mint an anonymous upload URL");
    let upload_url = url_resp.json::<serde_json::Value>().await.unwrap()["upload_link"]
        .as_str()
        .unwrap()
        .to_string();

    let file_part = reqwest::multipart::Part::bytes(b"replaced".to_vec())
        .file_name("link.txt".to_string())
        .mime_str("text/plain")
        .unwrap();
    let form = reqwest::multipart::Form::new()
        .part("file", file_part)
        .text("parent_dir", "/");
    let anonymous = reqwest::Client::builder().no_proxy().build().unwrap();
    let resp = anonymous
        .post(format!("{}{}?replace=1", f.server.base_url, upload_url))
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "anonymous upload should still succeed");

    let content = f
        .client
        .download_file(&f.api_token, &f.repo_id, "/link.txt")
        .await
        .bytes()
        .await
        .unwrap();
    assert_eq!(
        content.as_ref(),
        b"original",
        "an upload link must not overwrite an existing file"
    );

    let listing = f
        .client
        .list_dir(&f.api_token, &f.repo_id, "/")
        .await
        .json::<serde_json::Value>()
        .await
        .unwrap()
        .to_string();
    assert!(
        listing.contains("link (1).txt"),
        "the new upload should get a unique name: {listing}"
    );
}

/// POST a multipart upload through a minted `/upload-aj/{token}` URL.
async fn post_upload_via_token(f: &TestFixture, upload_url: &str) -> reqwest::Response {
    let file_part = reqwest::multipart::Part::bytes(b"probe".to_vec())
        .file_name("probe.txt".to_string())
        .mime_str("text/plain")
        .unwrap();
    let form = reqwest::multipart::Form::new()
        .part("file", file_part)
        .text("parent_dir", "/");
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{}{}", f.server.base_url, upload_url))
        .multipart(form)
        .send()
        .await
        .unwrap()
}

/// The upload token minted from a link outlives the link's own gates for up to an
/// hour. A password change must revoke it, or a visitor who already exchanged the
/// link for a token keeps uploading under the password that was changed.
#[tokio::test]
async fn test_upload_link_password_update_revokes_minted_upload_token() {
    let f = TestFixture::new().await;

    let created = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/",
                "password": "uploadpass",
            }),
        )
        .await;
    assert_eq!(created.status(), 200);
    let token = created.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    // Pass the password form, then mint the upload URL the way the public page does.
    let browser = common::client::TestClient::new_with_cookies(&f.server.base_url);
    let unlocked = browser
        .post_ui_form(&format!("/u/{}/", token), &[("password", "uploadpass")])
        .await;
    assert!(
        unlocked.status().is_redirection() || unlocked.status().is_success(),
        "password POST should redirect or succeed, got {}",
        unlocked.status()
    );
    let url_resp = browser
        .get(&format!("/api/v2.1/upload-links/{}/upload/", token), None)
        .await;
    assert_eq!(url_resp.status(), 200, "the unlock cookie grants a URL");
    let upload_url = url_resp.json::<serde_json::Value>().await.unwrap()["upload_link"]
        .as_str()
        .unwrap()
        .to_string();

    let before = post_upload_via_token(&f, &upload_url).await;
    assert_eq!(before.status(), 200, "a fresh upload token must work");

    let upd = f
        .client
        .put_json(
            &format!("/api/v2.1/upload-links/{}/", token),
            Some(&f.api_token),
            &serde_json::json!({"password": "newpass"}),
        )
        .await;
    assert_eq!(upd.status(), 200, "update password should succeed");

    let after = post_upload_via_token(&f, &upload_url).await;
    assert!(
        matches!(after.status().as_u16(), 400 | 403),
        "a token minted under the old password must be revoked, got {}",
        after.status()
    );
}

/// The same for the link's expiry: shortening it must invalidate tokens minted
/// while the longer deadline was in force.
#[tokio::test]
async fn test_upload_link_expiry_update_revokes_minted_upload_token() {
    let f = TestFixture::new().await;

    let created = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({"repo_id": f.repo_id, "path": "/"}),
        )
        .await;
    assert_eq!(created.status(), 200);
    let token = created.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let url_resp = f
        .client
        .get(
            &format!("/api/v2.1/upload-links/{}/upload/", token),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(url_resp.status(), 200);
    let upload_url = url_resp.json::<serde_json::Value>().await.unwrap()["upload_link"]
        .as_str()
        .unwrap()
        .to_string();

    let before = post_upload_via_token(&f, &upload_url).await;
    assert_eq!(before.status(), 200, "a fresh upload token must work");

    let upd = f
        .client
        .put_json(
            &format!("/api/v2.1/upload-links/{}/", token),
            Some(&f.api_token),
            &serde_json::json!({"expire_days": 1}),
        )
        .await;
    assert_eq!(upd.status(), 200, "update expiry should succeed");

    let after = post_upload_via_token(&f, &upload_url).await;
    assert!(
        matches!(after.status().as_u16(), 400 | 403),
        "a token minted before the expiry changed must be revoked, got {}",
        after.status()
    );
}

/// A minted upload token is handed to people the link owner does not control, so
/// the non-file form fields must stay small: before they were capped, a single
/// request could make the server buffer the whole 4 GiB upload limit in memory.
#[tokio::test]
async fn test_upload_token_rejects_an_oversized_form_field() {
    let f = TestFixture::new().await;

    let created = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({ "repo_id": f.repo_id, "path": "/" }),
        )
        .await;
    assert_eq!(created.status(), 200, "create upload link");
    let token = created.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let url_resp = f
        .client
        .get(
            &format!("/api/v2.1/upload-links/{token}/upload/"),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(url_resp.status(), 200, "mint an anonymous upload URL");
    let upload_url = url_resp.json::<serde_json::Value>().await.unwrap()["upload_link"]
        .as_str()
        .unwrap()
        .to_string();

    let form = reqwest::multipart::Form::new().text("parent_dir", "x".repeat(2 * 1024 * 1024));
    let anonymous = common::client::response_or_early_close(
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{}{}", f.server.base_url, upload_url))
            .multipart(form)
            .send()
            .await,
    );
    if let Some(resp) = anonymous {
        assert_eq!(
            resp.status(),
            413,
            "an oversized metadata field must be refused before it is buffered"
        );
    }
}
