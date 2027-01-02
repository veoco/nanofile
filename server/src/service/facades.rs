//! Adapter-facing service facades.
//!
//! The HTTP handlers, the Web UI, WebDAV and the middleware used to reach the
//! repository aggregate themselves and hand it to service functions. Every operation they need is exposed here instead: each facade owns
//! the aggregate and delegates to the existing service function unchanged, and
//! `AppState` has one factory method per facade (see `lib.rs`), so an adapter never
//! names the repository type.
//!
//! The facades deliberately contain no rules of their own. The service layer stays
//! the single place a policy lives; these types are only the adapter-facing shape
//! of it. A facade whose function needs state the aggregate does not carry (the
//! database connection, the block store, the token manager, the task system, …)
//! takes that state as a parameter on the method rather than growing a second
//! constructor, so the delegation stays a straight pass-through.
//!
//! `IndexService` and the left-panel repo list are the two exceptions that cannot
//! be expressed with the aggregate alone at all: they also need `AppState` fields
//! (`block_store`/`indexer`/`config`, and the left-panel cache). Both are provided
//! directly by `AppState` factories instead of a facade type.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use sea_orm::DatabaseConnection;

use crate::Config;
use crate::domain::device::PeerStamp;
use crate::domain::permission::RepoScope;
use crate::domain::session_source::SessionSource;
use crate::fs::core::RepoHead;
use crate::fs::core::trash::{CursorTrashResult, RevertResult, TrashListResult};
use crate::fs::zip::{ZipFileEntry, ZipLimits};
use crate::i18n::I18n;
use crate::indexer::TextIndexer;
use crate::repository::Repositories;
use crate::service::admin::tasks::RunsPage;
use crate::service::api_key::{ApiKeyUpdate, ApiKeyView, CreatedApiKey, NewApiKey};
use crate::service::auth::access_token::AccessTokenManager;
use crate::service::auth::account_state::AccountState;
use crate::service::auth::client_login::ClientLoginOutcome;
use crate::service::auth::request::{
    AccountCredentialError, ResolvedAccountCredential, SyncIdentity, SyncRequestHints,
};
use crate::service::auth::session::{BrowserSession, WebSession};
use crate::service::fs::browse::{BrowseTag, BrowserPage, LoadPageError, PreviewMeta};
use crate::service::fs::file::FileService;
use crate::service::fs::trash::{TrashPage, TrashRepoRow};
use crate::service::index::IndexScheduler;
use crate::service::mail::admin::EmailOutboxPage;
use crate::service::repo::history::{FileHistoryItem, HistoryChangesResponse};
use crate::service::repo::service::{
    DownloadInfoResponse, EncryptedLibraryPolicy, PwdHash, RepoAccess, RepoEncryption, RepoInfo,
    RepoPasswordMaterial, V21RepoInfo, V21RepoListResponse,
};
use crate::service::sharing::link::{UploadLinkInfo, UploadLinkTokenIdentity};
use crate::service::sharing::page::{LinkScope, SharePageLinks};
use crate::service::sharing::share::ShareLinkInfo;
use crate::service::upload::cleanup::UncommittedBlocks;
use crate::service::upload::temp_file::TempFileManager;
use crate::tasks::TaskSystem;
use base::common::{FsDirData, FsFileData};
use base::error::AppError;
use infra::common::DirEntry;
use infra::config::AuthConfig;
use infra::crypto::password_manager::PasswordManager;
use infra::entity::{deleted_repo, share_link, upload_link};
use infra::storage::DynBlockStorage;

/// Delegate an async facade method to a service function whose first parameter is
/// the repository aggregate.
macro_rules! delegate_async {
    (
        $method:ident ( $( $arg:ident : $ty:ty ),* $(,)? ) -> $ret:ty => $target:path
    ) => {
        pub async fn $method(&self $(, $arg: $ty)*) -> $ret {
            $target(&self.repos $(, $arg)*).await
        }
    };
}

/// Delegate a synchronous facade method to a service function whose first
/// parameter is the repository aggregate.
macro_rules! delegate_sync {
    (
        $method:ident ( $( $arg:ident : $ty:ty ),* $(,)? ) -> $ret:ty => $target:path
    ) => {
        pub fn $method(&self $(, $arg: $ty)*) -> $ret {
            $target(&self.repos $(, $arg)*)
        }
    };
}

/// Trash and deleted-library operations behind the trash endpoints and pages.
pub struct TrashFacade {
    repos: Arc<Repositories>,
    thumbnail_dir: std::path::PathBuf,
}

impl TrashFacade {
    pub fn new(repos: Arc<Repositories>, thumbnail_dir: std::path::PathBuf) -> Self {
        Self {
            repos,
            thumbnail_dir,
        }
    }

    delegate_async! {
        list_trash2(repo_id: &str, page: u32, per_page: u32)
            -> Result<TrashListResult, AppError> => crate::service::fs::trash::list_trash2
    }

    delegate_async! {
        list_trash_cursor(repo_id: &str, cursor: Option<i64>, limit: u32)
            -> Result<CursorTrashResult, AppError> => crate::service::fs::trash::list_trash_cursor
    }

    delegate_async! {
        list_deleted_repos(user_id: i32, scope: &RepoScope)
            -> Result<Vec<deleted_repo::Model>, AppError> => crate::service::fs::trash::list_deleted_repos
    }

    delegate_async! {
        deleted_repos(user_id: i32, scope: &RepoScope)
            -> Result<Vec<TrashRepoRow>, AppError> => crate::service::fs::trash::deleted_repos
    }

    /// One page of the caller's trash across every library they can access.
    pub async fn list_for_user(
        &self,
        db: &DatabaseConnection,
        user_id: i32,
        page: u32,
        per_page: u32,
    ) -> Result<TrashPage, AppError> {
        crate::service::fs::trash::list_for_user(db, &self.repos, user_id, page, per_page).await
    }

    /// Search the caller's trash across every library they can access.
    pub async fn search_for_user(
        &self,
        db: &DatabaseConnection,
        user_id: i32,
        query: &str,
        page: u32,
        per_page: u32,
    ) -> Result<TrashPage, AppError> {
        crate::service::fs::trash::search_for_user(db, &self.repos, user_id, query, page, per_page)
            .await
    }

    /// Restore a map of `commit_id -> paths` from one library's trash.
    #[allow(clippy::too_many_arguments)]
    pub async fn restore_trash_items(
        &self,
        db: &DatabaseConnection,
        repo_id: &str,
        modifier: &str,
        user_id: i32,
        restore_map: HashMap<String, Vec<String>>,
        default_quota: u64,
    ) -> Result<RevertResult, AppError> {
        crate::service::fs::trash::restore_trash_items(
            db,
            &self.repos,
            repo_id,
            modifier,
            user_id,
            restore_map,
            default_quota,
        )
        .await
    }

    /// Restore the named entries of one commit from the trash.
    #[allow(clippy::too_many_arguments)]
    pub async fn restore_dirents(
        &self,
        db: &DatabaseConnection,
        repo_id: &str,
        modifier: &str,
        user_id: i32,
        commit_id: &str,
        paths: Vec<String>,
        default_quota: u64,
    ) -> Result<RevertResult, AppError> {
        crate::service::fs::trash::restore_dirents(
            db,
            &self.repos,
            repo_id,
            modifier,
            user_id,
            commit_id,
            paths,
            default_quota,
        )
        .await
    }

    /// Empty the entries older than `keep_days` and record the cleanup activity.
    pub async fn clean_trash(
        &self,
        db: &DatabaseConnection,
        repo_id: &str,
        user_id: i32,
        keep_days: Option<i64>,
    ) -> Result<u64, AppError> {
        crate::service::fs::trash::clean_trash(db, &self.repos, repo_id, user_id, keep_days).await
    }

    /// Restore one library from the trash.
    pub async fn restore_deleted_repo(
        &self,
        db: &DatabaseConnection,
        repo_id: &str,
        user_id: i32,
        default_quota: u64,
    ) -> Result<(), AppError> {
        crate::service::fs::trash::restore_deleted_repo(
            db,
            &self.repos,
            repo_id,
            user_id,
            default_quota,
        )
        .await
    }

    /// Permanently delete one library from the trash and reclaim its blocks.
    pub async fn purge_deleted_repo(
        &self,
        db: &DatabaseConnection,
        block_store: &DynBlockStorage,
        repo_id: &str,
        user_id: i32,
    ) -> Result<(), AppError> {
        crate::service::fs::trash::purge_deleted_repo(
            db,
            &self.repos,
            block_store,
            repo_id,
            user_id,
        )
        .await?;
        crate::service::fs::thumbnail::remove_repo_cache(&self.thumbnail_dir, repo_id).await;
        Ok(())
    }

    /// Empty every library in the caller's trash that the credential may write to.
    pub async fn purge_deleted_repos_of_owner(
        &self,
        db: &DatabaseConnection,
        block_store: &DynBlockStorage,
        user_id: i32,
        scope: &RepoScope,
    ) -> Result<Vec<String>, AppError> {
        let purged = crate::service::fs::trash::purge_deleted_repos_of_owner(
            db,
            &self.repos,
            block_store,
            user_id,
            scope,
        )
        .await?;
        for repo_id in &purged {
            crate::service::fs::thumbnail::remove_repo_cache(&self.thumbnail_dir, repo_id).await;
        }
        Ok(purged)
    }
}

/// Share-link reads and mutations behind the link endpoints and the shares pages.
pub struct ShareLinkFacade {
    repos: Arc<Repositories>,
}

impl ShareLinkFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    delegate_async! {
        list_share_links(base_url: &str, user_id: i32)
            -> Result<Vec<ShareLinkInfo>, AppError> => crate::service::sharing::share::list_share_links
    }

    delegate_async! {
        list_share_links_for_path(base_url: &str, repo_id: &str, path: &str, creator_id: i32)
            -> Result<Vec<ShareLinkInfo>, AppError>
            => crate::service::sharing::share::list_share_links_for_path
    }

    /// Shared creation path of the v2, v2.1 and web-form handlers.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_share_link_impl(
        &self,
        config: &Config,
        repo_id: &str,
        path: &str,
        password: Option<&str>,
        expires_at: Option<i64>,
        description: Option<String>,
        creator_id: i32,
        scope: &RepoScope,
    ) -> Result<ShareLinkInfo, AppError> {
        crate::service::sharing::share::create_share_link_impl(
            &self.repos,
            config,
            repo_id,
            path,
            password,
            expires_at,
            description,
            creator_id,
            scope,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_share_link(
        &self,
        config: &Config,
        repo_id: &str,
        path: &str,
        password: Option<&str>,
        expires_at: Option<i64>,
        creator_id: i32,
        scope: &RepoScope,
    ) -> Result<ShareLinkInfo, AppError> {
        crate::service::sharing::share::create_share_link(
            &self.repos,
            config,
            repo_id,
            path,
            password,
            expires_at,
            creator_id,
            scope,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_share_link_v21(
        &self,
        config: &Config,
        repo_id: &str,
        path: &str,
        password: Option<&str>,
        expire_days: Option<i64>,
        description: Option<&str>,
        creator_id: i32,
        scope: &RepoScope,
    ) -> Result<ShareLinkInfo, AppError> {
        crate::service::sharing::share::create_share_link_v21(
            &self.repos,
            config,
            repo_id,
            path,
            password,
            expire_days,
            description,
            creator_id,
            scope,
        )
        .await
    }

    delegate_async! {
        get_share_link_v21(base_url: &str, token: &str, user_id: i32, scope: &RepoScope)
            -> Result<ShareLinkInfo, AppError> => crate::service::sharing::share::get_share_link_v21
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_share_link_v21(
        &self,
        config: &Config,
        token: &str,
        user_id: i32,
        password: Option<Option<String>>,
        expire_days: Option<Option<i64>>,
        description: Option<Option<String>>,
        scope: &RepoScope,
    ) -> Result<ShareLinkInfo, AppError> {
        crate::service::sharing::share::update_share_link_v21(
            config,
            &self.repos,
            token,
            user_id,
            password,
            expire_days,
            description,
            scope,
        )
        .await
    }

    delegate_async! {
        delete_share_link_v21(token: &str, user_id: i32, scope: &RepoScope)
            -> Result<bool, AppError> => crate::service::sharing::share::delete_share_link_v21
    }

    delegate_async! {
        delete_share_link(token: &str, user_id: i32, scope: &RepoScope)
            -> Result<(), AppError> => crate::service::sharing::share::delete_share_link
    }

    delegate_async! {
        delete_share_link_as_admin(token: &str)
            -> Result<bool, AppError> => crate::service::sharing::share::delete_share_link_as_admin
    }

    delegate_sync! {
        increment_view_cnt(link_id: i32) -> () => crate::service::sharing::share::increment_view_cnt
    }

    delegate_async! {
        resolve_share_link(token: &str)
            -> Result<share_link::Model, AppError> => crate::service::sharing::share::resolve_share_link
    }

    delegate_async! {
        link_creator_may_access(creator_id: i32, repo_id: &str, need_write: bool) -> bool
            => crate::service::sharing::share::link_creator_may_access
    }
}

/// Upload-link reads and mutations behind the link endpoints and the shares pages.
pub struct UploadLinkFacade {
    repos: Arc<Repositories>,
}

impl UploadLinkFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_upload_link(
        &self,
        config: &Config,
        repo_id: &str,
        path: &str,
        password: Option<&str>,
        expires_at: Option<i64>,
        creator_id: i32,
        scope: &RepoScope,
    ) -> Result<UploadLinkInfo, AppError> {
        crate::service::sharing::link::create_upload_link(
            &self.repos,
            config,
            repo_id,
            path,
            password,
            expires_at,
            creator_id,
            scope,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_upload_link_v21(
        &self,
        config: &Config,
        repo_id: &str,
        path: &str,
        password: Option<String>,
        expire_days: Option<i64>,
        description: Option<String>,
        creator_id: i32,
        scope: &RepoScope,
    ) -> Result<UploadLinkInfo, AppError> {
        crate::service::sharing::link::create_upload_link_v21(
            &self.repos,
            config,
            repo_id,
            path,
            password,
            expire_days,
            description,
            creator_id,
            scope,
        )
        .await
    }

    delegate_async! {
        list_upload_links_v21(user_id: i32)
            -> Result<Vec<serde_json::Value>, AppError> => crate::service::sharing::link::list_upload_links_v21
    }

    delegate_async! {
        list_upload_links_for_path(repo_id: &str, path: &str, creator_id: i32)
            -> Result<Vec<serde_json::Value>, AppError>
            => crate::service::sharing::link::list_upload_links_for_path
    }

    delegate_async! {
        list_upload_links_for_repo_v21(base_url: &str, repo_id: &str, creator_id: i32)
            -> Result<Vec<serde_json::Value>, AppError>
            => crate::service::sharing::link::list_upload_links_for_repo_v21
    }

    delegate_async! {
        get_upload_link_v21(base_url: &str, token: &str, user_id: i32, scope: &RepoScope)
            -> Result<serde_json::Value, AppError>
            => crate::service::sharing::link::get_upload_link_v21
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_upload_link_v21(
        &self,
        config: &Config,
        token: &str,
        user_id: i32,
        expire_days: Option<Option<i64>>,
        password: Option<Option<String>>,
        description: Option<Option<String>>,
        scope: &RepoScope,
    ) -> Result<(bool, i32), AppError> {
        crate::service::sharing::link::update_upload_link_v21(
            &self.repos,
            config,
            token,
            user_id,
            expire_days,
            password,
            description,
            scope,
        )
        .await
    }

    delegate_async! {
        delete_upload_link_v21_by_token(
            token: &str,
            user_id: i32,
            token_manager: Option<&Arc<AccessTokenManager>>,
            scope: &RepoScope,
        ) -> Result<bool, AppError>
            => crate::service::sharing::link::delete_upload_link_v21_by_token
    }

    delegate_async! {
        delete_upload_link(
            token: &str,
            user_id: i32,
            token_manager: Option<&Arc<AccessTokenManager>>,
            scope: &RepoScope,
        ) -> Result<(), AppError> => crate::service::sharing::link::delete_upload_link
    }

    delegate_async! {
        delete_upload_link_as_admin(
            token: &str,
            token_manager: Option<&Arc<AccessTokenManager>>,
        ) -> Result<bool, AppError> => crate::service::sharing::link::delete_upload_link_as_admin
    }

    delegate_async! {
        clean_invalid_upload_links_v21(user_id: i32, scope: &RepoScope)
            -> Result<i32, AppError> => crate::service::sharing::link::clean_invalid_upload_links_v21
    }

    delegate_async! {
        upload_link_token_identity(repo_id: &str, creator_id: i32)
            -> Result<UploadLinkTokenIdentity, AppError>
            => crate::service::sharing::link::upload_link_token_identity
    }

    delegate_async! {
        resolve_upload_link(token: &str)
            -> Result<upload_link::Model, AppError> => crate::service::sharing::link::resolve_upload_link
    }

    /// Fire-and-forget view count increment; the clone is the spawned task's own.
    pub fn increment_upload_view_cnt(&self, link_id: i32) {
        crate::service::sharing::link::increment_upload_view_cnt(self.repos.clone(), link_id);
    }
}

/// The shares pages' combined share-link and upload-link read model.
pub struct SharingPageFacade {
    repos: Arc<Repositories>,
}

impl SharingPageFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    delegate_async! {
        load_links(config: &Config, scope: LinkScope)
            -> Result<SharePageLinks, AppError> => crate::service::sharing::page::load_links
    }
}

/// Library metadata, listing and sync-token operations.
pub struct RepoFacade {
    repos: Arc<Repositories>,
    thumbnail_dir: std::path::PathBuf,
}

impl RepoFacade {
    pub fn new(repos: Arc<Repositories>, thumbnail_dir: std::path::PathBuf) -> Self {
        Self {
            repos,
            thumbnail_dir,
        }
    }

    delegate_async! {
        encryption(repo_id: &str)
            -> Result<Option<RepoEncryption>, AppError> => crate::service::repo::service::RepoService::encryption
    }

    delegate_async! {
        password_material(repo_id: &str)
            -> Result<Option<RepoPasswordMaterial>, AppError>
            => crate::service::repo::service::RepoService::password_material
    }

    delegate_async! {
        list_repos(user_id: i32, email: &str)
            -> Result<Vec<RepoInfo>, AppError> => crate::service::repo::service::RepoService::list_repos
    }

    delegate_async! {
        get_repo(repo_id: &str, user_id: i32, email: &str)
            -> Result<RepoInfo, AppError> => crate::service::repo::service::RepoService::get_repo
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_repo(
        &self,
        db: &DatabaseConnection,
        user_id: i32,
        email: &str,
        name: &str,
        desc: &str,
        repo_id_opt: Option<String>,
        encrypted_val: i32,
        enc_version_val: i32,
        magic: Option<String>,
        random_key: Option<String>,
        salt: Option<String>,
        pwd_hash: PwdHash,
        passwd: Option<&str>,
        policy: &EncryptedLibraryPolicy,
        peer: Option<&PeerStamp>,
        sync_token_ttl_days: u64,
    ) -> Result<RepoInfo, AppError> {
        crate::service::repo::service::RepoService::create_repo(
            db,
            &self.repos,
            user_id,
            email,
            name,
            desc,
            repo_id_opt,
            encrypted_val,
            enc_version_val,
            magic,
            random_key,
            salt,
            pwd_hash,
            passwd,
            policy,
            peer,
            sync_token_ttl_days,
        )
        .await
    }

    pub async fn rename_repo(
        &self,
        db: &DatabaseConnection,
        repo_id: &str,
        user_id: i32,
        new_name: &str,
    ) -> Result<(), AppError> {
        crate::service::repo::service::RepoService::rename_repo(
            db,
            &self.repos,
            repo_id,
            user_id,
            new_name,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_repo(
        &self,
        db: &DatabaseConnection,
        repo_id: &str,
        user_id: i32,
        new_name: Option<String>,
        new_description: Option<String>,
        history_limit: Option<i32>,
        history_ttl_days: Option<i32>,
    ) -> Result<(), AppError> {
        crate::service::repo::service::RepoService::update_repo(
            db,
            &self.repos,
            repo_id,
            user_id,
            new_name,
            new_description,
            history_limit,
            history_ttl_days,
        )
        .await
    }

    pub async fn delete_repo(
        &self,
        db: &DatabaseConnection,
        repo_id: &str,
        user_id: i32,
    ) -> Result<(), AppError> {
        crate::service::repo::service::RepoService::delete_repo(db, &self.repos, repo_id, user_id)
            .await?;
        crate::service::fs::thumbnail::remove_repo_cache(&self.thumbnail_dir, repo_id).await;
        Ok(())
    }

    delegate_async! {
        download_info(
            repo_id: &str,
            user_id: i32,
            peer: Option<&PeerStamp>,
            sync_token_ttl_days: u64,
        ) -> Result<DownloadInfoResponse, AppError>
            => crate::service::repo::service::RepoService::download_info
    }

    delegate_async! {
        get_upload_link(
            token_manager: &AccessTokenManager,
            base_url: &str,
            repo_id: &str,
            user_id: i32,
            email: &str,
            parent_dir: &str,
            from: Option<&str>,
            replace: Option<&str>,
        ) -> Result<String, AppError>
            => crate::service::repo::service::RepoService::get_upload_link
    }

    delegate_async! {
        get_update_link(
            token_manager: &AccessTokenManager,
            base_url: &str,
            repo_id: &str,
            user_id: i32,
            email: &str,
            parent_dir: &str,
            from: Option<&str>,
        ) -> Result<String, AppError>
            => crate::service::repo::service::RepoService::get_update_link
    }

    delegate_async! {
        repo_tokens(
            repo_ids: &[&str],
            user_id: i32,
            peer: Option<&PeerStamp>,
            sync_token_ttl_days: u64,
        ) -> Result<HashMap<String, String>, AppError>
            => crate::service::repo::service::RepoService::repo_tokens
    }

    delegate_async! {
        list_repos_v21(user_id: i32, email: &str)
            -> Result<V21RepoListResponse, AppError>
            => crate::service::repo::service::RepoService::list_repos_v21
    }

    delegate_async! {
        get_repo_v21(repo_id: &str, user_id: i32, email: &str)
            -> Result<V21RepoInfo, AppError>
            => crate::service::repo::service::RepoService::get_repo_v21
    }

    delegate_async! {
        default_repo_id(user_id: i32)
            -> Result<Option<String>, AppError>
            => crate::service::repo::service::RepoService::default_repo_id
    }

    /// Every library the caller can reach, with the owner identity resolved.
    ///
    /// The row type is crate-private, so the method is too; adapters in this crate
    /// call it (the Web UI library list renders the rows).
    pub(crate) async fn load_repo_access(
        &self,
        user_id: i32,
        email: &str,
    ) -> Result<Vec<RepoAccess>, AppError> {
        crate::service::repo::service::RepoService::load_repo_access(&self.repos, user_id, email)
            .await
    }
}

/// Unified API key management for the JSON API and the settings page.
pub struct ApiKeyFacade {
    repos: Arc<Repositories>,
}

impl ApiKeyFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    delegate_async! {
        create(config: &AuthConfig, user_id: i32, input: NewApiKey)
            -> Result<CreatedApiKey, AppError> => crate::service::api_key::ApiKeyService::create
    }

    delegate_async! {
        list(user_id: i32)
            -> Result<Vec<ApiKeyView>, AppError> => crate::service::api_key::ApiKeyService::list
    }

    delegate_async! {
        get(user_id: i32, key_id: i32)
            -> Result<ApiKeyView, AppError> => crate::service::api_key::ApiKeyService::get
    }

    delegate_async! {
        update(config: &AuthConfig, user_id: i32, key_id: i32, input: ApiKeyUpdate)
            -> Result<ApiKeyView, AppError> => crate::service::api_key::ApiKeyService::update
    }

    delegate_async! {
        revoke(user_id: i32, key_id: i32)
            -> Result<(), AppError> => crate::service::api_key::ApiKeyService::revoke
    }

    /// Record that a key authenticated a request (best effort).
    pub async fn note_key_usage(&self, key_id: i32) {
        crate::service::auth::api_key::note_key_usage(&self.repos, key_id).await;
    }
}

/// File history and historical-reversion operations.
pub struct HistoryFacade {
    repos: Arc<Repositories>,
}

impl HistoryFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    delegate_async! {
        get_history_changes(repo_id: &str, commit_id: &str)
            -> Result<HistoryChangesResponse, AppError>
            => crate::service::repo::history::HistoryService::get_history_changes
    }

    delegate_async! {
        get_file_history(repo_id: &str, path: &str, limit: u64)
            -> Result<Vec<FileHistoryItem>, AppError>
            => crate::service::repo::history::HistoryService::get_file_history
    }

    delegate_async! {
        get_file_revision(repo_id: &str, commit_id: &str, path: &str)
            -> Result<(String, FsFileData), AppError>
            => crate::service::repo::history::HistoryService::get_file_revision
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn restore_file_revision(
        &self,
        db: &DatabaseConnection,
        repo_id: &str,
        commit_id: &str,
        path: &str,
        modifier: &str,
        user_id: i32,
        default_quota: u64,
    ) -> Result<(), AppError> {
        crate::service::repo::history::HistoryService::restore_file_revision(
            db,
            &self.repos,
            repo_id,
            commit_id,
            path,
            modifier,
            user_id,
            default_quota,
        )
        .await
    }
}

/// Data assembly for the Web UI file browser and previews.
pub struct BrowseFacade {
    repos: Arc<Repositories>,
}

impl BrowseFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    delegate_async! {
        load_page(user_id: i32, repo_id: &str, path: &str, need_tags: bool)
            -> Result<BrowserPage, LoadPageError> => crate::service::fs::browse::load_page
    }

    delegate_async! {
        tags_for_paths(repo_id: &str, paths: &[String])
            -> Result<Vec<BrowseTag>, AppError> => crate::service::fs::browse::tags_for_paths
    }

    delegate_async! {
        starred_paths(user_id: i32, repo_id: &str, paths: &[String])
            -> Result<HashSet<String>, AppError> => crate::service::fs::browse::starred_paths
    }

    delegate_async! {
        load_preview(repo_id: &str, path: &str)
            -> Result<PreviewMeta, AppError> => crate::service::fs::browse::load_preview
    }

    delegate_async! {
        read_preview(block_store: &DynBlockStorage, repo_id: &str, path: &str, max_bytes: usize)
            -> Result<Vec<u8>, AppError> => crate::service::fs::browse::read_preview
    }

    delegate_async! {
        file_size(repo_id: &str, path: &str)
            -> Result<i64, AppError> => crate::service::fs::browse::file_size
    }
}

/// Storage-quota reservations and releases.
pub struct QuotaFacade {
    repos: Arc<Repositories>,
}

impl QuotaFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    delegate_async! {
        check_sync_quota(user_id: i32, delta: i64, default_quota: u64)
            -> Result<(), AppError> => crate::service::fs::quota::check_sync_quota
    }

    delegate_async! {
        check_sync_quota_for_repo(repo_id: &str, delta: i64, default_quota: u64)
            -> Result<(), AppError> => crate::service::fs::quota::check_sync_quota_for_repo
    }

    delegate_async! {
        reserve_block_bytes(repo_id: &str, block_id: &str, delta: i64, default_quota: u64)
            -> Result<(), AppError> => crate::service::fs::quota::reserve_block_bytes
    }

    delegate_async! {
        reserve_block_bytes_for_owner(
            owner: i32,
            repo_id: &str,
            block_id: &str,
            delta: i64,
            default_quota: u64,
        ) -> Result<(), AppError> => crate::service::fs::quota::reserve_block_bytes_for_owner
    }

    delegate_async! {
        reserve_upload_bytes(repo_id: &str, upload_id: &str, delta: i64, default_quota: u64)
            -> Result<(), AppError> => crate::service::fs::quota::reserve_upload_bytes
    }

    delegate_async! {
        release_block_bytes(repo_id: &str, block_id: &str)
            -> i64 => crate::service::fs::quota::release_block_bytes
    }

    delegate_async! {
        release_blocks(repo_id: &str, block_ids: &[String])
            -> i64 => crate::service::fs::quota::release_blocks
    }

    delegate_sync! {
        release_upload(owner: i32, repo_id: &str, upload_id: &str)
            -> i64 => crate::service::fs::quota::release_upload
    }
}

/// The display fields a directory listing carries: modifier names and file locks.
pub struct DirFacade {
    repos: Arc<Repositories>,
}

impl DirFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    delegate_async! {
        fill_modifier_names(entries: &mut [DirEntry])
            -> Result<(), AppError> => crate::service::fs::dir::fill_modifier_names
    }

    delegate_async! {
        fill_lock_fields(repo_id: &str, user_id: i32, parent_dir: &str, entries: &mut [DirEntry])
            -> Result<(), AppError> => crate::service::fs::dir::fill_lock_fields
    }
}

/// Activity-log reads for the activity API and the activities page.
pub struct ActivityFacade {
    repos: Arc<Repositories>,
}

impl ActivityFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    delegate_async! {
        load_activity_page(
            user_id: i32,
            page: u32,
            per_page: u32,
            repo_id: Option<&str>,
            op_user: Option<&str>,
            detail_limit: usize,
        ) -> Result<crate::service::activity::ActivityPage, AppError>
            => crate::service::activity::load_activity_page
    }

    delegate_async! {
        get_activities(
            base_url: &str,
            user_id: i32,
            page: u32,
            per_page: u32,
            repo_id: Option<&str>,
            op_user: Option<&str>,
            repo_scope: &RepoScope,
        ) -> Result<serde_json::Value, AppError>
            => crate::service::activity::ActivityService::get_activities
    }
}

/// The sysadmin outbox page's read model and row actions.
pub struct MailAdminFacade {
    repos: Arc<Repositories>,
}

impl MailAdminFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    delegate_async! {
        outbox_page(status_filter: Option<&str>, page: u64)
            -> Result<EmailOutboxPage, AppError> => crate::service::mail::admin::outbox_page
    }

    delegate_async! {
        delete_message(id: i32)
            -> Result<bool, AppError> => crate::service::mail::admin::delete_message
    }

    delegate_async! {
        clear_finished()
            -> Result<u64, AppError> => crate::service::mail::admin::clear_finished
    }
}

/// The task-system pages: the run list reads the repository labels too.
pub struct AdminTaskFacade {
    repos: Arc<Repositories>,
}

impl AdminTaskFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    pub async fn runs_page(
        &self,
        tasks: &TaskSystem,
        t: &'static I18n,
        job_filter: Option<&str>,
        outcome_filter: Option<&str>,
    ) -> Result<RunsPage, AppError> {
        crate::service::admin::tasks::runs_page(tasks, &self.repos, t, job_filter, outcome_filter)
            .await
    }
}

/// Account-state reads shared by the request extractors and capability checks.
pub struct AccountStateFacade {
    repos: Arc<Repositories>,
}

impl AccountStateFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    delegate_async! {
        load_account_state(user_id: i32)
            -> Result<AccountState, AppError>
            => crate::service::auth::account_state::load_account_state
    }

    delegate_async! {
        load_account_state_by_email(email: &str)
            -> Result<AccountState, AppError>
            => crate::service::auth::account_state::load_account_state_by_email
    }

    delegate_async! {
        account_email(user_id: i32)
            -> Result<Option<String>, AppError>
            => crate::service::auth::account_state::account_email
    }

    delegate_async! {
        is_active_account(user_id: i32)
            -> Result<bool, AppError> => crate::service::auth::account_state::is_active_account
    }
}

/// Browser-session and credential lifecycle operations.
pub struct SessionFacade {
    repos: Arc<Repositories>,
}

impl SessionFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    delegate_async! {
        create_web_session_with_lifetime(
            user_id: i32,
            max_age_seconds: Option<u64>,
            source: SessionSource,
            user_agent: Option<String>,
        ) -> Result<WebSession, AppError>
            => crate::service::auth::session::create_web_session_with_lifetime
    }

    delegate_async! {
        resolve_browser_session(session_token: &str)
            -> Result<Option<BrowserSession>, AppError>
            => crate::service::auth::session::resolve_browser_session
    }

    delegate_async! {
        delete_browser_session(session_token: &str)
            -> Result<(), AppError> => crate::service::auth::session::delete_browser_session
    }

    delegate_async! {
        record_login(user_id: i32)
            -> Result<(), AppError> => crate::service::auth::session::record_login
    }

    delegate_async! {
        is_new_browser_login(
            user_id: i32,
            agent: Option<&str>,
            exclude_token: Option<&str>,
        ) -> Result<bool, AppError> => crate::service::auth::session::is_new_browser_login
    }

    delegate_async! {
        revoke_all_credentials(
            token_manager: Option<&Arc<AccessTokenManager>>,
            user_id: i32,
            keep_session_token: Option<&str>,
        ) -> Result<(), AppError> => crate::service::auth::token::revoke_all_credentials
    }
}

/// The desktop client's "view on website" one-time login handoff.
pub struct ClientLoginFacade {
    repos: Arc<Repositories>,
}

impl ClientLoginFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    delegate_async! {
        confirm_page_account(raw_token: &str)
            -> Result<Option<String>, AppError>
            => crate::service::auth::client_login::confirm_page_account
    }

    delegate_async! {
        complete_client_login(raw_token: &str, user_agent: Option<String>, ttl_days: u32)
            -> Result<ClientLoginOutcome, AppError>
            => crate::service::auth::client_login::complete
    }
}

/// Request credential resolution for the API, sync and WebDAV extractors.
pub struct RequestAuthFacade {
    repos: Arc<Repositories>,
}

impl RequestAuthFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    delegate_async! {
        resolve_account_credential(token_str: &str)
            -> Result<ResolvedAccountCredential, AccountCredentialError>
            => crate::service::auth::request::resolve_account_credential
    }

    delegate_async! {
        resolve_sync_identity(
            token_str: &str,
            url_repo_id: Option<&str>,
            method: &str,
            path: &str,
            hints: SyncRequestHints<'_>,
        ) -> Result<SyncIdentity, AppError>
            => crate::service::auth::request::resolve_sync_identity
    }
}

/// Protocol-level filesystem reads the handlers perform without the file service.
pub struct FsProtocolFacade {
    repos: Arc<Repositories>,
}

impl FsProtocolFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    delegate_async! {
        resolve_blocks(repo_id: &str, path: &str)
            -> Result<(FsFileData, Vec<String>), AppError>
            => crate::fs::core::Downloader::resolve_blocks
    }

    delegate_async! {
        repo_head(repo_id: &str)
            -> Result<RepoHead, AppError> => crate::fs::core::repo_head
    }

    delegate_async! {
        entry_exists(repo_id: &str, path: &str)
            -> bool => crate::fs::core::entry_exists
    }

    delegate_async! {
        resolve_fs_id(repo_id: &str, root_fs_id: &str, path: &str)
            -> Result<String, AppError> => crate::fs::core::resolve_fs_id
    }

    delegate_async! {
        read_fs_dir_data(repo_id: &str, fs_id: &str)
            -> Result<FsDirData, AppError> => crate::fs::core::read_fs_dir_data
    }

    delegate_async! {
        collect_dir_entries(
            repo_id: &str,
            root_fs_id: &str,
            dir_path: &str,
            zip_prefix: &str,
            limits: ZipLimits,
        ) -> Result<Vec<ZipFileEntry>, AppError> => crate::fs::zip::collect_dir_entries
    }

    delegate_async! {
        collect_selected_entries(
            repo_id: &str,
            root_fs_id: &str,
            parent_dir: &str,
            dirents: &[String],
            limits: ZipLimits,
        ) -> Result<Vec<ZipFileEntry>, AppError> => crate::fs::zip::collect_selected_entries
    }
}

/// Request-scoped cleanup of blocks an upload wrote before its target committed.
pub struct UploadCleanupFacade {
    repos: Arc<Repositories>,
}

impl UploadCleanupFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    /// Drop uncommitted blocks now (the request failed before a commit).
    pub async fn cleanup_block_ids(
        &self,
        files: &FileService,
        repo_id: &str,
        ids: &[String],
        release_reservations: bool,
    ) {
        crate::service::upload::cleanup::cleanup_block_ids(
            &self.repos,
            files,
            repo_id,
            ids,
            release_reservations,
        )
        .await;
    }

    /// Arm the request-scoped guard: dropping it while armed schedules the cleanup.
    ///
    /// The guard type is crate-private, so this method is too; adapters in this
    /// crate hold the guard exactly as they did before.
    // until the migration that moves them onto the facades lands.
    #[allow(dead_code)]
    pub(crate) fn uncommitted_blocks(
        &self,
        files: FileService,
        repo_id: impl Into<String>,
        ids: Vec<String>,
        release_reservations: bool,
    ) -> UncommittedBlocks {
        UncommittedBlocks::new(
            self.repos.clone(),
            files,
            repo_id,
            ids,
            release_reservations,
        )
    }

    /// Drop a resumable temp upload's file, blocks and quota reservation.
    pub async fn abort_temp_upload(
        &self,
        temp_mgr: &TempFileManager,
        scope: &str,
        repo_id: &str,
        file_path: &str,
        store: &DynBlockStorage,
    ) {
        temp_mgr
            .abort(&self.repos, scope, repo_id, file_path, store)
            .await;
    }
}

/// Password verifier operations of an encrypted library.
pub struct PasswordFacade {
    repos: Arc<Repositories>,
}

impl PasswordFacade {
    pub fn new(repos: Arc<Repositories>) -> Self {
        Self { repos }
    }

    pub async fn set_password(
        &self,
        password_manager: &PasswordManager,
        repo_id: &str,
        user_id: i32,
        password: &str,
    ) -> Result<(), AppError> {
        crate::service::repo::password::PasswordService::set_password(
            password_manager,
            &self.repos,
            repo_id,
            user_id,
            password,
        )
        .await
    }

    pub async fn change_password(
        &self,
        password_manager: &PasswordManager,
        repo_id: &str,
        user_id: i32,
        old_password: &str,
        new_password: &str,
    ) -> Result<(), AppError> {
        crate::service::repo::password::PasswordService::change_password(
            password_manager,
            &self.repos,
            repo_id,
            user_id,
            old_password,
            new_password,
        )
        .await
    }
}

/// In-place file renames, which also commit and schedule indexing.
pub struct FileMutationFacade {
    repos: Arc<Repositories>,
    thumbnail_dir: std::path::PathBuf,
}

impl FileMutationFacade {
    pub fn new(repos: Arc<Repositories>, thumbnail_dir: std::path::PathBuf) -> Self {
        Self {
            repos,
            thumbnail_dir,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn rename_entry(
        &self,
        db: &DatabaseConnection,
        repo_id: &str,
        path: &str,
        new_name: &str,
        modifier: &str,
        user_id: i32,
        is_dir: bool,
        indexer: Option<&TextIndexer>,
        scheduler: &IndexScheduler,
    ) -> Result<(), AppError> {
        crate::service::fs::file::rename_entry(
            db,
            &self.repos,
            repo_id,
            path,
            new_name,
            modifier,
            user_id,
            is_dir,
            indexer,
            scheduler,
            Some(self.thumbnail_dir.as_path()),
        )
        .await
    }
}
