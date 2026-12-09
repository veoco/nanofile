use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use rand::RngExt;
use sea_orm::DatabaseConnection;

use crate::fs::core::block_verify::declared_size_matches_blocks;
use crate::fs::core::upload_activity;
use crate::indexer::TextIndexer;
use crate::repository::Repositories;
use base::common::{
    EMPTY_SHA1, FsDirData, FsFileData, S_IFDIR, SEAF_METADATA_TYPE_DIR, SEAF_METADATA_TYPE_FILE,
};
use base::error::AppError;
use base::sanitize::validate_legacy_filename;
use infra::crypto::fs_id::sha1_hex;
use infra::serialization::pack_fs;
use infra::storage::DynBlockStorage;

/// How received FS objects are checked against their claimed id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FsObjectVerifyMode {
    /// Accept without checking (legacy/compat escape hatch).
    Off = 0,
    /// Reject a mismatch with 400 (default; safe for all official clients).
    Strict = 1,
    /// Accept but log a warning.
    Log = 2,
}

/// A server-computed merge, before its commit row is inserted. The commit and
/// the HEAD swap are committed together, so a lost CAS rolls the insert back
/// instead of leaving an unreferenced merge commit behind.
struct MergeResult {
    commit_id: String,
    /// `None` when an identical merge commit already exists (two attempts in the
    /// same second produce the same id); only HEAD needs that swap.
    pending_commit: Option<infra::entity::commit::ActiveModel>,
    ctime: i64,
    merged_root: String,
    head_root: String,
    delta: i64,
    kept_deleted: bool,
    referenced_blocks: HashSet<String>,
}

static FS_OBJECT_VERIFY_MODE: AtomicU8 = AtomicU8::new(FsObjectVerifyMode::Strict as u8);

/// Configure FS-object verification from `[sync] verify_fs_objects`.
pub fn configure_fs_object_verification(mode: &str) {
    let mode = match mode.to_ascii_lowercase().as_str() {
        "off" => FsObjectVerifyMode::Off,
        "log" => FsObjectVerifyMode::Log,
        _ => FsObjectVerifyMode::Strict,
    };
    FS_OBJECT_VERIFY_MODE.store(mode as u8, Ordering::Relaxed);
}

fn fs_object_verify_mode() -> FsObjectVerifyMode {
    match FS_OBJECT_VERIFY_MODE.load(Ordering::Relaxed) {
        0 => FsObjectVerifyMode::Off,
        2 => FsObjectVerifyMode::Log,
        _ => FsObjectVerifyMode::Strict,
    }
}

/// Description upstream gives a server-side merge commit with no conflict
/// (`fast_forward_or_merge()`): a conflicting merge falls back to this same
/// string, because its merge diff is always empty (see `crate::fs::core::merge`).
const AUTO_MERGE_DESCRIPTION: &str = "Auto merge by system";

/// Cap on FS objects in a single `recv-fs` pack: the entry count drives how many
/// objects are parsed and inserted, so it is bounded apart from the body size.
///
/// The official client fills a pack to 1 MiB (`http-tx-mgr.c`:
/// `MAX_OBJECT_PACK_SIZE`) regardless of the object count. With the 44-byte
/// entry header and tiny directory/file objects, one pack can carry ~24k
/// objects (`1 MiB / 44`), so the cap must stay above that; keeping it at the
/// old 4096 rejected every upload of a library with more than a few thousand
/// objects (`too many fs objects in pack`). The 32 MiB body cap still bounds
/// the work a single request can ask for.
const MAX_FS_PACK_ENTRIES: usize = 32 * 1024;

/// Cap on the **total** decompressed size of a single `recv-fs` pack. `pack_fs`
/// caps one object at 64 MiB, but a pack of compressible objects could still
/// expand a few MiB of body into gigabytes before the single batched insert.
const MAX_FS_PACK_DECOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;

fn join_sync_path(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        format!("/{name}")
    } else {
        format!("{prefix}/{name}")
    }
}

pub struct SyncService {
    pub(super) repos: Arc<Repositories>,
    pub(super) db: Arc<DatabaseConnection>,
    pub(super) block_store: DynBlockStorage,
    pub(super) indexer: Option<TextIndexer>,
    /// Where a commit's changed paths submit their index work.
    pub(super) scheduler: crate::service::index::IndexScheduler,
}

impl SyncService {
    pub fn new(
        repos: Arc<Repositories>,
        db: Arc<DatabaseConnection>,
        block_store: DynBlockStorage,
        indexer: Option<TextIndexer>,
        scheduler: crate::service::index::IndexScheduler,
    ) -> Self {
        Self {
            repos,
            db,
            block_store,
            indexer,
            scheduler,
        }
    }

    /// Get all repos accessible to a user in the fileserver's `accessible-repos`
    /// shape, filtered by an API key's library scope.
    ///
    /// SeaDrive parses this response with the same `parse_repo_list()` it uses for
    /// `/api2/repos/`, so the entries are seafile-server's `SharedRepo`
    /// (`fileserver/share/share.go`): `version`, `id`, `head_commit_id`, `name`,
    /// `mtime`, `permission`, `type`, `owner`. A headless library carries the
    /// all-zero sentinel, exactly as it does on the repo list.
    pub async fn accessible_repos(
        &self,
        user_id: i32,
        repo_scope: &crate::domain::permission::RepoScope,
    ) -> Result<Vec<AccessibleRepo>, AppError> {
        // The shared loader needs the caller's email for the owner fields of owned
        // libraries; the v1/v2.1 list handlers already have it in `AuthUser`.
        let email = self
            .repos
            .user
            .find_by_id(user_id)
            .await?
            .map(|u| u.email)
            .unwrap_or_default();
        let rows = crate::service::repo::service::RepoService::load_repo_access(
            &self.repos,
            user_id,
            &email,
        )
        .await?;

        let mut result = Vec::with_capacity(rows.len());
        for row in rows {
            if !repo_scope.allows_read(&row.repo.id) {
                continue;
            }
            let r = row.repo;
            let public =
                row.visibility == crate::domain::repo_visibility::RepoVisibility::Public.as_str();
            result.push(AccessibleRepo {
                version: r.repo_version,
                id: r.id.clone(),
                head_commit_id: r
                    .head_commit_id
                    .as_deref()
                    .filter(|head| *head != EMPTY_SHA1)
                    .unwrap_or(EMPTY_SHA1)
                    .to_string(),
                name: r.name,
                mtime: r.updated_at,
                permission: row.permission,
                type_: if r.owner_id == user_id {
                    "repo"
                } else if public {
                    // seafile-server renders every-reader libraries as grepo with
                    // the "Organization" owner (`sync_api.go:399-416`).
                    "grepo"
                } else {
                    "srepo"
                }
                .to_string(),
                // seafile-server lowercases shared owners (`sync_api.go:377`).
                owner: if public && r.owner_id != user_id {
                    "Organization".to_string()
                } else {
                    row.owner_email.to_lowercase()
                },
            });
        }
        Ok(result)
    }

    /// Validate a sync token for a given repo and return user permissions.
    pub async fn folder_perm_for_repo(
        &self,
        repo_id: &str,
        token: &str,
    ) -> Result<FolderPermResult, AppError> {
        // Same validity rules as `SyncAuth`: repo binding, expiry and an active
        // owner. Here the token travels in the body, so no middleware applies them.
        if !crate::service::auth::token::verify_body_sync_token(&self.repos, repo_id, token).await?
        {
            return Ok(FolderPermResult {
                valid: false,
                permission: String::new(),
            });
        }

        let token_record = self
            .repos
            .sync_token
            .find_by_token_and_repo(token, repo_id)
            .await?;
        let Some(record) = token_record else {
            return Ok(FolderPermResult {
                valid: false,
                permission: String::new(),
            });
        };

        // The permission is the token holder's own membership. Ownership is
        // tested explicitly: a token minted while a grant existed can outlive the
        // grant, and defaulting a missing row to "rw" would still report write.
        let repo_model = self.repos.repo.find_by_id(repo_id).await?;
        let owner_id = repo_model.as_ref().map(|r| r.owner_id);
        let is_public = repo_model.as_ref().is_some_and(|r| {
            r.visibility == crate::domain::repo_visibility::RepoVisibility::Public.as_str()
        });
        let permission = if owner_id == Some(record.user_id) {
            "rw".to_string()
        } else if let Some(member) = self
            .repos
            .member
            .find_by_repo_and_user(repo_id, record.user_id)
            .await?
        {
            member.permission
        } else if is_public {
            "r".to_string()
        } else {
            String::new()
        };

        if permission.is_empty() {
            return Ok(FolderPermResult {
                valid: false,
                permission: String::new(),
            });
        }

        Ok(FolderPermResult {
            valid: true,
            permission,
        })
    }

    pub async fn head_commits_multi(
        &self,
        repo_ids: &[String],
    ) -> Result<HashMap<String, String>, AppError> {
        let mut commits = HashMap::with_capacity(repo_ids.len());
        for r in self.repos.repo.find_by_ids(repo_ids).await? {
            if let Some(head_id) = &r.head_commit_id {
                commits.insert(r.id, head_id.clone());
            }
        }
        Ok(commits)
    }

    pub async fn get_commit_root(
        &self,
        repo_id: &str,
        commit_id: &str,
    ) -> Result<Option<String>, AppError> {
        let commit = self
            .repos
            .commit
            .find_by_repo_and_commit_id(repo_id, commit_id)
            .await?;
        Ok(commit.map(|c| c.root_id))
    }

    /// Recursively collect all fs_ids under a given root fs_id. With `dir_only` only
    /// directory objects are returned, but the traversal still walks every object.
    pub async fn collect_fs_ids(
        &self,
        repo_id: &str,
        root_fs_id: &str,
        dir_only: bool,
    ) -> Result<HashSet<String>, AppError> {
        let mut visited = HashSet::new();
        let mut result = HashSet::new();
        // Level frontier: each level fetches all its fs_objects in one batched IN.
        let mut frontier = vec![root_fs_id.to_string()];
        let mut guard = crate::fs::core::traversal::TreeGuard::new();
        while !frontier.is_empty() {
            guard.enter_level()?;
            guard.visit(frontier.len())?;
            let objects = self
                .repos
                .fs_object
                .find_by_repo_and_fs_ids(repo_id, &frontier)
                .await?;
            let mut next = Vec::new();
            for fs_obj in objects {
                if visited.contains(&fs_obj.fs_id) {
                    continue;
                }
                visited.insert(fs_obj.fs_id.clone());
                let is_dir = fs_obj.obj_type == SEAF_METADATA_TYPE_DIR as i8;
                if is_dir
                    && let Ok(dir_data) =
                        serde_json::from_str::<base::common::FsDirData>(&fs_obj.data)
                {
                    for entry in &dir_data.dirents {
                        if !visited.contains(&entry.id) {
                            next.push(entry.id.clone());
                        }
                    }
                }
                if !dir_only || is_dir {
                    result.insert(fs_obj.fs_id.clone());
                }
            }
            frontier = next;
        }
        Ok(result)
    }

    /// Compute the fs_ids the client needs to download: every server-side object
    /// the client tree is missing or whose id differs. Walks a paired (client,
    /// server) frontier, descending only into differing subtrees, so a one-file
    /// change costs O(change) rather than the whole tree.
    pub async fn diff_fs_ids(
        &self,
        repo_id: &str,
        client_root: &str,
        server_root: &str,
        dir_only: bool,
    ) -> Result<HashSet<String>, AppError> {
        use crate::fs::core::tree::read_fs_dir_data_batch;

        struct Frame {
            client_fs_id: Option<String>, // None = client side missing
            server_fs_id: String,
            prefix: String,
        }

        let mut result = HashSet::new();
        // Roots differ, so the server root object itself is always needed — except
        // for the empty-tree sentinel, which has no stored object and which
        // `pack-fs` deliberately does not answer.
        if server_root != EMPTY_SHA1 {
            result.insert(server_root.to_string());
        }

        let mut frontier: Vec<Frame> = vec![Frame {
            client_fs_id: Some(client_root.to_string()),
            server_fs_id: server_root.to_string(),
            prefix: String::new(),
        }];

        let mut guard = crate::fs::core::traversal::TreeGuard::new();
        while !frontier.is_empty() {
            guard.enter_level()?;
            guard.visit(frontier.len())?;
            let mut server_ids: Vec<String> = Vec::new();
            let mut client_ids: Vec<String> = Vec::new();
            for frame in &frontier {
                server_ids.push(frame.server_fs_id.clone());
                if let Some(c) = &frame.client_fs_id {
                    client_ids.push(c.clone());
                }
            }
            let server_map = read_fs_dir_data_batch(&self.repos, repo_id, &server_ids).await?;
            let client_map = if client_ids.is_empty() {
                HashMap::new()
            } else {
                read_fs_dir_data_batch(&self.repos, repo_id, &client_ids).await?
            };

            let mut next: Vec<Frame> = Vec::new();

            for frame in &frontier {
                let Some(server_dir) = server_map.get(&frame.server_fs_id) else {
                    continue; // missing/empty server dir → nothing to sync
                };
                // A present client id that fails to resolve (missing or not a
                // directory) is treated as absent.
                let client_dir = frame
                    .client_fs_id
                    .as_ref()
                    .and_then(|cid| client_map.get(cid));

                match client_dir {
                    None => {
                        // Client lacks this directory → send the whole subtree.
                        for entry in &server_dir.dirents {
                            // An empty directory is the `EMPTY_SHA1` sentinel with no
                            // stored fs object; the client materialises it from the
                            // dirent. Advertising it would make seaf-daemon request a
                            // `pack-fs` entry that never exists, and retry forever.
                            if entry.id == EMPTY_SHA1 {
                                continue;
                            }
                            let path = join_sync_path(&frame.prefix, &entry.name);
                            let is_dir = entry.mode & S_IFDIR != 0;
                            if !dir_only || is_dir {
                                result.insert(entry.id.clone());
                            }
                            if is_dir {
                                next.push(Frame {
                                    client_fs_id: None,
                                    server_fs_id: entry.id.clone(),
                                    prefix: path,
                                });
                            }
                        }
                    }
                    Some(client_dir) => {
                        let client_entries: HashMap<&str, &base::common::DirEntryData> = client_dir
                            .dirents
                            .iter()
                            .map(|d| (d.name.as_str(), d))
                            .collect();
                        for entry in &server_dir.dirents {
                            // See the `None` branch: never advertise `EMPTY_SHA1`.
                            if entry.id == EMPTY_SHA1 {
                                continue;
                            }
                            let path = join_sync_path(&frame.prefix, &entry.name);
                            let is_dir = entry.mode & S_IFDIR != 0;
                            // Identical id → identical subtree, skip it entirely.
                            if client_entries
                                .get(entry.name.as_str())
                                .is_some_and(|c| c.id == entry.id)
                            {
                                continue;
                            }
                            if !dir_only || is_dir {
                                result.insert(entry.id.clone());
                            }
                            if is_dir {
                                let client_child = client_entries
                                    .get(entry.name.as_str())
                                    .map(|c| c.id.clone());
                                next.push(Frame {
                                    client_fs_id: client_child,
                                    server_fs_id: entry.id.clone(),
                                    prefix: path,
                                });
                            }
                        }
                    }
                }
            }

            frontier = next;
        }

        Ok(result)
    }

    pub async fn fetch_fs_objects(
        &self,
        repo_id: &str,
        fs_ids: &[String],
    ) -> Result<Vec<infra::entity::fs_object::Model>, AppError> {
        self.repos
            .fs_object
            .find_by_repo_and_fs_ids(repo_id, fs_ids)
            .await
    }

    /// Batch insert FS objects (ON CONFLICT DO NOTHING). Dirent names are
    /// validated with the legacy filename rule to stop Zip Slip and other
    /// injection via names synced from a rogue client. The Windows-only tightening
    /// is deliberately *not* applied here: a re-sent directory object may contain
    /// names created before it, and rejecting the object would wedge that library's
    /// sync. New entries are held to the stricter rule by the interactive
    /// creation surfaces.
    pub async fn insert_fs_objects(
        &self,
        repo_id: &str,
        entries: Vec<(String, Vec<u8>)>,
    ) -> Result<(), AppError> {
        upload_activity::touch(repo_id);
        let repo_id = repo_id.to_string();

        // Bound the entry count before parsing: many tiny objects each cost a parse
        // and an insert.
        if entries.len() > MAX_FS_PACK_ENTRIES {
            return Err(AppError::BadRequest(format!(
                "too many fs objects in pack: {} (max {MAX_FS_PACK_ENTRIES})",
                entries.len()
            )));
        }

        // CPU-bound work (decompress, JSON, name checks) stays off the async runtime.
        let models = tokio::task::spawn_blocking(move || {
            // Running total: many high-ratio objects must not expand into gigabytes
            // before the single batched insert.
            let mut total_decompressed: u64 = 0;

            entries
                .into_iter()
                .map(
                    |(fs_id, obj_data)| -> Result<infra::entity::fs_object::ActiveModel, AppError> {
                        let decompressed = pack_fs::decompress_fs_data(&obj_data).map_err(|e| {
                            AppError::BadRequest(format!("decompress fs object: {e}"))
                        })?;

                        total_decompressed =
                            total_decompressed.saturating_add(decompressed.len() as u64);
                        if total_decompressed > MAX_FS_PACK_DECOMPRESSED_BYTES {
                            return Err(AppError::BadRequest(format!(
                                "fs object pack too large after decompression (max \
                                 {MAX_FS_PACK_DECOMPRESSED_BYTES} bytes)"
                            )));
                        }

                        // The object id is sha1 over the *uncompressed* JSON, so hash
                        // the bytes as received. Official repo-v1 clients always match;
                        // a mismatch means a rogue client storing arbitrary bytes.
                        if fs_id != EMPTY_SHA1 {
                            let computed = sha1_hex(&decompressed);
                            if computed != fs_id {
                                match fs_object_verify_mode() {
                                    FsObjectVerifyMode::Off => {}
                                    FsObjectVerifyMode::Log => tracing::warn!(
                                        expected = %fs_id,
                                        computed = %computed,
                                        "fs object id/content mismatch (log-only mode)"
                                    ),
                                    FsObjectVerifyMode::Strict => {
                                        return Err(AppError::BadRequest(format!(
                                            "fs object id mismatch: expected {fs_id}, computed {computed}"
                                        )));
                                    }
                                }
                            }
                        }

                        let json_str = String::from_utf8(decompressed).map_err(|_| {
                            AppError::BadRequest("invalid utf-8 in fs object".into())
                        })?;
                        let json_val: serde_json::Value =
                            serde_json::from_str(&json_str).map_err(|e| {
                                AppError::BadRequest(format!("invalid json in fs object: {e}"))
                            })?;

                        // Classify by the JSON **structure**, never by the
                        // client-declared `type` alone: trusting `type` let a client
                        // skip dirent-name validation and plant `..`, `/` or control
                        // characters that later reach listings, hrefs and ZIP entries.
                        let obj_type = if json_val.get("dirents").is_some() {
                            let dir_data: FsDirData =
                                serde_json::from_str(&json_str).map_err(|e| {
                                    AppError::BadRequest(format!("invalid dir object: {e}"))
                                })?;
                            if dir_data.obj_type != SEAF_METADATA_TYPE_DIR {
                                return Err(AppError::BadRequest(format!(
                                    "fs object has dirents but type {} (expected {})",
                                    dir_data.obj_type, SEAF_METADATA_TYPE_DIR
                                )));
                            }
                            if dir_data.version < 1 {
                                return Err(AppError::BadRequest(format!(
                                    "dir object version must be >= 1, got {}",
                                    dir_data.version
                                )));
                            }
                            for dirent in &dir_data.dirents {
                                // The legacy rule: a re-sent directory object may
                                // contain entries created before the Windows-only
                                // tightening, and rejecting it would wedge a
                                // library that still has one.
                                validate_legacy_filename(&dirent.name).map_err(|e| {
                                    AppError::BadRequest(format!(
                                        "invalid dirent name {:?}: {}",
                                        dirent.name, e
                                    ))
                                })?;
                            }
                            SEAF_METADATA_TYPE_DIR as i8
                        } else {
                            let file_data: FsFileData =
                                serde_json::from_str(&json_str).map_err(|e| {
                                    AppError::BadRequest(format!("invalid file object: {e}"))
                                })?;
                            if file_data.obj_type != SEAF_METADATA_TYPE_FILE {
                                return Err(AppError::BadRequest(format!(
                                    "fs object has no dirents but type {} (expected {})",
                                    file_data.obj_type, SEAF_METADATA_TYPE_FILE
                                )));
                            }
                            if file_data.version < 1 {
                                return Err(AppError::BadRequest(format!(
                                    "file object version must be >= 1, got {}",
                                    file_data.version
                                )));
                            }
                            // A negative size would wrap to `usize::MAX` as a capacity
                            // hint, so it is rejected.
                            if file_data.size < 0 {
                                return Err(AppError::BadRequest(format!(
                                    "file object size must be >= 0, got {}",
                                    file_data.size
                                )));
                            }
                            SEAF_METADATA_TYPE_FILE as i8
                        };

                        Ok(infra::entity::fs_object::ActiveModel {
                            id: sea_orm::NotSet,
                            repo_id: sea_orm::Set(repo_id.clone()),
                            fs_id: sea_orm::Set(fs_id),
                            obj_type: sea_orm::Set(obj_type),
                            data: sea_orm::Set(json_str),
                        })
                    },
                )
                .collect::<Result<Vec<_>, _>>()
        })
        .await
        .map_err(|e| AppError::internal(e.to_string()))??;

        if models.is_empty() {
            return Ok(());
        }
        self.repos.fs_object.insert_many(models).await?;
        Ok(())
    }

    /// Insert a commit if it doesn't already exist.
    ///
    /// Deliberately does **not** validate `root_id`: seaf-daemon sends the commit
    /// before its FS objects, so the root is validated in
    /// [`SyncService::update_branch`] once everything has been uploaded.
    pub async fn put_commit(&self, data: &base::common::CommitData) -> Result<(), AppError> {
        use crate::repository::commit::CreateCommitParams;
        upload_activity::touch(&data.repo_id);
        let existing = self
            .repos
            .commit
            .find_by_repo_and_commit_id(&data.repo_id, &data.commit_id)
            .await?;
        if existing.is_none() {
            self.repos
                .commit
                .insert_commit(CreateCommitParams {
                    repo_id: data.repo_id.clone(),
                    commit_id: data.commit_id.clone(),
                    root_id: data.root_id.clone(),
                    parent_id: data.parent_id.clone(),
                    second_parent_id: data.second_parent_id.clone(),
                    creator_name: data.creator_name.clone(),
                    creator: data.creator.clone(),
                    description: data.description.clone(),
                    ctime: data.ctime,
                    version: data.version as i8,
                    // A client-supplied commit normally carries neither flag;
                    // upstream's `seaf_commit_from_data` stores them verbatim.
                    new_merge: data.new_merge.map(|v| v != 0),
                    conflict: data.conflict.map(|v| v != 0),
                })
                .await?;
        }
        Ok(())
    }

    pub async fn find_commit(
        &self,
        repo_id: &str,
        commit_id: &str,
    ) -> Result<Option<infra::entity::commit::Model>, AppError> {
        self.repos
            .commit
            .find_by_repo_and_commit_id(repo_id, commit_id)
            .await
    }

    pub async fn repo_exists(&self, repo_id: &str) -> Result<bool, AppError> {
        Ok(self.repos.repo.find_by_id(repo_id).await?.is_some())
    }

    pub async fn find_repo(
        &self,
        repo_id: &str,
    ) -> Result<Option<infra::entity::repo::Model>, AppError> {
        self.repos.repo.find_by_id(repo_id).await
    }

    pub async fn update_head_commit(
        &self,
        repo_id: &str,
        head_commit_id: Option<String>,
        updated_at: i64,
    ) -> Result<(), AppError> {
        self.repos
            .repo
            .update_head_commit(repo_id, head_commit_id, updated_at)
            .await
    }

    /// Merge an upload whose parent is no longer the repository HEAD.
    ///
    /// The merge branch of upstream's `fast_forward_or_merge()` (`http-server.c`):
    /// a three-way merge of the client's tree with the current HEAD against the
    /// commit the client based its upload on, recorded as a two-parent commit.
    async fn merge_branch(
        &self,
        repo_id: &str,
        repo_model: &infra::entity::repo::Model,
        new_commit: &infra::entity::commit::Model,
        current_head: Option<&str>,
        base_root_id: Option<&str>,
    ) -> Result<MergeResult, AppError> {
        let head_id =
            current_head.ok_or_else(|| AppError::Internal("merge without HEAD".into()))?;
        let head_commit = self
            .find_commit(repo_id, head_id)
            .await?
            .ok_or_else(|| AppError::Internal("head commit not found".into()))?;

        let outcome = crate::fs::core::merge::merge_trees(
            &self.repos,
            self.db.as_ref(),
            repo_id,
            // No base commit (`EMPTY_SHA1` parent, or a library with no HEAD) is an
            // empty tree.
            base_root_id.unwrap_or(EMPTY_SHA1),
            &head_commit.root_id,
            &new_commit.root_id,
            &new_commit.creator_name,
        )
        .await?;

        // Blocks newly referenced by the merged tree, and the size delta: the stored
        // size already includes `head_root`, so the delta is measured against it
        // rather than against the client's base.
        let mut missing = Vec::new();
        let mut delta = 0;
        let mut referenced_blocks = std::collections::HashSet::new();
        self.check_commit_blocks(
            repo_id,
            &outcome.merged_root,
            Some(&head_commit.root_id),
            repo_model.encrypted != 0,
            &mut missing,
            &mut delta,
            &mut referenced_blocks,
        )
        .await?;
        if !missing.is_empty() {
            return Err(AppError::BlockMissing);
        }

        let ctime = chrono::Utc::now().timestamp();
        let (commit_id, pending_commit) = {
            let (commit_id, model) = crate::fs::core::file_ops::FileOps::build_merge_commit_model(
                repo_id,
                &outcome.merged_root,
                new_commit,
                head_id,
                repo_model.repo_version,
                ctime,
                outcome.conflict,
                AUTO_MERGE_DESCRIPTION,
            );
            // Identical merges can be computed within the same second (a client
            // retrying a PUT that already succeeded), yielding the same commit id;
            // the row is then already there and must not be re-inserted.
            let exists = self
                .repos
                .commit
                .find_by_repo_and_commit_id(repo_id, &commit_id)
                .await?
                .is_some();
            (commit_id, (!exists).then_some(model))
        };

        Ok(MergeResult {
            commit_id,
            pending_commit,
            ctime,
            merged_root: outcome.merged_root,
            head_root: head_commit.root_id,
            delta,
            kept_deleted: outcome.kept_deleted,
            referenced_blocks,
        })
    }

    /// Check file blocks exist for a commit and compute its size delta.
    ///
    /// `size_delta` is `size(new_root) - size(base_root)` over a two-sided diff, so
    /// a deletion subtracts its bytes; missing blocks are reported for the new tree
    /// only. `base_root_id == None` sums the whole new tree.
    ///
    /// Every added or changed regular file is additionally checked for a consistent
    /// size: its dirent must agree with its file object, and the object's declared
    /// size must account for the bytes its blocks hold (`declared_size_matches_blocks`).
    /// The charged delta then uses the validated object size, never the dirent's
    /// unverified claim — otherwise a commit could store arbitrary bytes while
    /// declaring a tiny file and never be charged for them. `encrypted` is the
    /// library's client-side-encryption flag (`repo.encrypted != 0`); blocks of such
    /// a library are PKCS7 ciphertext and are allowed the cipher's padding overhead.
    pub async fn check_commit_blocks(
        &self,
        repo_id: &str,
        new_root_id: &str,
        base_root_id: Option<&str>,
        encrypted: bool,
        missing: &mut Vec<String>,
        size_delta: &mut i64,
        referenced_blocks: &mut std::collections::HashSet<String>,
    ) -> Result<(), AppError> {
        /// An empty directory is the `EMPTY_SHA1` sentinel: never a missing object.
        fn stored_dir(id: &str) -> Option<String> {
            if id == EMPTY_SHA1 {
                None
            } else {
                Some(id.to_string())
            }
        }

        /// One directory pair of the two-sided walk.
        struct DiffFrame {
            /// Base directory. `None` = everything under `new_fs_id` is an addition.
            base_fs_id: Option<String>,
            /// New directory. `None` = everything under `base_fs_id` was deleted.
            new_fs_id: Option<String>,
            /// Path under the new root, reported for a file whose blocks are missing.
            prefix: String,
        }

        /// An added or changed regular file: its blocks and declared size still have
        /// to be checked, and its delta charged from the validated object size.
        struct PendingFile {
            fs_id: String,
            /// Path under the new root, reported for a file whose blocks are missing.
            path: String,
            /// The size the base tree had for this path, for a modified file
            /// (`None` for a new one).
            base_size: Option<i64>,
            /// The size this commit's dirent claims for the file.
            declared_size: i64,
        }

        if let Some(base_root) = base_root_id {
            if base_root == new_root_id {
                return Ok(());
            }

            // Level frontier: two batched IN queries per level, not two per frame.
            let mut frontier: Vec<DiffFrame> = vec![DiffFrame {
                base_fs_id: stored_dir(base_root),
                new_fs_id: stored_dir(new_root_id),
                prefix: String::new(),
            }];

            let mut guard = crate::fs::core::traversal::TreeGuard::new();
            while !frontier.is_empty() {
                guard.enter_level()?;
                guard.visit(frontier.len())?;
                let mut new_ids = Vec::new();
                let mut base_ids = Vec::new();
                for frame in &frontier {
                    if let Some(new_id) = &frame.new_fs_id {
                        new_ids.push(new_id.clone());
                    }
                    if let Some(b) = &frame.base_fs_id {
                        base_ids.push(b.clone());
                    }
                }
                let new_map =
                    crate::fs::core::read_fs_dir_data_batch(&self.repos, repo_id, &new_ids).await?;
                let base_map = if base_ids.is_empty() {
                    HashMap::new()
                } else {
                    crate::fs::core::read_fs_dir_data_batch(&self.repos, repo_id, &base_ids).await?
                };

                // File objects needing block checks are batched into one fetch per level.
                let mut pending_files: Vec<PendingFile> = Vec::new();
                let mut next: Vec<DiffFrame> = Vec::new();

                for frame in &frontier {
                    // Identical subtrees (including the empty pair) need no further walk.
                    if frame.base_fs_id == frame.new_fs_id {
                        continue;
                    }

                    let base_dir = frame.base_fs_id.as_deref().and_then(|id| base_map.get(id));
                    let new_dir = frame.new_fs_id.as_deref().and_then(|id| new_map.get(id));

                    // An id the database does not hold is *unknown*, not empty:
                    // skipping the pair neither adds nor subtracts bytes.
                    //
                    // An object only the *new* side references is different: this
                    // upload introduced it, so a missing row means the client's upload
                    // did not land — accepting the commit would leave every client with
                    // a tree it cannot check out, so reject with 446 and re-send. (A
                    // base-side object may have been pruned by GC: stays unknown.)
                    if (frame.base_fs_id.is_some() && base_dir.is_none())
                        || (frame.new_fs_id.is_some() && new_dir.is_none())
                    {
                        if frame.new_fs_id.is_some()
                            && new_dir.is_none()
                            && frame.base_fs_id.is_none()
                        {
                            tracing::warn!(
                                "sync: upload for {repo_id} references a missing directory object at \
                                 {}",
                                frame.prefix
                            );
                            return Err(AppError::BlockMissing);
                        }
                        continue;
                    }

                    let child_of = |name: &str| {
                        if frame.prefix.is_empty() {
                            name.to_string()
                        } else {
                            format!("{}/{}", frame.prefix, name)
                        }
                    };

                    // Deleted subtree (or a root that became an empty dir): subtract all.
                    let Some(new_dir) = new_dir else {
                        if let Some(base_dir) = base_dir {
                            for entry in &base_dir.dirents {
                                if entry.mode & infra::serialization::S_IFDIR != 0 {
                                    next.push(DiffFrame {
                                        base_fs_id: stored_dir(&entry.id),
                                        new_fs_id: None,
                                        prefix: child_of(&entry.name),
                                    });
                                } else {
                                    *size_delta = size_delta.saturating_sub(entry.size);
                                }
                            }
                        }
                        continue;
                    };

                    let Some(base_dir) = base_dir else {
                        for entry in &new_dir.dirents {
                            let child = child_of(&entry.name);
                            if entry.mode & infra::serialization::S_IFDIR != 0 {
                                next.push(DiffFrame {
                                    base_fs_id: None,
                                    new_fs_id: stored_dir(&entry.id),
                                    prefix: child,
                                });
                            } else {
                                pending_files.push(PendingFile {
                                    fs_id: entry.id.clone(),
                                    path: child,
                                    base_size: None,
                                    declared_size: entry.size,
                                });
                            }
                        }
                        continue;
                    };

                    let base_entries: HashMap<&str, &base::common::DirEntryData> = base_dir
                        .dirents
                        .iter()
                        .map(|d| (d.name.as_str(), d))
                        .collect();

                    // Names on both sides, so the sweep below only sees deletions.
                    let mut matched: std::collections::HashSet<&str> =
                        std::collections::HashSet::with_capacity(base_dir.dirents.len());

                    for new_entry in &new_dir.dirents {
                        let child = child_of(&new_entry.name);
                        let is_dir = new_entry.mode & infra::serialization::S_IFDIR != 0;
                        match base_entries.get(new_entry.name.as_str()) {
                            None => {
                                if is_dir {
                                    next.push(DiffFrame {
                                        base_fs_id: None,
                                        new_fs_id: stored_dir(&new_entry.id),
                                        prefix: child,
                                    });
                                } else {
                                    pending_files.push(PendingFile {
                                        fs_id: new_entry.id.clone(),
                                        path: child,
                                        base_size: None,
                                        declared_size: new_entry.size,
                                    });
                                }
                            }
                            Some(base_entry) => {
                                matched.insert(base_entry.name.as_str());
                                if new_entry.id == base_entry.id {
                                    continue;
                                }
                                let base_is_dir =
                                    base_entry.mode & infra::serialization::S_IFDIR != 0;
                                match (base_is_dir, is_dir) {
                                    // Directory → directory: diff both subtrees.
                                    (true, true) => next.push(DiffFrame {
                                        base_fs_id: stored_dir(&base_entry.id),
                                        new_fs_id: stored_dir(&new_entry.id),
                                        prefix: child,
                                    }),
                                    // File → directory: drop the file's bytes, add
                                    // the subtree's.
                                    (false, true) => {
                                        *size_delta = size_delta.saturating_sub(base_entry.size);
                                        next.push(DiffFrame {
                                            base_fs_id: None,
                                            new_fs_id: stored_dir(&new_entry.id),
                                            prefix: child,
                                        });
                                    }
                                    // Directory → file: a directory entry carries no
                                    // size, so the deletion frame subtracts the subtree.
                                    (true, false) => {
                                        next.push(DiffFrame {
                                            base_fs_id: stored_dir(&base_entry.id),
                                            new_fs_id: None,
                                            prefix: child.clone(),
                                        });
                                        pending_files.push(PendingFile {
                                            fs_id: new_entry.id.clone(),
                                            path: child,
                                            base_size: None,
                                            declared_size: new_entry.size,
                                        });
                                    }
                                    (false, false) => {
                                        pending_files.push(PendingFile {
                                            fs_id: new_entry.id.clone(),
                                            path: child,
                                            base_size: Some(base_entry.size),
                                            declared_size: new_entry.size,
                                        });
                                    }
                                }
                            }
                        }
                    }

                    for base_entry in &base_dir.dirents {
                        if matched.contains(base_entry.name.as_str()) {
                            continue;
                        }
                        if base_entry.mode & infra::serialization::S_IFDIR != 0 {
                            next.push(DiffFrame {
                                base_fs_id: stored_dir(&base_entry.id),
                                new_fs_id: None,
                                prefix: child_of(&base_entry.name),
                            });
                        } else {
                            *size_delta = size_delta.saturating_sub(base_entry.size);
                        }
                    }
                }

                if !pending_files.is_empty() {
                    let file_ids: Vec<String> = pending_files
                        .iter()
                        .map(|file| file.fs_id.clone())
                        .collect();
                    let file_map =
                        crate::fs::core::read_fs_file_data_batch(&self.repos, repo_id, &file_ids)
                            .await?;

                    // Deduplicate block ids across this level's files, checking each once.
                    let unique_ids: Vec<String> = {
                        let mut seen = std::collections::HashSet::new();
                        file_map
                            .values()
                            .flat_map(|f| f.block_ids.iter())
                            .filter(|id| seen.insert(id.as_str()))
                            .cloned()
                            .collect()
                    };
                    // Every block referenced by a changed/new file may have been
                    // uploaded via `put_block`; the successful branch update releases
                    // exactly these reservations. Blocks uploaded but never
                    // referenced stay reserved until the TTL reaper.
                    referenced_blocks.extend(unique_ids.iter().cloned());
                    // One logical-size stat per unique block serves both jobs the old
                    // boolean presence check did: a failed lookup is a *missing* block
                    // (446, unchanged), an answer is what the size invariant compares.
                    let mut missing_ids: std::collections::HashSet<&str> =
                        std::collections::HashSet::new();
                    let mut block_sizes: HashMap<&str, i64> =
                        HashMap::with_capacity(unique_ids.len());
                    {
                        const BATCH_SIZE: usize = 8;
                        let store = self.block_store.clone();
                        for chunk in unique_ids.chunks(BATCH_SIZE) {
                            let futures: Vec<_> = chunk
                                .iter()
                                .map(|id| {
                                    let store = store.clone();
                                    let id = id.clone();
                                    async move { store.block_size(repo_id, &id).await }
                                })
                                .collect();
                            let results = futures::future::join_all(futures).await;
                            for (id, result) in chunk.iter().zip(results) {
                                match result {
                                    Ok(size) => {
                                        block_sizes.insert(id.as_str(), size);
                                    }
                                    Err(_) => {
                                        missing_ids.insert(id.as_str());
                                    }
                                }
                            }
                        }
                    }

                    for file in &pending_files {
                        // A negative size cannot be charged and would not match any
                        // object; reject it before the equality check can mask it.
                        if file.declared_size < 0 {
                            return Err(AppError::BadRequest(format!(
                                "file {} declares a negative size ({})",
                                file.path, file.declared_size
                            )));
                        }
                        let Some(file_data) = file_map.get(&file.fs_id) else {
                            // `EMPTY_SHA1` (a zero-byte file) is synthesised by the batch
                            // reader, so this is a real hole in the upload: 446 and
                            // re-send, exactly as before.
                            tracing::warn!(
                                "sync: upload for {repo_id} references a missing file object at \
                                 {} ({})",
                                file.path,
                                file.fs_id
                            );
                            return Err(AppError::BlockMissing);
                        };
                        // The dirent is what clients display and the old accounting
                        // charged; it has to describe the very object it points at.
                        if file.declared_size != file_data.size {
                            return Err(AppError::BadRequest(format!(
                                "file {} declares {} bytes but its file object says {}",
                                file.path, file.declared_size, file_data.size
                            )));
                        }
                        let mut stored: i128 = 0;
                        let mut has_missing_block = false;
                        for block_id in &file_data.block_ids {
                            match block_sizes.get(block_id.as_str()) {
                                Some(size) => stored += i128::from(*size),
                                None => {
                                    has_missing_block = true;
                                    break;
                                }
                            }
                        }
                        if has_missing_block {
                            // Keep the 446 contract: a re-send fixes a hole in an upload,
                            // while a size mismatch is the client's permanent error.
                            debug_assert!(
                                file_data
                                    .block_ids
                                    .iter()
                                    .any(|id| missing_ids.contains(id.as_str()))
                            );
                            missing.push(file.path.clone());
                            continue;
                        }
                        if !declared_size_matches_blocks(
                            file_data.size,
                            stored,
                            file_data.block_ids.len(),
                            encrypted,
                        ) {
                            return Err(AppError::BadRequest(format!(
                                "file {} declares {} bytes but its {} blocks hold {}",
                                file.path,
                                file_data.size,
                                file_data.block_ids.len(),
                                stored
                            )));
                        }
                        // Charge the validated object size, never the dirent's claim.
                        *size_delta = size_delta.saturating_add(file_data.size);
                        if let Some(base_size) = file.base_size {
                            *size_delta = size_delta.saturating_sub(base_size);
                        }
                    }
                }

                frontier = next;
            }
        } else {
            self.full_check_blocks(repo_id, new_root_id, encrypted, missing, size_delta)
                .await?;
        }

        Ok(())
    }

    /// Validate every object of a tree that has no base to diff against: the first
    /// upload of a library walks the whole new tree.
    ///
    /// File entries get the same size invariant as [`SyncService::check_commit_blocks`]:
    /// the dirent size must match the file object, and the object's declared size must
    /// account for its blocks, with `encrypted` selecting the padding bound.
    async fn full_check_blocks(
        &self,
        repo_id: &str,
        root_id: &str,
        encrypted: bool,
        missing: &mut Vec<String>,
        size_total: &mut i64,
    ) -> Result<(), AppError> {
        struct Frame {
            fs_id: String,
            path: String,
            /// `dirent.size` from the parent folder; `None` for the commit root,
            /// which no dirent describes.
            declared_size: Option<i64>,
            /// Whether the parent dirent says this entry is a regular file. Only such
            /// entries carry a size that can be compared with a file object.
            is_file: bool,
        }

        // Level frontier: each level fetches all its fs_objects in one batched IN.
        let mut frontier: Vec<Frame> = vec![Frame {
            fs_id: root_id.to_string(),
            path: String::new(),
            declared_size: None,
            is_file: false,
        }];

        let mut guard = crate::fs::core::traversal::TreeGuard::new();
        while !frontier.is_empty() {
            guard.enter_level()?;
            guard.visit(frontier.len())?;
            let ids: Vec<String> = frontier
                .iter()
                .map(|f| f.fs_id.clone())
                .filter(|id| id != EMPTY_SHA1)
                .collect();
            let objects = self
                .repos
                .fs_object
                .find_by_repo_and_fs_ids(repo_id, &ids)
                .await?;
            let obj_map: HashMap<String, infra::entity::fs_object::Model> =
                objects.into_iter().map(|o| (o.fs_id.clone(), o)).collect();
            let mut next: Vec<Frame> = Vec::new();
            // Files at this level, each with its declared size and block ids. Their
            // block existence is checked in one deduplicated batch after the level has
            // been walked: the per-file loop below would otherwise wait on one batch of
            // 16 stats per file, which is a round trip per file on a cold block cache.
            let mut level_files: Vec<(String, i64, Vec<String>)> = Vec::new();

            for frame in &frontier {
                let Some(obj) = obj_map.get(&frame.fs_id) else {
                    // `EMPTY_SHA1` frames never reach the map: they are the empty-dir /
                    // zero-byte-file sentinel, not objects. Anything else the tree
                    // references must exist (no base here), so a hole is rejected with
                    // 446 and the client re-sends.
                    if frame.fs_id != EMPTY_SHA1 {
                        tracing::warn!(
                            "sync: first upload for {repo_id} references a missing object at {} \
                             ({})",
                            frame.path,
                            frame.fs_id
                        );
                        return Err(AppError::BlockMissing);
                    }
                    // The sentinel stands for a zero-byte file (or an empty directory):
                    // a file entry claiming bytes for it would never be backed by a block.
                    if frame.is_file && frame.declared_size != Some(0) {
                        return Err(AppError::BadRequest(format!(
                            "file {} is the empty sentinel but declares {} bytes",
                            frame.path,
                            frame.declared_size.unwrap_or_default()
                        )));
                    }
                    continue;
                };
                if obj.obj_type == 1 {
                    let file_data: FsFileData = serde_json::from_str(&obj.data)
                        .map_err(|e| AppError::Internal(format!("invalid file object: {e}")))?;
                    // A regular-file entry's dirent and object must agree. The root is
                    // validated as a directory object before this walk, so it has none.
                    if frame.is_file
                        && let Some(declared) = frame.declared_size
                    {
                        if declared < 0 {
                            return Err(AppError::BadRequest(format!(
                                "file {} declares a negative size ({declared})",
                                frame.path
                            )));
                        }
                        if declared != file_data.size {
                            return Err(AppError::BadRequest(format!(
                                "file {} declares {declared} bytes but its file object says {}",
                                frame.path, file_data.size
                            )));
                        }
                    }
                    *size_total = size_total.saturating_add(file_data.size);
                    level_files.push((frame.path.clone(), file_data.size, file_data.block_ids));
                } else if obj.obj_type == 3 {
                    let dir_data: FsDirData = serde_json::from_str(&obj.data)
                        .map_err(|e| AppError::Internal(format!("invalid dir object: {e}")))?;
                    for entry in &dir_data.dirents {
                        let child_path = if frame.path.is_empty() {
                            entry.name.clone()
                        } else {
                            format!("{}/{}", frame.path, entry.name)
                        };
                        next.push(Frame {
                            fs_id: entry.id.clone(),
                            path: child_path,
                            declared_size: Some(entry.size),
                            is_file: entry.mode & infra::serialization::S_IFDIR == 0,
                        });
                    }
                }
            }

            if !level_files.is_empty() {
                // Deduplicate across the level: a block shared by many files is stat'ed once.
                let mut unique: Vec<String> = Vec::new();
                let mut seen: HashSet<&str> = HashSet::new();
                for (_, _, block_ids) in &level_files {
                    for block_id in block_ids {
                        if seen.insert(block_id.as_str()) {
                            unique.push(block_id.clone());
                        }
                    }
                }

                // A failed stat is a missing block (446, as the old presence check
                // reported); an answer is the logical length the size invariant needs.
                const BLOCK_CHECK_BATCH: usize = 16;
                let mut block_sizes: HashMap<&str, i64> = HashMap::with_capacity(unique.len());
                for chunk in unique.chunks(BLOCK_CHECK_BATCH) {
                    let futures: Vec<_> = chunk
                        .iter()
                        .map(|block_id| {
                            let store = self.block_store.clone();
                            async move { store.block_size(repo_id, block_id).await }
                        })
                        .collect();
                    let results = futures::future::join_all(futures).await;
                    for (block_id, result) in chunk.iter().zip(results) {
                        if let Ok(size) = result {
                            block_sizes.insert(block_id.as_str(), size);
                        }
                    }
                }

                for (path, declared_size, block_ids) in &level_files {
                    let mut stored: i128 = 0;
                    let mut has_missing_block = false;
                    for block_id in block_ids {
                        match block_sizes.get(block_id.as_str()) {
                            Some(size) => stored += i128::from(*size),
                            None => {
                                has_missing_block = true;
                                break;
                            }
                        }
                    }
                    if has_missing_block {
                        missing.push(path.clone());
                        continue;
                    }
                    if !declared_size_matches_blocks(
                        *declared_size,
                        stored,
                        block_ids.len(),
                        encrypted,
                    ) {
                        return Err(AppError::BadRequest(format!(
                            "file {path} declares {declared_size} bytes but its {} blocks hold \
                             {stored}",
                            block_ids.len()
                        )));
                    }
                }
            }

            frontier = next;
        }
        Ok(())
    }

    /// Perform the branch update (CAS retry loop). Returns `true` if the commit
    /// was already the current HEAD (no-op).
    pub async fn update_branch(
        &self,
        repo_id: &str,
        new_head: &str,
        user_id: i32,
        commit_desc: &str,
        default_quota: u64,
    ) -> Result<bool, AppError> {
        use crate::fs::core::tree_diff;
        use infra::events;

        upload_activity::touch(repo_id);

        const EXCLUDED_ACTIVITY_PREFIXES: &[&str] =
            &["/_Internal", "/images/sdoc", "/images/auto-upload"];
        // Retries after the first attempt, i.e. up to four attempts, matching
        // upstream's `MAX_RETRY_COUNT` in `fast_forward_or_merge()`.
        const MAX_BRANCH_RETRY: u32 = 3;

        let new_commit = self
            .find_commit(repo_id, new_head)
            .await?
            .ok_or_else(|| AppError::Internal("commit not found".into()))?;

        // Root validation must happen here, not at `PUT /commit/{id}`: seaf-daemon
        // uploads the commit object *before* the FS objects it references
        // (daemon/http-tx-mgr.c: send_commit_object → recv-fs → blocks →
        // update_branch), so rejecting a dangling root at commit-write time would
        // break every official client. By now a dangling root is corruption or an
        // attack: 446 when missing, 400 on a wrong type.
        if new_commit.root_id != EMPTY_SHA1 {
            match self
                .repos
                .fs_object
                .find_by_repo_and_fs_id(repo_id, &new_commit.root_id)
                .await?
            {
                Some(obj) if obj.obj_type == SEAF_METADATA_TYPE_DIR as i8 => {}
                Some(_) => {
                    return Err(AppError::BadRequest(
                        "commit root is not a directory object".into(),
                    ));
                }
                None => return Err(AppError::BlockMissing),
            }
        }

        let base_root_id: Option<String> = if let Some(ref parent_id) = new_commit.parent_id
            && parent_id != EMPTY_SHA1
        {
            self.find_commit(repo_id, parent_id)
                .await?
                .map(|c| c.root_id)
        } else {
            None
        };

        // Client-side-encrypted libraries store PKCS7 ciphertext blocks, so the size
        // invariant below needs to know which rule applies. The `repo_model` in the CAS
        // loop below is fetched per attempt for its HEAD; this read is not a reuse of it.
        let encrypted = self
            .find_repo(repo_id)
            .await?
            .ok_or_else(|| AppError::Internal("repo not found".into()))?
            .encrypted
            != 0;

        let mut missing = Vec::new();
        let mut size_delta: i64 = 0;
        let mut referenced_blocks = std::collections::HashSet::new();
        self.check_commit_blocks(
            repo_id,
            &new_commit.root_id,
            base_root_id.as_deref(),
            encrypted,
            &mut missing,
            &mut size_delta,
            &mut referenced_blocks,
        )
        .await?;
        if !missing.is_empty() {
            return Err(AppError::BlockMissing);
        }

        // Parent existence is known from the `find_commit` above: a real parent
        // yields a `base_root_id`, the sentinel yields `None`.
        if let Some(parent_id) = new_commit.parent_id.as_deref()
            && parent_id != EMPTY_SHA1
            && base_root_id.is_none()
        {
            return Err(AppError::BadRequest("parent commit not found".into()));
        }

        let owner = self.repos.repo_owner_id(repo_id).await?;
        let scope = self.repos.lock_quota(owner).await;
        let mut attempt: u32 = 0;

        loop {
            attempt += 1;

            // Fetch the repo once per CAS attempt: the HEAD value gates the swap
            // and is reused by the merge and by the activity logging below.
            let repo_model = self
                .find_repo(repo_id)
                .await?
                .ok_or_else(|| AppError::Internal("repo not found".into()))?;
            // A stored `EMPTY_SHA1` means "no HEAD": `head_commit_id` stays NULL
            // until the first upload, while `get_head_commit` reports the sentinel.
            let current_head = repo_model
                .head_commit_id
                .clone()
                .filter(|head| head != EMPTY_SHA1);
            let repo_name = repo_model.name.clone();

            if current_head.as_deref() == Some(new_head) {
                // The branch already points here: a retried upload, not a conflict.
                events::publish_repo_update(repo_id, new_head.to_string());
                return Ok(true);
            }

            // Re-check on every CAS attempt: a lock acquired between attempts must
            // still reject the commit. The diff is against this commit's own parent,
            // so only the paths the device changes are considered — an unrelated or
            // stale lock cannot freeze the rest of the library.
            crate::fs::core::check_commit_file_locks(
                &self.repos,
                repo_id,
                base_root_id.as_deref(),
                &new_commit.root_id,
                user_id,
            )
            .await?;

            // Upstream compares the uploaded commit's *parent* with HEAD
            // (`base->commit_id` vs `current_head->commit_id`). A library without a
            // HEAD has no base upstream can reach (it creates a "Created library"
            // commit), but nanofile's first upload carries the `EMPTY_SHA1` parent
            // and must be accepted as a fast-forward.
            let parent_matches_head = matches!(
                (&new_commit.parent_id, &current_head),
                (Some(parent), Some(head)) if parent == head
            );

            // A merge is an upload whose parent was no longer HEAD: the server,
            // not the device, produced the tree (see `merge_branch`).
            let is_merge = current_head.is_some() && !parent_matches_head;

            let mut pending_commit = None;
            let (
                target_head,
                target_root,
                diff_base_root,
                delta,
                merge_kept_deleted,
                attempt_blocks,
                target_updated_at,
            ) = if !is_merge {
                (
                    new_head.to_string(),
                    new_commit.root_id.clone(),
                    base_root_id.clone(),
                    size_delta,
                    false,
                    referenced_blocks.clone(),
                    new_commit.ctime,
                )
            } else {
                let merge = self
                    .merge_branch(
                        repo_id,
                        &repo_model,
                        &new_commit,
                        current_head.as_deref(),
                        base_root_id.as_deref(),
                    )
                    .await?;
                pending_commit = merge.pending_commit;
                (
                    merge.commit_id,
                    merge.merged_root,
                    Some(merge.head_root),
                    merge.delta,
                    merge.kept_deleted,
                    merge.referenced_blocks,
                    merge.ctime,
                )
            };

            // The library's modification time is the new head commit's `ctime`, matching
            // upstream's `on_branch_updated()` → `seaf_repo_manager_update_repo_info()`.

            if delta > 0 {
                self.repos
                    .check_repo_quota_locked(&scope, repo_id, delta, default_quota)
                    .await?;
            }

            // A server-computed merge commit does not exist yet: insert it and move
            // HEAD in one transaction, so a lost CAS rolls the insert back instead
            // of leaving an unreferenced row (the fast-forward commit already exists,
            // it only needs the HEAD swap).
            let advanced = match pending_commit {
                Some(commit) => {
                    self.repos
                        .head_commit
                        .insert_and_advance(
                            commit,
                            repo_id,
                            current_head.as_deref(),
                            target_updated_at,
                            delta,
                        )
                        .await?
                }
                None => {
                    self.repos
                        .repo
                        .advance_head_and_size(
                            repo_id,
                            current_head.as_deref(),
                            &target_head,
                            target_updated_at,
                            delta,
                        )
                        .await?
                }
            };
            if !advanced {
                // Another writer advanced HEAD between the read above and the swap
                // (a merge can lose a second race too): re-read and, for a merge,
                // re-merge — upstream's `goto retry`. Its only 409 is a GC conflict.
                if attempt > MAX_BRANCH_RETRY {
                    return Err(AppError::Internal(format!(
                        "repository {repo_id} HEAD was updated concurrently more than \
                         {MAX_BRANCH_RETRY} times"
                    )));
                }
                // Upstream: `g_random_int_range(1, 11) * 100` ms.
                let delay_ms = rand::rng().random_range(1..=10) * 100;
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                continue;
            }

            // The blocks the new tree references are now committed; release only
            // those reservations. Blocks uploaded but never referenced stay until
            // the TTL reaper, so a failed/abandoned sync still bounds its writes.
            let blocks: Vec<String> = attempt_blocks.iter().cloned().collect();
            crate::service::fs::quota::release_blocks(&self.repos, repo_id, &blocks).await;
            // Those blocks are referenced by the new head now; drop their restart
            // guard. A failure leaves rows that the expiry sweep clears after
            // re-checking references, so it must not fail the commit.
            if let Err(e) = self.repos.pending_block.forget(repo_id, &blocks).await {
                tracing::warn!(
                    repo_id,
                    "could not clear pending-block rows after a commit: {e}"
                );
            }
            self.repos.invalidate_quota(owner);
            drop(scope);

            // A delete or rename leaves its lock row pointing at a path that no
            // longer exists; drop those rows so they cannot block a later file at
            // the same path. Best effort: the commit itself succeeded.
            if let Err(e) =
                crate::fs::core::prune_stale_file_locks(&self.repos, self.db.as_ref(), repo_id)
                    .await
            {
                tracing::warn!("failed to prune stale file locks for {repo_id}: {e}");
            }

            // Activity logging and reindexing describe what *this* commit introduced:
            // for a fast-forward the client's diff against its own base, for a merge
            // the merged tree against the HEAD, so the head side is not re-reported.
            let changes = match tree_diff::diff_trees(
                &self.repos,
                repo_id,
                diff_base_root.as_deref(),
                &target_root,
            )
            .await
            {
                Ok(changes) => changes,
                Err(e) => {
                    // The commit is already durable (the branch was advanced above),
                    // so failing the request now would make the client retry a change
                    // that landed. Record the incomplete post-processing loudly: its
                    // activity log and reindex are what is missing, and the startup
                    // backfill is the repair path.
                    tracing::error!(
                        repo_id,
                        head = %new_head,
                        "commit landed but its tree diff failed; activity and reindex for this commit may be incomplete: {e}"
                    );
                    Vec::new()
                }
            };

            let is_reverted =
                commit_desc.starts_with("Reverted") || commit_desc.starts_with("Recovered");

            // A merge that kept a path one side had deleted (`kept_deleted`) puts back
            // paths the merged-with HEAD no longer had; those rows must not read as a
            // device saving a file there. They are the deletes of `diff(base, head)`.
            let kept_paths: Vec<(String, bool)> = if is_merge && merge_kept_deleted {
                match (base_root_id.as_deref(), diff_base_root.as_deref()) {
                    (Some(base), Some(head)) => {
                        match tree_diff::diff_trees(&self.repos, repo_id, Some(base), head).await {
                            Ok(changes) => changes
                                .into_iter()
                                .filter(|c| c.op_type == "delete")
                                .map(|c| (c.path, c.obj_type == "dir"))
                                .collect(),
                            Err(e) => {
                                tracing::warn!(
                                    repo_id,
                                    "could not diff the kept-deleted paths of a merge: {e}"
                                );
                                Vec::new()
                            }
                        }
                    }
                    _ => Vec::new(),
                }
            } else {
                Vec::new()
            };
            let merge_kept_path = |path: &str| {
                kept_paths.iter().any(|(p, is_dir)| {
                    if path == p {
                        true
                    } else {
                        // A kept directory stands for every path under it.
                        *is_dir
                            && path
                                .strip_prefix(p)
                                .is_some_and(|rest| rest.starts_with('/'))
                    }
                })
            };

            // Collect activity items up-front so the batch write below runs one
            // repo lookup plus one query per (op_type, obj_type) group.
            let items: Vec<crate::repository::activity_log::ActivityItem> = changes
                .iter()
                .filter_map(|c| {
                    let mut op = c.op_type;
                    if is_reverted && (op == "create" || op == "edit") {
                        op = "recover";
                    }

                    // diff_trees keeps the old-path delete of a rename/move (the
                    // indexer needs it) but marks it superseded. seafevents reports a
                    // rename as one record, so skip it — before the prefix filter, so an
                    // excluded path cannot leave the delete behind without its rename.
                    if c.superseded {
                        return None;
                    }

                    if EXCLUDED_ACTIVITY_PREFIXES
                        .iter()
                        .any(|p| c.path.starts_with(p))
                    {
                        return None;
                    }

                    Some(crate::repository::activity_log::ActivityItem {
                        op_type: op,
                        obj_type: c.obj_type,
                        path: c.path.clone(),
                        old_path: c.old_path.clone(),
                        size: Some(c.size),
                        obj_id: Some(c.obj_id.clone()),
                        merged: is_merge,
                        merge_kept: is_merge && merge_kept_path(&c.path),
                    })
                })
                .collect();

            if !items.is_empty() {
                crate::repository::activity_log::log_activity_batch(
                    self.db.as_ref(),
                    repo_id,
                    &target_head,
                    &repo_name,
                    user_id,
                    items,
                )
                .await;
            }

            // Reading a changed file's content is the index job's business, so new
            // paths go out as one scheduled batch. Deletes stay here: they are cheap
            // and leaving a deleted path searchable is the worse failure. The batch
            // is scheduled outside the indexer check: the scheduler owns both
            // switches, and a deployment with the full-text index off still scans
            // its images for people tags.
            let targets: Vec<crate::service::index::IndexTarget> = changes
                .iter()
                .filter(|change| change.obj_type == "file")
                .filter(|change| {
                    matches!(
                        change.op_type,
                        "create" | "edit" | "recover" | "rename" | "move"
                    )
                })
                .map(|change| {
                    crate::service::index::IndexTarget::new(
                        change.path.clone(),
                        Some(change.obj_id.clone()),
                    )
                })
                .collect();
            if let Some(indexer) = self.indexer.as_ref() {
                for change in &changes {
                    if change.obj_type != "file" || change.op_type != "delete" {
                        continue;
                    }
                    if let Err(e) = indexer.delete_file_async(repo_id, &change.path).await {
                        tracing::warn!("sync delete index {}: {e}", change.path);
                    }
                }
            }
            self.scheduler
                .schedule(
                    repo_id,
                    targets,
                    "sync",
                    crate::service::index::IndexMode::Explicit,
                )
                .await;

            // A directory whose path changed stands for every file under it, and
            // `diff_trees` reports it once (its contents are byte-identical), so the
            // subtree has to be scheduled explicitly.
            for change in &changes {
                if change.obj_type != "dir" {
                    continue;
                }
                let (old_path, new_path) = match (change.op_type, change.old_path.as_deref()) {
                    ("rename" | "move", Some(old_path)) => {
                        (Some(old_path), Some(change.path.as_str()))
                    }
                    ("delete", _) => (Some(change.path.as_str()), None),
                    // A newly created directory has no old tree; walk the new
                    // subtree so the directory document (and anything a client
                    // created with it) exists.
                    ("create", _) => (None, Some(change.path.as_str())),
                    _ => continue,
                };
                // A delete resolves against the old tree; a rename reads the old
                // subtree for cleanup and the new one to index.
                if let Err(e) = crate::service::fs::index_sync::reindex_dir_change(
                    &self.repos,
                    self.indexer.as_ref(),
                    &self.scheduler,
                    repo_id,
                    old_path,
                    new_path,
                    diff_base_root.as_deref(),
                    target_root.as_str(),
                )
                .await
                {
                    tracing::warn!("sync dir index update: {e}");
                }
            }

            events::publish_repo_update(repo_id, target_head);
            return Ok(false);
        }
    }
}

/// One entry of `GET /seafhttp/accessible-repos`.
///
/// This is seafile-server's `share.SharedRepo` JSON (`fileserver/share/share.go`),
/// not the REST repo shape: SeaDrive's daemon parses the response with the same
/// `parse_repo_list()` it uses for `/api2/repos/`, and rejects the whole list when
/// a member is missing or malformed. `type` is `repo` for the owner, `srepo` for
/// a library shared to the caller and `grepo` for one published to every account
/// (`owner` is then `"Organization"`); `head_commit_id` is the all-zero sentinel
/// for a library that has no commit yet.
#[derive(serde::Serialize)]
pub struct AccessibleRepo {
    pub version: i32,
    pub id: String,
    pub head_commit_id: String,
    pub name: String,
    pub mtime: i64,
    pub permission: String,
    #[serde(rename = "type")]
    pub type_: String,
    pub owner: String,
}

pub struct FolderPermResult {
    pub valid: bool,
    pub permission: String,
}
