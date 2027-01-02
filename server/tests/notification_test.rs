use crate::common;

use common::{NotifLimits, TestFixture, TestServer};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

/// A live WebSocket subscription's read loop, collecting the JSON text frames
/// that arrive within `window`.
async fn collect_messages<S>(ws: &mut S, window: std::time::Duration) -> Vec<serde_json::Value>
where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let deadline = tokio::time::Instant::now() + window;
    let mut messages = Vec::new();
    loop {
        match tokio::time::timeout_at(deadline, ws.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                    messages.push(value);
                }
            }
            Ok(Some(Ok(_))) => continue,
            Ok(Some(Err(_))) | Ok(None) | Err(_) => break,
        }
    }
    messages
}

async fn notification_jwt(f: &TestFixture) -> String {
    let resp = f
        .client
        .get_sync(
            &format!("/seafhttp/repo/{}/jwt-token", f.repo_id),
            &f.sync_token,
        )
        .await;
    assert_eq!(resp.status(), 200, "jwt-token request failed");
    resp.json::<serde_json::Value>().await.unwrap()["jwt_token"]
        .as_str()
        .expect("jwt_token")
        .to_string()
}

fn subscribe_message(repo_id: &str, jwt: &str) -> Message {
    Message::Text(
        serde_json::json!({
            "type": "subscribe",
            "content": { "repos": [{ "id": repo_id, "jwt_token": jwt }] }
        })
        .to_string()
        .into(),
    )
}

/// Change the fixture user's password through the real self-service Web form.
async fn change_password_via_web(f: &TestFixture, old_password: &str, new_password: &str) {
    let browser = common::web::ui_login(&f.server, "test@example.com", old_password).await;
    let (status, html) = common::web::page(&f.server, &browser, "/settings/").await;
    assert_eq!(status, 200, "settings page must render");
    let csrf = common::web::csrf_of(&html);
    let resp = browser
        .post(format!("{}/settings/password/", f.server.base_url))
        .form(&[
            ("old_password", old_password),
            ("new_password", new_password),
            ("csrf_token", csrf.as_str()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302, "password change should redirect");
}

#[tokio::test]
async fn test_notification_ping() {
    let f = TestFixture::new_with_notification().await;

    let resp = f.client.get("/notification/ping", None).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["ret"], "pong");
}

#[tokio::test]
async fn test_notification_post_event_unauthorized() {
    let f = TestFixture::new_with_notification().await;

    let event = serde_json::json!({
        "type": "file-lock-changed",
        "content": {
            "repo_id": f.repo_id,
            "path": "/test.txt",
            "change_event": "locked",
            "lock_user": "test@example.com"
        }
    });
    let resp = f
        .client
        .post_json("/notification/events", None, &event)
        .await;
    assert_eq!(resp.status(), 401);

    let resp = f
        .client
        .post_json("/notification/events", Some("invalid-token"), &event)
        .await;
    assert_eq!(resp.status(), 401);
}

/// End-to-end: connect, subscribe, trigger a repo update, and assert the
/// event is delivered promptly.
/// This regresses the read/write lock-starvation bug where the read half held
/// a shared WebSocket mutex while blocking on `recv`, starving the write half
/// and delaying (or fully blocking) notification delivery.
#[tokio::test]
async fn test_subscribe_receives_repo_update() {
    let f = TestFixture::new_with_notification().await;

    let resp = f
        .client
        .get_sync(
            &format!("/seafhttp/repo/{}/jwt-token", f.repo_id),
            &f.sync_token,
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let jwt = body["jwt_token"].as_str().unwrap().to_string();

    let ws_url = f.server.base_url.replace("http", "ws") + "/notification";
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();

    let sub = serde_json::json!({
        "type": "subscribe",
        "content": {
            "repos": [{ "id": f.repo_id, "jwt_token": jwt }]
        }
    });
    ws.send(Message::Text(sub.to_string().into()))
        .await
        .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let upload = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "notif-ws.txt", b"data")
        .await;
    assert!(upload.status().is_success());

    // The repo-update notification must arrive promptly — well under the 30s
    // keepalive interval that previously starved the write half.
    let deadline = tokio::time::sleep(std::time::Duration::from_secs(5));
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            msg = ws.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
                        if v["type"] == "repo-update" && v["content"]["repo_id"] == f.repo_id.as_str() {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(_))) => {}
                    Some(Ok(_)) => {}
                    Some(Err(e)) => panic!("WebSocket error before repo-update: {e}"),
                    None => panic!("WebSocket closed before repo-update"),
                }
            }
            _ = &mut deadline => {
                panic!("Timed out waiting for repo-update notification");
            }
        }
    }
}

#[tokio::test]
async fn test_websocket_upgrade_works() {
    let f = TestFixture::new_with_notification().await;
    let ws_url = f.server.base_url.replace("http", "ws") + "/notification";

    let result = tokio_tungstenite::connect_async(&ws_url).await;
    assert!(
        result.is_ok(),
        "WebSocket upgrade should succeed, got: {:?}",
        result.err()
    );
}

#[tokio::test]
async fn test_lock_with_notification_enabled() {
    let f = TestFixture::new_with_notification().await;

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "notif-lock.txt", b"data")
        .await;
    assert!(resp.status().is_success());

    let resp = f
        .client
        .put_sync(
            &format!("/seafhttp/repo/{}/lock-file?p=/notif-lock.txt", f.repo_id),
            &f.sync_token,
            vec![],
        )
        .await;
    assert_eq!(resp.status(), 200);

    let resp = f
        .client
        .put_sync(
            &format!("/seafhttp/repo/{}/unlock-file?p=/notif-lock.txt", f.repo_id),
            &f.sync_token,
            vec![],
        )
        .await;
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_server_sends_ping() {
    let _server = TestServer::start_with_custom_keepalive(1, 10).await;
    let ws_url = _server.base_url.replace("http", "ws") + "/notification";

    let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();

    // Wait for up to 1.5 seconds to receive at least one Ping from the server.
    // Server has 1s ping interval, so 1.5s is more than enough.
    let deadline = tokio::time::sleep(std::time::Duration::from_millis(1500));
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            msg = ws_stream.next() => {
                match msg {
                    Some(Ok(Message::Ping(_))) => {
                        break;
                    }
                    Some(Ok(_)) => {
                    }
                    Some(Err(e)) => {
                        panic!("WebSocket error before receiving a ping: {e}");
                    }
                    None => {
                        panic!("Server closed connection before sending a ping");
                    }
                }
            }
            _ = &mut deadline => {
                panic!("Timed out waiting for server to send a ping frame");
            }
        }
    }
}

#[tokio::test]
async fn test_keepalive_keeps_connection_alive() {
    let _server = TestServer::start_with_custom_keepalive(1, 3).await;
    let ws_url = _server.base_url.replace("http", "ws") + "/notification";

    let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();

    // Read messages for 3.5 seconds — well past the 3s client_timeout.
    // The client auto-responds to pings, so the server should keep the
    // connection alive.
    let deadline = tokio::time::sleep(std::time::Duration::from_millis(3500));
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            msg = ws_stream.next() => {
                match msg {
                    Some(Ok(Message::Ping(_))) => {
                    }
                    Some(Ok(_)) => {
                    }
                    Some(Err(e)) => {
                        panic!("Connection dropped unexpectedly: {e}");
                    }
                    None => {
                        panic!("Server closed the connection while it was alive");
                    }
                }
            }
            _ = &mut deadline => {
                break;
            }
        }
    }
}

#[tokio::test]
async fn test_websocket_global_limit_rejected() {
    let _server = TestServer::start_with_notification_limits(NotifLimits {
        max_connections: 1,
        max_connections_per_ip: 100,
        subscribe_timeout_secs: 60,
    })
    .await;
    let ws_url = _server.base_url.replace("http", "ws") + "/notification";

    let (_ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let result = tokio_tungstenite::connect_async(&ws_url).await;
    match result {
        Err(tokio_tungstenite::tungstenite::Error::Http(ref r)) => {
            assert_eq!(r.status(), 503, "expected 503, got {}", r.status());
        }
        Err(e) => panic!("expected 503 HTTP rejection, got: {e}"),
        Ok(_) => panic!("expected the second connection to be rejected"),
    }
}

#[tokio::test]
async fn test_websocket_per_ip_limit_rejected() {
    let _server = TestServer::start_with_notification_limits(NotifLimits {
        max_connections: 100,
        max_connections_per_ip: 1,
        subscribe_timeout_secs: 60,
    })
    .await;
    let ws_url = _server.base_url.replace("http", "ws") + "/notification";

    let (_ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let result = tokio_tungstenite::connect_async(&ws_url).await;
    match result {
        Err(tokio_tungstenite::tungstenite::Error::Http(ref r)) => {
            assert_eq!(r.status(), 503, "expected 503, got {}", r.status());
        }
        Err(e) => panic!("expected 503 HTTP rejection, got: {e}"),
        Ok(_) => panic!("expected the second connection from the same IP to be rejected"),
    }
}

#[tokio::test]
async fn test_websocket_subscribe_timeout_closes_connection() {
    let _server = TestServer::start_with_notification_limits(NotifLimits {
        max_connections: 100,
        max_connections_per_ip: 100,
        subscribe_timeout_secs: 1,
    })
    .await;
    let ws_url = _server.base_url.replace("http", "ws") + "/notification";

    let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();

    // The server drops the socket without a Close handshake after ~1s, so the
    // client observes either an error frame or the stream ending — both count
    // as the connection being closed.
    let deadline = tokio::time::sleep(std::time::Duration::from_secs(5));
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            msg = ws_stream.next() => {
                match msg {
                    None | Some(Err(_)) => break, // connection closed
                    Some(Ok(_)) => {}             // other frame — keep waiting
                }
            }
            _ = &mut deadline => {
                panic!("server did not close the unauthenticated connection within 5s");
            }
        }
    }
}

/// A notification JWT lives for days. If the account is deactivated (or the
/// member is removed) after it was issued, the subscribe handshake must not
/// keep the client on the repo's event stream.
#[tokio::test]
async fn deactivated_user_cannot_keep_a_notification_subscription() {
    let f = TestFixture::new_with_notification().await;

    let resp = f
        .client
        .get_sync(
            &format!("/seafhttp/repo/{}/jwt-token", f.repo_id),
            &f.sync_token,
        )
        .await;
    assert_eq!(resp.status(), 200);
    let jwt = resp.json::<serde_json::Value>().await.unwrap()["jwt_token"]
        .as_str()
        .unwrap()
        .to_string();

    // Deactivate after the JWT was issued: the token is still signed and not
    // expired, so only a fresh membership/account check can reject it.
    f.server
        .repos
        .user
        .update_is_active(f.user_id, false)
        .await
        .expect("deactivate the user");

    let ws_url = f.server.base_url.replace("http", "ws") + "/notification";
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let sub = serde_json::json!({
        "type": "subscribe",
        "content": {
            "repos": [{ "id": f.repo_id, "jwt_token": jwt }]
        }
    });
    ws.send(Message::Text(sub.to_string().into()))
        .await
        .unwrap();

    let expired = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
                    if value["type"] == "jwt-expired" {
                        break value;
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(err)) => panic!("WebSocket error: {err}"),
                None => panic!("WebSocket closed before jwt-expired"),
            }
        }
    })
    .await
    .expect("deactivated user must be told to re-authenticate");
    assert_eq!(expired["content"]["repo_id"], f.repo_id.as_str());

    if let Some(manager) = &f.server.state.notification_manager {
        manager
            .notify(server::notification::events::RepoUpdateEvent {
                repo_id: f.repo_id.clone(),
                commit_id: "0000000000000000000000000000000000000000".to_string(),
            })
            .await;
    }

    let leaked = tokio::time::timeout(std::time::Duration::from_millis(750), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
                    if value["type"] == "repo-update" {
                        break value;
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(err)) => panic!("WebSocket error: {err}"),
                None => break serde_json::Value::Null,
            }
        }
    })
    .await;
    assert!(
        leaked.is_err(),
        "a deactivated user received a repo-update: {leaked:?}"
    );
}

/// AUD-SEC-03: a 3-day notification JWT must stop working after a password
/// change. A live subscription is evicted on the next event (and told to
/// re-authenticate), and a fresh socket presenting the old JWT is rejected.
#[tokio::test]
async fn password_change_rejects_old_notification_jwt_and_evicts_live_subscription() {
    let f = TestFixture::new_with_notification().await;
    let ws_url = f.server.base_url.replace("http", "ws") + "/notification";
    let old_jwt = notification_jwt(&f).await;

    // A live subscription that receives events before the password change.
    let (mut live, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    live.send(subscribe_message(&f.repo_id, &old_jwt))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    let upload = f
        .client
        .upload_file(
            &f.api_token,
            &f.repo_id,
            "/",
            "before-change.txt",
            b"before",
        )
        .await;
    assert!(upload.status().is_success(), "upload before change failed");
    let before = collect_messages(&mut live, std::time::Duration::from_secs(3)).await;
    assert!(
        before
            .iter()
            .any(|message| message["type"] == "repo-update"),
        "the live subscription must receive events before the change: {before:?}"
    );

    change_password_via_web(&f, "password", "newpassword123").await;

    // A fresh socket presenting the old JWT must be told to re-authenticate.
    let (mut stale, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    stale
        .send(subscribe_message(&f.repo_id, &old_jwt))
        .await
        .unwrap();
    let stale_messages = collect_messages(&mut stale, std::time::Duration::from_secs(2)).await;
    assert!(
        stale_messages.iter().any(|message| {
            message["type"] == "jwt-expired" && message["content"]["repo_id"] == f.repo_id.as_str()
        }),
        "the old JWT must be refused after a password change: {stale_messages:?}"
    );
    assert!(
        !stale_messages
            .iter()
            .any(|message| message["type"] == "repo-update"),
        "a rejected old JWT must not be subscribed: {stale_messages:?}"
    );

    // The already-open subscription must not receive the next repo event.
    let login = f.client.login("test@example.com", "newpassword123").await;
    assert_eq!(login.status(), 200, "the new password must work");
    let new_token = login.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let upload = f
        .client
        .upload_file(&new_token, &f.repo_id, "/", "after-change.txt", b"after")
        .await;
    assert!(upload.status().is_success(), "upload after change failed");
    let after = collect_messages(&mut live, std::time::Duration::from_secs(2)).await;
    assert!(
        !after.iter().any(|message| message["type"] == "repo-update"),
        "the pre-change subscription received a post-change repo event: {after:?}"
    );
    assert!(
        after.iter().any(|message| message["type"] == "jwt-expired"),
        "the evicted subscription must be told to re-authenticate: {after:?}"
    );
}

/// AUD-SEC-03: enabling 2FA bumps the credential epoch too, so a JWT issued
/// before the second factor was turned on cannot open a new subscription.
#[tokio::test]
async fn two_factor_enablement_rejects_old_notification_jwt() {
    let f = TestFixture::new_with_notification().await;
    let old_jwt = notification_jwt(&f).await;

    let secret = server::service::auth::totp::TotpManager::generate_secret();
    f.server
        .repos
        .user_2fa
        .get_or_create(f.user_id, secret.clone())
        .await
        .expect("seed a pending 2FA setup");
    let browser = common::web::ui_login(&f.server, "test@example.com", "password").await;
    let (_, html) = common::web::page(&f.server, &browser, "/settings/").await;
    let csrf = common::web::csrf_of(&html);
    let totp = server::service::auth::totp::TotpManager::create_totp(
        &secret,
        "test@example.com",
        "Nanofile",
    )
    .expect("build TOTP");
    let code = totp.generate_current().to_string();
    let resp = browser
        .post(format!("{}/settings/two-factor/verify/", f.server.base_url))
        .form(&[("code", code.as_str()), ("csrf_token", csrf.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "verifying the code enables 2FA");

    let ws_url = f.server.base_url.replace("http", "ws") + "/notification";
    let (mut stale, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    stale
        .send(subscribe_message(&f.repo_id, &old_jwt))
        .await
        .unwrap();
    let messages = collect_messages(&mut stale, std::time::Duration::from_secs(2)).await;
    assert!(
        messages
            .iter()
            .any(|message| message["type"] == "jwt-expired"),
        "the old JWT must be refused after 2FA enablement: {messages:?}"
    );
}

/// AUD-SEC-03: a device wipe advances the account's credential epoch and drops
/// its outstanding zip capabilities, so neither the old notification JWT nor a
/// pre-wipe zip token survives the report.
#[tokio::test]
async fn device_wipe_invalidates_notification_jwt_and_zip_tokens() {
    let f = TestFixture::new_with_notification().await;
    let old_jwt = notification_jwt(&f).await;
    let upload = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "wipe-me.txt", b"wipe")
        .await;
    assert!(upload.status().is_success(), "upload failed");
    let zip_resp = f
        .client
        .zip_task(&f.api_token, &f.repo_id, "/", &["wipe-me.txt"])
        .await;
    assert_eq!(zip_resp.status(), 200, "zip task minting failed");
    let zip_token = zip_resp.json::<serde_json::Value>().await.unwrap()["zip_token"]
        .as_str()
        .unwrap()
        .to_string();

    // A device-bound login token that reports the wipe.
    let resp = f
        .client
        .post_form(
            "/api2/auth-token/",
            None,
            &[
                ("username", "test@example.com"),
                ("password", "password"),
                ("platform", "android"),
                ("device_id", "wipe-device"),
                ("device_name", "phone"),
                ("client_version", "3.0.0"),
            ],
        )
        .await;
    assert_eq!(resp.status(), 200, "device login failed");
    let device_token = resp.json::<serde_json::Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let wiped = f
        .client
        .post_bytes("/api2/device-wiped/", Some(&device_token), Vec::new())
        .await;
    assert_eq!(wiped.status(), 200, "device wipe report failed");

    assert_eq!(
        f.client.zip_download(&zip_token).await.status(),
        404,
        "a zip token minted before the wipe must be revoked"
    );
    let ws_url = f.server.base_url.replace("http", "ws") + "/notification";
    let (mut stale, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    stale
        .send(subscribe_message(&f.repo_id, &old_jwt))
        .await
        .unwrap();
    let messages = collect_messages(&mut stale, std::time::Duration::from_secs(2)).await;
    assert!(
        messages
            .iter()
            .any(|message| message["type"] == "jwt-expired"),
        "the old JWT must be refused after a device wipe: {messages:?}"
    );
}
