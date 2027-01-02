//! Resource bounds for the two unauthenticated sync metadata reads.
//!
//! `folder-perm` and `locked-files` take their repository token in the body, so
//! no middleware authenticates or throttles them. A caller must not be able to
//! turn one request into thousands of token lookups, nor loop such requests for
//! free; the caps live in the handlers, and these tests pin them.

use crate::common;

use common::TestFixture;
use serde_json::{Value, json};

const FOLDER_PERM: &str = "/seafhttp/repo/folder-perm";
const LOCKED_FILES: &str = "/seafhttp/repo/locked-files";

fn many_entries(count: usize, repo_id: &str) -> Vec<u8> {
    let entries: Vec<Value> = (0..count)
        .map(|i| json!({"repo_id": repo_id, "token": format!("invalid-{i}"), "ts": i}))
        .collect();
    serde_json::to_vec(&entries).unwrap()
}

/// The entire batch is refused before any token lookup: 5000 entries used to be
/// answered with 5000 results (and 5000 token queries).
#[tokio::test]
async fn folder_perm_rejects_a_5000_entry_batch() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .post_sync_bytes(FOLDER_PERM, "", many_entries(5000, &f.repo_id))
        .await;
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert!(
        body["error_msg"]
            .as_str()
            .unwrap_or("")
            .contains("too many entries"),
        "unexpected error body: {body}"
    );
}

#[tokio::test]
async fn locked_files_rejects_a_5000_entry_batch() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .post_sync_bytes(LOCKED_FILES, "", many_entries(5000, &f.repo_id))
        .await;
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert!(
        body["error_msg"]
            .as_str()
            .unwrap_or("")
            .contains("too many entries"),
        "unexpected error body: {body}"
    );
}

/// A body over the 1 MiB shared small-body cap is a 413, not buffered up to the
/// upload limit the sync route group otherwise allows.
#[tokio::test]
async fn both_batch_reads_reject_an_oversized_body() {
    let f = TestFixture::new().await;
    let oversized = vec![b' '; 1024 * 1024 + 1];
    for path in [FOLDER_PERM, LOCKED_FILES] {
        let resp = f.client.post_sync_bytes(path, "", oversized.clone()).await;
        assert_eq!(resp.status(), 413, "{path} must cap the request body");
    }
}

/// A legitimately batched request still works, duplicates in one batch return
/// the same answer for every occurrence, and the echoed `ts` stays per entry.
#[tokio::test]
async fn folder_perm_keeps_a_valid_batch_and_dedupes_repeated_entries() {
    let f = TestFixture::new().await;
    let body = serde_json::to_vec(&json!([
        {"repo_id": f.repo_id, "token": f.sync_token, "ts": 11},
        {"repo_id": f.repo_id, "token": f.sync_token, "ts": 12},
        {"repo_id": "00000000-0000-0000-0000-000000000000", "token": "nope", "ts": 13},
    ]))
    .unwrap();
    let resp = f.client.post_sync_bytes(FOLDER_PERM, "", body).await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let entries = body.as_array().unwrap();
    assert_eq!(entries.len(), 3, "every request entry is echoed");
    for (index, ts) in [11, 12, 13].into_iter().enumerate() {
        assert_eq!(entries[index]["ts"], ts);
    }
    assert_eq!(
        entries[0]["user_perms"], entries[1]["user_perms"],
        "identical (repo, token) pairs must return identical permissions"
    );
    assert!(
        !entries[1]["user_perms"].as_array().unwrap().is_empty(),
        "the valid pair keeps its permissions"
    );
    assert!(
        entries[2]["user_perms"].as_array().unwrap().is_empty(),
        "the invalid pair stays empty"
    );
}

#[tokio::test]
async fn locked_files_keeps_a_valid_batch_and_dedupes_repeated_entries() {
    let f = TestFixture::new().await;
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "locked.txt", b"data")
        .await;
    assert!(resp.status().is_success());
    let resp = f
        .client
        .put_sync(
            &format!("/seafhttp/repo/{}/lock-file?p=/locked.txt", f.repo_id),
            &f.sync_token,
            vec![],
        )
        .await;
    assert_eq!(resp.status(), 200);

    let body = serde_json::to_vec(&json!([
        {"repo_id": f.repo_id, "token": f.sync_token, "ts": 21},
        {"repo_id": f.repo_id, "token": f.sync_token, "ts": 22},
    ]))
    .unwrap();
    let resp = f.client.post_sync_bytes(LOCKED_FILES, "", body).await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let entries = body.as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["locked_files"], entries[1]["locked_files"]);
    assert_eq!(entries[0]["locked_files"][0]["path"], "locked.txt");
    assert_eq!(entries[0]["locked_files"][0]["by_me"], 1);
    assert!(entries[0]["ts"].as_i64().unwrap() > 0);
}

/// Unauthenticated callers get a per-address budget. Once an address spends it
/// on one endpoint the next request is 429, while the other endpoint keeps its
/// own budget.
#[tokio::test]
async fn unauthenticated_batch_reads_are_rate_limited_per_address_and_endpoint() {
    let f = TestFixture::new().await;
    let body = serde_json::to_vec(&json!([
        {"repo_id": f.repo_id, "token": "invalid", "ts": 0}
    ]))
    .unwrap();

    let mut allowed = 0;
    for _ in 0..500 {
        let resp = f
            .client
            .post_sync_bytes(FOLDER_PERM, "", body.clone())
            .await;
        if resp.status() == 429 {
            break;
        }
        assert_eq!(resp.status(), 200, "requests under the budget must pass");
        allowed += 1;
    }
    assert_eq!(
        allowed, 120,
        "the per-minute folder-perm budget should be 120 requests per address"
    );

    let resp = f
        .client
        .post_sync_bytes(FOLDER_PERM, "", body.clone())
        .await;
    assert_eq!(resp.status(), 429, "over-budget requests are refused");

    let resp = f.client.post_sync_bytes(LOCKED_FILES, "", body).await;
    assert_eq!(
        resp.status(),
        200,
        "locked-files has its own budget and must not inherit folder-perm's exhaustion"
    );
}
