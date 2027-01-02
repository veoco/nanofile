//! D-15: `auth.api_token_ttl_days` is a single positive lifetime.
//!
//! `0` used to mean "never expire" on API login, "one day" or "never" on the
//! Web path depending on remember-me, and "expires immediately" on the
//! invitation/client-login/client-sso handoffs. It is now rejected by config
//! validation and at startup; a positive value applies consistently to every
//! login path (with the unremembered Web session keeping its fixed one day).

use crate::common::{TestServer, create_test_user};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::json;
use server::service::auth::login::WebLogin;
use server::service::auth::token::hash_token;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TTL_DAYS: u64 = 7;
const TTL_SECS: i64 = 7 * 86_400;

async fn token_row(server: &TestServer, raw: &str) -> infra::entity::api_token::Model {
    infra::entity::api_token::Entity::find()
        .filter(infra::entity::api_token::Column::Token.eq(hash_token(raw)))
        .one(server.db.as_ref())
        .await
        .expect("query api_tokens")
        .expect("the token row must exist")
}

/// Extract the `seahub-session` cookie value and its optional `Max-Age`.
fn session_cookie(resp: &reqwest::Response) -> (String, Option<u64>) {
    for value in resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
    {
        if let Some(rest) = value.strip_prefix("seahub-session=") {
            let mut parts = rest.split(';');
            let token = parts.next().expect("cookie value").to_string();
            let max_age = parts.find_map(|attr| {
                attr.trim()
                    .strip_prefix("Max-Age=")
                    .and_then(|value| value.parse::<u64>().ok())
            });
            return (token, max_age);
        }
    }
    panic!("response did not set a seahub-session cookie");
}

fn no_redirect_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

fn setting_form(value: &str) -> server::settings::SettingsForm {
    server::settings::SettingsForm {
        values: [("auth.api_token_ttl_days".to_string(), value.to_string())]
            .into_iter()
            .collect(),
        secrets: Default::default(),
    }
}

/// `0` is rejected by `Config::validate`, by a settings save and at server
/// startup; a positive value remains valid and takes effect live.
#[tokio::test]
async fn zero_ttl_is_rejected_by_config_and_settings() {
    let mut config = infra::config::Config::default();
    assert_eq!(config.validate(), Ok(()), "the default must validate");
    config.auth.api_token_ttl_days = 0;
    let error = config.validate().expect_err("0 must be rejected");
    assert!(
        error.contains("api_token_ttl_days") && error.contains("at least 1"),
        "the error must name the field and the finite-lifetime rule: {error}"
    );
    config.auth.api_token_ttl_days = 1;
    assert_eq!(config.validate(), Ok(()), "1 day is a valid lifetime");

    let server = TestServer::start().await;
    let error = match server
        .state
        .settings
        .save(
            infra::settings::Section::Authentication,
            &setting_form("0"),
            None,
        )
        .await
    {
        Ok(_) => panic!("saving api_token_ttl_days = 0 must be rejected"),
        Err(error) => error,
    };
    assert!(
        matches!(error, base::error::AppError::BadRequest(ref message) if message.contains("api_token_ttl_days")),
        "a rejected save must be a 400 naming the field: {error:?}"
    );
    assert_eq!(
        server.state.config().auth.api_token_ttl_days,
        180,
        "a rejected save must not change the live value"
    );
    assert!(
        server
            .state
            .settings
            .row("auth.api_token_ttl_days")
            .is_none(),
        "a rejected value must not be stored"
    );

    let outcome = server
        .state
        .settings
        .save(
            infra::settings::Section::Authentication,
            &setting_form("30"),
            None,
        )
        .await
        .expect("a positive lifetime must save");
    assert!(
        outcome
            .changed
            .contains(&"auth.api_token_ttl_days".to_string())
    );
    assert_eq!(server.state.config().auth.api_token_ttl_days, 30);
}

/// The binary itself refuses to start a server with `api_token_ttl_days = 0`,
/// rather than starting with the old split semantics (the config validation is
/// advisory inside `run_server`, so startup has an explicit hard check).
#[tokio::test]
async fn server_refuses_to_start_with_zero_ttl() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir
        .path()
        .join("nanofile.db")
        .display()
        .to_string()
        .replace('\\', "/");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("ephemeral port");
    let port = listener.local_addr().unwrap().port();
    let config = format!(
        "[server]\naddr = \"127.0.0.1\"\nport = {port}\n\n[database]\nurl = \
         \"sqlite:{db}?mode=rwc\"\n\n[auth]\napi_token_ttl_days = 0\n"
    );
    let path = dir.path().join("config.toml");
    std::fs::write(&path, config).expect("write config");

    let mut child = Command::new(env!("CARGO_BIN_EXE_nanofile"))
        .arg("--config")
        .arg(&path)
        .arg("server")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn nanofile");
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll server") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let status = status.expect("a server configured with api_token_ttl_days = 0 must exit");
    assert!(!status.success(), "zero TTL must make startup fail");
    let output = child.wait_with_output().expect("collect server output");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("api_token_ttl_days") && stderr.contains("at least 1"),
        "startup must explain why 0 is refused: {stderr}"
    );
}

/// Every credential-minting path applies the same positive lifetime.
#[tokio::test]
async fn positive_ttl_applies_to_every_login_path() {
    let server = TestServer::start_with_auth_config(|auth| {
        auth.api_token_ttl_days = TTL_DAYS;
    })
    .await;
    let client = server.client();
    let base = server.base_url.clone();
    let user_id = create_test_user(server.db.as_ref(), "ttl@example.com", "password123").await;

    // 1. API login.
    let login = client.login("ttl@example.com", "password123").await;
    assert_eq!(login.status(), 200, "API login failed");
    let api_token = login.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .expect("token")
        .to_string();
    let row = token_row(&server, &api_token).await;
    assert_eq!(
        row.expires_at.expect("expiry") - row.created_at,
        TTL_SECS,
        "API login token must use the configured lifetime"
    );

    // 2. Web login without remember-me: fixed one day.
    let browser = no_redirect_client();
    let resp = browser
        .post(format!("{base}/accounts/login/"))
        .form(&[("email", "ttl@example.com"), ("password", "password123")])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "web login failed");
    let (token, max_age) = session_cookie(&resp);
    assert_eq!(
        max_age,
        Some(86_400),
        "unremembered Web session stays one day"
    );
    let row = token_row(&server, &token).await;
    assert_eq!(row.expires_at.expect("expiry") - row.created_at, 86_400);

    // 3. Web login with remember-me: the configured lifetime.
    let browser = no_redirect_client();
    let resp = browser
        .post(format!("{base}/accounts/login/"))
        .form(&[
            ("email", "ttl@example.com"),
            ("password", "password123"),
            ("remember_me", "1"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "remembered web login failed");
    let (token, max_age) = session_cookie(&resp);
    assert_eq!(max_age, Some(TTL_SECS as u64));
    let row = token_row(&server, &token).await;
    assert_eq!(row.expires_at.expect("expiry") - row.created_at, TTL_SECS);

    // 4. Invitation registration auto-login.
    let code = "ttl-invite-code-0123456789abcdef";
    server
        .repos
        .invitation_code
        .create(
            code.to_string(),
            Some("invited@example.com".to_string()),
            user_id,
            chrono::Utc::now().timestamp(),
        )
        .await
        .expect("seed invitation code");
    let invite_client = no_redirect_client();
    let resp = invite_client
        .post(format!("{base}/accounts/register/"))
        .form(&[
            ("email", "invited@example.com"),
            ("password1", "password123"),
            ("password2", "password123"),
            ("invitation_code", code),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "invitation registration failed");
    let (token, max_age) = session_cookie(&resp);
    assert_eq!(
        max_age,
        Some(TTL_SECS as u64),
        "invitation auto-login must use the configured lifetime"
    );
    let row = token_row(&server, &token).await;
    assert_eq!(row.expires_at.expect("expiry") - row.created_at, TTL_SECS);

    // 5. client-login handoff.
    let handoff = client
        .post_json("/api2/client-login/", Some(&api_token), &json!({}))
        .await;
    assert_eq!(handoff.status(), 200, "client-login token minting failed");
    let handoff = handoff.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .expect("handoff token")
        .to_string();
    let handoff_browser = no_redirect_client();
    let resp = handoff_browser
        .post(format!("{base}/client-login/"))
        .header("origin", &base)
        .form(&[("token", handoff.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "client-login confirmation failed");
    let (token, max_age) = session_cookie(&resp);
    assert_eq!(
        max_age,
        Some(TTL_SECS as u64),
        "client-login session must use the configured lifetime"
    );
    let row = token_row(&server, &token).await;
    assert_eq!(row.expires_at.expect("expiry") - row.created_at, TTL_SECS);

    // 6. client-sso completion.
    let created = client.post_form("/api2/client-sso-link/", None, &[]).await;
    assert_eq!(created.status(), 200, "SSO link creation failed");
    let link = created.json::<serde_json::Value>().await.unwrap()["link"]
        .as_str()
        .expect("link")
        .to_string();
    let sso_token = link
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .expect("token in link")
        .to_string();
    let sso = server.state.sso_service();
    sso.mark_accessed(&sso_token).await.expect("mark accessed");
    sso.complete_sso_link(&sso_token, "ttl@example.com")
        .await
        .expect("complete SSO link");
    let poll = client
        .get(&format!("/api2/client-sso-link/{sso_token}/"), None)
        .await;
    assert_eq!(poll.status(), 200, "SSO poll failed");
    let sso_api_token = poll.json::<serde_json::Value>().await.unwrap()["apiToken"]
        .as_str()
        .expect("apiToken")
        .to_string();
    let row = token_row(&server, &sso_api_token).await;
    assert_eq!(
        row.expires_at.expect("expiry") - row.created_at,
        TTL_SECS,
        "client-sso token must use the configured lifetime"
    );

    // 7. Web 2FA completion: the remembered choice keeps the configured lifetime.
    let secret = server::service::auth::totp::TotpManager::generate_secret();
    server
        .repos
        .user_2fa
        .get_or_create(user_id, secret.clone())
        .await
        .expect("seed 2FA");
    server
        .repos
        .user_2fa
        .set_enabled(user_id, true)
        .await
        .expect("enable 2FA");
    let login_service = server.state.login_service();
    let pending = login_service
        .begin_web_login("ttl@example.com", "password123", "127.0.0.1", None, true)
        .await
        .expect("begin web login");
    let pending_token = match pending {
        WebLogin::TwoFactorPending { pending_token, .. } => pending_token,
        _ => panic!("expected the 2FA pending step"),
    };
    let totp = server::service::auth::totp::TotpManager::create_totp(
        &secret,
        "ttl@example.com",
        "Nanofile",
    )
    .expect("build TOTP");
    let code = totp.generate_current().to_string();
    let completed = login_service
        .complete_web_two_factor(&pending_token, &code, "127.0.0.1", None, true)
        .await
        .expect("complete 2FA login");
    let (token, max_age) = match completed {
        WebLogin::Session {
            token,
            max_age_seconds,
            ..
        } => (token, max_age_seconds),
        _ => panic!("expected a session after the 2FA step"),
    };
    assert_eq!(
        max_age,
        Some(TTL_SECS as u64),
        "2FA session must use the configured lifetime"
    );
    let row = token_row(&server, &token).await;
    assert_eq!(row.expires_at.expect("expiry") - row.created_at, TTL_SECS);
}
