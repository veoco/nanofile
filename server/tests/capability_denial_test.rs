//! Denial matrix: a key that lacks a capability must be refused on the first
//! route that requires it. The route table is the source of truth, so this test
//! also fails when a capability loses its only enforcement point.

use std::collections::HashSet;

use crate::common::client::TestClient;
use crate::common::{TestServer, create_test_admin, create_test_repo};
use serde_json::{Value, json};
use server::domain::capability::{
    Capability, RouteAccess, capabilities_implying, required_access, route_inventory,
};

const ADMIN_EMAIL: &str = "cap-matrix@example.com";
const ADMIN_PASSWORD: &str = "password123";

async fn admin_token(server: &TestServer) -> String {
    create_test_admin(&server.db, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let client = server.client();
    let resp = client.login(ADMIN_EMAIL, ADMIN_PASSWORD).await;
    assert_eq!(resp.status(), 200, "admin login failed");
    resp.json::<Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn make_key(client: &TestClient, token: &str, capabilities: &[&str]) -> String {
    let resp = client
        .post_json(
            "/api/keys/",
            Some(token),
            &json!({
                "name": "capability-matrix",
                "capabilities": capabilities,
                "all_repos": true,
                "expires_in_days": 7,
            }),
        )
        .await;
    assert_eq!(resp.status(), 200, "key creation failed");
    resp.json::<Value>().await.unwrap()["key"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Everything a key may hold except `target` and every capability that implies
/// it. Removing only the target would re-add a read capability through its
/// writer, so the reverse closure is what makes the failure real.
fn capabilities_except(target: Capability) -> Vec<&'static str> {
    let excluded: HashSet<Capability> = capabilities_implying(target).into_iter().collect();
    Capability::ALL
        .iter()
        .filter(|capability| {
            !capability.is_reserved_to_sessions() && !excluded.contains(capability)
        })
        .map(|capability| capability.id())
        .collect()
}

fn first_route_for(capability: Capability) -> Option<(&'static str, &'static str)> {
    route_inventory().find(|(method, pattern)| {
        required_access(method, pattern) == Some(RouteAccess::Capability(capability))
    })
}

fn render_path(pattern: &str, repo_id: &str) -> String {
    let block_id = "a".repeat(40);
    pattern
        .replace("{repo_id}", repo_id)
        .replace("{*path}", "a")
        .replace("{email}", "a@b.c")
        .replace("{size}", "96")
        .replace("{user_id}", "1")
        .replace("{tag_id}", "1")
        .replace("{kind}", "browser_session")
        .replace("{token}", "matrix-token")
        .replace("{file_id}", "11111111-1111-1111-1111-111111111111")
        .replace("{block_id}", &block_id)
        .replace("{id}", "1")
}

#[tokio::test]
async fn every_capability_denies_its_first_route_without_itself() {
    let server = TestServer::start().await;
    let token = admin_token(&server).await;
    let client = server.client();
    let repo_id = create_test_repo(&client, &token, "capability-matrix").await;

    let mut route_checked = 0;
    let mut protocol_checked = 0;
    let mut failures = Vec::new();

    for capability in Capability::ALL {
        if capability.is_reserved_to_sessions() {
            // The catalog never grants these; a client that posts one gets 400.
            let resp = client
                .post_json(
                    "/api/keys/",
                    Some(&token),
                    &json!({
                        "name": "reserved",
                        "capabilities": [capability.id()],
                        "all_repos": true,
                        "expires_in_days": 7,
                    }),
                )
                .await;
            if resp.status() != 400 {
                failures.push(format!(
                    "{} was grantable (status {})",
                    capability.id(),
                    resp.status()
                ));
            }
            continue;
        }

        if matches!(
            capability,
            Capability::SyncRead
                | Capability::SyncWrite
                | Capability::WebdavRead
                | Capability::WebdavWrite
        ) {
            // Authenticated by the sync/WebDAV extractors, not the route table.
            protocol_checked += 1;
            continue;
        }

        let Some((method, pattern)) = first_route_for(capability) else {
            failures.push(format!("{} has no enforced route", capability.id()));
            continue;
        };
        let key = make_key(&client, &token, &capabilities_except(capability)).await;
        let status = client
            .request(method, &render_path(pattern, &repo_id), Some(&key))
            .await
            .status();
        if status != 403 {
            failures.push(format!(
                "{} on {method} {pattern} answered {status}",
                capability.id()
            ));
        }
        route_checked += 1;
    }

    assert!(
        failures.is_empty(),
        "capability denial failures: {failures:#?}"
    );
    assert_eq!(
        route_checked + protocol_checked + 2,
        Capability::ALL.len(),
        "the matrix must account for every catalog entry"
    );
}

#[tokio::test]
async fn sync_capabilities_deny_their_protocol_operations() {
    let server = TestServer::start().await;
    let token = admin_token(&server).await;
    let client = server.client();
    let repo_id = create_test_repo(&client, &token, "sync-matrix").await;

    let readless = make_key(&client, &token, &capabilities_except(Capability::SyncRead)).await;
    let resp = client.get_head_commit(&readless, &repo_id).await;
    assert_eq!(resp.status(), 403, "sync.read was not granted");

    let writeless = make_key(&client, &token, &capabilities_except(Capability::SyncWrite)).await;
    assert_eq!(
        client.get_head_commit(&writeless, &repo_id).await.status(),
        200,
        "sync.read remains granted"
    );
    let resp = client
        .put_block(&writeless, &repo_id, &"c".repeat(40), vec![3])
        .await;
    assert_eq!(resp.status(), 403, "sync.write was not granted");
}

#[tokio::test]
async fn webdav_capabilities_deny_their_methods() {
    let server = TestServer::start_with_webdav_enabled(true).await;
    create_test_admin(&server.db, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    let client = server.client();
    let login = client.login(ADMIN_EMAIL, ADMIN_PASSWORD).await;
    assert_eq!(login.status(), 200);
    let token = login.json::<Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let repo_id = create_test_repo(&client, &token, "webdav-matrix").await;

    let no_webdav = make_key(
        &client,
        &token,
        &capabilities_except(Capability::WebdavRead),
    )
    .await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let propfind = http
        .request(
            reqwest::Method::from_bytes(b"PROPFIND").unwrap(),
            format!("{}/dav/{repo_id}/", server.base_url),
        )
        .basic_auth(ADMIN_EMAIL, Some(no_webdav));
    assert_eq!(propfind.send().await.unwrap().status(), 401);

    let read_only = make_key(
        &client,
        &token,
        &capabilities_except(Capability::WebdavWrite),
    )
    .await;
    let propfind = http
        .request(
            reqwest::Method::from_bytes(b"PROPFIND").unwrap(),
            format!("{}/dav/{repo_id}/", server.base_url),
        )
        .basic_auth(ADMIN_EMAIL, Some(read_only.clone()));
    assert_eq!(propfind.send().await.unwrap().status(), 207);
    let put = http
        .put(format!("{}/dav/{repo_id}/blocked.txt", server.base_url))
        .basic_auth(ADMIN_EMAIL, Some(read_only))
        .body("blocked")
        .send()
        .await
        .unwrap();
    assert_eq!(put.status(), 403);
}
