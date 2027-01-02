use crate::common;

use common::{TestFixture, TestServer, create_test_user};

fn no_redirect_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

/// The settings aliases released up to 0.1.24 are gone: only the canonical
/// `/settings/credentials/` and `/settings/profile/` paths answer.
#[tokio::test]
async fn test_removed_settings_aliases_answer_not_found() {
    let server = TestServer::start().await;
    let client = reqwest::Client::new();

    for path in [
        "/settings/devices/",
        "/settings/devices/revoke/",
        "/settings/display-name/",
        "/settings/language/",
        "/settings/avatar/",
    ] {
        let resp = client
            .post(format!("{}{path}", server.base_url))
            .form(&[("device_id", "x")])
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 404, "POST {path} must be gone");
    }

    let resp = client
        .get(format!("{}/settings/devices/", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404, "GET /settings/devices/ must be gone");
}

#[tokio::test]
async fn test_login_page_returns_200() {
    let server = TestServer::start().await;
    let client = reqwest::Client::new();

    let resp = client
        .get(format!("{}/accounts/login/", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "login page should return 200");

    let body = resp.text().await.unwrap();
    assert!(body.contains("Sign in"), "login page should contain form");
}

#[tokio::test]
async fn test_login_sets_session_cookie() {
    let server = TestServer::start().await;
    create_test_user(&server.db, "test@example.com", "password").await;

    let client = no_redirect_client();
    let resp = client
        .post(format!("{}/accounts/login/", server.base_url))
        .form(&[("email", "test@example.com"), ("password", "password")])
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 302, "login should redirect");

    let cookie = resp
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        cookie.contains("seahub-session="),
        "should set session cookie"
    );
    assert!(cookie.contains("HttpOnly"), "cookie should be HttpOnly");
    assert!(cookie.contains("Path=/"), "cookie path should be /");
}

#[tokio::test]
async fn test_login_invalid_password_returns_error() {
    let server = TestServer::start().await;
    create_test_user(&server.db, "test@example.com", "password").await;

    let resp = no_redirect_client()
        .post(format!("{}/accounts/login/", server.base_url))
        .form(&[("email", "test@example.com"), ("password", "wrongpass")])
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "failed login should return 200");
    let body = resp.text().await.unwrap();
    assert!(body.contains("Incorrect"), "should show error message");
}

#[tokio::test]
async fn test_login_nonexistent_user_returns_error() {
    let server = TestServer::start().await;

    let resp = no_redirect_client()
        .post(format!("{}/accounts/login/", server.base_url))
        .form(&[("email", "nobody@test.com"), ("password", "password")])
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "failed login should return 200");
    let body = resp.text().await.unwrap();
    assert!(body.contains("Incorrect"), "should show error message");
}

#[tokio::test]
async fn test_login_disabled_user_returns_error() {
    let server = TestServer::start().await;
    let db = &*server.db;
    use sea_orm::ActiveModelTrait;
    let user_id = create_test_user(db, "disabled@test.com", "password").await;
    let user = infra::entity::user::ActiveModel {
        id: sea_orm::Set(user_id),
        is_active: sea_orm::Set(false),
        ..Default::default()
    };
    user.update(db).await.unwrap();

    let resp = no_redirect_client()
        .post(format!("{}/accounts/login/", server.base_url))
        .form(&[("email", "disabled@test.com"), ("password", "password")])
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "disabled user login should return 200");
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("Incorrect email or password"),
        "disabled user should see generic error (no user enumeration): {body}"
    );
}

#[tokio::test]
async fn test_unauthenticated_access_redirects_to_login() {
    let server = TestServer::start().await;

    let resp = no_redirect_client()
        .get(format!("{}/libraries/", server.base_url))
        .send()
        .await
        .unwrap();

    assert!(
        resp.status() == 302 || resp.status() == 303,
        "unauthenticated should redirect, got: {}",
        resp.status()
    );
    let location = resp
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        location.contains("/accounts/login/"),
        "should redirect to /accounts/login/, got: {location}"
    );
}

/// A session split across several `Cookie` headers is still the session
/// authentication uses, so logout must find it too: clearing the browser cookie
/// while leaving the server-side token alive made logout a no-op for a stolen
/// session for up to its full TTL.
#[tokio::test]
async fn test_logout_revokes_a_session_in_a_second_cookie_header() {
    let fixture = TestFixture::new().await;

    let resp = no_redirect_client()
        .post(format!("{}/accounts/login/", fixture.server.base_url))
        .form(&[("email", "test@example.com"), ("password", "password")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "login should succeed");
    let session_pair = resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|cookie| cookie.split(';').next())
        .find(|pair| pair.starts_with("seahub-session="))
        .expect("login sets a session cookie")
        .to_string();
    let token = session_pair
        .trim_start_matches("seahub-session=")
        .to_string();

    let logout = no_redirect_client()
        .get(format!("{}/accounts/logout/", fixture.server.base_url))
        .header("Cookie", "sfcsrftoken=x")
        .header("Cookie", &session_pair)
        .send()
        .await
        .unwrap();
    assert_eq!(logout.status(), 302, "logout should redirect");

    // The token from the second header must be dead server-side, not just absent
    // from the browser.
    let probe = no_redirect_client()
        .get(format!("{}/libraries/", fixture.server.base_url))
        .header("Cookie", format!("seahub-session={token}"))
        .send()
        .await
        .unwrap();
    assert!(
        probe.status() == 302 || probe.status() == 303,
        "a logged-out session must redirect to the login page, got {}",
        probe.status()
    );
}

/// Per-user API JSON must not be storable by a shared cache: a reverse proxy that
/// caches `/api/` would otherwise replay one user's library list to another user
/// (cookie-authenticated requests are not covered by the RFC's Authorization rule).
#[tokio::test]
async fn authenticated_api_json_is_not_cacheable() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    let resp = client
        .get(format!("{}/api2/repos/", fixture.server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("private, no-store"),
        "an authenticated JSON answer must not be cached by a shared proxy"
    );

    // A public JSON endpoint without credentials keeps no such header: the page is
    // the same for every caller and caching it is harmless.
    let anon = no_redirect_client()
        .get(format!("{}/api2/server-info/", fixture.server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(anon.status(), 200);
    assert!(
        anon.headers().get("cache-control").is_none(),
        "a public JSON answer must not be marked private"
    );
}

#[tokio::test]
async fn test_logout_clears_session() {
    let fixture = TestFixture::new().await;

    let client = no_redirect_client();

    let resp = client
        .post(format!("{}/accounts/login/", fixture.server.base_url))
        .form(&[("email", "test@example.com"), ("password", "password")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "login should succeed");

    let session_cookie = resp
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let logout = no_redirect_client()
        .get(format!("{}/accounts/logout/", fixture.server.base_url))
        .header("Cookie", &session_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(logout.status(), 302, "logout should redirect");

    let set_cookie = logout
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        set_cookie.contains("seahub-session=;") || set_cookie.contains("Max-Age=0"),
        "should clear cookie, got: {set_cookie}"
    );
}

/// Helper: login and return a client with session cookie stored
async fn login_client(fixture: &TestFixture) -> reqwest::Client {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .cookie_store(true)
        .build()
        .unwrap();

    let resp = client
        .post(format!("{}/accounts/login/", fixture.server.base_url))
        .form(&[("email", "test@example.com"), ("password", "password")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "login for test helper");
    client // cookie stored by cookie_store
}

/// Mint a one-time client-login token the way the desktop client does.
/// The web entry point never signs the browser in on the GET: it renders the
/// confirmation page, whose POST performs the login.
async fn mint_client_login_token(fixture: &TestFixture) -> String {
    let resp = reqwest::Client::new()
        .post(format!("{}/api2/client-login/", fixture.server.base_url))
        .header("Authorization", format!("Token {}", fixture.api_token))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "client-login token request failed");
    let body: serde_json::Value = resp.json().await.unwrap();
    body["token"]
        .as_str()
        .expect("client-login response carries a token")
        .to_string()
}

/// Fetch the hidden `csrf_token` from the settings page (the settings form
/// embeds it as `<input type="hidden" name="csrf_token" value="...">`).
async fn settings_csrf_token(client: &reqwest::Client, base_url: &str) -> String {
    let resp = client
        .get(format!("{}/settings/", base_url))
        .send()
        .await
        .unwrap();
    let body = resp.text().await.unwrap();
    let marker = r#"name="csrf_token" value=""#;
    body.find(marker)
        .and_then(|i| {
            let rest = &body[i + marker.len()..];
            let end = rest.find('"')?;
            Some(rest[..end].to_string())
        })
        .unwrap_or_default()
}

async fn get_csrf_token(client: &reqwest::Client, base_url: &str, repo_id: &str) -> String {
    let resp = client
        .get(format!("{}/libraries/{}/files", base_url, repo_id))
        .send()
        .await
        .unwrap();
    let html = resp.text().await.unwrap();
    html.split(r#"name="csrf_token" value=""#)
        .nth(1)
        .and_then(|s| s.split('"').next())
        .unwrap_or("")
        .to_string()
}

#[tokio::test]
async fn test_repo_list_page_shows_repos() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    let resp = client
        .get(format!("{}/libraries/", fixture.server.base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "repo list should return 200");
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("test-repo") || body.contains("Libraries"),
        "repo list should show repo name or at least render, got: {}",
        &body[..300.min(body.len())]
    );
}

#[tokio::test]
async fn test_repo_list_page_empty() {
    let fixture = TestFixture::no_repo("empty@test.com", "password").await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .cookie_store(true)
        .build()
        .unwrap();
    let resp = client
        .post(format!("{}/accounts/login/", fixture.server.base_url))
        .form(&[("email", "empty@test.com"), ("password", "password")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "login for empty user");

    let resp = client
        .get(format!("{}/libraries/", fixture.server.base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "empty repo list should return 200");
    let body = resp.text().await.unwrap();
    assert!(!body.is_empty(), "page should render even with no repos");
}

#[tokio::test]
async fn test_repo_detail_page_exists() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    let resp = client
        .get(format!(
            "{}/libraries/{}/files",
            fixture.server.base_url, fixture.repo_id
        ))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "repo detail should return 200");
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("test-repo") || body.contains("Libraries"),
        "repo detail should show repo info"
    );
}

#[tokio::test]
async fn test_file_list_shows_root_entries() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    fixture
        .client
        .upload_file(
            &fixture.api_token,
            &fixture.repo_id,
            "/",
            "hello.txt",
            b"Hello, World!",
        )
        .await;

    let resp = client
        .get(format!(
            "{}/libraries/{}/files",
            fixture.server.base_url, fixture.repo_id
        ))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "file browser should return 200");
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("hello.txt"),
        "file list should show uploaded file, got: {}",
        &body[..300.min(body.len())]
    );
}

#[tokio::test]
async fn test_file_list_navigates_into_dir() {
    let fixture = TestFixture::new().await;

    fixture
        .client
        .create_dir(&fixture.api_token, &fixture.repo_id, "/subdir")
        .await;
    fixture
        .client
        .upload_file(
            &fixture.api_token,
            &fixture.repo_id,
            "/subdir",
            "nested.txt",
            b"Nested content",
        )
        .await;

    let client = login_client(&fixture).await;

    // Browse into subdir via UI (Seahub path: /library/{id}/{name}/{path})
    let resp = client
        .get(format!(
            "{}/libraries/{}/files/subdir",
            fixture.server.base_url, fixture.repo_id
        ))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "dir navigation should return 200");
    let body = resp.text().await.unwrap();
    assert!(body.contains("nested.txt"), "should show nested file");
}

/// The desktop client's "view on website" opens seahub's URL
/// `/library/<repo-id>/<repo-name>/…` (`repo-tree-view.cpp:578`), whose second
/// segment is decorative. That spelling has to reach the file browser, so it is
/// redirected to this server's canonical `/libraries/{id}/files/…` path.
#[tokio::test]
async fn seahub_library_url_redirects_to_the_file_browser() {
    let fixture = TestFixture::new().await;
    fixture
        .client
        .create_dir(&fixture.api_token, &fixture.repo_id, "/subdir")
        .await;

    let client = login_client(&fixture).await;

    let resp = client
        .get(format!(
            "{}/library/{}/test-repo/",
            fixture.server.base_url, fixture.repo_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 303, "seahub library root must redirect");
    assert_eq!(
        resp.headers().get("location").unwrap().to_str().unwrap(),
        format!("/libraries/{}/files/", fixture.repo_id)
    );

    // Nested path: the trailing path is carried over (percent-encoded per
    // segment), so a deep link lands on the directory the client asked for.
    let resp = client
        .get(format!(
            "{}/library/{}/test%20repo/subdir/with%20space",
            fixture.server.base_url, fixture.repo_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 303);
    assert_eq!(
        resp.headers().get("location").unwrap().to_str().unwrap(),
        format!("/libraries/{}/files/subdir/with%20space", fixture.repo_id)
    );

    // A path that normalizes away (`..`) or an id that could inject a header
    // must not produce a redirect at all. The dot segments are percent-encoded
    // (`%2e%2e%2f`) because both the URL parser and the server would otherwise
    // collapse or reject them before the handler sees the traversal.
    for hostile in [
        format!(
            "{}/library/{}/test-repo/%2e%2e%2f%2e%2e%2fetc",
            fixture.server.base_url, fixture.repo_id
        ),
        format!(
            "{}/library/x%0d%0aLocation:%20https://evil/test-repo/",
            fixture.server.base_url
        ),
    ] {
        let resp = client.get(&hostile).send().await.unwrap();
        assert_eq!(
            resp.status(),
            400,
            "hostile library URL {hostile} must be refused, not redirected"
        );
    }
}

#[tokio::test]
async fn test_file_list_empty_dir_shows_empty() {
    let fixture = TestFixture::new().await;
    fixture
        .client
        .create_dir(&fixture.api_token, &fixture.repo_id, "/emptydir")
        .await;

    let client = login_client(&fixture).await;
    let resp = client
        .get(format!(
            "{}/libraries/{}/files/emptydir",
            fixture.server.base_url, fixture.repo_id
        ))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "empty dir should return 200");
    let body = resp.text().await.unwrap();
    assert!(!body.is_empty(), "should render content even for empty dir");
}

#[tokio::test]
async fn test_partial_list_returns_fragment() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    let resp = client
        .get(format!(
            "{}/libraries/{}/files?partial=1",
            fixture.server.base_url, fixture.repo_id
        ))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "partial list should return 200");
    let body = resp.text().await.unwrap();
    assert!(
        !body.contains("</html>"),
        "partial response should be a fragment, not a full page"
    );
}

#[tokio::test]
async fn test_file_list_sort_by_name() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    fixture
        .client
        .upload_file(&fixture.api_token, &fixture.repo_id, "/", "c.txt", b"c")
        .await;
    fixture
        .client
        .upload_file(&fixture.api_token, &fixture.repo_id, "/", "a.txt", b"a")
        .await;
    fixture
        .client
        .upload_file(&fixture.api_token, &fixture.repo_id, "/", "b.txt", b"b")
        .await;

    let resp = client
        .get(format!(
            "{}/libraries/{}/files?partial=1&sort=name&sort_order=asc",
            fixture.server.base_url, fixture.repo_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();
    let pos_a = body.find("a.txt").unwrap();
    let pos_b = body.find("b.txt").unwrap();
    let pos_c = body.find("c.txt").unwrap();
    assert!(
        pos_a < pos_b && pos_b < pos_c,
        "files should appear in asc order: a, b, c"
    );

    let resp = client
        .get(format!(
            "{}/libraries/{}/files?partial=1&sort=name&sort_order=desc",
            fixture.server.base_url, fixture.repo_id
        ))
        .send()
        .await
        .unwrap();
    let body = resp.text().await.unwrap();
    let pos_a = body.find("a.txt").unwrap();
    let pos_b = body.find("b.txt").unwrap();
    let pos_c = body.find("c.txt").unwrap();
    assert!(
        pos_c < pos_b && pos_b < pos_a,
        "files should appear in desc order: c, b, a"
    );
}

#[tokio::test]
async fn test_file_list_sort_by_mtime() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    // Upload files — the fixture repo already has a commit, so mtimes
    // will reflect upload order (newer files have higher mtime).
    fixture
        .client
        .upload_file(&fixture.api_token, &fixture.repo_id, "/", "old.txt", b"old")
        .await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await; // ensure distinct mtime
    fixture
        .client
        .upload_file(&fixture.api_token, &fixture.repo_id, "/", "new.txt", b"new")
        .await;

    let resp = client
        .get(format!(
            "{}/libraries/{}/files?partial=1&sort=mtime&sort_order=desc",
            fixture.server.base_url, fixture.repo_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();
    let pos_new = body.find("new.txt").unwrap();
    let pos_old = body.find("old.txt").unwrap();
    assert!(
        pos_new < pos_old,
        "newer file should appear before older when sorted by mtime desc"
    );
}

#[tokio::test]
async fn test_download_file_returns_content() {
    let fixture = TestFixture::new().await;

    fixture
        .client
        .upload_file(
            &fixture.api_token,
            &fixture.repo_id,
            "/",
            "download.txt",
            b"Download test content",
        )
        .await;

    let client = login_client(&fixture).await;
    let url = format!(
        "{}/repos/{}/files/download.txt",
        fixture.server.base_url, fixture.repo_id
    );
    let resp = client.get(&url).send().await.unwrap();

    assert_eq!(resp.status(), 200, "download should return 200");
    assert_eq!(
        resp.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("private, no-cache"),
        "stable content URLs must revalidate instead of caching for a week"
    );
    let etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();
    let body = resp.text().await.unwrap();
    assert_eq!(body, "Download test content", "should return file content");

    // Conditional revalidation → 304 without re-sending the body, but with the validator the
    // client matched.
    let resp = client
        .get(&url)
        .header("If-None-Match", etag.as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        304,
        "matching If-None-Match should return 304"
    );
    assert_eq!(
        resp.headers().get("etag").and_then(|v| v.to_str().ok()),
        Some(etag.as_str()),
        "a 304 must repeat the validator"
    );
}

#[tokio::test]
async fn test_download_file_range_resume() {
    let fixture = TestFixture::new().await;

    let content: Vec<u8> = (0..40u8).collect();
    fixture
        .client
        .upload_file(
            &fixture.api_token,
            &fixture.repo_id,
            "/",
            "resume.bin",
            &content,
        )
        .await;

    let client = login_client(&fixture).await;
    let url = format!(
        "{}/repos/{}/files/resume.bin",
        fixture.server.base_url, fixture.repo_id
    );

    // Full request → 200 + Content-Length + Accept-Ranges.
    let resp = client.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), 200, "download should return 200");
    let headers = resp.headers().clone();
    assert_eq!(
        headers.get("content-length").and_then(|v| v.to_str().ok()),
        Some("40")
    );
    assert_eq!(
        headers.get("accept-ranges").and_then(|v| v.to_str().ok()),
        Some("bytes")
    );
    let body = resp.bytes().await.unwrap();
    assert_eq!(&body[..], &content[..]);

    // Range → 206 + exact slice (download manager resuming mid-transfer).
    let resp = client
        .get(&url)
        .header("Range", "bytes=15-24")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 206, "Range request should return 206");
    let headers = resp.headers().clone();
    assert_eq!(
        headers.get("content-range").and_then(|v| v.to_str().ok()),
        Some("bytes 15-24/40")
    );
    let body = resp.bytes().await.unwrap();
    assert_eq!(&body[..], &content[15..25]);
}

#[tokio::test]
async fn test_file_preview_text() {
    let fixture = TestFixture::new().await;

    fixture
        .client
        .upload_file(
            &fixture.api_token,
            &fixture.repo_id,
            "/",
            "readme.md",
            b"# Readme\n\nHello world",
        )
        .await;

    let client = login_client(&fixture).await;
    let resp = client
        .get(format!(
            "{}/libraries/{}/files/readme.md",
            fixture.server.base_url, fixture.repo_id
        ))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "preview should return 200");
    let body = resp.text().await.unwrap();
    assert!(body.contains("Hello world"), "should show file content");
}

#[tokio::test]
async fn test_share_links_list_shares() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;
    let resp = client
        .get(format!("{}/shares/", fixture.server.base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "shares page should return 200");
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("Shares") || body.contains("shared"),
        "should show shares page content"
    );
}

#[tokio::test]
async fn test_create_share_link_works() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;
    let csrf_token = get_csrf_token(&client, &fixture.server.base_url, &fixture.repo_id).await;

    let resp = client
        .post(format!("{}/shares/create/", fixture.server.base_url))
        .form(&[
            ("repo_id", fixture.repo_id.as_str()),
            ("path", "/"),
            ("type", "f"),
            ("csrf_token", &csrf_token),
        ])
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 302, "create share should redirect");
}

#[tokio::test]
async fn test_delete_share_link_works() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;
    let csrf_token = get_csrf_token(&client, &fixture.server.base_url, &fixture.repo_id).await;

    let create_resp = client
        .post(format!("{}/shares/create/", fixture.server.base_url))
        .form(&[
            ("repo_id", fixture.repo_id.as_str()),
            ("path", "/"),
            ("csrf_token", &csrf_token),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(create_resp.status(), 302, "create share via UI");

    let list_resp = client
        .get(format!("{}/shares/", fixture.server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(list_resp.status(), 200, "shares page");
    let list_body = list_resp.text().await.unwrap();
    assert!(!list_body.is_empty(), "shares page should have content");
}

/// The web-UI share-creation form must enforce repository access.
/// It previously inserted the `share_link` row directly, with only the global
/// feature switch and the caller's own CSRF token checked — so any signed-in
/// user who knew a repository id could mint an unauthenticated, permanent,
/// non-expiring link to it.
#[tokio::test]
async fn test_create_share_link_requires_repo_access() {
    let fixture = TestFixture::new().await;
    let _outsider = create_test_user(&fixture.server.db, "outsider@example.com", "password").await;

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .cookie_store(true)
        .build()
        .unwrap();
    let login = client
        .post(format!("{}/accounts/login/", fixture.server.base_url))
        .form(&[("email", "outsider@example.com"), ("password", "password")])
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 302, "outsider login");

    let csrf = settings_csrf_token(&client, &fixture.server.base_url).await;
    assert!(!csrf.is_empty(), "outsider should receive a CSRF token");

    let resp = client
        .post(format!("{}/shares/create/", fixture.server.base_url))
        .form(&[
            ("repo_id", fixture.repo_id.as_str()),
            ("path", "/"),
            ("csrf_token", csrf.as_str()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        403,
        "share creation must require repo access"
    );

    let resp = fixture
        .client
        .get(
            &format!("/api/v2.1/share-links/?repo_id={}", fixture.repo_id),
            Some(&fixture.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let links: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        links.as_array().map(|a| a.len()),
        Some(0),
        "no share link may be created for a repo the caller cannot read"
    );
}

#[tokio::test]
async fn test_settings_page_shows_info() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    let resp = client
        .get(format!("{}/settings/", fixture.server.base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "settings page should return 200");
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("Setting") || body.contains("setting"),
        "settings page should render"
    );
}

#[tokio::test]
async fn test_change_password_works() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;
    let csrf = settings_csrf_token(&client, &fixture.server.base_url).await;
    assert!(!csrf.is_empty(), "settings page must expose csrf_token");

    let resp = client
        .post(format!("{}/settings/password/", fixture.server.base_url))
        .form(&[
            ("old_password", "password"),
            ("new_password", "newpass123"),
            ("csrf_token", csrf.as_str()),
        ])
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 302, "password change should redirect");

    let api_resp = fixture.client.login(&fixture.email, "newpass123").await;
    assert_eq!(api_resp.status(), 200, "new password should work");
}

#[tokio::test]
async fn test_change_password_wrong_old() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;
    let csrf = settings_csrf_token(&client, &fixture.server.base_url).await;

    let resp = client
        .post(format!("{}/settings/password/", fixture.server.base_url))
        .form(&[
            ("old_password", "wrongpass"),
            ("new_password", "newpass123"),
            ("csrf_token", csrf.as_str()),
        ])
        .send()
        .await
        .unwrap();

    assert_eq!(
        resp.status(),
        200,
        "failed password change should re-render form"
    );
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("error") || body.contains("incorrect") || body.contains("Incorrect"),
        "should show error message"
    );
}

#[tokio::test]
async fn test_change_password_rejects_weak_password() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;
    let csrf = settings_csrf_token(&client, &fixture.server.base_url).await;

    let resp = client
        .post(format!("{}/settings/password/", fixture.server.base_url))
        .form(&[
            ("old_password", "password"),
            ("new_password", "1"),
            ("csrf_token", csrf.as_str()),
        ])
        .send()
        .await
        .unwrap();

    // The configured policy (min length 8) must reject this, re-rendering the
    // form rather than redirecting.
    assert_eq!(resp.status(), 200, "weak password must not be accepted");

    let api_resp = fixture.client.login(&fixture.email, "password").await;
    assert_eq!(api_resp.status(), 200, "password must remain unchanged");
}

#[tokio::test]
async fn test_change_password_revokes_other_credentials() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;
    let csrf = settings_csrf_token(&client, &fixture.server.base_url).await;

    assert_eq!(
        fixture
            .client
            .get("/api2/repos/", Some(&fixture.api_token))
            .await
            .status(),
        200
    );
    assert_eq!(
        fixture
            .client
            .get_head_commit(&fixture.sync_token, &fixture.repo_id)
            .await
            .status(),
        200
    );

    let resp = client
        .post(format!("{}/settings/password/", fixture.server.base_url))
        .form(&[
            ("old_password", "password"),
            ("new_password", "newpass123"),
            ("csrf_token", csrf.as_str()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "password change should redirect");

    assert_eq!(
        fixture
            .client
            .get("/api2/repos/", Some(&fixture.api_token))
            .await
            .status(),
        401,
        "other API token must be revoked"
    );
    assert_eq!(
        fixture
            .client
            .get_head_commit(&fixture.sync_token, &fixture.repo_id)
            .await
            .status(),
        403,
        "sync token must be revoked"
    );

    let settings = client
        .get(format!("{}/settings/", fixture.server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(settings.status(), 200, "acting session must stay logged in");
}

#[tokio::test]
async fn test_search_page_accessible() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    let resp = client
        .get(format!("{}/search/?q=test", fixture.server.base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "search page should return 200");
    let body = resp.text().await.unwrap();
    assert!(!body.is_empty(), "search page should render");
    assert!(
        !body.contains("Search functionality coming soon"),
        "should not show placeholder message"
    );
}

#[tokio::test]
async fn test_search_no_results_message() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    let resp = fixture
        .client
        .upload_file(
            &fixture.api_token,
            &fixture.repo_id,
            "/",
            "hello.txt",
            b"hello",
        )
        .await;
    assert_eq!(resp.status(), 200);

    let resp = client
        .get(format!(
            "{}/search/?q=zzzzz_nonexistent",
            fixture.server.base_url
        ))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "empty search should return 200");
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("No results found"),
        "should show no results message"
    );
    assert!(
        body.contains("nf-empty-card"),
        "no results should use the compact empty-state card"
    );
    assert!(
        body.contains(r#"<div class="nf-search-sort hidden""#),
        "sorting zero results should be hidden"
    );
    assert!(
        body.contains(r#"data-f="empty-actions-plain">"#),
        "the unfiltered empty state should offer the default actions"
    );
    assert!(
        body.contains(r#"data-f="empty-actions-filtered" hidden>"#),
        "the filtered actions should be hidden without filters"
    );
}

#[tokio::test]
async fn test_search_empty_state_reflects_active_filters() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    let resp = fixture
        .client
        .upload_file(
            &fixture.api_token,
            &fixture.repo_id,
            "/",
            "hello.txt",
            b"hello",
        )
        .await;
    assert_eq!(resp.status(), 200);

    let resp = client
        .get(format!(
            "{}/search/?q=zzzzz_nonexistent&search_ftypes=image",
            fixture.server.base_url
        ))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();
    assert!(
        body.contains(r#"data-f="empty-actions-plain" hidden>"#),
        "default actions should be hidden while a filter is active"
    );
    assert!(
        body.contains(r#"data-f="empty-actions-filtered">"#),
        "an active filter should offer clear-filters as the primary action"
    );
    assert!(
        body.contains(r#"data-f="empty-hint-filtered">"#),
        "the filtered hint should replace the default hint"
    );
    assert!(
        body.contains(r#"data-f="empty-hint-plain" hidden>"#),
        "the default hint should be hidden while a filter is active"
    );
}

#[tokio::test]
async fn test_search_shows_results() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    let resp = fixture
        .client
        .upload_file(
            &fixture.api_token,
            &fixture.repo_id,
            "/",
            "hello.txt",
            b"hello world",
        )
        .await;
    assert_eq!(resp.status(), 200);

    let resp = client
        .get(format!("{}/search/?q=hello", fixture.server.base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("hello.txt"),
        "search results should show filename"
    );
    assert!(
        body.contains("test-repo"),
        "search results should show repo name"
    );
    assert!(
        body.contains("data-total=\"1\""),
        "search results should report one hit"
    );
    assert!(
        body.contains("<mark>hello</mark>.txt"),
        "the matching filename part should be highlighted"
    );
    assert!(
        body.contains("href=\"/libraries/") && body.contains("/files/hello.txt\""),
        "the filename must link straight to the file"
    );
    assert!(
        body.contains("data-f=\"crumbs\""),
        "each result should render its clickable folder path"
    );
    assert!(
        body.contains("js-search-sort-opt") && body.contains("data-sort=\"\""),
        "the result order control should be rendered"
    );
}

#[tokio::test]
async fn test_search_multiple_results_in_ui() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    for i in 0..3 {
        let name = format!("document-{}.txt", i);
        let resp = fixture
            .client
            .upload_file(&fixture.api_token, &fixture.repo_id, "/", &name, b"data")
            .await;
        assert_eq!(resp.status(), 200);
    }

    let resp = client
        .get(format!("{}/search/?q=document", fixture.server.base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();
    assert!(body.contains("document-0.txt"), "should show document-0");
    assert!(body.contains("document-1.txt"), "should show document-1");
    assert!(body.contains("document-2.txt"), "should show document-2");
    assert!(body.contains("data-total=\"3\""), "should show count of 3");
}

#[tokio::test]
async fn test_search_results_are_flat_and_keep_the_standard_shell() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    assert_eq!(
        fixture
            .client
            .upload_file(
                &fixture.api_token,
                &fixture.repo_id,
                "/",
                "flat-alpha-one.txt",
                b"one"
            )
            .await
            .status(),
        200
    );
    let create = fixture
        .client
        .create_repo(&fixture.api_token, "flat-second")
        .await;
    assert_eq!(create.status(), 200);
    let second: serde_json::Value = create.json().await.unwrap();
    let second_id = second["id"].as_str().unwrap();
    assert_eq!(
        fixture
            .client
            .upload_file(
                &fixture.api_token,
                second_id,
                "/",
                "flat-alpha-two.txt",
                b"two"
            )
            .await
            .status(),
        200
    );

    let body = client
        .get(format!("{}/search/?q=flat-alpha", fixture.server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(
        !body.contains("nf-sgroup-head") && !body.contains("data-grouped"),
        "results must stay one flat list across libraries"
    );
    assert!(
        body.contains(&format!("data-facet-repo=\"{second_id}\"")),
        "the library filter count should be rendered"
    );
    assert!(
        body.contains("data-facet-type=\"text\""),
        "the file-type facet count should be rendered"
    );
    assert!(
        body.contains("js-quick-search"),
        "the shell's global search must stay on the search page"
    );
    assert!(
        body.contains("js-repo-filter"),
        "the sidebar library filter must stay on the search page"
    );
}

#[tokio::test]
async fn test_search_page_navigation_is_rendered_from_the_url() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    for i in 0..21 {
        let name = format!("pagedui-{:02}.txt", i + 1);
        assert_eq!(
            fixture
                .client
                .upload_file(&fixture.api_token, &fixture.repo_id, "/", &name, b"x")
                .await
                .status(),
            200
        );
    }

    let page1 = client
        .get(format!("{}/search/?q=pagedui", fixture.server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(
        page1.matches("<li class=\"nf-srh\" data-repo-id=").count(),
        20,
        "the first page should render 20 hits"
    );
    assert!(page1.contains("data-page=\"1\""));
    assert!(page1.contains("id=\"search-pager\""));
    assert!(
        page1.contains("page=2"),
        "the first page should link to the second page"
    );
    assert!(
        page1.contains("1–20 of 21"),
        "the pager should report the visible range"
    );
    assert!(
        page1.contains("js-search-sort-opt") && page1.contains("data-sort-value=\"modified\""),
        "the result header should render the segmented sort control"
    );
    assert!(
        page1.contains("data-sort=\"\""),
        "the initial relevance order must be exposed to the JS sort control"
    );
    assert!(
        !page1.contains("js-search-more") && !page1.contains("nf-srh-act"),
        "result rows no longer carry the overflow action menu"
    );

    let page2 = client
        .get(format!(
            "{}/search/?q=pagedui&page=2",
            fixture.server.base_url
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(
        page2.matches("<li class=\"nf-srh\" data-repo-id=").count(),
        1,
        "the second page should render the remaining hit"
    );
    assert!(page2.contains("data-page=\"2\""));
    assert!(page2.contains("pagedui-21.txt"));
    assert!(
        page2.contains("aria-current=\"page\">2</a>"),
        "the second page button should be current"
    );

    let filtered = client
        .get(format!(
            "{}/search/?q=pagedui&search_ftypes=text",
            fixture.server.base_url
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        filtered.contains("search_ftypes=text&#38;page=2"),
        "page links must carry the active filters"
    );
    assert!(
        filtered.contains("search_ftypes=text&#38;sort=modified"),
        "the modified-sort link must carry the active filters"
    );
}

#[tokio::test]
async fn test_search_filters_are_rendered_and_applied() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    assert_eq!(
        fixture
            .client
            .create_dir(&fixture.api_token, &fixture.repo_id, "/filters")
            .await
            .status(),
        201
    );
    for (path, name) in [("/", "filter-file.txt"), ("/filters", "filter-note.txt")] {
        assert_eq!(
            fixture
                .client
                .upload_file(&fixture.api_token, &fixture.repo_id, path, name, b"x")
                .await
                .status(),
            200
        );
    }

    // The controls are present and the active value is selected.
    let body = client
        .get(format!(
            "{}/search/?q=filter&search_repo=mine&obj_type=file",
            fixture.server.base_url
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        body.contains("name=\"search_repo\""),
        "scope select missing"
    );
    assert!(body.contains("name=\"obj_type\""), "type select missing");
    let mine = body
        .find("value=\"mine\"")
        .expect("the scope control should render its mine value");
    let mine_tag = &body[mine..(mine + 300).min(body.len())];
    assert!(
        mine_tag.contains("checked"),
        "the selected scope must be preserved: {mine_tag}"
    );
    assert!(body.contains("filter-file.txt"));
    assert!(body.contains("filter-note.txt"));

    // Directories are filtered out when only files are requested.
    let body = client
        .get(format!(
            "{}/search/?q=filter&obj_type=dir",
            fixture.server.base_url
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("/filters"), "the directory should match");
    assert!(
        !body.contains("filter-file.txt"),
        "a file must not survive obj_type=dir"
    );
}

#[tokio::test]
async fn test_search_advanced_filters_and_path_context() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    for (path, name) in [("/", "alpha.txt"), ("/", "alpha.png")] {
        assert_eq!(
            fixture
                .client
                .upload_file(&fixture.api_token, &fixture.repo_id, path, name, b"x")
                .await
                .status(),
            200
        );
    }
    assert_eq!(
        fixture
            .client
            .create_dir(&fixture.api_token, &fixture.repo_id, "/docs")
            .await
            .status(),
        201
    );
    assert_eq!(
        fixture
            .client
            .upload_file(
                &fixture.api_token,
                &fixture.repo_id,
                "/docs",
                "alpha-note.txt",
                b"x"
            )
            .await
            .status(),
        200
    );

    // A file-type category is applied before the page renders.
    let body = client
        .get(format!(
            "{}/search/?q=alpha&search_ftypes=image",
            fixture.server.base_url
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("alpha.png"), "the image should match");
    assert!(
        !body.contains("alpha.txt"),
        "a text file must not survive search_ftypes=image"
    );

    // The folder context scopes the result set and is rendered as a removable
    // chip with a hidden field so the next filter change keeps it.
    let body = client
        .get(format!(
            "{}/search/?q=alpha&search_repo_id={}&search_path=/docs",
            fixture.server.base_url, fixture.repo_id
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        body.contains("alpha-note.txt"),
        "the path-scoped hit is missing"
    );
    assert!(
        !body.contains(">alpha.txt<"),
        "a file outside the path must not appear in the results"
    );
    assert!(
        body.contains("name=\"search_path\""),
        "the page context must be preserved as a form field"
    );
    assert!(
        body.contains(&format!(
            "href=\"/libraries/{}/files/docs\"",
            fixture.repo_id
        )),
        "the result must offer a clickable link to its parent folder"
    );
    assert!(
        body.contains(&format!(
            "href=\"/libraries/{}/files/docs/alpha-note.txt\"",
            fixture.repo_id
        )),
        "the filename must link straight to the file"
    );

    // The API rejects a path filter without one explicit library. A hand-edited
    // page URL must not silently apply that directory prefix across every
    // accessible library; the page drops the path context instead.
    let body = client
        .get(format!(
            "{}/search/?q=alpha&search_path=/docs",
            fixture.server.base_url
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        body.contains("alpha.txt"),
        "without a selected library the path filter must be ignored"
    );
    assert!(body.contains("alpha-note.txt"));

    // A stale/invalid filter value defaults instead of failing the page.
    let resp = client
        .get(format!(
            "{}/search/?q=alpha&search_ftypes=bogus&time_range=forever",
            fixture.server.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "a stale filter must not break the page");
}

#[tokio::test]
async fn test_search_dir_and_file() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    let resp = fixture
        .client
        .create_dir(&fixture.api_token, &fixture.repo_id, "/myfolder")
        .await;
    // seahub answers 201 Created for mkdir.
    assert_eq!(resp.status(), 201, "create dir should succeed");

    let resp = fixture
        .client
        .upload_file(
            &fixture.api_token,
            &fixture.repo_id,
            "/myfolder",
            "inner.txt",
            b"data",
        )
        .await;
    assert_eq!(resp.status(), 200);

    let resp = client
        .get(format!("{}/search/?q=myfolder", fixture.server.base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("myfolder"),
        "search should show directory name"
    );

    let resp = client
        .get(format!("{}/search/?q=inner", fixture.server.base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("inner.txt"),
        "search should show inner file name"
    );
}

#[tokio::test]
async fn test_client_login_api_generates_token() {
    let fixture = TestFixture::new().await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{}/api2/client-login/", fixture.server.base_url))
        .header("Authorization", format!("Token {}", fixture.api_token))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200, "client-login API should return 200");
    let body: serde_json::Value = resp.json().await.unwrap();
    let token = body["token"].as_str().unwrap_or("");
    assert_eq!(token.len(), 32, "token should be 32 chars");
}

#[tokio::test]
async fn test_client_login_api_requires_auth() {
    let server = TestServer::start().await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{}/api2/client-login/", server.base_url))
        .send()
        .await
        .unwrap();

    assert_ne!(resp.status(), 200, "should require auth");
}

/// POST the client-login confirmation form — the step that actually signs the
/// browser in. The browser always sends `Origin` with it; a cross-site page
/// cannot forge that header.
async fn confirm_client_login(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    next: Option<&str>,
) -> reqwest::Response {
    let mut form = vec![("token", token)];
    if let Some(next) = next {
        form.push(("next", next));
    }
    client
        .post(format!("{base_url}/client-login/"))
        .header("origin", base_url)
        .form(&form)
        .send()
        .await
        .unwrap()
}

/// Whether a response tries to set the browser session cookie.
fn sets_session_cookie(resp: &reqwest::Response) -> bool {
    resp.headers()
        .get_all("set-cookie")
        .iter()
        .any(|v| v.to_str().is_ok_and(|c| c.starts_with("seahub-session=")))
}

#[tokio::test]
async fn test_client_login_flow_works() {
    let fixture = TestFixture::new().await;
    let token = mint_client_login_token(&fixture).await;
    let base = fixture.server.base_url.clone();
    let browser = no_redirect_client();

    // The GET is only the confirmation page: merely opening the link must not
    // sign the browser in.
    let resp = browser
        .get(format!(
            "{}/client-login/?token={}&next=/libraries/",
            base, token
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "a GET must render the confirmation page"
    );
    assert!(
        !sets_session_cookie(&resp),
        "a GET must never set the session cookie"
    );
    let body = resp.text().await.unwrap();
    assert!(
        body.contains(r#"action="/client-login/""#),
        "the page must post back to /client-login/: {}",
        &body[..300.min(body.len())]
    );

    // The POST confirmation is what logs the browser in.
    let resp = confirm_client_login(&browser, &base, &token, Some("/libraries/")).await;
    assert_eq!(resp.status(), 302, "client-login should redirect");
    assert!(
        sets_session_cookie(&resp),
        "the confirmation must set the session cookie"
    );

    let location = resp
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        location.contains("/libraries/"),
        "should redirect to next URL"
    );
}

#[tokio::test]
async fn test_client_login_expired_token_redirects() {
    let fixture = TestFixture::new().await;

    let token = mint_client_login_token(&fixture).await;

    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    infra::entity::client_login_token::Entity::update_many()
        .col_expr(
            infra::entity::client_login_token::Column::CreatedAt,
            sea_orm::sea_query::Expr::value(chrono::Utc::now().timestamp() - 60),
        )
        .filter(
            infra::entity::client_login_token::Column::Token
                .eq(server::service::auth::token::hash_token(&token)),
        )
        .exec(fixture.server.db.as_ref())
        .await
        .unwrap();

    let browser = no_redirect_client();
    let base = fixture.server.base_url.clone();

    // The confirmation page itself is state-free, so it renders for the stale
    // token too; the POST is where the expiry is enforced.
    let resp = browser
        .get(format!("{}/client-login/?token={}", base, token))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "the confirmation page renders");

    let resp = confirm_client_login(&browser, &base, &token, Some("/libraries/")).await;
    assert!(
        resp.status() == 302 || resp.status() == 303,
        "expired token should redirect, got {}",
        resp.status()
    );
    assert!(
        !sets_session_cookie(&resp),
        "should NOT set session cookie for expired token"
    );
}

#[tokio::test]
async fn test_client_login_invalid_token_redirects() {
    let fixture = TestFixture::new().await;

    let token = mint_client_login_token(&fixture).await;
    use sea_orm::EntityTrait;
    infra::entity::client_login_token::Entity::delete_by_id(
        server::service::auth::token::hash_token(&token),
    )
    .exec(fixture.server.db.as_ref())
    .await
    .unwrap();

    let browser = no_redirect_client();
    let base = fixture.server.base_url.clone();

    let resp = browser
        .get(format!("{}/client-login/?token={}", base, token))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "the confirmation page renders");

    let resp = confirm_client_login(&browser, &base, &token, Some("/libraries/")).await;
    assert!(
        resp.status() == 302 || resp.status() == 303,
        "invalid token should redirect, got {}",
        resp.status()
    );
    assert!(
        !sets_session_cookie(&resp),
        "should NOT set session cookie for invalid token"
    );
}

#[tokio::test]
async fn test_client_login_no_token_redirects() {
    let fixture = TestFixture::new().await;

    let browser = no_redirect_client();
    let resp = browser
        .get(format!("{}/client-login/", fixture.server.base_url))
        .send()
        .await
        .unwrap();

    assert!(
        resp.status() == 302 || resp.status() == 303,
        "no token should redirect"
    );
}

/// The 2FA setup QR serves the TOTP seed only while a setup is pending. Once 2FA
/// is enabled the seed **is** the second factor, so a session alone must not be
/// able to read it back out of the QR image; a missing row is equally "not
/// pending". Both refusals are `404`, so the endpoint does not say which.
#[tokio::test]
async fn test_two_factor_qr_only_while_setup_pending() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;
    let base = fixture.server.base_url.clone();
    let qr_url = format!("{base}/settings/two-factor/qr-code/");

    assert_eq!(
        client.get(qr_url.as_str()).send().await.unwrap().status(),
        404,
        "without a 2FA row there is no pending setup to serve"
    );

    // Start setup from the POST form: the page GET is read-only. Enabling a second
    // factor requires the current password, so a stolen session alone cannot do it.
    let csrf = settings_csrf_token(&client, &base).await;
    let resp = client
        .post(format!("{base}/settings/two-factor/setup/"))
        .form(&[
            ("csrf_token", csrf.as_str()),
            ("password", "wrong-password"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "a wrong password re-renders the page instead of starting setup"
    );
    assert!(
        fixture
            .server
            .repos
            .user_2fa
            .find_by_user_id(fixture.user_id)
            .await
            .unwrap()
            .is_none(),
        "no pending secret may be created without the current password"
    );

    let csrf = settings_csrf_token(&client, &base).await;
    let resp = client
        .post(format!("{base}/settings/two-factor/setup/"))
        .form(&[("csrf_token", csrf.as_str()), ("password", "password")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "starting setup renders the scan page");

    let resp = client.get(qr_url.as_str()).send().await.unwrap();
    assert_eq!(resp.status(), 200, "a pending setup may fetch its QR code");
    assert_eq!(
        resp.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store"),
        "the seed-bearing image must never be cached by a shared cache"
    );
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        content_type.starts_with("image/svg+xml"),
        "expected an SVG QR image, got {content_type}"
    );
    assert!(
        resp.text().await.unwrap().contains("<svg"),
        "the response must be the QR image"
    );

    // Enable 2FA with a real TOTP code, staying in the same browser session.
    let secret = fixture
        .server
        .repos
        .user_2fa
        .find_by_user_id(fixture.user_id)
        .await
        .unwrap()
        .expect("pending 2FA row")
        .totp_secret;
    let totp =
        server::service::auth::totp::TotpManager::create_totp(&secret, &fixture.email, "Nanofile")
            .expect("build TOTP");
    let code = totp.generate_current().to_string();
    let csrf = settings_csrf_token(&client, &base).await;
    let resp = client
        .post(format!("{base}/settings/two-factor/verify/"))
        .form(&[("code", code.as_str()), ("csrf_token", csrf.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "verifying the code enables 2FA");
    assert!(
        fixture
            .server
            .repos
            .user_2fa
            .find_by_user_id(fixture.user_id)
            .await
            .unwrap()
            .expect("2FA row")
            .enabled,
        "2FA must be enabled after verification"
    );

    assert_eq!(
        client.get(qr_url.as_str()).send().await.unwrap().status(),
        404,
        "an enabled 2FA must not hand its seed back to a session"
    );
}

// Password reset security

/// Security: with no email backend configured, the password-reset endpoint must
/// never echo a reset link in the response, and must not mint a token at all
/// (previously the reset link was rendered back to the requester, letting
/// anyone take over any account).
#[tokio::test]
async fn test_password_reset_disabled_without_email() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .post_ui_form(
            "/accounts/password/reset/",
            &[("email", "test@example.com")],
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();

    assert!(
        !body.contains("/accounts/password/reset/"),
        "response leaked a reset link: {body}"
    );

    use sea_orm::EntityTrait;
    let tokens = infra::entity::password_reset_token::Entity::find()
        .all(f.server.db.as_ref())
        .await
        .unwrap();
    assert!(
        tokens.is_empty(),
        "password reset token minted despite email being disabled"
    );
}

/// Full password-reset flow: mint a token, render the confirm page, submit a
/// new password, then verify the new password logs in and the old one is
/// rejected. A used token must not reset the password a second time.
#[tokio::test]
async fn test_password_reset_full_flow() {
    let server = TestServer::start_with_email_enabled().await;
    create_test_user(&server.db, "reset@example.com", "oldpassword").await;
    let base = server.base_url.clone();
    let client = reqwest::Client::new();

    // The HTTP POST /reset/ response deliberately omits the link, so mint the
    // token through the service (the email backend would deliver it).
    let svc =
        server::service::auth::password_reset::PasswordResetService::new(server.repos.clone());
    let result = svc
        .create_reset_token("reset@example.com", &base)
        .await
        .unwrap();
    let reset_url = result.reset_url.expect("reset link for existing user");
    let token = reset_url
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap()
        .to_string();
    assert!(!token.is_empty(), "minted token must be present");

    let resp = client
        .get(format!("{}/accounts/password/reset/{}/", base, token))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let resp = no_redirect_client()
        .post(format!("{}/accounts/password/reset/{}/", base, token))
        .header("origin", &base)
        .form(&[
            ("password1", "newpassword123"),
            ("password2", "newpassword123"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        302,
        "valid reset should redirect to complete"
    );

    let resp = no_redirect_client()
        .post(format!("{}/accounts/login/", base))
        .form(&[
            ("email", "reset@example.com"),
            ("password", "newpassword123"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "new password should log in");

    let resp = no_redirect_client()
        .post(format!("{}/accounts/login/", base))
        .form(&[("email", "reset@example.com"), ("password", "oldpassword")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "old password should be rejected");

    let resp = client
        .post(format!("{}/accounts/password/reset/{}/", base, token))
        .header("origin", &base)
        .form(&[
            ("password1", "thirdpassword1"),
            ("password2", "thirdpassword1"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "reused token must render the error page"
    );
}

/// A completed password reset revokes API tokens *and* repository sync tokens,
/// matching seahub's `clear_token()` on password reset.
#[tokio::test]
async fn test_password_reset_revokes_sync_tokens() {
    let server = TestServer::start_with_email_enabled().await;
    create_test_user(&server.db, "reset2@example.com", "oldpassword").await;
    let base = server.base_url.clone();
    let client = server.client();

    let resp = client.login("reset2@example.com", "oldpassword").await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let api_token = body["token"].as_str().unwrap().to_string();
    let repo_id = common::create_test_repo(&client, &api_token, "Reset Library").await;
    let sync_token = common::get_sync_token(&client, &api_token, &repo_id).await;

    assert_eq!(
        client.get("/api2/repos/", Some(&api_token)).await.status(),
        200
    );
    assert_eq!(
        client.get_head_commit(&sync_token, &repo_id).await.status(),
        200
    );

    let svc =
        server::service::auth::password_reset::PasswordResetService::new(server.repos.clone());
    let result = svc
        .create_reset_token("reset2@example.com", &base)
        .await
        .unwrap();
    let token = result
        .reset_url
        .expect("reset link for existing user")
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap()
        .to_string();

    let resp = no_redirect_client()
        .post(format!("{}/accounts/password/reset/{}/", base, token))
        .header("origin", &base)
        .form(&[
            ("password1", "newpassword123"),
            ("password2", "newpassword123"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "valid reset should redirect");

    assert_eq!(
        client.get("/api2/repos/", Some(&api_token)).await.status(),
        401,
        "API token must be revoked"
    );
    assert_eq!(
        client.get_head_commit(&sync_token, &repo_id).await.status(),
        403,
        "sync token must be revoked"
    );
}

// Left-panel repo list cache

/// The left panel is served from a per-user TTL cache. A repo created or
/// deleted via the API must show up on the next page render (the write handler
/// clears the cache), rather than being masked by a stale cached list.
#[tokio::test]
async fn test_left_panel_reflects_repo_changes() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;
    let base = fixture.server.base_url.clone();

    let resp = client
        .get(format!("{}/settings/", base))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();
    assert!(
        body.contains(&format!("data-repo-id=\"{}\"", fixture.repo_id)),
        "left panel should list the fixture repo"
    );

    let create = fixture
        .client
        .create_repo(&fixture.api_token, "second-repo")
        .await;
    assert_eq!(create.status(), 200, "create_repo should return 200");
    let repo_info: serde_json::Value = create.json().await.unwrap();
    let second_id = repo_info["id"].as_str().unwrap().to_string();

    let resp = client
        .get(format!("{}/settings/", base))
        .send()
        .await
        .unwrap();
    let body = resp.text().await.unwrap();
    assert!(
        body.contains(&format!("data-repo-id=\"{}\"", second_id)),
        "created repo must appear in the left panel"
    );

    let del = fixture
        .client
        .delete_repo(&fixture.api_token, &second_id)
        .await;
    assert_eq!(del.status(), 200, "delete_repo should succeed");
    let resp = client
        .get(format!("{}/settings/", base))
        .send()
        .await
        .unwrap();
    let body = resp.text().await.unwrap();
    assert!(
        !body.contains(&format!("data-repo-id=\"{}\"", second_id)),
        "deleted repo must disappear from the left panel"
    );
}

/// The web page and `/api2/search/` must report the same hits: they used to be two copies of the
/// same pipeline, which is how the page and the JSON endpoints drifted apart.
#[tokio::test]
async fn test_search_page_and_api_report_the_same_hits() {
    let fixture = TestFixture::new().await;
    let client = login_client(&fixture).await;

    for name in ["parity-one.txt", "parity-two.txt"] {
        let resp = fixture
            .client
            .upload_file(&fixture.api_token, &fixture.repo_id, "/", name, b"x")
            .await;
        assert_eq!(resp.status(), 200, "upload {name} failed");
    }

    let body = client
        .get(format!("{}/search/?q=parity", fixture.server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    // Each rendered row carries the path it represents; parse only the row
    // element itself so result metadata cannot add another candidate.
    let mut from_page: Vec<String> = body
        .match_indices("<li class=\"nf-srh\"")
        .filter_map(|(index, _)| {
            let tag_end = index + body[index..].find('>')?;
            let tag = &body[index..tag_end];
            let start = tag.find("data-path=\"")? + "data-path=\"".len();
            tag[start..].split('"').next().map(|path| path.to_string())
        })
        .collect();
    from_page.sort();

    let resp = fixture
        .client
        .get(
            "/api2/search/?q=parity&per_page=20&page=1",
            Some(&fixture.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let json: serde_json::Value = resp.json().await.unwrap();
    let mut from_api: Vec<String> = json["results"]
        .as_array()
        .expect("results must be an array")
        .iter()
        .filter_map(|hit| hit["fullpath"].as_str().map(str::to_string))
        .collect();
    from_api.sort();

    assert_eq!(
        from_page, from_api,
        "the web page and the JSON endpoint disagree on the hits"
    );
    assert_eq!(
        from_page,
        vec!["/parity-one.txt".to_string(), "/parity-two.txt".to_string()],
        "both surfaces must report the uploaded files"
    );
}

/// A browser URL for a missing file must be a 404 page: the preview page used to
/// render with an unknown size and point its content URL at a file that is not
/// there.
#[tokio::test]
async fn test_missing_file_preview_is_404() {
    let fixture = TestFixture::new().await;
    // A library with no commit lists as empty for any path; create a commit first
    // so the missing name has to be resolved against a real tree.
    let _ = fixture
        .client
        .upload_file(
            &fixture.api_token,
            &fixture.repo_id,
            "/",
            "present.txt",
            b"hi",
        )
        .await;
    let client = login_client(&fixture).await;

    let resp = client
        .get(format!(
            "{}/libraries/{}/files/missing.txt",
            fixture.server.base_url, fixture.repo_id
        ))
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let body = resp.text().await.unwrap();
    assert_eq!(
        status,
        404,
        "a preview page for a missing file must be a 404; body: {}",
        body.chars().take(200).collect::<String>()
    );
}

/// A browser URL for a missing directory must be a 404 page, not a 500: the tree
/// resolver returns `AppError::NotFound`, and its `Display` prefix used to defeat
/// the prefix test the handlers used to classify it.
#[tokio::test]
async fn test_missing_directory_page_is_404() {
    let fixture = TestFixture::new().await;
    let _ = fixture
        .client
        .upload_file(
            &fixture.api_token,
            &fixture.repo_id,
            "/",
            "present.txt",
            b"hi",
        )
        .await;
    let client = login_client(&fixture).await;

    let resp = client
        .get(format!(
            "{}/libraries/{}/files/no-such-dir",
            fixture.server.base_url, fixture.repo_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404, "a missing directory must be a 404 page");
}

/// D-30: the regression guard for the four `eprintln!("DBG ...")` calls that
/// used to bypass tracing and write user paths to stderr. UI code must log
/// through tracing; keep stdout/stderr free of debug prints.
#[test]
fn ui_sources_do_not_contain_debug_prints() {
    fn visit(dir: &std::path::Path, hits: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, hits);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                let source = std::fs::read_to_string(&path).unwrap();
                for (index, line) in source.lines().enumerate() {
                    for forbidden in ["eprintln!(", "println!(", "dbg!("] {
                        if line.contains(forbidden) {
                            hits.push(format!("{}:{}: {}", path.display(), index + 1, line.trim()));
                        }
                    }
                }
            }
        }
    }
    let ui = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui");
    let mut hits = Vec::new();
    visit(&ui, &mut hits);
    assert!(
        hits.is_empty(),
        "UI code must not print directly to stdout/stderr: {hits:?}"
    );
}

/// D-30: every `modal::modal(...)` invocation names its dialog through
/// `aria-labelledby`, and that id exists in the same template. A nameless
/// `role="dialog"` is unusable for screen-reader users.
#[test]
fn every_modal_call_has_an_accessible_name() {
    fn visit(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, files);
            } else if path.extension().and_then(|e| e.to_str()) == Some("html") {
                files.push(path);
            }
        }
    }
    let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let mut files = Vec::new();
    visit(&templates, &mut files);
    let mut problems = Vec::new();
    let mut calls = 0usize;
    for path in files {
        let source = std::fs::read_to_string(&path).unwrap();
        let mut rest = source.as_str();
        while let Some(at) = rest.find("modal::modal(") {
            let tail = &rest[at..];
            let end = tail.find("%}").unwrap_or(tail.len());
            let call = &tail[..end];
            calls += 1;
            match call.split_once("labelledby=\"") {
                Some((_, after)) => {
                    let id = after.split('"').next().unwrap_or("");
                    if id.is_empty() || !source.contains(&format!("id=\"{id}\"")) {
                        problems.push(format!(
                            "{}: modal labelledby {id:?} has no matching title id: {call}",
                            path.display()
                        ));
                    }
                }
                None => problems.push(format!(
                    "{}: modal call has no labelledby: {call}",
                    path.display()
                )),
            }
            rest = &tail[end..];
        }
    }
    assert!(
        calls > 10,
        "expected the modal macro to be used across pages"
    );
    assert!(
        problems.is_empty(),
        "modal dialogs without accessible names: {problems:#?}"
    );
}

/// D-30: the app shell carries a skip link and every full-page layout has the
/// matching focusable `#main-content` target.
#[test]
fn the_app_shell_has_a_skip_link_and_a_main_target() {
    let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let base = std::fs::read_to_string(templates.join("base.html")).unwrap();
    assert!(
        base.contains("href=\"#main-content\""),
        "base.html must start with a skip link"
    );
    assert!(
        base.contains("a11y.skip_to_content"),
        "the skip link must be translated"
    );
    for page in [
        "base.html",
        "files/browser.html",
        "files/preview_base.html",
        "repos/list.html",
        "error.html",
    ] {
        let source = std::fs::read_to_string(templates.join(page)).unwrap();
        assert!(
            source.contains("id=\"main-content\""),
            "{page} must expose the #main-content skip target"
        );
    }
}

/// D-30: a signed-in account without a saved language follows the configured
/// `ui.default_language` (the same default anonymous pages use) instead of a
/// hard-coded English, and an explicit profile preference still wins.
#[tokio::test]
async fn authenticated_pages_use_the_configured_default_language() {
    use sea_orm::ConnectionTrait;

    let server = TestServer::start_with_ui_config(|ui| {
        ui.default_language = "zh".to_string();
    })
    .await;
    create_test_user(&server.db, "wang@example.com", "password").await;
    let client = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap();

    // Anonymous page, no Accept-Language: the configured default applies.
    let html = client
        .get(format!("{}/accounts/login/", server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("<html lang=\"zh\""),
        "anonymous pages should use ui.default_language"
    );

    let resp = client
        .post(format!("{}/accounts/login/", server.base_url))
        .form(&[("email", "wang@example.com"), ("password", "password")])
        .send()
        .await
        .unwrap();
    assert!(
        resp.status() == 302 || resp.status() == 200,
        "login failed: {}",
        resp.status()
    );

    // The profile has no language set: fall back to ui.default_language (zh).
    let html = client
        .get(format!("{}/libraries/", server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("<html lang=\"zh\""),
        "a signed-in user without a language preference must follow ui.default_language"
    );

    // An explicit profile preference wins over the site default.
    server
        .db
        .execute_unprepared("UPDATE users SET language = 'en' WHERE email = 'wang@example.com'")
        .await
        .unwrap();
    let html = client
        .get(format!("{}/libraries/", server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("<html lang=\"en\""),
        "the user's saved language preference must win over ui.default_language"
    );
}
