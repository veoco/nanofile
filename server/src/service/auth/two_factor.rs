//! Two-factor authentication as the Web UI needs it: one user's state, and the
//! operations that move it between "off", "setup pending" and "enabled".
//!
//! The page used to read `user_2fa`, `user_2fa_backup_code` and `s2fa_token` rows
//! itself. That made the pending-setup TTL and the "what does enabling revoke"
//! rules live in an adapter; this module owns them instead and returns plain
//! values (a status, the raw codes once) so the page only renders.

use std::sync::Arc;

use crate::repository::Repositories;
use crate::service::auth::backup_codes::BackupCodeManager;
use crate::service::auth::password::verify_password_async;
use crate::service::auth::totp::TotpManager;
use base::error::AppError;

/// The issuer an authenticator app shows next to the account.
const TOTP_ISSUER: &str = "Nanofile";

/// How many one-time backup codes a verified setup mints.
const BACKUP_CODE_COUNT: usize = 10;

/// How long an unverified TOTP setup stays valid. Long enough to scan the
/// QR/secret, short enough that a session that started a setup and walked away
/// does not leave a password-equivalent seed on the account indefinitely (the
/// seed can be read back from the settings page while it is pending).
const PENDING_SETUP_TTL_SECS: i64 = 10 * 60;

/// Whether a pending setup is older than the TTL. Legacy rows predate the
/// timestamp and are left alone rather than expired by guesswork.
fn pending_setup_expired(pending_since: Option<i64>, now: i64) -> bool {
    pending_since.is_some_and(|started| now.saturating_sub(started) > PENDING_SETUP_TTL_SECS)
}

/// Everything the 2FA page renders about one account.
#[derive(Debug, Clone, Default)]
pub struct TwoFactorStatus {
    pub enabled: bool,
    /// Whether setup is in progress (secret exists but not yet verified).
    pub setup_pending: bool,
    /// The seed to scan while a setup is pending; `None` once enabled, because a
    /// session alone must not be able to read the enabled seed back out.
    pub secret: Option<String>,
    /// Unused and total backup codes, for the enabled state's summary.
    pub codes_left: usize,
    pub codes_total: usize,
}

pub struct TwoFactorService {
    repos: Arc<Repositories>,
}

impl TwoFactorService {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    /// The page state for `user_id`.
    ///
    /// An abandoned pending setup is deleted here rather than merely hidden: its
    /// seed is a password-equivalent secret that must not stay readable on the
    /// page (or in the database) after the TTL.
    pub async fn status(&self, user_id: i32) -> Result<TwoFactorStatus, AppError> {
        let mut two_fa = self.repos.user_2fa.find_by_user_id(user_id).await?;
        if let Some(tf) = two_fa.as_ref()
            && !tf.enabled
            && pending_setup_expired(tf.pending_since, chrono::Utc::now().timestamp())
        {
            let _ = self.repos.user_2fa.delete_by_user_id(user_id).await;
            two_fa = None;
        }

        let enabled = two_fa.as_ref().map(|tf| tf.enabled).unwrap_or(false);
        let setup_pending = two_fa.is_some() && !enabled;
        let secret = if setup_pending {
            two_fa.as_ref().map(|tf| tf.totp_secret.clone())
        } else {
            None
        };

        // Only the enabled state has codes to account for.
        let (codes_left, codes_total) = if enabled {
            let stored = self
                .repos
                .user_2fa_backup_code
                .find_by_user(user_id)
                .await?;
            let left = stored.iter().filter(|code| !code.used).count();
            (left, stored.len())
        } else {
            (0, 0)
        };

        Ok(TwoFactorStatus {
            enabled,
            setup_pending,
            secret,
            codes_left,
            codes_total,
        })
    }

    /// Whether `user_id` has an enabled second factor. The credential and
    /// settings pages only need the flag, not the row.
    pub async fn is_enabled(&self, user_id: i32) -> Result<bool, AppError> {
        Ok(self
            .repos
            .user_2fa
            .find_by_user_id(user_id)
            .await?
            .is_some_and(|tf| tf.enabled))
    }

    /// Verify the account password for a 2FA boundary (starting or disabling a
    /// second factor). A missing account is `Unauthorized`, as on a login path;
    /// the caller keeps the rate limit and the error message.
    pub async fn verify_account_password(
        &self,
        user_id: i32,
        password: String,
        fallback_iterations: u32,
    ) -> Result<bool, AppError> {
        let user_record = self
            .repos
            .user
            .find_by_id(user_id)
            .await?
            .ok_or(AppError::Unauthorized)?;
        Ok(verify_password_async(
            password,
            user_record.password_hash.clone(),
            fallback_iterations,
        )
        .await)
    }

    /// Start (or resume) a TOTP setup.
    ///
    /// A stale pending setup is rotated, not reused: the previous seed may have
    /// been exposed for longer than the TTL allows. Otherwise an existing pending
    /// secret is kept, so a double submission is idempotent.
    ///
    /// The caller checks CSRF, the rate limit and the current password first: this
    /// method assumes those boundaries passed and only persists the pending row.
    pub async fn begin_setup(&self, user_id: i32) -> Result<(), AppError> {
        if let Some(tf) = self.repos.user_2fa.find_by_user_id(user_id).await?
            && !tf.enabled
            && pending_setup_expired(tf.pending_since, chrono::Utc::now().timestamp())
        {
            self.repos.user_2fa.delete_by_user_id(user_id).await?;
        }
        TotpManager::get_or_create_2fa(&self.repos, user_id).await?;
        Ok(())
    }

    /// Verify a code against the pending setup and, when it matches, enable 2FA.
    ///
    /// Returns the freshly minted backup codes on success, or `None` when neither
    /// a TOTP code nor a backup code matched. The codes are returned only here,
    /// once; they are stored hashed.
    ///
    /// Enabling a second factor is an account-security boundary: every credential
    /// minted before it — other sessions, API tokens, keys, sync tokens and 2FA
    /// device trusts — must not survive it. The acting session stays alive, as on
    /// a password change, so the user is not logged out of the page that just
    /// enabled 2FA.
    pub async fn verify_and_enable(
        &self,
        user_id: i32,
        account_name: &str,
        code: &str,
        token_manager: &Arc<crate::AccessTokenManager>,
        keep_session_token: Option<&str>,
    ) -> Result<Option<Vec<String>>, AppError> {
        let two_fa = self
            .repos
            .user_2fa
            .find_by_user_id(user_id)
            .await?
            .ok_or_else(|| AppError::BadRequest("2FA not set up. Click 'Set Up' first.".into()))?;
        if !two_fa.enabled
            && pending_setup_expired(two_fa.pending_since, chrono::Utc::now().timestamp())
        {
            let _ = self.repos.user_2fa.delete_by_user_id(user_id).await;
            return Err(AppError::BadRequest(
                "the two-factor setup expired; start it again".into(),
            ));
        }

        let totp = TotpManager::create_totp(&two_fa.totp_secret, account_name, TOTP_ISSUER)
            .map_err(|e| AppError::internal(e.to_string()))?;

        let code_valid = TotpManager::verify_and_consume(&self.repos, user_id, &totp, code).await;
        let backup_valid = if !code_valid {
            BackupCodeManager::verify_code(&self.repos, user_id, code)
                .await
                .unwrap_or(false)
        } else {
            false
        };

        if !(code_valid || backup_valid) {
            return Ok(None);
        }

        self.repos.user_2fa.set_enabled(user_id, true).await?;
        BackupCodeManager::delete_all_for_user(&self.repos, user_id).await?;
        let fresh_codes = BackupCodeManager::generate_codes(BACKUP_CODE_COUNT);
        BackupCodeManager::store_codes(&self.repos, user_id, &fresh_codes).await?;

        self.repos.s2fa_token.delete_by_user(user_id).await?;
        crate::service::auth::token::revoke_all_credentials(
            &self.repos,
            Some(token_manager),
            user_id,
            keep_session_token,
        )
        .await?;

        Ok(Some(fresh_codes))
    }

    /// Turn 2FA off, deleting the seed, its backup codes and the device trusts
    /// that prove the second factor.
    ///
    /// A device-trust token ("skip 2FA on this device") is proof of the second
    /// factor that is being removed; keeping it would let a stolen one mark a
    /// future 2FA setup as trusted without any code. The caller verifies the
    /// password and clears the rate limit.
    pub async fn disable(&self, user_id: i32) -> Result<(), AppError> {
        self.repos
            .user_2fa
            .find_by_user_id(user_id)
            .await?
            .ok_or_else(|| AppError::BadRequest("2FA is not set up.".into()))?;

        self.repos.user_2fa.delete_by_user_id(user_id).await?;
        BackupCodeManager::delete_all_for_user(&self.repos, user_id).await?;
        self.repos.s2fa_token.delete_by_user(user_id).await?;
        Ok(())
    }

    /// The `otpauth://` URL behind the setup QR code, or `None` when no setup is
    /// pending.
    ///
    /// Only a **pending** setup may expose the seed. Once 2FA is enabled the seed
    /// is the account's second factor, and a session alone (no password) must not
    /// be able to read it back out of a QR image; because "not configured",
    /// "already enabled" and "expired" all answer `None`, the endpoint can answer
    /// `404` for every refusal without revealing which state it refused.
    pub async fn pending_otpauth_url(
        &self,
        user_id: i32,
        account_name: &str,
    ) -> Result<Option<String>, AppError> {
        let Some(two_fa) = self.repos.user_2fa.find_by_user_id(user_id).await? else {
            return Ok(None);
        };
        if two_fa.enabled
            || pending_setup_expired(two_fa.pending_since, chrono::Utc::now().timestamp())
        {
            return Ok(None);
        }

        let totp = TotpManager::create_totp(&two_fa.totp_secret, account_name, TOTP_ISSUER)
            .map_err(|e| AppError::internal(e.to_string()))?;
        Ok(Some(TotpManager::get_otpauth_url(&totp)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_abandoned_setup_expires() {
        let now = 1_700_000_000;
        assert!(pending_setup_expired(
            Some(now - PENDING_SETUP_TTL_SECS - 1),
            now
        ));
        assert!(!pending_setup_expired(Some(now - 1), now));
        // A row written before the timestamp existed stays pending rather than
        // being expired by guesswork.
        assert!(!pending_setup_expired(None, now));
    }
}
