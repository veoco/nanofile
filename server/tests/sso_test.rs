use crate::common;

use common::{TestFixture, TestServer};
use infra::settings::Section;
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};

fn setting_form(pairs: &[(&str, &str)]) -> server::settings::SettingsForm {
    server::settings::SettingsForm {
        values: pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
        secrets: Default::default(),
    }
}

async fn set_sso_enabled(server: &TestServer, enabled: bool) {
    server
        .state
        .settings
        .save(
            Section::Security,
            &setting_form(&[("server.sso_enabled", if enabled { "true" } else { "false" })]),
            None,
        )
        .await
        .expect("save server.sso_enabled");
    assert_eq!(server.state.config().server.sso_enabled, enabled);
}

#[tokio::test]
async fn test_client_login_returns_token() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .post_form("/api2/client-login/", Some(&f.api_token), &[])
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(!body["token"].as_str().unwrap_or("").is_empty());
}

#[tokio::test]
async fn test_client_login_unauthorized() {
    let server = common::TestServer::start().await;
    let client = server.client();
    let resp = client.post_form("/api2/client-login/", None, &[]).await;
    assert_eq!(resp.status(), 401);
}

/// D-14: `server.sso_enabled=false` is a kill switch for the whole local-browser
/// SSO flow: creation, polling, the entry page and completion all refuse. The
/// separate `/client-login/` "view on website" handoff is not part of it.
#[tokio::test]
async fn sso_disabled_blocks_the_whole_flow_but_not_client_login() {
    let server = TestServer::start_with_sso_enabled(false).await;
    let client = server.client();
    let user_id =
        common::create_test_user(server.db.as_ref(), "test@example.com", "password123").await;

    let created = client.post_form("/api2/client-sso-link/", None, &[]).await;
    assert_eq!(
        created.status(),
        403,
        "link creation must be refused when SSO is disabled"
    );
    let polled = client
        .get(
            "/api2/client-sso-link/00000000-0000-0000-0000-000000000000/",
            None,
        )
        .await;
    assert_eq!(
        polled.status(),
        403,
        "polling must be refused when SSO is disabled"
    );
    let entry = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(format!(
            "{}/client-sso/00000000-0000-0000-0000-000000000000/",
            server.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(entry.status(), 400, "the browser entry page must error");
    assert!(
        entry
            .text()
            .await
            .unwrap()
            .contains("Feature is not enabled."),
        "the entry page must say the feature is disabled"
    );

    // `client-login` is a different flow and keeps working.
    let login = client.login("test@example.com", "password123").await;
    assert_eq!(login.status(), 200, "API login must still work");
    let api_token = login.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let handoff = client
        .post_form("/api2/client-login/", Some(&api_token), &[])
        .await;
    assert_eq!(
        handoff.status(),
        200,
        "/client-login/ must not be governed by server.sso_enabled"
    );
    let handoff_token = handoff.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let confirm = client
        .get(&format!("/client-login/?token={handoff_token}"), None)
        .await;
    assert_eq!(
        confirm.status(),
        200,
        "the client-login confirmation page must render"
    );
    assert!(confirm.text().await.unwrap().contains("test@example.com"));
    assert!(
        infra::entity::api_token::Entity::find()
            .filter(infra::entity::api_token::Column::UserId.eq(user_id))
            .count(server.db.as_ref())
            .await
            .unwrap()
            >= 1,
        "sanity: the API login token exists"
    );
}

/// D-14: turning SSO off while a link is already visited must stop polling,
/// completion (GET and POST) and creation; turning it back on restores the
/// flow and the still-open link can complete.
#[tokio::test]
async fn disabling_sso_at_runtime_blocks_an_already_visited_link_and_re_enabling_restores_it() {
    let server = TestServer::start().await;
    common::create_test_user(server.db.as_ref(), "test@example.com", "password123").await;
    let client = server.client();
    let token = create_sso_link_token(&client).await;

    // First visit marks the link accessed (starts the completion window).
    let no_redirect = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let first_visit = no_redirect
        .get(format!("{}/client-sso/{token}/", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(first_visit.status(), 302, "first visit must redirect");

    let browser = common::web::ui_login(&server, "test@example.com", "password123").await;
    let (_, settings_html) = common::web::page(&server, &browser, "/settings/").await;
    let csrf = common::web::csrf_of(&settings_html);

    set_sso_enabled(&server, false).await;

    let created = client.post_form("/api2/client-sso-link/", None, &[]).await;
    assert_eq!(created.status(), 403, "creation must stop when disabled");
    let polled = client
        .get(&format!("/api2/client-sso-link/{token}/"), None)
        .await;
    assert_eq!(
        polled.status(),
        403,
        "polling must stop even for an already-visited link"
    );
    let entry = no_redirect
        .get(format!("{}/client-sso/{token}/", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(entry.status(), 400, "entry page must error when disabled");
    assert!(
        entry
            .text()
            .await
            .unwrap()
            .contains("Feature is not enabled."),
        "entry page must report the disabled feature"
    );

    let complete_page = browser
        .get(format!("{}/client-sso/{token}/complete/", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(complete_page.status(), 400, "complete page must refuse");
    assert!(
        complete_page
            .text()
            .await
            .unwrap()
            .contains("Feature is not enabled."),
        "complete page must report the disabled feature"
    );
    let complete_post = browser
        .post(format!("{}/client-sso/{token}/complete/", server.base_url))
        .form(&[("csrf_token", csrf.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(complete_post.status(), 400, "complete POST must refuse");
    assert!(
        complete_post
            .text()
            .await
            .unwrap()
            .contains("Feature is not enabled."),
        "complete POST must report the disabled feature"
    );
    let polled = client
        .get(&format!("/api2/client-sso-link/{token}/"), None)
        .await;
    assert_eq!(
        polled.status(),
        403,
        "a refused completion must not make the poll succeed"
    );

    // Re-enabling restores the flow; the link opened before the switch is still
    // inside its 300-second window and can now complete.
    set_sso_enabled(&server, true).await;
    let created = client.post_form("/api2/client-sso-link/", None, &[]).await;
    assert_eq!(
        created.status(),
        200,
        "creation must resume when re-enabled"
    );
    let complete_post = browser
        .post(format!("{}/client-sso/{token}/complete/", server.base_url))
        .form(&[("csrf_token", csrf.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(
        complete_post.status(),
        200,
        "the still-valid link must complete after re-enabling"
    );
    let success = client
        .get(&format!("/api2/client-sso-link/{token}/"), None)
        .await;
    assert_eq!(success.status(), 200, "poll must succeed after re-enabling");
    let body: serde_json::Value = success.json().await.unwrap();
    assert_eq!(body["status"], "success");
    assert!(body["apiToken"].as_str().is_some_and(|t| !t.is_empty()));
}

/// B.7.2 — POST /api2/client-sso-link/ (official protocol: anonymous, no body).
/// seadroid posts with no auth and no params; the response must be the full
/// browser link (no raw token field).
#[tokio::test]
async fn test_client_sso_link_anonymous() {
    let server = common::TestServer::start().await;
    let client = server.client();

    let resp = client.post_form("/api2/client-sso-link/", None, &[]).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let link = body["link"].as_str().unwrap();
    assert!(
        link.starts_with("http"),
        "link must be an absolute URL: {link}"
    );
    assert!(
        link.contains("/client-sso/"),
        "link must point at /client-sso/: {link}"
    );
    assert!(
        body.get("token").is_none(),
        "response must not leak the token"
    );
}

/// Desktop clients pass `shib_*` device params on the query string.
#[tokio::test]
async fn test_client_sso_link_with_shib_params() {
    let server = common::TestServer::start().await;
    let client = server.client();

    let url = "/api2/client-sso-link/?shib_platform=linux&shib_device_id=dev-1&\
               shib_device_name=pc-1&shib_client_version=9.0.0";
    let resp = client.post_form(url, None, &[]).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["link"].as_str().unwrap().contains("/client-sso/"));
}

/// Security: a forged Host header must not leak into the SSO link (which the
/// client browser opens — a forged host would steal the SSO token).
#[tokio::test]
async fn test_client_sso_link_ignores_host_header() {
    let server = common::TestServer::start().await;
    let raw = reqwest::Client::builder().no_proxy().build().unwrap();

    let resp = raw
        .post(format!("{}/api2/client-sso-link/", server.base_url))
        .header("Host", "evil.com")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let link = body["link"].as_str().unwrap();
    assert!(
        !link.contains("evil.com"),
        "link must not use the forged Host header: {link}"
    );
    assert!(
        link.starts_with(&server.base_url),
        "link should derive from the configured site_url: {link}"
    );
}

#[tokio::test]
async fn test_client_sso_link_poll_waiting() {
    let server = common::TestServer::start().await;
    let client = server.client();

    let token = create_sso_link_token(&client).await;

    let resp = client
        .get(&format!("/api2/client-sso-link/{}/", token), None)
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "waiting");
}

#[tokio::test]
async fn test_client_sso_link_poll_unknown_token() {
    let server = common::TestServer::start().await;
    let client = server.client();

    let resp = client
        .get("/api2/client-sso-link/unknown-token-00000000000000/", None)
        .await;
    assert_eq!(resp.status(), 404);
}

/// Full happy path: create link → browser opens it (marks accessed, bounces to
/// login) → web login → confirm page → POST complete → client polls a success
/// with a camelCase `apiToken`.
#[tokio::test]
async fn test_client_sso_full_flow() {
    let server = common::TestServer::start().await;
    let client = server.client();
    let ui = server.client_ui(); // cookie-tracking browser session

    common::create_test_user(server.db.as_ref(), "test@example.com", "password123").await;

    let token = create_sso_link_token(&client).await;

    let no_redirect = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let link = format!("{}/client-sso/{}/", server.base_url, token);
    let resp = no_redirect.get(&link).send().await.unwrap();
    assert_eq!(resp.status(), 302);
    let location = resp
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(location.starts_with("/accounts/login/?next="));
    let encoded = location.strip_prefix("/accounts/login/?next=").unwrap();
    let decoded = percent_encoding::percent_decode_str(encoded)
        .decode_utf8()
        .unwrap();
    assert_eq!(
        decoded.as_ref(),
        format!("/client-sso/{}/complete/", token),
        "login next should point at the complete page: {location}"
    );

    let resp = ui
        .post_ui_form(
            "/accounts/login/",
            &[("email", "test@example.com"), ("password", "password123")],
        )
        .await;
    assert!(resp.status().is_success(), "web login should succeed");

    let complete_url = format!("/client-sso/{}/complete/", token);
    let resp = ui.get_ui(&complete_url).await;
    assert_eq!(
        resp.status(),
        200,
        "confirm page requires an active session"
    );
    let html = resp.text().await.unwrap();
    // Rendered on the shared auth shell: the client-login copy is the page
    // title, and the warning is its own strip.
    assert!(html.contains("Log in to the desktop client"));
    assert!(html.contains("Continuing signs this browser in as the account"));
    let csrf = extract_form_csrf(&html);
    assert!(!csrf.is_empty(), "confirm page should embed a CSRF token");

    let resp = ui
        .post_ui_form(&complete_url, &[("csrf_token", csrf.as_str())])
        .await;
    assert_eq!(resp.status(), 200, "completion page should render");

    let resp = client
        .get(&format!("/api2/client-sso-link/{}/", token), None)
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "success");
    assert_eq!(body["username"], "test@example.com");
    let api_token = body["apiToken"].as_str().unwrap().to_string();
    assert_eq!(api_token.len(), 40);

    let resp = client.ping(&api_token).await;
    assert_eq!(resp.status(), 200);
}

/// The browser link can only be opened once.
#[tokio::test]
async fn test_client_sso_link_already_visited() {
    let server = common::TestServer::start().await;
    let client = server.client();

    let token = create_sso_link_token(&client).await;
    let link = format!("{}/client-sso/{}/", server.base_url, token);

    let no_redirect = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    let resp = no_redirect.get(&link).send().await.unwrap();
    assert_eq!(resp.status(), 302, "first visit should bounce to login");

    let resp = no_redirect.get(&link).send().await.unwrap();
    assert_eq!(resp.status(), 400, "second visit should error");
    let html = resp.text().await.unwrap();
    assert!(html.contains("already been visited"));
}

/// A completed token whose `accessed_at` fell out of the 300s window reports
/// `{"status":"error"}` on poll (matches seahub's timeout handling).
#[tokio::test]
async fn test_client_sso_poll_expired() {
    let server = common::TestServer::start().await;
    let client = server.client();

    let token = create_sso_link_token(&client).await;
    let now = chrono::Utc::now().timestamp();

    // Simulate: the link was accessed but the completion window elapsed before
    // the browser confirmed. The poll must report "error", not success.
    server
        .repos
        .sso_login_token
        .mark_accessed(&token, now - 400)
        .await
        .unwrap();
    server
        .repos
        .sso_login_token
        .complete(
            &token,
            "test@example.com",
            "0123456789012345678901234567890123456789",
        )
        .await
        .unwrap();

    let resp = client
        .get(&format!("/api2/client-sso-link/{}/", token), None)
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "error");
}

/// The complete page requires a web session.
#[tokio::test]
async fn test_client_sso_complete_requires_login() {
    let server = common::TestServer::start().await;
    let client = server.client();

    let token = create_sso_link_token(&client).await;

    let no_redirect = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let resp = no_redirect
        .get(format!(
            "{}/client-sso/{}/complete/",
            server.base_url, token
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 303);
    let location = resp.headers().get("location").unwrap().to_str().unwrap();
    assert_eq!(location, "/accounts/login/");
}

/// The complete POST requires a valid CSRF token.
#[tokio::test]
async fn test_client_sso_complete_csrf_required() {
    let server = common::TestServer::start().await;
    let ui = server.client_ui();

    common::create_test_user(server.db.as_ref(), "test@example.com", "password123").await;
    let client = server.client();
    let token = create_sso_link_token(&client).await;

    let resp = ui
        .post_ui_form(
            "/accounts/login/",
            &[("email", "test@example.com"), ("password", "password123")],
        )
        .await;
    assert!(resp.status().is_success());
    let no_redirect = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let link = format!("{}/client-sso/{}/", server.base_url, token);
    let _ = no_redirect.get(&link).send().await.unwrap();

    let complete_url = format!("/client-sso/{}/complete/", token);
    let resp = ui.post_ui_form(&complete_url, &[]).await;
    assert_eq!(resp.status(), 400);
}

/// Create a link via the anonymous POST and return the token extracted from
/// the returned link (same last-path-segment extraction seadroid uses).
async fn create_sso_link_token(client: &common::client::TestClient) -> String {
    let resp = client.post_form("/api2/client-sso-link/", None, &[]).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let link = body["link"].as_str().unwrap().to_string();
    link.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap()
        .to_string()
}

/// Extract the `csrf_token` hidden input value from a rendered form page.
fn extract_form_csrf(html: &str) -> String {
    let marker = r#"name="csrf_token" value=""#;
    html.find(marker)
        .and_then(|i| {
            let rest = &html[i + marker.len()..];
            let end = rest.find('"')?;
            Some(rest[..end].to_string())
        })
        .unwrap_or_default()
}

/// B.8.1 — POST /api2/device-wiped/ (official protocol: anonymous + the
/// device's own API token).
#[tokio::test]
async fn test_device_wiped() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .post_form(
            "/api2/auth-token/",
            None,
            &[
                ("username", f.email.as_str()),
                ("password", f.password.as_str()),
                ("platform", "linux"),
                ("device_id", "test-device"),
                ("device_name", "laptop"),
                ("client_version", "9.0.0"),
            ],
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let device_token = body["token"].as_str().unwrap().to_string();

    let resp = f
        .client
        .post_form("/api2/device-wiped/", None, &[("token", &device_token)])
        .await;
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_device_wiped_invalid_token() {
    let server = common::TestServer::start().await;
    let client = server.client();
    let resp = client
        .post_form(
            "/api2/device-wiped/",
            None,
            &[("token", "nonexistent-token-00000000000000000000")],
        )
        .await;
    assert_eq!(resp.status(), 400);

    let resp = client.post_form("/api2/device-wiped/", None, &[]).await;
    assert_eq!(resp.status(), 400);
}

/// B.9.1 — GET /api2/search/?q=&per_page=&page=&search_repo=
/// Searches file/directory names across accessible repos using case-insensitive
/// substring matching.
#[tokio::test]
async fn test_search_returns_results() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "hello.txt", b"hello world")
        .await;
    assert_eq!(resp.status(), 200, "file upload should succeed");

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "readme.md", b"# Readme")
        .await;
    assert_eq!(resp.status(), 200, "file upload should succeed");

    let resp = f
        .client
        .get("/api2/search/?q=hello&per_page=10", Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 1, "should find 1 file matching 'hello'");
    assert_eq!(results[0]["name"], "hello.txt");
    assert_eq!(results[0]["repo_id"], f.repo_id);
    assert_eq!(results[0]["fullpath"], "/hello.txt");
    assert_eq!(results[0]["is_dir"], false);
    assert!(results[0]["last_modified"].as_i64().unwrap() > 0);
    assert!(results[0]["size"].as_i64().unwrap() > 0);
    assert!(!results[0]["oid"].as_str().unwrap().is_empty());
    assert!(!results[0]["repo_name"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn test_search_case_insensitive() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "HELLO.TXT", b"hello")
        .await;
    assert_eq!(resp.status(), 200);

    let resp = f
        .client
        .get("/api2/search/?q=hello", Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let results = body["results"].as_array().unwrap();
    assert_eq!(
        results.len(),
        1,
        "case-insensitive match should find HELLO.TXT"
    );
    assert_eq!(results[0]["name"], "HELLO.TXT");
}

#[tokio::test]
async fn test_search_all_repos() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "hello.txt", b"hello")
        .await;
    assert_eq!(resp.status(), 200);

    let repo2_id = common::create_test_repo(&f.client, &f.api_token, "second-repo").await;
    let resp = f
        .client
        .upload_file(&f.api_token, &repo2_id, "/", "hello.txt", b"hello")
        .await;
    assert_eq!(resp.status(), 200);

    let resp = f
        .client
        .get("/api2/search/?q=hello&per_page=10", Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 2, "should find 'hello' in both repos");
    let repo_ids: Vec<&str> = results
        .iter()
        .map(|r| r["repo_id"].as_str().unwrap())
        .collect();
    assert!(repo_ids.contains(&&f.repo_id[..]));
    assert!(repo_ids.contains(&&repo2_id[..]));
}

#[tokio::test]
async fn test_search_scoped_to_repo() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "hello.txt", b"hello")
        .await;
    assert_eq!(resp.status(), 200);

    let repo2_id = common::create_test_repo(&f.client, &f.api_token, "repo2").await;
    let resp = f
        .client
        .upload_file(&f.api_token, &repo2_id, "/", "world.txt", b"world")
        .await;
    assert_eq!(resp.status(), 200);

    let url = format!("/api2/search/?q=hello&search_repo={}", f.repo_id);
    let resp = f.client.get(&url, Some(&f.api_token)).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 1, "scoped search should find 1 result");
    assert_eq!(results[0]["name"], "hello.txt");
    assert_eq!(results[0]["repo_id"], f.repo_id);

    let url = format!("/api2/search/?q=hello&search_repo={}", repo2_id);
    let resp = f.client.get(&url, Some(&f.api_token)).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let results = body["results"].as_array().unwrap();
    assert!(
        results.is_empty(),
        "scoped search should find nothing in other repo"
    );
}

#[tokio::test]
async fn test_search_pagination() {
    let f = TestFixture::new().await;

    for i in 0..5 {
        let name = format!("alpha-{}.txt", i);
        let resp = f
            .client
            .upload_file(&f.api_token, &f.repo_id, "/", &name, b"data")
            .await;
        assert_eq!(resp.status(), 200);
    }

    let resp = f
        .client
        .get(
            "/api2/search/?q=alpha&per_page=2&page=1",
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["results"].as_array().unwrap().len(),
        2,
        "page 1 should have 2 results"
    );
    assert_eq!(body["total"], 5, "total should be 5");
    assert_eq!(body["has_more"], true, "page 1 should have more");

    let resp = f
        .client
        .get(
            "/api2/search/?q=alpha&per_page=2&page=2",
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["results"].as_array().unwrap().len(),
        2,
        "page 2 should have 2 results"
    );
    assert_eq!(body["has_more"], true, "page 2 should have more");

    let resp = f
        .client
        .get(
            "/api2/search/?q=alpha&per_page=2&page=3",
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["results"].as_array().unwrap().len(),
        1,
        "page 3 should have 1 result"
    );
    assert_eq!(body["has_more"], false, "page 3 should not have more");

    let resp = f
        .client
        .get(
            "/api2/search/?q=alpha&per_page=2&page=4",
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(
        body["results"].as_array().unwrap().is_empty(),
        "beyond last page should be empty"
    );
    assert_eq!(body["has_more"], false);
}

#[tokio::test]
async fn test_search_directories() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .create_dir(&f.api_token, &f.repo_id, "/mydir")
        .await;
    assert_eq!(resp.status(), 201, "create dir should succeed");

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/mydir", "inner.txt", b"data")
        .await;
    assert_eq!(resp.status(), 200, "file upload into subdir should succeed");

    let resp = f
        .client
        .get("/api2/search/?q=mydir", Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let results = body["results"].as_array().unwrap();
    let dirs: Vec<&serde_json::Value> = results.iter().filter(|r| r["is_dir"] == true).collect();
    assert_eq!(dirs.len(), 1, "should find 1 directory matching 'mydir'");
    assert_eq!(dirs[0]["name"], "mydir");
    assert_eq!(dirs[0]["fullpath"], "/mydir");

    let resp = f
        .client
        .get("/api2/search/?q=inner", Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let all_results = body["results"].as_array().unwrap();
    assert!(
        all_results.iter().any(|r| r["name"] == "inner.txt"),
        "should find inner.txt"
    );
}

#[tokio::test]
async fn test_search_no_keyword() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .get("/api2/search/?q=&per_page=10", Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["results"].as_array().unwrap().is_empty());
    assert_eq!(body["total"], 0);

    let resp = f
        .client
        .get("/api2/search/?per_page=10", Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["results"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_search_no_matches() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "hello.txt", b"hello")
        .await;
    assert_eq!(resp.status(), 200);

    let resp = f
        .client
        .get("/api2/search/?q=zzzzz_not_found", Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["results"].as_array().unwrap().is_empty());
    assert_eq!(body["total"], 0);
    assert_eq!(body["has_more"], false);
}

#[tokio::test]
async fn test_search_unauthorized() {
    let server = common::TestServer::start().await;
    let client = server.client();
    let resp = client.get("/api2/search/?q=test", None).await;
    assert_eq!(resp.status(), 401);
}

/// The API token minted for an SSO login is a live bearer credential that the
/// polling client must receive verbatim, so it cannot be hashed — it is
/// encrypted at rest instead. A database copy must not hand out usable tokens.
#[tokio::test]
async fn test_sso_api_token_is_encrypted_at_rest() {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

    let f = TestFixture::new().await;
    let token = "sso-encryption-test-token";
    let api_token = "plaintext-api-token-abcdef";

    f.server
        .repos
        .sso_login_token
        .create_sso_token(
            server::repository::sso_login_token::CreateSsoLoginTokenParams {
                token: token.to_string(),
                platform: None,
                device_id: None,
                device_name: None,
                client_version: None,
                status: "waiting".to_string(),
                username: None,
                api_token: None,
                created_at: chrono::Utc::now().timestamp(),
                expires_at: Some(chrono::Utc::now().timestamp() + 3600),
            },
        )
        .await
        .unwrap();
    f.server
        .repos
        .sso_login_token
        .complete(token, "user@example.com", api_token)
        .await
        .unwrap();

    let raw = infra::entity::sso_login_token::Entity::find()
        .filter(
            infra::entity::sso_login_token::Column::Token
                .eq(server::service::auth::token::hash_token(token)),
        )
        .one(f.server.db.as_ref())
        .await
        .unwrap()
        .expect("row exists");
    let stored = raw.api_token.expect("api token stored");
    assert_ne!(
        stored, api_token,
        "api token must not be stored in plaintext"
    );
    assert!(
        stored.starts_with("enc1:"),
        "expected ciphertext marker, got {stored}"
    );

    let record = f
        .server
        .repos
        .sso_login_token
        .find_by_token(token)
        .await
        .unwrap()
        .expect("row exists");
    assert_eq!(record.api_token.as_deref(), Some(api_token));
}
