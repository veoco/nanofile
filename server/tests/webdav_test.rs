//! Integration tests for the WebDAV endpoint and per-library WebDAV keys.

use crate::common;

use common::{TestFixture, TestServer, create_test_repo, create_test_user};
use reqwest::Method;
use sea_orm::{ActiveModelTrait, ConnectionTrait, DatabaseBackend, EntityTrait, Set, Statement};
use server::repository::member::CreateMemberParams;

/// A plain HTTP client for WebDAV requests (Basic auth not handled by
/// `TestClient`).
fn http() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn dav_url(base: &str, repo_id: &str, path: &str) -> String {
    format!("{base}/dav/{repo_id}{path}")
}

/// Send a WebDAV request with HTTP Basic auth.
async fn dav(
    client: &reqwest::Client,
    method: &str,
    url: &str,
    email: &str,
    key: &str,
) -> reqwest::Response {
    let m = Method::from_bytes(method.as_bytes()).unwrap();
    client
        .request(m, url)
        .basic_auth(email, Some(key))
        .send()
        .await
        .unwrap()
}

/// Generate a WebDAV key for `token`'s user on `repo_id` and return it.
/// WebDAV keys are ordinary unified API keys carrying `webdav.*` and bound to
/// one library, so they are minted through the unified management API.
async fn gen_key(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    repo_id: &str,
    name: &str,
) -> String {
    gen_key_with_permission(client, base, token, repo_id, name, "rw").await
}

/// Generate a WebDAV key with an explicit permission ("rw" or "r").
async fn gen_key_with_permission(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    repo_id: &str,
    name: &str,
    permission: &str,
) -> String {
    gen_key_with_permission_and_id(client, base, token, repo_id, name, permission)
        .await
        .0
}

/// Generate a WebDAV key and return its plaintext plus its key id.
async fn gen_key_with_permission_and_id(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    repo_id: &str,
    name: &str,
    permission: &str,
) -> (String, i64) {
    let capabilities = if permission == "r" {
        serde_json::json!(["webdav.read"])
    } else {
        serde_json::json!(["webdav.read", "webdav.write"])
    };
    let resp = client
        .post(format!("{base}/api/keys/"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "name": name,
            "capabilities": capabilities,
            "repo_permissions": [{ "repo_id": repo_id, "permission": permission }],
            "never": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "generate webdav key failed");
    let body: serde_json::Value = resp.json().await.unwrap();
    (
        body["key"].as_str().unwrap().to_string(),
        body["id"].as_i64().unwrap(),
    )
}

/// PUT a file over WebDAV.
async fn dav_put(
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

/// GET a file over WebDAV.
async fn dav_get(
    client: &reqwest::Client,
    base: &str,
    repo_id: &str,
    path: &str,
    email: &str,
    key: &str,
) -> reqwest::Response {
    dav(client, "GET", &dav_url(base, repo_id, path), email, key).await
}

/// Send a WebDAV MOVE or COPY with a `Destination` header and an optional
/// `Overwrite` header.
#[allow(clippy::too_many_arguments)]
async fn dav_move_copy(
    client: &reqwest::Client,
    base: &str,
    repo_id: &str,
    method: &str,
    src: &str,
    dst: &str,
    email: &str,
    key: &str,
    overwrite: Option<&str>,
) -> reqwest::Response {
    let m = Method::from_bytes(method.as_bytes()).unwrap();
    let mut request = client
        .request(m, dav_url(base, repo_id, src))
        .basic_auth(email, Some(key))
        .header("Destination", dav_url(base, repo_id, dst));
    if let Some(overwrite) = overwrite {
        request = request.header("Overwrite", overwrite);
    }
    request.send().await.unwrap()
}

/// Add a second library member with rw permission and return their API token.
async fn add_rw_member(f: &TestFixture, email: &str) -> String {
    let user_id = common::create_test_user(f.server.db.as_ref(), email, "password").await;
    common::add_repo_member(f.server.db.as_ref(), &f.repo_id, user_id, "rw").await;
    let client = f.server.client();
    let resp = client.login(email, "password").await;
    assert_eq!(resp.status(), 200, "login failed for {email}");
    let body: serde_json::Value = resp.json().await.unwrap();
    body["token"].as_str().unwrap().to_string()
}

/// Make every commit for this library fail at the INSERT, leaving the previous
/// HEAD in place. Used to inject a failure after the tree objects are written.
async fn fail_commits_for_repo(f: &TestFixture, trigger: &str) {
    let sql = format!(
        "CREATE TRIGGER {trigger} BEFORE INSERT ON commits \
         WHEN NEW.repo_id = '{}' AND NEW.description NOT LIKE 'Deleted%' \
         BEGIN SELECT RAISE(ABORT, 'injected commit failure'); END",
        f.repo_id
    );
    f.server
        .db
        .execute_raw(Statement::from_string(DatabaseBackend::Sqlite, sql))
        .await
        .unwrap();
}

async fn drop_fail_commits_trigger(f: &TestFixture, trigger: &str) {
    f.server
        .db
        .execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            format!("DROP TRIGGER {trigger}"),
        ))
        .await
        .unwrap();
}

/// Send a MOVE or COPY with an explicit Depth header.
#[allow(clippy::too_many_arguments)]
async fn dav_move_copy_depth(
    client: &reqwest::Client,
    base: &str,
    repo_id: &str,
    method: &str,
    src: &str,
    dst: &str,
    email: &str,
    key: &str,
    depth: &str,
) -> reqwest::Response {
    let m = Method::from_bytes(method.as_bytes()).unwrap();
    client
        .request(m, dav_url(base, repo_id, src))
        .basic_auth(email, Some(key))
        .header("Destination", dav_url(base, repo_id, dst))
        .header("Depth", depth)
        .send()
        .await
        .unwrap()
}

async fn lock_via_sync(f: &TestFixture, path: &str) {
    let resp = f
        .client
        .put_sync(
            &format!("/seafhttp/repo/{}/lock-file?p={path}", f.repo_id),
            &f.sync_token,
            vec![],
        )
        .await;
    assert_eq!(resp.status(), 200, "locking {path} failed");
}

#[tokio::test]
async fn test_auth_no_key_unauthorized_with_challenge() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();

    let resp = client
        .get(dav_url(base, &f.repo_id, "/"))
        .basic_auth(&f.email, Some("whatever"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    let www = resp.headers().get("www-authenticate");
    assert!(www.is_some());
    assert!(www.unwrap().to_str().unwrap().contains("Basic"));
}

#[tokio::test]
async fn test_auth_wrong_key_unauthorized() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();

    gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;
    let resp = dav(
        &client,
        "PROPFIND",
        &dav_url(base, &f.repo_id, "/"),
        &f.email,
        "definitely-not-the-key",
    )
    .await;
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn test_auth_nonexistent_repo_not_found() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();

    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;
    let resp = dav(
        &client,
        "PROPFIND",
        &dav_url(base, "0000000000000000000000000000000000000000", "/"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn test_auth_non_member_unauthorized() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();

    // A user who is not a member of the repo — auth fails even with a
    // well-formed key attempt because the membership check never passes.
    create_test_user(f.server.db.as_ref(), "outsider@example.com", "password").await;
    let resp = dav(
        &client,
        "PROPFIND",
        &dav_url(base, &f.repo_id, "/"),
        "outsider@example.com",
        "any-key",
    )
    .await;
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn test_auth_readonly_member_cannot_write() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();

    let member_id = create_test_user(f.server.db.as_ref(), "reader@example.com", "password").await;
    f.server
        .repos
        .member
        .create_member(CreateMemberParams {
            repo_id: f.repo_id.clone(),
            user_id: member_id,
            permission: "r".to_string(),
            created_at: chrono::Utc::now().timestamp(),
        })
        .await
        .unwrap();

    let resp = f.client.login("reader@example.com", "password").await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let reader_token = body["token"].as_str().unwrap().to_string();
    let reader_key = gen_key(&client, base, &reader_token, &f.repo_id, "reader").await;

    let resp = dav(
        &client,
        "PROPFIND",
        &dav_url(base, &f.repo_id, "/"),
        "reader@example.com",
        &reader_key,
    )
    .await;
    assert_eq!(resp.status(), 207);

    let resp = dav_put(
        &client,
        base,
        &f.repo_id,
        "/no.txt",
        "reader@example.com",
        &reader_key,
        b"nope",
    )
    .await;
    assert_eq!(resp.status(), 403);
}

#[tokio::test]
async fn test_readonly_key_cannot_write() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();

    let key = gen_key_with_permission(&client, base, &f.api_token, &f.repo_id, "ro", "r").await;

    let resp = dav(
        &client,
        "PROPFIND",
        &dav_url(base, &f.repo_id, "/"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 207);

    let resp = dav_put(
        &client, base, &f.repo_id, "/no.txt", &f.email, &key, b"nope",
    )
    .await;
    assert_eq!(resp.status(), 403);
}

#[tokio::test]
async fn test_rw_key_still_writes() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();

    let key = gen_key_with_permission(&client, base, &f.api_token, &f.repo_id, "rw", "rw").await;
    let resp = dav_put(
        &client, base, &f.repo_id, "/ok.txt", &f.email, &key, b"data",
    )
    .await;
    assert_eq!(resp.status(), 201);
}

#[tokio::test]
async fn test_readonly_member_with_rw_key_still_readonly() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();

    let member_id = create_test_user(f.server.db.as_ref(), "reader@example.com", "password").await;
    f.server
        .repos
        .member
        .create_member(CreateMemberParams {
            repo_id: f.repo_id.clone(),
            user_id: member_id,
            permission: "r".to_string(),
            created_at: chrono::Utc::now().timestamp(),
        })
        .await
        .unwrap();

    let resp = f.client.login("reader@example.com", "password").await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let reader_token = body["token"].as_str().unwrap().to_string();

    let key = gen_key_with_permission(&client, base, &reader_token, &f.repo_id, "rw", "rw").await;
    let resp = dav_put(
        &client,
        base,
        &f.repo_id,
        "/no.txt",
        "reader@example.com",
        &key,
        b"nope",
    )
    .await;
    assert_eq!(resp.status(), 403);
}

#[tokio::test]
async fn test_webdav_globally_disabled() {
    let server = TestServer::start_with_webdav_enabled(false).await;
    let client = server.client();
    create_test_user(server.db.as_ref(), "t@example.com", "password").await;
    let resp = client.login("t@example.com", "password").await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let token = body["token"].as_str().unwrap().to_string();
    let repo_id = create_test_repo(&client, &token, "repo").await;

    let http = http();
    let resp = http
        .get(dav_url(&server.base_url, &repo_id, "/"))
        .basic_auth("t@example.com", Some("any"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
}

#[tokio::test]
async fn test_encrypted_repo_webdav_forbidden() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();

    let resp = f
        .client
        .create_encrypted_repo_with_password(&f.api_token, "enc", "secret-pw")
        .await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let enc_repo_id = body["id"].as_str().unwrap().to_string();

    let resp = dav(
        &client,
        "PROPFIND",
        &dav_url(base, &enc_repo_id, "/"),
        &f.email,
        "some-key",
    )
    .await;
    assert_eq!(resp.status(), 403);
}

#[tokio::test]
async fn test_put_get_roundtrip() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    let data = b"hello webdav";
    let resp = dav_put(
        &client,
        base,
        &f.repo_id,
        "/hello.txt",
        &f.email,
        &key,
        data,
    )
    .await;
    assert_eq!(resp.status(), 201);

    let resp = dav_get(&client, base, &f.repo_id, "/hello.txt", &f.email, &key).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), data);
}

#[tokio::test]
async fn test_put_large_file_crosses_blocks() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    // >10MiB of varied bytes so the streaming CDC chunker spans multiple
    // blocks at seafile's official 6 MiB/10 MiB min/max — the WebDAV PUT path
    // streams the body straight into block writes instead of buffering the
    // whole file in memory.
    let size = 10 * 1024 * 1024 + 123;
    let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
    let resp = dav_put(
        &client,
        base,
        &f.repo_id,
        "/large.bin",
        &f.email,
        &key,
        &data,
    )
    .await;
    assert_eq!(resp.status(), 201);

    let resp = dav_get(&client, base, &f.repo_id, "/large.bin", &f.email, &key).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), data.as_slice());
}

#[tokio::test]
async fn test_put_over_quota_is_507() {
    let f = TestFixture::new().await;
    let user = infra::entity::user::Entity::find_by_id(f.user_id)
        .one(&*f.server.db)
        .await
        .unwrap()
        .unwrap();
    let mut active: infra::entity::user::ActiveModel = user.into();
    active.storage_quota = Set(Some(100));
    active.update(&*f.server.db).await.unwrap();

    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;
    let resp = dav_put(
        &client,
        base,
        &f.repo_id,
        "/too-big.bin",
        &f.email,
        &key,
        &vec![7u8; 2048],
    )
    .await;
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::INSUFFICIENT_STORAGE,
        "WebDAV clients distinguish a full library from a 500"
    );
}

#[tokio::test]
async fn test_put_overwrite_returns_204() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    assert_eq!(
        dav_put(&client, base, &f.repo_id, "/a.txt", &f.email, &key, b"one")
            .await
            .status(),
        201
    );
    assert_eq!(
        dav_put(&client, base, &f.repo_id, "/a.txt", &f.email, &key, b"two")
            .await
            .status(),
        204
    );
    let resp = dav_get(&client, base, &f.repo_id, "/a.txt", &f.email, &key).await;
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"two");
}

/// A WebDAV GET serves a single range, advertises that it can, and carries a strong validator —
/// without them a media player seeking or a resumable client had to re-download the whole file.
#[tokio::test]
async fn test_get_serves_ranges_and_validators() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;
    let data = b"hello webdav webdav";
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/range.txt",
        &f.email,
        &key,
        data,
    )
    .await;

    let resp = dav_get(&client, base, &f.repo_id, "/range.txt", &f.email, &key).await;
    assert_eq!(resp.status(), 200);
    let etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .expect("a WebDAV GET must carry an ETag");
    assert_eq!(
        resp.headers()
            .get("accept-ranges")
            .map(|v| v.to_str().unwrap()),
        Some("bytes")
    );

    let m = Method::from_bytes(b"GET").unwrap();
    let resp = client
        .request(m, dav_url(base, &f.repo_id, "/range.txt"))
        .basic_auth(&f.email, Some(&key))
        .header("Range", "bytes=0-4")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 206);
    assert_eq!(
        resp.headers()
            .get("content-range")
            .map(|v| v.to_str().unwrap()),
        Some(format!("bytes 0-4/{len}", len = data.len()).as_str())
    );
    assert_eq!(
        resp.headers().get("etag").map(|v| v.to_str().unwrap()),
        Some(etag.as_str())
    );
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"hello");

    let m = Method::from_bytes(b"GET").unwrap();
    let resp = client
        .request(m, dav_url(base, &f.repo_id, "/range.txt"))
        .basic_auth(&f.email, Some(&key))
        .header("Range", "bytes=999-")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 416);
    assert_eq!(
        resp.headers()
            .get("content-range")
            .map(|v| v.to_str().unwrap()),
        Some(format!("bytes */{}", data.len()).as_str())
    );
}

/// A matching `If-None-Match` with no `Range` is a 304, so revalidation skips the body.
#[tokio::test]
async fn test_get_revalidates_with_etag() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/etag.txt",
        &f.email,
        &key,
        b"cached",
    )
    .await;

    let resp = dav_get(&client, base, &f.repo_id, "/etag.txt", &f.email, &key).await;
    let etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();

    let m = Method::from_bytes(b"GET").unwrap();
    let resp = client
        .request(m, dav_url(base, &f.repo_id, "/etag.txt"))
        .basic_auth(&f.email, Some(&key))
        .header("If-None-Match", etag.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 304);
    assert_eq!(
        resp.headers().get("etag").map(|v| v.to_str().unwrap()),
        Some(etag.as_str())
    );
    assert_eq!(resp.bytes().await.unwrap().len(), 0);
}

/// `HEAD` answers with the headers a `GET` carries — same length, validator and range support —
/// and no body.
#[tokio::test]
async fn test_head_matches_get_headers() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;
    let data = b"head test body";
    dav_put(&client, base, &f.repo_id, "/head.txt", &f.email, &key, data).await;

    let get = dav_get(&client, base, &f.repo_id, "/head.txt", &f.email, &key).await;
    let get_etag = get
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();
    let head = dav(
        &client,
        "HEAD",
        &dav_url(base, &f.repo_id, "/head.txt"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(head.status(), 200);
    assert_eq!(
        head.headers()
            .get("content-length")
            .map(|v| v.to_str().unwrap()),
        Some(data.len().to_string().as_str())
    );
    assert_eq!(
        head.headers().get("etag").map(|v| v.to_str().unwrap()),
        Some(get_etag.as_str())
    );
    assert_eq!(
        head.headers()
            .get("accept-ranges")
            .map(|v| v.to_str().unwrap()),
        Some("bytes")
    );
    assert_eq!(head.bytes().await.unwrap().len(), 0);
}

/// RFC 4918: PUT replaces a file, not a collection. The old handler replaced the
/// directory's dirent with a file, dropping its subtree without a trash record.
#[tokio::test]
async fn test_put_over_a_collection_is_method_not_allowed() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    assert_eq!(
        dav(
            &client,
            "MKCOL",
            &dav_url(base, &f.repo_id, "/subdir"),
            &f.email,
            &key
        )
        .await
        .status(),
        201
    );

    let resp = dav_put(
        &client, base, &f.repo_id, "/subdir", &f.email, &key, b"clobber",
    )
    .await;
    assert_eq!(resp.status(), 405);

    let resp = dav(
        &client,
        "PROPFIND",
        &dav_url(base, &f.repo_id, "/subdir"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 207);
}

#[tokio::test]
async fn test_put_missing_parent_conflict() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    let resp = dav_put(
        &client,
        base,
        &f.repo_id,
        "/no/such/dir/file.txt",
        &f.email,
        &key,
        b"x",
    )
    .await;
    assert_eq!(resp.status(), 409);
}

#[tokio::test]
async fn test_mkcol_and_propfind() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    let resp = dav(
        &client,
        "MKCOL",
        &dav_url(base, &f.repo_id, "/folder"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 201);

    let resp = dav(
        &client,
        "MKCOL",
        &dav_url(base, &f.repo_id, "/folder"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 405);

    let resp = dav(
        &client,
        "PROPFIND",
        &dav_url(base, &f.repo_id, "/"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 207);
    let body = resp.text().await.unwrap();
    assert!(body.contains("D:multistatus"));
    assert!(body.contains("folder"));
}

/// The reserved `_Internal` tree is hidden from PROPFIND at every depth — an unbounded walk
/// would otherwise list the server's own bookkeeping next to the user's files.
#[tokio::test]
async fn test_propfind_hides_reserved_internal() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    dav_put(
        &client,
        base,
        &f.repo_id,
        "/keep.txt",
        &f.email,
        &key,
        b"keep",
    )
    .await;
    let resp = dav(
        &client,
        "MKCOL",
        &dav_url(base, &f.repo_id, "/_Internal"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 201);
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/_Internal/bookkeeping.txt",
        &f.email,
        &key,
        b"internal",
    )
    .await;

    let m = Method::from_bytes(b"PROPFIND").unwrap();
    let resp = client
        .request(m, dav_url(base, &f.repo_id, "/"))
        .basic_auth(&f.email, Some(&key))
        .header("Depth", "infinity")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 207);
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("keep.txt"),
        "ordinary files must still be listed: {body}"
    );
    assert!(
        !body.contains("_Internal"),
        "the reserved tree leaked into the multistatus: {body}"
    );
    assert!(
        !body.contains("bookkeeping.txt"),
        "a child of the reserved tree leaked into the multistatus: {body}"
    );
}

#[tokio::test]
async fn test_delete_file_and_root() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    dav_put(&client, base, &f.repo_id, "/d.txt", &f.email, &key, b"data").await;
    let resp = dav(
        &client,
        "DELETE",
        &dav_url(base, &f.repo_id, "/d.txt"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 204);

    let resp = dav_get(&client, base, &f.repo_id, "/d.txt", &f.email, &key).await;
    assert_eq!(resp.status(), 404);

    let resp = dav(
        &client,
        "DELETE",
        &dav_url(base, &f.repo_id, "/"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 405);
}

#[tokio::test]
async fn test_move_rename() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    dav_put(&client, base, &f.repo_id, "/a.txt", &f.email, &key, b"data").await;
    let m = Method::from_bytes(b"MOVE").unwrap();
    let resp = client
        .request(m, dav_url(base, &f.repo_id, "/a.txt"))
        .basic_auth(&f.email, Some(&key))
        .header("Destination", dav_url(base, &f.repo_id, "/b.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);

    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/a.txt", &f.email, &key)
            .await
            .status(),
        404
    );
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/b.txt", &f.email, &key)
            .await
            .status(),
        200
    );
}

#[tokio::test]
async fn test_move_into_directory() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    dav_put(&client, base, &f.repo_id, "/a.txt", &f.email, &key, b"data").await;
    dav(
        &client,
        "MKCOL",
        &dav_url(base, &f.repo_id, "/subdir"),
        &f.email,
        &key,
    )
    .await;
    let m = Method::from_bytes(b"MOVE").unwrap();
    let resp = client
        .request(m, dav_url(base, &f.repo_id, "/a.txt"))
        .basic_auth(&f.email, Some(&key))
        .header("Destination", dav_url(base, &f.repo_id, "/subdir/a.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/subdir/a.txt", &f.email, &key)
            .await
            .status(),
        200
    );
}

#[tokio::test]
async fn test_move_overwrite_precondition() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    dav_put(&client, base, &f.repo_id, "/a.txt", &f.email, &key, b"a").await;
    dav_put(&client, base, &f.repo_id, "/b.txt", &f.email, &key, b"b").await;

    let m = Method::from_bytes(b"MOVE").unwrap();
    let resp = client
        .request(m, dav_url(base, &f.repo_id, "/a.txt"))
        .basic_auth(&f.email, Some(&key))
        .header("Destination", dav_url(base, &f.repo_id, "/b.txt"))
        .header("Overwrite", "F")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 412);

    let m = Method::from_bytes(b"MOVE").unwrap();
    let resp = client
        .request(m, dav_url(base, &f.repo_id, "/a.txt"))
        .basic_auth(&f.email, Some(&key))
        .header("Destination", dav_url(base, &f.repo_id, "/b.txt"))
        .header("Overwrite", "T")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    let resp = dav_get(&client, base, &f.repo_id, "/b.txt", &f.email, &key).await;
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"a");
}

#[tokio::test]
async fn test_copy_file() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    dav_put(&client, base, &f.repo_id, "/a.txt", &f.email, &key, b"data").await;
    dav(
        &client,
        "MKCOL",
        &dav_url(base, &f.repo_id, "/subdir"),
        &f.email,
        &key,
    )
    .await;
    let m = Method::from_bytes(b"COPY").unwrap();
    let resp = client
        .request(m, dav_url(base, &f.repo_id, "/a.txt"))
        .basic_auth(&f.email, Some(&key))
        .header("Destination", dav_url(base, &f.repo_id, "/subdir/a.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);

    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/a.txt", &f.email, &key)
            .await
            .status(),
        200
    );
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/subdir/a.txt", &f.email, &key)
            .await
            .status(),
        200
    );
}

#[tokio::test]
async fn test_copy_overwrite() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    dav_put(&client, base, &f.repo_id, "/a.txt", &f.email, &key, b"new").await;
    dav(
        &client,
        "MKCOL",
        &dav_url(base, &f.repo_id, "/subdir"),
        &f.email,
        &key,
    )
    .await;
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/subdir/a.txt",
        &f.email,
        &key,
        b"old",
    )
    .await;

    let m = Method::from_bytes(b"COPY").unwrap();
    let resp = client
        .request(m, dav_url(base, &f.repo_id, "/a.txt"))
        .basic_auth(&f.email, Some(&key))
        .header("Destination", dav_url(base, &f.repo_id, "/subdir/a.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    let resp = dav_get(&client, base, &f.repo_id, "/subdir/a.txt", &f.email, &key).await;
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"new");
}

#[tokio::test]
async fn test_options_headers() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    let resp = dav(
        &client,
        "OPTIONS",
        &dav_url(base, &f.repo_id, "/"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers().get("dav").unwrap(), "1, 2");
    let allow = resp
        .headers()
        .get("allow")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    for m in ["PROPFIND", "MKCOL", "MOVE", "COPY", "LOCK", "UNLOCK"] {
        assert!(allow.contains(m), "Allow header missing {m}: {allow}");
    }
}

#[tokio::test]
async fn test_propfind_properties() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    dav_put(
        &client,
        base,
        &f.repo_id,
        "/notes.txt",
        &f.email,
        &key,
        b"abc",
    )
    .await;
    let resp = dav(
        &client,
        "PROPFIND",
        &dav_url(base, &f.repo_id, "/"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 207);
    let body = resp.text().await.unwrap();
    assert!(body.contains("getcontentlength"));
    assert!(body.contains("getlastmodified"));
    assert!(body.contains("resourcetype"));
    assert!(body.contains("notes.txt"));
    assert!(body.contains(">3<") || body.contains(">3</D:getcontentlength>"));
}

#[tokio::test]
async fn test_propfind_infinity() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    dav_put(&client, base, &f.repo_id, "/top.txt", &f.email, &key, b"1").await;
    dav(
        &client,
        "MKCOL",
        &dav_url(base, &f.repo_id, "/dir"),
        &f.email,
        &key,
    )
    .await;
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/dir/deep.txt",
        &f.email,
        &key,
        b"2",
    )
    .await;

    let resp = dav(
        &client,
        "PROPFIND",
        &dav_url(base, &f.repo_id, "/"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 207);
    let body = resp.text().await.unwrap();
    assert!(body.contains("top.txt"));
    assert!(body.contains("deep.txt"));
}

#[tokio::test]
async fn test_propfind_bad_depth() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    let m = Method::from_bytes(b"PROPFIND").unwrap();
    let resp = client
        .request(m, dav_url(base, &f.repo_id, "/"))
        .basic_auth(&f.email, Some(&key))
        .header("Depth", "2")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
}

#[tokio::test]
async fn test_lock_unlock_proppatch() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    let resp = dav(
        &client,
        "LOCK",
        &dav_url(base, &f.repo_id, "/"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 200);
    assert!(resp.headers().get("lock-token").is_some());
    let body = resp.text().await.unwrap();
    assert!(body.contains("opaquelocktoken"));

    let resp = dav(
        &client,
        "UNLOCK",
        &dav_url(base, &f.repo_id, "/"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 204);

    let resp = dav(
        &client,
        "PROPPATCH",
        &dav_url(base, &f.repo_id, "/"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 207);
}

#[tokio::test]
async fn test_head() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    dav_put(
        &client, base, &f.repo_id, "/h.txt", &f.email, &key, b"12345",
    )
    .await;
    let resp = dav(
        &client,
        "HEAD",
        &dav_url(base, &f.repo_id, "/h.txt"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers().get("content-length").unwrap(), "5");
    assert!(resp.bytes().await.unwrap().is_empty());
}

#[tokio::test]
async fn test_special_characters() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    let name = "测试 文档.txt";
    let encoded = percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC);
    let path = format!("/{encoded}");
    let data = "中文内容".as_bytes();
    let resp = dav_put(&client, base, &f.repo_id, &path, &f.email, &key, data).await;
    assert_eq!(resp.status(), 201, "PUT special-char file failed");

    let resp = dav_get(&client, base, &f.repo_id, &path, &f.email, &key).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), data);
}

#[tokio::test]
async fn test_path_traversal_rejected() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    let resp = dav_get(&client, base, &f.repo_id, "/../secret", &f.email, &key).await;
    assert!(!resp.status().is_success());
}

/// REST and WebDAV are two front ends over one library store: a write through
/// either must be visible, readable and movable through the other. Each surface
/// has its own tests; this one pins the shared state between them.
#[tokio::test]
async fn rest_and_webdav_share_one_library_state() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    // REST upload -> WebDAV read.
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "from-rest.txt", b"rest")
        .await;
    assert_eq!(resp.status(), 200);
    let resp = dav_get(&client, base, &f.repo_id, "/from-rest.txt", &f.email, &key).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"rest");

    // WebDAV PUT -> REST read.
    let resp = dav_put(
        &client,
        base,
        &f.repo_id,
        "/from-dav.txt",
        &f.email,
        &key,
        b"dav",
    )
    .await;
    assert_eq!(resp.status(), 201);
    let resp = f
        .client
        .download_file(&f.api_token, &f.repo_id, "/from-dav.txt")
        .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"dav");

    // WebDAV MOVE across parents and rename -> REST sees only the new path.
    assert_eq!(
        dav(
            &client,
            "MKCOL",
            &dav_url(base, &f.repo_id, "/moved"),
            &f.email,
            &key
        )
        .await
        .status(),
        201
    );
    let resp = client
        .request(
            Method::from_bytes(b"MOVE").unwrap(),
            dav_url(base, &f.repo_id, "/from-dav.txt"),
        )
        .basic_auth(&f.email, Some(&key))
        .header(
            "Destination",
            dav_url(base, &f.repo_id, "/moved/renamed.txt"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);

    let resp = f
        .client
        .download_file(&f.api_token, &f.repo_id, "/moved/renamed.txt")
        .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"dav");
    // `download_file` asserts on the link step, so ask for the metadata instead:
    // the old path must be gone.
    let resp = f
        .client
        .get(
            &format!("/api2/repos/{}/file/detail/?p=/from-dav.txt", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 404, "the old path must be gone");
}

#[tokio::test]
async fn test_delete_key_revokes_access() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();

    let (plaintext, key_id) =
        gen_key_with_permission_and_id(&client, base, &f.api_token, &f.repo_id, "dev", "rw").await;

    assert_eq!(
        dav(
            &client,
            "PROPFIND",
            &dav_url(base, &f.repo_id, "/"),
            &f.email,
            &plaintext
        )
        .await
        .status(),
        207
    );

    let resp = client
        .delete(format!("{base}/api/keys/{key_id}/"))
        .bearer_auth(&f.api_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let resp = dav(
        &client,
        "PROPFIND",
        &dav_url(base, &f.repo_id, "/"),
        &f.email,
        &plaintext,
    )
    .await;
    assert_eq!(resp.status(), 401);
}

/// A key minted from the `webdav_ro` preset is a WebDAV key and nothing else.
/// `/dav/...` consults `webdav.*` plus the key's library binding and no other
/// capability, so the preset used to carry `library.read`, `file.read` and
/// `metadata.read` — quietly handing the REST API of the bound library (and with
/// a read/write preset, `file.delete`) to a credential the user created to mount
/// a filesystem. The preset is taken from the catalog rather than hard-coded so
/// this pins what the picker actually offers.
#[tokio::test]
async fn a_key_minted_from_the_webdav_preset_is_a_webdav_key() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();

    let resp = f.client.get("/api/keys/catalog/", Some(&f.api_token)).await;
    assert_eq!(resp.status(), 200);
    let catalog: serde_json::Value = resp.json().await.unwrap();
    let capabilities = catalog["presets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|preset| preset["id"] == "webdav_ro")
        .expect("webdav_ro preset")["capabilities"]
        .clone();
    assert_eq!(
        capabilities,
        serde_json::json!(["webdav.read"]),
        "the WebDAV read-only preset must grant the WebDAV surface only"
    );

    // Mint a key with exactly the preset's capabilities, bound read/write to the
    // library: the binding is the ceiling, not a grant.
    let resp = f
        .client
        .post_json(
            "/api/keys/",
            Some(&f.api_token),
            &serde_json::json!({
                "name": "preset-webdav",
                "capabilities": capabilities,
                "repo_permissions": [{ "repo_id": f.repo_id, "permission": "rw" }],
                "never": true,
            }),
        )
        .await;
    assert_eq!(resp.status(), 200, "the preset must mint a usable key");
    let key = resp.json::<serde_json::Value>().await.unwrap()["key"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = dav(
        &client,
        "PROPFIND",
        &dav_url(base, &f.repo_id, "/"),
        &f.email,
        &key,
    )
    .await;
    assert_eq!(resp.status(), 207);

    let resp = f
        .client
        .get(&format!("/api2/repos/{}/dir/", f.repo_id), Some(&key))
        .await;
    assert_eq!(
        resp.status(),
        403,
        "a WebDAV key must not read the library over REST"
    );
    let resp = f
        .client
        .delete(
            &format!("/api2/repos/{}/file/?p=%2Fgone.txt", f.repo_id),
            Some(&key),
        )
        .await;
    assert_eq!(resp.status(), 403, "a WebDAV key must not delete over REST");
}

/// `getetag` in PROPFIND must be the same value a GET answers with (seafdav reports
/// the FS object id in both places), so a client can cache on the listing and
/// revalidate with `If-None-Match`. Before this, PROPFIND had no `getetag` at all and
/// the GET used a different (block-list) hash.
#[tokio::test]
async fn test_propfind_getetag_matches_get_etag() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/etagged.txt",
        &f.email,
        &key,
        b"etag me",
    )
    .await;

    let get = dav_get(&client, base, &f.repo_id, "/etagged.txt", &f.email, &key).await;
    let etag = get
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .expect("GET must carry an ETag")
        .to_string();

    let m = Method::from_bytes(b"PROPFIND").unwrap();
    let resp = client
        .request(m, dav_url(base, &f.repo_id, "/etagged.txt"))
        .basic_auth(&f.email, Some(&key))
        .header("Depth", "0")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 207);
    let body = resp.text().await.unwrap();
    // quick-xml escapes the quoting characters in element text; the parsed value is
    // the same ETag string the header carries.
    let escaped = etag.replace('"', "&quot;");
    assert!(
        body.contains(&format!("<D:getetag>{escaped}</D:getetag>")),
        "PROPFIND must report the GET's ETag {etag}; got {body}"
    );
}

/// `If-None-Match` is evaluated before `Range` (RFC 9110 §13.1.2), so a matching
/// revalidation of a range request is a 304, not a 206.
#[tokio::test]
async fn test_if_none_match_wins_over_range() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/revalidate.txt",
        &f.email,
        &key,
        b"0123456789",
    )
    .await;

    let get = dav_get(&client, base, &f.repo_id, "/revalidate.txt", &f.email, &key).await;
    let etag = get
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();

    let m = Method::from_bytes(b"GET").unwrap();
    let resp = client
        .request(m, dav_url(base, &f.repo_id, "/revalidate.txt"))
        .basic_auth(&f.email, Some(&key))
        .header("Range", "bytes=0-3")
        .header("If-None-Match", etag.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 304, "If-None-Match must win over Range");
    assert!(
        resp.headers().get("content-range").is_none(),
        "a 304 must not describe a range"
    );
    assert_eq!(
        resp.headers().get("etag").map(|v| v.to_str().unwrap()),
        Some(etag.as_str())
    );
    assert_eq!(resp.bytes().await.unwrap().len(), 0);
}

/// Over `max_propfind_entries`, a `Depth: infinity`/`1` listing is refused with the
/// RFC 4918 §9.1 precondition (403 + `propfind-finite-depth`), which tells the client
/// to retry shallower; 507 wrongly claimed the storage was full.
#[tokio::test]
async fn test_propfind_over_limit_refuses_finite_depth() {
    let f = TestFixture::new_with_propfind_limit(1).await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;
    dav_put(&client, base, &f.repo_id, "/one.txt", &f.email, &key, b"1").await;
    dav_put(&client, base, &f.repo_id, "/two.txt", &f.email, &key, b"2").await;

    let m = Method::from_bytes(b"PROPFIND").unwrap();
    let resp = client
        .request(m, dav_url(base, &f.repo_id, "/"))
        .basic_auth(&f.email, Some(&key))
        .header("Depth", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    assert!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .starts_with("application/xml"),
        "the refusal must be an XML precondition body"
    );
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("propfind-finite-depth"),
        "expected the RFC 4918 precondition, got {body}"
    );
}

/// A failed overwrite (commit failure) must leave the current tree exactly as it
/// was: target, source and HEAD all unchanged. Before the fix the target was
/// deleted before the source operation, so the failed request still removed it.
#[tokio::test]
async fn test_overwrite_failure_keeps_target_and_source() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    dav_put(
        &client, base, &f.repo_id, "/a.txt", &f.email, &key, b"new-a",
    )
    .await;
    dav_put(
        &client, base, &f.repo_id, "/b.txt", &f.email, &key, b"old-b",
    )
    .await;
    let head_before = f.head_commit_id().await;

    fail_commits_for_repo(&f, "fail_overwrite_move").await;
    let resp = dav_move_copy(
        &client, base, &f.repo_id, "MOVE", "/a.txt", "/b.txt", &f.email, &key, None,
    )
    .await;
    assert_eq!(
        resp.status(),
        500,
        "the injected commit failure must surface"
    );
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/b.txt", &f.email, &key)
            .await
            .status(),
        200,
        "the overwritten target must survive a failed move"
    );
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/b.txt", &f.email, &key)
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"old-b"
    );
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/a.txt", &f.email, &key)
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"new-a"
    );
    assert_eq!(
        f.head_commit_id().await,
        head_before,
        "a failed overwrite must not advance HEAD"
    );
    drop_fail_commits_trigger(&f, "fail_overwrite_move").await;

    let resp = dav_move_copy(
        &client, base, &f.repo_id, "MOVE", "/a.txt", "/b.txt", &f.email, &key, None,
    )
    .await;
    assert_eq!(
        resp.status(),
        204,
        "retry after the fault clears replaces the target"
    );
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/a.txt", &f.email, &key)
            .await
            .status(),
        404
    );
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/b.txt", &f.email, &key)
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"new-a"
    );

    // Same failure matrix for COPY: the source stays in place and the target
    // keeps its old bytes when the commit fails.
    dav_put(
        &client, base, &f.repo_id, "/c.txt", &f.email, &key, b"new-c",
    )
    .await;
    dav_put(
        &client, base, &f.repo_id, "/d.txt", &f.email, &key, b"old-d",
    )
    .await;
    let head_before = f.head_commit_id().await;
    fail_commits_for_repo(&f, "fail_overwrite_copy").await;
    let resp = dav_move_copy(
        &client, base, &f.repo_id, "COPY", "/c.txt", "/d.txt", &f.email, &key, None,
    )
    .await;
    assert_eq!(resp.status(), 500);
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/d.txt", &f.email, &key)
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"old-d"
    );
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/c.txt", &f.email, &key)
            .await
            .status(),
        200
    );
    assert_eq!(f.head_commit_id().await, head_before);
    drop_fail_commits_trigger(&f, "fail_overwrite_copy").await;

    let resp = dav_move_copy(
        &client, base, &f.repo_id, "COPY", "/c.txt", "/d.txt", &f.email, &key, None,
    )
    .await;
    assert_eq!(resp.status(), 204);
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/d.txt", &f.email, &key)
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"new-c"
    );
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/c.txt", &f.email, &key)
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"new-c"
    );
}

/// A missing source is 404 and must not remove an existing destination.
#[tokio::test]
async fn test_missing_source_does_not_delete_target() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/victim.txt",
        &f.email,
        &key,
        b"victim",
    )
    .await;
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/victim2.txt",
        &f.email,
        &key,
        b"victim2",
    )
    .await;

    let resp = dav_move_copy(
        &client,
        base,
        &f.repo_id,
        "MOVE",
        "/does-not-exist.txt",
        "/victim.txt",
        &f.email,
        &key,
        None,
    )
    .await;
    assert_eq!(resp.status(), 404);
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/victim.txt", &f.email, &key)
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"victim"
    );

    let resp = dav_move_copy(
        &client,
        base,
        &f.repo_id,
        "COPY",
        "/does-not-exist.txt",
        "/victim2.txt",
        &f.email,
        &key,
        None,
    )
    .await;
    assert_eq!(resp.status(), 404);
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/victim2.txt", &f.email, &key)
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"victim2"
    );
}

/// Another user's lock on the source (MOVE) or target (MOVE/COPY) is 423 and
/// leaves both sides untouched; the lock owner can still overwrite their own.
#[tokio::test]
async fn test_overwrite_respects_source_and_target_locks() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let owner_key = gen_key(&client, base, &f.api_token, &f.repo_id, "owner").await;
    let writer_token = add_rw_member(&f, "writer@example.com").await;
    let writer_key = gen_key(&client, base, &writer_token, &f.repo_id, "writer").await;

    for (name, data) in [
        ("locked-src.txt", &b"source"[..]),
        ("target.txt", &b"target"[..]),
        ("other.txt", &b"other"[..]),
        ("locked-target.txt", &b"protected"[..]),
    ] {
        dav_put(
            &client,
            base,
            &f.repo_id,
            &format!("/{name}"),
            &f.email,
            &owner_key,
            data,
        )
        .await;
    }
    for locked in ["/locked-src.txt", "/locked-target.txt"] {
        let resp = f
            .client
            .put_sync(
                &format!("/seafhttp/repo/{}/lock-file?p={locked}", f.repo_id),
                &f.sync_token,
                vec![],
            )
            .await;
        assert_eq!(resp.status(), 200, "locking {locked} failed");
    }

    // Another user cannot move a locked source onto an existing target.
    let resp = dav_move_copy(
        &client,
        base,
        &f.repo_id,
        "MOVE",
        "/locked-src.txt",
        "/target.txt",
        "writer@example.com",
        &writer_key,
        None,
    )
    .await;
    assert_eq!(resp.status(), 423);
    assert_eq!(
        dav_get(
            &client,
            base,
            &f.repo_id,
            "/target.txt",
            &f.email,
            &owner_key
        )
        .await
        .bytes()
        .await
        .unwrap()
        .as_ref(),
        b"target"
    );
    assert_eq!(
        dav_get(
            &client,
            base,
            &f.repo_id,
            "/locked-src.txt",
            &f.email,
            &owner_key
        )
        .await
        .bytes()
        .await
        .unwrap()
        .as_ref(),
        b"source"
    );

    // Another user cannot replace a locked target by MOVE or COPY.
    for method in ["MOVE", "COPY"] {
        let resp = dav_move_copy(
            &client,
            base,
            &f.repo_id,
            method,
            "/other.txt",
            "/locked-target.txt",
            "writer@example.com",
            &writer_key,
            None,
        )
        .await;
        assert_eq!(resp.status(), 423, "{method} onto a locked target");
    }
    assert_eq!(
        dav_get(
            &client,
            base,
            &f.repo_id,
            "/locked-target.txt",
            &f.email,
            &owner_key
        )
        .await
        .bytes()
        .await
        .unwrap()
        .as_ref(),
        b"protected"
    );
    assert_eq!(
        dav_get(
            &client,
            base,
            &f.repo_id,
            "/other.txt",
            &f.email,
            &owner_key
        )
        .await
        .bytes()
        .await
        .unwrap()
        .as_ref(),
        b"other"
    );

    // The lock owner's own move is still allowed.
    let resp = dav_move_copy(
        &client,
        base,
        &f.repo_id,
        "MOVE",
        "/locked-src.txt",
        "/target.txt",
        &f.email,
        &owner_key,
        None,
    )
    .await;
    assert_eq!(resp.status(), 204);
    assert_eq!(
        dav_get(
            &client,
            base,
            &f.repo_id,
            "/target.txt",
            &f.email,
            &owner_key
        )
        .await
        .bytes()
        .await
        .unwrap()
        .as_ref(),
        b"source"
    );
}

/// A destination that is the source itself, an ancestor of the source, or a
/// descendant of a source directory is refused before anything is written.
#[tokio::test]
async fn test_ancestor_and_self_destinations_are_rejected() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    for dir in ["/nest", "/nest2", "/box"] {
        assert_eq!(
            dav(
                &client,
                "MKCOL",
                &dav_url(base, &f.repo_id, dir),
                &f.email,
                &key
            )
            .await
            .status(),
            201
        );
    }
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/nest/child.txt",
        &f.email,
        &key,
        b"child",
    )
    .await;
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/nest2/child.txt",
        &f.email,
        &key,
        b"child2",
    )
    .await;
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/box/f.txt",
        &f.email,
        &key,
        b"boxf",
    )
    .await;

    // Destination is an ancestor of the source.
    for (method, target) in [("MOVE", "/nest"), ("COPY", "/nest2")] {
        let src = if method == "MOVE" {
            "/nest/child.txt"
        } else {
            "/nest2/child.txt"
        };
        let resp = dav_move_copy(
            &client, base, &f.repo_id, method, src, target, &f.email, &key, None,
        )
        .await;
        assert_eq!(resp.status(), 403, "{method} onto the source's ancestor");
        assert_eq!(
            dav_get(&client, base, &f.repo_id, src, &f.email, &key)
                .await
                .status(),
            200,
            "the source must survive an ancestor target"
        );
        assert_eq!(
            dav_get(&client, base, &f.repo_id, target, &f.email, &key)
                .await
                .status(),
            405,
            "the ancestor directory itself must survive"
        );
    }

    // Destination is the source.
    let resp = dav_move_copy(
        &client,
        base,
        &f.repo_id,
        "MOVE",
        "/nest/child.txt",
        "/nest/child.txt",
        &f.email,
        &key,
        None,
    )
    .await;
    assert_eq!(resp.status(), 403);
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/nest/child.txt", &f.email, &key)
            .await
            .status(),
        200
    );

    // Destination lies inside the source directory.
    let resp = dav_move_copy(
        &client, base, &f.repo_id, "MOVE", "/box", "/box/sub", &f.email, &key, None,
    )
    .await;
    assert_eq!(resp.status(), 403);
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/box/f.txt", &f.email, &key)
            .await
            .status(),
        200
    );
}

/// Successful overwrites replace whole targets: files over files, trees over
/// trees and a file over a directory, with 204 and the old target content gone.
#[tokio::test]
async fn test_overwrite_replaces_files_and_directories_atomically() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    // File COPY over a file.
    dav_put(
        &client, base, &f.repo_id, "/new.txt", &f.email, &key, b"new",
    )
    .await;
    dav_put(
        &client, base, &f.repo_id, "/old.txt", &f.email, &key, b"old",
    )
    .await;
    let resp = dav_move_copy(
        &client, base, &f.repo_id, "COPY", "/new.txt", "/old.txt", &f.email, &key, None,
    )
    .await;
    assert_eq!(resp.status(), 204);
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/old.txt", &f.email, &key)
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"new"
    );
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/new.txt", &f.email, &key)
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"new"
    );

    // Directory COPY over an existing directory replaces its subtree.
    for dir in ["/src-dir", "/dst-dir"] {
        assert_eq!(
            dav(
                &client,
                "MKCOL",
                &dav_url(base, &f.repo_id, dir),
                &f.email,
                &key
            )
            .await
            .status(),
            201
        );
    }
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/src-dir/a.txt",
        &f.email,
        &key,
        b"A",
    )
    .await;
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/dst-dir/b.txt",
        &f.email,
        &key,
        b"B",
    )
    .await;
    let resp = dav_move_copy(
        &client, base, &f.repo_id, "COPY", "/src-dir", "/dst-dir", &f.email, &key, None,
    )
    .await;
    assert_eq!(resp.status(), 204);
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/dst-dir/a.txt", &f.email, &key)
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"A"
    );
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/dst-dir/b.txt", &f.email, &key)
            .await
            .status(),
        404,
        "the replaced directory's old entries must be gone"
    );

    // A file MOVE over an existing directory replaces the directory with the file.
    assert_eq!(
        dav(
            &client,
            "MKCOL",
            &dav_url(base, &f.repo_id, "/dir-target"),
            &f.email,
            &key
        )
        .await
        .status(),
        201
    );
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/dir-target/x.txt",
        &f.email,
        &key,
        b"x",
    )
    .await;
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/file-new.txt",
        &f.email,
        &key,
        b"file",
    )
    .await;
    let resp = dav_move_copy(
        &client,
        base,
        &f.repo_id,
        "MOVE",
        "/file-new.txt",
        "/dir-target",
        &f.email,
        &key,
        None,
    )
    .await;
    assert_eq!(resp.status(), 204);
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/dir-target", &f.email, &key)
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"file"
    );
    // The replaced directory's child is no longer in the tree (PROPFIND over
    // the path that is now a file must not report it).
    let propfind = Method::from_bytes(b"PROPFIND").unwrap();
    let body = client
        .request(propfind, dav_url(base, &f.repo_id, "/dir-target"))
        .basic_auth(&f.email, Some(&key))
        .header("Depth", "1")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !body.contains("x.txt"),
        "the replaced directory's old child must be gone: {body}"
    );
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/file-new.txt", &f.email, &key)
            .await
            .status(),
        404
    );
}

/// PUT into and DELETE of another user's locked file answer 423 (not 500) and
/// leave the content untouched; the lock owner can still write and delete.
#[tokio::test]
async fn test_put_and_delete_respect_foreign_locks() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let owner_key = gen_key(&client, base, &f.api_token, &f.repo_id, "owner").await;
    let writer_token = add_rw_member(&f, "writer@example.com").await;
    let writer_key = gen_key(&client, base, &writer_token, &f.repo_id, "writer").await;

    dav_put(
        &client,
        base,
        &f.repo_id,
        "/locked.txt",
        &f.email,
        &owner_key,
        b"v0",
    )
    .await;
    dav_put(
        &client, base, &f.repo_id, "/del.txt", &f.email, &owner_key, b"del",
    )
    .await;
    lock_via_sync(&f, "/locked.txt").await;
    lock_via_sync(&f, "/del.txt").await;

    let resp = dav_put(
        &client,
        base,
        &f.repo_id,
        "/locked.txt",
        "writer@example.com",
        &writer_key,
        b"v1",
    )
    .await;
    assert_eq!(resp.status(), 423, "PUT over a foreign lock must be 423");
    assert_eq!(
        dav_get(
            &client,
            base,
            &f.repo_id,
            "/locked.txt",
            &f.email,
            &owner_key
        )
        .await
        .bytes()
        .await
        .unwrap()
        .as_ref(),
        b"v0",
        "a refused PUT must not change the content"
    );

    let resp = dav(
        &client,
        "DELETE",
        &dav_url(base, &f.repo_id, "/del.txt"),
        "writer@example.com",
        &writer_key,
    )
    .await;
    assert_eq!(resp.status(), 423, "DELETE under a foreign lock stays 423");
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/del.txt", &f.email, &owner_key)
            .await
            .status(),
        200
    );

    // The lock owner's own PUT and DELETE are allowed.
    let resp = dav_put(
        &client,
        base,
        &f.repo_id,
        "/locked.txt",
        &f.email,
        &owner_key,
        b"v2",
    )
    .await;
    assert_eq!(resp.status(), 204);
    assert_eq!(
        dav_get(
            &client,
            base,
            &f.repo_id,
            "/locked.txt",
            &f.email,
            &owner_key
        )
        .await
        .bytes()
        .await
        .unwrap()
        .as_ref(),
        b"v2"
    );
    let resp = dav(
        &client,
        "DELETE",
        &dav_url(base, &f.repo_id, "/del.txt"),
        &f.email,
        &owner_key,
    )
    .await;
    assert_eq!(resp.status(), 204);
}

/// MOVE/COPY are whole-tree operations. RFC 4918 only lets a collection request
/// Depth: infinity, so Depth 0/1 on a directory (and Depth 1 anywhere) is 400
/// with no tree change; Depth 0 on a single file is the same as infinity.
#[tokio::test]
async fn test_move_copy_depth_policy() {
    let f = TestFixture::new().await;
    let base = &f.server.base_url;
    let client = http();
    let key = gen_key(&client, base, &f.api_token, &f.repo_id, "dev").await;

    assert_eq!(
        dav(
            &client,
            "MKCOL",
            &dav_url(base, &f.repo_id, "/tree"),
            &f.email,
            &key
        )
        .await
        .status(),
        201
    );
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/tree/child.txt",
        &f.email,
        &key,
        b"child",
    )
    .await;
    dav_put(
        &client,
        base,
        &f.repo_id,
        "/file.txt",
        &f.email,
        &key,
        b"file",
    )
    .await;

    for (method, depth, dst) in [
        ("COPY", "0", "/copy-zero"),
        ("COPY", "1", "/copy-one"),
        ("MOVE", "0", "/move-zero"),
    ] {
        let resp = dav_move_copy_depth(
            &client, base, &f.repo_id, method, "/tree", dst, &f.email, &key, depth,
        )
        .await;
        assert_eq!(
            resp.status(),
            400,
            "{method} of a directory with Depth: {depth} must be refused"
        );
        assert_eq!(
            dav_get(
                &client,
                base,
                &f.repo_id,
                &format!("{dst}/child.txt"),
                &f.email,
                &key
            )
            .await
            .status(),
            404,
            "a refused shallow {method} must not create the target"
        );
        assert_eq!(
            dav_get(&client, base, &f.repo_id, "/tree/child.txt", &f.email, &key)
                .await
                .status(),
            200,
            "the source tree must survive a refused {method}"
        );
    }

    // Invalid Depth syntax is rejected before the operation.
    let resp = dav_move_copy_depth(
        &client,
        base,
        &f.repo_id,
        "MOVE",
        "/file.txt",
        "/bad-depth.txt",
        &f.email,
        &key,
        "2",
    )
    .await;
    assert_eq!(resp.status(), 400);
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/file.txt", &f.email, &key)
            .await
            .status(),
        200
    );

    // Depth 0 on a single file is valid (same resource, no children).
    let resp = dav_move_copy_depth(
        &client,
        base,
        &f.repo_id,
        "COPY",
        "/file.txt",
        "/file-copy.txt",
        &f.email,
        &key,
        "0",
    )
    .await;
    assert_eq!(resp.status(), 201);
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/file-copy.txt", &f.email, &key)
            .await
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"file"
    );

    // Depth: infinity (or no Depth) copies/moves the whole tree.
    let resp = dav_move_copy_depth(
        &client,
        base,
        &f.repo_id,
        "COPY",
        "/tree",
        "/tree-copy",
        &f.email,
        &key,
        "infinity",
    )
    .await;
    assert_eq!(resp.status(), 201);
    assert_eq!(
        dav_get(
            &client,
            base,
            &f.repo_id,
            "/tree-copy/child.txt",
            &f.email,
            &key
        )
        .await
        .status(),
        200
    );
    let resp = dav_move_copy_depth(
        &client,
        base,
        &f.repo_id,
        "MOVE",
        "/tree",
        "/tree-moved",
        &f.email,
        &key,
        "infinity",
    )
    .await;
    assert_eq!(resp.status(), 201);
    assert_eq!(
        dav_get(
            &client,
            base,
            &f.repo_id,
            "/tree-moved/child.txt",
            &f.email,
            &key
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        dav_get(&client, base, &f.repo_id, "/tree/child.txt", &f.email, &key)
            .await
            .status(),
        404
    );

    // A missing destination parent is a 409 Conflict and leaves the source alone.
    for (method, dst) in [
        ("MOVE", "/missing-parent/moved.txt"),
        ("COPY", "/missing-parent/copied.txt"),
    ] {
        let resp = dav_move_copy(
            &client,
            base,
            &f.repo_id,
            method,
            "/file-copy.txt",
            dst,
            &f.email,
            &key,
            None,
        )
        .await;
        assert_eq!(resp.status(), 409, "{method} to a missing parent");
        assert_eq!(
            dav_get(&client, base, &f.repo_id, "/file-copy.txt", &f.email, &key)
                .await
                .status(),
            200
        );
    }
}
