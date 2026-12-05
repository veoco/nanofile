use sea_orm::DatabaseConnection;
use serde::Serialize;
use std::collections::{HashMap, HashSet};

use crate::AccessTokenManager;
use crate::domain::device::PeerStamp;
use crate::repository::Repositories;
use crate::repository::activity_log;
use crate::service::auth::token::{ensure_sync_token_for, ensure_sync_tokens_for_repos};
use base::common::EMPTY_SHA1;
use base::error::AppError;
use infra::common::util::{format_size, timestamp_rfc3339};
use infra::entity::{repo, user};

use crate::domain::repo_visibility::RepoVisibility;

/// A headless library's `head_commit_id` on the wire.
///
/// Upstream libraries always have a "Created library" commit, so clients treat
/// `head_commit_id` as a mandatory 40-hex object id. nanofile keeps a library
/// headless until its first upload; the sync protocol already reports that state
/// as [`EMPTY_SHA1`] (`GET /seafhttp/repo/{id}/commit/HEAD`), so the repo metadata
/// reports the same sentinel. SeaDrive's `parse_repo_list()` rejects the **whole**
/// list when an entry's id is missing or not a 40-hex object id ("Invalid repo
/// list response: invalid head_commit_id").
fn serialize_head_commit_id<S>(value: &Option<String>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(value.as_deref().unwrap_or(EMPTY_SHA1))
}

#[derive(Serialize)]
pub struct RepoInfo {
    pub id: String,
    pub name: String,
    pub desc: String,
    #[serde(rename = "owner")]
    pub owner: String,
    pub owner_name: String,
    /// nanofile does not model group-owned repos; always null.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groupid: Option<i32>,
    /// Set only on a `grepo` entry (`public` libraries): the account the library
    /// belongs to. The desktop client reads a grepo's `owner` as the group name,
    /// so the actual account travels here; it is the value the client shows as
    /// "shared by" and uses when leaving a share.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_from_name: Option<String>,
    pub encrypted: bool,
    #[serde(rename = "enc_version", skip_serializing_if = "Option::is_none")]
    pub enc_version: Option<i32>,
    pub size: i64,
    pub mtime: i64,
    #[serde(rename = "permission")]
    pub permission: String,
    #[serde(serialize_with = "serialize_head_commit_id")]
    pub head_commit_id: Option<String>,
    /// Library format version under seahub's list key. SeaDrive's repo-list
    /// parser requires it (`Invalid repo list response: no version.`) and skips
    /// entries whose value is 0.
    pub version: i32,
    #[serde(rename = "type")]
    pub type_: String,
    #[serde(rename = "virtual")]
    pub virtual_: bool,
    pub root: Option<String>,
    pub salt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub magic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub random_key: Option<String>,
    /// `pwd_hash` verifier of a Seafile 11+ library. Present only when the
    /// library uses one, in which case `magic` is **absent**.
    ///
    /// These three are a superset of seahub's `GET /api2/repos/{id}/`, but required
    /// here: `POST /api2/repos/` answers with this shape and the desktop client
    /// parses it with `RepoDownloadInfo::fromDict()` before feeding `pwd_hash*` into
    /// `cloneRepo()`, which fails with "Bad magic" without the algorithm.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pwd_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pwd_hash_algo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pwd_hash_params: Option<String>,
    /// The same value as `version`, under the key the download-info / create
    /// responses use (`repo_download_info()` in seahub, `RepoDownloadInfo` in
    /// the desktop client). The library list needs both spellings: seahub uses
    /// `version` there, while the desktop client's clone path reads
    /// `repo_version` from the create response.
    pub repo_version: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lib_need_decrypt: Option<bool>,
    #[serde(rename = "repo_id", skip_serializing_if = "Option::is_none")]
    pub repo_id_dup: Option<String>,
    #[serde(rename = "repo_name", skip_serializing_if = "Option::is_none")]
    pub repo_name_dup: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

#[derive(Serialize)]
pub struct DownloadInfoResponse {
    pub repo_id: String,
    pub repo_name: String,
    pub token: String,
    pub email: String,
    pub relay_id: Option<String>,
    pub relay_addr: Option<String>,
    pub relay_port: Option<String>,
    pub enc_version: i32,
    /// seahub's `repo_download_info()` sends `1` for an encrypted library and the
    /// **empty string** otherwise, and the desktop client reads it with
    /// `QVariant::toInt()`: a JSON string `"true"` would read back as `0` and look
    /// unencrypted at clone time.
    pub encrypted: serde_json::Value,
    pub magic: Option<String>,
    pub random_key: Option<String>,
    pub repo_version: i32,
    pub salt: Option<String>,
    /// `pwd_hash` verifier triple (see [`RepoInfo`]). seahub returns these even when
    /// empty; the desktop client copies the non-empty ones into `more_info`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pwd_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pwd_hash_algo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pwd_hash_params: Option<String>,
    pub permission: String,
}

#[derive(Serialize)]
pub struct V21RepoListResponse {
    pub repos: Vec<V21RepoInfo>,
}

#[derive(Serialize)]
pub struct V21RepoInfo {
    pub repo_id: String,
    pub repo_name: String,
    pub repo_desc: String,
    pub permission: String,
    pub encrypted: bool,
    #[serde(rename = "type")]
    pub type_: String,
    pub size: i64,
    pub last_modified: String,
    pub mtime: i64,
    pub owner_email: String,
    pub owner_name: String,
    pub owner_contact_email: String,
    /// Per-library salt for `enc_version >= 3` libraries, matching the v2.1 list.
    /// Android stores it in `RepoModel.salt` for local decryption.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub salt: Option<String>,
    /// nanofile does not model group-owned repos; always null.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_name: Option<String>,
}

pub struct RepoService;

/// Encryption flags of one library, for protocol adapters that gate a path on them.
#[derive(Debug, Clone, Copy)]
pub struct RepoEncryption {
    pub encrypted: bool,
    /// Raw stored format version, echoed as sent (unencrypted libraries keep their
    /// column value, which is what the block-list endpoint has always reported).
    pub enc_version: i32,
}

/// The stored verifier a library-password check compares a client's `magic` against.
#[derive(Debug, Clone)]
pub struct RepoPasswordMaterial {
    pub encrypted: bool,
    /// Stored `magic`; `None` for a library that has none (`pwd_hash` libraries).
    pub magic: Option<String>,
}

/// The `pwd_hash` verifier triple of a Seafile 11+ encrypted library, mirroring
/// seafile-server's `RepoCryptInfo` (`server/repo-mgr.c`).
///
/// All three travel together: the algorithm tells a client which KDF to run and the
/// parameters what to run it with. `params = None` means the algorithm's defaults
/// (upstream stores SQL NULL and the commit then omits the key).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PwdHash {
    pub hash: Option<String>,
    pub algo: Option<String>,
    pub params: Option<String>,
}

impl PwdHash {
    pub fn from_request(
        hash: Option<String>,
        algo: Option<String>,
        params: Option<String>,
    ) -> Self {
        Self { hash, algo, params }
    }

    /// Treat blank fields as absent and drop a triple that has no algorithm.
    pub fn normalized(self) -> Self {
        fn clean(v: Option<String>) -> Option<String> {
            v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
        }
        let mut out = Self {
            hash: clean(self.hash),
            algo: clean(self.algo),
            params: clean(self.params),
        };
        if out.algo.is_none() {
            // Mirrors `repo_crypt_info_new` + `create_repo_common`: nothing is
            // read from `crypt_info` unless `pwd_hash_algo` is set, so a lone
            // `pwd_hash` is ignored rather than stored as an unusable verifier.
            out.hash = None;
            out.params = None;
        }
        out
    }

    /// Whether the request carries a usable verifier triple: upstream gates *every*
    /// `pwd_hash` field on the algorithm (`if (crypt_info && crypt_info->pwd_hash_algo)`),
    /// so a lone `pwd_hash` is not a verifier at all.
    pub fn is_present(&self) -> bool {
        self.algo.is_some()
    }

    pub fn to_columns(&self) -> (Option<String>, Option<String>, Option<String>) {
        (self.hash.clone(), self.algo.clone(), self.params.clone())
    }

    /// seafile-server's `create_repo_common()` validation for the triple: an
    /// algorithm outside `{pbkdf2_sha256, argon2id}` is rejected ("Unsupported
    /// encryption algothrims"), the hash must be 64 ASCII hex characters ("Bad
    /// pwd_hash") — a non-hex string can never equal `hex(derived_key)` — and the
    /// parameters are parsed and bounded by the creation policy
    /// [`infra::crypto::pwd_hash::validate_policy_params`]: a client-chosen KDF
    /// cost is replayed on every later check, so creation must not accept one that
    /// can stall the server.
    pub fn validate(&self) -> Result<(), AppError> {
        let algo = self
            .algo
            .as_deref()
            .ok_or_else(|| AppError::BadRequest("pwd_hash_algo required with pwd_hash".into()))?;
        if !infra::crypto::pwd_hash::is_supported_algo(algo) {
            return Err(AppError::BadRequest(format!(
                "unsupported pwd_hash algorithm '{algo}'; use '{}' or '{}'",
                infra::crypto::pwd_hash::ALGO_PBKDF2_SHA256,
                infra::crypto::pwd_hash::ALGO_ARGON2ID,
            )));
        }
        match self.hash.as_deref() {
            Some(h) if h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()) => {}
            _ => {
                return Err(AppError::BadRequest(
                    "pwd_hash must be 64 hex characters".into(),
                ));
            }
        }
        infra::crypto::pwd_hash::validate_policy_params(algo, self.params.as_deref())
            .map_err(AppError::BadRequest)?;
        Ok(())
    }
}

/// The server-side encrypted-library policy, i.e. seahub's
/// `ENCRYPTED_LIBRARY_VERSION` / `ENCRYPTED_LIBRARY_PWD_HASH_ALGO` /
/// `ENCRYPTED_LIBRARY_PWD_HASH_PARAMS`. Used when a client asks for an encrypted
/// library with only a password (Android, the web UI): the *server* generates it.
#[derive(Debug, Clone)]
pub struct EncryptedLibraryPolicy {
    pub enc_version: i32,
    /// `None` keeps the legacy `magic` flow, upstream's default (`ALGO = ""`).
    pub pwd_hash_algo: Option<String>,
    pub pwd_hash_params: Option<String>,
}

impl EncryptedLibraryPolicy {
    /// Read the policy from config, treating empty strings as "unset".
    pub fn from_config(config: &infra::config::ServerConfig) -> Self {
        fn clean(v: &Option<String>) -> Option<String> {
            v.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        }
        Self {
            enc_version: config.encrypted_library_version,
            pwd_hash_algo: clean(&config.encrypted_library_pwd_hash_algo),
            pwd_hash_params: clean(&config.encrypted_library_pwd_hash_params),
        }
    }
}

/// The encryption block of a library, as every read path needs it.
///
/// Centralises the "a `pwd_hash` library has no `magic`" rule: upstream writes
/// `magic` only when `!commit->pwd_hash`, and a client that saw both would verify
/// the password against a `magic` the server never stored.
#[derive(Debug, Clone, Default)]
pub struct RepoCrypto {
    pub encrypted: bool,
    pub enc_version: Option<i32>,
    pub magic: Option<String>,
    pub key: Option<String>,
    pub salt: Option<String>,
    pub pwd_hash: Option<String>,
    pub pwd_hash_algo: Option<String>,
    pub pwd_hash_params: Option<String>,
}

impl RepoCrypto {
    pub fn from_model(r: &repo::Model) -> Self {
        let encrypted = r.encrypted != 0;
        if !encrypted {
            return Self::default();
        }
        let pwd_hash = r.pwd_hash.clone();
        Self {
            encrypted: true,
            enc_version: Some(r.enc_version as i32),
            // Suppressed for a `pwd_hash` library: upstream never emits `magic`
            // alongside `pwd_hash`, and `commit_from_json_object()` substitutes
            // `magic = pwd_hash` when the field is missing.
            magic: if pwd_hash.is_some() {
                None
            } else {
                r.magic.clone()
            },
            key: r.random_key.clone(),
            salt: if r.enc_version >= 3 && !r.salt.is_empty() {
                Some(r.salt.clone())
            } else {
                None
            },
            pwd_hash,
            pwd_hash_algo: r.pwd_hash_algo.clone(),
            pwd_hash_params: r.pwd_hash_params.clone(),
        }
    }
}

/// One library the caller can access, with the caller-specific permission and
/// owner identity resolved once. `visibility` is the administrator-managed scope
/// stored on the repository; the serializer uses it to decide whether a
/// non-owner sees a personal share (`srepo`) or a published library (`grepo`).
pub(crate) struct RepoAccess {
    pub repo: repo::Model,
    pub permission: String,
    pub visibility: String,
    pub owner_email: String,
    pub owner_name: String,
}

/// Build the `RepoInfo` wire shape from a resolved access row.
///
/// `user_id` decides `type`: `repo` for the owner, `srepo` for an explicitly
/// shared library, `grepo` for a `public` library (the same type the official
/// server uses for an "all users" library, which the desktop client renders in
/// its "Shared with all" category). Encryption fields are echoed from the stored
/// row, so a library read here cannot disagree with a later `get`. The per-caller
/// extras (`token`, `email`, duplicated ids) stay empty: only endpoints that hand
/// the caller a credential of its own fill them (`create_repo`).
fn build_repo_info_from_access(a: &RepoAccess, user_id: i32, root: Option<String>) -> RepoInfo {
    let r = &a.repo;
    let encrypted = r.encrypted != 0;
    let crypto = RepoCrypto::from_model(r);
    let is_owner = r.owner_id == user_id;
    let is_public = a.visibility == RepoVisibility::Public.as_str();
    let type_ = if is_owner {
        "repo"
    } else if is_public {
        "grepo"
    } else {
        "srepo"
    };
    // A public library has no group; the desktop client reads `owner` as the
    // group name and `groupid` as the group id, and its "Shared with all"
    // category is exactly "grepo with group_id 0". Upstream labels that owner
    // "Organization", so the client renders the same shape as on a real seafile.
    let (owner, owner_name, share_from, share_from_name) = if is_public && !is_owner {
        (
            "Organization".to_string(),
            "Organization".to_string(),
            Some(a.owner_email.clone()),
            Some(a.owner_name.clone()),
        )
    } else {
        (a.owner_email.clone(), a.owner_name.clone(), None, None)
    };
    RepoInfo {
        id: r.id.clone(),
        name: r.name.clone(),
        desc: r.description.clone(),
        owner,
        owner_name,
        groupid: None,
        share_from,
        share_from_name,
        encrypted,
        enc_version: if encrypted {
            Some(r.enc_version as i32)
        } else {
            None
        },
        size: r.size,
        mtime: r.updated_at,
        permission: a.permission.clone(),
        head_commit_id: r.head_commit_id.clone(),
        type_: type_.to_string(),
        virtual_: false,
        root,
        salt: if encrypted && r.enc_version >= 3 {
            Some(r.salt.clone())
        } else {
            None
        },
        magic: crypto.magic.clone(),
        random_key: crypto.key.clone(),
        pwd_hash: crypto.pwd_hash.clone(),
        pwd_hash_algo: crypto.pwd_hash_algo.clone(),
        pwd_hash_params: crypto.pwd_hash_params.clone(),
        repo_version: r.repo_version,
        version: r.repo_version,
        lib_need_decrypt: if encrypted { Some(true) } else { None },
        repo_id_dup: None,
        repo_name_dup: None,
        token: None,
        email: None,
    }
}

/// Build the v2.1 wire shape from a resolved access row.
fn build_repo_info_v21_from_access(a: &RepoAccess, user_id: i32) -> V21RepoInfo {
    let r = &a.repo;
    let encrypted = r.encrypted != 0;
    let type_ = if r.owner_id == user_id {
        "mine"
    } else if a.visibility == RepoVisibility::Public.as_str() {
        "public"
    } else {
        "shared"
    };
    V21RepoInfo {
        repo_id: r.id.clone(),
        repo_name: r.name.clone(),
        repo_desc: r.description.clone(),
        permission: a.permission.clone(),
        encrypted,
        type_: type_.to_string(),
        size: r.size,
        last_modified: timestamp_rfc3339(r.updated_at),
        mtime: r.updated_at,
        owner_email: a.owner_email.clone(),
        owner_name: a.owner_name.clone(),
        owner_contact_email: a.owner_email.clone(),
        salt: if encrypted && r.enc_version >= 3 {
            Some(r.salt.clone())
        } else {
            None
        },
        group_id: None,
        group_name: None,
    }
}

impl RepoService {
    /// Read a library's encryption flags; `None` when the library does not exist.
    pub async fn encryption(
        repos: &Repositories,
        repo_id: &str,
    ) -> Result<Option<RepoEncryption>, AppError> {
        Ok(repos
            .repo
            .find_by_id(repo_id)
            .await?
            .map(|r| RepoEncryption {
                encrypted: r.encrypted != 0,
                enc_version: r.enc_version as i32,
            }))
    }

    /// Read the stored `magic` verifier and encryption flag of a library;
    /// `None` when the library does not exist.
    pub async fn password_material(
        repos: &Repositories,
        repo_id: &str,
    ) -> Result<Option<RepoPasswordMaterial>, AppError> {
        Ok(repos
            .repo
            .find_by_id(repo_id)
            .await?
            .map(|r| RepoPasswordMaterial {
                encrypted: r.encrypted != 0,
                magic: r.magic,
            }))
    }

    /// Load every library the caller can reach: owned libraries, explicit member
    /// grants and `public` libraries, with the owner identity resolved in batched
    /// queries. One repository appears once; `owner` wins over a member grant,
    /// which wins over public access.
    ///
    /// This is the one loader behind the v1 list, the v2.1 list, the web UI list
    /// and the sync accessible-repos response; each caller only serializes.
    pub(crate) async fn load_repo_access(
        repos: &Repositories,
        user_id: i32,
        email: &str,
    ) -> Result<Vec<RepoAccess>, AppError> {
        let mut entries: Vec<(repo::Model, String)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        let owned = repos.repo.find_by_owner_id(user_id).await?;
        for repo in owned {
            seen.insert(repo.id.clone());
            entries.push((repo, "rw".to_string()));
        }

        let memberships = repos.member.find_by_user_id(user_id).await?;
        let missing_ids: Vec<String> = memberships
            .iter()
            .filter(|m| !seen.contains(&m.repo_id))
            .map(|m| m.repo_id.clone())
            .collect();
        let member_repos: HashMap<String, repo::Model> = repos
            .repo
            .find_by_ids(&missing_ids)
            .await?
            .into_iter()
            .map(|r| (r.id.clone(), r))
            .collect();
        for membership in &memberships {
            if seen.contains(&membership.repo_id) {
                continue;
            }
            let Some(repo) = member_repos.get(&membership.repo_id) else {
                continue;
            };
            seen.insert(membership.repo_id.clone());
            entries.push((repo.clone(), membership.permission.clone()));
        }

        for repo in repos
            .repo
            .find_by_visibility(RepoVisibility::Public.as_str())
            .await?
        {
            if seen.insert(repo.id.clone()) {
                entries.push((repo, "r".to_string()));
            }
        }

        // Batch-load the owners of the non-owned entries for the owner fields.
        let owner_ids: Vec<i32> = entries
            .iter()
            .map(|(repo, _)| repo.owner_id)
            .filter(|owner_id| *owner_id != user_id)
            .collect();
        let owners: HashMap<i32, user::Model> = repos
            .user
            .find_by_ids(&owner_ids)
            .await?
            .into_iter()
            .map(|u| (u.id, u))
            .collect();

        let mut result = Vec::with_capacity(entries.len());
        for (repo, permission) in entries {
            let is_owner = repo.owner_id == user_id;
            let (owner_email, owner_name) = resolve_owner(repo.owner_id, email, is_owner, &owners);
            result.push(RepoAccess {
                visibility: repo.visibility.clone(),
                repo,
                permission,
                owner_email,
                owner_name,
            });
        }

        Ok(result)
    }

    /// Load one library with the caller's permission and owner. A caller with
    /// neither ownership, a member grant nor `public` access gets `NotFound`,
    /// which does not confirm that the library exists.
    pub(crate) async fn load_repo_access_one(
        repos: &Repositories,
        repo_id: &str,
        user_id: i32,
        email: &str,
    ) -> Result<RepoAccess, AppError> {
        let repo = repos
            .repo
            .find_by_id(repo_id)
            .await?
            .ok_or_else(|| AppError::NotFound("repo not found".into()))?;

        let is_owner = repo.owner_id == user_id;
        let permission = if is_owner {
            "rw".to_string()
        } else if let Some(membership) =
            repos.member.find_by_repo_and_user(repo_id, user_id).await?
        {
            membership.permission
        } else if repo.visibility == RepoVisibility::Public.as_str() {
            "r".to_string()
        } else {
            return Err(AppError::NotFound("repo not found".into()));
        };

        let owners: HashMap<i32, user::Model> = if is_owner {
            HashMap::new()
        } else {
            let mut m = HashMap::new();
            if let Some(u) = repos.user.find_by_id(repo.owner_id).await? {
                m.insert(u.id, u);
            }
            m
        };
        let (owner_email, owner_name) = resolve_owner(repo.owner_id, email, is_owner, &owners);

        Ok(RepoAccess {
            visibility: repo.visibility.clone(),
            repo,
            permission,
            owner_email,
            owner_name,
        })
    }

    /// List all repos accessible to the given user (v2 API).
    pub async fn list_repos(
        repos: &Repositories,
        user_id: i32,
        email: &str,
    ) -> Result<Vec<RepoInfo>, AppError> {
        let rows = Self::load_repo_access(repos, user_id, email).await?;
        Ok(rows
            .iter()
            .map(|row| build_repo_info_from_access(row, user_id, None))
            .collect())
    }

    /// Create a new repo.
    ///
    /// `peer` is the device the request came from: the new repository's token is
    /// issued to it and returned in [`RepoInfo::token`]. A caller with **no** device
    /// gets no token — no client is holding one yet — and the shared unattributed
    /// token is minted by the first sync request that needs one.
    ///
    /// `passwd` is the bare-password flow (`seafile_api.create_repo`): the server
    /// generates the encryption material at `policy.enc_version`. `pwd_hash` is a
    /// client-computed verifier triple; `policy` drives server-side generation.
    pub async fn create_repo(
        db: &DatabaseConnection,
        repos: &Repositories,
        user_id: i32,
        email: &str,
        name: &str,
        desc: &str,
        repo_id_opt: Option<String>,
        encrypted_val: i32,
        mut enc_version_val: i32,
        mut magic: Option<String>,
        mut random_key: Option<String>,
        mut salt: Option<String>,
        pwd_hash: PwdHash,
        passwd: Option<&str>,
        policy: &EncryptedLibraryPolicy,
        peer: Option<&PeerStamp>,
        sync_token_ttl_days: u64,
    ) -> Result<RepoInfo, AppError> {
        let name = validate_repo_name(name)?;
        // The client may propose a repo id (the sync clients generate their own).
        // Only accept a well-formed UUID: the id is part of URL paths and of on-disk
        // directory names (temp uploads, thumbnail cache) and is compared against
        // sync tokens, so "../../x" would escape the storage root. Anything else is
        // rejected rather than silently replaced.
        let repo_id = match repo_id_opt {
            Some(client_id) => {
                let parsed = uuid::Uuid::parse_str(client_id.trim())
                    .map_err(|_| AppError::BadRequest("repo_id must be a valid UUID".into()))?;
                parsed.to_string()
            }
            None => uuid::Uuid::new_v4().to_string(),
        };
        let now = chrono::Utc::now().timestamp();

        let mut pwd_hash = pwd_hash.normalized();

        // seahub's `seafile_api.create_repo(...)`: when a client asks for an encrypted
        // library with only a password, the **server** generates the material (the
        // Android client and pre-4.4 desktop clients do exactly this). Treating the
        // password as noise would create a plain library and silently drop it.
        let client_supplied_keys = magic.as_deref().is_some_and(|m| !m.trim().is_empty())
            || random_key.as_deref().is_some_and(|k| !k.trim().is_empty())
            || pwd_hash.is_present();
        let passwd = passwd.filter(|p| !p.is_empty());
        if let Some(pwd) = passwd
            && !client_supplied_keys
        {
            enc_version_val = policy.enc_version;
            if !matches!(enc_version_val, 2 | 4) {
                return Err(AppError::BadRequest(
                    "server.encrypted_library_version must be 2 or 4 to create a library \
                     from a bare password"
                        .into(),
                ));
            }
            // enc_version >= 3 uses a per-library random salt the client reads back
            // from the repo object and needs in every commit.
            let repo_salt = if enc_version_val >= 3 {
                infra::crypto::key_derivation::generate_repo_salt()
            } else {
                String::new()
            };
            if let Some(algo) = policy.pwd_hash_algo.as_deref() {
                // Seafile 11+: a configured algorithm replaces `magic`
                // (`seaf_repo_manager_create_new_repo` calls
                // `seafile_generate_pwd_hash` *instead of* `seafile_generate_magic`).
                infra::crypto::pwd_hash::validate_policy_params(
                    algo,
                    policy.pwd_hash_params.as_deref(),
                )
                .map_err(AppError::BadRequest)?;
                // Offloaded to the blocking pool behind the KDF gate: the configured
                // cost is bounded, but it is still CPU work on a request path.
                let hash = infra::crypto::pwd_hash::derive_pwd_hash_async(
                    repo_id.clone(),
                    pwd.to_owned(),
                    enc_version_val,
                    repo_salt.clone(),
                    algo.to_owned(),
                    policy.pwd_hash_params.clone(),
                )
                .await
                .map_err(|e| AppError::BadRequest(format!("pwd_hash generation failed: {e}")))?;
                magic = None;
                pwd_hash = PwdHash {
                    hash: Some(hash),
                    algo: Some(algo.to_string()),
                    params: policy.pwd_hash_params.clone(),
                };
            } else {
                magic = Some(
                    infra::crypto::key_derivation::generate_magic(
                        &repo_id,
                        pwd,
                        enc_version_val,
                        &repo_salt,
                    )
                    .map_err(|e| AppError::BadRequest(format!("magic generation failed: {e}")))?,
                );
            }
            random_key = Some(
                infra::crypto::key_derivation::generate_random_key_for_repo(
                    pwd,
                    enc_version_val,
                    &repo_salt,
                )
                .map_err(|e| AppError::BadRequest(format!("random_key generation failed: {e}")))?,
            );
            salt = if repo_salt.is_empty() {
                None
            } else {
                Some(repo_salt)
            };
        }

        // The desktop client sends `enc_version`/`magic`/`random_key` instead of
        // the legacy `encrypted` flag, so a library carrying encryption material is
        // encrypted even when the flag is absent.
        let has_enc_material = magic.as_deref().is_some_and(|m| !m.trim().is_empty())
            || random_key.as_deref().is_some_and(|k| !k.trim().is_empty())
            || pwd_hash.is_present();
        let encrypted_val = if encrypted_val != 0 || has_enc_material || enc_version_val >= 2 {
            1
        } else {
            0
        };

        if encrypted_val == 1 {
            // The server can only operate encrypted repos of version 2/4 (v1/v3 are
            // rejected by derive_key), and magic/random_key come from the client —
            // reject a repo whose version/keys the server could never use.
            if !matches!(enc_version_val, 2 | 4) {
                return Err(AppError::BadRequest(
                    "unsupported enc_version (only 2 and 4 are supported)".into(),
                ));
            }
            if pwd_hash.is_present() {
                // The client computed the verifier itself. Validate it the way
                // `create_repo_common()` does and drop any `magic` it also sent:
                // upstream writes `magic` only when `!pwd_hash`.
                pwd_hash.validate()?;
                magic = None;
            } else {
                let magic_ok = magic
                    .as_deref()
                    .is_some_and(|m| m.len() == 64 && m.chars().all(|c| c.is_ascii_hexdigit()));
                if !magic_ok {
                    return Err(AppError::BadRequest("magic must be 64 hex chars".into()));
                }
            }
            let random_key_ok = random_key
                .as_deref()
                .is_some_and(|k| k.len() == 96 && k.chars().all(|c| c.is_ascii_hexdigit()));
            if !random_key_ok {
                return Err(AppError::BadRequest(
                    "random_key must be 96 hex chars".into(),
                ));
            }
            // enc_version 4 uses a per-library random salt the client generated;
            // losing it would make the library undecryptable (the client derives
            // `magic`/`random_key`/`pwd_hash` from it), so require and store it.
            if enc_version_val == 4 && !salt.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                return Err(AppError::BadRequest(
                    "salt is required for enc_version 4".into(),
                ));
            }
        }

        let (pwd_hash_col, pwd_hash_algo_col, pwd_hash_params_col) = pwd_hash.to_columns();
        let params = crate::repository::repo::CreateRepoParams {
            id: repo_id.clone(),
            name: name.clone(),
            description: desc.to_string(),
            owner_id: user_id,
            encrypted: encrypted_val as i8,
            enc_version: enc_version_val as i8,
            magic: magic.clone(),
            random_key: random_key.clone(),
            // v2 libraries use a fixed (empty) salt; v4 stores the per-library salt.
            salt: if enc_version_val == 4 {
                salt.clone().unwrap_or_default()
            } else {
                String::new()
            },
            pwd_hash: pwd_hash_col,
            pwd_hash_algo: pwd_hash_algo_col,
            pwd_hash_params: pwd_hash_params_col,
            permission: "rw".to_string(),
            created_at: now,
            updated_at: now,
        };
        let created = repos
            .provisioning
            .create_repo_with_owner(
                params,
                crate::repository::member::CreateMemberParams {
                    repo_id: repo_id.clone(),
                    user_id,
                    permission: "rw".to_string(),
                    created_at: now,
                },
            )
            .await?;

        // Issue the repository's sync token, attributed to the creating device
        // when it reported one; the permission re-check inside the resolver would
        // only repeat the membership just created. A device-less creator gets no
        // token (see this function's note) — the unattributed one is minted on demand.
        let token_value = match peer {
            Some(peer) => Some(
                ensure_sync_tokens_for_repos(
                    repos,
                    std::slice::from_ref(&repo_id),
                    user_id,
                    Some(peer),
                    sync_token_ttl_days,
                )
                .await?
                .remove(&repo_id)
                .ok_or_else(|| AppError::internal("sync token was not resolved"))?,
            ),
            None => None,
        };

        let encrypted = encrypted_val == 1;
        // Everything encryption-related is echoed from the row just written, so the
        // create response cannot disagree with what later reads return.
        let crypto = RepoCrypto::from_model(&created);

        activity_log::log_activity(
            db, &repo_id, "create", "repo", "/", user_id, None, None, None, None, None,
        )
        .await;

        let repo_info = RepoInfo {
            id: repo_id.clone(),
            name: name.to_string(),
            desc: desc.to_string(),
            owner: email.to_string(),
            owner_name: email.split('@').next().unwrap_or("").to_string(),
            groupid: None,
            share_from: None,
            share_from_name: None,
            encrypted,
            enc_version: crypto.enc_version,
            size: 0,
            mtime: now,
            permission: "rw".to_string(),
            head_commit_id: None,
            type_: "repo".to_string(),
            virtual_: false,
            root: None,
            // Echo the stored salt so a client that created a v4 library sees it.
            salt: crypto.salt.clone(),
            magic: crypto.magic.clone(),
            random_key: crypto.key.clone(),
            pwd_hash: crypto.pwd_hash.clone(),
            pwd_hash_algo: crypto.pwd_hash_algo.clone(),
            pwd_hash_params: crypto.pwd_hash_params.clone(),
            repo_version: 1,
            version: 1,
            lib_need_decrypt: if encrypted { Some(true) } else { None },
            repo_id_dup: Some(repo_id),
            repo_name_dup: Some(name.to_string()),
            token: token_value,
            email: Some(email.to_string()),
        };

        Ok(repo_info)
    }

    /// Get a single repo's details (v2 API).
    pub async fn get_repo(
        repos: &Repositories,
        repo_id: &str,
        user_id: i32,
        email: &str,
    ) -> Result<RepoInfo, AppError> {
        let access = Self::load_repo_access_one(repos, repo_id, user_id, email).await?;
        let head = crate::fs::core::repo_head(repos, repo_id).await?;
        let root = if head.head_commit_id.is_some() {
            Some(head.root_id)
        } else {
            None
        };
        // `owner` is the library's real owner. A shared or public library read
        // through this endpoint must not report the caller as the owner.
        Ok(build_repo_info_from_access(&access, user_id, root))
    }

    /// Rename a repo. Only the owner can rename.
    pub async fn rename_repo(
        db: &DatabaseConnection,
        repos: &Repositories,
        repo_id: &str,
        user_id: i32,
        new_name: &str,
    ) -> Result<(), AppError> {
        let r = repos
            .repo
            .find_by_id(repo_id)
            .await?
            .ok_or_else(|| AppError::NotFound("repo not found".into()))?;

        if r.owner_id != user_id {
            return Err(AppError::Forbidden);
        }

        let new_name = validate_repo_name(new_name)?;

        let now = chrono::Utc::now().timestamp();
        repos.repo.rename_repo(repo_id, &new_name, now).await?;

        // Log after the update so the detail captures the new name, with old_path
        // holding the previous one. The Android client renders rename events as
        // "old_name => name", so old_path must be non-null or it crashes.
        activity_log::log_activity(
            db,
            repo_id,
            "rename",
            "repo",
            "/",
            user_id,
            Some(&r.name),
            None,
            None,
            Some(&r.name),
            None,
        )
        .await;

        Ok(())
    }

    /// Update a repo's name, description, and/or history retention settings.
    /// Only the owner can update.
    pub async fn update_repo(
        db: &DatabaseConnection,
        repos: &Repositories,
        repo_id: &str,
        user_id: i32,
        new_name: Option<String>,
        new_description: Option<String>,
        history_limit: Option<i32>,
        history_ttl_days: Option<i32>,
    ) -> Result<(), AppError> {
        let r = repos
            .repo
            .find_by_id(repo_id)
            .await?
            .ok_or_else(|| AppError::NotFound("repo not found".into()))?;

        if r.owner_id != user_id {
            return Err(AppError::Forbidden);
        }

        let now = chrono::Utc::now().timestamp();

        let validated_name = new_name
            .as_ref()
            .map(|n| validate_repo_name(n))
            .transpose()?;

        // Retention settings must be >= 0; 0 = unlimited.
        if history_limit.is_some_and(|v| v < 0) || history_ttl_days.is_some_and(|v| v < 0) {
            return Err(AppError::BadRequest(
                "history_limit and history_ttl_days must be >= 0".into(),
            ));
        }

        // Only log a rename when the name changes: clients echo the current name back.
        let name_changed = matches!(
            (validated_name.as_deref(), r.name.as_str()),
            (Some(new_name), old) if new_name != old
        );

        repos
            .repo
            .update_repo_details(
                repo_id,
                validated_name.as_deref(),
                new_description.as_deref(),
                history_limit,
                history_ttl_days,
                now,
            )
            .await?;

        if name_changed {
            activity_log::log_activity(
                db,
                repo_id,
                "rename",
                "repo",
                "/",
                user_id,
                Some(&r.name),
                None,
                None,
                Some(&r.name),
                None,
            )
            .await;
        }

        Ok(())
    }

    /// Delete a repo (owner only). The library moves to the trash: its commit graph
    /// and FS objects are archived so restoring brings the files back, while its
    /// blocks stay on disk (GC keeps the block directory). Both the trash entry and
    /// the archive are load-bearing, so a failure to write either aborts the delete.
    pub async fn delete_repo(
        db: &DatabaseConnection,
        repos: &Repositories,
        repo_id: &str,
        user_id: i32,
    ) -> Result<(), AppError> {
        let r = repos
            .repo
            .find_by_id(repo_id)
            .await?
            .ok_or_else(|| AppError::NotFound("repo not found".into()))?;

        if r.owner_id != user_id {
            return Err(AppError::Forbidden);
        }

        // Log the deletion before the repo row goes away.
        activity_log::log_activity(
            db, repo_id, "delete", "repo", "/", user_id, None, None, None, None, None,
        )
        .await;

        // The trash entry and the archive/delete are one transaction: a failure
        // cannot leave the library gone without the row that makes it restorable.
        crate::fs::core::repo_archive::archive_and_delete(
            db,
            repo_id,
            &crate::fs::core::repo_archive::DeletedRepoRecord {
                repo_name: &r.name,
                head_id: r.head_commit_id.as_deref(),
                owner_id: r.owner_id,
                size: r.size,
                del_time: chrono::Utc::now().timestamp(),
            },
        )
        .await?;

        // The library no longer contributes to `SUM(repos.size)`; drop the owner's
        // cached total and any reservations keyed to a library that is now gone.
        repos.invalidate_quota(r.owner_id);
        let _ = repos.quota_cache.release_repo(r.owner_id, repo_id);

        // Token rows went with the library; drop cached copies so revocation holds.
        repos.sync_token.delete_by_repo(repo_id).await?;

        // API-key bindings cascade too; a key left bound only here can never authenticate.
        repos.api_key.delete_bindings_by_repo(repo_id).await?;

        Ok(())
    }

    /// Get download info for a repo. `peer` is the requesting device, whose own
    /// token is returned.
    pub async fn download_info(
        repos: &Repositories,
        repo_id: &str,
        user_id: i32,
        peer: Option<&PeerStamp>,
        sync_token_ttl_days: u64,
    ) -> Result<DownloadInfoResponse, AppError> {
        let r = repos
            .repo
            .find_by_id(repo_id)
            .await?
            .ok_or_else(|| AppError::NotFound("repo not found".into()))?;

        let u = repos
            .user
            .find_by_id(user_id)
            .await?
            .ok_or_else(|| AppError::NotFound("user not found".into()))?;

        // seahub reports the caller's effective permission here (the list may be
        // stale); a shared read-only library must not look writable.
        let permission =
            crate::service::permission::repo_permission(repos.member.as_ref(), repo_id, user_id)
                .await?
                .ok_or(AppError::Forbidden)?
                .to_string();

        let token_value =
            ensure_sync_token_for(repos, repo_id, user_id, peer, sync_token_ttl_days).await?;

        // A `pwd_hash` library must not advertise a `magic`: the desktop client
        // copies the non-empty fields into the clone task's `more_info`, and
        // `clone-mgr.c` verifies against `pwd_hash` only when an algorithm is present.
        let crypto = RepoCrypto::from_model(&r);

        Ok(DownloadInfoResponse {
            repo_id: repo_id.to_string(),
            repo_name: r.name,
            token: token_value,
            email: u.email,
            relay_id: None,
            relay_addr: None,
            relay_port: None,
            enc_version: r.enc_version as i32,
            // seahub: `enc = 1 if repo.encrypted else ''`.
            encrypted: if r.encrypted == 1 {
                serde_json::json!(1)
            } else {
                serde_json::json!("")
            },
            magic: crypto.magic,
            random_key: crypto.key,
            repo_version: 1,
            salt: if r.salt.is_empty() {
                None
            } else {
                Some(r.salt.clone())
            },
            pwd_hash: crypto.pwd_hash,
            pwd_hash_algo: crypto.pwd_hash_algo,
            pwd_hash_params: crypto.pwd_hash_params,
            permission,
        })
    }

    /// Get an upload link URL for the given repo.
    ///
    /// `base_url` is the caller-resolved external URL base (Host-aware while
    /// `site_url` is still the built-in default).
    pub async fn get_upload_link(
        repos: &Repositories,
        token_manager: &AccessTokenManager,
        base_url: &str,
        repo_id: &str,
        user_id: i32,
        email: &str,
        parent_dir: &str,
        from: Option<&str>,
        replace: Option<&str>,
    ) -> Result<String, AppError> {
        repos
            .repo
            .find_by_id(repo_id)
            .await?
            .ok_or_else(|| AppError::NotFound("repo not found".into()))?;

        // The link carries a scoped token: check write permission before minting it.
        crate::service::permission::check_repo_write_permission(
            repos.member.as_ref(),
            repo_id,
            user_id,
        )
        .await?;

        let token = token_manager.generate(repo_id, user_id, email, "upload", parent_dir);

        let is_web = from == Some("web");
        let op = if is_web { "upload-aj" } else { "upload-api" };
        let mut url = crate::service::urls::capability(base_url, op, &token);

        if !is_web && replace == Some("1") {
            url.push_str("?replace=1");
        }

        Ok(url)
    }

    /// Get an update link URL for the given repo.
    ///
    /// `base_url` is the caller-resolved external URL base (Host-aware while
    /// `site_url` is still the built-in default).
    pub async fn get_update_link(
        repos: &Repositories,
        token_manager: &AccessTokenManager,
        base_url: &str,
        repo_id: &str,
        user_id: i32,
        email: &str,
        parent_dir: &str,
        from: Option<&str>,
    ) -> Result<String, AppError> {
        repos
            .repo
            .find_by_id(repo_id)
            .await?
            .ok_or_else(|| AppError::NotFound("repo not found".into()))?;

        // The link carries a scoped token, so write permission is checked first.
        crate::service::permission::check_repo_write_permission(
            repos.member.as_ref(),
            repo_id,
            user_id,
        )
        .await?;

        let token = token_manager.generate(repo_id, user_id, email, "update", parent_dir);

        let op = if from == Some("web") {
            "update-aj"
        } else {
            "update-api"
        };
        let url = crate::service::urls::capability(base_url, op, &token);

        Ok(url)
    }

    /// Batch get sync tokens for multiple repos.
    ///
    /// Repos the caller has no permission on are silently skipped (matches seahub's
    /// `RepoTokensView`), so desktop clients can batch-request without tripping over
    /// non-member repos. `peer` is the requesting device: each repo gets *that
    /// device's* token; a device-less caller shares the unattributed one.
    pub async fn repo_tokens(
        repos: &Repositories,
        repo_ids: &[&str],
        user_id: i32,
        peer: Option<&PeerStamp>,
        sync_token_ttl_days: u64,
    ) -> Result<HashMap<String, String>, AppError> {
        let ids: Vec<String> = repo_ids.iter().map(|s| s.to_string()).collect();

        // Batch-load repos (existence + owner) and memberships: ~2 queries total.
        let repo_map: HashMap<String, repo::Model> = repos
            .repo
            .find_by_ids(&ids)
            .await?
            .into_iter()
            .map(|r| (r.id.clone(), r))
            .collect();
        let memberships = repos.member.find_by_repo_ids(&ids, user_id).await?;
        let member_repo_ids: HashSet<&str> =
            memberships.iter().map(|m| m.repo_id.as_str()).collect();

        // Only repos the caller may read are worth a token row.
        let allowed: Vec<String> = repo_ids
            .iter()
            .copied()
            .filter(|repo_id| {
                // Repo deleted → skip.
                let Some(repo_model) = repo_map.get(*repo_id) else {
                    return false;
                };
                // Owner has access without a member row; a membership grants
                // read; a public library grants read to every account.
                repo_model.owner_id == user_id
                    || member_repo_ids.contains(*repo_id)
                    || repo_model.visibility == RepoVisibility::Public.as_str()
            })
            .map(str::to_string)
            .collect();

        ensure_sync_tokens_for_repos(repos, &allowed, user_id, peer, sync_token_ttl_days).await
    }

    /// List repos with v2.1 response format.
    pub async fn list_repos_v21(
        repos: &Repositories,
        user_id: i32,
        email: &str,
    ) -> Result<V21RepoListResponse, AppError> {
        let rows = Self::load_repo_access(repos, user_id, email).await?;
        Ok(V21RepoListResponse {
            repos: rows
                .iter()
                .map(|row| build_repo_info_v21_from_access(row, user_id))
                .collect(),
        })
    }

    /// Get a single repo with v2.1 response format.
    pub async fn get_repo_v21(
        repos: &Repositories,
        repo_id: &str,
        user_id: i32,
        email: &str,
    ) -> Result<V21RepoInfo, AppError> {
        let access = Self::load_repo_access_one(repos, repo_id, user_id, email).await?;
        Ok(build_repo_info_v21_from_access(&access, user_id))
    }

    /// The user's default (primary) library: nanofile does not persist a per-user
    /// "default repo" flag (seahub uses `UserOptions`), so the earliest owned repo
    /// stands in for the default library the desktop virtual-drive flow expects.
    pub async fn default_repo_id(
        repos: &Repositories,
        user_id: i32,
    ) -> Result<Option<String>, AppError> {
        Ok(repos
            .repo
            .find_earliest_by_owner(user_id)
            .await?
            .map(|r| r.id))
    }
}

/// Minimum repo data for the left panel sidebar.
#[derive(Clone)]
pub struct LeftPanelRepo {
    pub id: String,
    pub name: String,
    pub size_display: String,
    /// The administrator-managed scope, so the rail can mark a shared or public
    /// library with the same corner glyph the list uses.
    pub visibility: String,
}

pub async fn load_left_panel_repos(
    repos: &Repositories,
    user_id: i32,
) -> Result<Vec<LeftPanelRepo>, AppError> {
    // Reuse the list loader so the sidebar cannot disagree with the library page
    // about which shared/public libraries are visible.
    let email = repos
        .user
        .find_by_id(user_id)
        .await?
        .map(|u| u.email)
        .unwrap_or_default();
    let rows = RepoService::load_repo_access(repos, user_id, &email).await?;
    Ok(rows
        .into_iter()
        .map(|row| LeftPanelRepo {
            id: row.repo.id,
            name: row.repo.name,
            size_display: format_size(row.repo.size),
            visibility: row.visibility,
        })
        .collect())
}

/// Resolve an owner's email + display name, using the requester's email when the
/// requester owns the repo. `owners` is a pre-fetched id → user map.
fn resolve_owner(
    owner_id: i32,
    requester_email: &str,
    is_owner: bool,
    owners: &HashMap<i32, user::Model>,
) -> (String, String) {
    if is_owner {
        (
            requester_email.to_string(),
            requester_email.split('@').next().unwrap_or("").to_string(),
        )
    } else {
        match owners.get(&owner_id) {
            Some(u) => (u.email.clone(), u.nickname()),
            None => (String::new(), String::new()),
        }
    }
}

/// Validate a repo name before it is persisted.
///
/// Repo names are rendered into inline `<script>` blocks (`|json|safe` in the
/// toolbar template), so `<`, `>`, `&` and `"` are rejected — with control
/// characters, path separators and over-long names — to prevent script breakout.
fn validate_repo_name(name: &str) -> Result<String, AppError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.len() > 255
        || trimmed.contains('/')
        || trimmed.contains(['<', '>', '&', '"'])
        || trimmed.chars().any(char::is_control)
    {
        return Err(AppError::BadRequest("invalid repo name".into()));
    }
    Ok(trimmed.to_string())
}
