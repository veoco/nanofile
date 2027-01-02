use std::sync::Arc;

use tokio::sync::Mutex;

use crate::repository::Repositories;
use crate::repository::user::UserAccountUpdate;
use base::error::AppError;
use infra::entity::user;

/// Serializes administrator account mutations so the "at least one active
/// administrator remains" check and the write it guards cannot interleave.
///
/// The server is single-instance (see the data-directory lock); this closes the
/// race between two concurrent demotions/deletions inside that process.
static ADMIN_MUTATION_LOCK: Mutex<()> = Mutex::const_new(());

/// An account that can actually administer the server: administrator, active
/// and email-verified. An unverified or deactivated administrator cannot sign in.
fn is_active_admin(user: &user::Model) -> bool {
    user.is_admin && user.is_active && user.email_verified
}

#[derive(serde::Serialize)]
pub struct UserAdminInfo {
    pub id: i32,
    pub email: String,
    /// Display name (`display_name` → `name` → email local part), used by the
    /// seahub-shaped admin list.
    pub name: String,
    pub is_active: bool,
    pub is_admin: bool,
    pub email_verified: bool,
    pub storage_quota: Option<i64>,
    pub usage: i64,
    pub created_at: i64,
    pub last_login_at: Option<i64>,
}

/// An admin-managed account without its storage usage: the CRUD routes need the
/// identity and the flags, and only the single-user read and the mutation
/// responses need the usage aggregate.
pub struct AdminAccount {
    pub id: i32,
    pub email: String,
    /// Display name (`display_name` → `name` → email local part).
    pub name: String,
    pub is_active: bool,
    pub is_admin: bool,
    pub email_verified: bool,
    pub storage_quota: Option<i64>,
    pub created_at: i64,
    pub last_login_at: Option<i64>,
}

/// An account offered by the administrator's share-dialog picker: the two
/// fields the row renders, without the admin list's quota/usage columns.
pub struct UserDirectoryEntry {
    pub email: String,
    pub name: String,
}

/// A complete administrator edit of one account. Every field is parsed,
/// validated and (for a password) hashed before the service is called, so the
/// service applies the whole change in one transaction or not at all.
#[derive(Debug, Clone, Default)]
pub struct AdminUserUpdate {
    pub is_admin: bool,
    pub is_active: bool,
    pub storage_quota: Option<i64>,
    /// `None` leaves the display name unchanged; `Some(None)` clears it.
    pub display_name: Option<Option<String>>,
    /// An already-validated password hash.
    pub password_hash: Option<String>,
}

fn admin_account(user: user::Model) -> AdminAccount {
    let name = user.nickname();
    AdminAccount {
        id: user.id,
        email: user.email,
        name,
        is_active: user.is_active,
        is_admin: user.is_admin,
        email_verified: user.email_verified,
        storage_quota: user.storage_quota,
        created_at: user.created_at,
        last_login_at: user.last_login_at,
    }
}

fn user_admin_info(user: user::Model, usage: i64) -> UserAdminInfo {
    let name = user.nickname();
    UserAdminInfo {
        id: user.id,
        email: user.email,
        name,
        is_active: user.is_active,
        is_admin: user.is_admin,
        email_verified: user.email_verified,
        storage_quota: user.storage_quota,
        usage,
        created_at: user.created_at,
        last_login_at: user.last_login_at,
    }
}

pub struct AdminUserService {
    repos: Arc<Repositories>,
    /// Present when the service is built from `AppState`; used to drop the
    /// account's outstanding capability URLs when it is deactivated.
    token_manager: Option<Arc<crate::service::auth::access_token::AccessTokenManager>>,
}

impl AdminUserService {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self {
            repos,
            token_manager: None,
        }
    }

    pub fn with_token_manager(
        mut self,
        token_manager: Arc<crate::service::auth::access_token::AccessTokenManager>,
    ) -> Self {
        self.token_manager = Some(token_manager);
        self
    }

    pub async fn list_users(&self) -> Result<Vec<UserAdminInfo>, AppError> {
        let users = self.repos.user.find_all().await?;

        // One grouped SUM query for all owners instead of one per user.
        let user_ids: Vec<i32> = users.iter().map(|u| u.id).collect();
        let usage_by_owner: std::collections::HashMap<i32, i64> = self
            .repos
            .repo
            .sum_sizes_by_owner(&user_ids)
            .await?
            .into_iter()
            .collect();

        let mut result = Vec::with_capacity(users.len());
        for u in users {
            let usage = usage_by_owner.get(&u.id).copied().unwrap_or(0);
            result.push(user_admin_info(u, usage));
        }

        Ok(result)
    }

    /// Active accounts for the administrator's share-dialog picker, sorted by
    /// email. Unlike [`Self::list_users`] this skips the usage aggregate.
    pub async fn list_active_directory(&self) -> Result<Vec<UserDirectoryEntry>, AppError> {
        let mut users: Vec<_> = self
            .repos
            .user
            .find_all()
            .await?
            .into_iter()
            .filter(|user| user.is_active)
            .collect();
        users.sort_by_key(|user| user.email.to_lowercase());
        Ok(users
            .into_iter()
            .map(|user| UserDirectoryEntry {
                name: user.nickname(),
                email: user.email,
            })
            .collect())
    }

    /// One account with its storage usage, or `None` when the email is unknown.
    pub async fn find_by_email(&self, email: &str) -> Result<Option<UserAdminInfo>, AppError> {
        let Some(user) = self.repos.user.find_by_email(email).await? else {
            return Ok(None);
        };
        let usage = self.compute_usage(user.id).await?;
        Ok(Some(user_admin_info(user, usage)))
    }

    /// One account without the usage aggregate. The CRUD routes only need the
    /// identity and the flags; the usage SUM is reserved for the single-user
    /// read and the mutation responses.
    pub async fn find_account_by_email(
        &self,
        email: &str,
    ) -> Result<Option<AdminAccount>, AppError> {
        Ok(self
            .repos
            .user
            .find_by_email(email)
            .await?
            .map(admin_account))
    }

    /// Whether an account with this email exists.
    pub async fn exists_by_email(&self, email: &str) -> Result<bool, AppError> {
        self.repos.user.exists_by_email(email).await
    }

    /// Rewrite an account's display name; `None` clears it.
    pub async fn update_display_name(
        &self,
        user_id: i32,
        display_name: Option<String>,
    ) -> Result<(), AppError> {
        self.repos
            .user
            .update_display_name(user_id, display_name)
            .await
    }

    /// Replace an account's stored password hash; the caller validates and hashes first.
    pub async fn update_password(
        &self,
        user_id: i32,
        password_hash: String,
    ) -> Result<(), AppError> {
        self.repos
            .user
            .update_password(user_id, password_hash)
            .await
    }

    pub async fn compute_usage(&self, user_id: i32) -> Result<i64, AppError> {
        self.repos.compute_user_usage(user_id).await
    }

    /// Create a new user (password should already be hashed); returns the new
    /// row together with its usage. A duplicate address is a conflict for the
    /// caller to translate into its own error shape.
    pub async fn create_user(
        &self,
        email: String,
        password_hash: String,
        is_admin: bool,
        is_active: bool,
        storage_quota: Option<i64>,
    ) -> Result<UserAdminInfo, AppError> {
        if self.repos.user.exists_by_email(&email).await? {
            return Err(AppError::Conflict("user already exists".into()));
        }
        let created = self
            .repos
            .user
            .create_with_params(email, password_hash, is_admin, is_active, storage_quota)
            .await?;
        let usage = self.compute_usage(created.id).await?;
        Ok(user_admin_info(created, usage))
    }

    /// Apply an administrator's account edit atomically and return the updated
    /// row with its usage. Every field is written in one transaction, so a
    /// failure leaves the account exactly as it was.
    pub async fn update_user(
        &self,
        user_id: i32,
        update: AdminUserUpdate,
    ) -> Result<UserAdminInfo, AppError> {
        let _guard = ADMIN_MUTATION_LOCK.lock().await;
        let old = self
            .repos
            .user
            .find_by_id(user_id)
            .await?
            .ok_or_else(|| AppError::NotFound("user not found".into()))?;

        // A shared/public library is managed by its owner, and only an
        // administrator can manage one. Demoting the owner would leave the
        // library nobody can administer, so require the administrator to revoke
        // the sharing first.
        if old.is_admin && !update.is_admin && self.owns_shared_libraries(user_id).await? {
            return Err(AppError::BadRequest(
                "revoke the library sharing before demoting this account".into(),
            ));
        }

        // Never let the last usable administrator demote or deactivate itself
        // (or be demoted/deactivated by anyone): with zero active admins there is
        // no way back in through the application.
        let was_admin = is_active_admin(&old);
        let stays_admin = update.is_admin && update.is_active && old.email_verified;
        if was_admin && !stays_admin && self.active_admin_count().await? <= 1 {
            return Err(AppError::BadRequest(
                "cannot remove the last active administrator; promote or activate another \
                 administrator first"
                    .into(),
            ));
        }

        // Deactivating an account is a revocation, not just a flag: keeping the
        // rows would let every old session, sync token and API key work again as
        // soon as the account is re-enabled, and an unused reset link would keep
        // offering account takeover for the rest of its TTL.
        let was_active = old.is_active;
        let password_changed = update.password_hash.is_some();

        let updated = self
            .repos
            .user
            .apply_account_update(
                user_id,
                UserAccountUpdate {
                    is_admin: update.is_admin,
                    is_active: update.is_active,
                    storage_quota: update.storage_quota,
                    display_name: update.display_name,
                    password_hash: update.password_hash,
                },
            )
            .await?
            .ok_or_else(|| AppError::NotFound("user not found".into()))?;

        // Deactivating an account must revoke the anonymous links it created immediately.
        crate::service::sharing::share::invalidate_link_creator_cache(user_id, None);
        // An administrator changing (or resetting) a password must invalidate every
        // old credential of that account, just like a self-service password change
        // or a reset link does: otherwise a stolen session, API key or sync token
        // outlives the remediation. Deactivation is a revocation too. Both run only
        // after the transaction committed, so a rejected update never revokes anything.
        if password_changed || (was_active && !updated.is_active) {
            crate::service::auth::token::revoke_all_credentials(
                &self.repos,
                self.token_manager.as_ref(),
                user_id,
                None,
            )
            .await?;
        }

        let usage = self.compute_usage(user_id).await?;
        Ok(user_admin_info(updated, usage))
    }

    pub async fn delete_user(&self, user_id: i32) -> Result<(), AppError> {
        let _guard = ADMIN_MUTATION_LOCK.lock().await;
        let target = self
            .repos
            .user
            .find_by_id(user_id)
            .await?
            .ok_or_else(|| AppError::NotFound("user not found".into()))?;
        if is_active_admin(&target) && self.active_admin_count().await? <= 1 {
            return Err(AppError::BadRequest(
                "cannot delete the last active administrator; promote or activate another \
                 administrator first"
                    .into(),
            ));
        }
        // Deleting the owner of a shared/public library would cascade the rows
        // away and silently revoke every recipient. Require the administrator to
        // revoke the sharing first, which also makes the intent explicit.
        if self.owns_shared_libraries(user_id).await? {
            return Err(AppError::BadRequest(
                "revoke the library sharing before deleting this account".into(),
            ));
        }
        // Revoke explicitly before the account row and its foreign-key children
        // disappear: the database cascade covers the token tables, but the shared
        // revocation entry point also clears in-memory capabilities and the other
        // credential families that are not keyed by user id in SQL.
        crate::service::auth::token::revoke_all_credentials(
            &self.repos,
            self.token_manager.as_ref(),
            user_id,
            None,
        )
        .await?;
        // Drop cached link-authorization decisions before this account's rows disappear.
        crate::service::sharing::share::invalidate_link_creator_cache(user_id, None);
        self.repos.user.delete_user(user_id).await?;
        Ok(())
    }

    /// Number of accounts that can currently sign in as an administrator.
    async fn active_admin_count(&self) -> Result<usize, AppError> {
        Ok(self
            .repos
            .user
            .find_all()
            .await?
            .iter()
            .filter(|user| is_active_admin(user))
            .count())
    }

    /// Whether the account owns at least one library whose visibility is not
    /// `private`.
    async fn owns_shared_libraries(&self, user_id: i32) -> Result<bool, AppError> {
        Ok(self
            .repos
            .repo
            .find_by_owner_id(user_id)
            .await?
            .iter()
            .any(|repo| {
                repo.visibility != crate::domain::repo_visibility::RepoVisibility::Private.as_str()
            }))
    }
}
