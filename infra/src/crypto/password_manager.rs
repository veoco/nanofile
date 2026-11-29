use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use zeroize::Zeroizing;

use crate::crypto::key_derivation;
use crate::crypto::pwd_hash;
use crate::crypto::verify::verify_repo_password;
use base::AppError;

/// The stored verifier and key-wrapping material of one library. A library
/// carries exactly one verifier: `pwd_hash` (Seafile 11+) or the legacy `magic`;
/// `pwd_hash` wins when `pwd_hash_algo` is present.
pub struct RepoKeyMaterial<'a> {
    pub enc_version: i32,
    pub magic: Option<&'a str>,
    pub random_key: &'a str,
    pub salt: &'a str,
    pub pwd_hash: Option<&'a str>,
    pub pwd_hash_algo: Option<&'a str>,
    pub pwd_hash_params: Option<&'a str>,
}

/// A cached decryption key. The material is [`Zeroizing`], so it is scrubbed when
/// evicted rather than lingering in a memory dump for the TTL (default 1 hour).
#[derive(Debug, Clone)]
struct CachedDecryptKey {
    /// The actual encryption key (32 bytes for AES-256).
    enc_key: Zeroizing<Vec<u8>>,
    /// The IV for block encryption/decryption (16 bytes).
    enc_iv: Zeroizing<Vec<u8>>,
    /// UNIX timestamp when this entry expires.
    expires_at: i64,
}

/// In-memory cache of decryption keys per user+repo, mirroring seafile-server's
/// `passwd-mgr.c`: configurable TTL (default 3600 s), bounded by `max_entries`
/// (default 10_000). Key format: `"repo_id:user_id"`.
pub struct PasswordManager {
    cache: Arc<RwLock<HashMap<String, CachedDecryptKey>>>,
    ttl_secs: i64,
    max_entries: usize,
}

impl PasswordManager {
    /// Create a new PasswordManager with the default 1-hour TTL and 10k max entries.
    pub fn new() -> Self {
        Self {
            cache: Arc::new(RwLock::new(HashMap::new())),
            ttl_secs: 3600,
            max_entries: 10_000,
        }
    }

    /// Create a new PasswordManager with a custom TTL and 10k max entries.
    pub fn new_with_ttl(ttl_secs: i64) -> Self {
        Self {
            cache: Arc::new(RwLock::new(HashMap::new())),
            ttl_secs,
            max_entries: 10_000,
        }
    }

    fn cache_key(repo_id: &str, user_id: i32) -> String {
        format!("{}:{}", repo_id, user_id)
    }

    /// Set a repo password for a user.
    ///
    /// Verifies against `pwd_hash` (Seafile 11+) or `magic`, derives the decryption key
    /// from the password and `random_key`, and caches it with an expiry. Mirrors
    /// `seaf_passwd_manager_set_passwd()` (`server/passwd-mgr.c`).
    ///
    /// Returns `AppError::RepoPasswdRequired` on mismatch, `AppError::BadRequest` for
    /// unsupported versions.
    pub async fn set_password(
        &self,
        repo_id: &str,
        user_id: i32,
        password: &str,
        material: &RepoKeyMaterial<'_>,
    ) -> Result<(), AppError> {
        let enc_version = material.enc_version;
        let random_key = material.random_key;
        // One salt rule for the whole crate; for v2 this is the empty string that
        // selects the fixed protocol salt.
        let effective_salt = key_derivation::effective_salt(enc_version, material.salt)
            .map_err(|e| AppError::BadRequest(format!("{e}")))?;

        let verified = match (material.pwd_hash, material.pwd_hash_algo) {
            // A `pwd_hash` library stores no `magic`; this is its only verifier.
            // The KDF is offloaded and gated: its parameters come from the library
            // (client-chosen at creation), so running it inline let one account
            // stall every async worker.
            (Some(hash), Some(algo)) => {
                match pwd_hash::verify_pwd_hash_async(
                    repo_id.to_owned(),
                    password.to_owned(),
                    enc_version,
                    effective_salt.to_owned(),
                    hash.to_owned(),
                    algo.to_owned(),
                    material.pwd_hash_params.map(str::to_owned),
                )
                .await
                {
                    pwd_hash::VerifyOutcome::Match => true,
                    pwd_hash::VerifyOutcome::Mismatch => false,
                    pwd_hash::VerifyOutcome::Unsupported(why) => {
                        tracing::error!(
                            repo_id,
                            "refusing a library password check: {why} (the library's stored \
                             pwd_hash parameters exceed this server's limit)"
                        );
                        return Err(AppError::BadRequest(format!(
                            "library password parameters are not supported by this server: {why}"
                        )));
                    }
                }
            }
            (_, Some(algo)) => {
                return Err(AppError::BadRequest(format!(
                    "repo declares pwd_hash_algo '{algo}' but has no pwd_hash"
                )));
            }
            (_, None) => {
                let magic = material
                    .magic
                    .ok_or_else(|| AppError::BadRequest("repo has no password verifier".into()))?;
                verify_repo_password(repo_id, password, enc_version, effective_salt, magic)
            }
        };
        if !verified {
            return Err(AppError::RepoPasswdRequired);
        }

        let (enc_key, enc_iv) =
            key_derivation::decrypt_repo_enc_key(password, random_key, enc_version, effective_salt)
                .map_err(|e| AppError::BadRequest(format!("key derivation failed: {e}")))?;

        let now = chrono::Utc::now().timestamp();
        let cached = CachedDecryptKey {
            enc_key: Zeroizing::new(enc_key),
            enc_iv: Zeroizing::new(enc_iv),
            expires_at: now + self.ttl_secs,
        };

        let mut cache = self.cache.write().await;
        cache.insert(Self::cache_key(repo_id, user_id), cached);

        // Capacity bound: evict expired entries, then the oldest.
        if cache.len() > self.max_entries {
            let now = chrono::Utc::now().timestamp();
            cache.retain(|_, entry| now < entry.expires_at);
            // Still over capacity: drain oldest entries (best effort; order is arbitrary).
            while cache.len() > self.max_entries {
                let oldest_key = cache
                    .iter()
                    .min_by_key(|(_, v)| v.expires_at)
                    .map(|(k, _)| k.clone());
                if let Some(k) = oldest_key {
                    cache.remove(&k);
                } else {
                    break;
                }
            }
        }

        Ok(())
    }

    /// Whether a valid (non-expired) cached key exists for this user+repo.
    pub async fn is_password_set(&self, repo_id: &str, user_id: i32) -> bool {
        let cache = self.cache.read().await;
        let key = Self::cache_key(repo_id, user_id);
        match cache.get(&key) {
            Some(entry) => {
                let now = chrono::Utc::now().timestamp();
                now < entry.expires_at
            }
            None => false,
        }
    }

    /// Cached `(enc_key, enc_iv)` for web file access, or `None` when no password has
    /// been set or the entry expired.
    pub async fn get_decrypt_key(&self, repo_id: &str, user_id: i32) -> Option<(Vec<u8>, Vec<u8>)> {
        let cache = self.cache.read().await;
        let key = Self::cache_key(repo_id, user_id);
        match cache.get(&key) {
            Some(entry) => {
                let now = chrono::Utc::now().timestamp();
                if now < entry.expires_at {
                    Some((entry.enc_key.to_vec(), entry.enc_iv.to_vec()))
                } else {
                    None
                }
            }
            None => None,
        }
    }

    /// Remove a cached password entry.
    pub async fn remove_password(&self, repo_id: &str, user_id: i32) {
        let mut cache = self.cache.write().await;
        cache.remove(&Self::cache_key(repo_id, user_id));
    }

    /// Remove all cached passwords for a repo (e.g. when repo is deleted).
    pub async fn remove_repo(&self, repo_id: &str) {
        let mut cache = self.cache.write().await;
        let prefix = format!("{}:", repo_id);
        cache.retain(|k, _| !k.starts_with(&prefix));
    }

    /// Remove all cached passwords for a user (e.g. on logout).
    pub async fn remove_user(&self, user_id: i32) {
        let mut cache = self.cache.write().await;
        let suffix = format!(":{}", user_id);
        cache.retain(|k, _| !k.ends_with(&suffix));
    }

    /// Remove all expired entries and return the count; the task `Scheduler` owns the
    /// interval loop.
    pub async fn cleanup_expired_once(&self) -> u64 {
        let now = chrono::Utc::now().timestamp();
        let mut cache = self.cache.write().await;
        let before = cache.len();
        cache.retain(|_, entry| now < entry.expires_at);
        (before - cache.len()) as u64
    }
}

impl Default for PasswordManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_magic_and_key() -> (String, String, String) {
        let repo_id = "test-repo-id-123456789012345678901234567890123456";
        let password = "test-password";
        let repo_salt = ""; // use default MAGIC_SALT for v2

        let magic = key_derivation::generate_magic(repo_id, password, 2, repo_salt).unwrap();
        let random_key =
            key_derivation::generate_random_key_for_repo(password, 2, repo_salt).unwrap();
        (magic, random_key, repo_salt.to_string())
    }

    fn magic_material<'a>(
        enc_version: i32,
        magic: &'a str,
        random_key: &'a str,
        salt: &'a str,
    ) -> RepoKeyMaterial<'a> {
        RepoKeyMaterial {
            enc_version,
            magic: Some(magic),
            random_key,
            salt,
            pwd_hash: None,
            pwd_hash_algo: None,
            pwd_hash_params: None,
        }
    }

    #[tokio::test]
    async fn test_set_and_check_password() {
        let mgr = PasswordManager::new();
        let (magic, random_key, salt) = create_test_magic_and_key();

        let result = mgr
            .set_password(
                "test-repo-id-123456789012345678901234567890123456",
                1,
                "test-password",
                &magic_material(2, &magic, &random_key, &salt),
            )
            .await;
        assert!(result.is_ok());

        assert!(
            mgr.is_password_set("test-repo-id-123456789012345678901234567890123456", 1,)
                .await
        );
    }

    #[tokio::test]
    async fn test_set_password_wrong() {
        let mgr = PasswordManager::new();
        let (magic, random_key, salt) = create_test_magic_and_key();

        let result = mgr
            .set_password(
                "test-repo-id-123456789012345678901234567890123456",
                1,
                "wrong-password",
                &magic_material(2, &magic, &random_key, &salt),
            )
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_decrypt_key() {
        let mgr = PasswordManager::new();
        let repo_id = "test-repo-id-123456789012345678901234567890123456";
        let (magic, random_key, salt) = create_test_magic_and_key();

        mgr.set_password(
            repo_id,
            1,
            "test-password",
            &magic_material(2, &magic, &random_key, &salt),
        )
        .await
        .unwrap();

        let key = mgr.get_decrypt_key(repo_id, 1).await;
        assert!(key.is_some());
        let (enc_key, enc_iv) = key.unwrap();
        assert_eq!(enc_key.len(), 32);
        assert_eq!(enc_iv.len(), 16);
    }

    #[tokio::test]
    async fn test_get_decrypt_key_not_set() {
        let mgr = PasswordManager::new();
        let key = mgr.get_decrypt_key("some-repo", 1).await;
        assert!(key.is_none());
    }

    #[tokio::test]
    async fn test_remove_password() {
        let mgr = PasswordManager::new();
        let repo_id = "test-repo-id-123456789012345678901234567890123456";
        let (magic, random_key, salt) = create_test_magic_and_key();

        mgr.set_password(
            repo_id,
            1,
            "test-password",
            &magic_material(2, &magic, &random_key, &salt),
        )
        .await
        .unwrap();
        assert!(mgr.is_password_set(repo_id, 1).await);

        mgr.remove_password(repo_id, 1).await;
        assert!(!mgr.is_password_set(repo_id, 1).await);
    }

    #[tokio::test]
    async fn test_different_users_independent() {
        let mgr = PasswordManager::new();
        let repo_id = "test-repo-id-123456789012345678901234567890123456";
        let (magic, random_key, salt) = create_test_magic_and_key();

        mgr.set_password(
            repo_id,
            1,
            "test-password",
            &magic_material(2, &magic, &random_key, &salt),
        )
        .await
        .unwrap();
        mgr.set_password(
            repo_id,
            2,
            "test-password",
            &magic_material(2, &magic, &random_key, &salt),
        )
        .await
        .unwrap();

        assert!(mgr.is_password_set(repo_id, 1).await);
        assert!(mgr.is_password_set(repo_id, 2).await);

        mgr.remove_user(1).await;
        assert!(!mgr.is_password_set(repo_id, 1).await);
        assert!(mgr.is_password_set(repo_id, 2).await);
    }

    #[tokio::test]
    async fn test_new_with_ttl() {
        let mgr = PasswordManager::new_with_ttl(3600);
        let repo_id = "test-repo-id-123456789012345678901234567890123456";
        let (magic, random_key, salt) = create_test_magic_and_key();
        mgr.set_password(
            repo_id,
            1,
            "test-password",
            &magic_material(2, &magic, &random_key, &salt),
        )
        .await
        .unwrap();
        assert!(mgr.is_password_set(repo_id, 1).await);
    }

    #[tokio::test]
    async fn test_remove_repo() {
        let mgr = PasswordManager::new();
        let repo_id = "test-repo-id-123456789012345678901234567890123456";
        let (magic, random_key, salt) = create_test_magic_and_key();

        mgr.set_password(
            repo_id,
            1,
            "test-password",
            &magic_material(2, &magic, &random_key, &salt),
        )
        .await
        .unwrap();
        mgr.set_password(
            repo_id,
            2,
            "test-password",
            &magic_material(2, &magic, &random_key, &salt),
        )
        .await
        .unwrap();

        mgr.remove_repo(repo_id).await;
        assert!(!mgr.is_password_set(repo_id, 1).await);
        assert!(!mgr.is_password_set(repo_id, 2).await);
    }

    #[tokio::test]
    async fn test_password_not_set_after_expiry() {
        let mgr = PasswordManager::new_with_ttl(0);
        let repo_id = "test-repo-id-123456789012345678901234567890123456";
        let (magic, random_key, salt) = create_test_magic_and_key();
        mgr.set_password(
            repo_id,
            1,
            "test-password",
            &magic_material(2, &magic, &random_key, &salt),
        )
        .await
        .unwrap();

        // TTL of 0 means it expired immediately
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        assert!(!mgr.is_password_set(repo_id, 1).await);
    }

    #[tokio::test]
    async fn test_set_password_v4() {
        let mgr = PasswordManager::new();
        let repo_id = "test-repo-id-123456789012345678901234567890123456";
        let repo_salt = key_derivation::generate_repo_salt();
        let password = "test-password";

        let magic = key_derivation::generate_magic(repo_id, password, 4, &repo_salt).unwrap();
        let random_key =
            key_derivation::generate_random_key_for_repo(password, 4, &repo_salt).unwrap();

        mgr.set_password(
            repo_id,
            1,
            password,
            &magic_material(4, &magic, &random_key, &repo_salt),
        )
        .await
        .unwrap();
        assert!(mgr.is_password_set(repo_id, 1).await);

        let key = mgr.get_decrypt_key(repo_id, 1).await;
        assert!(key.is_some());
        let (enc_key, enc_iv) = key.unwrap();
        assert_eq!(enc_key.len(), 32);
        assert_eq!(enc_iv.len(), 16);
    }

    /// A Seafile 11+ library has no `magic`; `pwd_hash` is its only verifier.
    #[tokio::test]
    async fn test_set_password_with_pwd_hash() {
        let mgr = PasswordManager::new();
        let repo_id = "test-repo-id-123456789012345678901234567890123456";
        let password = "test-password";
        let random_key = key_derivation::generate_random_key_for_repo(password, 2, "").unwrap();
        let hash =
            pwd_hash::derive_pwd_hash(repo_id, password, 2, "", pwd_hash::ALGO_PBKDF2_SHA256, None)
                .unwrap();

        let material = RepoKeyMaterial {
            enc_version: 2,
            magic: None,
            random_key: &random_key,
            salt: "",
            pwd_hash: Some(&hash),
            pwd_hash_algo: Some(pwd_hash::ALGO_PBKDF2_SHA256),
            pwd_hash_params: None,
        };
        mgr.set_password(repo_id, 1, password, &material)
            .await
            .expect("the right password must unlock a pwd_hash library");
        assert!(mgr.is_password_set(repo_id, 1).await);

        let err = mgr
            .set_password(repo_id, 1, "wrong-password", &material)
            .await
            .expect_err("a wrong password must not unlock");
        assert!(matches!(err, AppError::RepoPasswdRequired));

        // Claiming an algorithm without storing a hash must not fall back to a magic.
        let broken = RepoKeyMaterial {
            pwd_hash: None,
            pwd_hash_algo: Some(pwd_hash::ALGO_PBKDF2_SHA256),
            ..material
        };
        let err = mgr
            .set_password(repo_id, 1, password, &broken)
            .await
            .expect_err("a missing pwd_hash must not silently fall back to magic");
        assert!(matches!(err, AppError::BadRequest(_)));
    }
}
