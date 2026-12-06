//! Verification and repair of stored blocks (`nanofile verify-blocks`).
//!
//! Two independent checks: every stored block must hash to its content-addressed id
//! (a mismatch means readers would serve the wrong bytes), and every file object's
//! `block_ids` must add up to the size it declares (clients derive range/resume
//! offsets from block sizes, so a wrong total makes them slice at the wrong offset).
//! The report also counts file objects whose block sizes could not have come from
//! seafile's official chunker.
//!
//! `--repair` acts on the hash check only: a failing block is moved to
//! `{block_dir}/.quarantine/...` (bytes are never deleted) and removed from the
//! store, so clients see it as missing and a client holding a good copy re-uploads
//! it. Quarantined bytes are kept for forensics.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use base::common::{
    EMPTY_SHA1, FsDirData, FsFileData, S_IFDIR, SEAF_METADATA_TYPE_DIR, SEAF_METADATA_TYPE_FILE,
};
use base::error::AppError;
use infra::crypto::fs_id::sha1_hex;
use infra::entity::{commit, fs_object, repo};
use infra::storage::DynBlockStorage;
use infra::storage::cdc::{SEAFILE_MAX_BLOCK, SEAFILE_MIN_BLOCK};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};

/// Directory under the block root holding quarantined blocks. Outside
/// `repos/`, so the per-repository walks (and GC) never enumerate it.
const QUARANTINE_DIR: &str = ".quarantine";

/// One stored block whose bytes do not hash to its id, or that cannot be read.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CorruptBlock {
    pub repo_id: String,
    pub block_id: String,
    /// Stored length, when the block could be read at all.
    pub stored_len: Option<u64>,
    /// `sha1-mismatch`, or `unreadable: <error>`.
    pub reason: String,
}

/// A file object whose blocks cannot reproduce the size it declares.
#[derive(Debug, Clone, serde::Serialize)]
pub struct FileFinding {
    pub repo_id: String,
    pub fs_id: String,
    /// Path in the library's current tree, when the version is reachable from
    /// HEAD (`None` for a historical version that is no longer current).
    pub path: Option<String>,
    pub declared_size: i64,
    pub stored_size: i64,
    pub blocks: usize,
    pub missing_blocks: usize,
    /// Whether the block-size mix could not have come from the official chunker.
    pub non_official_chunking: bool,
}

/// What one verification pass found.
#[derive(Debug, Default, serde::Serialize)]
pub struct VerifyReport {
    pub repos_scanned: usize,
    pub blocks_checked: u64,
    pub file_objects_checked: u64,
    pub corrupt_blocks: Vec<CorruptBlock>,
    pub size_mismatch_files: Vec<FileFinding>,
    /// File objects whose blocks use non-official sizes (informational: an
    /// official client re-uploads them once, without any content loss).
    pub non_official_chunking_files: u64,
    pub quarantined_blocks: u64,
    /// Failures while quarantining; the corresponding block is still corrupt.
    pub repair_errors: Vec<String>,
}

impl VerifyReport {
    /// Whether the pass found anything an operator must act on.
    pub fn has_findings(&self) -> bool {
        !self.corrupt_blocks.is_empty()
            || !self.size_mismatch_files.is_empty()
            || !self.repair_errors.is_empty()
    }

    /// Print the report: machine-readable JSON when `json`, a summary otherwise.
    pub fn print(&self, json: bool) {
        if json {
            match serde_json::to_string_pretty(self) {
                Ok(text) => println!("{text}"),
                Err(e) => eprintln!("could not serialize the report: {e}"),
            }
            return;
        }

        println!("libraries scanned:            {}", self.repos_scanned);
        println!("blocks checked:               {}", self.blocks_checked);
        println!(
            "file objects checked:         {}",
            self.file_objects_checked
        );
        println!(
            "corrupt blocks:               {}",
            self.corrupt_blocks.len()
        );
        for block in &self.corrupt_blocks {
            let len = block
                .stored_len
                .map(|len| format!("{len} bytes"))
                .unwrap_or_else(|| "unreadable".to_string());
            println!(
                "  - {}/{} ({len}, {})",
                block.repo_id, block.block_id, block.reason
            );
        }
        println!(
            "file objects whose blocks do not add up: {}",
            self.size_mismatch_files.len()
        );
        for file in &self.size_mismatch_files {
            let where_ = file
                .path
                .clone()
                .unwrap_or_else(|| format!("(fs {} — not in the current tree)", file.fs_id));
            println!(
                "  - {}{} declares {} bytes, blocks hold {} ({} block(s), {} missing)",
                file.repo_id,
                where_,
                file.declared_size,
                file.stored_size,
                file.blocks,
                file.missing_blocks
            );
        }
        if self.non_official_chunking_files > 0 {
            println!(
                "file objects using non-official block sizes: {} \
                 (an official client re-uploads them once; no data loss)",
                self.non_official_chunking_files
            );
        }
        if self.quarantined_blocks > 0 {
            println!("quarantined blocks:           {}", self.quarantined_blocks);
        }
        for error in &self.repair_errors {
            println!("  ! {error}");
        }
    }
}

/// The `verify-blocks` command.
pub struct BlockVerify;

impl BlockVerify {
    /// Check every library (or `repo_filter`) and, when `repair`, quarantine the blocks
    /// that fail the id check.
    pub async fn run(
        db: &DatabaseConnection,
        store: &DynBlockStorage,
        block_dir: &Path,
        repo_filter: Option<&str>,
        repair: bool,
    ) -> Result<VerifyReport, AppError> {
        let repo_ids: Vec<String> = match repo_filter {
            Some(id) => vec![id.to_string()],
            None => store.repo_ids().await?,
        };

        // A repository with no row (a stale block directory) is treated as
        // unencrypted, which is the same answer the reader would give. The id list
        // comes from the on-disk block directories and can therefore outnumber the
        // database rows (deleted libraries leave directories behind), so chunk it
        // like every other `IN` query in the codebase (SQLite's variable limit).
        let mut encrypted_repos: HashMap<String, bool> = HashMap::new();
        for chunk in repo_ids.chunks(500) {
            for row in repo::Entity::find()
                .filter(repo::Column::Id.is_in(chunk.to_vec()))
                .all(db)
                .await?
            {
                encrypted_repos.insert(row.id, row.encrypted != 0);
            }
        }

        let mut report = VerifyReport {
            repos_scanned: repo_ids.len(),
            ..Default::default()
        };

        let mut corrupt: Vec<CorruptBlock> = Vec::new();
        for repo_id in &repo_ids {
            for block_id in store.list_blocks(repo_id).await? {
                report.blocks_checked += 1;
                match store.read_block(repo_id, &block_id).await {
                    Ok(data) => {
                        if sha1_hex(&data) != block_id {
                            corrupt.push(CorruptBlock {
                                repo_id: repo_id.clone(),
                                block_id,
                                stored_len: Some(data.len() as u64),
                                reason: "sha1-mismatch".to_string(),
                            });
                        }
                    }
                    Err(e) => corrupt.push(CorruptBlock {
                        repo_id: repo_id.clone(),
                        block_id,
                        stored_len: None,
                        reason: format!("unreadable: {e}"),
                    }),
                }
            }
        }

        for repo_id in &repo_ids {
            let paths = Self::current_paths(db, repo_id).await?;
            let files = fs_object::Entity::find()
                .filter(fs_object::Column::RepoId.eq(repo_id.as_str()))
                .filter(fs_object::Column::ObjType.eq(SEAF_METADATA_TYPE_FILE as i8))
                .all(db)
                .await?;

            for row in files {
                let file: FsFileData = match serde_json::from_str(&row.data) {
                    Ok(file) => file,
                    // Not a file object after all (or corrupt JSON): the
                    // commit path rejects those, so report and move on.
                    Err(_) => continue,
                };
                report.file_objects_checked += 1;

                let mut sizes = Vec::with_capacity(file.block_ids.len());
                let mut missing = 0usize;
                for id in &file.block_ids {
                    match store.block_size(repo_id, id).await {
                        Ok(size) => sizes.push(size),
                        Err(_) => missing += 1,
                    }
                }
                let stored_size: i64 = sizes.iter().sum();
                let non_official = Self::non_official_chunking(&sizes);
                if non_official {
                    report.non_official_chunking_files += 1;
                }
                let repo_encrypted = encrypted_repos.get(repo_id).copied().unwrap_or(false);
                let size_matches = declared_size_matches_blocks(
                    file.size,
                    i128::from(stored_size),
                    file.block_ids.len(),
                    repo_encrypted,
                );
                if !size_matches || missing > 0 {
                    report.size_mismatch_files.push(FileFinding {
                        repo_id: repo_id.clone(),
                        fs_id: row.fs_id.clone(),
                        path: paths.get(&row.fs_id).cloned(),
                        declared_size: file.size,
                        stored_size,
                        blocks: file.block_ids.len(),
                        missing_blocks: missing,
                        non_official_chunking: non_official,
                    });
                }
            }
        }

        // Quarantine what failed the id check so a client with a good copy re-uploads it.
        if repair {
            for block in &corrupt {
                match Self::quarantine(store, block_dir, &block.repo_id, &block.block_id).await {
                    Ok(()) => report.quarantined_blocks += 1,
                    Err(e) => report.repair_errors.push(format!(
                        "could not quarantine {}/{}: {e}",
                        block.repo_id, block.block_id
                    )),
                }
            }
            store.invalidate_exists_cache();
        }

        corrupt.sort_by(|a, b| (&a.repo_id, &a.block_id).cmp(&(&b.repo_id, &b.block_id)));
        report.corrupt_blocks = corrupt;
        Ok(report)
    }

    /// Whether a file's block sizes could not have come from seafile's official
    /// chunker: besides the file's last block, every block must lie within
    /// [`SEAFILE_MIN_BLOCK`]..[`SEAFILE_MAX_BLOCK`]. A non-last block outside that
    /// range (the pre-2017 size-dependent chunker produced those) means an official
    /// client will re-chunk the file, find a different `seafile` object id and
    /// re-upload it once.
    fn non_official_chunking(sizes: &[i64]) -> bool {
        let Some((_last, rest)) = sizes.split_last() else {
            return false;
        };
        rest.iter()
            .any(|size| *size < SEAFILE_MIN_BLOCK as i64 || *size > SEAFILE_MAX_BLOCK as i64)
    }

    /// Map every file fs id in the library's current tree to its path. Versions
    /// only reachable from historical commits are reported without a path.
    async fn current_paths(
        db: &DatabaseConnection,
        repo_id: &str,
    ) -> Result<HashMap<String, String>, AppError> {
        let Some(repo) = repo::Entity::find_by_id(repo_id).one(db).await? else {
            return Ok(HashMap::new());
        };
        let Some(head) = repo.head_commit_id else {
            return Ok(HashMap::new());
        };
        let Some(commit) = commit::Entity::find()
            .filter(commit::Column::RepoId.eq(repo_id))
            .filter(commit::Column::CommitId.eq(head))
            .one(db)
            .await?
        else {
            return Ok(HashMap::new());
        };

        let mut paths = HashMap::new();
        let mut frontier: Vec<(String, String)> = vec![(commit.root_id, String::new())];
        let mut guard = crate::fs::core::traversal::TreeGuard::new();
        while !frontier.is_empty() {
            guard.enter_level()?;
            guard.visit(frontier.len())?;
            let ids: Vec<String> = frontier.iter().map(|(id, _)| id.clone()).collect();
            let dirs = Self::read_dirs(db, repo_id, &ids).await?;
            let mut next = Vec::new();
            for (dir_id, prefix) in &frontier {
                let Some(dir) = dirs.get(dir_id) else {
                    continue;
                };
                for entry in &dir.dirents {
                    let path = if prefix.is_empty() {
                        format!("/{}", entry.name)
                    } else {
                        format!("{prefix}/{}", entry.name)
                    };
                    if entry.mode & S_IFDIR != 0 {
                        if entry.id != EMPTY_SHA1 {
                            next.push((entry.id.clone(), path));
                        }
                    } else {
                        paths.insert(entry.id.clone(), path);
                    }
                }
            }
            frontier = next;
        }
        Ok(paths)
    }

    async fn read_dirs(
        db: &DatabaseConnection,
        repo_id: &str,
        ids: &[String],
    ) -> Result<HashMap<String, FsDirData>, AppError> {
        let ids: Vec<String> = ids
            .iter()
            .filter(|id| id.as_str() != EMPTY_SHA1)
            .cloned()
            .collect();
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = fs_object::Entity::find()
            .filter(fs_object::Column::RepoId.eq(repo_id))
            .filter(fs_object::Column::FsId.is_in(ids))
            .all(db)
            .await?;
        let mut out = HashMap::new();
        for row in rows {
            if row.obj_type != SEAF_METADATA_TYPE_DIR as i8 {
                continue;
            }
            if let Ok(dir) = serde_json::from_str::<FsDirData>(&row.data) {
                out.insert(row.fs_id, dir);
            }
        }
        Ok(out)
    }

    /// Move a failing block out of the store into the quarantine directory. The id
    /// check already failed, so no reader can rely on those bytes; moving them makes
    /// the block read as missing, which makes a client re-upload it. The bytes are
    /// kept for forensics.
    async fn quarantine(
        store: &DynBlockStorage,
        block_dir: &Path,
        repo_id: &str,
        block_id: &str,
    ) -> Result<(), AppError> {
        let repo_hash = sha1_hex(repo_id.as_bytes());
        let source = infra::storage::block_path(block_dir, repo_id, block_id);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        let target = block_dir
            .join(QUARANTINE_DIR)
            .join(&repo_hash)
            .join(format!("{block_id}.{stamp}"));

        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        match tokio::fs::rename(&source, &target).await {
            Ok(()) => {}
            // The block could not be read, so the file may already be gone: nothing to
            // preserve, but it must stop counting as present.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(AppError::internal(e.to_string())),
        }
        // Drops the presence-cache entry either way (`remove_block` tolerates a gone block).
        store.remove_block(repo_id, block_id).await?;
        Ok(())
    }
}

/// Open the block store the way the server does, so an admin command inspects
/// exactly the bytes a request would see (including the at-rest decorator).
pub fn open_block_store(config: &infra::config::Config) -> Result<DynBlockStorage, AppError> {
    use infra::storage::encrypting_block_store::{BlockEncryptionMode, EncryptingBlockStore};

    let mut store = infra::storage::new_block_store(&config.storage.block_dir);
    // The configured mode is not always what a running server uses: `on` without
    // the conversion marker serves the migration window as `lazy`. The CLI must
    // open the store the server would open, or `verify-blocks` reads every block
    // through the wrong reader and reports a converted library as corrupt.
    let mode =
        crate::fs::core::block_encryption_convert::BlockEncryptionConverter::startup_mode(config);
    if mode != BlockEncryptionMode::Off {
        let key = config.storage.encryption_key.as_deref().ok_or_else(|| {
            AppError::Internal(
                "block at-rest encryption is enabled but no encryption key is configured".into(),
            )
        })?;
        let cipher = infra::crypto::block_encryption::BlockCipher::from_master_key(
            &crate::decode_master_key(key),
        );
        store = std::sync::Arc::new(EncryptingBlockStore::new(store, cipher, mode));
    }
    Ok(store)
}

/// Where a quarantined block is kept.
pub fn quarantine_root(block_dir: &Path) -> PathBuf {
    block_dir.join(QUARANTINE_DIR)
}

/// PKCS7 pads every client-encrypted block to a 16-byte boundary, so one block
/// stores between 1 and 16 bytes more than the plaintext it holds. `repo.size` is
/// plaintext bytes, so this is the per-block bound the accounting may drift by.
const CLIENT_BLOCK_PADDING: i128 = 16;

/// Whether a regular file's declared size (the plaintext `file_data.size`) agrees
/// with the *logical* sizes of the blocks it references.
///
/// An unencrypted library stores a file's bytes verbatim, so the totals must be
/// equal. A client-side-encrypted library stores PKCS7 ciphertext blocks: the
/// stored total is the plaintext total rounded up per block, i.e. between the
/// declared size and that size plus [`CLIENT_BLOCK_PADDING`] per block. A check
/// that only enforced the lower bound would still let a client declare far fewer
/// bytes than it stores (the quota bypass); the padding bound is what closes it.
///
/// The block verification below applies the same rule; it used to compare the
/// raw block total and therefore reported every encrypted library as damaged.
pub(crate) fn declared_size_matches_blocks(
    declared: i64,
    stored: i128,
    block_count: usize,
    encrypted: bool,
) -> bool {
    let declared = i128::from(declared);
    if encrypted {
        stored >= declared && stored - declared <= CLIENT_BLOCK_PADDING * block_count as i128
    } else {
        stored == declared
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use migration::MigratorTrait;
    use sea_orm::{ConnectionTrait, DatabaseBackend, Set, Statement};

    const REPO: &str = "cfcab3e0-9eb4-4c4f-92d0-87db2cd8290d";

    /// A real schema (the queries go through the entity mappings) with no rows.
    async fn temp_db() -> DatabaseConnection {
        // The fixture inserts file objects without their foreign-key parents
        // (repos/users), so FK enforcement is switched off for this connection.
        let mut opts = sea_orm::ConnectOptions::new("sqlite::memory:");
        opts.sqlx_logging(false)
            .map_sqlx_sqlite_opts(|o| o.foreign_keys(false));
        let db = sea_orm::Database::connect(opts)
            .await
            .expect("in-memory sqlite");
        migration::Migrator::up(&db, None).await.expect("migrate");
        db
    }

    fn temp_block_dir() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let blocks = dir.path().join("data").join("blocks");
        std::fs::create_dir_all(&blocks).unwrap();
        (dir, blocks)
    }

    fn stored_block_path(block_dir: &Path, block_id: &str) -> PathBuf {
        block_dir
            .join(infra::storage::block_store::REPOS_DIR)
            .join(sha1_hex(REPO.as_bytes()))
            .join(&block_id[..2])
            .join(block_id)
    }

    async fn add_file_object(db: &DatabaseConnection, block_ids: &[String], size: i64) -> String {
        let list = block_ids
            .iter()
            .map(|id| format!("\"{id}\""))
            .collect::<Vec<_>>()
            .join(",");
        let json = format!(r#"{{"block_ids":[{list}],"size":{size},"type":1,"version":1}}"#);
        let fs_id = sha1_hex(json.as_bytes());
        db.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "INSERT INTO fs_objects (repo_id, fs_id, obj_type, data) VALUES ($1, $2, 1, $3)",
            vec![REPO.into(), fs_id.clone().into(), json.into()],
        ))
        .await
        .expect("insert fs_object");
        fs_id
    }

    /// Insert the repository row so the size check can see its `encrypted` flag.
    /// The fixture writes no user row and FK enforcement is off, so `owner_id` can
    /// be a placeholder.
    async fn add_repo(db: &DatabaseConnection, encrypted: bool) {
        repo::Entity::insert(repo::ActiveModel {
            id: Set(REPO.to_string()),
            name: Set("compat-repo".to_string()),
            description: Set(String::new()),
            owner_id: Set(1),
            encrypted: Set(if encrypted { 1 } else { 0 }),
            enc_version: Set(0),
            magic: Set(None),
            random_key: Set(None),
            salt: Set(String::new()),
            pwd_hash: Set(None),
            pwd_hash_algo: Set(None),
            pwd_hash_params: Set(None),
            head_commit_id: Set(None),
            permission: Set("rw".to_string()),
            created_at: Set(0),
            updated_at: Set(0),
            size: Set(0),
            repo_version: Set(1),
            history_limit: Set(0),
            history_ttl_days: Set(0),
            visibility: Set("private".to_string()),
        })
        .exec(db)
        .await
        .expect("insert repo");
    }

    #[test]
    fn official_chunk_sizes_are_not_flagged() {
        // A break-sized block, then full-size blocks, then the tail.
        let sizes = vec![
            8_349_046,
            SEAFILE_MAX_BLOCK as i64,
            SEAFILE_MAX_BLOCK as i64,
            3_789_403,
        ];
        assert!(!BlockVerify::non_official_chunking(&sizes));
        // A single block of any size is the tail, so it is always official.
        assert!(!BlockVerify::non_official_chunking(&[1234]));
        assert!(!BlockVerify::non_official_chunking(&[]));
    }

    #[test]
    fn pre_2017_sized_blocks_are_flagged() {
        // The pre-2017 chunker's 1 MiB / 4 MiB blocks: a non-last block below the minimum.
        assert!(BlockVerify::non_official_chunking(&[
            1_048_576, 1_048_576, 4_194_304
        ]));
        // A non-last block above the 10 MiB maximum cannot come from it either.
        assert!(BlockVerify::non_official_chunking(&[
            SEAFILE_MAX_BLOCK as i64 + 1,
            100
        ]));
    }

    #[tokio::test]
    async fn finds_and_quarantines_a_corrupt_block() {
        let db = temp_db().await;
        let (_dir, block_dir) = temp_block_dir();
        let store: DynBlockStorage = infra::storage::new_block_store(&block_dir);

        let good_id = store.write_block(REPO, b"good block").await.unwrap();
        let bad_id = store.write_block(REPO, b"bad block").await.unwrap();
        // Overwrite the second block's bytes: the file no longer hashes to its own id,
        // which is how a partial write looked on disk.
        std::fs::write(stored_block_path(&block_dir, &bad_id), b"corrupted").unwrap();
        store.invalidate_exists_cache();

        // Report-only run: nothing is touched.
        let report = BlockVerify::run(&db, &store, &block_dir, None, false)
            .await
            .unwrap();
        assert_eq!(report.corrupt_blocks.len(), 1);
        assert_eq!(report.corrupt_blocks[0].block_id, bad_id);
        assert_eq!(report.corrupt_blocks[0].reason, "sha1-mismatch");
        assert!(report.has_findings());
        assert!(store.has_block(REPO, &bad_id).await);

        // Repair run: the block is quarantined (bytes kept) and reads as missing, so a
        // client with a good copy re-uploads it.
        let report = BlockVerify::run(&db, &store, &block_dir, None, true)
            .await
            .unwrap();
        assert_eq!(report.quarantined_blocks, 1);
        assert!(
            !store.has_block(REPO, &bad_id).await,
            "a quarantined block must read as missing"
        );
        assert!(store.has_block(REPO, &good_id).await);
        let kept: Vec<_> =
            std::fs::read_dir(quarantine_root(&block_dir).join(sha1_hex(REPO.as_bytes())))
                .unwrap()
                .collect();
        assert_eq!(kept.len(), 1, "quarantined bytes must be preserved");
    }

    #[tokio::test]
    async fn reports_a_file_object_whose_blocks_do_not_add_up() {
        let db = temp_db().await;
        let (_dir, block_dir) = temp_block_dir();
        let store: DynBlockStorage = infra::storage::new_block_store(&block_dir);

        let data = b"sixteen bytes...";
        let block_id = store.write_block(REPO, data).await.unwrap();
        // The same block, but the object claims a size its bytes cannot reach.
        let fs_id =
            add_file_object(&db, std::slice::from_ref(&block_id), data.len() as i64 + 1).await;

        let report = BlockVerify::run(&db, &store, &block_dir, None, false)
            .await
            .unwrap();
        assert_eq!(report.file_objects_checked, 1);
        assert_eq!(report.size_mismatch_files.len(), 1);
        let finding = &report.size_mismatch_files[0];
        assert_eq!(finding.fs_id, fs_id);
        assert_eq!(finding.declared_size, data.len() as i64 + 1);
        assert_eq!(finding.stored_size, data.len() as i64);
        assert_eq!(finding.missing_blocks, 0);
        assert!(finding.path.is_none(), "no repo row in this fixture");

        // A consistent object is not reported.
        let _ = add_file_object(&db, std::slice::from_ref(&block_id), data.len() as i64).await;
        let report = BlockVerify::run(&db, &store, &block_dir, None, false)
            .await
            .unwrap();
        assert_eq!(report.file_objects_checked, 2);
        assert_eq!(report.size_mismatch_files.len(), 1);
    }

    /// A client-side-encrypted library stores PKCS7 ciphertext blocks: the stored
    /// total may exceed the declared plaintext size by up to 16 bytes per block.
    /// The verification pass must accept that instead of calling every encrypted
    /// file damaged.
    #[tokio::test]
    async fn encrypted_library_padding_is_not_a_size_mismatch() {
        let db = temp_db().await;
        add_repo(&db, true).await;
        let (_dir, block_dir) = temp_block_dir();
        let store: DynBlockStorage = infra::storage::new_block_store(&block_dir);

        // 16 plaintext bytes pad to a 32-byte ciphertext block.
        let block_id = store.write_block(REPO, &[0xABu8; 32]).await.unwrap();
        let _ = add_file_object(&db, std::slice::from_ref(&block_id), 16).await;

        let report = BlockVerify::run(&db, &store, &block_dir, None, false)
            .await
            .unwrap();
        assert_eq!(report.file_objects_checked, 1);
        assert!(
            report.size_mismatch_files.is_empty(),
            "encrypted padding must not be reported: {:?}",
            report.size_mismatch_files
        );
    }

    /// The padding allowance is bounded: a ciphertext block far beyond one padding
    /// quantum still fails, so a client cannot declare fewer bytes than it stored
    /// to dodge the quota.
    #[tokio::test]
    async fn encrypted_library_still_flags_excess_padding() {
        let db = temp_db().await;
        add_repo(&db, true).await;
        let (_dir, block_dir) = temp_block_dir();
        let store: DynBlockStorage = infra::storage::new_block_store(&block_dir);

        // 16 declared bytes, 48 stored: 32 bytes of padding is more than one block
        // can legitimately add.
        let block_id = store.write_block(REPO, &[0xCDu8; 48]).await.unwrap();
        let _ = add_file_object(&db, std::slice::from_ref(&block_id), 16).await;

        let report = BlockVerify::run(&db, &store, &block_dir, None, false)
            .await
            .unwrap();
        assert_eq!(report.file_objects_checked, 1);
        assert_eq!(
            report.size_mismatch_files.len(),
            1,
            "excess encrypted padding must still be reported"
        );
    }
}
