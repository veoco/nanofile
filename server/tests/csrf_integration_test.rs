use crate::common;

use common::{TestServer, create_test_admin, create_test_user};

/// Login via the Web UI (form POST) and return a reqwest client with
/// cookies stored (both `seahub-session` and `sfcsrftoken`).
async fn ui_login(server: &TestServer) -> reqwest::Client {
    let client = reqwest::Client::builder()
        .cookie_store(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let resp = client
        .post(format!("{}/accounts/login/", server.base_url))
        .form(&[("email", "test@example.com"), ("password", "password")])
        .send()
        .await
        .unwrap();
    assert!(
        resp.status() == 302,
        "login should redirect, got: {}",
        resp.status()
    );

    let _ = client
        .get(format!("{}/libraries/", server.base_url))
        .send()
        .await;

    client
}

/// Create an API token by calling the login endpoint as a client would.
async fn get_api_token(server: &TestServer) -> String {
    let resp = reqwest::Client::new()
        .post(format!("{}/api2/auth-token/", server.base_url))
        .form(&[("username", "test@example.com"), ("password", "password")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "API login should succeed");
    let body: serde_json::Value = resp.json().await.unwrap();
    body["token"].as_str().unwrap().to_string()
}

async fn create_repo_api(base_url: &str, api_token: &str, name: &str) -> String {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{}/api2/repos/", base_url))
        .header("Authorization", format!("Token {}", api_token))
        .form(&serde_json::json!({"name": name}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "create repo {name} returned {}",
        resp.status()
    );
    let body: serde_json::Value = resp.json().await.unwrap();
    body["repo_id"].as_str().unwrap().to_string()
}

/// Login via UI sets both `seahub-session` (HttpOnly) and `sfcsrftoken` (non-HttpOnly).
#[tokio::test]
async fn test_login_sets_csrf_cookie() {
    let server = TestServer::start().await;
    create_test_user(server.db.as_ref(), "test@example.com", "password").await;

    let client = reqwest::Client::builder()
        .cookie_store(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let login_resp = client
        .post(format!("{}/accounts/login/", server.base_url))
        .form(&[("email", "test@example.com"), ("password", "password")])
        .send()
        .await
        .unwrap();
    assert_eq!(login_resp.status(), 302, "login should redirect");

    let set_cookies: Vec<String> = login_resp
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(String::from))
        .collect();

    let all_cookies = set_cookies.join("\n");

    assert!(
        all_cookies.contains("seahub-session="),
        "seahub-session cookie should be set:\n{}",
        all_cookies
    );
    assert!(
        all_cookies.contains("sfcsrftoken="),
        "sfcsrftoken cookie should be set:\n{}",
        all_cookies
    );

    let session_header = set_cookies
        .iter()
        .find(|c| c.starts_with("seahub-session="))
        .expect("seahub-session header");
    assert!(
        session_header.contains("HttpOnly"),
        "seahub-session must be HttpOnly: {session_header}"
    );

    let csrf_header = set_cookies
        .iter()
        .find(|c| c.starts_with("sfcsrftoken="))
        .expect("sfcsrftoken header");
    assert!(
        !csrf_header.contains("HttpOnly"),
        "sfcsrftoken must NOT be HttpOnly: {csrf_header}"
    );
}

/// External API clients can still authenticate via `Authorization: Token`.
#[tokio::test]
async fn test_api_auth_token_still_works() {
    let server = TestServer::start().await;
    create_test_user(server.db.as_ref(), "test@example.com", "password").await;

    let api_token = get_api_token(&server).await;

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{}/api/v2.1/starred-items/", server.base_url))
        .header("Authorization", format!("Token {}", api_token))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "API token auth should still work");
}

/// Browser requests using session cookie + X-CSRFToken header succeed.
#[tokio::test]
async fn test_api_cookie_and_csrf_header() {
    let server = TestServer::start().await;
    create_test_user(server.db.as_ref(), "test@example.com", "password").await;

    let api_token = get_api_token(&server).await;
    let repo_id = create_repo_api(&server.base_url, &api_token, "csrf-test-repo").await;

    let raw = reqwest::Client::new();
    let star_resp = raw
        .post(format!("{}/api/v2.1/starred-items/", server.base_url))
        .header("Authorization", format!("Token {}", api_token))
        .header("Content-Type", "application/json")
        .body(serde_json::json!({"repo_id": repo_id, "path": "/"}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(star_resp.status(), 200, "star via API");

    let ui_client = ui_login(&server).await;

    let page_resp = ui_client
        .get(format!("{}/libraries/{}/files", server.base_url, repo_id))
        .send()
        .await
        .unwrap();
    let html = page_resp.text().await.unwrap_or_default();
    let csrf_token = html
        .split(r#"name="csrf_token" value=""#)
        .nth(1)
        .and_then(|s| s.split('"').next())
        .unwrap_or("");

    assert!(!csrf_token.is_empty(), "could not extract csrf_token");

    let list_resp = ui_client
        .get(format!("{}/api/v2.1/starred-items/", server.base_url))
        .header("X-CSRFToken", csrf_token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        list_resp.status(),
        200,
        "cookie + csrf header should work for API calls"
    );
}

/// Wrong X-CSRFToken header is rejected on state-changing POST.
#[tokio::test]
async fn test_api_cookie_wrong_csrf_header() {
    let server = TestServer::start().await;
    create_test_user(server.db.as_ref(), "test@example.com", "password").await;

    let ui_client = ui_login(&server).await;

    let resp = ui_client
        .post(format!("{}/api/v2.1/starred-items/", server.base_url))
        .header("Content-Type", "application/json")
        .header("X-CSRFToken", "this-is-the-wrong-token-value")
        .body(serde_json::json!({"repo_id": "none", "path": "/"}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        401,
        "wrong CSRF token on POST should be rejected"
    );
}

/// No X-CSRFToken header on a state-changing POST is rejected.
#[tokio::test]
async fn test_api_cookie_no_csrf_header() {
    let server = TestServer::start().await;
    create_test_user(server.db.as_ref(), "test@example.com", "password").await;

    let ui_client = ui_login(&server).await;

    let resp = ui_client
        .post(format!("{}/api/v2.1/starred-items/", server.base_url))
        .header("Content-Type", "application/json")
        .body(serde_json::json!({"repo_id": "none", "path": "/"}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        401,
        "missing CSRF header on POST should be rejected when using cookie auth"
    );
}

/// GET endpoints that mint capability URLs are state changes served on `GET`;
/// a cookie session must present the CSRF header, while bearer clients (the
/// official apps) are unaffected. This is the rule the sibling minting GETs
/// already followed; these four used to be the exception.
#[tokio::test]
async fn test_minting_get_endpoints_require_csrf_for_cookie_sessions() {
    let server = TestServer::start().await;
    create_test_user(server.db.as_ref(), "test@example.com", "password").await;
    let api_token = get_api_token(&server).await;
    let repo_id = create_repo_api(&server.base_url, &api_token, "mint-links").await;

    let ui_client = ui_login(&server).await;
    let upload_link = format!("{}/api2/repos/{}/upload-link/", server.base_url, repo_id);
    let download_info = format!("{}/api2/repos/{}/download-info/", server.base_url, repo_id);

    for url in [&upload_link, &download_info] {
        let resp = ui_client.get(url).send().await.unwrap();
        assert_eq!(
            resp.status(),
            403,
            "a cookie session must not mint credentials on GET without X-CSRFToken: {url}"
        );
    }

    let page = ui_client
        .get(format!("{}/libraries/{}/files", server.base_url, repo_id))
        .send()
        .await
        .unwrap();
    let html = page.text().await.unwrap_or_default();
    let csrf_token = html
        .split(r#"name="csrf_token" value=""#)
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("page renders a CSRF token");
    for url in [&upload_link, &download_info] {
        let resp = ui_client
            .get(url)
            .header("X-CSRFToken", csrf_token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "cookie + CSRF header must work: {url}");
    }

    for url in [&upload_link, &download_info] {
        let resp = reqwest::Client::new()
            .get(url)
            .bearer_auth(&api_token)
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            200,
            "a bearer client needs no CSRF header: {url}"
        );
    }
}

async fn create_dir_via_api(base_url: &str, api_token: &str, repo_id: &str, path: &str) {
    let resp = reqwest::Client::new()
        .post(format!("{base_url}/api2/repos/{repo_id}/dir/"))
        .bearer_auth(api_token)
        .json(&serde_json::json!({"p": path}))
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_success(),
        "mkdir {path} failed with {}",
        resp.status()
    );
}

async fn repo_count(base_url: &str, api_token: &str) -> usize {
    let resp = reqwest::Client::new()
        .get(format!("{base_url}/api2/repos/"))
        .bearer_auth(api_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "listing libraries failed");
    resp.json::<serde_json::Value>()
        .await
        .unwrap()
        .as_array()
        .expect("repo list")
        .len()
}

/// AUD-SEC-04: only a real `Token`/`Bearer` credential may skip the CSRF check on
/// GET-writing handlers. A cookie session carrying a `Basic` (or any other
/// non-bearer) `Authorization` header still authenticates through the cookie, so
/// it must present `X-CSRFToken`; otherwise a Basic-style proxy or URL-embedded
/// credentials would silently bypass CSRF for `sub_repo` and the minting GETs.
#[tokio::test]
async fn test_authorization_basic_does_not_exempt_cookie_from_csrf() {
    let server = TestServer::start().await;
    create_test_user(server.db.as_ref(), "test@example.com", "password").await;
    let api_token = get_api_token(&server).await;
    let repo_id = create_repo_api(&server.base_url, &api_token, "csrf-basic").await;
    for path in ["/docs", "/docs2", "/docs3"] {
        create_dir_via_api(&server.base_url, &api_token, &repo_id, path).await;
    }

    let ui_client = ui_login(&server).await;
    let sub_repo = format!(
        "{}/api2/repos/{}/dir/sub_repo/?p=/docs",
        server.base_url, repo_id
    );
    let upload_link = format!("{}/api2/repos/{}/upload-link/", server.base_url, repo_id);
    let count_before = repo_count(&server.base_url, &api_token).await;

    // Control: a bare cookie has always needed CSRF.
    let resp = ui_client.get(&sub_repo).send().await.unwrap();
    assert_eq!(resp.status(), 403, "cookie without CSRF must be rejected");

    // Other Authorization schemes are not credentials to AuthUser: the session
    // cookie still authenticates, so CSRF is still required.
    for header in [
        "Basic dXNlcjpwYXNz",
        "Negotiate YIIB",
        "Digest username=test",
    ] {
        let resp = ui_client
            .get(&sub_repo)
            .header("Authorization", header)
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            403,
            "cookie + {header} without CSRF must be rejected"
        );
        assert_eq!(
            repo_count(&server.base_url, &api_token).await,
            count_before,
            "a rejected sub_repo request must not create a library"
        );

        let resp = ui_client
            .get(&upload_link)
            .header("Authorization", header)
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            403,
            "cookie + {header} must not mint an upload link on GET without CSRF"
        );
    }

    // An invalid bearer header is rejected by AuthUser with 401 (not a CSRF
    // bypass), preserving the existing credential-failure answer.
    for header in ["Bearer definitely-not-a-token", "Bearer", "Token one two"] {
        let resp = ui_client
            .get(&sub_repo)
            .header("Authorization", header)
            .send()
            .await
            .unwrap();
        assert!(
            resp.status() == 401 || resp.status() == 403,
            "invalid bearer {header:?} must be rejected, got {}",
            resp.status()
        );
        assert_eq!(
            repo_count(&server.base_url, &api_token).await,
            count_before,
            "a malformed bearer must not create a library"
        );
    }

    // A cookie session with its real CSRF token works, even next to a Basic header.
    let page = ui_client
        .get(format!("{}/libraries/{}/files", server.base_url, repo_id))
        .send()
        .await
        .unwrap();
    let html = page.text().await.unwrap_or_default();
    let csrf = html
        .split(r#"name="csrf_token" value=""#)
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("page renders a CSRF token")
        .to_string();
    let resp = ui_client
        .get(&sub_repo)
        .header("Authorization", "Basic dXNlcjpwYXNz")
        .header("X-CSRFToken", csrf.as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "cookie + Basic + valid CSRF token must be accepted"
    );
    assert_eq!(
        repo_count(&server.base_url, &api_token).await,
        count_before + 1,
        "the accepted sub_repo request must create exactly one library"
    );

    let resp = ui_client
        .get(&upload_link)
        .header("Authorization", "Basic dXNlcjpwYXNz")
        .header("X-CSRFToken", csrf.as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "cookie + Basic + valid CSRF token must mint the upload link"
    );

    // A real bearer credential does not depend on the cookie and stays exempt.
    let resp = reqwest::Client::new()
        .get(format!(
            "{}/api2/repos/{}/dir/sub_repo/?p=/docs2",
            server.base_url, repo_id
        ))
        .bearer_auth(&api_token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "a pure bearer request must not need CSRF"
    );
    let resp = ui_client
        .get(format!(
            "{}/api2/repos/{}/dir/sub_repo/?p=/docs3",
            server.base_url, repo_id
        ))
        .header("X-CSRFToken", csrf.as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "a cookie session with X-CSRFToken must still work"
    );
}

/// No authentication at all is rejected.
#[tokio::test]
async fn test_api_no_auth() {
    let server = TestServer::start().await;
    create_test_user(server.db.as_ref(), "test@example.com", "password").await;

    let client = reqwest::Client::new();
    let resp = client
        .get(format!("{}/api/v2.1/starred-items/", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401, "no auth should be rejected");
}

/// The `data-token` attribute must NOT appear in the HTML (session token exposure).
#[tokio::test]
async fn test_session_token_not_in_dom() {
    let server = TestServer::start().await;
    create_test_user(server.db.as_ref(), "test@example.com", "password").await;

    let ui_client = ui_login(&server).await;

    let api_token = get_api_token(&server).await;
    let repo_id = create_repo_api(&server.base_url, &api_token, "security-test").await;

    let resp = ui_client
        .get(format!("{}/libraries/{}/files", server.base_url, repo_id))
        .send()
        .await
        .unwrap();
    let html = resp.text().await.unwrap_or_default();

    assert!(
        !html.contains("data-token=\""),
        "session_token must NOT appear as data-token in HTML"
    );
}

/// `sfcsrftoken` cookie is set without HttpOnly flag (readable by JavaScript).
#[tokio::test]
async fn test_csrf_token_cookie_not_httponly() {
    let server = TestServer::start().await;
    create_test_user(server.db.as_ref(), "test@example.com", "password").await;

    let client = reqwest::Client::builder()
        .cookie_store(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let login_resp = client
        .post(format!("{}/accounts/login/", server.base_url))
        .form(&[("email", "test@example.com"), ("password", "password")])
        .send()
        .await
        .unwrap();

    let csrf_cookie = login_resp
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|c| c.starts_with("sfcsrftoken="));

    let csrf_header = csrf_cookie.expect("sfcsrftoken cookie should be set");
    assert!(
        !csrf_header.contains("HttpOnly"),
        "sfcsrftoken must be readable by JS (no HttpOnly), got: {csrf_header}"
    );
}

/// All form pages that were previously missing CSRF tokens now include them.
#[tokio::test]
async fn test_form_pages_include_csrf_tokens() {
    let server = TestServer::start().await;
    let db = server.db.as_ref();
    let user_id = create_test_user(db, "test@example.com", "password").await;
    let _admin_id = create_test_admin(db, "admin@example.com", "adminpass").await;
    let api_token = get_api_token(&server).await;
    let repo_id = create_repo_api(&server.base_url, &api_token, "csrf-test-repo").await;

    let ui_client = ui_login(&server).await;

    let libs_html = ui_client
        .get(format!("{}/libraries/", server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        libs_html.contains(r#"name="csrf_token" value=""#),
        "libraries page should have csrf_token in forms"
    );
    assert!(
        libs_html.contains(r#"<input type="hidden" name="csrf_token" value=""#),
        "libraries create form should have csrf_token hidden input"
    );

    let browser_html = ui_client
        .get(format!("{}/libraries/{}/files", server.base_url, repo_id))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let delete_form_has_csrf =
        browser_html.contains(r#"<input type="hidden" name="csrf_token" value=""#);
    assert!(
        delete_form_has_csrf,
        "file browser page should have csrf_token in delete/rename forms"
    );

    let trash_resp = ui_client
        .get(format!("{}/trash/", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(trash_resp.status(), 200, "trash page should render");

    for path in ["/settings/", "/settings/profile/", "/settings/security/"] {
        let html = ui_client
            .get(format!("{}{}", server.base_url, path))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let count = html.matches(r#"csrf_token"#).count();
        assert!(
            count >= 1,
            "{path} should embed at least one csrf_token, found {count}"
        );
    }
    let profile_html = ui_client
        .get(format!("{}/settings/profile/", server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let csrf_count = profile_html.matches(r#"csrf_token"#).count();
    assert!(
        csrf_count >= 3,
        "the profile page should have csrf_token in its avatar, display-name and language forms, found {csrf_count}"
    );

    use sea_orm::ActiveModelTrait;
    use sea_orm::Set;
    let _ = infra::entity::user_2fa::ActiveModel {
        user_id: Set(user_id),
        totp_secret: Set("JBSWY3DPEHPK3PXP".to_string()),
        enabled: Set(false),
        last_used_step: sea_orm::NotSet,
        pending_since: sea_orm::NotSet,
    }
    .insert(db)
    .await
    .expect("insert user_2fa record");

    let tfa_html = ui_client
        .get(format!("{}/settings/two-factor/", server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        tfa_html.contains(r#"name="csrf_token""#),
        "2FA page should include csrf_token in the verify form"
    );
    assert!(
        tfa_html.matches(r#"name="csrf_token""#).count() >= 1,
        "2FA verify form should include csrf_token"
    );
}

/// Shares page includes csrf_token in the delete form when shares exist.
#[tokio::test]
async fn test_shares_page_includes_csrf_token() {
    let server = TestServer::start().await;
    create_test_user(server.db.as_ref(), "test@example.com", "password").await;

    let api_token = get_api_token(&server).await;
    let repo_id = create_repo_api(&server.base_url, &api_token, "share-test").await;

    let share_resp = reqwest::Client::new()
        .post(format!("{}/api/v2.1/share-links/", server.base_url))
        .header("Authorization", format!("Token {}", api_token))
        .json(&serde_json::json!({
            "repo_id": repo_id,
            "path": "/",
        }))
        .send()
        .await
        .unwrap();
    assert!(
        share_resp.status().is_success(),
        "create share should succeed"
    );

    let ui_client = ui_login(&server).await;

    let shares_html = ui_client
        .get(format!("{}/shares/", server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        shares_html.contains(r#"name="csrf_token" value=""#),
        "shares page should have csrf_token in the delete form"
    );
}

/// Invitations page includes csrf_token in generate and delete forms (admin only).
#[tokio::test]
async fn test_invitations_page_includes_csrf_tokens() {
    let server = TestServer::start().await;
    create_test_admin(server.db.as_ref(), "test@example.com", "password").await;

    let ui_client = ui_login(&server).await;

    let inv_html = ui_client
        .get(format!("{}/settings/invitations/", server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        inv_html.contains(r#"name="csrf_token" value=""#),
        "invitations page should have csrf_token in generate form"
    );
}

/// Extract the csrf_token from the sysadmin users page HTML.
async fn sysadmin_csrf_token(client: &reqwest::Client, base_url: &str) -> String {
    let html = client
        .get(format!("{}/sysadmin/users/", base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    html.split(r#"name="csrf_token" value=""#)
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("sysadmin page should embed a csrf_token")
        .to_string()
}

/// Creating a user via the sysadmin form without a csrf_token must be rejected
/// (the token is mandatory, not optional).
#[tokio::test]
async fn test_sysadmin_create_user_requires_csrf() {
    let server = TestServer::start().await;
    create_test_admin(server.db.as_ref(), "test@example.com", "password").await;
    let client = ui_login(&server).await;

    let resp = client
        .post(format!("{}/sysadmin/users/create/", server.base_url))
        .form(&[("email", "victim@test.com"), ("password", "password123")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400, "missing csrf_token must be rejected");

    let resp = client
        .post(format!("{}/sysadmin/users/create/", server.base_url))
        .form(&[
            ("email", "victim@test.com"),
            ("password", "password123"),
            ("csrf_token", "wrong-token"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400, "invalid csrf_token must be rejected");

    let token = sysadmin_csrf_token(&client, &server.base_url).await;
    let resp = client
        .post(format!("{}/sysadmin/users/create/", server.base_url))
        .form(&[
            ("email", "victim@test.com"),
            ("password", "password123"),
            ("csrf_token", &token),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "valid csrf_token should succeed");
}

/// Updating a user via the sysadmin form requires a csrf_token.
#[tokio::test]
async fn test_sysadmin_update_user_requires_csrf() {
    let server = TestServer::start().await;
    create_test_admin(server.db.as_ref(), "test@example.com", "password").await;
    let target_id = create_test_user(server.db.as_ref(), "target@test.com", "password").await;
    let client = ui_login(&server).await;

    let resp = client
        .post(format!(
            "{}/sysadmin/users/{}/update/",
            server.base_url, target_id
        ))
        .form(&[("is_active", "on")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400, "missing csrf_token must be rejected");

    let token = sysadmin_csrf_token(&client, &server.base_url).await;
    let resp = client
        .post(format!(
            "{}/sysadmin/users/{}/update/",
            server.base_url, target_id
        ))
        .form(&[("is_active", "on"), ("csrf_token", &token)])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "valid csrf_token should succeed");
}

/// Deleting a user via the sysadmin form requires a csrf_token.
#[tokio::test]
async fn test_sysadmin_delete_user_requires_csrf() {
    let server = TestServer::start().await;
    create_test_admin(server.db.as_ref(), "test@example.com", "password").await;
    let doomed_id = create_test_user(server.db.as_ref(), "doomed@test.com", "password").await;
    let client = ui_login(&server).await;

    let resp = client
        .post(format!(
            "{}/sysadmin/users/{}/delete/",
            server.base_url, doomed_id
        ))
        .form(&[("ignore", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400, "missing csrf_token must be rejected");

    let token = sysadmin_csrf_token(&client, &server.base_url).await;
    let resp = client
        .post(format!(
            "{}/sysadmin/users/{}/delete/",
            server.base_url, doomed_id
        ))
        .form(&[("csrf_token", &token)])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "valid csrf_token should succeed");

    use infra::entity::user;
    use sea_orm::EntityTrait;
    let gone = user::Entity::find_by_id(doomed_id)
        .one(server.db.as_ref())
        .await
        .unwrap();
    assert!(gone.is_none(), "deleted user should no longer exist");
}

async fn settings_csrf_token(client: &reqwest::Client, base_url: &str) -> String {
    let html = client
        .get(format!("{}/settings/", base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    html.split(r#"name="csrf_token" value=""#)
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("settings page should embed a csrf_token")
        .to_string()
}

#[tokio::test]
async fn test_settings_unlink_device_requires_csrf() {
    let server = TestServer::start().await;
    create_test_user(server.db.as_ref(), "test@example.com", "password").await;
    let client = ui_login(&server).await;

    let resp = client
        .post(format!("{}/settings/credentials/unlink/", server.base_url))
        .form(&[("platform", "linux"), ("device_id", "some-client-id")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400, "missing csrf_token must be rejected");

    let token = settings_csrf_token(&client, &server.base_url).await;
    let resp = client
        .post(format!("{}/settings/credentials/unlink/", server.base_url))
        .form(&[
            ("platform", "linux"),
            ("device_id", "some-client-id"),
            ("csrf_token", &token),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "valid csrf_token should succeed");
}

/// Disabling 2FA without a csrf_token must be rejected.
#[tokio::test]
async fn test_two_factor_disable_requires_csrf() {
    let server = TestServer::start().await;
    create_test_user(server.db.as_ref(), "test@example.com", "password").await;
    let client = ui_login(&server).await;

    let resp = client
        .post(format!("{}/settings/two-factor/disable/", server.base_url))
        .form(&[("password", "password")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400, "missing csrf_token must be rejected");

    let resp = client
        .post(format!("{}/settings/two-factor/disable/", server.base_url))
        .form(&[("password", "password"), ("csrf_token", "wrong-token")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400, "invalid csrf_token must be rejected");

    // Valid token + wrong password → 200 (page re-rendered with error, not a
    // CSRF rejection — proving the CSRF check passed).
    let token = settings_csrf_token(&client, &server.base_url).await;
    let resp = client
        .post(format!("{}/settings/two-factor/disable/", server.base_url))
        .form(&[("password", "wrong-password"), ("csrf_token", &token)])
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "valid csrf_token should pass the CSRF check (wrong password renders the page)"
    );
}

async fn mint_client_login_token(base_url: &str, api_token: &str) -> String {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base_url}/api2/client-login/"))
        .bearer_auth(api_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "client-login token request failed");
    resp.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string()
}

/// A navigation to `/client-login/` must never silently sign the browser in.
/// Opening a link proves nothing about who owns the browser: an attacker could
/// mint a token for their own account and have a victim's browser switch to it
/// (with a referrer-suppressed link), so the victim's subsequent uploads would
/// land in the attacker's account. Every GET renders the confirmation page and
/// the POST — which carries an `Origin` the attacker cannot suppress — is what
/// performs the login.
#[tokio::test]
async fn client_login_cross_site_navigation_is_not_silent() {
    let f = common::TestFixture::new().await;
    let base_url = f.server.base_url.clone();
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let token = mint_client_login_token(&base_url, &f.api_token).await;

    // A cross-site top-level navigation, with the referrer suppressed exactly
    // like an attacker page would.
    let resp = client
        .get(format!("{}/client-login/?token={}", base_url, token))
        .header("sec-fetch-site", "cross-site")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "the confirmation page is rendered");
    let cookies: Vec<String> = resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect();
    assert!(
        !cookies.iter().any(|c| c.starts_with("seahub-session=")),
        "a cross-site navigation must not receive a session: {cookies:?}"
    );

    // `Sec-Fetch-Site: cross-site` is honoured even with no Origin/Referer at
    // all (the referrer-suppressed case).
    let resp = client
        .get(format!("{}/client-login/?token={}", base_url, token))
        .header("sec-fetch-site", "cross-site")
        .header("referer", "")
        .send()
        .await
        .unwrap();
    assert!(
        !resp
            .headers()
            .get_all("set-cookie")
            .iter()
            .any(|v| v.to_str().unwrap().starts_with("seahub-session=")),
        "a referrer-suppressed cross-site navigation must not receive a session"
    );

    // The token survived (the confirmation page does not consume it), but a
    // cross-site *form* POST is rejected because browsers always send `Origin`
    // on cross-site POSTs and it cannot be suppressed.
    let resp = client
        .post(format!("{}/client-login/", base_url))
        .header("origin", "https://evil.example")
        .form(&[("token", &token)])
        .send()
        .await
        .unwrap();
    assert!(
        !resp
            .headers()
            .get_all("set-cookie")
            .iter()
            .any(|v| v.to_str().unwrap().starts_with("seahub-session=")),
        "a cross-site confirmation POST must not receive a session"
    );

    // A browser-initiated navigation (`Sec-Fetch-Site: none`, e.g. the desktop
    // client opening the URL) gets **the same confirmation page**: the header
    // says nothing about who owns the browser, and "none" is also what a link
    // from chat, mail or a PDF produces. There is no silent-login compatibility
    // path left.
    let resp = client
        .get(format!("{}/client-login/?token={}", base_url, token))
        .header("sec-fetch-site", "none")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "the confirmation page is rendered");
    let cookies: Vec<String> = resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect();
    assert!(
        !cookies.iter().any(|c| c.starts_with("seahub-session=")),
        "a browser-initiated navigation must not receive a session: {cookies:?}"
    );

    // The confirmation POST still signs the browser in when it carries the
    // site's own Origin.
    let resp = client
        .post(format!("{}/client-login/", base_url))
        .header("origin", base_url.as_str())
        .form(&[("token", token.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "the same-origin POST logs in");
    let cookies: Vec<String> = resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect();
    assert!(
        cookies.iter().any(|c| c.starts_with("seahub-session=")),
        "the confirmation POST must issue the session: {cookies:?}"
    );
    assert!(
        cookies.iter().any(|c| c.starts_with("sfcsrftoken=")),
        "the CSRF cookie must be issued alongside the session"
    );
}

#[tokio::test]
async fn client_login_confirmation_post_from_site_logs_in() {
    let f = common::TestFixture::new().await;
    let base_url = f.server.base_url.clone();
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let token = mint_client_login_token(&base_url, &f.api_token).await;

    let resp = client
        .post(format!("{}/client-login/", base_url))
        .header("origin", base_url.as_str())
        .header("sec-fetch-site", "same-origin")
        .form(&[("token", &token), ("next", &"/libraries/".to_string())])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302);
    assert_eq!(
        resp.headers().get("location").unwrap().to_str().unwrap(),
        "/libraries/"
    );
    assert!(
        resp.headers()
            .get_all("set-cookie")
            .iter()
            .any(|v| v.to_str().unwrap().starts_with("seahub-session=")),
        "a same-site confirmation must issue the session"
    );
}

/// An attacker must not be able to point the post-login redirect off-site.
#[tokio::test]
async fn client_login_next_is_restricted_to_safe_paths() {
    let f = common::TestFixture::new().await;
    let base_url = f.server.base_url.clone();
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let token = mint_client_login_token(&base_url, &f.api_token).await;

    // The GET drops an unsafe `next` from the form it renders; the POST is the
    // path that actually redirects, so it has to reject it again on its own.
    let page = client
        .get(format!(
            "{}/client-login/?token={}&next=https://evil.example/",
            base_url, token
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200, "the confirmation page renders");
    let body = page.text().await.unwrap();
    assert!(
        !body.contains("https://evil.example/"),
        "the confirmation form must not carry an off-site next: {body}"
    );

    let resp = client
        .post(format!("{}/client-login/", base_url))
        .header("origin", base_url.as_str())
        .form(&[("token", token.as_str()), ("next", "https://evil.example/")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302);
    assert_eq!(
        resp.headers().get("location").unwrap().to_str().unwrap(),
        "/libraries/",
        "an off-site `next` must fall back to the library list"
    );
}

/// Logout is a state change served on `GET`, so a cross-site `<img
/// src="/accounts/logout/">` used to be able to force it. The request is now
/// refused (with a harmless redirect) while same-site logouts keep working.
#[tokio::test]
async fn logout_is_not_triggerable_cross_site() {
    let f = common::TestFixture::new().await;
    let base_url = f.server.base_url.clone();
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let resp = client
        .post(format!("{base_url}/accounts/login/"))
        .form(&[("email", "test@example.com"), ("password", "password")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "login should succeed");
    let session_cookie = resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .find_map(|v| {
            let value = v.to_str().unwrap();
            value
                .starts_with("seahub-session=")
                .then(|| value.split(';').next().unwrap().to_string())
        })
        .expect("session cookie");

    let clears_session = |resp: &reqwest::Response| {
        resp.headers().get_all("set-cookie").iter().any(|v| {
            let value = v.to_str().unwrap();
            value.starts_with("seahub-session=;")
        })
    };

    let resp = client
        .get(format!("{base_url}/accounts/logout/"))
        .header("sec-fetch-site", "cross-site")
        .header("Cookie", &session_cookie)
        .send()
        .await
        .unwrap();
    assert!(
        !clears_session(&resp),
        "a cross-site navigation must not be able to force a logout"
    );

    let resp = client
        .get(format!("{base_url}/libraries/"))
        .header("Cookie", &session_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "the session must survive");

    let resp = client
        .get(format!("{base_url}/accounts/logout/"))
        .header("sec-fetch-site", "same-origin")
        .header("Cookie", &session_cookie)
        .send()
        .await
        .unwrap();
    assert!(
        clears_session(&resp),
        "a same-origin logout must clear the session"
    );
}

/// Authenticated pages contain CSRF tokens, file names and (at 2FA setup) the
/// TOTP secret. They must not be stored by a browser or a shared cache.
#[tokio::test]
async fn authenticated_pages_are_not_cacheable() {
    let server = TestServer::start().await;
    create_test_user(server.db.as_ref(), "test@example.com", "password").await;
    let client = ui_login(&server).await;

    let resp = client
        .get(format!("{}/settings/", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "settings page");
    assert_eq!(
        resp.headers().get("cache-control").unwrap(),
        "no-store",
        "authenticated HTML must not be cached"
    );
    assert_eq!(resp.headers().get("pragma").unwrap(), "no-cache");
}

/// The confirmation page must name the account the token signs in as: with a
/// blind "continue" button a victim cannot tell that the link switches their
/// browser to somebody else's account.
#[tokio::test]
async fn client_login_confirmation_names_the_account() {
    let f = common::TestFixture::new().await;
    let base_url = f.server.base_url.clone();
    let token = mint_client_login_token(&base_url, &f.api_token).await;

    let resp = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(format!("{base_url}/client-login/?token={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();
    assert!(
        body.contains(&f.email),
        "the confirmation page must show the target account {}: {body}",
        f.email
    );
}
