// Shared by every integration-test binary; each uses a subset, so unused helpers and
// imports are expected here rather than in the tests themselves.
#![allow(dead_code, unused_imports)]

pub mod client;
pub mod sandbox;
pub mod web;

use axum::Router;
use sea_orm::{ActiveModelTrait, DatabaseConnection};
use sea_orm_migration::MigratorTrait;
use server::AppState;
use server::repository::Repositories;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

/// Cache PBKDF2 password hashes so each unique password is hashed only once
/// across all test fixtures (~200+ calls → ~3-5 calls, saving ~2s).
static PASSWORD_HASH_CACHE: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// PBKDF2 iterations used for password hashing in tests.
/// Uses a low value to keep test execution fast.
const TEST_PBKDF2_ITERATIONS: u32 = 1000;

fn cached_hash_password(password: &str) -> String {
    let mut cache = PASSWORD_HASH_CACHE.lock().unwrap();
    if let Some(h) = cache.get(password) {
        return h.clone();
    }
    let h = server::service::auth::password::hash_password(password, TEST_PBKDF2_ITERATIONS);
    cache.insert(password.to_string(), h.clone());
    h
}

pub struct TestServer {
    pub base_url: String,
    pub db: Arc<DatabaseConnection>,
    pub repos: Arc<Repositories>,
    /// Block storage directory — used by tests to inspect orphan blocks.
    pub block_dir: std::path::PathBuf,
    /// The application state the running server uses, for tests that exercise a
    /// service directly (the settings service, for instance) rather than
    /// through a route.
    pub state: Arc<AppState>,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    /// Directories created under `/tmp` for this server (block root and full-text index
    /// dir). Removed on `Drop` so repeated runs do not leak inodes in the temp filesystem.
    temp_dirs: Vec<std::path::PathBuf>,
}

/// Notification WebSocket connection-limit overrides for tests.
#[derive(Clone, Copy)]
pub struct NotifLimits {
    pub max_connections: u64,
    pub max_connections_per_ip: u64,
    pub subscribe_timeout_secs: u64,
}

impl Default for NotifLimits {
    fn default() -> Self {
        Self {
            max_connections: 1024,
            max_connections_per_ip: 64,
            subscribe_timeout_secs: 60,
        }
    }
}

/// Background copy/move task-limit overrides for tests.
#[derive(Clone, Copy)]
pub struct TaskLimits {
    pub max_active_tasks: u64,
}

impl Default for TaskLimits {
    fn default() -> Self {
        Self {
            max_active_tasks: 100,
        }
    }
}

/// Temp-upload (resumable Content-Range) limit overrides for tests.
#[derive(Clone, Copy)]
pub struct TempLimits {
    pub max_uploads: u64,
    pub max_bytes: u64,
    pub ttl_hours: u64,
}

impl Default for TempLimits {
    fn default() -> Self {
        Self {
            max_uploads: 1000,
            max_bytes: 0,
            ttl_hours: 24,
        }
    }
}

/// Zip-archive (entry/byte) limit overrides for tests.
#[derive(Clone, Copy)]
pub struct ZipLimits {
    pub max_entries: u64,
    pub max_bytes: u64,
    /// Byte budget for unconsumed zip-download tokens held in memory.
    pub max_task_bytes: u64,
}

impl Default for ZipLimits {
    fn default() -> Self {
        Self {
            max_entries: 10000,
            max_bytes: 0,
            max_task_bytes: 32 * 1024 * 1024,
        }
    }
}

/// Auth rate-limit overrides for tests.
#[derive(Clone, Copy)]
pub struct AuthLimits {
    pub share_download_max_per_minute: u32,
}

impl Default for AuthLimits {
    fn default() -> Self {
        Self {
            share_download_max_per_minute: 30,
        }
    }
}

impl TestServer {
    pub async fn start() -> Self {
        Self::start_with_config(false, false, 30, 90).await
    }

    pub async fn start_with_notification() -> Self {
        Self::start_with_config(true, false, 30, 90).await
    }

    pub async fn start_with_index() -> Self {
        Self::start_with_config(false, true, 30, 90).await
    }

    /// Start a server whose full-text index is on and whose OCR switch is on, so
    /// uploaded images are read and their text searchable.
    pub async fn start_with_index_and_ocr() -> Self {
        Self::start_full_tweaked(
            false,
            true,
            30,
            90,
            true,
            false,
            true,
            None,
            None,
            None,
            None,
            None,
            |config| {
                config.ocr.enabled = true;
            },
        )
        .await
    }

    /// Start a server whose index is on but whose background backfill is off.
    pub async fn start_with_index_no_backfill() -> Self {
        Self::start_full_tweaked(
            false,
            true,
            30,
            90,
            true,
            false,
            true,
            None,
            None,
            None,
            None,
            None,
            |config| {
                config.index.backfill_enabled = false;
            },
        )
        .await
    }

    /// Start a server with the index switch on but no usable index directory, so
    /// the writer fails to open like it does after a lock conflict.
    pub async fn start_with_broken_index() -> Self {
        Self::start_full_tweaked(
            false,
            false,
            30,
            90,
            true,
            false,
            true,
            None,
            None,
            None,
            None,
            None,
            |config| {
                config.index.enabled = true;
                std::fs::create_dir_all(&config.storage.block_dir).unwrap();
                let path = config.storage.block_dir.join("index-is-a-file");
                std::fs::write(&path, b"not a directory").unwrap();
                config.index.index_dir = path;
            },
        )
        .await
    }

    /// Start a server with notification and custom keepalive intervals.
    /// Useful for testing keepalive/ping-pong behavior with short timeouts.
    pub async fn start_with_custom_keepalive(ping_interval: u64, client_timeout: u64) -> Self {
        Self::start_with_config(true, false, ping_interval, client_timeout).await
    }

    /// Start a server with notification and custom connection limits /
    /// subscribe timeout. Useful for testing the WebSocket DoS defenses.
    pub async fn start_with_notification_limits(limits: NotifLimits) -> Self {
        Self::start_full_tweaked(
            true,
            false,
            30,
            90,
            true,
            false,
            true,
            Some(limits),
            None,
            None,
            None,
            None,
            |_| {},
        )
        .await
    }

    /// Start a server with arbitrary `tasks.*` tweaks, applied before the app is
    /// built so startup-time captures see them.
    pub async fn start_with_task_config(
        tweak: impl FnOnce(&mut infra::config::TaskConfig) + Send + 'static,
    ) -> Self {
        Self::start_full_tweaked(
            false,
            false,
            30,
            90,
            true,
            false,
            true,
            None,
            None,
            None,
            None,
            None,
            move |config| tweak(&mut config.tasks),
        )
        .await
    }

    /// Start a server with a custom background copy/move task limit. Useful
    /// for testing the async copy DoS defenses.
    pub async fn start_with_task_limits(limits: TaskLimits) -> Self {
        Self::start_full_tweaked(
            false,
            false,
            30,
            90,
            true,
            false,
            true,
            None,
            Some(limits),
            None,
            None,
            None,
            |_| {},
        )
        .await
    }

    /// Start a server with custom temp-upload (resumable Content-Range) limits.
    /// Useful for testing the anonymous-upload temp DoS defenses.
    pub async fn start_with_temp_limits(limits: TempLimits) -> Self {
        Self::start_full_tweaked(
            false,
            false,
            30,
            90,
            true,
            false,
            true,
            None,
            None,
            Some(limits),
            None,
            None,
            |_| {},
        )
        .await
    }

    /// Start a server with custom zip-archive entry/byte limits. Useful for
    /// testing the zip download DoS defenses.
    pub async fn start_with_zip_limits(limits: ZipLimits) -> Self {
        Self::start_full_tweaked(
            false,
            false,
            30,
            90,
            true,
            false,
            true,
            None,
            None,
            None,
            Some(limits),
            None,
            |_| {},
        )
        .await
    }

    /// Start a server with custom auth rate limits (anonymous share-download).
    pub async fn start_with_auth_limits(limits: AuthLimits) -> Self {
        Self::start_full_tweaked(
            false,
            false,
            30,
            90,
            true,
            false,
            true,
            None,
            None,
            None,
            None,
            Some(limits),
            |_| {},
        )
        .await
    }

    /// Start a server with a specific `webdav_enabled` setting (for testing
    /// the WebDAV global switch).
    pub async fn start_with_webdav_enabled(webdav_enabled: bool) -> Self {
        Self::start_full(false, false, 30, 90, webdav_enabled, false, true).await
    }

    /// Start a server with the email backend enabled (for password-reset
    /// integration tests; the full flow mints a token).
    pub async fn start_with_email_enabled() -> Self {
        Self::start_full(false, false, 30, 90, true, true, true).await
    }

    /// Start a server with a specific `sso_enabled` setting (for testing the
    /// SSO feature gate and server-info advertisement).
    pub async fn start_with_sso_enabled(sso_enabled: bool) -> Self {
        Self::start_full(false, false, 30, 90, true, false, sso_enabled).await
    }

    /// Start a server with arbitrary server-config tweaks (for testing the
    /// server-info optional fields and feature gates).
    pub async fn start_with_server_info_config(
        tweak: impl FnOnce(&mut infra::config::ServerConfig) + Send + 'static,
    ) -> Self {
        Self::start_full_tweaked(
            false,
            false,
            30,
            90,
            true,
            false,
            true,
            None,
            None,
            None,
            None,
            None,
            move |config| tweak(&mut config.server),
        )
        .await
    }

    /// Start a server with a custom PROPFIND entry cap (for testing the
    /// `propfind-finite-depth` refusal).
    pub async fn start_with_propfind_limit(limit: usize) -> Self {
        Self::start_full_tweaked(
            false,
            false,
            30,
            90,
            true,
            false,
            true,
            None,
            None,
            None,
            None,
            None,
            move |config| config.server.max_propfind_entries = limit,
        )
        .await
    }

    /// Start a server with arbitrary `storage.*` tweaks (for testing the media
    /// helper the sandbox grants, and the directories a request writes to).
    pub async fn start_with_storage_config(
        tweak: impl FnOnce(&mut infra::config::StorageConfig) + Send + 'static,
    ) -> Self {
        Self::start_full_tweaked(
            false,
            false,
            30,
            90,
            true,
            false,
            true,
            None,
            None,
            None,
            None,
            None,
            move |config| tweak(&mut config.storage),
        )
        .await
    }

    /// Start a server with `auth.*` switched (invitations, password reset, …).
    pub async fn start_with_auth_config(
        tweak: impl FnOnce(&mut infra::config::AuthConfig) + Send + 'static,
    ) -> Self {
        Self::start_full_tweaked(
            false,
            false,
            30,
            90,
            true,
            false,
            true,
            None,
            None,
            None,
            None,
            None,
            move |config| tweak(&mut config.auth),
        )
        .await
    }

    /// Start a server with `ui.*` tweaked (`default_language`, ...).
    pub async fn start_with_ui_config(
        tweak: impl FnOnce(&mut infra::config::UiConfig) + Send + 'static,
    ) -> Self {
        Self::start_full_tweaked(
            false,
            false,
            30,
            90,
            true,
            false,
            true,
            None,
            None,
            None,
            None,
            None,
            move |config| tweak(&mut config.ui),
        )
        .await
    }

    /// Open self-registration with mail ready enough to queue verification
    /// messages. The SMTP port is closed, so delivery fails and the outbox row
    /// stays auditable; the request only depends on the queue accepting it.
    pub async fn start_with_open_registration() -> Self {
        Self::start_full_tweaked(
            false,
            false,
            30,
            90,
            true,
            true,
            true,
            None,
            None,
            None,
            None,
            None,
            |config| {
                config.auth.require_invitation = false;
                config.email.enabled = true;
                config.email.host = "127.0.0.1".to_string();
                config.email.port = 1;
                config.email.tls = "none".to_string();
                config.email.from_address = "noreply@example.com".to_string();
                config.email.timeout_secs = 1;
                config.email.max_attempts = 1;
            },
        )
        .await
    }

    /// The proof-of-work policy on, with a low difficulty and a ready (but
    /// deliberately unreachable) mail backend, so registration and reset pages
    /// render without sending anything.
    pub async fn start_with_pow_and_mail() -> Self {
        Self::start_full_tweaked(
            false,
            false,
            30,
            90,
            true,
            true,
            true,
            None,
            None,
            None,
            None,
            None,
            |config| {
                config.auth.captcha_mode = infra::config::CaptchaMode::Always;
                config.auth.captcha_difficulty_bits = 12;
                config.auth.require_invitation = false;
                config.email.enabled = true;
                config.email.host = "127.0.0.1".to_string();
                config.email.port = 1;
                config.email.tls = "none".to_string();
                config.email.from_address = "noreply@example.com".to_string();
                config.email.timeout_secs = 1;
                config.email.max_attempts = 1;
            },
        )
        .await
    }

    async fn start_with_config(
        enable_notification: bool,
        enable_index: bool,
        ping_interval: u64,
        client_timeout: u64,
    ) -> Self {
        Self::start_full(
            enable_notification,
            enable_index,
            ping_interval,
            client_timeout,
            true,
            false,
            true,
        )
        .await
    }

    async fn start_full(
        enable_notification: bool,
        enable_index: bool,
        ping_interval: u64,
        client_timeout: u64,
        webdav_enabled: bool,
        email_enabled: bool,
        sso_enabled: bool,
    ) -> Self {
        Self::start_full_tweaked(
            enable_notification,
            enable_index,
            ping_interval,
            client_timeout,
            webdav_enabled,
            email_enabled,
            sso_enabled,
            None,
            None,
            None,
            None,
            None,
            |_| {},
        )
        .await
    }

    /// Start a server with automatic people tags enabled, no backfill, and the
    /// media helper set to the absolute path a HEIC/AVIF scan needs.
    pub async fn start_with_face_tags_and_media_helper(path: &str) -> Self {
        let path = path.to_string();
        Self::start_full_tweaked(
            false,
            false,
            30,
            90,
            true,
            false,
            true,
            None,
            None,
            None,
            None,
            None,
            move |config| {
                config.face_tags.enabled = true;
                config.face_tags.backfill_enabled = false;
                config.storage.ffmpeg_path = path;
            },
        )
        .await
    }

    /// Start a server with automatic people tags enabled and no backfill.
    pub async fn start_with_face_tags() -> Self {
        Self::start_full_tweaked(
            false,
            false,
            30,
            90,
            true,
            false,
            true,
            None,
            None,
            None,
            None,
            None,
            |config| {
                config.face_tags.enabled = true;
                config.face_tags.backfill_enabled = false;
            },
        )
        .await
    }

    /// Start a server, applying `tweak` to the server config before the app is
    /// built (for server-info optional-field / feature-gate tests).
    #[allow(clippy::too_many_arguments)]
    async fn start_full_tweaked<F>(
        enable_notification: bool,
        enable_index: bool,
        ping_interval: u64,
        client_timeout: u64,
        webdav_enabled: bool,
        email_enabled: bool,
        sso_enabled: bool,
        notif_limits: Option<NotifLimits>,
        task_limits: Option<TaskLimits>,
        temp_limits: Option<TempLimits>,
        zip_limits: Option<ZipLimits>,
        auth_limits: Option<AuthLimits>,
        tweak: F,
    ) -> Self
    where
        F: FnOnce(&mut infra::config::Config),
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base_url = format!("http://127.0.0.1:{}", port);

        // Documents are parsed by the extraction worker, which is this package's binary
        // re-executed; an integration test runs in its own process, so the binary path must
        // be set explicitly for every document test to go through the real confined child.
        // The image profile is measured too: avatars, EXIF and thumbnails decode user bytes
        // through that one profile. The master switch is set once per process here; the
        // host's own answer is asserted in `sandbox_probe_test`.
        sandbox::enable_real_worker();

        // Temp directories are derived from the random port so each server gets
        // a unique path; they are cleaned up in `Drop for TestServer`.
        let block_root = std::env::temp_dir().join(format!("nf-test-{port}"));
        let index_dir = std::env::temp_dir().join(format!("nf-test-{port}-index"));

        let db = sea_orm::Database::connect("sqlite::memory:")
            .await
            .expect("failed to connect to test db");

        migration::Migrator::up(&db, None)
            .await
            .expect("failed to run migrations");

        // Build minimal config for AppState — only block_dir matters for tests.
        let mut config = infra::config::Config {
            server: infra::config::ServerConfig {
                addr: "127.0.0.1".to_string(),
                port,
                version: "8.0.0".to_string(),
                site_url: format!("http://127.0.0.1:{}", port),
                max_upload_size_mb: 4096,
                max_json_body_mb: 64,
                max_chunk_size_mb: 32,
                request_timeout_secs: 36000,
                header_read_timeout_secs: 30,
                body_timeout_secs: 0,
                cors_allowed_origins: vec![],
                cors_max_age_secs: 86400,
                secret_key: String::new(),
                webdav_enabled,
                sso_enabled,
                desktop_custom_brand: None,
                desktop_custom_logo: None,
                encrypted_library_version: 2,
                encrypted_library_pwd_hash_algo: None,
                encrypted_library_pwd_hash_params: None,
                file_search_enabled: true,
                share_download_enabled: true,
                share_upload_enabled: true,
                trusted_proxies: vec![],
                allowed_hosts: vec![],
                trust_request_host: true,
                trust_cf_connecting_ip: false,
                max_propfind_entries: 100_000,
                hsts_include_subdomains: false,
                tray: false,
            },
            database: infra::config::DatabaseConfig {
                url: "sqlite::memory:".to_string(),
                max_connections: 5,
            },
            storage: infra::config::StorageConfig {
                block_dir: block_root.join("blocks"),
                temp_dir: block_root.join("tmp"),
                default_user_quota_bytes: 10_737_418_240,
                // The helper is process-global: every fixture in a binary writes
                // this into the same slot, so they must all name the same file. A
                // bare `ffmpeg` resolves through `PATH` when the server is built,
                // and on a runner where the package manager only edited the
                // registry it stays relative -- overwriting the absolute path a
                // sibling fixture set and failing that fixture's media job.
                ffmpeg_path: sandbox::helper().to_string(),
                max_temp_uploads: temp_limits.unwrap_or_default().max_uploads,
                max_temp_upload_bytes: temp_limits.unwrap_or_default().max_bytes,
                temp_upload_ttl_hours: temp_limits.unwrap_or_default().ttl_hours,
                max_zip_entries: zip_limits.unwrap_or_default().max_entries,
                max_zip_bytes: zip_limits.unwrap_or_default().max_bytes,
                max_zip_task_bytes: zip_limits.unwrap_or_default().max_task_bytes,
                thumbnail_dir: block_root.join("thumbnails"),
                avatar_dir: block_root.join("avatars"),
                block_encryption_mode: "off".to_string(),
                block_flush: "always".to_string(),
                encryption_key: None,
            },
            auth: infra::config::AuthConfig {
                password_hash_iterations: 1000,
                api_token_ttl_days: 180,
                sync_token_ttl_days: 180,
                max_login_attempts: 5,
                lockout_duration_secs: 300,
                max_distinct_usernames_per_ip: 20,
                sso_link_max_per_hour: 30,
                enable_registration: true,
                require_invitation: true,
                captcha_mode: infra::config::CaptchaMode::Off,
                captcha_difficulty_bits: 12,
                captcha_trigger_after: 2,
                enable_password_reset: true,
                password_min_length: 8,
                require_strong_password: false,
                password_reset_max_per_hour: 10,
                registration_max_per_hour: 10,
                totp_max_attempts: 10,
                link_password_max_per_hour: 10,
                repo_password_max_per_hour: 10,
                share_download_max_per_minute: auth_limits
                    .unwrap_or_default()
                    .share_download_max_per_minute,
                webdav_max_failures_per_5min: 30,
                reindex_max_per_hour: 5,
                // Index tests poll /api2/search/ while the debounced commit lands; the
                // production 60/min cadence would throttle a slow runner, so the meter is off.
                search_max_per_minute: 0,
                api_key_ttl_presets_days: vec![7, 30, 90, 180, 365],
                api_key_max_ttl_days: 0,
            },
            logging: infra::config::LoggingConfig {
                level: "debug".to_string(),
                ..Default::default()
            },
            gc: infra::config::GcConfig {
                enabled: false,
                ..Default::default()
            },
            notification: infra::config::NotificationConfig {
                enabled: enable_notification,
                private_key: if enable_notification {
                    "test-notification-secret".to_string()
                } else {
                    String::new()
                },
                ping_interval,
                client_timeout,
                max_connections: notif_limits.unwrap_or_default().max_connections,
                max_connections_per_ip: notif_limits.unwrap_or_default().max_connections_per_ip,
                subscribe_timeout_secs: notif_limits.unwrap_or_default().subscribe_timeout_secs,
                accept_legacy_event_tokens: false,
            },
            index: infra::config::IndexConfig {
                enabled: enable_index,
                index_dir: index_dir.clone(),
                ..Default::default()
            },
            face_tags: infra::config::FaceTagsConfig::default(),
            ocr: infra::config::OcrConfig::default(),
            sandbox: infra::config::SandboxConfig::default(),
            tasks: infra::config::TaskConfig {
                max_active_tasks: task_limits.unwrap_or_default().max_active_tasks,
                // Tests submit few runs; the byte budget only has to be large enough not to interfere.
                ..Default::default()
            },
            admin_init: Default::default(),
            email: infra::config::EmailConfig {
                enabled: email_enabled,
                ..Default::default()
            },
            ui: Default::default(),
            sync: Default::default(),
            settings: Default::default(),
        };
        tweak(&mut config);
        std::fs::create_dir_all(&config.storage.block_dir).unwrap();

        let temp_file_manager = server::service::upload::temp_file::TempFileManager::new(
            config.storage.temp_dir.clone(),
            config.storage.max_temp_uploads,
            config.storage.max_temp_upload_bytes,
        )
        .await;

        // The harness keeps the repository handle its fixtures read; the server
        // state only exposes the service factories.
        let db = Arc::new(db);
        let token_cipher = Arc::new(
            infra::crypto::token_encryption::TokenCipher::from_master_key(
                config.server.secret_key.as_bytes(),
            ),
        );
        let totp_cipher = Arc::new(infra::crypto::totp_encryption::TotpCipher::from_master_key(
            config.server.secret_key.as_bytes(),
        ));
        let repos = Arc::new(Repositories::new(db.clone(), token_cipher, totp_cipher));
        let state = Arc::new(AppState::new_with_repositories(
            (*db).clone(),
            config,
            temp_file_manager,
            repos.clone(),
        ));
        let block_dir = state.config().storage.block_dir.clone();

        // Serve the real app, middleware and all, so tests exercise shipped routing and limits.
        let app = server::app::build_app(state.clone());

        tracing::info!("TestServer started on port {port}");

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

        // Use the connection loop the binary ships (timer + header-read timeout + upgrade
        // support) so tests cover it.
        tokio::spawn(async move {
            server::serve::serve_with_timeouts(
                listener,
                app,
                shutdown_rx,
                Some(std::time::Duration::from_secs(30)),
            )
            .await
            .expect("server failed");
        });

        // Poll /health until the server is ready (typically <1ms): it exists to answer this
        // question and depends on nothing else.
        // Use no_proxy() to avoid proxy resolution delays even when
        // http_proxy is set in the environment.
        let health_url = format!("{}/health", base_url);
        let health_client = reqwest::Client::builder().no_proxy().build().unwrap();
        for _ in 0..50 {
            if health_client.get(&health_url).send().await.is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        Self {
            base_url,
            db,
            repos,
            block_dir,
            state,
            shutdown_tx: Some(shutdown_tx),
            temp_dirs: vec![block_root, index_dir],
        }
    }

    pub fn client(&self) -> client::TestClient {
        client::TestClient::new(&self.base_url)
    }

    /// Create a client with cookie store enabled (for Web UI tests).
    pub fn client_ui(&self) -> client::TestClient {
        client::TestClient::new_with_cookies(&self.base_url)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        // Remove the temp directories this server created so repeated runs do not fill /tmp.
        for dir in &self.temp_dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

pub async fn create_test_user(db: &DatabaseConnection, email: &str, password: &str) -> i32 {
    let password_hash = cached_hash_password(password);
    let now = chrono::Utc::now().timestamp();

    let user = infra::entity::user::ActiveModel {
        id: sea_orm::NotSet,
        email: sea_orm::Set(email.to_string()),
        password_hash: sea_orm::Set(password_hash),
        is_active: sea_orm::Set(true),
        is_admin: sea_orm::Set(false),
        created_at: sea_orm::Set(now),
        last_login_at: sea_orm::NotSet,
        email_verified: sea_orm::Set(true),
        storage_quota: sea_orm::NotSet,
        name: sea_orm::NotSet,
        display_name: sea_orm::NotSet,
        language: sea_orm::NotSet,
        credential_epoch: sea_orm::NotSet,
    };

    user.insert(db).await.unwrap().id
}

/// Grant `user_id` access to `repo_id` by inserting the `repo_members` row directly.
/// No HTTP surface creates shares any more, but the permission predicates still read
/// this table, so tests of "a non-owner can (or cannot) do X" seed the row here.
pub async fn add_repo_member(
    db: &DatabaseConnection,
    repo_id: &str,
    user_id: i32,
    permission: &str,
) -> i32 {
    let now = chrono::Utc::now().timestamp();
    infra::entity::repo_member::ActiveModel {
        id: sea_orm::NotSet,
        repo_id: sea_orm::Set(repo_id.to_string()),
        user_id: sea_orm::Set(user_id),
        permission: sea_orm::Set(permission.to_string()),
        created_at: sea_orm::Set(now),
    }
    .insert(db)
    .await
    .expect("insert repo member")
    .id
}

/// Revoke a grant inserted by [`add_repo_member`]. The membership row is what every
/// permission predicate reads, so deleting it is the state after access is withdrawn.
pub async fn remove_repo_member(db: &DatabaseConnection, repo_id: &str, user_id: i32) {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    infra::entity::repo_member::Entity::delete_many()
        .filter(infra::entity::repo_member::Column::RepoId.eq(repo_id))
        .filter(infra::entity::repo_member::Column::UserId.eq(user_id))
        .exec(db)
        .await
        .expect("delete repo member");
}

pub async fn create_test_admin(db: &DatabaseConnection, email: &str, password: &str) -> i32 {
    let password_hash =
        server::service::auth::password::hash_password(password, TEST_PBKDF2_ITERATIONS);
    let now = chrono::Utc::now().timestamp();

    let user = infra::entity::user::ActiveModel {
        id: sea_orm::NotSet,
        email: sea_orm::Set(email.to_string()),
        password_hash: sea_orm::Set(password_hash),
        is_active: sea_orm::Set(true),
        is_admin: sea_orm::Set(true),
        created_at: sea_orm::Set(now),
        last_login_at: sea_orm::NotSet,
        email_verified: sea_orm::Set(true),
        storage_quota: sea_orm::NotSet,
        name: sea_orm::NotSet,
        display_name: sea_orm::NotSet,
        language: sea_orm::NotSet,
        credential_epoch: sea_orm::NotSet,
    };

    user.insert(db).await.unwrap().id
}

pub async fn create_test_repo(client: &client::TestClient, token: &str, name: &str) -> String {
    let resp = client.create_repo(token, name).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    body["id"].as_str().unwrap().to_string()
}

pub async fn get_sync_token(client: &client::TestClient, api_token: &str, repo_id: &str) -> String {
    let resp = client.download_info(api_token, repo_id).await;
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    body["token"].as_str().unwrap().to_string()
}

// Sync-protocol commit helpers: the `PUT /seafhttp/repo/{id}/commit/HEAD` path is what
// desktop/mobile clients drive, and its tree diff feeds activity logging and the index.

/// A file to upload as an fs object: `(name, content, mode)`.
pub type SyncFileSpec<'a> = (&'a str, &'a [u8], i32);

/// SHA-1 hex of a packed fs object — the object id the server verifies.
pub fn fs_object_id(data: &[u8]) -> String {
    infra::crypto::fs_id::sha1_hex(data)
}

/// One `recv-fs` pack frame: `id[40] · u32be(compressed len) · zlib(json)`.
///
/// The frame layout is a protocol detail several tests hand-built; it lives
/// here once, and the id is checked against the JSON so a typo cannot upload an
/// object under an id the server would reject.
pub fn pack_fs_object(id: &str, json: &str) -> Vec<u8> {
    assert_eq!(
        infra::crypto::fs_id::sha1_hex(json.as_bytes()),
        id,
        "fs object id must be the SHA-1 of its JSON"
    );
    let packed = infra::serialization::pack_fs::compress_fs_data(json.as_bytes()).unwrap();
    let mut body = Vec::with_capacity(id.len() + 4 + packed.len());
    body.extend_from_slice(id.as_bytes());
    body.extend_from_slice(&(packed.len() as u32).to_be_bytes());
    body.extend_from_slice(&packed);
    body
}

/// A pack containing several fs objects, in the order given.
pub fn pack_fs_objects(entries: &[(String, String)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (id, json) in entries {
        body.extend_from_slice(&pack_fs_object(id, json));
    }
    body
}

/// Upload the pack of `entries` and panic on a non-success status.
pub async fn sync_put_fs_objects(
    client: &client::TestClient,
    sync_token: &str,
    repo_id: &str,
    entries: &[(String, String)],
) -> reqwest::Response {
    let body = pack_fs_objects(entries);
    let resp = client.recv_fs(sync_token, repo_id, body).await;
    if !resp.status().is_success() {
        let status = resp.status();
        panic!(
            "recv_fs for fs objects failed: {status} {}",
            resp.text().await.unwrap_or_default()
        );
    }
    resp
}

/// A fresh 40-hex id for tests that only need uniqueness (a commit id, an
/// object name in a fake pack). It is not a content-addressed id.
pub fn random_hex_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    fs_object_id(format!("test-id:{nanos}:{seq}").as_bytes())
}
/// Create an empty *file* fs object with a random id and return it.
/// `recv_fs` stores objects under the id the client sends, so a random id is accepted.
pub async fn sync_put_file(
    client: &client::TestClient,
    token: &str,
    repo_id: &str,
    content: &[u8],
) -> String {
    // Upload the content as a block and reference it, so the file is a normal readable object.
    let block_id = fs_object_id(content);
    let resp = client
        .put_block(token, repo_id, &block_id, content.to_vec())
        .await;
    assert_eq!(resp.status(), 200, "put_block failed");

    let fs = base::common::FsFileData {
        block_ids: vec![block_id],
        size: content.len() as i64,
        obj_type: 1,
        version: 1,
    };
    let json = serde_json::to_string(&fs).unwrap();
    let id = fs_object_id(json.as_bytes());
    let body = pack_fs_object(&id, &json);
    let decoded = infra::serialization::pack_fs::decode_pack_fs_entries(&body).unwrap();
    assert_eq!(decoded.len(), 1);
    assert_eq!(decoded[0].0, id);
    let decompressed = infra::serialization::pack_fs::decompress_fs_data(&decoded[0].1).unwrap();
    assert_eq!(
        infra::crypto::fs_id::sha1_hex(&decompressed),
        id,
        "helpers must agree with the server's strict id check"
    );
    let resp = client.recv_fs(token, repo_id, body).await;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        panic!("recv_fs for file object failed: {status} {body}");
    }
    id
}

/// Build and upload a sync commit for a flat root directory. `entries` is
/// `(file name, content)`, `dirs` is `(directory name, child entries)` and
/// `parent` is the previous commit id (`None` for the first). Returns the
/// commit id and the update-branch response without asserting it, so a
/// rejection test can check the status.
pub async fn sync_commit_unchecked(
    client: &client::TestClient,
    sync_token: &str,
    repo_id: &str,
    entries: &[SyncFileSpec<'_>],
    dirs: &[(&str, &[SyncFileSpec<'_>])],
    parent: Option<&str>,
) -> (String, reqwest::Response) {
    use base::common::{CommitData, DirEntryData, FsDirData};

    let now = chrono::Utc::now().timestamp();
    let mut root_dirents = Vec::new();

    for (dir_name, dir_files) in dirs {
        let mut child_dirents = Vec::new();
        for (name, content, mode) in *dir_files {
            let file_id = sync_put_file(client, sync_token, repo_id, content).await;
            child_dirents.push(DirEntryData {
                id: file_id,
                mode: *mode,
                modifier: "test@example.com".to_string(),
                mtime: now,
                name: (*name).to_string(),
                size: content.len() as i64,
            });
        }
        let dir_data = FsDirData {
            dirents: child_dirents,
            obj_type: 3,
            version: 1,
        };
        let dir_json = serde_json::to_string(&dir_data).unwrap();
        let dir_id = fs_object_id(dir_json.as_bytes());
        let packed = infra::serialization::pack_fs::compress_fs_data(dir_json.as_bytes()).unwrap();
        let mut body = Vec::new();
        body.extend_from_slice(dir_id.as_bytes());
        body.extend_from_slice(&(packed.len() as u32).to_be_bytes());
        body.extend_from_slice(&packed);
        let resp = client.recv_fs(sync_token, repo_id, body).await;
        assert_eq!(resp.status(), 200, "recv_fs for child dir failed");
        root_dirents.push(DirEntryData {
            id: dir_id,
            mode: 0o40000,
            modifier: "test@example.com".to_string(),
            mtime: now,
            name: (*dir_name).to_string(),
            size: 0,
        });
    }

    for (name, content, mode) in entries {
        let file_id = sync_put_file(client, sync_token, repo_id, content).await;
        root_dirents.push(DirEntryData {
            id: file_id,
            mode: *mode,
            modifier: "test@example.com".to_string(),
            mtime: now,
            name: (*name).to_string(),
            size: content.len() as i64,
        });
    }

    let root = FsDirData {
        dirents: root_dirents,
        obj_type: 3,
        version: 1,
    };
    let root_json = serde_json::to_string(&root).unwrap();
    let root_id = fs_object_id(root_json.as_bytes());
    let root_packed =
        infra::serialization::pack_fs::compress_fs_data(root_json.as_bytes()).unwrap();
    let mut pack = Vec::new();
    pack.extend_from_slice(root_id.as_bytes());
    pack.extend_from_slice(&(root_packed.len() as u32).to_be_bytes());
    pack.extend_from_slice(&root_packed);
    let resp = client.recv_fs(sync_token, repo_id, pack).await;
    assert_eq!(resp.status(), 200, "recv_fs for root failed");

    // `put_commit` verifies that a client's id is the hash of its content, so this helper
    // computes it the way an official client does instead of inventing one. A counter in the
    // description keeps repeated commits over an identical tree distinct, which a random id used
    // to do for free.
    static COMMIT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = COMMIT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut commit = CommitData {
        commit_id: String::new(),
        repo_id: repo_id.to_string(),
        root_id,
        creator_name: "test@example.com".to_string(),
        creator: "0".repeat(40),
        description: format!("sync commit {seq}"),
        ctime: now,
        parent_id: parent.map(|p| p.to_string()),
        second_parent_id: None,
        repo_name: None,
        repo_desc: None,
        repo_category: None,
        encrypted: None,
        enc_version: None,
        magic: None,
        salt: None,
        pwd_hash: None,
        pwd_hash_algo: None,
        pwd_hash_params: None,
        key: None,
        version: 1,
        conflict: None,
        new_merge: None,
    };
    commit.commit_id = server::domain::commit::compute_commit_id(&commit);
    let commit_id = commit.commit_id.clone();
    let body = serde_json::to_string(&commit).unwrap().into_bytes();
    let resp = client
        .put_commit(sync_token, repo_id, &commit_id, body)
        .await;
    assert_eq!(resp.status(), 200, "put_commit failed");
    let resp = client.update_branch(sync_token, repo_id, &commit_id).await;
    (commit_id, resp)
}

/// [`sync_commit_unchecked`] with the branch advanced; panics on rejection.
pub async fn sync_commit(
    client: &client::TestClient,
    sync_token: &str,
    repo_id: &str,
    entries: &[SyncFileSpec<'_>],
    dirs: &[(&str, &[SyncFileSpec<'_>])],
    parent: Option<&str>,
) -> String {
    let (commit_id, resp) =
        sync_commit_unchecked(client, sync_token, repo_id, entries, dirs, parent).await;
    assert_eq!(resp.status(), 200, "update_branch failed");
    commit_id
}

/// Stamp a commit JSON body with the content-addressed id an official client computes.
///
/// `put_commit` now verifies that the id is the hash of the commit's fields, so a test that wants
/// a *valid* commit has to derive one instead of inventing it. Returns the id and the re-serialized
/// body; a caller that deliberately uploads an invalid commit skips this helper.
pub fn stamp_commit_id(body: &str) -> (String, String) {
    use base::common::CommitData;

    let mut value: serde_json::Value =
        serde_json::from_str(body).expect("a commit body must be a JSON object");
    let data: CommitData =
        serde_json::from_value(value.clone()).expect("a commit body must deserialize");
    let commit_id = server::domain::commit::compute_commit_id(&data);
    value["commit_id"] = serde_json::Value::String(commit_id.clone());
    (
        commit_id,
        serde_json::to_string(&value).expect("a stamped commit must serialize"),
    )
}

/// Opinionated test fixture that sets up a server, user, repo, and tokens.
/// ```
/// let f = TestFixture::new().await;
/// // f.client, f.api_token, f.repo_id, f.sync_token, f.user_id are all ready.
/// ```
pub struct TestFixture {
    pub server: TestServer,
    pub client: client::TestClient,
    pub email: String,
    pub password: String,
    pub api_token: String,
    pub repo_id: String,
    pub sync_token: String,
    pub user_id: i32,
}

impl TestFixture {
    /// Create a full test environment with one user and one repo.
    /// Default user: `test@example.com` / `password`
    /// Default repo: `test-repo`
    pub async fn new() -> Self {
        Self::with("test@example.com", "password", "test-repo").await
    }

    /// The library's `mtime` as the v2.1 API reports it — the value the web list renders.
    pub async fn repo_mtime(&self) -> i64 {
        let resp = self
            .client
            .get(
                &format!("/api/v2.1/repos/{}/", self.repo_id),
                Some(&self.api_token),
            )
            .await;
        assert_eq!(resp.status(), 200, "get repo for mtime failed");
        let body: serde_json::Value = resp.json().await.unwrap();
        body["mtime"].as_i64().expect("repo mtime is an integer")
    }

    /// The `repos.size` column the incremental accounting maintains.
    pub async fn repo_size(&self) -> i64 {
        use sea_orm::EntityTrait;

        infra::entity::repo::Entity::find_by_id(self.repo_id.clone())
            .one(&*self.server.db)
            .await
            .unwrap()
            .expect("repo row")
            .size
    }

    /// The usage a client is shown (`GET /api2/account/info/`).
    pub async fn account_usage(&self) -> i64 {
        let resp = self
            .client
            .get("/api2/account/info/", Some(&self.api_token))
            .await;
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        body["usage"].as_i64().expect("usage is an integer")
    }

    /// The library's HEAD commit id, as the sync endpoint reports it.
    pub async fn head_commit_id(&self) -> String {
        let resp = self
            .client
            .get_head_commit(&self.sync_token, &self.repo_id)
            .await;
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        body["head_commit_id"]
            .as_str()
            .expect("head_commit_id")
            .to_string()
    }

    /// Set the owner's storage quota directly; `None` means unlimited.
    pub async fn set_storage_quota(&self, quota: Option<i64>) {
        use sea_orm::{ActiveModelTrait, EntityTrait, Set};

        let user_record = infra::entity::user::Entity::find_by_id(self.user_id)
            .one(&*self.server.db)
            .await
            .unwrap()
            .expect("user row");
        let mut active: infra::entity::user::ActiveModel = user_record.into();
        active.storage_quota = Set(quota);
        active.update(&*self.server.db).await.unwrap();
    }

    /// Create a share link through the v2.1 API and return its token.
    pub async fn create_share_link(&self, path: &str) -> String {
        self.create_share_link_with_password(path, None).await
    }

    /// Create a share link with an optional password and return its token.
    pub async fn create_share_link_with_password(
        &self,
        path: &str,
        password: Option<&str>,
    ) -> String {
        let mut body = serde_json::json!({"repo_id": self.repo_id, "path": path});
        if let Some(password) = password {
            body["password"] = serde_json::json!(password);
        }
        let resp = self
            .client
            .post_json("/api/v2.1/share-links/", Some(&self.api_token), &body)
            .await;
        assert_eq!(resp.status(), 200, "create share link failed for {path}");
        let body: serde_json::Value = resp.json().await.unwrap();
        body["token"]
            .as_str()
            .expect("share link token")
            .to_string()
    }

    /// Create an upload link with an optional password and return its token.
    pub async fn create_upload_link(&self, path: &str, password: Option<&str>) -> String {
        let mut body = serde_json::json!({"repo_id": self.repo_id, "path": path});
        if let Some(password) = password {
            body["password"] = serde_json::json!(password);
        }
        let resp = self
            .client
            .post_json("/api/v2.1/upload-links/", Some(&self.api_token), &body)
            .await;
        assert_eq!(resp.status(), 200, "create upload link failed for {path}");
        let body: serde_json::Value = resp.json().await.unwrap();
        body["token"]
            .as_str()
            .expect("upload link token")
            .to_string()
    }

    /// Create a test environment with notification server enabled.
    pub async fn new_with_notification() -> Self {
        let server = TestServer::start_with_notification().await;
        let client = server.client();
        let db = &*server.db;

        let user_id = create_test_user(db, "test@example.com", "password").await;

        let resp = client.login("test@example.com", "password").await;
        assert_eq!(resp.status(), 200, "login failed");
        let body: serde_json::Value = resp.json().await.unwrap();
        let api_token = body["token"].as_str().unwrap().to_string();

        let repo_id = create_test_repo(&client, &api_token, "test-repo").await;
        let sync_token = get_sync_token(&client, &api_token, &repo_id).await;

        Self {
            server,
            client,
            email: "test@example.com".to_string(),
            password: "password".to_string(),
            api_token,
            repo_id,
            sync_token,
            user_id,
        }
    }

    /// Create a full test environment with the download half of sharing turned
    /// off (`server.share_download_enabled = false`): share links cannot be
    /// created or opened, while upload links keep working.
    pub async fn new_with_share_download_disabled() -> Self {
        let server = TestServer::start_with_server_info_config(|cfg| {
            cfg.share_download_enabled = false;
        })
        .await;
        Self::from_server(server).await
    }

    /// Create a full test environment with both halves of sharing turned off
    /// (`server.share_download_enabled` and `server.share_upload_enabled`).
    pub async fn new_with_sharing_disabled() -> Self {
        let server = TestServer::start_with_server_info_config(|cfg| {
            cfg.share_download_enabled = false;
            cfg.share_upload_enabled = false;
        })
        .await;
        Self::from_server(server).await
    }

    /// Create a full test environment with arbitrary `storage.*` tweaks, for a
    /// value read on every request (the default space quota, media paths).
    pub async fn new_with_storage_config(
        tweak: impl FnOnce(&mut infra::config::StorageConfig) + Send + 'static,
    ) -> Self {
        Self::from_server(TestServer::start_with_storage_config(tweak).await).await
    }

    /// Create a full test environment with the encrypted-library policy tweaked
    /// (`server.encrypted_library_*`), for testing `pwd_hash`-based library
    /// passwords.
    pub async fn new_with_encrypted_library_config(
        tweak: impl FnOnce(&mut infra::config::ServerConfig) + Send + 'static,
    ) -> Self {
        Self::from_server(TestServer::start_with_server_info_config(tweak).await).await
    }

    /// Create a full test environment whose media helper is `path`.
    /// `storage.ffmpeg_path` is a command name looked up on the process's own
    /// `PATH`, and the sandbox grants the one file it resolves to. A test that
    /// has an absolute helper — the real `ffmpeg` CI installed, rather than a
    /// package manager's shim — points the server at it with this.
    pub async fn new_with_media_helper(path: &str) -> Self {
        let path = path.to_string();
        Self::from_server(
            TestServer::start_with_storage_config(move |cfg| cfg.ffmpeg_path = path).await,
        )
        .await
    }

    /// Log in a fresh user against an already-started server and give them one
    /// library, mirroring [`TestFixture::new`].
    async fn from_server(server: TestServer) -> Self {
        let client = server.client();
        let db = &*server.db;

        let user_id = create_test_user(db, "test@example.com", "password").await;

        let resp = client.login("test@example.com", "password").await;
        assert_eq!(resp.status(), 200, "login failed");
        let body: serde_json::Value = resp.json().await.unwrap();
        let api_token = body["token"].as_str().unwrap().to_string();

        let repo_id = create_test_repo(&client, &api_token, "test-repo").await;
        let sync_token = get_sync_token(&client, &api_token, &repo_id).await;

        Self {
            server,
            client,
            email: "test@example.com".to_string(),
            password: "password".to_string(),
            api_token,
            repo_id,
            sync_token,
            user_id,
        }
    }

    /// Create a test environment with a custom background copy/move task limit.
    pub async fn new_with_task_limits(max_active_tasks: u64) -> Self {
        let server = TestServer::start_with_task_limits(TaskLimits { max_active_tasks }).await;
        let client = server.client();
        let db = &*server.db;

        let user_id = create_test_user(db, "test@example.com", "password").await;

        let resp = client.login("test@example.com", "password").await;
        assert_eq!(resp.status(), 200, "login failed");
        let body: serde_json::Value = resp.json().await.unwrap();
        let api_token = body["token"].as_str().unwrap().to_string();

        let repo_id = create_test_repo(&client, &api_token, "test-repo").await;
        let sync_token = get_sync_token(&client, &api_token, &repo_id).await;

        Self {
            server,
            client,
            email: "test@example.com".to_string(),
            password: "password".to_string(),
            api_token,
            repo_id,
            sync_token,
            user_id,
        }
    }

    /// Create a test environment with a custom temp-upload (resumable
    /// Content-Range) active-upload cap.
    pub async fn new_with_temp_limits(max_uploads: u64) -> Self {
        let server = TestServer::start_with_temp_limits(TempLimits {
            max_uploads,
            ..Default::default()
        })
        .await;
        let client = server.client();
        let db = &*server.db;

        let user_id = create_test_user(db, "test@example.com", "password").await;

        let resp = client.login("test@example.com", "password").await;
        assert_eq!(resp.status(), 200, "login failed");
        let body: serde_json::Value = resp.json().await.unwrap();
        let api_token = body["token"].as_str().unwrap().to_string();

        let repo_id = create_test_repo(&client, &api_token, "test-repo").await;
        let sync_token = get_sync_token(&client, &api_token, &repo_id).await;

        Self {
            server,
            client,
            email: "test@example.com".to_string(),
            password: "password".to_string(),
            api_token,
            repo_id,
            sync_token,
            user_id,
        }
    }

    /// Create a test environment with a custom PROPFIND entry cap.
    pub async fn new_with_propfind_limit(limit: usize) -> Self {
        let server = TestServer::start_with_propfind_limit(limit).await;
        let client = server.client();
        let db = &*server.db;

        let user_id = create_test_user(db, "test@example.com", "password").await;

        let resp = client.login("test@example.com", "password").await;
        assert_eq!(resp.status(), 200, "login failed");
        let body: serde_json::Value = resp.json().await.unwrap();
        let api_token = body["token"].as_str().unwrap().to_string();

        let repo_id = create_test_repo(&client, &api_token, "test-repo").await;
        let sync_token = get_sync_token(&client, &api_token, &repo_id).await;

        Self {
            server,
            client,
            email: "test@example.com".to_string(),
            password: "password".to_string(),
            api_token,
            repo_id,
            sync_token,
            user_id,
        }
    }

    /// Create a test environment with custom auth rate limits.
    pub async fn new_with_auth_limits(limits: AuthLimits) -> Self {
        let server = TestServer::start_with_auth_limits(limits).await;
        let client = server.client();
        let db = &*server.db;

        let user_id = create_test_user(db, "test@example.com", "password").await;

        let resp = client.login("test@example.com", "password").await;
        assert_eq!(resp.status(), 200, "login failed");
        let body: serde_json::Value = resp.json().await.unwrap();
        let api_token = body["token"].as_str().unwrap().to_string();

        let repo_id = create_test_repo(&client, &api_token, "test-repo").await;
        let sync_token = get_sync_token(&client, &api_token, &repo_id).await;

        Self {
            server,
            client,
            email: "test@example.com".to_string(),
            password: "password".to_string(),
            api_token,
            repo_id,
            sync_token,
            user_id,
        }
    }

    /// Create a test environment with custom zip-archive entry/byte limits.
    pub async fn new_with_zip_limits(limits: ZipLimits) -> Self {
        let server = TestServer::start_with_zip_limits(limits).await;
        let client = server.client();
        let db = &*server.db;

        let user_id = create_test_user(db, "test@example.com", "password").await;

        let resp = client.login("test@example.com", "password").await;
        assert_eq!(resp.status(), 200, "login failed");
        let body: serde_json::Value = resp.json().await.unwrap();
        let api_token = body["token"].as_str().unwrap().to_string();

        let repo_id = create_test_repo(&client, &api_token, "test-repo").await;
        let sync_token = get_sync_token(&client, &api_token, &repo_id).await;

        Self {
            server,
            client,
            email: "test@example.com".to_string(),
            password: "password".to_string(),
            api_token,
            repo_id,
            sync_token,
            user_id,
        }
    }

    /// Create with a custom user and repo name.
    pub async fn with(email: &str, password: &str, repo_name: &str) -> Self {
        let server = TestServer::start().await;
        let client = server.client();
        let db = &*server.db;

        let user_id = create_test_user(db, email, password).await;

        let resp = client.login(email, password).await;
        assert_eq!(resp.status(), 200, "login failed for {email}");
        let body: serde_json::Value = resp.json().await.unwrap();
        let api_token = body["token"].as_str().unwrap().to_string();

        let repo_id = create_test_repo(&client, &api_token, repo_name).await;
        let sync_token = get_sync_token(&client, &api_token, &repo_id).await;

        Self {
            server,
            client,
            email: email.to_string(),
            password: password.to_string(),
            api_token,
            repo_id,
            sync_token,
            user_id,
        }
    }

    /// Create a test environment with the indexer and image OCR enabled.
    pub async fn new_with_index_and_ocr() -> Self {
        let server = TestServer::start_with_index_and_ocr().await;
        let client = server.client();
        let db = &*server.db;

        let user_id = create_test_user(db, "test@example.com", "password").await;

        let resp = client.login("test@example.com", "password").await;
        assert_eq!(resp.status(), 200, "login failed");
        let body: serde_json::Value = resp.json().await.unwrap();
        let api_token = body["token"].as_str().unwrap().to_string();

        let repo_id = create_test_repo(&client, &api_token, "test-repo").await;
        let sync_token = get_sync_token(&client, &api_token, &repo_id).await;

        Self {
            server,
            client,
            email: "test@example.com".to_string(),
            password: "password".to_string(),
            api_token,
            repo_id,
            sync_token,
            user_id,
        }
    }

    /// Create a test environment with indexer enabled.
    pub async fn new_with_index() -> Self {
        let server = TestServer::start_with_index().await;
        let client = server.client();
        let db = &*server.db;

        let user_id = create_test_user(db, "test@example.com", "password").await;

        let resp = client.login("test@example.com", "password").await;
        assert_eq!(resp.status(), 200, "login failed");
        let body: serde_json::Value = resp.json().await.unwrap();
        let api_token = body["token"].as_str().unwrap().to_string();

        let repo_id = create_test_repo(&client, &api_token, "test-repo").await;
        let sync_token = get_sync_token(&client, &api_token, &repo_id).await;

        Self {
            server,
            client,
            email: "test@example.com".to_string(),
            password: "password".to_string(),
            api_token,
            repo_id,
            sync_token,
            user_id,
        }
    }

    /// Create a test environment with automatic people tags enabled.
    pub async fn new_with_face_tags() -> Self {
        Self::face_tags_fixture(TestServer::start_with_face_tags().await).await
    }

    /// The same, with the media helper an absolute path: a HEIC/HEIF/AVIF scan
    /// decodes the still through it before the detector sees the bytes.
    pub async fn new_with_face_tags_and_media_helper(path: &str) -> Self {
        Self::face_tags_fixture(TestServer::start_with_face_tags_and_media_helper(path).await).await
    }

    /// The fixture body the two people-tag constructors share.
    async fn face_tags_fixture(server: TestServer) -> Self {
        let client = server.client();
        let db = &*server.db;

        let user_id = create_test_user(db, "test@example.com", "password").await;
        let resp = client.login("test@example.com", "password").await;
        assert_eq!(resp.status(), 200, "login failed");
        let body: serde_json::Value = resp.json().await.unwrap();
        let api_token = body["token"].as_str().unwrap().to_string();
        let repo_id = create_test_repo(&client, &api_token, "test-repo").await;
        let sync_token = get_sync_token(&client, &api_token, &repo_id).await;
        Self {
            server,
            client,
            email: "test@example.com".to_string(),
            password: "password".to_string(),
            api_token,
            repo_id,
            sync_token,
            user_id,
        }
    }

    /// Create a test environment with a user but no repo (for tests that don't need one).
    pub async fn no_repo(email: &str, password: &str) -> Self {
        let server = TestServer::start().await;
        let client = server.client();
        let db = &*server.db;

        let user_id = create_test_user(db, email, password).await;

        let resp = client.login(email, password).await;
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        let api_token = body["token"].as_str().unwrap().to_string();

        Self {
            server,
            client,
            email: email.to_string(),
            password: password.to_string(),
            api_token,
            repo_id: String::new(),
            sync_token: String::new(),
            user_id,
        }
    }
}

/// Lightweight environment returned by `SharedFixture::new_env()`.
/// Does NOT own the server — the server is shared across all test_envs.
pub struct TestEnv {
    pub client: client::TestClient,
    pub base_url: String,
    pub db: Arc<DatabaseConnection>,
    pub email: String,
    pub password: String,
    pub api_token: String,
    pub repo_id: String,
    pub sync_token: String,
    pub user_id: i32,
}

/// Shared test fixture that starts a single server per test binary.
/// Use via `tokio::sync::OnceCell` for lazy initialization:
/// ```ignore
/// static SHARED: tokio::sync::OnceCell<SharedFixture> = tokio::sync::OnceCell::const_new();
/// #[tokio::test]
/// async fn my_test() {
///     let shared = SHARED.get_or_init(|| async { SharedFixture::new().await }).await;
///     let env = shared.new_env().await;
///     // env.client, env.api_token, env.repo_id are ready
/// }
/// ```
pub struct SharedFixture {
    server: TestServer,
    counter: AtomicU32,
}

impl SharedFixture {
    /// Start a single server and prepare for multiple test environments.
    pub async fn new() -> Self {
        Self {
            server: TestServer::start().await,
            counter: AtomicU32::new(1),
        }
    }

    /// Create an isolated (user, repo) pair on the shared server.
    /// Each call returns a unique email to guarantee isolation.
    pub async fn new_env(&self) -> TestEnv {
        let uid = self.counter.fetch_add(1, Ordering::Relaxed);
        let email = format!("test{}@example.com", uid);
        let password = "password";
        let repo_name = format!("test-repo-{}", uid);

        let client = self.server.client();
        let db = &*self.server.db;

        let user_id = create_test_user(db, &email, password).await;
        let resp = client.login(&email, password).await;
        assert_eq!(resp.status(), 200, "login failed for {email}");
        let body: serde_json::Value = resp.json().await.unwrap();
        let api_token = body["token"].as_str().unwrap().to_string();
        let repo_id = create_test_repo(&client, &api_token, &repo_name).await;
        let sync_token = get_sync_token(&client, &api_token, &repo_id).await;

        TestEnv {
            client,
            base_url: self.server.base_url.clone(),
            db: self.server.db.clone(),
            email,
            password: password.to_string(),
            api_token,
            repo_id,
            sync_token,
            user_id,
        }
    }

    /// Create an isolated user (without a repo) on the shared server.
    pub async fn new_user(&self) -> TestEnv {
        let uid = self.counter.fetch_add(1, Ordering::Relaxed);
        let email = format!("test{}@example.com", uid);
        let password = "password";

        let client = self.server.client();
        let db = &*self.server.db;

        let user_id = create_test_user(db, &email, password).await;
        let resp = client.login(&email, password).await;
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        let api_token = body["token"].as_str().unwrap().to_string();

        TestEnv {
            client,
            base_url: self.server.base_url.clone(),
            db: self.server.db.clone(),
            email,
            password: password.to_string(),
            api_token,
            repo_id: String::new(),
            sync_token: String::new(),
            user_id,
        }
    }
}

// Document fixtures: the index tests upload real container formats, so these build the
// smallest file each parser accepts. `text` is inserted verbatim and must be plain
// XML-safe text with no `&`, `<` or `>`.

const XML_DECL: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;

const OFFICE_DOC_REL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument";

/// Build a one-page PDF whose content stream draws `text`.
/// Written by hand so the cross-reference table is genuinely valid.
pub fn minimal_pdf(text: &str) -> Vec<u8> {
    minimal_pdf_with_stream(&format!("BT /F1 24 Tf 72 720 Td ({text}) Tj ET"))
}

/// Build a one-page PDF whose content stream is `stream` verbatim, for a caller that needs
/// more than one text object (e.g. a document at the size cap). The stream must be ASCII.
pub fn minimal_pdf_with_stream(stream: &str) -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
         /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"
            .to_string(),
        format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];

    let mut out = String::from("%PDF-1.4\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, body) in objects.iter().enumerate() {
        // Offsets are byte offsets; every byte written so far is ASCII.
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{body}\nendobj\n", index + 1));
    }

    let xref = out.len();
    out.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
    out.push_str("0000000000 65535 f \n");
    for offset in &offsets {
        out.push_str(&format!("{offset:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    ));
    out.into_bytes()
}

/// A one-page PDF whose only content is the OCR sample image.
///
/// The page has no text operators, so `lopdf` sees no text layer and the indexer
/// asks OCR to render it. The JPEG is generated from the same fixture the image
/// OCR test uses, so both paths pin the same words.
pub fn scanned_pdf() -> Vec<u8> {
    let (jpeg, width, height) = sample_image_jpeg();
    let content = format!("q {width} 0 0 {height} 0 0 cm /Im0 Do Q");
    let image = image_object(&jpeg, width, height);
    assemble_objects(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] \
             /Resources << /XObject << /Im0 5 0 R >> >> /Contents 4 0 R >>"
        )
        .into_bytes(),
        stream_object_bytes(content.as_bytes()),
        image,
    ])
}

/// A two-page PDF: page 1 is a normal text page, page 2 is the scanned image.
///
/// The text and the image carry different words, so an integration test can
/// assert that both the text layer and the OCR page reached the index and that
/// the page numbers were mapped correctly.
pub fn mixed_pdf(text: &str) -> Vec<u8> {
    let (jpeg, width, height) = sample_image_jpeg();
    let text_stream = format!("BT /F1 24 Tf 72 700 Td ({text}) Tj ET");
    let image_stream = format!("q {width} 0 0 {height} 0 0 cm /Im0 Do Q");
    assemble_objects(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 6 0 R] /Count 2 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
          /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"
            .to_vec(),
        stream_object_bytes(text_stream.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] \
             /Resources << /XObject << /Im0 8 0 R >> >> /Contents 7 0 R >>"
        )
        .into_bytes(),
        stream_object_bytes(image_stream.as_bytes()),
        image_object(&jpeg, width, height),
    ])
}

/// Decode the OCR sample page and encode it as a JPEG for a PDF image XObject.
fn sample_image_jpeg() -> (Vec<u8>, u32, u32) {
    let png = include_bytes!("../fixtures/ocr/sample.png");
    let image = image::load_from_memory(png).expect("the OCR sample decodes");
    let rgb = image.to_rgb8();
    let (width, height) = rgb.dimensions();
    let mut jpeg = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90);
    encoder
        .encode(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8)
        .expect("the sample encodes as JPEG");
    (jpeg, width, height)
}

/// A `/DCTDecode` image XObject, stream bytes included.
fn image_object(jpeg: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = format!(
        "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
         /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
        jpeg.len()
    )
    .into_bytes();
    out.extend_from_slice(jpeg);
    out.extend_from_slice(b"\nendstream");
    out
}

fn stream_object_bytes(content: &[u8]) -> Vec<u8> {
    let mut out = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
    out.extend_from_slice(content);
    out.extend_from_slice(b"\nendstream");
    out
}

/// Byte-oriented PDF assembler: the image stream makes a `String` unfit.
fn assemble_objects(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }

    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// Build a `.docx` holding `text` as a single paragraph.
pub fn minimal_docx(text: &str) -> Vec<u8> {
    const CONTENT_TYPE: &str =
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml";
    let document = format!(
        "{XML_DECL}<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
         <w:body><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:body></w:document>"
    );
    zip_parts(&[
        ("_rels/.rels", office_rels("word/document.xml")),
        (
            "[Content_Types].xml",
            content_types("/word/document.xml", CONTENT_TYPE),
        ),
        ("word/document.xml", document),
    ])
}

/// Build a `.xlsx` holding `text` in cell `A1`.
pub fn minimal_xlsx(text: &str) -> Vec<u8> {
    const CONTENT_TYPE: &str =
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml";
    let workbook = format!(
        "{XML_DECL}<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" \
         xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\
         <sheets><sheet name=\"Sheet1\" sheetId=\"1\" r:id=\"rId1\"/></sheets></workbook>"
    );
    let sheet = format!(
        "{XML_DECL}<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
         <sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>{text}</t></is></c>\
         </row></sheetData></worksheet>"
    );
    zip_parts(&[
        ("_rels/.rels", office_rels("xl/workbook.xml")),
        (
            "[Content_Types].xml",
            content_types("/xl/workbook.xml", CONTENT_TYPE),
        ),
        ("xl/workbook.xml", workbook),
        ("xl/worksheets/sheet1.xml", sheet),
        (
            "xl/_rels/workbook.xml.rels",
            part_rels(
                "http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet",
                "worksheets/sheet1.xml",
            ),
        ),
    ])
}

/// Build a `.pptx` holding `text` on slide 1.
pub fn minimal_pptx(text: &str) -> Vec<u8> {
    const CONTENT_TYPE: &str =
        "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml";
    let presentation = format!(
        "{XML_DECL}<p:presentation xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" \
         xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\
         <p:sldIdLst><p:sldId id=\"256\" r:id=\"rId1\"/></p:sldIdLst></p:presentation>"
    );
    let slide = format!(
        "{XML_DECL}<p:sld xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" \
         xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\"><p:cSld><p:spTree><p:sp>\
         <p:txBody><a:bodyPr/><a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:txBody>\
         </p:sp></p:spTree></p:cSld></p:sld>"
    );
    zip_parts(&[
        ("_rels/.rels", office_rels("ppt/presentation.xml")),
        (
            "[Content_Types].xml",
            content_types("/ppt/presentation.xml", CONTENT_TYPE),
        ),
        ("ppt/presentation.xml", presentation),
        ("ppt/slides/slide1.xml", slide),
        (
            "ppt/_rels/presentation.xml.rels",
            part_rels(
                "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide",
                "slides/slide1.xml",
            ),
        ),
    ])
}

/// The package-level relationship that names the main document part.
fn office_rels(target: &str) -> String {
    format!(
        "{XML_DECL}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
         <Relationship Id=\"rId1\" Type=\"{OFFICE_DOC_REL}\" Target=\"{target}\"/></Relationships>"
    )
}

/// A part-to-part relationship list.
fn part_rels(relationship_type: &str, target: &str) -> String {
    format!(
        "{XML_DECL}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
         <Relationship Id=\"rId1\" Type=\"{relationship_type}\" Target=\"{target}\"/></Relationships>"
    )
}

/// The content-type map every OOXML package carries.
fn content_types(part: &str, content_type: &str) -> String {
    format!(
        "{XML_DECL}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
         <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
         <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
         <Override PartName=\"{part}\" ContentType=\"{content_type}\"/></Types>"
    )
}

/// Zip the given `(path, body)` parts into an OOXML package.
fn zip_parts(parts: &[(&str, String)]) -> Vec<u8> {
    use std::io::Write;

    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, body) in parts {
        writer
            .start_file(*name, options)
            .expect("start archive part");
        writer
            .write_all(body.as_bytes())
            .expect("write archive part");
    }
    writer.finish().expect("finish archive").into_inner()
}

/// A `.docx` whose central directory claims a part expands past the extractor's budget.
/// Only the declaration is a lie: the package is a few hundred bytes, and this is the
/// shape a crafted file actually takes.
pub fn bomb_docx() -> Vec<u8> {
    let mut package = minimal_docx("zebraquartz");
    let declared = (8 * server::indexer::extract::MAX_STRUCTURED_BYTES + 1) as u32;
    patch_declared_uncompressed_size(&mut package, declared);
    package
}

/// Rewrite the declared uncompressed size of every central directory entry.
/// Offset 24 of a central directory header (`PK\x01\x02`) is the uncompressed
/// size, which is the field the archive reader believes.
fn patch_declared_uncompressed_size(package: &mut [u8], declared: u32) {
    let mut patched = 0;
    let mut index = 0;
    while let Some(found) = package[index..]
        .windows(4)
        .position(|window| window == b"PK\x01\x02")
    {
        let at = index + found + 24;
        package[at..at + 4].copy_from_slice(&declared.to_le_bytes());
        patched += 1;
        index = at + 4;
    }
    assert!(patched > 0, "the fixture must have a central directory");
}
