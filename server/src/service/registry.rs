//! The repository aggregate, owned by the service layer.
//!
//! Adapters (handlers, the Web UI, WebDAV, middleware) reach repository work only
//! through the [`AppState`] service factory methods defined below. The handle
//! itself lives here, behind a module-private field, so a new adapter-side query
//! is a compile error instead of a review comment; the integration-test harness
//! constructs the aggregate and passes it to
//! [`AppState::new_with_repositories`].
//!
//! The factories are defined in this module rather than in `lib.rs`: only a
//! module inside [`crate::service`] can reach the `Services::repos` accessor.

use std::sync::Arc;

use base::error::AppError;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

use crate::AppState;
use crate::repository::Repositories;

/// The repository aggregate the running server was built with.
///
/// It has no behaviour of its own; the accessor is deliberately visible only
/// inside the service layer (see the module docs).
pub struct Services {
    repos: Arc<Repositories>,
}

impl Services {
    pub(crate) fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    /// The aggregate, for the service factories in this module.
    pub(in crate::service) fn repos(&self) -> &Arc<Repositories> {
        &self.repos
    }
}

impl AppState {
    /// Rebuild uncommitted block quota reservations from the durable pending
    /// ledger once per process generation.
    ///
    /// The in-memory reservation is what stops a client from uploading blocks
    /// without ever committing. A restart would otherwise forget every
    /// reservation while the blocks stay on disk, letting the same account
    /// upload another full quota before the pending ledger expires. Runs lazily
    /// before the first block write, so startup stays synchronous and a failed
    /// read is reported only to that request.
    pub async fn ensure_pending_quota_reservations(&self) -> Result<(), AppError> {
        let result = self
            .quota_seed
            .get_or_init(|| async {
                self.seed_pending_quota_reservations()
                    .await
                    .map_err(|error| error.to_string())
            })
            .await
            .clone();
        result.map_err(AppError::internal)
    }

    async fn seed_pending_quota_reservations(&self) -> Result<(), AppError> {
        let repos = self.services.repos();
        let rows = self
            .db
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT p.repo_id, p.block_id, r.owner_id FROM pending_blocks p \
                 JOIN repos r ON r.id = p.repo_id",
            ))
            .await?;
        let mut seeded = 0usize;
        for row in rows {
            let repo_id: String = row.try_get("", "repo_id")?;
            let block_id: String = row.try_get("", "block_id")?;
            let owner_id: i32 = row.try_get("", "owner_id")?;
            match self.block_store.block_size(&repo_id, &block_id).await {
                Ok(bytes) if bytes > 0 => {
                    if repos
                        .quota_cache
                        .seed_block_reservation(owner_id, &repo_id, &block_id, bytes)
                    {
                        seeded += 1;
                    }
                }
                Ok(_) => {}
                Err(error) => tracing::debug!(
                    repo_id = %repo_id,
                    block_id = %block_id,
                    "pending block has no readable block file; skipping quota rebuild: {error}"
                ),
            }
        }
        if seeded > 0 {
            tracing::info!(
                blocks = seeded,
                "restored uncommitted block quota reservations from the pending ledger"
            );
        }
        Ok(())
    }

    pub fn file_service(&self) -> crate::service::fs::file::FileService {
        crate::service::fs::file::FileService::new(
            self.services.repos().clone(),
            self.db.clone(),
            self.block_store.clone(),
            self.indexer.clone(),
            self.index_scheduler(),
            self.token_manager.clone(),
            self.config.clone(),
            self.notification_manager.clone(),
        )
    }

    pub fn dir_service(&self) -> crate::service::fs::dir::DirService {
        crate::service::fs::dir::DirService::new(
            self.services.repos().clone(),
            self.db.clone(),
            self.indexer.clone(),
            self.index_scheduler(),
            self.block_store.clone(),
            self.config.clone(),
        )
    }

    pub fn metadata_service(&self) -> crate::service::fs::metadata::MetadataService {
        crate::service::fs::metadata::MetadataService::new(
            self.services.repos().clone(),
            self.config.clone(),
        )
    }

    pub fn fileops_service(&self) -> crate::service::fs::fileops::FileOpsService {
        crate::service::fs::fileops::FileOpsService::new(
            self.db.clone(),
            self.services.repos().clone(),
            self.indexer.clone(),
            self.index_scheduler(),
            self.config.clone(),
        )
    }

    pub fn starred_service(&self) -> crate::service::fs::starred::StarredService {
        crate::service::fs::starred::StarredService::new(self.services.repos().clone())
    }

    pub fn search_service(&self) -> crate::service::fs::search::SearchService {
        crate::service::fs::search::SearchService::new(
            self.services.repos().clone(),
            self.indexer.clone(),
        )
    }

    pub fn thumbnail_service(&self) -> crate::service::fs::thumbnail::ThumbnailService {
        crate::service::fs::thumbnail::ThumbnailService::new(
            self.services.repos().clone(),
            self.block_store.clone(),
            Arc::new(self.config().storage.thumbnail_dir.clone()),
            Arc::new(self.config().storage.temp_dir.clone()),
            Arc::new(self.config().storage.ffmpeg_path.clone()),
        )
    }

    pub fn exif_service(&self) -> crate::service::fs::exif::ExifService {
        crate::service::fs::exif::ExifService::new(
            self.services.repos().clone(),
            self.block_store.clone(),
        )
    }

    pub fn avatar_service(&self) -> crate::service::user::AvatarService {
        crate::service::user::AvatarService::new(
            self.services.repos().clone(),
            Arc::new(self.config().storage.avatar_dir.clone()),
        )
    }

    pub fn login_service(&self) -> crate::service::auth::login::LoginService {
        crate::service::auth::login::LoginService::new(
            self.services.repos().clone(),
            self.config().auth.password_hash_iterations,
            self.config().auth.api_token_ttl_days,
            self.auth_limiters.login.clone(),
            self.auth_limiters.totp.clone(),
        )
    }

    pub fn sso_service(&self) -> crate::service::auth::sso::SsoService {
        crate::service::auth::sso::SsoService::new(
            self.services.repos().clone(),
            self.config().auth.api_token_ttl_days,
            self.config().server.sso_enabled,
        )
    }

    pub fn admin_user_service(&self) -> crate::service::admin::AdminUserService {
        crate::service::admin::AdminUserService::new(self.services.repos().clone())
            .with_token_manager(self.token_manager.clone())
    }

    pub fn admin_service(&self) -> crate::service::admin::AdminService {
        crate::service::admin::AdminService::new(self.services.repos().clone())
    }

    pub fn sync_service(&self) -> crate::service::sync::SyncService {
        crate::service::sync::SyncService::new(
            self.services.repos().clone(),
            self.db.clone(),
            self.block_store.clone(),
            self.indexer.clone(),
            self.index_scheduler(),
        )
    }

    /// The account-profile service.
    pub fn account_service(&self) -> crate::service::user::account::AccountService {
        crate::service::user::account::AccountService::new(self.services.repos().clone())
    }

    /// The credential inventory service (browser sessions, API keys, sync tokens).
    pub fn credential_service(&self) -> crate::service::credential::CredentialService {
        crate::service::credential::CredentialService::new(self.services.repos().clone())
    }

    /// The device-unlink service.
    pub fn device_service(&self) -> crate::service::user::device::DeviceService {
        crate::service::user::device::DeviceService::new(self.services.repos().clone())
    }

    /// The two-factor settings service.
    pub fn two_factor_service(&self) -> crate::service::auth::two_factor::TwoFactorService {
        crate::service::auth::two_factor::TwoFactorService::new(self.services.repos().clone())
    }

    /// The invitation-code service.
    pub fn invitation_service(&self) -> crate::service::user::invitation::InvitationService {
        crate::service::user::invitation::InvitationService::new(self.services.repos().clone())
    }

    /// The account registration service.
    pub fn registration_service(&self) -> crate::service::auth::registration::RegistrationService {
        crate::service::auth::registration::RegistrationService::new(self.services.repos().clone())
    }

    /// The password-reset service, able to revoke in-memory capability URLs on a reset.
    pub fn password_reset_service(
        &self,
    ) -> crate::service::auth::password_reset::PasswordResetService {
        crate::service::auth::password_reset::PasswordResetService::with_token_manager(
            self.services.repos().clone(),
            self.token_manager.clone(),
        )
    }

    /// The email-verification service.
    pub fn email_verification_service(
        &self,
    ) -> crate::service::auth::email_verification::EmailVerificationService {
        crate::service::auth::email_verification::EmailVerificationService::new(
            self.services.repos().clone(),
        )
    }

    /// The library-share admin service; `site_origin` is the absolute origin the
    /// page links are built from.
    pub fn library_share_service(
        &self,
        site_origin: &str,
    ) -> crate::service::sharing::library::LibraryShareService {
        crate::service::sharing::library::LibraryShareService::new(
            self.services.repos().clone(),
            site_origin.to_string(),
        )
    }

    /// The membership permission checks.
    pub fn permission_service(&self) -> crate::service::permission::PermissionService {
        crate::service::permission::PermissionService::new(self.services.repos().clone())
    }

    /// The repository-tree reader (head, directory listings, file reads).
    pub fn repo_tree_service(&self) -> crate::service::fs::tree::RepoTree {
        crate::service::fs::tree::RepoTree::new(self.services.repos().clone())
    }

    /// Trash and deleted-library operations.
    pub fn trash_service(&self) -> crate::service::facades::TrashFacade {
        crate::service::facades::TrashFacade::new(
            self.services.repos().clone(),
            self.config.get().storage.thumbnail_dir.clone(),
        )
    }

    /// Share-link reads and mutations.
    pub fn share_link_service(&self) -> crate::service::facades::ShareLinkFacade {
        crate::service::facades::ShareLinkFacade::new(self.services.repos().clone())
    }

    /// Upload-link reads and mutations.
    pub fn upload_link_service(&self) -> crate::service::facades::UploadLinkFacade {
        crate::service::facades::UploadLinkFacade::new(self.services.repos().clone())
    }

    /// The shares pages' combined link read model.
    pub fn sharing_page_service(&self) -> crate::service::facades::SharingPageFacade {
        crate::service::facades::SharingPageFacade::new(self.services.repos().clone())
    }

    /// Library metadata, listing and sync-token operations.
    pub fn repo_service(&self) -> crate::service::facades::RepoFacade {
        crate::service::facades::RepoFacade::new(
            self.services.repos().clone(),
            self.config.get().storage.thumbnail_dir.clone(),
        )
    }

    /// Unified API key management.
    pub fn api_key_service(&self) -> crate::service::facades::ApiKeyFacade {
        crate::service::facades::ApiKeyFacade::new(self.services.repos().clone())
    }

    /// File history and historical reversion.
    pub fn history_service(&self) -> crate::service::facades::HistoryFacade {
        crate::service::facades::HistoryFacade::new(self.services.repos().clone())
    }

    /// Web UI file-browser and preview data assembly.
    pub fn browse_service(&self) -> crate::service::facades::BrowseFacade {
        crate::service::facades::BrowseFacade::new(self.services.repos().clone())
    }

    /// Storage-quota reservations and releases.
    pub fn quota_service(&self) -> crate::service::facades::QuotaFacade {
        crate::service::facades::QuotaFacade::new(self.services.repos().clone())
    }

    /// Directory-listing display fields (modifier names, file locks).
    pub fn dir_meta_service(&self) -> crate::service::facades::DirFacade {
        crate::service::facades::DirFacade::new(self.services.repos().clone())
    }

    /// Activity-log reads.
    pub fn activity_service(&self) -> crate::service::facades::ActivityFacade {
        crate::service::facades::ActivityFacade::new(self.services.repos().clone())
    }

    /// The sysadmin outbox read model and row actions.
    pub fn mail_admin_service(&self) -> crate::service::facades::MailAdminFacade {
        crate::service::facades::MailAdminFacade::new(self.services.repos().clone())
    }

    /// The task-system run list page.
    pub fn admin_task_service(&self) -> crate::service::facades::AdminTaskFacade {
        crate::service::facades::AdminTaskFacade::new(self.services.repos().clone())
    }

    /// Account-state reads for the request extractors.
    pub fn account_state_service(&self) -> crate::service::facades::AccountStateFacade {
        crate::service::facades::AccountStateFacade::new(self.services.repos().clone())
    }

    /// Browser-session and credential lifecycle operations.
    pub fn session_service(&self) -> crate::service::facades::SessionFacade {
        crate::service::facades::SessionFacade::new(self.services.repos().clone())
    }

    /// The desktop client's one-time login handoff.
    pub fn client_login_service(&self) -> crate::service::facades::ClientLoginFacade {
        crate::service::facades::ClientLoginFacade::new(self.services.repos().clone())
    }

    /// Request credential resolution for the API, sync and WebDAV extractors.
    pub fn request_auth_service(&self) -> crate::service::facades::RequestAuthFacade {
        crate::service::facades::RequestAuthFacade::new(self.services.repos().clone())
    }

    /// Protocol-level filesystem reads.
    pub fn fs_protocol_service(&self) -> crate::service::facades::FsProtocolFacade {
        crate::service::facades::FsProtocolFacade::new(self.services.repos().clone())
    }

    /// Request-scoped cleanup of uncommitted upload blocks.
    pub fn upload_cleanup_service(&self) -> crate::service::facades::UploadCleanupFacade {
        crate::service::facades::UploadCleanupFacade::new(self.services.repos().clone())
    }

    /// Encrypted-library password verifier operations.
    pub fn password_service(&self) -> crate::service::facades::PasswordFacade {
        crate::service::facades::PasswordFacade::new(self.services.repos().clone())
    }

    /// In-place file renames (commit + index scheduling).
    pub fn file_mutation_service(&self) -> crate::service::facades::FileMutationFacade {
        crate::service::facades::FileMutationFacade::new(
            self.services.repos().clone(),
            self.config.get().storage.thumbnail_dir.clone(),
        )
    }

    /// The full-text indexing service for an explicit file operation.
    pub fn index_service(&self) -> Result<crate::service::index::IndexService, AppError> {
        let indexer = self.text_indexer()?.clone();
        Ok(crate::service::index::IndexService::new(
            self.services.repos().clone(),
            self.block_store.clone(),
            indexer,
            self.config.clone(),
        ))
    }

    /// The cached left-panel library list for the Web UI shell.
    pub async fn left_panel_repos(
        &self,
        user_id: i32,
    ) -> Result<Vec<crate::service::repo::service::LeftPanelRepo>, AppError> {
        self.left_panel_cache
            .get_for_user(self.services.repos().as_ref(), user_id)
            .await
    }
}
