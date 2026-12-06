use crate::common;

use base::common::CommitData;
use base::common::{DirEntryData, FsDirData, FsFileData};
use common::{TestServer, create_test_user, get_sync_token};
use infra::serialization::pack_fs;

fn random_hex_id() -> String {
    use sha1::{Digest, Sha1};
    let mut hasher = Sha1::new();
    hasher.update(rand::random::<[u8; 32]>());
    hex::encode(hasher.finalize())
}

fn make_dir_fs_data(entries: Vec<DirEntryData>) -> FsDirData {
    FsDirData {
        dirents: entries,
        obj_type: 3,
        version: 1,
    }
}

fn make_file_fs_data(block_ids: Vec<String>, size: i64) -> FsFileData {
    FsFileData {
        block_ids,
        size,
        obj_type: 1,
        version: 1,
    }
}

async fn setup_repo() -> (TestServer, String, String, String) {
    let server = TestServer::start().await;
    let client = server.client();
    create_test_user(server.db.as_ref(), "test@example.com", "password123").await;
    let resp = client.login("test@example.com", "password123").await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let api_token = body["token"].as_str().unwrap().to_string();
    let repo_id = common::create_test_repo(&client, &api_token, "FS Test").await;
    let sync_token = get_sync_token(&client, &api_token, &repo_id).await;
    (server, api_token, repo_id, sync_token)
}

/// Serialize data to JSON, compute its SHA-1 fs_id,
/// and compress with zlib. Returns (fs_id, compressed_data).
fn make_fs_entry<T: serde::Serialize>(data: &T) -> (String, Vec<u8>) {
    let json = serde_json::to_string(data).unwrap();
    let fs_id = infra::crypto::fs_id::sha1_hex(json.as_bytes());
    let compressed = pack_fs::compress_fs_data(json.as_bytes()).unwrap();
    (fs_id, compressed)
}

/// Pack FS entries into recv-fs binary: [40-byte fs_id][4-byte BE size][zlib data]...
fn pack_fs_entries(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut packed = Vec::new();
    for (fs_id, compressed) in entries {
        packed.extend_from_slice(fs_id.as_bytes());
        packed.extend_from_slice(&(compressed.len() as u32).to_be_bytes());
        packed.extend_from_slice(compressed);
    }
    packed
}

async fn upload_fs_objects(
    client: &common::client::TestClient,
    sync_token: &str,
    repo_id: &str,
    fs_entries: &[(String, Vec<u8>)],
) {
    let resp = client
        .recv_fs(sync_token, repo_id, pack_fs_entries(fs_entries))
        .await;
    assert_eq!(resp.status(), 200);
}

async fn push_commit(
    client: &common::client::TestClient,
    sync_token: &str,
    repo_id: &str,
    root_id: &str,
    parent_id: Option<&str>,
) -> String {
    // The commit id is content-addressed, so the nonce that used to make the id unique lives in
    // the description instead (it is one of the hashed fields).
    let nonce = random_hex_id();
    let now = chrono::Utc::now().timestamp();
    let commit_data = CommitData {
        commit_id: String::new(),
        repo_id: repo_id.to_string(),
        root_id: root_id.to_string(),
        creator_name: "test@example.com".to_string(),
        creator: "0000000000000000000000000000000000000000".to_string(),
        description: format!("test commit {nonce}"),
        ctime: now,
        parent_id: parent_id.map(|s| s.to_string()),
        second_parent_id: None,
        repo_name: None,
        repo_desc: None,
        repo_category: None,
        encrypted: None,
        enc_version: None,
        magic: None,
        salt: None,
        pwd_hash: None,
        pwd_hash_algo: None,
        pwd_hash_params: None,
        key: None,
        version: 1,
        conflict: None,
        new_merge: None,
    };
    let json_str = serde_json::to_string(&commit_data).unwrap();
    let (commit_id, json_str) = common::stamp_commit_id(&json_str);
    let resp = client
        .put_commit(sync_token, repo_id, &commit_id, json_str.into_bytes())
        .await;
    assert_eq!(resp.status(), 200);
    let resp = client.update_branch(sync_token, repo_id, &commit_id).await;
    assert_eq!(resp.status(), 200);
    commit_id
}

#[tokio::test]
async fn test_fs_dir_type_value() {
    let dir_data = make_dir_fs_data(vec![]);
    let json = serde_json::to_string(&dir_data).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["type"].as_i64().unwrap(), 3);
}

#[tokio::test]
async fn test_fs_file_type_value() {
    let file_data = make_file_fs_data(vec!["abc123".to_string()], 1024);
    let json = serde_json::to_string(&file_data).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["type"].as_i64().unwrap(), 1);
}

#[tokio::test]
async fn test_fs_dir_serialization_roundtrip() {
    let dir_data = make_dir_fs_data(vec![DirEntryData {
        id: random_hex_id(),
        mode: 33188,
        modifier: "user@example.com".to_string(),
        mtime: 1700000000,
        name: "test.txt".to_string(),
        size: 1024,
    }]);

    let fs_id =
        infra::crypto::fs_id::sha1_hex(serde_json::to_string(&dir_data).unwrap().as_bytes());
    assert_eq!(fs_id.len(), 40);

    let json = serde_json::to_string(&dir_data).unwrap();
    let compressed = pack_fs::compress_fs_data(json.as_bytes()).unwrap();
    let decompressed = pack_fs::decompress_fs_data(&compressed).unwrap();
    let roundtripped: FsDirData = serde_json::from_slice(&decompressed).unwrap();

    assert_eq!(roundtripped.obj_type, 3);
    assert_eq!(roundtripped.version, 1);
    assert_eq!(roundtripped.dirents.len(), 1);
    assert_eq!(roundtripped.dirents[0].name, "test.txt");
    assert_eq!(roundtripped.dirents[0].size, 1024);
}

#[tokio::test]
async fn test_fs_file_serialization_roundtrip() {
    let block_id = random_hex_id();
    let file_data = make_file_fs_data(vec![block_id.clone()], 4096);

    let fs_id =
        infra::crypto::fs_id::sha1_hex(serde_json::to_string(&file_data).unwrap().as_bytes());
    assert_eq!(fs_id.len(), 40);

    let json = serde_json::to_string(&file_data).unwrap();
    let compressed = pack_fs::compress_fs_data(json.as_bytes()).unwrap();
    let decompressed = pack_fs::decompress_fs_data(&compressed).unwrap();
    let roundtripped: FsFileData = serde_json::from_slice(&decompressed).unwrap();

    assert_eq!(roundtripped.obj_type, 1);
    assert_eq!(roundtripped.version, 1);
    assert_eq!(roundtripped.size, 4096);
    assert_eq!(roundtripped.block_ids.len(), 1);
    assert_eq!(roundtripped.block_ids[0], block_id);
}

#[tokio::test]
async fn test_recv_fs_binary_format() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();
    use infra::crypto::fs_id::sha1_hex;

    let block_data = b"hello world this is test block data";
    let block_id = sha1_hex(block_data);
    let resp = client
        .put_block(&sync_token, &repo_id, &block_id, block_data.to_vec())
        .await;
    assert_eq!(resp.status(), 200);

    let file_data = make_file_fs_data(vec![block_id.clone()], block_data.len() as i64);
    let (fs_id, _compressed) = make_fs_entry(&file_data);
    upload_fs_objects(
        &client,
        &sync_token,
        &repo_id,
        &[(fs_id.clone(), _compressed)],
    )
    .await;

    let root_dir = make_dir_fs_data(vec![DirEntryData {
        id: fs_id.clone(),
        mode: 33188,
        modifier: "test@example.com".to_string(),
        mtime: chrono::Utc::now().timestamp(),
        name: "test.txt".to_string(),
        size: block_data.len() as i64,
    }]);
    let (root_fs_id, _root_compressed) = make_fs_entry(&root_dir);
    upload_fs_objects(
        &client,
        &sync_token,
        &repo_id,
        &[(root_fs_id.clone(), _root_compressed)],
    )
    .await;

    push_commit(&client, &sync_token, &repo_id, &root_fs_id, None).await;
}

/// The official client fills a `recv-fs` pack to 1 MiB (`daemon/http-tx-mgr.c`:
/// `MAX_OBJECT_PACK_SIZE`) regardless of the entry count. A library with many
/// tiny objects therefore sends several thousand objects per pack; the old
/// 4096-entry cap rejected that upload forever, and an unchunked insert would
/// then exceed SQLite's variable limit. 9,000 objects cover both bounds.
#[tokio::test]
async fn test_recv_fs_accepts_large_pack() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let entries: Vec<(String, Vec<u8>)> = (0..9_000i64)
        .map(|size| make_fs_entry(&make_file_fs_data(vec![], size)))
        .collect();
    let resp = client
        .recv_fs(&sync_token, &repo_id, pack_fs_entries(&entries))
        .await;
    assert_eq!(
        resp.status(),
        200,
        "a 9,000-object FS pack (the client's pack limit allows this many tiny objects) must be accepted"
    );
}

#[tokio::test]
async fn test_recv_fs_invalid_obj_id() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let mut packed = Vec::new();
    packed.extend_from_slice(b"not-a-valid-hex-id!"); // 20 bytes, invalid
    packed.resize(40, b'0');
    packed.extend_from_slice(&1u32.to_be_bytes());
    packed.push(0x00);

    let resp = client.recv_fs(&sync_token, &repo_id, packed).await;
    assert_eq!(resp.status(), 400);
}

/// A directory object must be rejected when it does not declare `type: 3`.
/// The object type used to be taken from the client-supplied `type` field, so
/// dropping that field (or setting it to 1) skipped dirent-name validation
/// while the tree readers still parsed the object as a directory — letting a
/// writable member plant `..`, `/` or control characters.
#[tokio::test]
async fn test_recv_fs_dir_without_dir_type_rejected() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let payload = serde_json::json!({
        "dirents": [{"id": random_hex_id(), "mode": 33188, "mtime": 0, "name": ".."}],
        "type": 1,
        "version": 1,
    });
    let (fs_id, compressed) = make_fs_entry(&payload);
    let resp = client
        .recv_fs(
            &sync_token,
            &repo_id,
            pack_fs_entries(&[(fs_id, compressed)]),
        )
        .await;
    assert_eq!(
        resp.status(),
        400,
        "mismatched object type must be rejected"
    );
}

#[tokio::test]
async fn test_recv_fs_dir_with_traversal_name_rejected() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let payload = serde_json::json!({
        "dirents": [{"id": random_hex_id(), "mode": 16384, "mtime": 0, "name": ".."}],
        "type": 3,
        "version": 1,
    });
    let (fs_id, compressed) = make_fs_entry(&payload);
    let resp = client
        .recv_fs(
            &sync_token,
            &repo_id,
            pack_fs_entries(&[(fs_id, compressed)]),
        )
        .await;
    assert_eq!(resp.status(), 400, "`..` dirent name must be rejected");
}

#[tokio::test]
async fn test_recv_fs_truncated_body() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let packed = vec![0u8; 20];
    let resp = client.recv_fs(&sync_token, &repo_id, packed).await;
    // A body that does not end on an entry boundary is malformed: upstream
    // rejects it with 400 instead of silently storing a prefix.
    assert_eq!(resp.status(), 400);
}

#[tokio::test]
async fn test_pack_fs_returns_packed_binary() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let file_data = make_file_fs_data(vec![random_hex_id()], 256);
    let (fs_id, compressed) = make_fs_entry(&file_data);
    upload_fs_objects(
        &client,
        &sync_token,
        &repo_id,
        &[(fs_id.clone(), compressed.clone())],
    )
    .await;

    let resp = client.pack_fs(&sync_token, &repo_id, &[&fs_id]).await;
    assert_eq!(resp.status(), 200);
    let body = resp.bytes().await.unwrap();
    assert!(!body.is_empty());

    let entries = pack_fs::decode_pack_fs_entries(&body).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0, fs_id);
    assert_eq!(entries[0].1, compressed);
}

#[tokio::test]
async fn test_check_fs_partial_exists() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let file_data = make_file_fs_data(vec![random_hex_id()], 100);
    let (fs_id, compressed) = make_fs_entry(&file_data);
    upload_fs_objects(
        &client,
        &sync_token,
        &repo_id,
        &[(fs_id.clone(), compressed)],
    )
    .await;

    let fake_id = random_hex_id();
    let resp = client
        .check_fs(&sync_token, &repo_id, &[&fs_id, &fake_id])
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let missing = body.as_array().unwrap();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].as_str().unwrap(), fake_id);
}

#[tokio::test]
async fn test_fs_id_list_with_server_head() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    // A real (zero-byte) file object: the commit has to reference objects the
    // server holds — a hole in the tree is rejected with 446 — and a zero-byte
    // file needs no block, so it passes the block check as well.
    let file_data = make_file_fs_data(vec![], 0);
    let (file_fs_id, file_rc) = make_fs_entry(&file_data);
    let root_dir = make_dir_fs_data(vec![DirEntryData {
        id: file_fs_id.clone(),
        mode: 33188,
        modifier: "test@example.com".to_string(),
        mtime: chrono::Utc::now().timestamp(),
        name: "file.txt".to_string(),
        size: 0,
    }]);
    let (root_fs_id, _rc) = make_fs_entry(&root_dir);
    upload_fs_objects(
        &client,
        &sync_token,
        &repo_id,
        &[(root_fs_id.clone(), _rc), (file_fs_id, file_rc)],
    )
    .await;

    let commit_id = push_commit(&client, &sync_token, &repo_id, &root_fs_id, None).await;

    let resp = client.fs_id_list(&sync_token, &repo_id, &commit_id).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let fs_ids = body.as_array().unwrap();
    assert!(fs_ids.contains(&serde_json::Value::String(root_fs_id)));
}

/// A dirent written by a client may carry permission bits (`0o040755`), so the
/// history walk must classify by the type bits. Comparing the whole mode against
/// `S_IFDIR` skipped such a directory, hiding every file under it.
#[tokio::test]
async fn history_traverses_a_directory_with_permission_bits() {
    let (server, api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let file_data = make_file_fs_data(vec![], 0);
    let (file_fs_id, file_rc) = make_fs_entry(&file_data);

    let sub_dir = make_dir_fs_data(vec![DirEntryData {
        id: file_fs_id.clone(),
        mode: 33188, // S_IFREG
        modifier: "test@example.com".to_string(),
        mtime: chrono::Utc::now().timestamp(),
        name: "f.txt".to_string(),
        size: 0,
    }]);
    let (sub_fs_id, sub_rc) = make_fs_entry(&sub_dir);

    let root_dir = make_dir_fs_data(vec![DirEntryData {
        id: sub_fs_id.clone(),
        mode: 0o040755, // directory *with* permission bits
        modifier: "test@example.com".to_string(),
        mtime: chrono::Utc::now().timestamp(),
        name: "d".to_string(),
        size: 0,
    }]);
    let (root_fs_id, root_rc) = make_fs_entry(&root_dir);

    upload_fs_objects(
        &client,
        &sync_token,
        &repo_id,
        &[
            (root_fs_id.clone(), root_rc),
            (sub_fs_id, sub_rc),
            (file_fs_id, file_rc),
        ],
    )
    .await;
    let commit_id = push_commit(&client, &sync_token, &repo_id, &root_fs_id, None).await;

    let resp = client
        .get(
            &format!("/api2/repo_history_changes/{repo_id}/?commit_id={commit_id}"),
            Some(&api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let new_files = body["new_files"].as_array().unwrap();
    assert!(
        new_files.iter().any(|f| f["path"] == "/d/f.txt"),
        "a directory with permission bits must still be traversed: {body}"
    );
}

#[tokio::test]
async fn test_fs_id_list_with_matching_client_head() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let root_dir = make_dir_fs_data(vec![]);
    let (root_fs_id, _rc) = make_fs_entry(&root_dir);
    upload_fs_objects(&client, &sync_token, &repo_id, &[(root_fs_id.clone(), _rc)]).await;

    let commit_id = push_commit(&client, &sync_token, &repo_id, &root_fs_id, None).await;

    let resp = client
        .fs_id_list_with_client(&sync_token, &repo_id, &commit_id, &commit_id)
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let fs_ids = body.as_array().unwrap();
    assert!(fs_ids.is_empty());
}

/// dir-only fs-id-list returns only directory ids (root + subdir), excluding
/// file ids, without a second traversal pass.
#[tokio::test]
async fn test_fs_id_list_dir_only_returns_only_dirs() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let sub_dir = make_dir_fs_data(vec![]);
    let (sub_fs_id, sub_rc) = make_fs_entry(&sub_dir);
    // The file entry has to point at an object the server holds (a commit with
    // a hole in it is rejected with 446) — and a zero-byte file needs no block,
    // so the block check below the tree walk has nothing to report either.
    let file_data = make_file_fs_data(vec![], 0);
    let (file_fs_id, file_rc) = make_fs_entry(&file_data);

    let root_dir = make_dir_fs_data(vec![
        DirEntryData {
            id: sub_fs_id.clone(),
            mode: 16384, // S_IFDIR
            modifier: "test@example.com".to_string(),
            mtime: chrono::Utc::now().timestamp(),
            name: "subdir".to_string(),
            size: 0,
        },
        DirEntryData {
            id: file_fs_id.clone(),
            mode: 33188, // S_IFREG
            modifier: "test@example.com".to_string(),
            mtime: chrono::Utc::now().timestamp(),
            name: "file.txt".to_string(),
            size: 0,
        },
    ]);
    let (root_fs_id, root_rc) = make_fs_entry(&root_dir);

    upload_fs_objects(
        &client,
        &sync_token,
        &repo_id,
        &[
            (sub_fs_id.clone(), sub_rc),
            (root_fs_id.clone(), root_rc),
            (file_fs_id, file_rc),
        ],
    )
    .await;

    let commit_id = push_commit(&client, &sync_token, &repo_id, &root_fs_id, None).await;

    let resp = client
        .fs_id_list_with_dir_only(&sync_token, &repo_id, &commit_id, "1")
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let fs_ids: Vec<String> = body
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str().map(|s| s.to_string()))
        .collect();
    assert!(fs_ids.contains(&root_fs_id));
    assert!(fs_ids.contains(&sub_fs_id));
    assert_eq!(
        fs_ids.len(),
        2,
        "dir-only must exclude file ids, got {fs_ids:?}"
    );
}

#[tokio::test]
async fn test_check_blocks_partial_exists() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let block_data = b"test block data for checking";
    use sha1::{Digest, Sha1};
    let mut hasher = Sha1::new();
    hasher.update(block_data);
    let block_id = hex::encode(hasher.finalize());
    let resp = client
        .put_block(&sync_token, &repo_id, &block_id, block_data.to_vec())
        .await;
    assert_eq!(resp.status(), 200);

    let fake_block = random_hex_id();
    let resp = client
        .check_blocks(&sync_token, &repo_id, &[&block_id, &fake_block])
        .await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let missing = body.as_array().unwrap();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].as_str().unwrap(), fake_block);
}

/// Regression: SEAF_METADATA_TYPE_DIR must be 3, not 2.
/// The seaf-daemon checks `type == 3` for directory objects; using 2 caused
/// "Failed to find dir" errors and silent sync failures.
#[tokio::test]
async fn test_regression_dir_metadata_type_is_3() {
    use base::common::{SEAF_METADATA_TYPE_DIR, SEAF_METADATA_TYPE_FILE};
    assert_eq!(
        SEAF_METADATA_TYPE_DIR, 3,
        "SEAF_METADATA_TYPE_DIR must be 3"
    );
    assert_eq!(
        SEAF_METADATA_TYPE_FILE, 1,
        "SEAF_METADATA_TYPE_FILE must be 1"
    );
    assert_ne!(SEAF_METADATA_TYPE_DIR, SEAF_METADATA_TYPE_FILE);
}

/// Regression: When seaf-daemon uploads via recv_fs with type=3 (dir), the
/// stored obj_type must be preserved correctly in the database.
#[tokio::test]
async fn test_regression_recv_fs_stores_correct_dir_type() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let dir_data = make_dir_fs_data(vec![]);
    let (dir_fs_id, _compressed) = make_fs_entry(&dir_data);
    upload_fs_objects(
        &client,
        &sync_token,
        &repo_id,
        &[(dir_fs_id.clone(), _compressed)],
    )
    .await;

    push_commit(&client, &sync_token, &repo_id, &dir_fs_id, None).await;

    let resp = client.pack_fs(&sync_token, &repo_id, &[&dir_fs_id]).await;
    assert_eq!(resp.status(), 200);
    let packed = resp.bytes().await.unwrap();
    let entries = pack_fs::decode_pack_fs_entries(&packed).unwrap();
    assert_eq!(entries.len(), 1);

    let decompressed = pack_fs::decompress_fs_data(&entries[0].1).unwrap();
    let json_val: serde_json::Value = serde_json::from_slice(&decompressed).unwrap();
    assert_eq!(
        json_val["type"].as_i64().unwrap(),
        3,
        "recv_fs must preserve dir obj_type=3"
    );
}

/// Regression: file fs objects must have type=1 in their JSON, matching
/// SEAF_METADATA_TYPE_FILE.
#[tokio::test]
async fn test_regression_recv_fs_stores_correct_file_type() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let file_data = make_file_fs_data(vec![random_hex_id()], 256);
    let file_json = serde_json::to_string(&file_data).unwrap();
    let file_compressed = pack_fs::compress_fs_data(file_json.as_bytes()).unwrap();
    let file_fs_id =
        infra::crypto::fs_id::sha1_hex(serde_json::to_string(&file_data).unwrap().as_bytes());

    let mut packed = Vec::new();
    packed.extend_from_slice(file_fs_id.as_bytes());
    packed.extend_from_slice(&(file_compressed.len() as u32).to_be_bytes());
    packed.extend_from_slice(&file_compressed);

    client.recv_fs(&sync_token, &repo_id, packed).await;

    let resp = client.pack_fs(&sync_token, &repo_id, &[&file_fs_id]).await;
    assert_eq!(resp.status(), 200);
    let packed = resp.bytes().await.unwrap();
    let entries = pack_fs::decode_pack_fs_entries(&packed).unwrap();
    assert_eq!(entries.len(), 1);

    let decompressed = pack_fs::decompress_fs_data(&entries[0].1).unwrap();
    let json_val: serde_json::Value = serde_json::from_slice(&decompressed).unwrap();
    assert_eq!(
        json_val["type"].as_i64().unwrap(),
        1,
        "recv_fs must preserve file obj_type=1"
    );
}

/// Regression: API file upload via multipart must produce fs objects with
/// type=3 for the parent directory and type=1 for the file.
#[tokio::test]
async fn test_regression_api_upload_produces_correct_obj_types() {
    let server = TestServer::start().await;
    let client = server.client();

    create_test_user(server.db.as_ref(), "objtype@test.com", "password123").await;
    let resp = client.login("objtype@test.com", "password123").await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let api_token = body["token"].as_str().unwrap();

    let repo_id = common::create_test_repo(&client, api_token, "ObjType Test").await;
    let sync_token = get_sync_token(&client, api_token, &repo_id).await;

    let resp = client
        .upload_file(
            api_token,
            &repo_id,
            "/",
            "objtype_check.txt",
            b"test content",
        )
        .await;
    assert_eq!(resp.status(), 200);

    let resp = client.get_head_commit(&sync_token, &repo_id).await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let head_commit_id = body["head_commit_id"].as_str().unwrap().to_string();

    let resp = client
        .fs_id_list(&sync_token, &repo_id, &head_commit_id)
        .await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let fs_ids: Vec<String> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();

    let fs_refs: Vec<&str> = fs_ids.iter().map(|s| s.as_str()).collect();
    let resp = client.pack_fs(&sync_token, &repo_id, &fs_refs).await;
    assert_eq!(resp.status(), 200);
    let packed = resp.bytes().await.unwrap();
    let entries = pack_fs::decode_pack_fs_entries(&packed).unwrap();

    let mut found_dir = false;
    let mut found_file = false;
    for (_fs_id, data) in &entries {
        let decompressed = pack_fs::decompress_fs_data(data).unwrap();
        let json_val: serde_json::Value = serde_json::from_slice(&decompressed).unwrap();
        let obj_type = json_val["type"].as_i64().unwrap();
        if obj_type == 3 {
            found_dir = true;
            assert!(
                json_val["dirents"].is_array(),
                "dir object must have dirents"
            );
        } else if obj_type == 1 {
            found_file = true;
            assert!(
                json_val["block_ids"].is_array(),
                "file object must have block_ids"
            );
        }
    }
    assert!(
        found_dir,
        "API upload must produce a directory fs object with type=3"
    );
    assert!(
        found_file,
        "API upload must produce a file fs object with type=1"
    );
}

/// The fs_id (SHA1 of sorted-key JSON) must be stable: same data, same id; a changed
/// type field must change it.
#[tokio::test]
async fn test_regression_fs_id_is_stable() {
    let dir_data = FsDirData {
        dirents: vec![],
        obj_type: 3,
        version: 1,
    };

    let fs_id_1 =
        infra::crypto::fs_id::sha1_hex(serde_json::to_string(&dir_data).unwrap().as_bytes());
    let fs_id_2 =
        infra::crypto::fs_id::sha1_hex(serde_json::to_string(&dir_data).unwrap().as_bytes());

    assert_eq!(fs_id_1, fs_id_2, "fs_id must be deterministic");
    assert_eq!(fs_id_1.len(), 40, "fs_id must be 40 hex chars");

    let dir_data_wrong_type = FsDirData {
        dirents: vec![],
        obj_type: 2, // wrong type (SEAF_METADATA_TYPE_LINK)
        version: 1,
    };
    let fs_id_wrong = infra::crypto::fs_id::sha1_hex(
        serde_json::to_string(&dir_data_wrong_type)
            .unwrap()
            .as_bytes(),
    );
    assert_ne!(
        fs_id_1, fs_id_wrong,
        "Different type values must produce different fs_ids"
    );
}

/// Regression: Protocol version must be 2, matching the real seafile server.
#[tokio::test]
async fn test_regression_protocol_version_is_2() {
    let server = TestServer::start().await;
    let client = server.client();
    let resp = client.protocol_version().await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["version"].as_i64().unwrap(), 2);
}

/// Regression: Zero-commit handling for empty repos must return is_corrupted=0
/// and a valid zero head_commit_id.
#[tokio::test]
async fn test_regression_empty_repo_has_valid_head() {
    let server = TestServer::start().await;
    let client = server.client();

    create_test_user(server.db.as_ref(), "empty@test.com", "password123").await;
    let resp = client.login("empty@test.com", "password123").await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let api_token = body["token"].as_str().unwrap();

    let repo_id = common::create_test_repo(&client, api_token, "Empty Head Test").await;
    let sync_token = get_sync_token(&client, api_token, &repo_id).await;

    let resp = client.get_head_commit(&sync_token, &repo_id).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["is_corrupted"].as_i64().unwrap(), 0);
    assert_eq!(
        body["head_commit_id"].as_str().unwrap(),
        "0000000000000000000000000000000000000000"
    );
}

/// Regression: Download-info must include all fields the seaf-cli requires.
/// Missing fields cause KeyError in the Python client.
#[tokio::test]
async fn test_regression_download_info_has_required_fields() {
    let server = TestServer::start().await;
    let client = server.client();

    create_test_user(server.db.as_ref(), "dlinfo@test.com", "password123").await;
    let resp = client.login("dlinfo@test.com", "password123").await;
    let body: serde_json::Value = resp.json().await.unwrap();
    let api_token = body["token"].as_str().unwrap();

    let repo_id = common::create_test_repo(&client, api_token, "DL Info Test").await;

    let resp = client.download_info(api_token, &repo_id).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();

    assert!(
        body["repo_version"].as_i64().is_some(),
        "repo_version is required"
    );
    assert_eq!(
        body["repo_version"].as_i64().unwrap(),
        1,
        "repo_version must be 1"
    );
    assert!(
        !body["email"].as_str().unwrap_or("").is_empty(),
        "email must not be empty"
    );
    assert!(
        !body["repo_name"].as_str().unwrap_or("").is_empty(),
        "repo_name must not be empty"
    );
    assert!(
        body["token"].as_str().unwrap_or("").len() >= 40,
        "sync token must be at least 40 chars"
    );

    assert!(body["encrypted"].is_string(), "encrypted must be a string");
    assert!(
        body["permission"].is_string(),
        "permission must be a string"
    );
    assert!(
        body["salt"].is_null() || body["salt"].is_string(),
        "salt must be null or string"
    );
}

/// Regression: pack_fs must return data in the exact binary format that
/// seaf-daemon expects: [40-byte fs_id][4-byte big-endian size][zlib data].
#[tokio::test]
async fn test_regression_pack_fs_binary_format() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let file_data = make_file_fs_data(vec![random_hex_id()], 128);
    let fs_id =
        infra::crypto::fs_id::sha1_hex(serde_json::to_string(&file_data).unwrap().as_bytes());
    let json = serde_json::to_string(&file_data).unwrap();
    let compressed = pack_fs::compress_fs_data(json.as_bytes()).unwrap();

    let mut packed = Vec::new();
    packed.extend_from_slice(fs_id.as_bytes());
    packed.extend_from_slice(&(compressed.len() as u32).to_be_bytes());
    packed.extend_from_slice(&compressed);
    client.recv_fs(&sync_token, &repo_id, packed).await;

    let resp = client.pack_fs(&sync_token, &repo_id, &[&fs_id]).await;
    assert_eq!(resp.status(), 200);
    let body = resp.bytes().await.unwrap();

    assert!(body.len() >= 44, "pack_fs response too short");

    let returned_id = String::from_utf8(body[..40].to_vec()).unwrap();
    assert_eq!(returned_id, fs_id, "returned fs_id must match requested");

    let size = u32::from_be_bytes([body[40], body[41], body[42], body[43]]) as usize;
    assert_eq!(
        size,
        compressed.len(),
        "size in header must match compressed data length"
    );

    let decompressed = pack_fs::decompress_fs_data(&body[44..44 + size]).unwrap();
    let json_val: serde_json::Value = serde_json::from_slice(&decompressed).unwrap();
    assert_eq!(json_val["type"].as_i64().unwrap(), 1);
}

/// Regression: check-blocks and check-fs must accept JSON arrays as seaf-daemon
/// sends them (Content-Type may be missing or application/x-www-form-urlencoded).
#[tokio::test]
async fn test_regression_check_endpoints_accept_json_array() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();
    use infra::crypto::fs_id::sha1_hex;

    let _existing = random_hex_id();
    let file_data = make_file_fs_data(vec![random_hex_id()], 64);
    let (fs_id, compressed) = make_fs_entry(&file_data);
    upload_fs_objects(
        &client,
        &sync_token,
        &repo_id,
        &[(fs_id.clone(), compressed)],
    )
    .await;

    let resp = client.check_fs(&sync_token, &repo_id, &[&fs_id]).await;
    assert_eq!(resp.status(), 200);

    let block_data = vec![0u8; 16];
    let block_id = sha1_hex(&block_data);
    let resp = client
        .put_block(&sync_token, &repo_id, &block_id, block_data)
        .await;
    assert_eq!(resp.status(), 200);

    let resp = client
        .check_blocks(&sync_token, &repo_id, &[&block_id])
        .await;
    assert_eq!(resp.status(), 200);
}

/// resolve_fs_id with path="/" must return the root fs_id directly.
#[tokio::test]
async fn test_resolve_fs_id_root_path() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();
    use infra::crypto::fs_id::sha1_hex;

    let block_data = b"block data for resolve_fs_id_root_path";
    let block_id = sha1_hex(block_data);
    let resp = client
        .put_block(&sync_token, &repo_id, &block_id, block_data.to_vec())
        .await;
    assert_eq!(resp.status(), 200);

    let file_data = make_file_fs_data(vec![block_id.clone()], block_data.len() as i64);
    let (file_fs_id, _fc) = make_fs_entry(&file_data);

    let root_dir = make_dir_fs_data(vec![DirEntryData {
        id: file_fs_id.clone(),
        mode: 33188,
        modifier: "test@example.com".to_string(),
        mtime: chrono::Utc::now().timestamp(),
        name: "f.txt".to_string(),
        size: block_data.len() as i64,
    }]);
    let (root_fs_id, _rc) = make_fs_entry(&root_dir);

    upload_fs_objects(
        &client,
        &sync_token,
        &repo_id,
        &[(file_fs_id.clone(), _fc), (root_fs_id.clone(), _rc)],
    )
    .await;

    push_commit(&client, &sync_token, &repo_id, &root_fs_id, None).await;

    let result = server::fs::core::resolve_fs_id(server.repos.as_ref(), &repo_id, &root_fs_id, "/")
        .await
        .unwrap();
    assert_eq!(result, root_fs_id, "root path must resolve to root_fs_id");

    let result_empty =
        server::fs::core::resolve_fs_id(server.repos.as_ref(), &repo_id, &root_fs_id, "")
            .await
            .unwrap();
    assert_eq!(
        result_empty, root_fs_id,
        "empty path must resolve to root_fs_id"
    );
}

/// resolve_fs_id with a nested path must return the correct child fs_id.
#[tokio::test]
async fn test_resolve_fs_id_deep_path() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();
    use infra::crypto::fs_id::sha1_hex;

    let block_data = b"block data for resolve_fs_id_deep_path";
    let block_id = sha1_hex(block_data);
    let resp = client
        .put_block(&sync_token, &repo_id, &block_id, block_data.to_vec())
        .await;
    assert_eq!(resp.status(), 200);

    let file_data = make_file_fs_data(vec![block_id.clone()], block_data.len() as i64);
    let (file_fs_id, _fc) = make_fs_entry(&file_data);

    let sub_dir = make_dir_fs_data(vec![DirEntryData {
        id: file_fs_id.clone(),
        mode: 33188,
        modifier: "test@example.com".to_string(),
        mtime: chrono::Utc::now().timestamp(),
        name: "nested.txt".to_string(),
        size: block_data.len() as i64,
    }]);
    let (sub_fs_id, _sc) = make_fs_entry(&sub_dir);

    let root_dir = make_dir_fs_data(vec![DirEntryData {
        id: sub_fs_id.clone(),
        mode: infra::serialization::S_IFDIR,
        modifier: "test@example.com".to_string(),
        mtime: chrono::Utc::now().timestamp(),
        name: "sub".to_string(),
        size: 0,
    }]);
    let (root_fs_id, _rc) = make_fs_entry(&root_dir);

    upload_fs_objects(
        &client,
        &sync_token,
        &repo_id,
        &[
            (file_fs_id.clone(), _fc),
            (sub_fs_id.clone(), _sc),
            (root_fs_id.clone(), _rc),
        ],
    )
    .await;

    push_commit(&client, &sync_token, &repo_id, &root_fs_id, None).await;

    let result =
        server::fs::core::resolve_fs_id(server.repos.as_ref(), &repo_id, &root_fs_id, "/sub")
            .await
            .unwrap();
    assert_eq!(result, sub_fs_id, "/sub must resolve to sub_fs_id");

    let result = server::fs::core::resolve_fs_id(
        server.repos.as_ref(),
        &repo_id,
        &root_fs_id,
        "/sub/nested.txt",
    )
    .await
    .unwrap();
    assert_eq!(
        result, file_fs_id,
        "/sub/nested.txt must resolve to file_fs_id"
    );
}

/// resolve_fs_id with a non-existent segment must return an error.
#[tokio::test]
async fn test_resolve_fs_id_nonexistent_segment() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let root_dir = make_dir_fs_data(vec![]);
    let (root_fs_id, _rc) = make_fs_entry(&root_dir);
    upload_fs_objects(&client, &sync_token, &repo_id, &[(root_fs_id.clone(), _rc)]).await;

    push_commit(&client, &sync_token, &repo_id, &root_fs_id, None).await;

    let result = server::fs::core::resolve_fs_id(
        server.repos.as_ref(),
        &repo_id,
        &root_fs_id,
        "/nonexistent",
    )
    .await;
    assert!(result.is_err(), "non-existent path must return error");
}

/// read_fs_dir_data with an invalid fs_id must return an error.
#[tokio::test]
async fn test_read_fs_dir_data_invalid_fs_id() {
    let (server, _api_token, repo_id, _sync_token) = setup_repo().await;

    let result = server::fs::core::read_fs_dir_data(
        server.repos.as_ref(),
        &repo_id,
        "ffffffffffffffffffffffffffffffffffffffff",
    )
    .await;
    assert!(
        result.is_err(),
        "reading non-existent fs_id must return error"
    );
}

/// The zero hash is a sentinel for empty/incomplete directories —
/// read_fs_dir_data must return an empty FsDirData, not an error.
#[tokio::test]
async fn test_read_fs_dir_data_zero_hash_is_empty_dir() {
    let (server, _api_token, repo_id, _sync_token) = setup_repo().await;

    let result = server::fs::core::read_fs_dir_data(
        server.repos.as_ref(),
        &repo_id,
        "0000000000000000000000000000000000000000",
    )
    .await;
    assert!(
        result.is_ok(),
        "zero hash must return Ok(empty_dir), got: {:?}",
        result
    );
    let dir = result.unwrap();
    assert!(dir.dirents.is_empty(), "zero-hash directory must be empty");
    assert_eq!(dir.obj_type, 3, "zero-hash must be dir type");
}

/// Sync id lists are capped and deduplicated before any per-id work: `pack-fs`
/// zlib-compresses every listed id while the database folds duplicates into one
/// row, so a duplicated list used to multiply CPU and memory by its length.
#[tokio::test]
async fn test_sync_id_lists_are_deduped_and_bounded() {
    let (server, _api_token, repo_id, sync_token) = setup_repo().await;
    let client = server.client();

    let fs_id = random_hex_id();
    let duplicated = vec![fs_id.as_str(); 4];
    let resp = client.check_fs(&sync_token, &repo_id, &duplicated).await;
    assert_eq!(resp.status(), 200, "check-fs with duplicates failed");
    let missing: Vec<String> = resp.json().await.unwrap();
    assert_eq!(
        missing,
        vec![fs_id.clone()],
        "a duplicated id must be reported at most once"
    );

    // The server's per-request id cap; one over it must be refused.
    const MAX_SYNC_ID_LIST: usize = 32_768;
    let too_many: Vec<String> = vec![fs_id; MAX_SYNC_ID_LIST + 1];
    let refs: Vec<&str> = too_many.iter().map(String::as_str).collect();

    let resp = client.check_fs(&sync_token, &repo_id, &refs).await;
    assert_eq!(
        resp.status(),
        400,
        "an oversized id list must be refused before any lookup"
    );

    let block = infra::crypto::fs_id::sha1_hex(b"one block");
    let duplicated = vec![block.as_str(); 4];
    let resp = client
        .check_blocks(&sync_token, &repo_id, &duplicated)
        .await;
    assert_eq!(resp.status(), 200, "check-blocks with duplicates failed");
    let missing: Vec<String> = resp.json().await.unwrap();
    assert_eq!(
        missing.len(),
        1,
        "a duplicated block id must be reported at most once"
    );
}
