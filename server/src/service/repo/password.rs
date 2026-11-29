use crate::repository::Repositories;
use crate::repository::repo::UpdateRepoKeysParams;
use base::error::AppError;

pub struct PasswordService;

impl PasswordService {
    /// Set the password for an encrypted repo.
    ///
    /// Verifies the password against the stored verifier — `pwd_hash` when the
    /// library has one, `magic` otherwise — derives the file encryption key, and
    /// caches it.
    pub async fn set_password(
        password_manager: &infra::crypto::password_manager::PasswordManager,
        repos: &Repositories,
        repo_id: &str,
        user_id: i32,
        password: &str,
    ) -> Result<(), AppError> {
        let repo_model = repos
            .repo
            .find_by_id(repo_id)
            .await?
            .ok_or_else(|| AppError::NotFound("repo not found".into()))?;

        if repo_model.encrypted == 0 {
            return Err(AppError::BadRequest("repo is not encrypted".into()));
        }

        let random_key = repo_model
            .random_key
            .as_deref()
            .ok_or_else(|| AppError::BadRequest("repo has no random_key".into()))?;

        let enc_version = repo_model.enc_version as i32;
        let salt = infra::crypto::key_derivation::effective_salt(enc_version, &repo_model.salt)
            .map_err(|e| AppError::BadRequest(format!("{e}")))?;

        password_manager
            .set_password(
                repo_id,
                user_id,
                password,
                &infra::crypto::password_manager::RepoKeyMaterial {
                    enc_version,
                    magic: repo_model.magic.as_deref(),
                    random_key,
                    salt,
                    pwd_hash: repo_model.pwd_hash.as_deref(),
                    pwd_hash_algo: repo_model.pwd_hash_algo.as_deref(),
                    pwd_hash_params: repo_model.pwd_hash_params.as_deref(),
                },
            )
            .await
    }

    /// Change the password for an encrypted repo: verify the old one, derive the
    /// new verifier (`pwd_hash` or `magic`), re-encrypt `random_key` under the new
    /// password, then store the new verifier and `random_key`.
    pub async fn change_password(
        password_manager: &infra::crypto::password_manager::PasswordManager,
        repos: &Repositories,
        repo_id: &str,
        user_id: i32,
        old_password: &str,
        new_password: &str,
    ) -> Result<(), AppError> {
        let repo_model = repos
            .repo
            .find_by_id(repo_id)
            .await?
            .ok_or_else(|| AppError::NotFound("repo not found".into()))?;

        if repo_model.encrypted == 0 {
            return Err(AppError::BadRequest("repo is not encrypted".into()));
        }

        let enc_version = repo_model.enc_version as i32;
        let random_key = repo_model
            .random_key
            .as_deref()
            .ok_or_else(|| AppError::BadRequest("repo has no random_key".into()))?;
        let salt = infra::crypto::key_derivation::effective_salt(enc_version, &repo_model.salt)
            .map_err(|e| AppError::BadRequest(format!("{e}")))?;

        // Verify the old password via password_manager.
        password_manager
            .set_password(
                repo_id,
                user_id,
                old_password,
                &infra::crypto::password_manager::RepoKeyMaterial {
                    enc_version,
                    magic: repo_model.magic.as_deref(),
                    random_key,
                    salt,
                    pwd_hash: repo_model.pwd_hash.as_deref(),
                    pwd_hash_algo: repo_model.pwd_hash_algo.as_deref(),
                    pwd_hash_params: repo_model.pwd_hash_params.as_deref(),
                },
            )
            .await?;

        // Regenerate the verifier. A `pwd_hash` library keeps its algorithm and
        // parameters — upstream's `pwd_hash_algo` is a property of the library, not
        // of the password — and stays without a `magic`.
        let new_verifier = match repo_model.pwd_hash_algo.as_deref() {
            Some(algo) => {
                // Offloaded behind the KDF gate: a stored library can predate the
                // creation policy, so its cost is not assumed to be small.
                let hash = infra::crypto::pwd_hash::derive_pwd_hash_async(
                    repo_id.to_owned(),
                    new_password.to_owned(),
                    enc_version,
                    salt.to_owned(),
                    algo.to_owned(),
                    repo_model.pwd_hash_params.clone(),
                )
                .await
                .map_err(|e| AppError::BadRequest(format!("pwd_hash generation failed: {e}")))?;
                UpdateRepoKeysParams {
                    magic: None,
                    pwd_hash: Some(hash),
                    pwd_hash_algo: Some(algo.to_string()),
                    pwd_hash_params: repo_model.pwd_hash_params.clone(),
                    ..Default::default()
                }
            }
            None => {
                // A library with neither verifier is corrupt: refuse rather than
                // rotating it into a state nothing can unlock.
                if repo_model.magic.is_none() {
                    return Err(AppError::BadRequest("repo has no magic".into()));
                }
                let new_magic = infra::crypto::key_derivation::generate_magic(
                    repo_id,
                    new_password,
                    enc_version,
                    salt,
                )
                .map_err(|e| AppError::BadRequest(format!("magic generation failed: {e}")))?;
                UpdateRepoKeysParams {
                    magic: Some(new_magic),
                    ..Default::default()
                }
            }
        };

        // Decrypt the old random_key to the 32-byte library secret, then wrap it
        // again under the new password. Both directions are the crate's one
        // implementation of the stored format, so rotation cannot drift from the
        // reader.
        let secret_key = infra::crypto::key_derivation::unwrap_repo_secret_key(
            old_password,
            random_key,
            enc_version,
            salt,
        )
        .map_err(|e| AppError::BadRequest(format!("failed to decrypt random_key: {e}")))?;
        let new_random_key = infra::crypto::key_derivation::wrap_repo_secret_key(
            &secret_key,
            new_password,
            enc_version,
            salt,
        )
        .map_err(|e| AppError::BadRequest(format!("failed to encrypt random_key: {e}")))?;

        repos
            .repo
            .update_repo_keys(
                repo_id,
                UpdateRepoKeysParams {
                    random_key: Some(new_random_key),
                    ..new_verifier
                },
            )
            .await?;

        // Drop every cached key for this library, not just the caller's: rotation
        // rewrites the repo-wide verifier and `random_key`, so any other session
        // still holding the old key must stop being able to decrypt.
        let _ = user_id;
        password_manager.remove_repo(repo_id).await;

        Ok(())
    }
}
