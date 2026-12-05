//! # server
//!
//! Application layer for nanofile: HTTP handlers and pages, services, the Seafile
//! sync protocol, WebDAV, the file-system engine, repositories, background jobs,
//! the sandboxed workers and `AppState`.

// The service and filesystem layers mirror SeaORM and Seafile call shapes; a params
// struct per call site would add a one-off type without making the call clearer, so
// the exception is crate-wide instead of one attribute per function.
#![allow(clippy::too_many_arguments)]

pub mod app;
pub mod body_limit;
pub mod desktop;
pub mod domain;
pub mod face_tags;
pub mod filters;
pub mod fs;
pub mod handler;
pub mod http;
pub mod i18n;
pub mod indexer;
pub mod middleware;
pub mod notification;
pub mod ocr;
pub mod repository;
pub mod restart;
pub mod routes;
pub mod sandbox;
pub mod serve;
pub mod service;
pub mod settings;
pub mod setup;
pub mod static_assets;
pub mod tasks;
pub mod thumbnail_util;
pub mod ui;
pub mod webdav;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use sea_orm::DatabaseConnection;
use sha2::Digest;
use tokio_util::sync::CancellationToken;

use crate::indexer::TextIndexer;
use crate::notification::manager::NotificationManager;
use crate::service::auth::access_token::AccessTokenManager;
use crate::service::auth::pow::PowStore;
use crate::service::auth::rate_limit::AuthRateLimiters;
use crate::service::upload::temp_file::TempFileManager;
use crate::settings::{SettingsLayers, SettingsService};
use crate::tasks::TaskSystem;
use base::error::AppError;
use infra::config::Config;
use infra::crypto::password_manager::PasswordManager;
use infra::settings::RuntimeConfig;
use infra::storage::DynBlockStorage;

/// Decode the block-encryption master key: 64 hex chars become 32 raw bytes
/// (AES-256), any other length is used verbatim. Invalid hex panics — never a weak key.
pub fn decode_master_key(key: &str) -> Vec<u8> {
    if key.len() == 64 {
        match hex::decode(key) {
            Ok(bytes) => bytes,
            Err(e) => panic!("NANOFILE_STORAGE_ENCRYPTION_KEY is 64 chars but not valid hex: {e}"),
        }
    } else {
        key.as_bytes().to_vec()
    }
}

/// The media helper the sandbox should run, from the configured setting.
///
/// The configured value is resolved here, once, so the child's command line and
/// the ACL the container needs are both written for the same absolute path. A
/// blank setting resolves to an empty path: that is how the caller says "no helper".
fn configured_helper(ffmpeg_path: &str) -> std::path::PathBuf {
    let configured = ffmpeg_path.trim();
    if configured.is_empty() {
        std::path::PathBuf::new()
    } else {
        crate::sandbox::worker::resolve_helper(configured)
    }
}

/// Push the task limits and load-aware settings of `config` into the task system.
///
/// This runs once when a generation is built, before the sampler starts, and
/// again when either setting is saved: the startup path and the live path share
/// one implementation, so a value from the config file or the environment is
/// applied exactly like a saved one.
fn apply_task_settings(tasks: &TaskSystem, config: &infra::config::TaskConfig) {
    tasks.set_limits(crate::tasks::TaskLimits {
        max_active_total: config.max_active_tasks as usize,
        max_active_per_user: config.max_active_per_user as usize,
        runs: crate::tasks::store::RunLimits {
            max_retained_bytes: config.max_retained_bytes as usize,
            ..Default::default()
        },
    });
    tasks.configure_load(config.load_aware, config.load_sample_interval_secs);
}

/// Unified application state injected into all axum handlers.
#[derive(Clone)]
pub struct AppState {
    pub db: Arc<DatabaseConnection>,
    /// The current configuration. Read it through [`AppState::config`], which returns
    /// the snapshot in force for this request; a saved setting replaces the snapshot.
    pub config: RuntimeConfig,
    /// Block storage backend — default is filesystem-based.
    pub block_store: DynBlockStorage,
    pub block_dir: Arc<PathBuf>,
    /// Capability-token manager for the transfer endpoints (`/upload-api/`,
    /// `/update-api/`, `/files/{token}/{filename}`, the block endpoints).
    pub token_manager: Arc<AccessTokenManager>,
    /// WebSocket notification manager. `None` if the notification feature is disabled.
    pub notification_manager: Option<NotificationManager>,
    /// Full-text search indexer. `None` when indexing is disabled in config or
    /// the index directory could not be opened for writing.
    pub indexer: Option<TextIndexer>,
    pub repos: Arc<crate::repository::Repositories>,
    /// Aggregated authentication rate limiters: login, reset, registration, TOTP, 2FA-disable.
    pub auth_limiters: Arc<AuthRateLimiters>,
    /// One-time proof-of-work challenges for the anonymous web forms. Process-local:
    /// a restart drops them and the visitor reloads the form.
    pub pow: Arc<PowStore>,
    /// Server-wide secret for CSRF token generation.
    pub csrf_secret: Arc<Vec<u8>>,
    /// Domain-separated AEAD key for encrypting repository sync tokens at rest.
    pub token_cipher: Arc<infra::crypto::token_encryption::TokenCipher>,
    pub temp_file_manager: TempFileManager,
    /// Cancellation token for graceful shutdown; triggered from main.rs after axum drains.
    pub shutdown_token: CancellationToken,
    pub password_manager: Arc<PasswordManager>,
    /// The job system: every periodic, manual and submitted background job, plus its
    /// run history.
    ///
    /// Process-lifetime, so a run submitted before an in-place restart is still there.
    pub tasks: Arc<TaskSystem>,
    /// In-memory progress of background full-text reindex tasks, keyed by task_id. Stored here
    /// because `admin_service()` builds a new `AdminService` per request.
    pub reindex_tasks: Arc<std::sync::Mutex<HashMap<String, ReindexProgress>>>,
    /// Repos with a running reindex task, keyed by repo_id, to prevent concurrent reindex.
    pub reindex_running: Arc<std::sync::Mutex<HashMap<String, ()>>>,
    /// Per-user TTL cache of the left-panel repo list (web UI).
    pub left_panel_cache: Arc<crate::service::repo::LeftPanelRepoCache>,
    /// Outbound mail: settings, queue and transport. Always present; whether it
    /// can actually send is decided by config and the saved settings.
    pub mail: Arc<crate::service::mail::Mailer>,
    /// The layered settings: saved rows, effective values, and the single point every
    /// admin save goes through.
    pub settings: Arc<SettingsService>,
    /// Set by an administrator asking for a restart at `/sysadmin/settings/`;
    /// the run loop in `main.rs` waits on it and rebuilds the server in place.
    pub restart: Arc<crate::restart::RestartSignal>,
}

/// Progress of a background reindex task (`POST /api/reindex/`).
#[derive(Clone, Default, serde::Serialize)]
pub struct ReindexProgress {
    /// `"running"` | `"completed"` | `"failed"`.
    pub state: String,
    pub repo_id: String,
    pub done_count: u64,
    pub total: u64,
    pub indexed: u64,
    pub skipped: u64,
    pub error: Option<String>,
    /// Unix timestamp when the task reached a terminal state. None while running.
    pub finished_at: Option<i64>,
    /// User ID of the task creator (for progress query authorization).
    pub creator_id: i32,
}

/// Where this generation's full-text indexer comes from.
enum IndexerSlot {
    /// Build one from the generation's config: tests and callers with no loop.
    Create,
    /// The process-lifetime writer selected for this generation, which may be
    /// absent because indexing is off or the index could not be opened.
    Provided(Option<Box<TextIndexer>>),
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("config", &self.config)
            .field("block_dir", &self.block_dir)
            .field("indexer", &self.indexer.is_some())
            .field("notification_manager", &self.notification_manager.is_some())
            .field("db", &"...")
            .field("block_store", &"...")
            .finish_non_exhaustive()
    }
}

impl AppState {
    /// Host-aware base for absolute capability URLs.
    ///
    /// `site_url` wins when it was configured; otherwise a valid request `Host`
    /// may be echoed under the documented `trust_request_host`/`allowed_hosts`
    /// rules (see [`infra::config::ServerConfig::download_url_base`]).
    pub fn download_base(&self, headers: &axum::http::HeaderMap) -> String {
        let host = headers
            .get(axum::http::header::HOST)
            .and_then(|value| value.to_str().ok());
        self.config().server.download_url_base(host)
    }

    /// Build from a configuration that is already fully resolved: the config file is
    /// then the only layer, which is what the test harness and callers with no
    /// settings table have.
    pub fn new(db: DatabaseConnection, config: Config, temp_file_manager: TempFileManager) -> Self {
        let layers = SettingsLayers::plain(&config);
        Self::build(db, layers, temp_file_manager, None, IndexerSlot::Create)
    }

    /// Build with the process-lifetime task system *and* the index writer selected
    /// for this generation. The binary uses this so a restart reuses the writer
    /// instead of trying to lock the index directory a second time.
    pub fn new_with_layers_tasks_and_indexer(
        db: DatabaseConnection,
        layers: SettingsLayers,
        temp_file_manager: TempFileManager,
        tasks: Arc<TaskSystem>,
        indexer: Option<TextIndexer>,
    ) -> Self {
        Self::build(
            db,
            layers,
            temp_file_manager,
            Some(tasks),
            IndexerSlot::Provided(indexer.map(Box::new)),
        )
    }

    fn build(
        db: DatabaseConnection,
        layers: SettingsLayers,
        temp_file_manager: TempFileManager,
        tasks: Option<Arc<TaskSystem>>,
        indexer_slot: IndexerSlot,
    ) -> Self {
        let db = Arc::new(db);
        // The ciphers are derived from `secret_key`, a read-only setting: it can only come
        // from the environment or the config file, so the base layer already holds the value.
        let secret = layers.base.server.secret_key.clone();
        let token_cipher = Arc::new(
            infra::crypto::token_encryption::TokenCipher::from_master_key(secret.as_bytes()),
        );
        let totp_cipher = Arc::new(infra::crypto::totp_encryption::TotpCipher::from_master_key(
            secret.as_bytes(),
        ));
        let repos = Arc::new(crate::repository::Repositories::new(
            db.clone(),
            token_cipher.clone(),
            totp_cipher,
        ));

        // Every layer is applied inside the service: environment and config file as `base`,
        // saved rows on top. `config` below is what every startup-time capture reads.
        let settings = Arc::new(SettingsService::new(
            repos.settings.clone(),
            token_cipher.clone(),
            layers,
        ));
        let config = settings.startup().clone();
        let runtime = settings.runtime().clone();

        let block_dir = Arc::new(PathBuf::from(&config.storage.block_dir));
        let mut block_store: infra::storage::DynBlockStorage =
            infra::storage::new_block_store_with_flush(&block_dir, config.storage.block_flush());
        if config.storage.block_flush() == infra::storage::BlockFlush::Always {
            tracing::info!(
                "storage.block_flush = always: every block is flushed before its upload is \
                 acknowledged, and concurrent sync clients can stall behind those flushes."
            );
        }
        // The configured mode is not always what this generation may run: `on` without
        // the conversion marker has to serve the migration window first, so this is
        // resolved once here for the block store, the job set and the startup pass.
        let enc_mode =
            crate::fs::core::block_encryption_convert::BlockEncryptionConverter::startup_mode(
                &config,
            );
        if enc_mode != infra::storage::encrypting_block_store::BlockEncryptionMode::Off {
            let master_key = config.storage.encryption_key.as_deref().unwrap_or_else(|| {
                panic!(
                    "Block at-rest encryption is enabled (mode {:?}) but \
                         NANOFILE_STORAGE_ENCRYPTION_KEY(_FILE) is not set",
                    config.storage.block_encryption_mode
                )
            });
            let cipher = infra::crypto::block_encryption::BlockCipher::from_master_key(
                &decode_master_key(master_key),
            );
            block_store = Arc::new(
                infra::storage::encrypting_block_store::EncryptingBlockStore::new(
                    block_store,
                    cipher,
                    enc_mode,
                ),
            );
        }
        // Announce every upload block to the durable pending ledger before it is
        // written, so an interrupted upload's blocks are still findable after a
        // restart. Wrapped last: the ids are the logical ones the commit and the
        // collector use, whether or not at-rest encryption is on.
        let block_store: infra::storage::DynBlockStorage =
            Arc::new(crate::fs::core::pending_store::PendingBlockStore::new(
                block_store,
                repos.pending_block.clone(),
            ));
        let shutdown_token = CancellationToken::new();
        // Adopted from the process-lifetime task system, so a restart keeps the run table.
        let tasks = tasks.unwrap_or_else(|| {
            TaskSystem::new(
                crate::tasks::TaskLimits {
                    max_active_total: config.tasks.max_active_tasks as usize,
                    max_active_per_user: config.tasks.max_active_per_user as usize,
                    runs: crate::tasks::store::RunLimits {
                        max_retained_bytes: config.tasks.max_retained_bytes as usize,
                        ..Default::default()
                    },
                },
                shutdown_token.child_token(),
            )
        });
        // A value from the config file, the environment or a saved row has to reach
        // this process-lifetime object before the schedules start: the sampler reads
        // its interval once, and the admin page reads the switch from here.
        apply_task_settings(&tasks, &config.tasks);

        let notification_manager =
            if config.notification.enabled && !config.notification.private_key.is_empty() {
                Some(NotificationManager::new(
                    config.notification.max_connections,
                    config.notification.max_connections_per_ip,
                    repos.clone(),
                ))
            } else {
                None
            };

        let auth_limiters = AuthRateLimiters::new(&config.auth);
        let pow = Arc::new(PowStore::new());

        // A migration-free feature can still be misconfigured into never firing;
        // say so before the operator concludes it is broken.
        if config.auth.captcha_mode == infra::config::CaptchaMode::Adaptive {
            if config.auth.lockout_duration_secs == 0 && config.auth.captcha_trigger_after > 0 {
                tracing::warn!(
                    "auth.captcha_mode is adaptive but auth.lockout_duration_secs is 0; \
                     the failure window is empty, so the challenge can never trigger"
                );
            } else if config.auth.max_login_attempts != 0
                && config.auth.captcha_trigger_after >= config.auth.max_login_attempts
            {
                tracing::warn!(
                    "auth.captcha_mode is adaptive but captcha_trigger_after ({}) is not below \
                     max_login_attempts ({}); the lockout fires first",
                    config.auth.captcha_trigger_after,
                    config.auth.max_login_attempts
                );
            }
        }

        let mut hasher = sha2::Sha256::new();
        hasher.update(b"csrf-v1:");
        hasher.update(config.server.secret_key.as_bytes());
        let csrf_secret = Arc::new(hasher.finalize().to_vec());

        let password_manager = Arc::new(PasswordManager::new());

        // Sync tokens stay recoverable (clients re-present them), so they are encrypted at
        // rest with a key domain-separated from the server secret.

        // Apply sync-protocol hardening knobs (process-wide).
        crate::fs::core::traversal::configure(
            config.sync.max_tree_depth,
            config.sync.max_tree_visits,
        );
        crate::service::sync::configure_fs_object_verification(&config.sync.verify_fs_objects);
        // Upload-route body limit; the JSON default is applied in main.rs.
        crate::body_limit::configure(config.server.max_upload_size_mb);

        // The sandbox requirement and the media helper are process-global: resolve them
        // once, before any request is handed to a child. The parser limits are set inside
        // the child, the only process that parses. Both are set here rather than in the
        // indexer branch: thumbnails are generated whether or not the index is enabled.
        crate::sandbox::worker::configure_requirement(crate::sandbox::Requirement::new(
            config.sandbox.enabled,
        ));
        // Called even when the setting is empty, because empty is how an administrator says
        // there is no helper; skipping it would leave the media profile on the last helper.
        crate::sandbox::worker::configure_helper(configured_helper(&config.storage.ffmpeg_path));

        // Full-text indexer (its commit task is registered below with the other jobs).
        // The process-lifetime path reuses the writer a previous generation opened;
        // rebuilding it while old job bodies still hold the lock would fall back to
        // filename-only search.
        let indexer = match indexer_slot {
            IndexerSlot::Create => {
                let mut slot = None;
                crate::indexer::for_generation(
                    &mut slot,
                    config.index.enabled,
                    &config.index.index_dir,
                )
            }
            IndexerSlot::Provided(indexer) => indexer.map(|indexer| *indexer),
        };

        // Outbound mail: settings, outbox and SMTP transport. The mailer keeps the *handle*,
        // not a snapshot, so a saved SMTP setting is used by the very next delivery.
        let mail = Arc::new(crate::service::mail::Mailer::new(
            repos.clone(),
            token_cipher.clone(),
            runtime.clone(),
        ));
        // The startup diagnostics read the settings row, so they run as a task: `new` is not async.
        {
            let mail = mail.clone();
            tokio::spawn(async move { mail.log_startup_diagnostics() });
        }

        // Bind this generation's job bodies and start their intervals; the policies come
        // from the catalog and the bodies capture the resources built above.
        if let Err(e) = crate::tasks::setup::install_default_jobs(
            &tasks,
            shutdown_token.child_token(),
            &repos,
            &db,
            notification_manager.as_ref(),
            &password_manager,
            &config.gc,
            &block_store,
            indexer.as_ref(),
            config.index.enabled,
            config.index.backfill_enabled,
            &runtime,
            &temp_file_manager,
            config.storage.temp_upload_ttl_hours,
            enc_mode,
            block_dir.as_ref(),
            Some(&mail),
        ) {
            // A mis-declared job is a programming error caught by the catalog tests; starting
            // with half a job set would be worse than refusing.
            panic!("the job catalog is invalid: {e}");
        }
        tasks.start_schedules();

        // In Lazy mode, run the one-shot legacy-block conversion at startup as a job.
        // A converted store is recognised here rather than in the job body, so it pays
        // one stat per start and leaves no run record behind.
        if enc_mode == infra::storage::encrypting_block_store::BlockEncryptionMode::Lazy {
            let tasks = tasks.clone();
            let block_dir = block_dir.clone();
            tokio::spawn(async move {
                if crate::fs::core::block_encryption_convert::BlockEncryptionConverter::is_converted(
                    block_dir.as_path(),
                )
                .await
                {
                    tracing::debug!(
                        "legacy block conversion already completed; no startup pass needed"
                    );
                    return;
                }
                tracing::info!("starting the legacy block encryption conversion");
                // A startup pass: the row names the job from its slug, so no summary is passed.
                if let Err(e) = tasks
                    .submit_system(
                        crate::tasks::Origin::Startup,
                        crate::tasks::spec::JobKey::BlockEncryptionConvert,
                        serde_json::Value::Null,
                        String::new(),
                    )
                    .await
                {
                    tracing::warn!("could not start the legacy block conversion: {e}");
                }
            });
        }

        Self {
            repos,
            db,
            config: runtime,
            settings,
            block_store,
            block_dir,
            token_manager: Arc::new(AccessTokenManager::new()),
            notification_manager,
            indexer,
            auth_limiters,
            pow,
            csrf_secret,
            token_cipher,
            temp_file_manager,
            shutdown_token,
            password_manager,
            tasks,
            reindex_tasks: Arc::new(std::sync::Mutex::new(HashMap::new())),
            reindex_running: Arc::new(std::sync::Mutex::new(HashMap::new())),
            left_panel_cache: Arc::new(crate::service::repo::LeftPanelRepoCache::default()),
            mail,
            restart: Arc::new(crate::restart::RestartSignal::new()),
        }
    }

    /// Push a saved setting into the long-lived object that captured it at startup.
    ///
    /// Only settings the catalog marks [`infra::settings::Apply::LiveWithHook`] need
    /// this: everything else is read from the snapshot per request, or is restart-only.
    pub fn apply_settings_hooks(&self, hooks: &std::collections::BTreeSet<infra::settings::Hook>) {
        use infra::settings::Hook;
        let config = self.config();
        for hook in hooks {
            match hook {
                Hook::RateLimits => self.auth_limiters.apply(&config.auth),
                Hook::TaskSystem | Hook::TaskLoad => {
                    apply_task_settings(&self.tasks, &config.tasks);
                }
                Hook::NotificationManager => {
                    if let Some(manager) = &self.notification_manager {
                        manager.set_connection_limits(
                            config.notification.max_connections,
                            config.notification.max_connections_per_ip,
                        );
                    }
                }
                Hook::SyncStatics => {
                    crate::fs::core::traversal::configure(
                        config.sync.max_tree_depth,
                        config.sync.max_tree_visits,
                    );
                    crate::service::sync::configure_fs_object_verification(
                        &config.sync.verify_fs_objects,
                    );
                }
                Hook::Sandbox => {
                    crate::sandbox::worker::configure_requirement(
                        crate::sandbox::Requirement::new(config.sandbox.enabled),
                    );
                    // Re-resolve the helper when `storage.ffmpeg_path` is saved, so the
                    // next media request runs the helper the admin just configured; an
                    // emptied setting clears it, for the same reason it is cleared at startup.
                    crate::sandbox::worker::configure_helper(configured_helper(
                        &config.storage.ffmpeg_path,
                    ));
                }
            }
        }
    }

    /// Keep the running configuration in step with the settings table.
    ///
    /// A change made on another instance (or restored from a backup) reaches this
    /// process without a restart. The environment and the config file are deliberately
    /// *not* re-read: a live process silently changing one would be a surprise, not an update.
    pub fn spawn_settings_refresh(self: &Arc<Self>) {
        let interval = self.settings.refresh_interval_secs();
        if interval == 0 {
            return;
        }
        let state = self.clone();
        let shutdown = self.shutdown_token.child_token();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(interval));
            // A slow read must not make the following ticks fire in a burst.
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // The first tick completes immediately; skip it so a start-up read is not duplicated.
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = ticker.tick() => {
                        match state.settings.reload().await {
                            Ok(outcome) if !outcome.is_empty() => {
                                tracing::info!(
                                    keys = ?outcome.changed.iter().map(String::as_str).collect::<Vec<_>>(),
                                    "settings changed in the database; applying them now"
                                );
                                state.apply_settings_hooks(&outcome.hooks);
                            }
                            Ok(_) => {}
                            Err(e) => tracing::warn!("could not re-read the settings: {e}"),
                        }
                    }
                }
            }
        });
    }

    /// The configuration snapshot in force right now.
    ///
    /// One call per request is enough: the returned `Arc` keeps that view consistent while held.
    pub fn config(&self) -> Arc<Config> {
        self.config.get()
    }

    /// The full-text indexer, or the reason there is none for the *running*
    /// server. A saved switch waiting for a restart is not the same as a switch
    /// that is off, and an index that could not be opened must not read as one.
    pub fn text_indexer(&self) -> Result<&TextIndexer, AppError> {
        self.indexer.as_ref().ok_or_else(|| {
            let pending_enable = self.settings.pending_restart().contains("index.enabled")
                && self
                    .settings
                    .resolved_one("index.enabled")
                    .is_some_and(|entry| entry.value == "true");
            if pending_enable {
                AppError::BadRequest(
                    "full-text indexing will be enabled after the server restarts".into(),
                )
            } else if self.config().index.enabled {
                AppError::BadRequest(
                    "full-text indexing is enabled, but the index could not be opened; \
                     see the server log"
                        .into(),
                )
            } else {
                AppError::BadRequest("full-text indexing is not enabled".into())
            }
        })
    }

    /// Where a file mutation submits the index work it implies. Disabled when there is no
    /// indexer, so a call site never has to ask.
    pub fn index_scheduler(&self) -> crate::service::index::IndexScheduler {
        crate::service::index::IndexScheduler::new(
            self.tasks.clone(),
            self.indexer.is_some(),
            self.config().face_tags.enabled,
        )
    }

    pub fn file_service(&self) -> crate::service::fs::file::FileService {
        crate::service::fs::file::FileService::new(
            self.repos.clone(),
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
            self.repos.clone(),
            self.db.clone(),
            self.indexer.clone(),
            self.index_scheduler(),
            self.block_store.clone(),
            self.config.clone(),
        )
    }

    pub fn metadata_service(&self) -> crate::service::fs::metadata::MetadataService {
        crate::service::fs::metadata::MetadataService::new(self.repos.clone(), self.config.clone())
    }

    pub fn fileops_service(&self) -> crate::service::fs::fileops::FileOpsService {
        crate::service::fs::fileops::FileOpsService::new(
            self.db.clone(),
            self.repos.clone(),
            self.indexer.clone(),
            self.index_scheduler(),
            self.config.clone(),
        )
    }

    pub fn starred_service(&self) -> crate::service::fs::starred::StarredService {
        crate::service::fs::starred::StarredService::new(self.repos.clone())
    }

    pub fn search_service(&self) -> crate::service::fs::search::SearchService {
        crate::service::fs::search::SearchService::new(self.repos.clone(), self.indexer.clone())
    }

    pub fn thumbnail_service(&self) -> crate::service::fs::thumbnail::ThumbnailService {
        crate::service::fs::thumbnail::ThumbnailService::new(
            self.repos.clone(),
            self.block_store.clone(),
            Arc::new(self.config().storage.thumbnail_dir.clone()),
            Arc::new(self.config().storage.temp_dir.clone()),
            Arc::new(self.config().storage.ffmpeg_path.clone()),
        )
    }

    pub fn exif_service(&self) -> crate::service::fs::exif::ExifService {
        crate::service::fs::exif::ExifService::new(self.repos.clone(), self.block_store.clone())
    }

    pub fn avatar_service(&self) -> crate::service::user::AvatarService {
        crate::service::user::AvatarService::new(
            self.repos.clone(),
            Arc::new(self.config().storage.avatar_dir.clone()),
        )
    }

    pub fn login_service(&self) -> crate::service::auth::login::LoginService {
        crate::service::auth::login::LoginService::new(
            self.repos.clone(),
            self.config().auth.password_hash_iterations,
            self.config().auth.api_token_ttl_days,
            self.auth_limiters.login.clone(),
            self.auth_limiters.totp.clone(),
        )
    }

    pub fn sso_service(&self) -> crate::service::auth::sso::SsoService {
        crate::service::auth::sso::SsoService::new(
            self.repos.clone(),
            self.config().auth.api_token_ttl_days,
        )
    }

    pub fn admin_user_service(&self) -> crate::service::admin::AdminUserService {
        crate::service::admin::AdminUserService::new(self.repos.clone())
            .with_token_manager(self.token_manager.clone())
    }

    pub fn admin_service(&self) -> crate::service::admin::AdminService {
        crate::service::admin::AdminService::new(self.repos.clone())
    }

    pub fn sync_service(&self) -> crate::service::sync::SyncService {
        crate::service::sync::SyncService::new(
            self.repos.clone(),
            self.db.clone(),
            self.block_store.clone(),
            self.indexer.clone(),
            self.index_scheduler(),
        )
    }

    /// The account-profile service.
    pub fn account_service(&self) -> crate::service::user::account::AccountService {
        crate::service::user::account::AccountService::new(self.repos.clone())
    }

    /// The credential inventory service (browser sessions, API keys, sync tokens).
    pub fn credential_service(&self) -> crate::service::credential::CredentialService {
        crate::service::credential::CredentialService::new(self.repos.clone())
    }

    /// The device-unlink service.
    pub fn device_service(&self) -> crate::service::user::device::DeviceService {
        crate::service::user::device::DeviceService::new(self.repos.clone())
    }

    /// The two-factor settings service.
    pub fn two_factor_service(&self) -> crate::service::auth::two_factor::TwoFactorService {
        crate::service::auth::two_factor::TwoFactorService::new(self.repos.clone())
    }

    /// The invitation-code service.
    pub fn invitation_service(&self) -> crate::service::user::invitation::InvitationService {
        crate::service::user::invitation::InvitationService::new(self.repos.clone())
    }

    /// The account registration service.
    pub fn registration_service(&self) -> crate::service::auth::registration::RegistrationService {
        crate::service::auth::registration::RegistrationService::new(self.repos.clone())
    }

    /// The password-reset service, able to revoke in-memory capability URLs on a reset.
    pub fn password_reset_service(
        &self,
    ) -> crate::service::auth::password_reset::PasswordResetService {
        crate::service::auth::password_reset::PasswordResetService::with_token_manager(
            self.repos.clone(),
            self.token_manager.clone(),
        )
    }

    /// The email-verification service.
    pub fn email_verification_service(
        &self,
    ) -> crate::service::auth::email_verification::EmailVerificationService {
        crate::service::auth::email_verification::EmailVerificationService::new(self.repos.clone())
    }

    /// The library-share admin service; `site_origin` is the absolute origin the
    /// page links are built from.
    pub fn library_share_service(
        &self,
        site_origin: &str,
    ) -> crate::service::sharing::library::LibraryShareService {
        crate::service::sharing::library::LibraryShareService::new(
            self.repos.clone(),
            site_origin.to_string(),
        )
    }

    /// The membership permission checks.
    pub fn permission_service(&self) -> crate::service::permission::PermissionService {
        crate::service::permission::PermissionService::new(self.repos.clone())
    }

    /// The repository-tree reader (head, directory listings, file reads).
    pub fn repo_tree_service(&self) -> crate::service::fs::tree::RepoTree {
        crate::service::fs::tree::RepoTree::new(self.repos.clone())
    }

    /// Trash and deleted-library operations.
    pub fn trash_service(&self) -> crate::service::facades::TrashFacade {
        crate::service::facades::TrashFacade::new(self.repos.clone())
    }

    /// Share-link reads and mutations.
    pub fn share_link_service(&self) -> crate::service::facades::ShareLinkFacade {
        crate::service::facades::ShareLinkFacade::new(self.repos.clone())
    }

    /// Upload-link reads and mutations.
    pub fn upload_link_service(&self) -> crate::service::facades::UploadLinkFacade {
        crate::service::facades::UploadLinkFacade::new(self.repos.clone())
    }

    /// The shares pages' combined link read model.
    pub fn sharing_page_service(&self) -> crate::service::facades::SharingPageFacade {
        crate::service::facades::SharingPageFacade::new(self.repos.clone())
    }

    /// Library metadata, listing and sync-token operations.
    pub fn repo_service(&self) -> crate::service::facades::RepoFacade {
        crate::service::facades::RepoFacade::new(self.repos.clone())
    }

    /// Unified API key management.
    pub fn api_key_service(&self) -> crate::service::facades::ApiKeyFacade {
        crate::service::facades::ApiKeyFacade::new(self.repos.clone())
    }

    /// File history and historical reversion.
    pub fn history_service(&self) -> crate::service::facades::HistoryFacade {
        crate::service::facades::HistoryFacade::new(self.repos.clone())
    }

    /// Web UI file-browser and preview data assembly.
    pub fn browse_service(&self) -> crate::service::facades::BrowseFacade {
        crate::service::facades::BrowseFacade::new(self.repos.clone())
    }

    /// Storage-quota reservations and releases.
    pub fn quota_service(&self) -> crate::service::facades::QuotaFacade {
        crate::service::facades::QuotaFacade::new(self.repos.clone())
    }

    /// Directory-listing display fields (modifier names, file locks).
    pub fn dir_meta_service(&self) -> crate::service::facades::DirFacade {
        crate::service::facades::DirFacade::new(self.repos.clone())
    }

    /// Activity-log reads.
    pub fn activity_service(&self) -> crate::service::facades::ActivityFacade {
        crate::service::facades::ActivityFacade::new(self.repos.clone())
    }

    /// The sysadmin outbox read model and row actions.
    pub fn mail_admin_service(&self) -> crate::service::facades::MailAdminFacade {
        crate::service::facades::MailAdminFacade::new(self.repos.clone())
    }

    /// The task-system run list page.
    pub fn admin_task_service(&self) -> crate::service::facades::AdminTaskFacade {
        crate::service::facades::AdminTaskFacade::new(self.repos.clone())
    }

    /// Account-state reads for the request extractors.
    pub fn account_state_service(&self) -> crate::service::facades::AccountStateFacade {
        crate::service::facades::AccountStateFacade::new(self.repos.clone())
    }

    /// Browser-session and credential lifecycle operations.
    pub fn session_service(&self) -> crate::service::facades::SessionFacade {
        crate::service::facades::SessionFacade::new(self.repos.clone())
    }

    /// The desktop client's one-time login handoff.
    pub fn client_login_service(&self) -> crate::service::facades::ClientLoginFacade {
        crate::service::facades::ClientLoginFacade::new(self.repos.clone())
    }

    /// Request credential resolution for the API, sync and WebDAV extractors.
    pub fn request_auth_service(&self) -> crate::service::facades::RequestAuthFacade {
        crate::service::facades::RequestAuthFacade::new(self.repos.clone())
    }

    /// Protocol-level filesystem reads.
    pub fn fs_protocol_service(&self) -> crate::service::facades::FsProtocolFacade {
        crate::service::facades::FsProtocolFacade::new(self.repos.clone())
    }

    /// Request-scoped cleanup of uncommitted upload blocks.
    pub fn upload_cleanup_service(&self) -> crate::service::facades::UploadCleanupFacade {
        crate::service::facades::UploadCleanupFacade::new(self.repos.clone())
    }

    /// Encrypted-library password verifier operations.
    pub fn password_service(&self) -> crate::service::facades::PasswordFacade {
        crate::service::facades::PasswordFacade::new(self.repos.clone())
    }

    /// In-place file renames (commit + index scheduling).
    pub fn file_mutation_service(&self) -> crate::service::facades::FileMutationFacade {
        crate::service::facades::FileMutationFacade::new(self.repos.clone())
    }

    /// The full-text indexing service for an explicit file operation.
    pub fn index_service(&self) -> Result<crate::service::index::IndexService, AppError> {
        let indexer = self.text_indexer()?.clone();
        Ok(crate::service::index::IndexService::new(
            self.repos.clone(),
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
            .get_for_user(&self.repos, user_id)
            .await
    }
}
