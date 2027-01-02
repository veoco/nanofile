//! User administration: the seahub `/api/v2.1/admin/users/` API, the password
//! policy and the web UI's own create form.

use crate::common;

use common::TestServer;
use sea_orm::PaginatorTrait;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::json;
use std::io::Write;

async fn admin_token(server: &TestServer, email: &str, password: &str) -> String {
    let resp = server.client().login(email, password).await;
    assert_eq!(resp.status(), 200, "admin login failed");
    resp.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .expect("login token")
        .to_string()
}

async fn find_user(server: &TestServer, email: &str) -> infra::entity::user::Model {
    infra::entity::user::Entity::find()
        .filter(infra::entity::user::Column::Email.eq(email))
        .one(&*server.db)
        .await
        .expect("query user")
        .expect("user row")
}

#[tokio::test]
async fn admin_api_create_user_rejects_a_password_below_the_policy() {
    let server = TestServer::start().await;
    common::create_test_admin(&server.db, "root@example.com", "password123").await;
    let token = admin_token(&server, "root@example.com", "password123").await;

    let weak = server
        .client()
        .post_json(
            "/api/v2.1/admin/users/",
            Some(&token),
            &json!({"email": "weak@example.com", "password": "short"}),
        )
        .await;
    assert_eq!(
        weak.status(),
        400,
        "the default minimum length is 8 characters"
    );

    let accepted = server
        .client()
        .post_json(
            "/api/v2.1/admin/users/",
            Some(&token),
            &json!({"email": "ok@example.com", "password": "password123"}),
        )
        .await;
    assert_eq!(
        accepted.status(),
        200,
        "a policy-compliant password must be accepted"
    );
}

/// The seahub-shaped surface: list envelope, email-addressed single user, add,
/// partial update and delete.
#[tokio::test]
async fn admin_api_user_crud_uses_the_seahub_shape() {
    let server = TestServer::start().await;
    common::create_test_admin(&server.db, "root@example.com", "password123").await;
    let token = admin_token(&server, "root@example.com", "password123").await;
    let client = server.client();

    let created = client
        .post_json(
            "/api/v2.1/admin/users/",
            Some(&token),
            &json!({
                "email": "user@example.com",
                "password": "password123",
                "name": "User",
                "is_staff": false,
                "is_active": true,
            }),
        )
        .await;
    assert_eq!(created.status(), 200, "add user failed");
    let created: serde_json::Value = created.json().await.unwrap();
    assert_eq!(created["email"], "user@example.com");
    assert_eq!(created["name"], "User");
    assert_eq!(created["is_staff"], false);
    assert_eq!(created["is_active"], true);
    assert_eq!(created["role"], "default");
    assert!(
        created["create_time"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "create_time must be an ISO timestamp: {created}"
    );
    assert!(
        created["quota_total"].is_i64(),
        "quota_total is bytes, or -1 when unlimited: {created}"
    );

    // The service reports the duplicate as a conflict; the seahub-shaped API
    // still answers 400 with the message the handler formats.
    let duplicate = client
        .post_json(
            "/api/v2.1/admin/users/",
            Some(&token),
            &json!({"email": "user@example.com", "password": "password123"}),
        )
        .await;
    assert_eq!(
        duplicate.status(),
        400,
        "a duplicate email must be a bad request on the admin API"
    );
    let duplicate: serde_json::Value = duplicate.json().await.unwrap();
    assert_eq!(
        duplicate["error_msg"], "User user@example.com already exists.",
        "the duplicate answer must keep the seahub message"
    );

    let list = client.get("/api/v2.1/admin/users/", Some(&token)).await;
    assert_eq!(list.status(), 200, "list users failed");
    let list: serde_json::Value = list.json().await.unwrap();
    assert_eq!(list["total_count"], 2, "admin + created user");
    assert!(
        list["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["email"] == "user@example.com"),
        "the created user must be listed: {list}"
    );

    let single = client
        .get("/api/v2.1/admin/users/user@example.com/", Some(&token))
        .await;
    assert_eq!(single.status(), 200, "single user by email failed");

    let updated = client
        .put_json(
            "/api/v2.1/admin/users/user@example.com/",
            Some(&token),
            &json!({"is_active": false, "quota_total": 10, "name": "Renamed"}),
        )
        .await;
    assert_eq!(updated.status(), 200, "update failed");
    let updated: serde_json::Value = updated.json().await.unwrap();
    assert_eq!(updated["is_active"], false);
    assert_eq!(updated["name"], "Renamed");
    assert_eq!(
        updated["quota_total"],
        10 * 1024 * 1024,
        "quota_total is sent in MB and answered in bytes"
    );

    // A deactivated account cannot sign in any more.
    let login = client.login("user@example.com", "password123").await;
    assert_ne!(
        login.status(),
        200,
        "a deactivated account must not sign in"
    );

    let deleted = client
        .delete("/api/v2.1/admin/users/user@example.com/", Some(&token))
        .await;
    assert_eq!(deleted.status(), 200, "delete failed");
    let body: serde_json::Value = deleted.json().await.unwrap();
    assert_eq!(body["success"], true);

    let gone = client
        .get("/api/v2.1/admin/users/user@example.com/", Some(&token))
        .await;
    assert_eq!(gone.status(), 404, "the deleted user must be gone");
}

#[tokio::test]
async fn admin_api_rejects_non_admins_and_anonymous_callers() {
    let server = TestServer::start().await;
    common::create_test_admin(&server.db, "root@example.com", "password123").await;
    common::create_test_user(&server.db, "plain@example.com", "password123").await;
    let plain = admin_token(&server, "plain@example.com", "password123").await;
    let client = server.client();

    let denied = client.get("/api/v2.1/admin/users/", Some(&plain)).await;
    assert_eq!(denied.status(), 403, "a normal account is not an admin");

    let anonymous = client.get("/api/v2.1/admin/users/", None).await;
    assert_eq!(anonymous.status(), 401, "the API requires a credential");
}

#[tokio::test]
async fn sysadmin_create_user_rejects_a_password_below_the_policy() {
    let server = TestServer::start().await;
    common::create_test_admin(&server.db, "root@example.com", "password123").await;
    let client = common::web::ui_login(&server, "root@example.com", "password123").await;
    let (status, html) = common::web::page(&server, &client, "/sysadmin/users/").await;
    assert_eq!(status, 200);
    let csrf = common::web::csrf_of(&html);

    let resp = client
        .post(format!("{}/sysadmin/users/create/", server.base_url))
        .form(&[
            ("email", "weak@example.com"),
            ("password", "short"),
            ("csrf_token", csrf.as_str()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "the page re-renders with an error banner"
    );
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("Password must be at least 8 characters long."),
        "the banner must name the policy: {body}"
    );
}

/// AUD-SEC-01: a rejected update must not apply any field. The old handler wrote
/// `is_staff`/`is_active`/quota before it validated the password, so a 400 could
/// still promote or deactivate the account.
#[tokio::test]
async fn admin_update_weak_password_has_no_side_effects() {
    let server = TestServer::start().await;
    common::create_test_admin(&server.db, "root@example.com", "password123").await;
    common::create_test_user(&server.db, "user@example.com", "password123").await;
    let admin = admin_token(&server, "root@example.com", "password123").await;
    let user = admin_token(&server, "user@example.com", "password123").await;
    let client = server.client();
    let before = find_user(&server, "user@example.com").await;

    // Weak password combined with promotion, deactivation, a quota change and a
    // rename: every field must be rejected together.
    let rejected = client
        .put_json(
            "/api/v2.1/admin/users/user@example.com/",
            Some(&admin),
            &json!({
                "password": "short",
                "is_staff": true,
                "is_active": false,
                "quota_total": 42,
                "name": "Renamed",
            }),
        )
        .await;
    assert_eq!(rejected.status(), 400, "a weak password must be rejected");

    let row = find_user(&server, "user@example.com").await;
    assert!(!row.is_admin, "400 must not promote the account");
    assert!(row.is_active, "400 must not deactivate the account");
    assert_eq!(row.storage_quota, None, "400 must not change the quota");
    assert_eq!(row.display_name, None, "400 must not change the name");
    assert_eq!(
        row.password_hash, before.password_hash,
        "400 must not change the password hash"
    );

    // The account keeps its old permissions and its old token keeps working.
    assert_eq!(
        client
            .get("/api/v2.1/admin/users/", Some(&user))
            .await
            .status(),
        403,
        "the user must not have been promoted"
    );
    assert_eq!(
        client
            .get("/api2/account/info/", Some(&user))
            .await
            .status(),
        200,
        "the old token must still authenticate an active account"
    );
    assert_eq!(
        client
            .login("user@example.com", "password123")
            .await
            .status(),
        200,
        "the old password must still work"
    );
}

/// AUD-SEC-01: invalid quota/name/bool fields are rejected before any write, and
/// a valid combined edit commits all fields together.
#[tokio::test]
async fn admin_update_validates_every_field_before_writing() {
    let server = TestServer::start().await;
    common::create_test_admin(&server.db, "root@example.com", "password123").await;
    common::create_test_user(&server.db, "user@example.com", "password123").await;
    let admin = admin_token(&server, "root@example.com", "password123").await;
    let client = server.client();

    for body in [
        json!({"is_staff": true, "quota_total": -1}),
        json!({"is_staff": true, "name": "bad/name"}),
        json!({"is_staff": true, "is_active": "definitely-not-a-bool"}),
        json!({"is_staff": true, "role": "superuser"}),
    ] {
        let resp = client
            .put_json(
                "/api/v2.1/admin/users/user@example.com/",
                Some(&admin),
                &body,
            )
            .await;
        assert_eq!(
            resp.status(),
            400,
            "invalid update must be rejected: {body}"
        );
        let row = find_user(&server, "user@example.com").await;
        assert!(
            !row.is_admin,
            "no field may be written on rejection: {body}"
        );
    }

    let accepted = client
        .put_json(
            "/api/v2.1/admin/users/user@example.com/",
            Some(&admin),
            &json!({
                "password": "newpassword123",
                "is_staff": true,
                "quota_total": 12,
                "name": "Renamed",
            }),
        )
        .await;
    assert_eq!(
        accepted.status(),
        200,
        "a valid combined update must succeed"
    );
    let body: serde_json::Value = accepted.json().await.unwrap();
    assert_eq!(body["is_staff"], true);
    assert_eq!(body["name"], "Renamed");
    assert_eq!(body["quota_total"], 12 * 1024 * 1024);

    let row = find_user(&server, "user@example.com").await;
    assert!(row.is_admin);
    assert_eq!(row.storage_quota, Some(12 * 1024 * 1024));
    assert_eq!(row.display_name.as_deref(), Some("Renamed"));
    assert_ne!(
        client
            .login("user@example.com", "password123")
            .await
            .status(),
        200,
        "the old password must stop working"
    );
    assert_eq!(
        client
            .login("user@example.com", "newpassword123")
            .await
            .status(),
        200,
        "the new password must work"
    );
}

/// Mint an API key for a user; returns its one-time plaintext.
async fn create_api_key(server: &TestServer, token: &str) -> String {
    let resp = server
        .client()
        .post_json(
            "/api/keys/",
            Some(token),
            &json!({
                "name": "matrix",
                "capabilities": ["library.read"],
                "all_repos": true,
                "expires_in_days": 7,
            }),
        )
        .await;
    assert_eq!(resp.status(), 200, "API key creation failed");
    resp.json::<serde_json::Value>().await.unwrap()["key"]
        .as_str()
        .expect("plaintext key")
        .to_string()
}

/// Create a private library with the given token and return `(repo_id, sync_token)`.
async fn repo_and_sync_token(server: &TestServer, token: &str, name: &str) -> (String, String) {
    let client = server.client();
    let resp = client.create_repo(token, name).await;
    assert_eq!(resp.status(), 200, "library creation failed");
    let repo_id = resp.json::<serde_json::Value>().await.unwrap()["id"]
        .as_str()
        .expect("repo id")
        .to_string();
    let resp = client
        .get(&format!("/api2/repo-tokens/?repos={repo_id}"), Some(token))
        .await;
    assert_eq!(resp.status(), 200, "repo-tokens failed");
    let sync_token = resp.json::<serde_json::Value>().await.unwrap()[&repo_id]
        .as_str()
        .expect("sync token")
        .to_string();
    (repo_id, sync_token)
}

/// A cookie-holding browser logged in through the real Web form.
async fn browser_session(server: &TestServer, email: &str, password: &str) -> reqwest::Client {
    let browser = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .cookie_store(true)
        .build()
        .unwrap();
    let resp = browser
        .post(format!("{}/accounts/login/", server.base_url))
        .form(&[("email", email), ("password", password)])
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_redirection(), "web login failed");
    browser
}

/// D-12: an administrator resetting a password must revoke every credential the
/// target account held, on every credential family: API token, API key, sync
/// token and browser session. The new password must work and the old one must not.
#[tokio::test]
async fn admin_password_change_revokes_every_target_credential() {
    let server = TestServer::start().await;
    common::create_test_admin(&server.db, "root@example.com", "password123").await;
    common::create_test_user(&server.db, "victim@example.com", "password123").await;
    let admin = admin_token(&server, "root@example.com", "password123").await;
    let client = server.client();

    let victim_token = admin_token(&server, "victim@example.com", "password123").await;
    let api_key = create_api_key(&server, &victim_token).await;
    let (repo_id, sync_token) = repo_and_sync_token(&server, &victim_token, "victim-lib").await;
    let browser = browser_session(&server, "victim@example.com", "password123").await;

    // Every credential works before the reset.
    assert_eq!(
        client
            .get("/api2/account/info/", Some(&victim_token))
            .await
            .status(),
        200
    );
    assert_eq!(
        client.get("/api2/repos/", Some(&api_key)).await.status(),
        200
    );
    assert_eq!(
        client.get_head_commit(&sync_token, &repo_id).await.status(),
        200
    );
    assert_eq!(
        browser
            .get(format!("{}/libraries/", server.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let reset = client
        .put_json(
            "/api/v2.1/admin/users/victim@example.com/",
            Some(&admin),
            &json!({"password": "newpassword123"}),
        )
        .await;
    assert_eq!(reset.status(), 200, "admin password reset failed");

    assert_eq!(
        client
            .get("/api2/account/info/", Some(&victim_token))
            .await
            .status(),
        401,
        "the old API token must be revoked by an admin password reset"
    );
    assert_eq!(
        client.get("/api2/repos/", Some(&api_key)).await.status(),
        401,
        "the old API key must be revoked by an admin password reset"
    );
    let sync = client.get_head_commit(&sync_token, &repo_id).await;
    assert!(
        matches!(sync.status().as_u16(), 401 | 403),
        "the old sync token must be revoked, got {}",
        sync.status()
    );
    assert_eq!(
        browser
            .get(format!("{}/libraries/", server.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        303,
        "the old browser session must be sent back to the login page"
    );
    assert_ne!(
        client
            .login("victim@example.com", "password123")
            .await
            .status(),
        200,
        "the old password must stop working"
    );
    assert_eq!(
        client
            .login("victim@example.com", "newpassword123")
            .await
            .status(),
        200,
        "the new password must work"
    );
}

/// D-12: the last active administrator cannot demote, deactivate or delete
/// itself. With a second active administrator the operations become available
/// again, and the last remaining administrator is protected once more.
#[tokio::test]
async fn last_active_admin_cannot_lock_the_server() {
    let server = TestServer::start().await;
    common::create_test_admin(&server.db, "root@example.com", "password123").await;
    let client = server.client();
    let root = admin_token(&server, "root@example.com", "password123").await;

    let demote = client
        .put_json(
            "/api/v2.1/admin/users/root@example.com/",
            Some(&root),
            &json!({"is_staff": false}),
        )
        .await;
    assert_eq!(
        demote.status(),
        400,
        "the last admin must not demote itself"
    );
    let deactivate = client
        .put_json(
            "/api/v2.1/admin/users/root@example.com/",
            Some(&root),
            &json!({"is_active": false}),
        )
        .await;
    assert_eq!(
        deactivate.status(),
        400,
        "the last admin must not deactivate itself"
    );
    let delete = client
        .delete("/api/v2.1/admin/users/root@example.com/", Some(&root))
        .await;
    assert_eq!(
        delete.status(),
        400,
        "the last admin must not delete itself"
    );

    let row = find_user(&server, "root@example.com").await;
    assert!(row.is_admin && row.is_active, "the admin must be unchanged");
    assert_eq!(
        client
            .get("/api/v2.1/admin/users/", Some(&root))
            .await
            .status(),
        200,
        "the sole remaining admin must still be able to administer"
    );

    let created = client
        .post_json(
            "/api/v2.1/admin/users/",
            Some(&root),
            &json!({
                "email": "second@example.com",
                "password": "password123",
                "is_staff": true,
            }),
        )
        .await;
    assert_eq!(created.status(), 200, "creating a second admin failed");
    let second = admin_token(&server, "second@example.com", "password123").await;

    // With two active admins, one can step down...
    let demote = client
        .put_json(
            "/api/v2.1/admin/users/root@example.com/",
            Some(&root),
            &json!({"is_staff": false}),
        )
        .await;
    assert_eq!(
        demote.status(),
        200,
        "demotion must work with a second admin"
    );
    assert_eq!(
        client
            .get("/api/v2.1/admin/users/", Some(&root))
            .await
            .status(),
        403,
        "the demoted account must lose admin access"
    );

    // ...and the remaining admin is protected as the last one.
    let last_deactivate = client
        .put_json(
            "/api/v2.1/admin/users/second@example.com/",
            Some(&second),
            &json!({"is_active": false}),
        )
        .await;
    assert_eq!(
        last_deactivate.status(),
        400,
        "the last remaining admin must be protected"
    );
    let last_delete = client
        .delete("/api/v2.1/admin/users/second@example.com/", Some(&second))
        .await;
    assert_eq!(
        last_delete.status(),
        400,
        "the last remaining admin must not be deletable"
    );

    // Another administrator may remove the last admin only after making a
    // replacement: promote root back, then second can delete itself.
    let promote = client
        .put_json(
            "/api/v2.1/admin/users/root@example.com/",
            Some(&second),
            &json!({"is_staff": true}),
        )
        .await;
    assert_eq!(promote.status(), 200);
    let self_delete = client
        .delete("/api/v2.1/admin/users/second@example.com/", Some(&second))
        .await;
    assert_eq!(
        self_delete.status(),
        200,
        "deleting self must work when another active admin remains"
    );
    assert_eq!(
        client
            .get("/api/v2.1/admin/users/", Some(&root))
            .await
            .status(),
        200,
        "the remaining admin must still administer"
    );
}

/// D-12: two administrators demoting each other at the same time must not leave
/// zero active administrators. Mutation serialization makes exactly one win.
#[tokio::test]
async fn concurrent_last_admin_demotions_leave_one_active_admin() {
    let server = TestServer::start().await;
    common::create_test_admin(&server.db, "a@example.com", "password123").await;
    common::create_test_admin(&server.db, "b@example.com", "password123").await;
    let client = server.client();
    let a = admin_token(&server, "a@example.com", "password123").await;
    let b = admin_token(&server, "b@example.com", "password123").await;

    let demote_b_body = json!({"is_staff": false});
    let demote_a_body = json!({"is_staff": false});
    let demote_b = client.put_json(
        "/api/v2.1/admin/users/b@example.com/",
        Some(&a),
        &demote_b_body,
    );
    let demote_a = client.put_json(
        "/api/v2.1/admin/users/a@example.com/",
        Some(&b),
        &demote_a_body,
    );
    let (first, second) = tokio::join!(demote_b, demote_a);
    let statuses = [first.status().as_u16(), second.status().as_u16()];
    assert_eq!(
        statuses.iter().filter(|status| **status == 200).count(),
        1,
        "exactly one concurrent demotion may succeed: {statuses:?}"
    );
    assert!(
        statuses.iter().any(|status| matches!(*status, 400 | 403)),
        "the losing demotion must be refused (last admin or no longer an admin): {statuses:?}"
    );

    let users = infra::entity::user::Entity::find()
        .all(&*server.db)
        .await
        .unwrap();
    let active_admins = users
        .iter()
        .filter(|user| user.is_admin && user.is_active && user.email_verified)
        .count();
    assert_eq!(
        active_admins, 1,
        "at least one active administrator must remain"
    );
}

/// D-12: deleting an account explicitly revokes its credentials and removes the
/// rows that are not cleaned by a foreign-key cascade, rather than relying on
/// the cascade or a later account-state check.
#[tokio::test]
async fn delete_user_revokes_credentials_and_clears_rows() {
    let server = TestServer::start().await;
    common::create_test_admin(&server.db, "root@example.com", "password123").await;
    common::create_test_user(&server.db, "victim@example.com", "password123").await;
    let admin = admin_token(&server, "root@example.com", "password123").await;
    let client = server.client();

    let victim_token = admin_token(&server, "victim@example.com", "password123").await;
    let api_key = create_api_key(&server, &victim_token).await;
    let (repo_id, sync_token) = repo_and_sync_token(&server, &victim_token, "victim-lib").await;
    let browser = browser_session(&server, "victim@example.com", "password123").await;
    let victim_id = find_user(&server, "victim@example.com").await.id;

    let deleted = client
        .delete("/api/v2.1/admin/users/victim@example.com/", Some(&admin))
        .await;
    assert_eq!(deleted.status(), 200, "delete failed");

    assert_eq!(
        client
            .get("/api2/account/info/", Some(&victim_token))
            .await
            .status(),
        401,
        "the deleted account's API token must not authenticate"
    );
    assert_eq!(
        client.get("/api2/repos/", Some(&api_key)).await.status(),
        401,
        "the deleted account's API key must not authenticate"
    );
    let sync = client.get_head_commit(&sync_token, &repo_id).await;
    assert!(
        sync.status() != 200,
        "the deleted account's sync token must not authenticate, got {}",
        sync.status()
    );
    assert_eq!(
        browser
            .get(format!("{}/libraries/", server.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        303,
        "the deleted account's browser session must be rejected"
    );
    assert_ne!(
        client
            .login("victim@example.com", "password123")
            .await
            .status(),
        200
    );

    assert_eq!(
        infra::entity::api_token::Entity::find()
            .filter(infra::entity::api_token::Column::UserId.eq(victim_id))
            .count(&*server.db)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        infra::entity::api_key::Entity::find()
            .filter(infra::entity::api_key::Column::UserId.eq(victim_id))
            .count(&*server.db)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        infra::entity::sync_token::Entity::find()
            .filter(infra::entity::sync_token::Column::UserId.eq(victim_id))
            .count(&*server.db)
            .await
            .unwrap(),
        0
    );
}

/// Write a minimal config for the `adduser` CLI pointing at a fresh SQLite file.
fn write_cli_config(dir: &std::path::Path) -> std::path::PathBuf {
    let forward = |name: &str| dir.join(name).display().to_string().replace('\\', "/");
    let config = format!(
        "[database]\nurl = \"sqlite:{}?mode=rwc\"\n\n[auth]\npassword_min_length = 12\n\
         require_strong_password = true\npassword_hash_iterations = 1000\n",
        forward("nanofile.db")
    );
    let path = dir.join("config.toml");
    std::fs::write(&path, config).expect("write config");
    path
}

/// Run `nanofile --config <config> adduser --email <email> --password-stdin [extra]`.
fn run_adduser(
    config: &std::path::Path,
    email: &str,
    password: &str,
    extra: &[&str],
) -> std::process::Output {
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_nanofile"))
        .arg("--config")
        .arg(config)
        .arg("adduser")
        .arg("--email")
        .arg(email)
        .arg("--password-stdin")
        .args(extra)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn nanofile adduser");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(format!("{password}\n").as_bytes())
        .expect("write password");
    child.wait_with_output().expect("wait for adduser")
}

async fn cli_user(dir: &std::path::Path, email: &str) -> Option<infra::entity::user::Model> {
    let url = format!(
        "sqlite:{}?mode=rwc",
        dir.join("nanofile.db")
            .display()
            .to_string()
            .replace('\\', "/")
    );
    let db = sea_orm::Database::connect(url).await.expect("open cli db");
    let user = infra::entity::user::Entity::find()
        .filter(infra::entity::user::Column::Email.eq(email))
        .one(&db)
        .await
        .expect("query cli user");
    db.close().await.expect("close cli db");
    user
}

/// D-12: `nanofile adduser` must enforce the configured password policy by
/// default. A weak password is refused before the account exists; the explicit
/// `--ignore-password-policy` flag is the only way past it and warns.
#[tokio::test]
async fn adduser_enforces_password_policy_unless_explicitly_overridden() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = write_cli_config(dir.path());

    let refused = run_adduser(&config, "weak@example.com", "short", &[]);
    assert!(
        !refused.status.success(),
        "a weak admin password must be refused: stdout={} stderr={}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("password policy") && stderr.contains("--ignore-password-policy"),
        "the refusal must explain the policy and the explicit escape hatch: {stderr}"
    );
    assert!(
        cli_user(dir.path(), "weak@example.com").await.is_none(),
        "a refused adduser must not create the account"
    );

    let forced = run_adduser(
        &config,
        "forced@example.com",
        "short",
        &["--ignore-password-policy"],
    );
    assert!(
        forced.status.success(),
        "the explicit flag must allow the account: stderr={}",
        String::from_utf8_lossy(&forced.stderr)
    );
    let stderr = String::from_utf8_lossy(&forced.stderr);
    assert!(
        stderr.contains("--ignore-password-policy") && stderr.contains("warning"),
        "overriding the policy must print a warning: {stderr}"
    );
    let user = cli_user(dir.path(), "forced@example.com")
        .await
        .expect("forced account exists");
    assert!(user.is_admin, "adduser creates an administrator by default");

    let accepted = run_adduser(
        &config,
        "strong@example.com",
        "longenough123",
        &["--regular"],
    );
    assert!(
        accepted.status.success(),
        "a policy-compliant password must be accepted: stderr={}",
        String::from_utf8_lossy(&accepted.stderr)
    );
    let user = cli_user(dir.path(), "strong@example.com")
        .await
        .expect("strong account exists");
    assert!(!user.is_admin, "--regular creates a non-admin account");
}
