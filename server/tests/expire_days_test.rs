//! `expire_days` is a permission-lifetime control on anonymous capability links,
//! so malformed input must never fail open to "never expires".
//!
//! The share, multi-share and upload link endpoints share one parser: JSON
//! integers and decimal-integer strings (the desktop client's form encoding) are
//! accepted, `0` means "never expires", negatives and out-of-range values are
//! 400, and every other shape is 400. These tests pin that policy on creation and
//! on updates, across all three endpoints.

use crate::common;

use common::TestFixture;
use serde_json::{Value, json};

const SHARE: &str = "/api/v2.1/share-links/";
const MULTI: &str = "/api/v2.1/multi-share-links/";
const UPLOAD: &str = "/api/v2.1/upload-links/";
const SHARE_LIST: &str = "/api/v2.1/share-links/";
const UPLOAD_LIST: &str = "/api/v2.1/upload-links/";
const MAX_DAYS: i64 = 36_500;

async fn seed_file(f: &TestFixture) {
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "shared.txt", b"data")
        .await;
    assert!(resp.status().is_success(), "seed upload failed");
}

async fn link_count(f: &TestFixture, list_path: &str) -> usize {
    let resp = f.client.get(list_path, Some(&f.api_token)).await;
    assert_eq!(resp.status(), 200, "listing {list_path}");
    resp.json::<Value>()
        .await
        .unwrap()
        .as_array()
        .unwrap()
        .len()
}

async fn create_link(f: &TestFixture, endpoint: &str, body: &Value) -> reqwest::Response {
    f.client.post_json(endpoint, Some(&f.api_token), body).await
}

async fn detail(f: &TestFixture, endpoint: &str, token: &str) -> Value {
    // Multi-share creation writes a regular share link; its detail endpoint is
    // the share-link one.
    let base = if endpoint == MULTI { SHARE } else { endpoint };
    let resp = f
        .client
        .get(&format!("{base}{token}/"), Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200, "detail for {base}{token}");
    resp.json().await.unwrap()
}

/// Every invalid shape is a 400 on all three creation endpoints, and no link row
/// is created as a side effect.
#[tokio::test]
async fn invalid_expire_days_are_rejected_by_every_create_endpoint() {
    let f = TestFixture::new().await;
    seed_file(&f).await;
    let share_before = link_count(&f, SHARE_LIST).await;
    let upload_before = link_count(&f, UPLOAD_LIST).await;

    let cases: Vec<(&str, Value)> = vec![
        ("non-numeric string", json!("not-a-number")),
        ("fractional string", json!("1.5")),
        ("fractional number", json!(1.5)),
        ("boolean", json!(true)),
        ("object", json!({})),
        ("array", json!([])),
        ("negative number", json!(-1)),
        ("negative string", json!("-7")),
        ("above the maximum", json!(MAX_DAYS + 1)),
        ("overflowing integer string", json!("999999999999999999999")),
    ];

    for (endpoint, path) in [
        (SHARE, "/shared.txt"),
        (MULTI, "/shared.txt"),
        (UPLOAD, "/"),
    ] {
        for (label, expire) in &cases {
            let resp = create_link(
                &f,
                endpoint,
                &json!({"repo_id": f.repo_id, "path": path, "expire_days": expire}),
            )
            .await;
            assert_eq!(
                resp.status(),
                400,
                "{endpoint} must reject {label} ({expire}) instead of failing open"
            );
            let body: Value = resp.json().await.unwrap();
            assert!(
                body["error_msg"]
                    .as_str()
                    .unwrap_or("")
                    .contains("expire_days"),
                "{endpoint} {label}: unexpected error body {body}"
            );
        }
    }

    assert_eq!(
        link_count(&f, SHARE_LIST).await,
        share_before,
        "rejected requests must not create share links"
    );
    assert_eq!(
        link_count(&f, UPLOAD_LIST).await,
        upload_before,
        "rejected requests must not create upload links"
    );
}

/// `0` means "never expires" (not "expires now") for both creation and update.
#[tokio::test]
async fn zero_expire_days_means_never_expire() {
    let f = TestFixture::new().await;
    seed_file(&f).await;

    for (endpoint, path) in [
        (SHARE, "/shared.txt"),
        (MULTI, "/shared.txt"),
        (UPLOAD, "/"),
    ] {
        let resp = create_link(
            &f,
            endpoint,
            &json!({"repo_id": f.repo_id, "path": path, "expire_days": 0}),
        )
        .await;
        assert_eq!(resp.status(), 200, "{endpoint} must accept 0 as no expiry");
        let body: Value = resp.json().await.unwrap();
        let token = body["token"].as_str().unwrap().to_string();

        let detail = detail(&f, endpoint, &token).await;
        assert!(
            detail["expire_date"].is_null(),
            "{endpoint}: expire_date must be null, got {detail}"
        );
        assert_eq!(
            detail["is_expired"], false,
            "{endpoint}: must not be expired"
        );

        if endpoint == UPLOAD {
            let row = f
                .server
                .repos
                .upload_link
                .find_by_token(&token)
                .await
                .unwrap()
                .expect("upload link row");
            assert!(row.expires_at.is_none());
            let mint = f
                .client
                .get(&format!("{UPLOAD}{token}/upload/"), Some(&f.api_token))
                .await;
            assert_eq!(mint.status(), 200, "a never-expiring link can still mint");
        } else {
            let row = f
                .server
                .repos
                .share_link
                .find_by_token(&token)
                .await
                .unwrap()
                .expect("share link row");
            assert!(row.expires_at.is_none());
            let dl = f.client.get(&format!("/f/{token}/?dl=1"), None).await;
            assert_eq!(dl.status(), 200, "a never-expiring link must resolve");
        }
    }
}

/// Positive values set a real deadline in every response and row, including for
/// upload links.
#[tokio::test]
async fn positive_expire_days_set_the_deadline_on_every_endpoint() {
    let f = TestFixture::new().await;
    seed_file(&f).await;
    let now = chrono::Utc::now().timestamp();

    for (endpoint, path) in [
        (SHARE, "/shared.txt"),
        (MULTI, "/shared.txt"),
        (UPLOAD, "/"),
    ] {
        let resp = create_link(
            &f,
            endpoint,
            &json!({"repo_id": f.repo_id, "path": path, "expire_days": 7}),
        )
        .await;
        assert_eq!(resp.status(), 200, "{endpoint} with expire_days=7");
        let body: Value = resp.json().await.unwrap();
        let token = body["token"].as_str().unwrap().to_string();
        let expected = now + 7 * 86400;
        let detail = detail(&f, endpoint, &token).await;
        let expire = detail["expire_date"]
            .as_i64()
            .unwrap_or_else(|| panic!("{endpoint}: expire_date must be set, got {detail}"));
        assert!(
            (expected - 5..=expected + 5).contains(&expire),
            "{endpoint}: expire_date {expire} should be about {expected}"
        );
        assert_eq!(detail["is_expired"], false);
    }

    // A numeric string is the form encoding of the same integer and must be
    // honoured, not ignored.
    let resp = create_link(
        &f,
        SHARE,
        &json!({"repo_id": f.repo_id, "path": "/shared.txt", "expire_days": "7"}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let expire = body["expire_date"].as_i64().expect("expire_date");
    assert!((now + 7 * 86400 - 5..=now + 7 * 86400 + 5).contains(&expire));

    // The upper bound is inclusive.
    let resp = create_link(
        &f,
        SHARE,
        &json!({"repo_id": f.repo_id, "path": "/shared.txt", "expire_days": MAX_DAYS}),
    )
    .await;
    assert_eq!(resp.status(), 200, "the documented maximum is accepted");
}

/// Form bodies (the desktop client) carry every value as a string: integer
/// strings work, an empty field is "no expiry", non-numeric strings are 400.
#[tokio::test]
async fn form_encoded_expire_days_follow_the_same_rules() {
    let f = TestFixture::new().await;
    seed_file(&f).await;
    let now = chrono::Utc::now().timestamp();

    let body = f
        .client
        .post_form(
            SHARE,
            Some(&f.api_token),
            &[
                ("repo_id", &f.repo_id),
                ("path", "/shared.txt"),
                ("expire_days", "7"),
            ],
        )
        .await;
    assert_eq!(body.status(), 200, "form share link with expire_days=7");
    let parsed: Value = body.json().await.unwrap();
    let expire = parsed["expire_date"].as_i64().expect("expire_date");
    assert!((now + 7 * 86400 - 5..=now + 7 * 86400 + 5).contains(&expire));

    let body = f
        .client
        .post_form(
            SHARE,
            Some(&f.api_token),
            &[
                ("repo_id", &f.repo_id),
                ("path", "/shared.txt"),
                ("expire_days", "not-a-number"),
            ],
        )
        .await;
    assert_eq!(body.status(), 400, "form share link with bad expire_days");

    let body = f
        .client
        .post_form(
            SHARE,
            Some(&f.api_token),
            &[
                ("repo_id", &f.repo_id),
                ("path", "/shared.txt"),
                ("expire_days", ""),
            ],
        )
        .await;
    assert_eq!(
        body.status(),
        200,
        "an empty form field means no expiry, not a malformed number"
    );
    assert!(body.json::<Value>().await.unwrap()["expire_date"].is_null());

    let body = f
        .client
        .post_form(
            UPLOAD,
            Some(&f.api_token),
            &[("repo_id", &f.repo_id), ("path", "/"), ("expire_days", "7")],
        )
        .await;
    assert_eq!(body.status(), 200, "form upload link with expire_days=7");
    let token = body.json::<Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let expire = detail(&f, UPLOAD, &token).await["expire_date"]
        .as_i64()
        .expect("expire_date");
    assert!((now + 7 * 86400 - 5..=now + 7 * 86400 + 5).contains(&expire));

    let body = f
        .client
        .post_form(
            UPLOAD,
            Some(&f.api_token),
            &[
                ("repo_id", &f.repo_id),
                ("path", "/"),
                ("expire_days", "1.5"),
            ],
        )
        .await;
    assert_eq!(body.status(), 400, "form upload link with fractional days");
}

/// Updates validate `expire_days` with the same rules: bad input is 400 and
/// leaves the link untouched; `0` clears the deadline; `null` clears it too.
#[tokio::test]
async fn update_endpoints_validate_expire_days_and_accept_zero_as_clear() {
    let f = TestFixture::new().await;
    seed_file(&f).await;

    for (endpoint, path) in [(SHARE, "/shared.txt"), (UPLOAD, "/")] {
        let resp = create_link(&f, endpoint, &json!({"repo_id": f.repo_id, "path": path})).await;
        assert_eq!(resp.status(), 200, "{endpoint} create");
        let token = resp.json::<Value>().await.unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();
        let update_path = format!("{endpoint}{token}/");

        for (label, expire) in [
            ("non-numeric string", json!("not-a-number")),
            ("fractional number", json!(1.5)),
            ("boolean", json!(true)),
            ("object", json!({})),
            ("negative", json!(-1)),
            ("above the maximum", json!(MAX_DAYS + 1)),
        ] {
            let resp = f
                .client
                .put_json(
                    &update_path,
                    Some(&f.api_token),
                    &json!({"expire_days": expire}),
                )
                .await;
            assert_eq!(
                resp.status(),
                400,
                "{endpoint} update must reject {label} ({expire})"
            );
            let body: Value = resp.json().await.unwrap();
            assert!(
                body["error_msg"]
                    .as_str()
                    .unwrap_or("")
                    .contains("expire_days"),
                "{endpoint} {label}: unexpected error body {body}"
            );
            let detail = detail(&f, endpoint, &token).await;
            assert!(
                detail["expire_date"].is_null(),
                "{endpoint}: a rejected update must leave the deadline alone, got {detail}"
            );
        }

        // A valid update sets the deadline, and 0 clears it (never expires).
        let resp = f
            .client
            .put_json(&update_path, Some(&f.api_token), &json!({"expire_days": 7}))
            .await;
        assert_eq!(resp.status(), 200, "{endpoint} update with 7");
        let now = chrono::Utc::now().timestamp();
        let expire = detail(&f, endpoint, &token).await["expire_date"]
            .as_i64()
            .expect("expire_date after update");
        assert!((now + 7 * 86400 - 5..=now + 7 * 86400 + 5).contains(&expire));

        let resp = f
            .client
            .put_json(&update_path, Some(&f.api_token), &json!({"expire_days": 0}))
            .await;
        assert_eq!(resp.status(), 200, "{endpoint} update with 0");
        assert!(detail(&f, endpoint, &token).await["expire_date"].is_null());

        // `null` keeps its documented "clear" meaning.
        let resp = f
            .client
            .put_json(&update_path, Some(&f.api_token), &json!({"expire_days": 7}))
            .await;
        assert_eq!(resp.status(), 200);
        let resp = f
            .client
            .put_json(
                &update_path,
                Some(&f.api_token),
                &json!({"expire_days": null}),
            )
            .await;
        assert_eq!(resp.status(), 200, "{endpoint} update with null");
        assert!(detail(&f, endpoint, &token).await["expire_date"].is_null());
    }
}

/// `expiration_time` must be a string; a non-string value is a 400 rather than
/// silently "no expiry" like the old `get_str` helper did.
#[tokio::test]
async fn expiration_time_must_be_a_string() {
    let f = TestFixture::new().await;
    seed_file(&f).await;

    for value in [json!(123), json!(true), json!({}), json!([])] {
        let resp = create_link(
            &f,
            SHARE,
            &json!({
                "repo_id": f.repo_id,
                "path": "/shared.txt",
                "expiration_time": value,
            }),
        )
        .await;
        assert_eq!(
            resp.status(),
            400,
            "non-string expiration_time {value} must be rejected"
        );
    }

    let resp = create_link(
        &f,
        SHARE,
        &json!({
            "repo_id": f.repo_id,
            "path": "/shared.txt",
            "expiration_time": "not-a-date",
        }),
    )
    .await;
    assert_eq!(resp.status(), 400, "malformed RFC 3339 must be rejected");
}
