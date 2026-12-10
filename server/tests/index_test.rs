//! Integration tests for the full-text search indexer: file operations must update the
//! Tantivy index. Tests use `TestFixture::new_with_index()`, which starts the server with
//! the indexer on a temporary index directory.

use crate::common;

/// How long a test waits for a background index commit.
///
/// The indexer commits asynchronously and debounced, and the OCR cases in this
/// same binary can hold the runner for more than a minute. A 15s budget then
/// measured the machine's load rather than the indexer; the assertion still
/// fails when the commit never lands, just later.
const INDEX_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

async fn search_results(f: &common::TestFixture, token: &str, q: &str) -> Vec<serde_json::Value> {
    let resp = f
        .client
        .get(
            &format!("/api2/search/?q={q}&search_filename_only=false"),
            Some(token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    resp.json::<serde_json::Value>().await.unwrap()["results"]
        .as_array()
        .unwrap()
        .clone()
}

/// Poll `predicate` until it returns true or `timeout` elapses. The indexer commits
/// asynchronously (debounced), so a fresh upload is not searchable immediately; polling
/// keeps these tests robust on slow CI runners where Tantivy's first commit is cold.
async fn wait_for<F, Fut>(timeout: std::time::Duration, mut predicate: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if predicate().await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// Serialise the OCR cases that share this test binary, two at a time.
///
/// The server admits two OCR children per process. This binary has more OCR
/// cases than that; without a matching gate they start at once, and the later
/// ones spend their search deadline queueing behind the earlier documents
/// instead of waiting for their own OCR. Holding one of two permits for the
/// whole test makes the deadline cover the document, not the queue, while still
/// exercising the production concurrency.
static OCR_TEST_GATE: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
    std::sync::OnceLock::new();

async fn ocr_test_permit() -> tokio::sync::OwnedSemaphorePermit {
    OCR_TEST_GATE
        .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(2)))
        .clone()
        .acquire_owned()
        .await
        .expect("the OCR test gate is never closed")
}

/// How long a document that needs OCR may take to become searchable.
///
/// One worker's hard wall is 180 s; the margin covers a second document on the
/// other OCR permit and the index commit after the reply.
const OCR_SETTLE: std::time::Duration =
    server::sandbox::worker::OCR_TIMEOUT.saturating_add(std::time::Duration::from_secs(60));

/// Upload a text file, then search for content → should find it.
#[tokio::test]
async fn test_upload_and_search_content() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f
        .client
        .upload_file(
            token,
            &f.repo_id,
            "/",
            "hello.txt",
            b"hello world from nanofile",
        )
        .await;
    assert_eq!(resp.status(), 200, "upload should succeed");

    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "nanofile").await;
            !results.is_empty()
        })
        .await,
        "should find file via content search"
    );

    let results = search_results(&f, token, "nanofile").await;
    assert_eq!(results[0]["name"], "hello.txt");
    assert_eq!(results[0]["fullpath"], "/hello.txt");
}

/// Search for content that does NOT match the filename (only in content).
#[tokio::test]
async fn test_search_content_not_filename() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f
        .client
        .upload_file(
            token,
            &f.repo_id,
            "/",
            "readme.md",
            b"installation guide for the software",
        )
        .await;
    assert_eq!(resp.status(), 200);

    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "installation").await;
            !results.is_empty()
        })
        .await,
        "full-text search should find 'installation' in content"
    );

    let resp = f
        .client
        .get(
            "/api2/search/?q=installation&search_filename_only=true",
            Some(token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let results = body["results"].as_array().unwrap();
    assert!(
        results.is_empty(),
        "filename-only search should not find 'installation'"
    );
}

/// Chinese content is indexed as adjacent CJK bigrams, so a multi-character query is
/// searchable as a phrase through the HTTP API.
#[tokio::test]
async fn test_cjk_content_search() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f
        .client
        .upload_file(
            token,
            &f.repo_id,
            "/",
            "cn.txt",
            "这是一个测试文档的内容".as_bytes(),
        )
        .await;
    assert_eq!(resp.status(), 200, "upload should succeed");

    // `测试文档`, percent-encoded.
    let query = "%E6%B5%8B%E8%AF%95%E6%96%87%E6%A1%A3";
    assert!(
        wait_for(INDEX_WAIT, || async {
            !search_results(&f, token, query).await.is_empty()
        })
        .await,
        "adjacent Chinese phrase should be searchable"
    );

    let results = search_results(&f, token, query).await;
    assert_eq!(results[0]["fullpath"], "/cn.txt");
    assert!(
        results[0]["content_highlight"]
            .as_str()
            .unwrap_or_default()
            .contains("<mark>测试文档</mark>"),
        "CJK match should be highlighted, got {:?}",
        results[0]["content_highlight"]
    );
}

/// Upload a binary file → should NOT be indexed.
#[tokio::test]
async fn test_binary_file_skipped() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f
        .client
        .upload_file(
            token,
            &f.repo_id,
            "/",
            "image.png",
            b"\x89PNG\r\n\x1a\nbinary data",
        )
        .await;
    assert_eq!(resp.status(), 200);

    // Upload a text file as a commit signal: once it is searchable, the
    // debounced commit has definitely run, so the binary file's absence from
    // the index is meaningful (not just a pre-commit artifact).
    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "signal.txt", b"commit signal")
        .await;
    assert_eq!(resp.status(), 200);
    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "signal").await;
            !results.is_empty()
        })
        .await,
        "text signal file should be indexed"
    );

    let results = search_results(&f, token, "binary").await;
    assert!(results.is_empty(), "binary file should not be indexed");
}

/// Delete a file → should remove it from the index.
#[tokio::test]
async fn test_delete_cleans_index() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f
        .client
        .upload_file(
            token,
            &f.repo_id,
            "/",
            "delete_me.txt",
            b"content to delete",
        )
        .await;
    assert_eq!(resp.status(), 200);

    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "delete").await;
            !results.is_empty()
        })
        .await,
        "file should be in index before delete"
    );

    let resp = f
        .client
        .delete(
            &format!("/api2/repos/{}/file/?p=/delete_me.txt", f.repo_id),
            Some(token),
        )
        .await;
    assert_eq!(resp.status(), 200);

    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "delete").await;
            results.is_empty()
        })
        .await,
        "file should be removed from index after deletion"
    );
}

/// Rename a file → new path should be searchable.
#[tokio::test]
async fn test_rename_updates_index() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "rename_me.txt", b"rename content")
        .await;
    assert_eq!(resp.status(), 200);

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/file/?p=/rename_me.txt", f.repo_id),
            Some(token),
            &[("operation", "rename"), ("newname", "renamed.txt")],
        )
        .await;
    assert_eq!(resp.status(), 200);

    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "rename+content").await;
            !results.is_empty()
        })
        .await,
        "should find renamed file via content"
    );
    let results = search_results(&f, token, "rename+content").await;
    assert_eq!(results[0]["name"], "renamed.txt");
}

/// Move a file to a subdirectory → new path should be searchable.
#[tokio::test]
async fn test_move_updates_index() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f.client.create_dir(token, &f.repo_id, "/subdir").await;
    assert_eq!(resp.status(), 201);

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "move_me.txt", b"move content test")
        .await;
    assert_eq!(resp.status(), 200);

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/file/?p=/move_me.txt", f.repo_id),
            Some(token),
            &[
                ("operation", "move"),
                ("dst_repo", &f.repo_id),
                ("dst_dir", "/subdir"),
            ],
        )
        .await;
    assert_eq!(resp.status(), 200);

    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "move+content").await;
            !results.is_empty()
        })
        .await,
        "should find moved file via content"
    );
    let results = search_results(&f, token, "move+content").await;
    assert_eq!(results[0]["fullpath"], "/subdir/move_me.txt");
}

/// A rename performed through the sync protocol (`PUT /commit/HEAD`) must move
/// the index entry: the new path is searchable and the old path is gone.
/// The sync path deletes the old path via the `superseded` delete change that
/// activity logging now skips, so this guards the indexer half of that split.
#[tokio::test]
async fn test_sync_rename_updates_index() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;
    let content = b"syncrenameuniqueword";

    let c1 = common::sync_commit(
        &f.client,
        &f.sync_token,
        &f.repo_id,
        &[("idx_old.txt", content, 0o100644)],
        &[],
        None,
    )
    .await;
    common::sync_commit(
        &f.client,
        &f.sync_token,
        &f.repo_id,
        &[("idx_new.txt", content, 0o100644)],
        &[],
        Some(&c1),
    )
    .await;

    // One polling loop for both halves: the search endpoint is rate limited
    // (60/min), so poll at a 500ms interval rather than every 100ms.
    let mut searchable_at_new_path = false;
    let mut gone_from_old_path = false;
    for _ in 0..30 {
        let results = search_results(&f, token, "syncrenameuniqueword").await;
        searchable_at_new_path = results.iter().any(|r| r["fullpath"] == "/idx_new.txt");
        gone_from_old_path = !results.iter().any(|r| r["fullpath"] == "/idx_old.txt");
        if searchable_at_new_path && gone_from_old_path {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    assert!(
        searchable_at_new_path,
        "renamed file should be searchable at its new path"
    );
    assert!(
        gone_from_old_path,
        "old path must be removed from the index after a sync rename"
    );
}

/// Poll `search_results` until `gone` is absent and every path in `want` is
/// present, or fail.
/// The search endpoint is rate limited (60/min), so this runs one poll per test
/// rather than polling before and after the operation.
async fn wait_for_paths(
    f: &common::TestFixture,
    token: &str,
    q: &str,
    want: &[&str],
    gone: &[&str],
) {
    let ok = |results: &[serde_json::Value]| {
        want.iter()
            .all(|w| results.iter().any(|h| h["fullpath"].as_str() == Some(*w)))
            && gone
                .iter()
                .all(|g| !results.iter().any(|h| h["fullpath"].as_str() == Some(*g)))
    };
    for _ in 0..20 {
        if ok(&search_results(f, token, q).await) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    let results = search_results(f, token, q).await;
    panic!("expected paths {want:?} (and not {gone:?}) for {q:?}; last results: {results:?}");
}

/// Renaming a *directory* must move the index entries of the files inside it, and moving
/// it must move them again. The directory rename path used to skip index updates, leaving
/// every file under it unsearchable (the old path no longer resolves in the FS tree).
#[tokio::test]
async fn test_dir_rename_and_move_update_index() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    assert_eq!(
        f.client
            .create_dir(token, &f.repo_id, "/docs")
            .await
            .status(),
        201
    );
    assert_eq!(
        f.client
            .upload_file(token, &f.repo_id, "/docs", "note.txt", b"dirrenameword")
            .await
            .status(),
        200
    );

    // Rename the directory. `/docs/note.txt` is already indexed by the upload,
    // so a single poll after the rename proves the entry moved (not merely that
    // it became searchable).
    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/dir/?p=/docs", f.repo_id),
            Some(token),
            &[("operation", "rename"), ("newname", "manuals")],
        )
        .await;
    assert_eq!(resp.status(), 200, "dir rename failed");
    wait_for_paths(
        &f,
        token,
        "dirrenameword",
        &["/manuals/note.txt"],
        &["/docs/note.txt"],
    )
    .await;

    assert_eq!(
        f.client
            .create_dir(token, &f.repo_id, "/dst")
            .await
            .status(),
        201
    );
    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/fileops/move/?p=/", f.repo_id),
            Some(token),
            &[
                ("file_names", "manuals"),
                ("dst_repo", f.repo_id.as_str()),
                ("dst_dir", "/dst"),
            ],
        )
        .await;
    assert_eq!(resp.status(), 200, "dir move failed");
    wait_for_paths(
        &f,
        token,
        "dirrenameword",
        &["/dst/manuals/note.txt"],
        &["/manuals/note.txt"],
    )
    .await;
}

/// The rename above tolerates a gap: it polls until the document shows up. This
/// one forbids the gap itself. A rename moves the document (add at the new path
/// before the delete of the old one, both in one commit), so no sample may find
/// the file in neither path — the window a delete-then-reindex pair leaves open
/// for as long as the queued extraction takes.
#[tokio::test]
async fn a_dir_rename_never_hides_the_document() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    assert_eq!(
        f.client
            .create_dir(token, &f.repo_id, "/docs")
            .await
            .status(),
        201
    );
    assert_eq!(
        f.client
            .upload_file(token, &f.repo_id, "/docs", "note.txt", b"hidewindowword")
            .await
            .status(),
        200
    );

    // The upload's document has to be visible first, or the first sample below
    // would fail for the wrong reason: its debounced commit has not landed yet.
    let mut visible = false;
    for _ in 0..100 {
        visible = search_results(&f, token, "hidewindowword")
            .await
            .iter()
            .any(|h| h["fullpath"] == "/docs/note.txt");
        if visible {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(visible, "the upload should be searchable before the rename");

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/dir/?p=/docs", f.repo_id),
            Some(token),
            &[("operation", "rename"), ("newname", "manuals")],
        )
        .await;
    assert_eq!(resp.status(), 200, "dir rename failed");

    // Sample faster than the debounced commit so a delete that lands before the
    // add is caught rather than averaged away.
    for sample in 0..20 {
        let paths: Vec<String> = search_results(&f, token, "hidewindowword")
            .await
            .iter()
            .filter_map(|h| h["fullpath"].as_str().map(str::to_string))
            .collect();
        assert!(
            paths
                .iter()
                .any(|p| p == "/docs/note.txt" || p == "/manuals/note.txt"),
            "sample {sample}: the document is in neither path: {paths:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// A sync client that renames a directory reports it as a single directory
/// event; the files inside must still move in the index.
#[tokio::test]
async fn test_sync_dir_rename_updates_index() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;
    let content = b"syncdirrenameword";

    let c1 = common::sync_commit(
        &f.client,
        &f.sync_token,
        &f.repo_id,
        &[],
        &[("docs", &[("note.txt", content.as_slice(), 0o100644)])],
        None,
    )
    .await;

    common::sync_commit(
        &f.client,
        &f.sync_token,
        &f.repo_id,
        &[],
        &[("manuals", &[("note.txt", content.as_slice(), 0o100644)])],
        Some(&c1),
    )
    .await;

    wait_for_paths(
        &f,
        token,
        "syncdirrenameword",
        &["/manuals/note.txt"],
        &["/docs/note.txt"],
    )
    .await;
}

/// A directory needs its own index document: it is a search result (and the
/// `obj_type=dir` filter's only source) and it moves or disappears with the
/// path, independently of the files below it.
#[tokio::test]
async fn test_directory_document_follows_create_move_and_delete() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;
    let indexer = f.server.state.text_indexer().expect("indexer").clone();

    assert_eq!(
        f.client
            .create_dir(token, &f.repo_id, "/pics")
            .await
            .status(),
        201
    );
    assert!(
        wait_for(INDEX_WAIT, || async {
            indexer
                .doc_states(&f.repo_id, &["/pics".to_string()])
                .expect("states")
                .get("/pics")
                .is_some_and(|state| state.status == server::indexer::DocStatus::Dir)
        })
        .await,
        "a created directory must get a directory document"
    );

    // Rename it: the document moves with the directory.
    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/dir/?p=/pics", f.repo_id),
            Some(token),
            &[("operation", "rename"), ("newname", "photos")],
        )
        .await;
    assert_eq!(resp.status(), 200, "rename should succeed");
    assert!(
        wait_for(INDEX_WAIT, || async {
            let states = indexer
                .doc_states(&f.repo_id, &["/pics".to_string(), "/photos".to_string()])
                .expect("states");
            !states.contains_key("/pics")
                && states
                    .get("/photos")
                    .is_some_and(|state| state.status == server::indexer::DocStatus::Dir)
        })
        .await,
        "the directory document must move to the new path"
    );

    // Delete it: no document may remain.
    let resp = f
        .client
        .delete(
            &format!("/api2/repos/{}/dir/?p=/photos", f.repo_id),
            Some(token),
        )
        .await;
    assert_eq!(resp.status(), 200, "delete should succeed");
    assert!(
        wait_for(INDEX_WAIT, || async {
            indexer
                .doc_states(&f.repo_id, &["/photos".to_string()])
                .expect("states")
                .is_empty()
        })
        .await,
        "deleting a directory must drop its document"
    );
}

/// Deleting a directory must drop the index entries of every file inside it,
/// not just a document for the directory path itself.
#[tokio::test]
async fn test_dir_delete_cleans_index_subtree() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    assert_eq!(
        f.client
            .create_dir(token, &f.repo_id, "/gone")
            .await
            .status(),
        201
    );
    assert_eq!(
        f.client
            .upload_file(token, &f.repo_id, "/gone", "note.txt", b"dirdelword")
            .await
            .status(),
        200
    );

    let resp = f
        .client
        .delete(
            &format!("/api2/repos/{}/dir/?p=/gone", f.repo_id),
            Some(token),
        )
        .await;
    assert_eq!(resp.status(), 200, "dir delete failed");

    wait_for_paths(&f, token, "dirdelword", &[], &["/gone/note.txt"]).await;
}

/// The same for a directory deleted by a sync client: the directory is reported
/// once, so the files under it must be cleared explicitly.
#[tokio::test]
async fn test_sync_dir_delete_cleans_index_subtree() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;
    let content = b"syncdirdelword";

    let c1 = common::sync_commit(
        &f.client,
        &f.sync_token,
        &f.repo_id,
        &[],
        &[("gone", &[("note.txt", content.as_slice(), 0o100644)])],
        None,
    )
    .await;
    // Commit 2 drops the directory from the root.
    common::sync_commit(&f.client, &f.sync_token, &f.repo_id, &[], &[], Some(&c1)).await;

    wait_for_paths(&f, token, "syncdirdelword", &[], &["/gone/note.txt"]).await;
}

/// Batch delete → all files removed from index.
#[tokio::test]
async fn test_batch_delete_cleans_index() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    for i in 0..3 {
        let name = format!("batch-{}.txt", i);
        let content = format!("batch content {}", i);
        let resp = f
            .client
            .upload_file(token, &f.repo_id, "/", &name, content.as_bytes())
            .await;
        assert_eq!(resp.status(), 200);
    }

    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "batch").await;
            results.len() >= 3
        })
        .await,
        "should find batch files in index"
    );

    let resp = f
        .client
        .post_json(
            "/api/v2.1/repos/batch-delete-item/",
            Some(token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "parent_dir": "/",
                "dirents": ["batch-0.txt", "batch-1.txt", "batch-2.txt"]
            }),
        )
        .await;
    assert_eq!(resp.status(), 200);

    // Search again — should not find batch content (poll for the delete to
    // commit). Filenames might still match via the FS tree walk, so assert the
    // content term "batch content 0" is gone rather than an empty result set.
    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "batch+0").await;
            !results
                .iter()
                .any(|r| r["fullpath"].as_str().unwrap_or("").contains("batch-0.txt"))
        })
        .await,
        "batch delete should remove the content index entry"
    );
}

/// Multiple repos — content search should only find accessible files.
#[tokio::test]
async fn test_content_search_multi_repo() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "unique.txt", b"unique term xyz987")
        .await;
    assert_eq!(resp.status(), 200);

    let repo2_id = common::create_test_repo(&f.client, token, "second-repo").await;
    let resp = f
        .client
        .upload_file(token, &repo2_id, "/", "other.txt", b"unique term xyz987")
        .await;
    assert_eq!(resp.status(), 200);

    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "xyz987").await;
            results.len() == 2
        })
        .await,
        "should find content in both repos for same user"
    );
}

/// Reindex endpoint should rebuild the index from storage.
#[tokio::test]
async fn test_reindex_endpoint() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f
        .client
        .upload_file(
            token,
            &f.repo_id,
            "/",
            "reindexable.txt",
            b"reindexable content",
        )
        .await;
    assert_eq!(resp.status(), 200);

    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "reindexable").await;
            !results.is_empty()
        })
        .await,
        "file should be indexed before reindex"
    );

    let resp = f
        .client
        .post_json(
            "/api/reindex/",
            Some(token),
            &serde_json::json!({"repo_id": f.repo_id}),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "ok");
    let task_id = body["task_id"].as_str().unwrap().to_string();

    let mut progress: serde_json::Value = serde_json::json!({});
    for _ in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let resp = f
            .client
            .get(
                &format!("/api/reindex-progress/?task_id={task_id}"),
                Some(token),
            )
            .await;
        assert_eq!(resp.status(), 200);
        progress = resp.json().await.unwrap();
        if progress["state"] == "completed" || progress["state"] == "failed" {
            break;
        }
    }
    assert_eq!(progress["state"], "completed");
    assert!(progress["indexed"].as_u64().unwrap() >= 1);
}

/// A reindex checks in before every file, so a busy server parks the pass
/// instead of letting it run to completion.
/// The catalog declares `chunkable` for this job. Without a checkpoint in the
/// body that declaration is a lie: the run is handed a gate and never uses it.
#[tokio::test]
async fn a_reindex_pass_parks_while_the_server_is_busy() {
    use server::tasks::admission::LoadThresholds;
    use server::tasks::run::{JobState, RunId};

    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    // Several files, so the pass has more than one boundary to stop at.
    for i in 0..8 {
        let resp = f
            .client
            .upload_file(
                token,
                &f.repo_id,
                "/",
                &format!("parkable-{i}.txt"),
                format!("parkable content number {i}").as_bytes(),
            )
            .await;
        assert_eq!(resp.status(), 200, "upload {i} should succeed");
    }

    // Load awareness on, with a threshold a single in-flight request exceeds.
    let tasks = &f.server.state.tasks;
    tasks.configure_load(true, 1);
    tasks.set_load_thresholds(LoadThresholds {
        max_inflight_requests: 0,
        max_db_utilization: 1.0,
        max_worker_busy_pct: 100,
    });

    // Hold the server busy for the whole pass.
    let busy = tasks.load().request_guard();

    let resp = f
        .client
        .post_json(
            "/api/reindex/",
            Some(token),
            &serde_json::json!({"repo_id": f.repo_id}),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let task_id = resp.json::<serde_json::Value>().await.unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let run_id = RunId::from_client(task_id);

    assert!(
        wait_for(std::time::Duration::from_secs(10), || async {
            tasks.store().get(&run_id).map(|run| run.state) == Some(JobState::Yielded)
        })
        .await,
        "a busy server must park the reindex pass"
    );

    // It stays parked: nothing advances while the load is still on.
    for _ in 0..5 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(
            tasks.store().get(&run_id).map(|run| run.state),
            Some(JobState::Yielded)
        );
    }

    // The server goes quiet, and the pass finishes on its own.
    drop(busy);
    assert!(
        wait_for(std::time::Duration::from_secs(30), || async {
            tasks
                .store()
                .get(&run_id)
                .is_some_and(|run| run.state.is_terminal())
        })
        .await,
        "the pass must finish once the server is quiet"
    );

    let run = tasks.store().get(&run_id).unwrap();
    assert_eq!(run.state, JobState::Succeeded);
    // Parking held the pass back without making it skip work.
    assert_eq!(
        Some(run.progress.done),
        run.progress.total,
        "every file should still have been visited"
    );
    assert_eq!(run.progress.done, 8);
}

/// A pass stopped at a checkpoint ends as a cancellation, not as a failure.
/// The abandoned pass surfaces as an opaque error; the job body is what turns
/// it back into the terminal state the caller actually asked for.
#[tokio::test]
async fn a_parked_reindex_cancels_rather_than_fails() {
    use server::tasks::admission::LoadThresholds;
    use server::tasks::run::{JobState, RunId, Viewer};

    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    for i in 0..4 {
        let resp = f
            .client
            .upload_file(
                token,
                &f.repo_id,
                "/",
                &format!("cancel-{i}.txt"),
                format!("cancel content {i}").as_bytes(),
            )
            .await;
        assert_eq!(resp.status(), 200, "upload {i} should succeed");
    }

    let tasks = &f.server.state.tasks;
    tasks.configure_load(true, 1);
    tasks.set_load_thresholds(LoadThresholds {
        max_inflight_requests: 0,
        max_db_utilization: 1.0,
        max_worker_busy_pct: 100,
    });

    // The server stays busy for the whole test, so the pass can only end
    // because it was cancelled.
    let _busy = tasks.load().request_guard();

    let resp = f
        .client
        .post_json(
            "/api/reindex/",
            Some(token),
            &serde_json::json!({"repo_id": f.repo_id}),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let task_id = resp.json::<serde_json::Value>().await.unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let run_id = RunId::from_client(task_id);

    assert!(
        wait_for(std::time::Duration::from_secs(10), || async {
            tasks.store().get(&run_id).map(|run| run.state) == Some(JobState::Yielded)
        })
        .await,
        "a busy server must park the reindex pass"
    );

    tasks.cancel(&run_id, Viewer::user(f.user_id)).unwrap();
    assert!(
        wait_for(std::time::Duration::from_secs(10), || async {
            tasks
                .store()
                .get(&run_id)
                .is_some_and(|run| run.state.is_terminal())
        })
        .await,
        "a cancelled pass must reach a terminal state"
    );
    assert_eq!(
        tasks.store().get(&run_id).unwrap().state,
        JobState::Cancelled
    );
}

/// Upload a binary image, then use index_file_text to associate extracted text.
#[tokio::test]
async fn test_index_file_text_for_binary() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f
        .client
        .upload_file(
            token,
            &f.repo_id,
            "/",
            "screenshot.png",
            b"\x89PNG\r\n\x1a\nbinary pixel data here",
        )
        .await;
    assert_eq!(resp.status(), 200);

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "signal.txt", b"commit signal text")
        .await;
    assert_eq!(resp.status(), 200);
    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "signal").await;
            !results.is_empty()
        })
        .await,
        "signal file should be indexed"
    );

    let results = search_results(&f, token, "vision+model").await;
    assert!(
        results.is_empty(),
        "binary file should not be indexed at upload"
    );

    let resp = f
        .client
        .post_json(
            "/api/index-file-text/",
            Some(token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/screenshot.png",
                "text": "This screenshot shows the login page with username and password fields. The vision model extracted this text."
            }),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "ok");

    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "vision+model+extracted").await;
            !results.is_empty() && results[0]["name"].as_str().unwrap_or("") == "screenshot.png"
        })
        .await,
        "should find image via custom text index"
    );

    let resp = f
        .client
        .post_json(
            "/api/index-file-text/",
            Some(token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/screenshot.png",
                "text": "Updated text from a different vision model run."
            }),
        )
        .await;
    assert_eq!(resp.status(), 200);

    assert!(
        wait_for(INDEX_WAIT, || async {
            let old_results = search_results(&f, token, "login+page+username").await;
            let new_results = search_results(&f, token, "different+vision+model").await;
            old_results.is_empty()
                && !new_results.is_empty()
                && new_results[0]["name"].as_str().unwrap_or("") == "screenshot.png"
        })
        .await,
        "old text should be replaced by updated text"
    );
}

/// Prefix matching: search "case" should find file containing "Caseend".
#[tokio::test]
async fn test_prefix_matching_in_content() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f
        .client
        .upload_file(
            token,
            &f.repo_id,
            "/",
            "readme.md",
            b"This file mentions Caseend which is a compound word.",
        )
        .await;
    assert_eq!(resp.status(), 200);

    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "Caseend").await;
            !results.is_empty()
        })
        .await,
        "exact match should find Caseend"
    );
    let results = search_results(&f, token, "Caseend").await;
    assert_eq!(results[0]["name"], "readme.md");

    let results = search_results(&f, token, "case").await;
    assert!(!results.is_empty(), "prefix 'case' should match 'Caseend'");
    assert_eq!(results[0]["name"], "readme.md");
}

/// Invalid query syntax (regex, field:foo, unbalanced quotes) should
/// return 200 with an empty result set, not a 500 error.
#[tokio::test]
async fn test_invalid_query_syntax_returns_empty_not_500() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "doc.txt", b"some content here")
        .await;
    assert_eq!(resp.status(), 200);
    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "content").await;
            !results.is_empty()
        })
        .await,
        "file should be indexed"
    );

    for bad_query in &[
        "/.*a.*b.*/",   // regex syntax (disabled by default)
        "field:value",  // field-qualified query on non-existent field
        "\"unbalanced", // unbalanced quote
        "(a OR b",      // unbalanced paren
        "a~",           // fuzzy without valid distance
    ] {
        let resp = f
            .client
            .get(
                &format!("/api2/search/?q={bad_query}&search_filename_only=false"),
                Some(token),
            )
            .await;
        assert_eq!(
            resp.status(),
            200,
            "query {bad_query:?} should return 200, not 500"
        );
        let body: serde_json::Value = resp.json().await.unwrap();
        let results = body["results"].as_array().unwrap();
        assert!(
            results.is_empty(),
            "query {bad_query:?} should return empty results"
        );
    }
}

/// A Chinese query with one wrong (OCR-like) character still finds the document
/// through the bigram-overlap fallback, and says so.
#[tokio::test]
async fn test_cjk_typo_fallback_finds_content() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;
    assert_eq!(
        f.client
            .upload_file(
                token,
                &f.repo_id,
                "/",
                "machine-learning.txt",
                "机器学习是人工智能的一个分支".as_bytes(),
            )
            .await
            .status(),
        200
    );
    let indexer = f.server.state.text_indexer().expect("indexer").clone();
    assert!(
        wait_for(INDEX_WAIT, || async {
            indexer
                .get_indexed_content(&f.repo_id, "/machine-learning.txt")
                .await
                .ok()
                .flatten()
                .is_some()
        })
        .await,
        "the content must be committed before the fallback can see it"
    );

    let hits = search_results(&f, token, "机械学习").await;
    assert!(
        !hits.is_empty(),
        "one wrong Chinese character should still find the document"
    );
    assert_eq!(hits[0]["match_type"], "approximate");
}

/// Filename suggestions come from the index, are scoped to accessible libraries,
/// and never expose another library's names.
#[tokio::test]
async fn test_search_suggest_returns_indexed_filenames() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;
    for name in ["project-plan.md", "project-photo.png"] {
        assert_eq!(
            f.client
                .upload_file(token, &f.repo_id, "/", name, b"content")
                .await
                .status(),
            200,
            "upload {name}"
        );
    }
    let indexer = f.server.state.text_indexer().expect("indexer").clone();
    assert!(
        wait_for(INDEX_WAIT, || async {
            for name in ["/project-plan.md", "/project-photo.png"] {
                if indexer
                    .get_indexed_content(&f.repo_id, name)
                    .await
                    .ok()
                    .flatten()
                    .is_none()
                {
                    return false;
                }
            }
            true
        })
        .await,
        "filenames must be committed before suggestions appear"
    );

    let resp = f
        .client
        .get("/api/search/suggest/?q=project", Some(token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let suggestions = body["suggestions"].as_array().unwrap();
    let names: Vec<&str> = suggestions
        .iter()
        .filter_map(|item| item["text"].as_str())
        .collect();
    assert!(names.contains(&"project-plan.md"), "{names:?}");
    assert!(names.contains(&"project-photo.png"), "{names:?}");
    assert!(
        suggestions
            .iter()
            .all(|item| item["repo_id"] == f.repo_id.as_str()),
        "suggestions must stay inside the requested library"
    );

    // The library id is validated like a search scope.
    let resp = f
        .client
        .get(
            "/api/search/suggest/?q=project&repo_id=00000000-0000-0000-0000-000000000000",
            Some(token),
        )
        .await;
    assert_eq!(resp.status(), 404);
}

/// A two-character Chinese query with an OCR confusion still finds the document
/// through the confusion-table phrase expansion.
#[tokio::test]
async fn test_cjk_ocr_confusion_fallback_finds_short_query() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;
    assert_eq!(
        f.client
            .upload_file(
                token,
                &f.repo_id,
                "/",
                "status.txt",
                "任务已经完成".as_bytes(),
            )
            .await
            .status(),
        200
    );
    let indexer = f.server.state.text_indexer().expect("indexer").clone();
    assert!(
        wait_for(INDEX_WAIT, || async {
            indexer
                .get_indexed_content(&f.repo_id, "/status.txt")
                .await
                .ok()
                .flatten()
                .is_some()
        })
        .await,
        "the content must be committed before the fallback can see it"
    );

    let hits = search_results(&f, token, "己经").await;
    assert!(
        !hits.is_empty(),
        "the 己/已 OCR confusion should still find the text"
    );
    assert_eq!(hits[0]["match_type"], "approximate");
}

/// A single typo in an English content word still finds the document through
/// the one-edit fallback, once the exact pass came back empty.
/// A single typo in an English content word still finds the document through
/// the one-edit fallback, once the exact pass came back empty.
#[tokio::test]
async fn test_typo_fallback_finds_content() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;
    assert_eq!(
        f.client
            .upload_file(
                token,
                &f.repo_id,
                "/",
                "installation-guide.txt",
                b"installation instructions for the server",
            )
            .await
            .status(),
        200
    );
    let indexer = f.server.state.text_indexer().expect("indexer").clone();
    assert!(
        wait_for(INDEX_WAIT, || async {
            indexer
                .get_indexed_content(&f.repo_id, "/installation-guide.txt")
                .await
                .ok()
                .flatten()
                .is_some()
        })
        .await,
        "the exact word must be committed to the index first"
    );

    let hits = search_results(&f, token, "instalation").await;
    assert!(
        !hits.is_empty(),
        "a one-letter typo should fall back to fuzzy matching"
    );
    assert_eq!(hits[0]["name"], "installation-guide.txt");
}

/// Overly long keyword should return 200 with empty results, not reach Tantivy.
#[tokio::test]
async fn test_overlong_keyword_returns_empty() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let long_query = "a".repeat(300); // exceeds MAX_KEYWORD_LEN (256)
    let resp = f
        .client
        .get(&format!("/api2/search/?q={long_query}"), Some(token))
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let results = body["results"].as_array().unwrap();
    assert!(results.is_empty(), "overlong keyword should return empty");
}

async fn search_results_with_repo(
    f: &common::TestFixture,
    token: &str,
    q: &str,
    search_repo: Option<&str>,
) -> Vec<serde_json::Value> {
    let mut url = format!("/api2/search/?q={q}&search_filename_only=false");
    if let Some(repo) = search_repo {
        url.push_str(&format!("&search_repo={repo}"));
    }
    let resp = f.client.get(&url, Some(token)).await;
    assert_eq!(resp.status(), 200, "search should return 200, url={url}");
    resp.json::<serde_json::Value>().await.unwrap()["results"]
        .as_array()
        .unwrap()
        .clone()
}

/// Regression: a user with no accessible repos must not be able to use
/// the full-text index to read another user's filenames or content. An empty
/// accessible-repo set used to be passed to the indexer as "no filter".
#[tokio::test]
async fn test_zero_repo_user_cannot_search_other_repos() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f
        .client
        .upload_file(
            token,
            &f.repo_id,
            "/",
            "topsecretfile.txt",
            b"zqxjwv secret payload",
        )
        .await;
    assert_eq!(resp.status(), 200, "upload should succeed");

    assert!(
        wait_for(INDEX_WAIT, || async {
            !search_results(&f, token, "zqxjwv").await.is_empty()
        })
        .await,
        "victim should find their own indexed file"
    );

    let other = common::TestFixture::no_repo("nosy@example.com", "password").await;
    let other_token = &other.api_token;

    for (q, repo) in [
        ("zqxjwv", None),        // no search_repo at all
        ("topsecretfile", None), // filename term
    ] {
        let results = search_results_with_repo(&other, other_token, q, repo).await;
        assert!(
            results.is_empty(),
            "zero-repo user must not see other repos' files (q={q:?}), got {results:?}"
        );
    }
    // A named library that does not exist on this server is 404; the previous
    // contract (200 with an empty list) leaked less but disagreed with the
    // reference server. Either way no hit may come back.
    for repo in [f.repo_id.as_str(), "00000000-0000-0000-0000-000000000000"] {
        let resp = other
            .client
            .get(
                &format!("/api2/search/?q=zqxjwv&search_filename_only=false&search_repo={repo}"),
                Some(other_token),
            )
            .await;
        assert_eq!(resp.status(), 404, "search_repo={repo}");
    }

    let resp = other
        .client
        .get(
            "/api2/search/?q=topsecretfile&search_filename_only=true",
            Some(other_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(
        body["results"].as_array().unwrap().is_empty(),
        "filename-only search must not leak other repos' files"
    );
}

/// Control for a user with an accessible repo still finds their own
/// indexed content, so the fix does not disable search altogether.
#[tokio::test]
async fn test_owner_still_finds_own_content_after_search_fix() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "mine.txt", b"qqzzxx owner content")
        .await;
    assert_eq!(resp.status(), 200);

    assert!(
        wait_for(INDEX_WAIT, || async {
            !search_results(&f, token, "qqzzxx").await.is_empty()
        })
        .await,
        "owner must still find their own indexed content"
    );

    let scoped = search_results_with_repo(&f, token, "qqzzxx", Some(f.repo_id.as_str())).await;
    assert!(
        !scoped.is_empty(),
        "owner must find content when scoping to their own repo"
    );
}

/// seahub lowercases `search_repo` before comparing it against the scope keywords, so an
/// uppercase scope must still mean "search all accessible repos".
#[tokio::test]
async fn test_uppercase_search_scope_is_accepted() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "scoped.txt", b"zzqquu scoped")
        .await;
    assert_eq!(resp.status(), 200);

    assert!(
        wait_for(INDEX_WAIT, || async {
            !search_results(&f, token, "zzqquu").await.is_empty()
        })
        .await,
        "file should become searchable"
    );

    for scope in ["all", "ALL", "All", "MINE"] {
        let results = search_results_with_repo(&f, token, "zzqquu", Some(scope)).await;
        assert!(
            !results.is_empty(),
            "scope {scope:?} must search the caller's accessible repos"
        );
    }

    // A casing test for the remaining keyword. `Shared` is accepted (an
    // unknown value would be treated as a repo id and answer 404), but an
    // owner has no libraries shared *with* them.
    for scope in ["Shared", "SHARED"] {
        let results = search_results_with_repo(&f, token, "zzqquu", Some(scope)).await;
        assert!(
            results.is_empty(),
            "owner's own library must not appear under scope {scope:?}"
        );
    }

    // A repo id is still matched exactly (canonical lowercase form).
    let scoped = search_results_with_repo(&f, token, "zzqquu", Some(f.repo_id.as_str())).await;
    assert!(!scoped.is_empty(), "repo-id scoping must still work");
}

/// Absurd `page`/`per_page` values must be clamped rather than overflow.
/// `(page - 1) * per_page` was computed in `i32`, so a client could panic the
/// handler in debug/test builds (overflow check) or get a wrapped, meaningless
/// offset in release builds.
#[tokio::test]
async fn test_search_pagination_is_clamped() {
    let f = common::TestFixture::new_with_index().await;

    for query in [
        "?q=no-such-file-anywhere&page=1000000&per_page=10000000",
        "?q=no-such-file-anywhere&page=2147483647&per_page=2147483647",
        "?q=no-such-file-anywhere&page=0&per_page=0",
    ] {
        let resp = f
            .client
            .get(&format!("/api2/search/{query}"), Some(&f.api_token))
            .await;
        assert_eq!(resp.status(), 200, "query {query} should not fail");
        let body: serde_json::Value = resp.json().await.unwrap();
        assert!(
            body["results"].as_array().unwrap().is_empty(),
            "no results expected for {query}"
        );
    }

    let body: serde_json::Value = f
        .client
        .get(
            "/api2/search/?q=no-such-file-anywhere&page=1&per_page=10",
            Some(&f.api_token),
        )
        .await
        .json()
        .await
        .unwrap();
    assert!(body["results"].is_array());
}

/// The low-load backfill is what indexes files the pipeline never saw: files
/// that predate it, and files an extractor gained support for since.
/// The document is removed by hand to stand in for "this file was uploaded
/// before the pipeline existed"; the pass must find it from the repository tree
/// alone, and a second pass must then find nothing left to do.
#[tokio::test]
async fn a_backfill_pass_indexes_a_file_the_index_never_saw() {
    use server::service::index::IndexService;
    use server::tasks::spec::JobKey;

    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;
    let path = "/legacy-note.txt";

    let resp = f
        .client
        .upload_file(
            token,
            &f.repo_id,
            "/",
            "legacy-note.txt",
            b"backfill unique needle",
        )
        .await;
    assert_eq!(resp.status(), 200, "upload should succeed");

    // Wait until the scheduled index run has both written the document and
    // finished, so removing it below is not racing a run in flight.
    assert!(
        wait_for(INDEX_WAIT, || async {
            !search_results(&f, token, "needle").await.is_empty()
                && f.server
                    .state
                    .tasks
                    .store()
                    .count_active(JobKey::IndexFiles, None)
                    == 0
        })
        .await,
        "the upload should have been indexed"
    );

    let indexer = f.server.state.indexer.clone().expect("indexer is enabled");
    indexer
        .delete_file_async(&f.repo_id, path)
        .await
        .expect("delete the document");
    indexer.commit().expect("commit the delete");
    assert!(
        search_results(&f, token, "needle").await.is_empty(),
        "the file is invisible to search until it is indexed again"
    );

    let svc = IndexService::new(
        f.server.repos.clone(),
        f.server.state.block_store.clone(),
        indexer.clone(),
        f.server.state.config.clone(),
    );
    let cursor = std::sync::Arc::new(std::sync::Mutex::new(0usize));
    let report = svc.backfill_pass(None, &cursor).await.expect("pass runs");
    assert!(
        report.counts.indexed >= 1,
        "the pass should have indexed the file: {report:?}"
    );
    indexer.commit().expect("commit");

    assert!(
        wait_for(INDEX_WAIT, || async {
            !search_results(&f, token, "needle").await.is_empty()
        })
        .await,
        "the backfilled file should be searchable"
    );

    let report = svc.backfill_pass(None, &cursor).await.expect("pass runs");
    assert_eq!(
        report.counts.indexed, 0,
        "nothing is left to index: {report:?}"
    );
}

/// Ask the server to index one path synchronously and report whether it
/// became searchable.
async fn reindex_path(f: &common::TestFixture, token: &str, path: &str) -> bool {
    let resp = f
        .client
        .post_json(
            &format!("/api/repos/{}/file/reindex/", f.repo_id),
            Some(token),
            &serde_json::json!({ "p": path }),
        )
        .await;
    assert_eq!(resp.status(), 200, "reindex {path} should succeed");
    let body: serde_json::Value = resp.json().await.unwrap();
    body["indexed"].as_bool().expect("indexed flag")
}

/// Every document format the extractor claims is parsed and becomes
/// searchable — the PDF from its text object, the Office files from their
/// package parts.
#[tokio::test]
async fn document_formats_are_searchable() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let documents: [(&str, Vec<u8>, &str); 4] = [
        (
            "report.pdf",
            common::minimal_pdf("zebraquartz"),
            "zebraquartz",
        ),
        (
            "notes.docx",
            common::minimal_docx("wombatpuzzle"),
            "wombatpuzzle",
        ),
        (
            "book.xlsx",
            common::minimal_xlsx("xylophonebudget"),
            "xylophonebudget",
        ),
        (
            "talk.pptx",
            common::minimal_pptx("narwhaloverview"),
            "narwhaloverview",
        ),
    ];

    for (name, data, _) in &documents {
        let resp = f
            .client
            .upload_file(token, &f.repo_id, "/", name, data)
            .await;
        assert_eq!(resp.status(), 200, "upload {name} should succeed");
    }

    for (name, _, keyword) in &documents {
        assert!(
            wait_for(std::time::Duration::from_secs(60), || async {
                !search_results(&f, token, keyword).await.is_empty()
            })
            .await,
            "{name} content should be searchable"
        );
    }
}

/// Files the extractor cannot turn into text are recorded as skipped, and
/// neither the request nor the batch that carried them fails.
/// Three shapes: a damaged container the lenient reader still opens, input that
/// is not a PDF at all, and an Office package that claims to expand far past
/// the extraction budget. The last one is the shape a crafted file takes, and
/// it is exercised through the whole pipeline rather than only in a unit test.
#[tokio::test]
async fn an_unreadable_document_is_skipped_without_breaking_the_batch() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let bomb = common::bomb_docx();
    let unreadable: [(&str, &[u8]); 3] = [
        ("corrupt.pdf", include_bytes!("fixtures/corrupt.pdf")),
        (
            "garbage.pdf",
            b"this file is not a PDF, whatever its name says" as &[u8],
        ),
        ("bomb.docx", bomb.as_slice()),
    ];

    for (name, data) in unreadable {
        let resp = f
            .client
            .upload_file(token, &f.repo_id, "/", name, data)
            .await;
        assert_eq!(resp.status(), 200, "upload {name} should succeed");
    }

    for (name, _) in unreadable {
        let path = format!("/{name}");
        assert!(
            !reindex_path(&f, token, &path).await,
            "{name} must not report as indexed"
        );
    }

    // The server is still working: a file uploaded afterwards still reaches
    // the index.
    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "after.txt", b"aftermath signal")
        .await;
    assert_eq!(resp.status(), 200);
    assert!(
        wait_for(std::time::Duration::from_secs(30), || async {
            !search_results(&f, token, "aftermath").await.is_empty()
        })
        .await,
        "an unreadable document must not stop later files from being indexed"
    );
}

/// A PDF with no text layer parses fine and yields nothing. That is a skip,
/// not an indexed document with empty content — the file stays findable by
/// name, which is all it has.
#[tokio::test]
async fn a_document_without_a_text_layer_is_not_indexed() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    let resp = f
        .client
        .upload_file(
            token,
            &f.repo_id,
            "/",
            "blank.pdf",
            &common::minimal_pdf(""),
        )
        .await;
    assert_eq!(resp.status(), 200);

    assert!(
        !reindex_path(&f, token, "/blank.pdf").await,
        "a document with no extractable text must not report as indexed"
    );

    assert!(
        wait_for(INDEX_WAIT, || async {
            let results = search_results(&f, token, "blank").await;
            results
                .iter()
                .any(|r| r["name"].as_str().is_some_and(|n| n == "blank.pdf"))
        })
        .await,
        "an unindexed document should still be findable by filename"
    );
}

/// A document larger than the cap is skipped rather than read: the pipeline
/// must not spend a block read on a file it cannot parse from a prefix.
#[tokio::test]
async fn an_oversized_document_is_skipped() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    // A valid PDF header followed by filler, larger than the structured cap.
    let mut oversized = common::minimal_pdf("zebraquartz");
    oversized.resize(server::indexer::extract::MAX_STRUCTURED_BYTES + 1, 0x20);

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "huge.pdf", &oversized)
        .await;
    assert_eq!(resp.status(), 200, "upload should succeed");

    assert!(
        !reindex_path(&f, token, "/huge.pdf").await,
        "an oversized document must not report as indexed"
    );
}

/// The headline of the upgrade: a file the *previous* extractor examined and
/// skipped becomes searchable on the next quiet pass, with no manual rebuild.
/// The file content is unchanged and the recorded `fs_id` still matches, so the
/// only thing marking it stale is the extractor version — which is exactly the
/// mechanism that picks up libraries indexed before PDF support existed.
#[tokio::test]
async fn a_backfill_pass_picks_up_what_an_older_extractor_skipped() {
    use server::indexer::extract::EXTRACTOR_VERSION;
    use server::indexer::{DocMeta, DocStatus};
    use server::service::index::IndexService;
    use server::tasks::spec::JobKey;
    use std::sync::{Arc, Mutex};

    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;
    let path = "/handbook.pdf";

    let resp = f
        .client
        .upload_file(
            token,
            &f.repo_id,
            "/",
            "handbook.pdf",
            &common::minimal_pdf("upgradeneedle"),
        )
        .await;
    assert_eq!(resp.status(), 200, "upload should succeed");

    assert!(
        wait_for(std::time::Duration::from_secs(30), || async {
            !search_results(&f, token, "upgradeneedle").await.is_empty()
                && f.server
                    .state
                    .tasks
                    .store()
                    .count_active(JobKey::IndexFiles, None)
                    == 0
        })
        .await,
        "the document should be indexed to begin with"
    );

    let indexer = f.server.state.indexer.clone().expect("indexer is enabled");

    // Keep the content identity, so only the version can make this stale.
    let fs_id = indexer
        .doc_states(&f.repo_id, &[path.to_string()])
        .expect("read document states")
        .get(path)
        .expect("the document was just indexed")
        .fs_id
        .clone();
    assert!(!fs_id.is_empty(), "the document records its content id");

    indexer
        .mark_file_async(
            &f.repo_id,
            path,
            "handbook.pdf",
            DocMeta {
                fs_id: fs_id.clone(),
                extractor_version: EXTRACTOR_VERSION - 1,
                status: DocStatus::Skipped,
                attempted_at: 0,
                is_dir: false,
                mtime: 0,
                size: 0,
            },
        )
        .await
        .expect("rewrite the document as the older extractor left it");
    indexer.commit().expect("commit");

    let svc = IndexService::new(
        f.server.repos.clone(),
        f.server.state.block_store.clone(),
        indexer.clone(),
        f.server.state.config.clone(),
    );
    let cursor = Arc::new(Mutex::new(0));
    let report = svc.backfill_pass(None, &cursor).await.expect("pass runs");
    assert!(
        report.counts.indexed >= 1,
        "the version bump should make the pass re-read the file: {report:?}"
    );
    indexer.commit().expect("commit");

    assert!(
        wait_for(INDEX_WAIT, || async {
            !search_results(&f, token, "upgradeneedle").await.is_empty()
        })
        .await,
        "the document should be searchable again after the pass"
    );

    let report = svc.backfill_pass(None, &cursor).await.expect("pass runs");
    assert_eq!(
        report.counts.indexed, 0,
        "the file is current again: {report:?}"
    );
}

/// OCR turns a picture's text into searchable content under the existing
/// repository ACL. The fixture is the sample page from the PP-OCRv6 example.
#[tokio::test]
async fn test_ocr_makes_image_text_searchable() {
    let _permit = ocr_test_permit().await;
    let f = common::TestFixture::new_with_index_and_ocr().await;
    let token = &f.api_token;
    let bytes = include_bytes!("fixtures/ocr/sample.png");

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "sample.png", bytes)
        .await;
    assert_eq!(resp.status(), 200, "upload should succeed");

    assert!(
        wait_for(OCR_SETTLE, || async {
            let results = search_results(&f, token, "Markov").await;
            results
                .iter()
                .any(|result| result["fullpath"] == "/sample.png")
        })
        .await,
        "the OCR text should make the picture searchable"
    );

    let results = search_results(&f, token, "Markov").await;
    let hit = results
        .iter()
        .find(|result| result["fullpath"] == "/sample.png")
        .expect("the picture is a hit");
    assert_eq!(hit["name"], "sample.png");
    assert!(
        hit["content_highlight"]
            .as_str()
            .is_some_and(|highlight| highlight.to_lowercase().contains("markov")),
        "the hit should carry the OCR text: {hit}"
    );
}

/// With OCR off, the same picture is still a filename hit but contributes no
/// content, so a word that only appears in the image finds nothing.
#[tokio::test]
async fn test_ocr_off_leaves_image_text_unindexed() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;
    let bytes = include_bytes!("fixtures/ocr/sample.png");

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "sample.png", bytes)
        .await;
    assert_eq!(resp.status(), 200, "upload should succeed");

    // Let the upload's index job observe and record the image as skipped.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let results = search_results(&f, token, "Markov").await;
    assert!(
        results
            .iter()
            .all(|result| result["fullpath"] != "/sample.png"),
        "an image with OCR off must not contribute content: {results:?}"
    );
}

/// Enabling OCR after a library already skipped its images re-examines those
/// images on the next pass, without bumping the extractor version or rebuilding
/// the whole index.
#[tokio::test]
async fn test_enabling_ocr_later_rechecks_skipped_images() {
    use server::service::index::IndexService;

    let _permit = ocr_test_permit().await;
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;
    let bytes = include_bytes!("fixtures/ocr/sample.png");

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "sample.png", bytes)
        .await;
    assert_eq!(resp.status(), 200, "upload should succeed");

    // Wait until the automatic pass has recorded the image as skipped (OCR off).
    let indexer = f.server.state.text_indexer().expect("indexer").clone();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let states = indexer
            .doc_states(&f.repo_id, &["/sample.png".to_string()])
            .expect("states");
        if states
            .get("/sample.png")
            .is_some_and(|state| state.status == server::indexer::DocStatus::Skipped)
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the upload was not indexed as skipped"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    // Turn OCR on in the live snapshot, the way a saved setting does.
    let mut config = (*f.server.state.config.get()).clone();
    config.ocr.enabled = true;
    f.server.state.config.replace(config);

    let svc = IndexService::new(
        f.server.repos.clone(),
        f.server.state.block_store.clone(),
        indexer,
        f.server.state.config.clone(),
    );
    let cursor = std::sync::Arc::new(std::sync::Mutex::new(0usize));
    let report = svc.backfill_pass(None, &cursor).await.expect("backfill");
    assert!(report.counts.indexed >= 1, "{report:?}");

    assert!(
        wait_for(OCR_SETTLE, || async {
            search_results(&f, token, "Markov")
                .await
                .iter()
                .any(|result| result["fullpath"] == "/sample.png")
        })
        .await,
        "the re-examined image should be searchable"
    );
}

/// A PDF with no text layer is rendered page by page and becomes searchable by
/// the words in the scan.
#[tokio::test]
async fn test_ocr_makes_scanned_pdf_searchable() {
    let _permit = ocr_test_permit().await;
    let f = common::TestFixture::new_with_index_and_ocr().await;
    let token = &f.api_token;
    let bytes = common::scanned_pdf();

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "scan.pdf", &bytes)
        .await;
    assert_eq!(resp.status(), 200, "upload should succeed: {resp:?}");

    assert!(
        wait_for(OCR_SETTLE, || async {
            search_results(&f, token, "Markov")
                .await
                .iter()
                .any(|result| result["fullpath"] == "/scan.pdf")
        })
        .await,
        "the OCR text of the scanned PDF should be searchable"
    );

    let results = search_results(&f, token, "Markov").await;
    let hit = results
        .iter()
        .find(|result| result["fullpath"] == "/scan.pdf")
        .expect("the PDF is a hit");
    assert!(
        hit["content_highlight"]
            .as_str()
            .is_some_and(|highlight| highlight.to_lowercase().contains("markov")),
        "the hit should carry the OCR text: {hit}"
    );
}

/// A mixed PDF keeps the text page's layer and OCRs only the scan page.
#[tokio::test]
async fn test_ocr_reads_text_and_scan_pages_of_a_mixed_pdf() {
    let _permit = ocr_test_permit().await;
    let f = common::TestFixture::new_with_index_and_ocr().await;
    let token = &f.api_token;
    let bytes = common::mixed_pdf("zebraquartz");

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "mixed.pdf", &bytes)
        .await;
    assert_eq!(resp.status(), 200, "upload should succeed: {resp:?}");

    assert!(
        wait_for(OCR_SETTLE, || async {
            let markov = search_results(&f, token, "Markov").await;
            let zebra = search_results(&f, token, "zebraquartz").await;
            markov
                .iter()
                .any(|result| result["fullpath"] == "/mixed.pdf")
                && zebra
                    .iter()
                    .any(|result| result["fullpath"] == "/mixed.pdf")
        })
        .await,
        "both the typed page and the scanned page should be searchable"
    );
}

/// With OCR off, a scanned PDF contributes no content.
#[tokio::test]
async fn test_ocr_off_leaves_scanned_pdf_unindexed() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;
    let bytes = common::scanned_pdf();

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "scan.pdf", &bytes)
        .await;
    assert_eq!(resp.status(), 200, "upload should succeed: {resp:?}");

    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let results = search_results(&f, token, "Markov").await;
    assert!(
        results
            .iter()
            .all(|result| result["fullpath"] != "/scan.pdf"),
        "a scanned PDF with OCR off must not contribute content: {results:?}"
    );
}

/// Enabling OCR later re-examines a scanned PDF the index skipped earlier.
#[tokio::test]
async fn test_enabling_ocr_later_rechecks_skipped_scanned_pdf() {
    use server::service::index::IndexService;

    let _permit = ocr_test_permit().await;
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;
    let bytes = common::scanned_pdf();

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "scan.pdf", &bytes)
        .await;
    assert_eq!(resp.status(), 200, "upload should succeed: {resp:?}");

    let indexer = f.server.state.text_indexer().expect("indexer").clone();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let states = indexer
            .doc_states(&f.repo_id, &["/scan.pdf".to_string()])
            .expect("states");
        if states
            .get("/scan.pdf")
            .is_some_and(|state| state.status == server::indexer::DocStatus::Skipped)
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the scanned PDF was not indexed as skipped"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    let mut config = (*f.server.state.config.get()).clone();
    config.ocr.enabled = true;
    f.server.state.config.replace(config);

    let svc = IndexService::new(
        f.server.repos.clone(),
        f.server.state.block_store.clone(),
        indexer,
        f.server.state.config.clone(),
    );
    let cursor = std::sync::Arc::new(std::sync::Mutex::new(0usize));
    let report = svc.backfill_pass(None, &cursor).await.expect("backfill");
    assert!(report.counts.indexed >= 1, "{report:?}");

    assert!(
        wait_for(OCR_SETTLE, || async {
            search_results(&f, token, "Markov")
                .await
                .iter()
                .any(|result| result["fullpath"] == "/scan.pdf")
        })
        .await,
        "the re-examined scanned PDF should be searchable"
    );
}

/// A corrupt PDF is a terminal `NoText` verdict when OCR is on: it is not
/// re-read by every backfill pass.
#[tokio::test]
async fn test_corrupt_pdf_is_terminal_no_text_with_ocr() {
    use server::service::index::IndexService;

    let f = common::TestFixture::new_with_index_and_ocr().await;
    let token = &f.api_token;
    let bytes = include_bytes!("fixtures/corrupt.pdf");

    let resp = f
        .client
        .upload_file(token, &f.repo_id, "/", "corrupt.pdf", bytes)
        .await;
    assert_eq!(resp.status(), 200, "upload should succeed: {resp:?}");

    let indexer = f.server.state.text_indexer().expect("indexer").clone();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let states = indexer
            .doc_states(&f.repo_id, &["/corrupt.pdf".to_string()])
            .expect("states");
        if states
            .get("/corrupt.pdf")
            .is_some_and(|state| state.status == server::indexer::DocStatus::NoText)
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the corrupt PDF was not recorded as no text"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    let svc = IndexService::new(
        f.server.repos.clone(),
        f.server.state.block_store.clone(),
        indexer,
        f.server.state.config.clone(),
    );
    let cursor = std::sync::Arc::new(std::sync::Mutex::new(0usize));
    let report = svc.backfill_pass(None, &cursor).await.expect("backfill");
    assert_eq!(
        report.counts.indexed, 0,
        "a terminal no-text PDF must not be re-read: {report:?}"
    );
}

/// The index-text endpoint answers only for a file the tree still holds: a
/// document is derived data, and the delete path's cleanup is best-effort, so a
/// deleted or renamed path can leave one behind.
#[tokio::test]
async fn test_index_text_does_not_answer_for_a_missing_file() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    // Inject text for a path with no file behind it: the document exists, but
    // nothing in the tree may serve its content.
    let resp = f
        .client
        .post_json(
            "/api/index-file-text/",
            Some(token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/ghost.txt",
                "text": "ghost content that must not be served"
            }),
        )
        .await;
    assert_eq!(resp.status(), 200, "injecting manual text failed");

    let served = wait_for(INDEX_WAIT, || async {
        let resp = f
            .client
            .get(
                &format!("/api/repos/{}/file/index-text/?p=/ghost.txt", f.repo_id),
                Some(token),
            )
            .await;
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        body["content"].is_null()
    })
    .await;
    assert!(
        served,
        "a document whose path is not in HEAD must not be served"
    );
}

/// A copied directory stands for a subtree the copy request never names. It has
/// to be scheduled as a subtree: a single target for the directory resolves to
/// "not a file" in the index pipeline and indexes nothing.
#[tokio::test]
async fn a_copied_directory_is_indexed() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    assert_eq!(
        f.client
            .create_dir(token, &f.repo_id, "/src")
            .await
            .status(),
        201
    );
    assert_eq!(
        f.client
            .create_dir(token, &f.repo_id, "/dst")
            .await
            .status(),
        201
    );
    assert_eq!(
        f.client
            .upload_file(token, &f.repo_id, "/src", "note.txt", b"copiedsubtreeword")
            .await
            .status(),
        200
    );
    assert!(
        wait_for(INDEX_WAIT, || async {
            search_results(&f, token, "copiedsubtreeword")
                .await
                .iter()
                .any(|hit| hit["fullpath"] == "/src/note.txt")
        })
        .await,
        "the source subtree should be searchable before the copy"
    );

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/fileops/copy/?p=/", f.repo_id),
            Some(token),
            &[
                ("file_names", "src"),
                ("dst_repo", &f.repo_id),
                ("dst_dir", "/dst"),
            ],
        )
        .await;
    assert_eq!(resp.status(), 200, "batch copy failed");

    assert!(
        wait_for(INDEX_WAIT, || async {
            search_results(&f, token, "copiedsubtreeword")
                .await
                .iter()
                .any(|hit| hit["fullpath"] == "/dst/src/note.txt")
        })
        .await,
        "the copied subtree should be searchable at its new path"
    );
}

/// A path change does not change the content, so the documents move with it and
/// a text a client pinned by hand must survive. Re-extracting the moved files
/// would replace that text with the extractor's output.
#[tokio::test]
async fn a_directory_rename_keeps_a_pinned_document() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    assert_eq!(
        f.client
            .create_dir(token, &f.repo_id, "/pics")
            .await
            .status(),
        201
    );
    assert_eq!(
        f.client
            .upload_file(
                token,
                &f.repo_id,
                "/pics",
                "note.txt",
                b"originalcontentword"
            )
            .await
            .status(),
        200
    );
    assert!(
        wait_for(INDEX_WAIT, || async {
            search_results(&f, token, "originalcontentword")
                .await
                .iter()
                .any(|hit| hit["fullpath"] == "/pics/note.txt")
        })
        .await,
        "the file should be indexed before it is pinned"
    );

    let resp = f
        .client
        .post_json(
            "/api/index-file-text/",
            Some(token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/pics/note.txt",
                "text": "pinneddirectoryphrase",
            }),
        )
        .await;
    assert_eq!(resp.status(), 200, "pinning the text failed");
    assert!(
        wait_for(INDEX_WAIT, || async {
            search_results(&f, token, "pinneddirectoryphrase")
                .await
                .iter()
                .any(|hit| hit["fullpath"] == "/pics/note.txt")
        })
        .await,
        "the pinned text should be searchable before the rename"
    );

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/dir/?p=/pics", f.repo_id),
            Some(token),
            &[("operation", "rename"), ("newname", "gallery")],
        )
        .await;
    assert_eq!(resp.status(), 200, "directory rename failed");

    // The scheduled path-change batch runs quickly; this window is enough for it
    // to have run, so the assertions below are about its final state.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let pinned = search_results(&f, token, "pinneddirectoryphrase").await;
    assert!(
        pinned
            .iter()
            .any(|hit| hit["fullpath"] == "/gallery/note.txt"),
        "the pinned document should move with its directory"
    );
    let reextracted = search_results(&f, token, "originalcontentword").await;
    assert!(
        !reextracted
            .iter()
            .any(|hit| hit["fullpath"] == "/gallery/note.txt"),
        "the rename must not re-extract over a pinned document"
    );
}

/// A batch move keeps the content, so it moves the index documents instead of
/// deleting them and letting the extractor rewrite a pinned text.
#[tokio::test]
async fn a_batch_move_keeps_a_pinned_document() {
    let f = common::TestFixture::new_with_index().await;
    let token = &f.api_token;

    assert_eq!(
        f.client
            .create_dir(token, &f.repo_id, "/moved")
            .await
            .status(),
        201
    );
    assert_eq!(
        f.client
            .upload_file(token, &f.repo_id, "/", "pinmove.txt", b"pinmoveoriginal")
            .await
            .status(),
        200
    );
    assert!(
        wait_for(INDEX_WAIT, || async {
            search_results(&f, token, "pinmoveoriginal")
                .await
                .iter()
                .any(|hit| hit["fullpath"] == "/pinmove.txt")
        })
        .await,
        "the file should be indexed before it is pinned"
    );

    let resp = f
        .client
        .post_json(
            "/api/index-file-text/",
            Some(token),
            &serde_json::json!({
                "repo_id": f.repo_id,
                "path": "/pinmove.txt",
                "text": "pinnedmovephrase",
            }),
        )
        .await;
    assert_eq!(resp.status(), 200, "pinning the text failed");
    assert!(
        wait_for(INDEX_WAIT, || async {
            search_results(&f, token, "pinnedmovephrase")
                .await
                .iter()
                .any(|hit| hit["fullpath"] == "/pinmove.txt")
        })
        .await,
        "the pinned text should be searchable before the move"
    );

    let resp = f
        .client
        .post_form(
            &format!("/api2/repos/{}/fileops/move/?p=/", f.repo_id),
            Some(token),
            &[
                ("file_names", "pinmove.txt"),
                ("dst_repo", &f.repo_id),
                ("dst_dir", "/moved"),
            ],
        )
        .await;
    assert_eq!(resp.status(), 200, "batch move failed");

    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let pinned = search_results(&f, token, "pinnedmovephrase").await;
    assert!(
        pinned
            .iter()
            .any(|hit| hit["fullpath"] == "/moved/pinmove.txt"),
        "the pinned document should move with its file"
    );
    let reextracted = search_results(&f, token, "pinmoveoriginal").await;
    assert!(
        !reextracted
            .iter()
            .any(|hit| hit["fullpath"] == "/moved/pinmove.txt"),
        "the move must not re-extract over a pinned document"
    );
}
