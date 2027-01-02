//! AUD-SEC-05: credential-minting responses carry `Cache-Control: no-store`.
//!
//! These responses carry long-lived bearer credentials, or links that embed a
//! one-time token, but their requests are anonymous — so the authenticated-API
//! cache rule never sees them, and `/seafhttp/` is outside `/api/`. Each minting
//! path is pinned explicitly, including its failure answers.

use crate::common;

use common::TestFixture;

fn assert_no_store(resp: &reqwest::Response, what: &str) {
    assert_eq!(
        resp.headers()
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("no-store"),
        "{what} must be Cache-Control: no-store"
    );
    assert_eq!(
        resp.headers()
            .get("pragma")
            .and_then(|value| value.to_str().ok()),
        Some("no-cache"),
        "{what} must be Pragma: no-cache"
    );
}

#[tokio::test]
async fn auth_token_responses_are_no_store() {
    let f = TestFixture::new().await;

    let ok = f.client.login(&f.email, &f.password).await;
    assert_eq!(ok.status(), 200, "login failed");
    assert_no_store(&ok, "successful /api2/auth-token/");

    let bad = f.client.login(&f.email, "wrong-password").await;
    assert!(
        bad.status().is_client_error(),
        "a wrong password must be rejected, got {}",
        bad.status()
    );
    assert_no_store(&bad, "failed /api2/auth-token/");
}

#[tokio::test]
async fn sso_link_and_poll_responses_are_no_store() {
    let f = TestFixture::new().await;

    let created = f
        .client
        .post_form("/api2/client-sso-link/", None, &[])
        .await;
    assert_eq!(created.status(), 200, "creating an SSO link failed");
    assert_no_store(&created, "SSO link creation");
    let body: serde_json::Value = created.json().await.unwrap();
    let link = body["link"].as_str().expect("link");
    let token = link
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .expect("token in link")
        .to_string();

    let waiting = f
        .client
        .get(&format!("/api2/client-sso-link/{token}/"), None)
        .await;
    assert_eq!(waiting.status(), 200, "poll failed");
    assert_no_store(&waiting, "SSO poll while waiting");

    // Drive the link to success so the response that actually carries the
    // 180-day apiToken is covered too.
    let svc = f.server.state.sso_service();
    svc.mark_accessed(&token).await.expect("mark accessed");
    svc.complete_sso_link(&token, &f.email)
        .await
        .expect("complete SSO link");
    let success = f
        .client
        .get(&format!("/api2/client-sso-link/{token}/"), None)
        .await;
    assert_eq!(success.status(), 200, "poll success failed");
    assert_no_store(&success, "SSO poll success");
    let body: serde_json::Value = success.json().await.unwrap();
    assert_eq!(body["status"], "success");
    assert!(
        body["apiToken"].as_str().is_some_and(|t| !t.is_empty()),
        "the success response must carry the apiToken: {body}"
    );
}

#[tokio::test]
async fn notification_jwt_responses_are_no_store() {
    let f = TestFixture::new_with_notification().await;

    let ok = f
        .client
        .get_sync(
            &format!("/seafhttp/repo/{}/jwt-token", f.repo_id),
            &f.sync_token,
        )
        .await;
    assert_eq!(ok.status(), 200, "jwt-token request failed");
    assert_no_store(&ok, "successful jwt-token");

    // The path rule covers failures too, so a misconfigured/unauthenticated
    // request cannot have its error cached as a credential response either.
    let denied = f
        .client
        .get(&format!("/seafhttp/repo/{}/jwt-token", f.repo_id), None)
        .await;
    assert!(
        !denied.status().is_success(),
        "unauthenticated jwt-token must be rejected"
    );
    assert_no_store(&denied, "rejected jwt-token");
}

/// The rule stays scoped to credential-minting paths: ordinary unauthenticated
/// JSON and the existing authenticated-API cache policy are unchanged.
#[tokio::test]
async fn no_store_is_scoped_to_credential_minting_paths() {
    let f = TestFixture::new_with_notification().await;

    let public = f.client.get("/api2/server-info/", None).await;
    assert_eq!(public.status(), 200);
    assert!(
        public.headers().get("cache-control").is_none(),
        "an ordinary public API response must keep its current cache policy"
    );

    let authenticated = f
        .client
        .get("/api2/account/info/", Some(&f.api_token))
        .await;
    assert_eq!(authenticated.status(), 200);
    assert_eq!(
        authenticated
            .headers()
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("private, no-store"),
        "authenticated API responses keep the existing private policy"
    );
}
