use crate::common;

use common::{TestFixture, create_test_user};
use infra::crypto::{key_derivation, pwd_hash};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

fn make_encrypted_params(repo_id: &str, password: &str) -> (String, String) {
    let magic = key_derivation::generate_magic(repo_id, password, 2, "").unwrap();
    let random_key = key_derivation::generate_random_key_for_repo(password, 2, "").unwrap();
    (magic, random_key)
}

async fn cached_key_is_set(f: &TestFixture, token: &str, repo_id: &str) -> bool {
    let resp = f
        .client
        .put_json(
            &format!("/api/v2.1/repos/{repo_id}/set-password/?operation=check-password"),
            Some(token),
            &serde_json::json!({}),
        )
        .await;
    assert_eq!(resp.status(), 200, "check-password failed");
    let body: serde_json::Value = resp.json().await.unwrap();
    body["is_set"].as_bool().unwrap_or(false)
}

async fn create_encrypted_repo(f: &TestFixture, name: &str, password: &str) -> String {
    let repo_id = uuid::Uuid::new_v4().to_string();
    let (magic, random_key) = make_encrypted_params(&repo_id, password);
    let resp = f
        .client
        .create_encrypted_repo(&f.api_token, name, &repo_id, &magic, &random_key, 2)
        .await;
    assert_eq!(
        resp.status(),
        200,
        "encrypted repo creation failed: {}",
        resp.text().await.unwrap_or_default()
    );
    repo_id
}

#[tokio::test]
async fn test_create_encrypted_repo_client_side() {
    let f = TestFixture::new().await;

    let repo_id = uuid::Uuid::new_v4().to_string();
    let (magic, random_key) = make_encrypted_params(&repo_id, "test-password");

    let resp = f
        .client
        .create_encrypted_repo(&f.api_token, "enc-lib", &repo_id, &magic, &random_key, 2)
        .await;
    assert_eq!(resp.status(), 200, "create encrypted repo failed");

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["encrypted"], true);
    assert_eq!(body["enc_version"], 2);
    assert_eq!(body["magic"], magic);
    assert_eq!(body["random_key"], random_key);
}

#[tokio::test]
async fn test_list_repos_shows_encrypted() {
    let f = TestFixture::new().await;

    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    let resp = f.client.list_repos(&f.api_token).await;
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = resp.json().await.unwrap();
    let repos = body.as_array().unwrap();
    let enc_repo = repos.iter().find(|r| r["id"] == enc_repo_id).unwrap();
    assert_eq!(enc_repo["encrypted"], true);
    assert_eq!(enc_repo["enc_version"], 2);
    assert!(enc_repo["magic"].as_str().is_some());
}

#[tokio::test]
async fn test_set_password_v21_success() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &enc_repo_id, "test-password")
        .await;
    assert_eq!(resp.status(), 200, "set password failed");

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["success"], true);
}

#[tokio::test]
async fn test_set_password_wrong_password() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &enc_repo_id, "wrong-password")
        .await;
    assert_eq!(resp.status(), 440, "should fail with 440");
}

#[tokio::test]
async fn test_set_password_non_encrypted() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &f.repo_id, "some-password")
        .await;
    assert_eq!(resp.status(), 400, "should fail with 400");
}

#[tokio::test]
async fn test_set_password_v2_success() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    let resp = f
        .client
        .set_repo_password_v2(&f.api_token, &enc_repo_id, "test-password")
        .await;
    assert_eq!(resp.status(), 200, "v2 set password failed");
}

#[tokio::test]
async fn test_check_password_v2_correct() {
    let f = TestFixture::new().await;
    let password = "test-password";
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", password).await;

    let (magic, _) = make_encrypted_params(&enc_repo_id, password);

    let resp = f
        .client
        .check_repo_password_v2(&f.api_token, &enc_repo_id, &magic)
        .await;
    assert_eq!(resp.status(), 200, "check password failed");
}

#[tokio::test]
async fn test_check_password_v2_wrong() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    let resp = f
        .client
        .check_repo_password_v2(&f.api_token, &enc_repo_id, "00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000")
        .await;
    assert_eq!(resp.status(), 441, "should fail with 441");
}

#[tokio::test]
async fn test_change_password_success() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "old-password").await;

    let resp = f
        .client
        .change_repo_password(&f.api_token, &enc_repo_id, "old-password", "new-password")
        .await;
    assert_eq!(
        resp.status(),
        200,
        "change password failed: {}",
        resp.text().await.unwrap_or_default()
    );

    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &enc_repo_id, "new-password")
        .await;
    assert_eq!(resp.status(), 200, "new password should work");

    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &enc_repo_id, "old-password")
        .await;
    assert_eq!(resp.status(), 440, "old password should fail");
}

#[tokio::test]
async fn test_get_encrypted_repo_info() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    let resp = f.client.get_repo(&f.api_token, &enc_repo_id).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["encrypted"], true);
    assert_eq!(body["enc_version"], 2);
    assert!(body["magic"].as_str().is_some());
    assert!(body["random_key"].as_str().is_some());
}

#[tokio::test]
async fn test_download_info_encrypted_repo() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    let resp = f.client.download_info(&f.api_token, &enc_repo_id).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    // seahub emits the number `1` and the desktop client reads it with `QVariant::toInt()`,
    // so a JSON string would read as 0 and hide encryption from the clone flow.
    assert_eq!(body["encrypted"], 1);
    assert!(body["magic"].as_str().is_some());
    assert!(body["random_key"].as_str().is_some());
}

#[tokio::test]
async fn test_share_link_blocked_for_encrypted_repo() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    let resp = f
        .client
        .post_json(
            "/api/v2.1/share-links/",
            Some(&f.api_token),
            &serde_json::json!({"repo_id": enc_repo_id, "path": "/"}),
        )
        .await;
    assert_eq!(
        resp.status(),
        400,
        "share link for encrypted repo should be blocked, got: {}",
        resp.status()
    );

    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    let err_msg = body["error_msg"].as_str().unwrap_or("");
    assert!(
        err_msg.contains("encrypted"),
        "error should mention encryption: {err_msg}"
    );
}

#[tokio::test]
async fn test_file_detail_on_encrypted_repo() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    f.client
        .set_repo_password_v21(&f.api_token, &enc_repo_id, "test-password")
        .await;
    f.client
        .upload_file(&f.api_token, &enc_repo_id, "/", "doc.txt", b"metadata")
        .await;

    let resp = f
        .client
        .get(
            &format!("/api2/repos/{enc_repo_id}/file/detail/?p=/doc.txt"),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200, "file detail should work");
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["name"], "doc.txt");
    assert!(body["size"].as_i64().unwrap_or(0) > 0);
}

/// Security: a read-only member must not be able to change an encrypted repo's
/// password (that would let them re-encrypt content affecting all members).
#[tokio::test]
async fn test_change_password_readonly_member_forbidden() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "old-password").await;

    let ro_id = create_test_user(f.server.db.as_ref(), "ro@example.com", "password").await;
    let resp = f.client.login("ro@example.com", "password").await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let b_token = body["token"].as_str().unwrap().to_string();

    common::add_repo_member(f.server.db.as_ref(), &enc_repo_id, ro_id, "r").await;

    let resp = f
        .client
        .change_repo_password(&b_token, &enc_repo_id, "old-password", "hacked-password")
        .await;
    assert_eq!(
        resp.status(),
        403,
        "read-only member must not change the encrypted repo password"
    );
}

/// An encrypted repo with an unsupported enc_version (the server can only
/// operate 2/4) must be rejected.
#[tokio::test]
async fn test_create_encrypted_repo_rejects_unsupported_version() {
    let f = TestFixture::new().await;
    let repo_id = uuid::Uuid::new_v4().to_string();
    let (magic, random_key) = make_encrypted_params(&repo_id, "pw");

    let resp = f
        .client
        .create_encrypted_repo(&f.api_token, "bad-ver", &repo_id, &magic, &random_key, 1)
        .await;
    assert_eq!(resp.status(), 400, "enc_version 1 must be rejected");
}

/// A magic that isn't 64 hex chars must be rejected.
#[tokio::test]
async fn test_create_encrypted_repo_rejects_bad_magic() {
    let f = TestFixture::new().await;
    let repo_id = uuid::Uuid::new_v4().to_string();
    let (_, random_key) = make_encrypted_params(&repo_id, "pw");

    let resp = f
        .client
        .create_encrypted_repo(
            &f.api_token,
            "bad-magic",
            &repo_id,
            &"g".repeat(64),
            &random_key,
            2,
        )
        .await;
    assert_eq!(resp.status(), 400, "non-hex magic must be rejected");
}

/// A malformed random_key must be rejected.
#[tokio::test]
async fn test_create_encrypted_repo_rejects_bad_random_key() {
    let f = TestFixture::new().await;
    let repo_id = uuid::Uuid::new_v4().to_string();
    let (magic, _) = make_encrypted_params(&repo_id, "pw");

    let resp = f
        .client
        .create_encrypted_repo(
            &f.api_token,
            "bad-rk",
            &repo_id,
            &magic,
            "not-a-random-key",
            2,
        )
        .await;
    assert_eq!(resp.status(), 400, "malformed random_key must be rejected");
}

/// An encrypted repo without a magic must be rejected.
#[tokio::test]
async fn test_create_encrypted_repo_requires_magic() {
    let f = TestFixture::new().await;
    let repo_id = uuid::Uuid::new_v4().to_string();
    let (_, random_key) = make_encrypted_params(&repo_id, "pw");

    let resp = f
        .client
        .post_form(
            "/api2/repos/",
            Some(&f.api_token),
            &[
                ("name", "no-magic"),
                ("encrypted", "1"),
                ("enc_version", "2"),
                ("random_key", &random_key),
            ],
        )
        .await;
    assert_eq!(resp.status(), 400, "missing magic must be rejected");
}

/// A valid enc_version 4 repo (per-repo salt) is still accepted, and the salt
/// the client derived its keys from must be stored with the library.
#[tokio::test]
async fn test_create_encrypted_repo_accepts_v4() {
    let f = TestFixture::new().await;
    let repo_id = uuid::Uuid::new_v4().to_string();
    let salt = key_derivation::generate_repo_salt();
    let magic = key_derivation::generate_magic(&repo_id, "pw", 4, &salt).unwrap();
    let random_key = key_derivation::generate_random_key_for_repo("pw", 4, &salt).unwrap();

    let resp = f
        .client
        .create_encrypted_repo_with_params(
            &f.api_token,
            &common::client::EncRepoCreate {
                name: "v4-lib",
                repo_id: &repo_id,
                magic: &magic,
                random_key: &random_key,
                enc_version: 4,
                salt: Some(&salt),
            },
        )
        .await;
    assert_eq!(
        resp.status(),
        200,
        "enc_version 4 with valid keys should succeed, body={:?}",
        resp.text().await
    );

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["encrypted"], true);
    assert_eq!(body["enc_version"], 4);
    assert_eq!(
        body["salt"], salt,
        "the per-library salt must be stored, not discarded"
    );
}

/// A v4 library without a salt cannot be decrypted by the client that created
/// it, so the request must be rejected instead of silently storing an empty
/// salt (which is what used to happen).
#[tokio::test]
async fn test_create_encrypted_repo_v4_requires_salt() {
    let f = TestFixture::new().await;
    let repo_id = uuid::Uuid::new_v4().to_string();
    let salt = key_derivation::generate_repo_salt();
    let magic = key_derivation::generate_magic(&repo_id, "pw", 4, &salt).unwrap();
    let random_key = key_derivation::generate_random_key_for_repo("pw", 4, &salt).unwrap();

    let resp = f
        .client
        .create_encrypted_repo(&f.api_token, "v4-no-salt", &repo_id, &magic, &random_key, 4)
        .await;
    assert_eq!(resp.status(), 400, "v4 without salt must be rejected");
}

/// Failed password checks are metered per (user, repo), and the budget is shared by every
/// endpoint that verifies the password or its magic. The fixed 1000-iteration KDF makes this
/// limiter the only online-guessing control.
#[tokio::test]
async fn library_password_guessing_is_metered_across_every_endpoint() {
    /// Must match `repo_password_max_per_hour` in `server/tests/common/mod.rs`.
    const LIMIT: u32 = 10;

    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;
    let (magic, _) = make_encrypted_params(&enc_repo_id, "test-password");

    // Spend the budget through the v2.1 endpoint (the one the Android client
    // calls with its cached password before every download).
    for attempt in 0..LIMIT {
        let resp = f
            .client
            .set_repo_password_v21(&f.api_token, &enc_repo_id, "wrong-password")
            .await;
        assert_eq!(
            resp.status(),
            440,
            "guess {attempt} must be verified, not throttled yet"
        );
    }

    // The next guess is rejected before any KDF work.
    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &enc_repo_id, "wrong-password")
        .await;
    assert_eq!(resp.status(), 429, "v2.1 set-password must be metered");

    // Switching endpoints must not hand the attacker a fresh budget.
    let resp = f
        .client
        .set_repo_password_v2(&f.api_token, &enc_repo_id, "wrong-password")
        .await;
    assert_eq!(resp.status(), 429, "?op=setpassword shares the meter");

    let resp = f
        .client
        .check_repo_password_v2(&f.api_token, &enc_repo_id, &magic)
        .await;
    assert_eq!(resp.status(), 429, "?op=checkpassword shares the meter");

    // The change-password operation verifies the old password as well.
    let resp = f
        .client
        .change_repo_password(&f.api_token, &enc_repo_id, "wrong-password", "new-password")
        .await;
    assert_eq!(resp.status(), 429, "change-password shares the meter");
}

/// Only failures may consume budget: a client re-submitting its own correct
/// password (Android does this before every download) must never be throttled,
/// and a success clears previously recorded failures.
#[tokio::test]
async fn correct_library_password_never_consumes_the_failure_budget() {
    /// Must match `repo_password_max_per_hour` in `server/tests/common/mod.rs`.
    const LIMIT: u32 = 10;

    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    // More successful submissions than the whole failure budget.
    for _ in 0..(LIMIT + 5) {
        let resp = f
            .client
            .set_repo_password_v21(&f.api_token, &enc_repo_id, "test-password")
            .await;
        assert_eq!(
            resp.status(),
            200,
            "a correct password must always be accepted"
        );
    }

    // A success clears recorded failures: three wrong guesses followed by a
    // success leave a full budget again.
    for _ in 0..3 {
        let resp = f
            .client
            .set_repo_password_v21(&f.api_token, &enc_repo_id, "wrong-password")
            .await;
        assert_eq!(resp.status(), 440);
    }
    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &enc_repo_id, "test-password")
        .await;
    assert_eq!(resp.status(), 200, "success must be accepted");
    for attempt in 0..LIMIT {
        let resp = f
            .client
            .set_repo_password_v21(&f.api_token, &enc_repo_id, "wrong-password")
            .await;
        assert_eq!(
            resp.status(),
            440,
            "guess {attempt} must see a budget cleared by the earlier success"
        );
    }
    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &enc_repo_id, "wrong-password")
        .await;
    assert_eq!(resp.status(), 429);
}

/// Rotating the password must invalidate **every** cached key, not just the caller's:
/// otherwise a member who knew the old one keeps decrypting from the in-memory cache for up
/// to its 1-hour TTL.
#[tokio::test]
async fn test_password_rotation_evicts_every_cached_key() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "old-password").await;

    let member_id = create_test_user(f.server.db.as_ref(), "member@example.com", "password").await;
    common::add_repo_member(f.server.db.as_ref(), &enc_repo_id, member_id, "rw").await;
    let resp = f.client.login("member@example.com", "password").await;
    let member_token = resp.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = f
        .client
        .set_repo_password_v21(&member_token, &enc_repo_id, "old-password")
        .await;
    assert_eq!(resp.status(), 200);
    assert!(
        cached_key_is_set(&f, &member_token, &enc_repo_id).await,
        "the member must hold a cached key after supplying the password"
    );

    let resp = f
        .client
        .change_repo_password(&f.api_token, &enc_repo_id, "old-password", "new-password")
        .await;
    assert_eq!(resp.status(), 200, "rotation failed");

    assert!(
        !cached_key_is_set(&f, &member_token, &enc_repo_id).await,
        "rotation must evict other members' cached decryption keys"
    );

    assert_eq!(
        f.client
            .set_repo_password_v21(&member_token, &enc_repo_id, "new-password")
            .await
            .status(),
        200
    );
    assert_eq!(
        f.client
            .set_repo_password_v21(&member_token, &enc_repo_id, "old-password")
            .await
            .status(),
        440
    );
}

/// Regression: uploads into an encrypted library used to store **plaintext** blocks because
/// every path passed `enc_key = None`. A cold cache is now a hard 440, the status Android
/// and iOS map to "library password is needed".
#[tokio::test]
async fn upload_to_encrypted_repo_without_password_is_rejected() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    let resp = f
        .client
        .upload_file(&f.api_token, &enc_repo_id, "/", "secret.txt", b"plaintext")
        .await;
    assert_eq!(
        resp.status(),
        440,
        "upload without a cached library key must be rejected, got: {}",
        resp.text().await.unwrap_or_default()
    );

    let resp = f
        .client
        .get(
            &format!("/api2/repos/{enc_repo_id}/dir/?p=/"),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let entries: serde_json::Value = resp.json().await.unwrap();
    let empty = entries.as_array().map(|a| a.is_empty()).unwrap_or(false);
    assert!(empty, "no entry may be created: {entries}");
}

/// Once the key is cached the upload succeeds and the round-trip through the
/// decrypting download path returns the original bytes — i.e. the write path
/// encrypts symmetrically with the read path.
#[tokio::test]
async fn upload_to_encrypted_repo_round_trips() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &enc_repo_id, "test-password")
        .await;
    assert_eq!(resp.status(), 200, "set-password failed");

    let payload = b"the quick brown fox jumps over the lazy dog".repeat(64);
    let resp = f
        .client
        .upload_file(&f.api_token, &enc_repo_id, "/", "doc.txt", &payload)
        .await;
    assert_eq!(
        resp.status(),
        200,
        "upload with a cached key failed: {}",
        resp.text().await.unwrap_or_default()
    );

    let resp = f
        .client
        .download_file(&f.api_token, &enc_repo_id, "/doc.txt")
        .await;
    assert_eq!(resp.status(), 200, "download failed");
    let got = resp.bytes().await.unwrap();
    assert_eq!(
        got.as_ref(),
        payload.as_slice(),
        "ciphertext written by the upload path must decrypt back to the original bytes"
    );
}

/// An anonymous upload link has no per-user key cache entry, so an encrypted
/// library must be refused when the link is created and when a token is minted
/// from an existing link.
#[tokio::test]
async fn upload_link_blocked_for_encrypted_repo() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    let resp = f
        .client
        .post_json(
            "/api/v2.1/upload-links/",
            Some(&f.api_token),
            &serde_json::json!({"repo_id": enc_repo_id, "path": "/"}),
        )
        .await;
    assert_eq!(
        resp.status(),
        400,
        "upload link for an encrypted repo must be refused, got: {}",
        resp.status()
    );
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    assert!(
        body["error_msg"]
            .as_str()
            .unwrap_or("")
            .contains("encrypted"),
        "error should mention encryption: {body}"
    );

    let resp = f.client.upload_blks_link(&f.api_token, &enc_repo_id).await;
    assert_eq!(
        resp.status(),
        400,
        "block upload link for an encrypted repo must be refused, got: {}",
        resp.status()
    );
}

/// The desktop client sets a password with a bare `POST /api2/repos/{id}/` (field
/// `password`, no `op`). It used to answer "invalid operation", which the client showed as
/// "Incorrect password".
#[tokio::test]
async fn bare_post_sets_library_password() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    // Wrong password: the desktop client branches on the 400 status, iOS on the
    // `error_msg` body, so both must agree.
    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{enc_repo_id}/"),
            Some(&f.api_token),
            &[("password", "wrong-password")],
        )
        .await;
    assert_eq!(resp.status(), 400, "wrong password must be a 400");
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    assert_eq!(
        body["error_msg"].as_str().unwrap_or(""),
        "Incorrect password",
        "the message is what the iOS client matches on"
    );

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{enc_repo_id}/"),
            Some(&f.api_token),
            &[("password", "test-password")],
        )
        .await;
    assert_eq!(
        resp.status(),
        200,
        "bare set-password failed: {}",
        resp.text().await.unwrap_or_default()
    );
    assert!(
        cached_key_is_set(&f, &f.api_token, &enc_repo_id).await,
        "a successful bare set-password must cache the library key"
    );

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{enc_repo_id}/"),
            Some(&f.api_token),
            &[("nonsense", "1")],
        )
        .await;
    assert_eq!(resp.status(), 400);
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    assert!(
        body["error_msg"]
            .as_str()
            .unwrap_or("")
            .contains("invalid operation"),
        "unrelated bare POSTs keep the original error: {body}"
    );
}

/// iOS sends `?op=setpassword` and decides "wrong password" purely from the
/// `error_msg` body (`SeafRepos.m:250-256`), not from the status, so the body
/// must carry the exact string it matches on.
#[tokio::test]
async fn v1_setpassword_reports_incorrect_password_for_ios() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    let resp = f
        .client
        .set_repo_password_v2(&f.api_token, &enc_repo_id, "wrong-password")
        .await;
    assert_eq!(resp.status(), 400, "wrong password must be a 400");
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    assert_eq!(
        body["error_msg"].as_str().unwrap_or(""),
        "Incorrect password"
    );

    let resp = f
        .client
        .set_repo_password_v2(&f.api_token, &enc_repo_id, "test-password")
        .await;
    assert_eq!(resp.status(), 200, "correct password must succeed");
    assert!(cached_key_is_set(&f, &f.api_token, &enc_repo_id).await);
}

/// The Android client creates an encrypted library with `POST /api2/repos/` carrying only
/// `name`/`desc`/`passwd`; seahub generates the keys server-side. Treating `passwd` as noise
/// creates a plain library and silently discards the password.
#[tokio::test]
async fn android_bare_passwd_creation_produces_a_usable_encrypted_library() {
    let f = TestFixture::new().await;
    let password = "correct horse battery staple";

    let resp = f
        .client
        .create_repo_multipart_with_passwd(&f.api_token, "android-enc", password)
        .await;
    assert_eq!(resp.status(), 200, "creation must succeed");
    let created: serde_json::Value = resp.json().await.unwrap();
    let repo_id = created["id"].as_str().unwrap().to_string();
    assert_eq!(
        created["encrypted"], true,
        "a library created with a password must be encrypted"
    );

    // The material the client reads back must be complete and self-consistent.
    let resp = f.client.get_repo(&f.api_token, &repo_id).await;
    assert_eq!(resp.status(), 200);
    let info: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(info["encrypted"], true);
    assert_eq!(info["enc_version"], 2, "server-info advertises version 2");
    let magic = info["magic"].as_str().unwrap_or_default();
    let random_key = info["random_key"].as_str().unwrap_or_default();
    assert_eq!(magic.len(), 64, "magic must be 64 hex chars: {magic}");
    assert!(
        magic.chars().all(|c| c.is_ascii_hexdigit()),
        "magic must be hex"
    );
    assert_eq!(
        random_key.len(),
        96,
        "random_key must be 96 hex chars: {random_key}"
    );

    // The generated magic must verify against the password the client sent,
    // and only against it (this is the check `set-password` performs).
    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{repo_id}/"),
            Some(&f.api_token),
            &[("password", password)],
        )
        .await;
    assert_eq!(resp.status(), 200, "the password must unlock the library");

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{repo_id}/"),
            Some(&f.api_token),
            &[("password", "not the password")],
        )
        .await;
    assert_eq!(resp.status(), 400, "a wrong password must be rejected");
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    assert_eq!(body["error_msg"], "Incorrect password");

    // A bare password must not silently become a v4 library either: v4 is only
    // produced when the configured version says so.
    assert!(
        info.get("salt").is_none() || info["salt"].as_str().unwrap_or("").is_empty(),
        "enc_version 2 uses the fixed salt: {info}"
    );
}

/// The desktop clone flow reads `encrypted` with `QVariant::toInt()`; seahub emits `1` or
/// `''`, so a JSON string would read as 0 and make every library look unencrypted.
#[tokio::test]
async fn download_info_encrypted_field_is_numeric_like_seahub() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    let resp = f.client.download_info(&f.api_token, &enc_repo_id).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["encrypted"], 1,
        "encrypted libraries must report the number 1, got {:?}",
        body["encrypted"]
    );
    assert_eq!(body["enc_version"], 2);
    assert!(body["token"].as_str().is_some_and(|t| !t.is_empty()));

    let plain_id = common::create_test_repo(&f.client, &f.api_token, "plain-lib").await;
    let resp = f.client.download_info(&f.api_token, &plain_id).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["encrypted"], "",
        "seahub sends the empty string for a plain library"
    );
}

/// Clients reject a v3/v4 commit whose `salt` is missing or not 64 hex chars, which makes the
/// history unreadable; every served commit must carry it.
#[tokio::test]
async fn v4_commits_carry_the_library_salt() {
    let f = TestFixture::new().await;

    let repo_id = uuid::Uuid::new_v4().to_string();
    let salt = key_derivation::generate_repo_salt();
    let magic = key_derivation::generate_magic(&repo_id, "v4-pass", 4, &salt).unwrap();
    let random_key = key_derivation::generate_random_key_for_repo("v4-pass", 4, &salt).unwrap();
    let resp = f
        .client
        .create_encrypted_repo_with_params(
            &f.api_token,
            &common::client::EncRepoCreate {
                name: "v4-lib",
                repo_id: &repo_id,
                magic: &magic,
                random_key: &random_key,
                enc_version: 4,
                salt: Some(&salt),
            },
        )
        .await;
    assert_eq!(resp.status(), 200, "v4 library creation must succeed");

    let sync_token = common::get_sync_token(&f.client, &f.api_token, &repo_id).await;

    // A library with no commits yet is served as the null commit; the daemon
    // parses it with the same validator as a real one, so the encryption block
    // (including `salt`) has to be complete here too.
    let resp = f
        .client
        .get_sync(
            &format!(
                "/seafhttp/repo/{repo_id}/commit/{}",
                base::common::EMPTY_SHA1
            ),
            &sync_token,
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["encrypted"], "true");
    assert_eq!(body["enc_version"], 4);
    assert_eq!(
        body["salt"].as_str().unwrap_or_default(),
        salt,
        "the v4 commit must repeat the library salt"
    );
    assert_eq!(body["magic"].as_str().unwrap_or_default(), magic);
    assert_eq!(body["key"].as_str().unwrap_or_default(), random_key);

    // A v2 library must NOT carry a salt: its key is derived from the fixed
    // salt, and emitting one would make clients take the v3+/v4 code path.
    let v2_id = create_encrypted_repo(&f, "v2-lib", "v2-pass").await;
    let sync_token = common::get_sync_token(&f.client, &f.api_token, &v2_id).await;
    let resp = f
        .client
        .get_sync(
            &format!("/seafhttp/repo/{v2_id}/commit/{}", base::common::EMPTY_SHA1),
            &sync_token,
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["enc_version"], 2);
    assert!(
        body.get("salt").is_none(),
        "a v2 commit has no per-library salt: {body}"
    );
}

/// Upstream answers `444` for a missing library; the desktop maps that to
/// SYNC_ERROR_ID_SERVER_REPO_DELETED and offers to remove its local copy, while 404 is only
/// a retryable server error.
#[tokio::test]
async fn head_commit_of_a_deleted_library_reports_444() {
    let f = TestFixture::new().await;
    let repo_id = common::create_test_repo(&f.client, &f.api_token, "doomed").await;
    let sync_token = common::get_sync_token(&f.client, &f.api_token, &repo_id).await;

    let resp = f
        .client
        .get_sync(
            &format!("/seafhttp/repo/{repo_id}/commit/HEAD"),
            &sync_token,
        )
        .await;
    assert_eq!(resp.status(), 200, "sanity: the library exists");

    let resp = f
        .client
        .delete(&format!("/api2/repos/{repo_id}/"), Some(&f.api_token))
        .await;
    assert!(resp.status().is_success(), "delete failed: {resp:?}");

    let resp = f
        .client
        .get_sync(
            &format!("/seafhttp/repo/{repo_id}/commit/HEAD"),
            &sync_token,
        )
        .await;
    assert_eq!(
        resp.status(),
        444,
        "a deleted library must be reported as 444, not 404"
    );
}

/// The desktop's pwd_hash creation body (`pwd_hash_algo`/`pwd_hash_params`/`pwd_hash`, no
/// `magic`, no `passwd`) is fed into `cloneRepo()` as `more_info`, so the create response must
/// carry the algorithm too or cloning fails with "Bad magic".
async fn create_pwd_hash_repo_via_desktop_payload(
    f: &TestFixture,
    repo_id: &str,
    password: &str,
    algo: &str,
    params: Option<&str>,
) -> reqwest::Response {
    let random_key = key_derivation::generate_random_key_for_repo(password, 2, "").unwrap();
    // An unusable algorithm or parameters still needs a valid request, so the hash falls back
    // to a placeholder: the server rejects on the algorithm/bounds, not the hash.
    let derived = if pwd_hash::validate_params(algo, params).is_ok() {
        pwd_hash::derive_pwd_hash(repo_id, password, 2, "", algo, params)
            .unwrap_or_else(|_| "d".repeat(64))
    } else {
        "d".repeat(64)
    };

    // Exactly the client's form fields, in the client's order, all as strings.
    // `magic` is present but empty: seaf-daemon leaves it at `""` when it takes
    // the pwd_hash branch.
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{}/api2/repos/", f.server.base_url))
        .bearer_auth(&f.api_token)
        .form(&[
            ("name", "desktop-pwd-hash"),
            ("desc", "desktop-pwd-hash"),
            ("enc_version", "2"),
            ("repo_id", repo_id),
            ("magic", ""),
            ("random_key", random_key.as_str()),
            ("pwd_hash_algo", algo),
            ("pwd_hash_params", params.unwrap_or("")),
            ("pwd_hash", derived.as_str()),
        ])
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn desktop_pwd_hash_create_payload_is_accepted_and_usable() {
    let f = TestFixture::new().await;
    let password = "desktop-pwd-hash-password";
    let repo_id = uuid::Uuid::new_v4().to_string();

    // The desktop sends the algorithm name where the parameters belong, which upstream
    // parses as the default iteration count.
    let derived = pwd_hash::derive_pwd_hash(
        &repo_id,
        password,
        2,
        "",
        pwd_hash::ALGO_PBKDF2_SHA256,
        Some(pwd_hash::ALGO_PBKDF2_SHA256),
    )
    .unwrap();

    let resp = create_pwd_hash_repo_via_desktop_payload(
        &f,
        &repo_id,
        password,
        pwd_hash::ALGO_PBKDF2_SHA256,
        Some(pwd_hash::ALGO_PBKDF2_SHA256),
    )
    .await;
    assert_eq!(
        resp.status(),
        200,
        "desktop pwd_hash create payload must succeed, body={:?}",
        resp.text().await
    );

    let created: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(created["repo_id"], repo_id);
    assert_eq!(created["encrypted"], true);
    assert_eq!(created["enc_version"], 2);
    assert_eq!(created["pwd_hash"], derived);
    assert_eq!(created["pwd_hash_algo"], pwd_hash::ALGO_PBKDF2_SHA256);
    assert!(
        created.get("magic").is_none(),
        "a pwd_hash library has no magic at all: {created}"
    );
    let random_key = created["random_key"].as_str().unwrap().to_string();

    // download-info is what the client copies into the clone task's
    // `more_info`; the clone fails without `pwd_hash_algo`.
    let resp = f.client.download_info(&f.api_token, &repo_id).await;
    assert_eq!(resp.status(), 200);
    let info: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(info["pwd_hash"], derived);
    assert_eq!(info["pwd_hash_algo"], pwd_hash::ALGO_PBKDF2_SHA256);
    assert_eq!(info["random_key"], random_key);
    assert!(
        info["magic"].is_null(),
        "download-info must not offer a usable magic for a pwd_hash library: {info}"
    );

    // The server can verify the password (Android and the web UI rely on this;
    // the desktop verifies locally against the pwd_hash it was handed).
    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &repo_id, password)
        .await;
    assert_eq!(
        resp.status(),
        200,
        "the correct password must unlock the library"
    );
    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &repo_id, "not-the-password")
        .await;
    assert_eq!(
        resp.status(),
        440,
        "a wrong password must answer 440 (passwd required), not 200"
    );
}

/// The commit JSON of a `pwd_hash` library carries the triple and **no** `magic`
/// (`seaf_commit_to_data`), which is what an official client reads back into its
/// own repo object.
#[tokio::test]
async fn pwd_hash_commit_carries_the_verifier_and_no_magic() {
    let f = TestFixture::new().await;
    let password = "commit-pwd-hash-password";
    let repo_id = uuid::Uuid::new_v4().to_string();

    let resp = create_pwd_hash_repo_via_desktop_payload(
        &f,
        &repo_id,
        password,
        pwd_hash::ALGO_PBKDF2_SHA256,
        None,
    )
    .await;
    assert_eq!(resp.status(), 200, "create failed: {:?}", resp.text().await);

    let sync_token = common::get_sync_token(&f.client, &f.api_token, &repo_id).await;
    let empty = "0000000000000000000000000000000000000000";
    let resp = f.client.get_commit(&sync_token, &repo_id, empty).await;
    assert_eq!(resp.status(), 200);
    let commit: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(commit["encrypted"], "true");
    assert_eq!(commit["enc_version"], 2);
    assert_eq!(commit["pwd_hash_algo"], pwd_hash::ALGO_PBKDF2_SHA256);
    assert!(
        commit.get("magic").is_none(),
        "upstream writes `magic` only when `!pwd_hash`: {commit}"
    );
    assert_eq!(commit["pwd_hash"].as_str().unwrap().len(), 64);
}

/// A client that sends `pwd_hash` *and* a valid `magic` must end up with the
/// `pwd_hash` only: storing both would make a client verify the password
/// against a `magic` the server then omits from commits.
#[tokio::test]
async fn pwd_hash_create_drops_a_client_supplied_magic() {
    let f = TestFixture::new().await;
    let password = "both-verifiers";
    let repo_id = uuid::Uuid::new_v4().to_string();
    let magic = key_derivation::generate_magic(&repo_id, password, 2, "").unwrap();
    let random_key = key_derivation::generate_random_key_for_repo(password, 2, "").unwrap();
    let derived = pwd_hash::derive_pwd_hash(
        &repo_id,
        password,
        2,
        "",
        pwd_hash::ALGO_ARGON2ID,
        Some("2,4096,1"),
    )
    .unwrap();

    let resp = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{}/api2/repos/", f.server.base_url))
        .bearer_auth(&f.api_token)
        .form(&[
            ("name", "both"),
            ("enc_version", "2"),
            ("repo_id", repo_id.as_str()),
            ("magic", magic.as_str()),
            ("random_key", random_key.as_str()),
            ("pwd_hash_algo", pwd_hash::ALGO_ARGON2ID),
            ("pwd_hash_params", "2,4096,1"),
            ("pwd_hash", derived.as_str()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "create failed: {:?}", resp.text().await);

    let created: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(created["pwd_hash"], derived);
    assert!(
        created.get("magic").is_none(),
        "the client-supplied magic must be dropped: {created}"
    );
    let resp = f
        .client
        .set_repo_password_v2(&f.api_token, &repo_id, password)
        .await;
    assert_eq!(resp.status(), 200);
}

/// A lone `pwd_hash` without an algorithm is ignored, exactly as upstream does
/// (`create_repo_common()` reads nothing from `crypt_info` unless
/// `pwd_hash_algo` is set) — the library stays a `magic` library.
#[tokio::test]
async fn pwd_hash_without_an_algorithm_is_ignored() {
    let f = TestFixture::new().await;
    let password = "lone-hash";
    let repo_id = uuid::Uuid::new_v4().to_string();
    let magic = key_derivation::generate_magic(&repo_id, password, 2, "").unwrap();
    let random_key = key_derivation::generate_random_key_for_repo(password, 2, "").unwrap();

    let resp = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{}/api2/repos/", f.server.base_url))
        .bearer_auth(&f.api_token)
        .form(&[
            ("name", "lone-hash"),
            ("enc_version", "2"),
            ("repo_id", repo_id.as_str()),
            ("magic", magic.as_str()),
            ("random_key", random_key.as_str()),
            ("pwd_hash", "d".repeat(64).as_str()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "create failed: {:?}", resp.text().await);

    let created: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(created["magic"], magic);
    assert!(
        created.get("pwd_hash").is_none(),
        "an unusable verifier must not be stored: {created}"
    );
    let resp = f
        .client
        .set_repo_password_v2(&f.api_token, &repo_id, password)
        .await;
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn pwd_hash_algo_unknown_is_rejected() {
    let f = TestFixture::new().await;

    // The clients compare the algorithm verbatim, so anything outside the two
    // seafile spells is "Unsupported encryption algothrims" upstream.
    for algo in ["PBKDF2", "pbkdf2", "scrypt"] {
        let repo_id = uuid::Uuid::new_v4().to_string();
        let resp = create_pwd_hash_repo_via_desktop_payload(&f, &repo_id, "pw", algo, None).await;
        assert_eq!(
            resp.status(),
            400,
            "'{algo}' must be rejected, body={:?}",
            resp.text().await
        );
    }
}

#[tokio::test]
async fn pwd_hash_length_and_hexness_are_enforced() {
    let f = TestFixture::new().await;

    for bad in [
        "d".repeat(63),
        "d".repeat(65),
        "z".repeat(64),
        String::new(),
    ] {
        let repo_id = uuid::Uuid::new_v4().to_string();
        let random_key = key_derivation::generate_random_key_for_repo("pw", 2, "").unwrap();
        let resp = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{}/api2/repos/", f.server.base_url))
            .bearer_auth(&f.api_token)
            .form(&[
                ("name", "bad-hash"),
                ("enc_version", "2"),
                ("repo_id", repo_id.as_str()),
                ("random_key", random_key.as_str()),
                ("pwd_hash_algo", pwd_hash::ALGO_PBKDF2_SHA256),
                ("pwd_hash", bad.as_str()),
            ])
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            400,
            "a {}-char pwd_hash must be rejected",
            bad.len()
        );
    }
}

/// Parameters are replayed on every later password check, so an unbounded value
/// is a resource-exhaustion primitive rather than a configuration choice. The
/// creation policy additionally refuses values no official client sends, even when
/// they are only "expensive" rather than absurd.
#[tokio::test]
async fn pwd_hash_params_must_be_within_bounds() {
    let f = TestFixture::new().await;
    let cases = [
        (pwd_hash::ALGO_ARGON2ID, "2,4294967295,8"),
        (pwd_hash::ALGO_ARGON2ID, "9999999,4096,1"),
        (pwd_hash::ALGO_PBKDF2_SHA256, "999999999999"),
        // Expensive but representable: these used to be accepted and made one
        // password check cost tens of CPU seconds (or a gigabyte of memory).
        (pwd_hash::ALGO_PBKDF2_SHA256, "50000000"),
        (pwd_hash::ALGO_ARGON2ID, "2,1048576,1"),
        // Just above the policy ceiling.
        (pwd_hash::ALGO_PBKDF2_SHA256, "1000001"),
        (pwd_hash::ALGO_ARGON2ID, "8,262144,1"),
    ];
    for (algo, params) in cases {
        let repo_id = uuid::Uuid::new_v4().to_string();
        let resp =
            create_pwd_hash_repo_via_desktop_payload(&f, &repo_id, "pw", algo, Some(params)).await;
        assert_eq!(
            resp.status(),
            400,
            "{algo} with params '{params}' must be rejected, body={:?}",
            resp.text().await
        );
    }
}

/// A bare `passwd` is hashed by the **server**, and the configured algorithm replaces `magic`
/// entirely (seahub passes `ENCRYPTED_LIBRARY_PWD_HASH_ALGO` into `create_repo`).
#[tokio::test]
async fn bare_passwd_creation_uses_the_configured_pwd_hash_algo() {
    let f = TestFixture::new_with_encrypted_library_config(|cfg| {
        cfg.encrypted_library_pwd_hash_algo = Some(pwd_hash::ALGO_PBKDF2_SHA256.to_string());
    })
    .await;
    let password = "android-password";

    let resp = f
        .client
        .create_repo_multipart_with_passwd(&f.api_token, "android", password)
        .await;
    assert_eq!(resp.status(), 200, "create failed: {:?}", resp.text().await);

    let created: serde_json::Value = resp.json().await.unwrap();
    let repo_id = created["repo_id"].as_str().unwrap().to_string();
    assert_eq!(created["encrypted"], true);
    assert_eq!(created["pwd_hash_algo"], pwd_hash::ALGO_PBKDF2_SHA256);
    assert!(
        created.get("magic").is_none(),
        "the configured algorithm replaces magic: {created}"
    );
    // No `params` were configured, so the field is absent and clients fall back
    // to the algorithm's default — exactly what upstream's SQL NULL achieves.
    assert!(
        created.get("pwd_hash_params").is_none(),
        "unconfigured params must stay absent: {created}"
    );

    let expected = pwd_hash::derive_pwd_hash(
        &repo_id,
        password,
        2,
        "",
        pwd_hash::ALGO_PBKDF2_SHA256,
        None,
    )
    .unwrap();
    assert_eq!(created["pwd_hash"], expected);

    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &repo_id, password)
        .await;
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn bare_passwd_creation_honours_argon2id_and_its_params() {
    let f = TestFixture::new_with_encrypted_library_config(|cfg| {
        cfg.encrypted_library_pwd_hash_algo = Some(pwd_hash::ALGO_ARGON2ID.to_string());
        // Small enough to keep the test quick; the default `2,102400,8` is
        // covered by the golden-vector unit test.
        cfg.encrypted_library_pwd_hash_params = Some("2,4096,1".to_string());
    })
    .await;
    let password = "android-argon2";

    let resp = f
        .client
        .create_repo_multipart_with_passwd(&f.api_token, "android-argon2", password)
        .await;
    assert_eq!(resp.status(), 200, "create failed: {:?}", resp.text().await);

    let created: serde_json::Value = resp.json().await.unwrap();
    let repo_id = created["repo_id"].as_str().unwrap().to_string();
    assert_eq!(created["pwd_hash_algo"], pwd_hash::ALGO_ARGON2ID);
    assert_eq!(created["pwd_hash_params"], "2,4096,1");
    assert!(created.get("magic").is_none());

    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &repo_id, password)
        .await;
    assert_eq!(resp.status(), 200, "argon2id verification must work");
    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &repo_id, "wrong")
        .await;
    assert_eq!(resp.status(), 440);
}

/// Rotating a `pwd_hash` library's password regenerates the verifier with the
/// same algorithm and leaves `magic` empty.
#[tokio::test]
async fn change_password_regenerates_pwd_hash() {
    let f = TestFixture::new().await;
    let old_password = "old-password";
    let new_password = "new-password";
    let repo_id = uuid::Uuid::new_v4().to_string();

    let resp = create_pwd_hash_repo_via_desktop_payload(
        &f,
        &repo_id,
        old_password,
        pwd_hash::ALGO_PBKDF2_SHA256,
        Some("2000"),
    )
    .await;
    assert_eq!(resp.status(), 200, "create failed: {:?}", resp.text().await);
    let before: serde_json::Value = resp.json().await.unwrap();

    let resp = f
        .client
        .change_repo_password(&f.api_token, &repo_id, old_password, new_password)
        .await;
    assert_eq!(resp.status(), 200, "change failed: {:?}", resp.text().await);

    let after: serde_json::Value = f
        .client
        .get_repo(&f.api_token, &repo_id)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(after["pwd_hash_algo"], pwd_hash::ALGO_PBKDF2_SHA256);
    assert_eq!(after["pwd_hash_params"], "2000");
    assert_ne!(
        after["pwd_hash"], before["pwd_hash"],
        "the verifier must be regenerated for the new password"
    );
    assert!(
        after.get("magic").is_none(),
        "rotation must not introduce a magic: {after}"
    );

    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &repo_id, old_password)
        .await;
    assert_eq!(resp.status(), 440, "the old password must stop working");
    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &repo_id, new_password)
        .await;
    assert_eq!(resp.status(), 200, "the new password must work");
}

/// A `pwd_hash` library has no magic, so upstream fails `?op=checkpassword` too; nanofile
/// answers 400 rather than pretending to check. No official client calls this endpoint.
#[tokio::test]
async fn pwd_hash_library_checkpassword_reports_missing_magic() {
    let f = TestFixture::new().await;
    let repo_id = uuid::Uuid::new_v4().to_string();
    let resp = create_pwd_hash_repo_via_desktop_payload(
        &f,
        &repo_id,
        "pw",
        pwd_hash::ALGO_PBKDF2_SHA256,
        None,
    )
    .await;
    assert_eq!(resp.status(), 200, "create failed: {:?}", resp.text().await);

    let resp = f
        .client
        .check_repo_password_v2(&f.api_token, &repo_id, &"a".repeat(64))
        .await;
    assert_eq!(resp.status(), 400);
}

async fn table_row_count(f: &TestFixture, table: &str) -> i64 {
    let row = f
        .server
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            format!("SELECT COUNT(*) AS c FROM {table}"),
        ))
        .await
        .unwrap()
        .unwrap();
    row.try_get::<i64>("", "c").unwrap()
}

fn file_count_under(dir: &std::path::Path) -> usize {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                total += 1;
            }
        }
    }
    total
}

/// Creating a sub-library copies blocks and FS objects verbatim and marks the
/// new library as plaintext. From an encrypted source that would hand out a
/// library full of ciphertext, so the service refuses before creating any repo,
/// member, object or block.
#[tokio::test]
async fn sub_repo_from_encrypted_source_is_rejected_without_writes() {
    let f = TestFixture::new().await;
    let enc_repo_id = create_encrypted_repo(&f, "enc-lib", "test-password").await;

    let resp = f
        .client
        .set_repo_password_v21(&f.api_token, &enc_repo_id, "test-password")
        .await;
    assert_eq!(resp.status(), 200, "set-password failed");
    let resp = f
        .client
        .create_dir(&f.api_token, &enc_repo_id, "/sub")
        .await;
    assert_eq!(resp.status(), 201);
    let payload = b"secret plaintext in an encrypted library".repeat(4);
    let resp = f
        .client
        .upload_file(&f.api_token, &enc_repo_id, "/sub", "inside.txt", &payload)
        .await;
    assert_eq!(
        resp.status(),
        200,
        "upload to the encrypted source failed: {}",
        resp.text().await.unwrap_or_default()
    );
    // The source itself is healthy: its download decrypts to the plaintext.
    let resp = f
        .client
        .download_file(&f.api_token, &enc_repo_id, "/sub/inside.txt")
        .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), payload.as_slice());

    let repos_before = table_row_count(&f, "repos").await;
    let members_before = table_row_count(&f, "repo_members").await;
    let objects_before = table_row_count(&f, "fs_objects").await;
    let blocks_before = file_count_under(&f.server.block_dir);

    let resp = f
        .client
        .get(
            &format!("/api2/repos/{enc_repo_id}/dir/sub_repo/?p=/sub"),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(
        resp.status(),
        400,
        "creating a sub-library from an encrypted source must be refused"
    );
    let body: serde_json::Value = resp.json().await.unwrap();
    let message = body["error_msg"].as_str().unwrap_or_default();
    assert!(
        message.to_ascii_lowercase().contains("encrypted"),
        "the refusal must name the encryption constraint: {body}"
    );

    assert_eq!(
        table_row_count(&f, "repos").await,
        repos_before,
        "no new repository may be created"
    );
    assert_eq!(
        table_row_count(&f, "repo_members").await,
        members_before,
        "no member row for a refused sub-library may be created"
    );
    assert_eq!(
        table_row_count(&f, "fs_objects").await,
        objects_before,
        "no FS object may be copied"
    );
    assert_eq!(
        file_count_under(&f.server.block_dir),
        blocks_before,
        "no block file may be copied"
    );

    // The source remains intact and readable.
    let resp = f
        .client
        .download_file(&f.api_token, &enc_repo_id, "/sub/inside.txt")
        .await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), payload.as_slice());
}
