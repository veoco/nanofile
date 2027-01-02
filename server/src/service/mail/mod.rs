//! Outbound email: settings, rendering, the retry queue and delivery.
//!
//! * [`settings`] — effective SMTP settings from the layered configuration.
//! * [`message`] — a kind rendered into subject + text + HTML, and the raw RFC 5322 message.
//! * [`queue`] — the outbox table: queueing, claiming, backoff, retention.
//! * [`admin`] — the sysadmin email page's outbox read model and row actions.
//! * [`transport`] — SMTP with mandatory certificate validation.
//! * [`detect`] — whether a login is from an unused device or browser.
//!
//! Notifications are queued and sent in the background, and a delivery failure is
//! recorded on the queue row and in the log. The two explicit operations can fail
//! the request that calls them: open registration reports a queueing failure so it
//! can roll back, and the admin test message returns the first attempt's result.
//! While [`Mailer::ready`] is false nothing is minted, queued, sent or retried,
//! which keeps the password-reset flow honest; a reset link is never stored in
//! the clear.
//!
//! Delivery is SMTP only: there is no file/`.eml` transport, no HTTP send mode and
//! no outbound webhook. The admin test message goes through the same SMTP path as
//! every other message.

pub mod admin;
pub mod detect;
pub mod i18n;
pub mod message;
pub mod queue;
pub mod settings;
pub mod transport;

use std::sync::Arc;

use base::error::AppError;
#[cfg(test)]
use infra::config::Config;
use infra::crypto::token_encryption::TokenCipher;
use infra::entity::email_message;

use crate::repository::Repositories;

pub use i18n::MailStrings;
pub use message::MailParams;
pub use settings::{EmailSettings, TlsMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailKind {
    PasswordReset,
    /// Proof that a self-registered account owns its address.
    EmailVerification,
    /// A client device signed in for the first time.
    NewDevice,
    /// An API key was created.
    ApiKeyCreated,
    /// A browser signed in from a fingerprint the account had not used.
    NewLogin,
    /// The administrator's own probe from `/sysadmin/email/`.
    Test,
}

impl MailKind {
    pub const ALL: [MailKind; 6] = [
        MailKind::PasswordReset,
        MailKind::EmailVerification,
        MailKind::NewDevice,
        MailKind::ApiKeyCreated,
        MailKind::NewLogin,
        MailKind::Test,
    ];

    /// Stable identifier, persisted in `email_messages.kind`.
    pub const fn id(self) -> &'static str {
        match self {
            MailKind::PasswordReset => "password_reset",
            MailKind::EmailVerification => "email_verification",
            MailKind::NewDevice => "new_device",
            MailKind::ApiKeyCreated => "api_key_created",
            MailKind::NewLogin => "new_login",
            MailKind::Test => "test",
        }
    }

    pub fn from_id(value: &str) -> Option<Self> {
        MailKind::ALL.into_iter().find(|kind| kind.id() == value)
    }

    pub const fn i18n_key(self) -> &'static str {
        match self {
            MailKind::PasswordReset => "admin.email_kind_password_reset",
            MailKind::EmailVerification => "admin.email_kind_email_verification",
            MailKind::NewDevice => "admin.email_kind_new_device",
            MailKind::ApiKeyCreated => "admin.email_kind_api_key_created",
            MailKind::NewLogin => "admin.email_kind_new_login",
            MailKind::Test => "admin.email_kind_test",
        }
    }
}

/// A reason a message could not be delivered, as the text the queue row and log record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailError(String);

impl MailError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for MailError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MailError {}

impl From<MailError> for AppError {
    fn from(error: MailError) -> Self {
        AppError::Internal(error.0)
    }
}

/// The mail subsystem, held on `AppState`. It keeps the configuration *handle*, not
/// a copy, so no cache exists to invalidate.
pub struct Mailer {
    repos: Arc<Repositories>,
    cipher: Arc<TokenCipher>,
    config: infra::settings::RuntimeConfig,
    /// Wakes the outbox worker the moment a message is queued, so a notification
    /// does not wait out the retry tick.
    ///
    /// A permit, not a queue: `notify_one` stores one if nobody is waiting, and an
    /// empty drain is harmless, which is what makes it safe on the queueing path.
    wake: Arc<tokio::sync::Notify>,
}

impl Mailer {
    pub fn new(
        repos: Arc<Repositories>,
        cipher: Arc<TokenCipher>,
        config: infra::settings::RuntimeConfig,
    ) -> Self {
        Self {
            repos,
            cipher,
            config,
            wake: Arc::new(tokio::sync::Notify::new()),
        }
    }

    /// Ask the outbox worker to drain now; called when a message is queued and by the
    /// admin's "deliver queued mail" button. Cheap and infallible: a signal arriving
    /// while the worker drains is remembered.
    pub fn nudge(&self) {
        self.wake.notify_one();
    }

    pub async fn wait_for_nudge(&self) {
        self.wake.notified().await;
    }

    /// Whether `[email] enabled` is set; the SMTP settings may still be incomplete.
    pub fn config_enabled(&self) -> bool {
        self.config.get().email.enabled
    }

    pub fn site_url(&self) -> String {
        self.config.get().server.site_url.clone()
    }

    /// The domain used for `EHLO` and the generated `Message-ID`.
    pub fn hello_name(&self) -> String {
        message::message_id_domain(&self.site_url())
    }

    pub fn default_language(&self) -> String {
        self.config.get().ui.default_language.clone()
    }

    /// The settings in force now: one snapshot read, so a save is used next delivery.
    pub fn settings(&self) -> EmailSettings {
        EmailSettings::from_config(&self.config.get())
    }

    pub fn ready(&self) -> bool {
        self.settings().ready()
    }

    /// Whether the subsystem is ready and the kind's switch is on.
    pub fn allows(&self, kind: MailKind) -> bool {
        let settings = self.settings();
        settings.ready() && settings.allows(kind)
    }

    /// Send one message from the admin page and report the result.
    ///
    /// The only synchronous send: an administrator clicking "send test" waits for this
    /// answer, while notifications are queued because a login must not wait on SMTP.
    /// A test message is attempted once: its first failure is terminal and reported
    /// here, matching the failed row the outbox shows. The administrator can retry the
    /// row by hand after fixing the relay. Notifications keep the configured retry
    /// budget instead.
    pub async fn send_test(&self, to: &str, language: Option<&str>) -> Result<(), AppError> {
        let settings = self.settings();
        if !settings.ready() {
            return Err(AppError::BadRequest(not_ready_reason(&settings)));
        }
        if !settings::is_valid_address(to) {
            return Err(AppError::BadRequest(format!(
                "not a valid email address: {to}"
            )));
        }

        let now = chrono::Utc::now().timestamp();
        let params = MailParams {
            site_url: Some(self.site_url().to_string()),
            time_ts: Some(now),
            ..Default::default()
        };
        let row = self
            .queue(&settings, MailKind::Test, to, None, language, &params, now)
            .await?;

        let delivered = queue::attempt(
            &self.repos,
            &self.cipher,
            &settings,
            &self.hello_name(),
            &row,
            now,
        )
        .await?;
        if delivered {
            return Ok(());
        }
        // Report the recorded reason rather than a generic failure. The first failure
        // is terminal for a test row (see `queue::attempt`), so this error and the
        // outbox row agree; a manual retry remains available from the outbox.
        let reason = self
            .repos
            .email_message
            .find_by_id(row.id)
            .await?
            .and_then(|row| row.last_error)
            .unwrap_or_else(|| "delivery failed".to_string());
        Err(AppError::BadRequest(format!(
            "the test message could not be delivered and is not retried automatically: {reason}"
        )))
    }

    /// Queue a notification and try to deliver it in the background.
    ///
    /// Returns immediately; every failure path (mail disabled, kind switched off, bad
    /// recipient, database error) is logged and swallowed.
    pub async fn notify(
        &self,
        kind: MailKind,
        to: &str,
        user_id: Option<i32>,
        language: Option<&str>,
        params: MailParams,
    ) {
        if let Err(e) = self.notify_inner(kind, to, user_id, language, params).await {
            tracing::warn!("could not queue a {} notification: {e}", kind.id());
        }
    }

    async fn notify_inner(
        &self,
        kind: MailKind,
        to: &str,
        user_id: Option<i32>,
        language: Option<&str>,
        params: MailParams,
    ) -> Result<(), AppError> {
        let settings = self.settings();
        // Cheapest checks first: with mail off (the default) a login costs nothing.
        if !settings.ready() || !settings.allows(kind) {
            return Ok(());
        }
        if !settings::is_valid_address(to) {
            tracing::warn!(
                "not sending a {} notification: unusable recipient address",
                kind.id()
            );
            return Ok(());
        }

        let now = chrono::Utc::now().timestamp();
        self.queue(&settings, kind, to, user_id, language, &params, now)
            .await?;
        // One delivery path: the outbox worker takes the row from here, so nothing
        // races this attempt for the same message.
        self.nudge();
        Ok(())
    }

    /// Tell the owner that a client device signed in for the first time.
    pub async fn notify_new_device(
        &self,
        user_id: i32,
        platform: &str,
        device_id: &str,
        device_name: &str,
        ip: &str,
    ) {
        // The identifier is only for matching; the reader wants the reported name.
        let device = if device_name.trim().is_empty() {
            if device_id.trim().is_empty() {
                platform
            } else {
                device_id
            }
        } else {
            device_name
        };
        let params = MailParams {
            device: Some(device.to_string()),
            platform: Some(platform.to_string()),
            ip: Some(ip.to_string()),
            ..Default::default()
        };
        self.notify_for_user(MailKind::NewDevice, user_id, params)
            .await;
    }

    /// Tell the owner that a browser they had not used signed in.
    pub async fn notify_new_login(&self, user_id: i32, user_agent: Option<&str>, ip: &str) {
        let browser = user_agent
            .map(base::user_agent::describe)
            .filter(|label| !label.trim().is_empty());
        let params = MailParams {
            browser,
            ip: Some(ip.to_string()),
            ..Default::default()
        };
        self.notify_for_user(MailKind::NewLogin, user_id, params)
            .await;
    }

    /// Tell the owner that an API key was created.
    pub async fn notify_api_key_created(&self, user_id: i32, key_name: &str) {
        let params = MailParams {
            key_name: Some(key_name.to_string()),
            ..Default::default()
        };
        self.notify_for_user(MailKind::ApiKeyCreated, user_id, params)
            .await;
    }

    /// Notify an account, resolving the recipient from the user row; an unset
    /// language falls back to the site default inside [`MailStrings::get`].
    async fn notify_for_user(&self, kind: MailKind, user_id: i32, mut params: MailParams) {
        let user = match self.repos.user.find_by_id(user_id).await {
            Ok(Some(user)) => user,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!("could not load user {user_id} for a notification: {e}");
                return;
            }
        };
        if params.display_name.is_none() {
            params.display_name = Some(user.nickname());
        }
        self.notify(
            kind,
            &user.email,
            Some(user_id),
            user.language.as_deref(),
            params,
        )
        .await;
    }

    /// Send the password-reset link, rendered once, encrypted into the queue and
    /// never kept in the clear.
    pub async fn send_password_reset(
        &self,
        to: &str,
        user_id: i32,
        language: Option<&str>,
        reset_url: &str,
        ip: Option<&str>,
    ) {
        let params = MailParams {
            link: Some(reset_url.to_string()),
            ttl_days: Some(crate::service::auth::password_reset::RESET_TOKEN_TTL_SECONDS / 86_400),
            ip: ip.map(str::to_string),
            time_ts: Some(chrono::Utc::now().timestamp()),
            ..Default::default()
        };
        self.notify(MailKind::PasswordReset, to, Some(user_id), language, params)
            .await;
    }

    /// Queue the open-registration verification link.
    ///
    /// Unlike a notification this must report failure: the registration is rolled
    /// back when the link cannot be queued, so the caller has to know. The rendered
    /// body is encrypted into the outbox like every other message.
    pub async fn send_email_verification(
        &self,
        to: &str,
        user_id: i32,
        language: Option<&str>,
        verify_url: &str,
        display_name: &str,
        ip: Option<&str>,
    ) -> Result<(), AppError> {
        let settings = self.settings();
        if !settings.ready() {
            return Err(AppError::BadRequest(
                "outbound mail is not ready".to_string(),
            ));
        }
        if !settings::is_valid_address(to) {
            return Err(AppError::BadRequest(format!(
                "not a valid email address: {to}"
            )));
        }

        let now = chrono::Utc::now().timestamp();
        let params = MailParams {
            display_name: Some(display_name.to_string()),
            link: Some(verify_url.to_string()),
            ttl_days: Some(
                crate::service::auth::email_verification::EMAIL_VERIFICATION_TOKEN_TTL_SECS
                    / 86_400,
            ),
            ip: ip.map(str::to_string),
            time_ts: Some(now),
            ..Default::default()
        };
        self.queue(
            &settings,
            MailKind::EmailVerification,
            to,
            Some(user_id),
            language,
            &params,
            now,
        )
        .await?;
        self.nudge();
        Ok(())
    }

    /// Deliver everything that is due and apply retention.
    pub async fn drain_once(&self) -> Result<queue::DrainReport, AppError> {
        let settings = self.settings();
        if !settings.ready() {
            // Not an error: the drainer runs on a timer and mail may simply be off.
            return Ok(queue::DrainReport::default());
        }
        let now = chrono::Utc::now().timestamp();
        queue::drain(
            &self.repos,
            &self.cipher,
            &settings,
            &self.hello_name(),
            now,
        )
        .await
    }

    /// Report at startup how outbound mail is configured. Two failures are worth a log
    /// line every start because both are silent from outside: password reset enabled
    /// while mail is off, and mail enabled but unable to deliver. Which *source* each
    /// value came from is reported by `SettingsService::log_startup_diagnostics`.
    pub fn log_startup_diagnostics(&self) {
        let config = self.config.get();
        if config.auth.enable_registration && !config.auth.require_invitation && !self.ready() {
            tracing::warn!(
                "[auth] require_invitation is off but outbound mail is not ready: open \
                 registration stays closed (the register page answers 404) until [email] is \
                 enabled and configured at /sysadmin/settings/email/."
            );
        }
        if !config.email.enabled {
            if config.auth.enable_password_reset {
                tracing::warn!(
                    "[auth] enable_password_reset is on but [email] enabled is off: \
                     /accounts/password/reset/ renders a generic page, mints no token and \
                     sends no mail. Set [email] enabled = true and configure SMTP at \
                     /sysadmin/settings/email/, or set enable_password_reset = false."
                );
            }
            if !config.email.host.trim().is_empty() || !config.email.from_address.trim().is_empty()
            {
                tracing::info!(
                    "[email] has a host/sender configured but enabled = false; outbound mail \
                     is inert until the switch is on."
                );
            }
            return;
        }

        let missing = self.settings().missing();
        if !missing.is_empty() {
            tracing::warn!(
                "email is enabled but cannot deliver yet: {} missing. Configure it at \
                 /sysadmin/settings/email/.",
                missing.join(", ")
            );
        }
    }

    /// Put a failed message back in the queue and try it once.
    ///
    /// Refused while outbound mail is not ready — switched off, paused, or missing
    /// SMTP settings — with the row left exactly as it was. The pause switch is a
    /// delivery kill switch, so a manual retry must not bypass it; resume delivery
    /// first and then retry. A requeued row is attempted immediately under the same
    /// readiness check as any other delivery.
    pub async fn retry(&self, id: i32) -> Result<bool, AppError> {
        let settings = self.settings();
        if !settings.ready() {
            return Err(AppError::BadRequest(format!(
                "cannot retry outbound mail: {}",
                not_ready_reason(&settings)
            )));
        }
        let now = chrono::Utc::now().timestamp();
        if !self.repos.email_message.requeue(id, now).await? {
            return Ok(false);
        }
        let Some(row) = self.repos.email_message.find_by_id(id).await? else {
            return Ok(false);
        };
        queue::attempt(
            &self.repos,
            &self.cipher,
            &settings,
            &self.hello_name(),
            &row,
            now,
        )
        .await?;
        Ok(true)
    }

    async fn queue(
        &self,
        settings: &EmailSettings,
        kind: MailKind,
        to: &str,
        user_id: Option<i32>,
        language: Option<&str>,
        params: &MailParams,
        now: i64,
    ) -> Result<email_message::Model, AppError> {
        let strings = MailStrings::get(language, &self.default_language());
        let mut params = params.clone();
        if params.site_url.is_none() {
            params.site_url = Some(self.site_url().to_string());
        }
        if params.time_ts.is_none() {
            params.time_ts = Some(now);
        }

        let content = message::render(strings, kind, &params);
        let raw = message::format_message(
            settings,
            to,
            &content,
            &message::message_id_domain(&self.site_url()),
        )
        .map_err(AppError::from)?;

        queue::enqueue(
            &self.repos,
            &self.cipher,
            kind.id(),
            to,
            user_id,
            &content.subject,
            &raw,
            now,
        )
        .await
    }
}

/// Why outbound mail is not ready right now, as an actionable sentence for the
/// admin UI and the startup diagnostics.
fn not_ready_reason(settings: &EmailSettings) -> String {
    if !settings.enabled {
        return "outbound mail is switched off ([email] enabled)".to_string();
    }
    if settings.paused {
        return "delivery is paused in the email settings".to_string();
    }
    let missing = settings.missing();
    format!("the email settings are incomplete: {}", missing.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use infra::entity::email_message::Status;
    use infra::settings::RuntimeConfig;
    use migration::MigratorTrait;
    use sea_orm::Database;

    async fn mailer_with(config: Config) -> (Arc<Repositories>, Mailer) {
        let (repos, mailer, _runtime) = mailer_with_handle(config).await;
        (repos, mailer)
    }

    /// The mailer shares the configuration handle with its caller, so a test can
    /// replace the snapshot the way a settings save does.
    async fn mailer_with_handle(config: Config) -> (Arc<Repositories>, Mailer, RuntimeConfig) {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        migration::Migrator::up(&db, None).await.unwrap();
        let repos = Arc::new(Repositories::new_for_tests(Arc::new(db)));
        let cipher = Arc::new(TokenCipher::from_master_key(b"test-secret"));
        let runtime = RuntimeConfig::new(config);
        let mailer = Mailer::new(repos.clone(), cipher, runtime.clone());
        (repos, mailer, runtime)
    }

    fn ready_config() -> Config {
        let mut config = Config::default();
        config.server.site_url = "https://files.example.com".to_string();
        config.email.enabled = true;
        config.email.host = "127.0.0.1".to_string();
        config.email.port = 1;
        config.email.tls = "none".to_string();
        config.email.from_address = "nanofile@example.com".to_string();
        config.email.timeout_secs = 1;
        config.email.max_attempts = 2;
        config
    }

    #[test]
    fn kind_ids_round_trip() {
        for kind in MailKind::ALL {
            assert_eq!(MailKind::from_id(kind.id()), Some(kind));
            assert!(kind.i18n_key().starts_with("admin.email_kind_"));
        }
        assert_eq!(MailKind::from_id("digest"), None);
    }

    /// The default deployment: mail off. Nothing may reach the database.
    #[tokio::test]
    async fn with_email_disabled_nothing_is_queued() {
        let (repos, mailer) = mailer_with(Config::default()).await;
        assert!(!mailer.ready());
        assert!(!mailer.allows(MailKind::NewLogin));

        mailer
            .notify(
                MailKind::NewLogin,
                "user@example.com",
                Some(1),
                Some("en"),
                MailParams::default(),
            )
            .await;
        mailer
            .send_password_reset("user@example.com", 1, Some("en"), "https://x/y/", None)
            .await;

        assert!(
            repos
                .email_message
                .list_recent(10, None)
                .await
                .unwrap()
                .is_empty(),
            "a disabled mail subsystem must not write queue rows"
        );
        assert_eq!(mailer.drain_once().await.unwrap().attempted(), 0);
    }

    /// Disabled, enabled-but-incomplete and paused are three ways to be not ready;
    /// each keeps the reset flow closed.
    #[tokio::test]
    async fn readiness_needs_the_switch_and_complete_settings() {
        let mut config = Config::default();
        config.email.enabled = false;
        config.email.host = "smtp.example.com".to_string();
        config.email.from_address = "nanofile@example.com".to_string();
        let (_repos, mailer) = mailer_with(config).await;
        assert!(!mailer.ready(), "the master switch still decides");

        let (_repos, mailer) = mailer_with(ready_config()).await;
        assert!(mailer.ready());

        let mut paused = ready_config();
        paused.email.paused = true;
        let (_repos, mailer) = mailer_with(paused).await;
        assert!(!mailer.ready(), "paused stops delivery");
    }

    /// A settings save replaces the configuration snapshot and the very next delivery
    /// must read it.
    #[tokio::test]
    async fn a_settings_change_is_visible_to_the_next_delivery() {
        let (_repos, mailer, runtime) = mailer_with_handle(ready_config()).await;
        assert_eq!(mailer.settings().from_name, "");

        let mut next = ready_config();
        next.email.from_name = "Mail Bot".to_string();
        next.email.host = "smtp.example.com".to_string();
        next.email.port = 2525;
        runtime.replace(next);

        let settings = mailer.settings();
        assert_eq!(settings.host, "smtp.example.com");
        assert_eq!(settings.port, 2525);
        assert_eq!(settings.from_name, "Mail Bot");
        assert!(settings.enabled);
    }

    #[tokio::test]
    async fn the_test_message_reports_why_it_could_not_be_sent() {
        let (_repos, mailer) = mailer_with(Config::default()).await;
        let error = mailer
            .send_test("admin@example.com", Some("en"))
            .await
            .expect_err("disabled mail cannot send a test");
        assert!(error.to_string().contains("switched off"));

        let (repos, mailer) = mailer_with(ready_config()).await;
        let error = mailer
            .send_test("not-an-address", Some("en"))
            .await
            .expect_err("an invalid recipient is refused before queueing");
        assert!(error.to_string().contains("valid email address"));
        assert!(
            repos
                .email_message
                .list_recent(10, None)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// A paused subsystem refuses the admin probe before it writes a queue row.
    #[tokio::test]
    async fn a_paused_test_message_is_refused_without_queueing() {
        let mut config = ready_config();
        config.email.paused = true;
        let (repos, mailer) = mailer_with(config).await;
        let error = mailer
            .send_test("admin@example.com", Some("en"))
            .await
            .expect_err("paused mail cannot send a test");
        assert!(error.to_string().contains("paused"), "{error}");
        assert!(
            repos
                .email_message
                .list_recent(10, None)
                .await
                .unwrap()
                .is_empty(),
            "a refused test message leaves no queue row"
        );
    }

    /// AUD-OPS-02: a manual retry from the outbox is a delivery action and must obey the same
    /// readiness gate as new mail. Paused, switched off and incomplete settings each refuse the
    /// retry with an actionable reason and leave the failed row untouched; once delivery is
    /// ready again the same retry requeues and attempts the row.
    #[tokio::test]
    async fn retry_is_refused_while_mail_is_paused_disabled_or_incomplete() {
        let mut config = ready_config();
        config.email.max_attempts = 1;
        let (repos, mailer, runtime) = mailer_with_handle(config).await;

        // Port 1 refuses the connection: the probe fails on its first attempt and, with a
        // single allowed attempt, is a terminal failed row with its body retained.
        let error = mailer
            .send_test("admin@example.com", Some("en"))
            .await
            .expect_err("nothing listens on port 1");
        assert!(!error.to_string().is_empty());
        let row = repos
            .email_message
            .list_recent(10, None)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(row.status, Status::Failed.id());
        assert_eq!(row.attempts, 1);
        assert!(row.body_enc.is_some());

        // Paused: refused, row untouched.
        let mut paused = ready_config();
        paused.email.max_attempts = 1;
        paused.email.paused = true;
        runtime.replace(paused);
        let error = mailer
            .retry(row.id)
            .await
            .expect_err("paused delivery must refuse a manual retry");
        assert!(error.to_string().contains("paused"), "{error}");
        let after = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, Status::Failed.id());
        assert_eq!(after.attempts, 1);
        assert!(after.body_enc.is_some());
        assert!(after.last_error.is_some());

        // Switched off with complete SMTP settings: the pause switch is not the only gate.
        let mut disabled = ready_config();
        disabled.email.max_attempts = 1;
        disabled.email.enabled = false;
        runtime.replace(disabled);
        let error = mailer
            .retry(row.id)
            .await
            .expect_err("disabled delivery must refuse a manual retry");
        assert!(error.to_string().contains("switched off"), "{error}");
        let after = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, Status::Failed.id());
        assert_eq!(after.attempts, 1);

        // Missing settings: also a refusal rather than an attempted connection.
        let mut incomplete = ready_config();
        incomplete.email.max_attempts = 1;
        incomplete.email.host.clear();
        runtime.replace(incomplete);
        let error = mailer
            .retry(row.id)
            .await
            .expect_err("incomplete delivery must refuse a manual retry");
        assert!(error.to_string().contains("incomplete"), "{error}");
        let after = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, Status::Failed.id());
        assert_eq!(after.attempts, 1);

        // Resume delivery: the same retry requeues and attempts the row again.
        let mut resumed = ready_config();
        resumed.email.max_attempts = 1;
        runtime.replace(resumed);
        assert!(
            mailer
                .retry(row.id)
                .await
                .expect("a ready subsystem accepts the retry"),
            "a failed row is requeued and attempted once delivery is ready"
        );
        let after = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            after.attempts, 2,
            "the resumed retry was actually attempted"
        );
        assert_eq!(after.status, Status::Failed.id());
    }

    /// AUD-OPS-03: pausing stops every entry point — notifications, password reset,
    /// registration verification, the test message and the drainer — without touching
    /// rows already in the outbox. Resuming delivers what was left pending.
    #[tokio::test]
    async fn paused_mail_queues_nothing_but_keeps_pending_rows_for_resume() {
        let (repos, mailer, runtime) = mailer_with_handle(ready_config()).await;

        // One pending row queued before the pause, with no worker running in this test.
        mailer
            .notify(
                MailKind::NewLogin,
                "user@example.com",
                Some(1),
                Some("en"),
                MailParams::default(),
            )
            .await;
        let pending = repos.email_message.list_recent(10, None).await.unwrap();
        assert_eq!(pending.len(), 1);
        let pending_id = pending[0].id;

        let mut paused = ready_config();
        paused.email.paused = true;
        runtime.replace(paused);
        assert!(!mailer.ready());

        // None of the mail entry points mints, queues or sends anything.
        mailer
            .notify(
                MailKind::NewLogin,
                "user@example.com",
                Some(1),
                Some("en"),
                MailParams::default(),
            )
            .await;
        mailer
            .send_password_reset("user@example.com", 1, Some("en"), "https://x/y/", None)
            .await;
        let error = mailer
            .send_email_verification(
                "user@example.com",
                1,
                Some("en"),
                "https://x/y/",
                "Ada",
                None,
            )
            .await
            .expect_err("a paused server must not mint or queue a verification link");
        assert!(error.to_string().contains("not ready"), "{error}");
        let error = mailer
            .send_test("admin@example.com", Some("en"))
            .await
            .expect_err("a paused server must refuse the test message");
        assert!(error.to_string().contains("paused"), "{error}");
        assert_eq!(mailer.drain_once().await.unwrap().attempted(), 0);

        let rows = repos.email_message.list_recent(10, None).await.unwrap();
        assert_eq!(rows.len(), 1, "pausing must not queue another message");
        assert_eq!(rows[0].id, pending_id);
        assert_eq!(rows[0].status, Status::Pending.id());
        assert_eq!(rows[0].attempts, 0, "the paused drainer must not claim it");
        assert!(rows[0].body_enc.is_some());

        // Resume: the pending row is still there and the drainer now attempts it.
        let mut resumed = ready_config();
        resumed.email.max_attempts = 1;
        runtime.replace(resumed);
        let report = mailer.drain_once().await.unwrap();
        assert_eq!(report.attempted(), 1, "the kept row is delivered on resume");
        let after = repos
            .email_message
            .find_by_id(pending_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.attempts, 1, "resuming claims the pending row");
    }

    /// AUD-OPS-04: when the test message fails on its first attempt the page's error
    /// and the outbox row agree — the row is terminal `failed` immediately even when
    /// notifications are configured with a larger retry budget, and no worker retries
    /// it later. The administrator can still requeue it by hand.
    #[tokio::test]
    async fn a_test_message_fails_terminally_on_its_first_attempt() {
        let mut config = ready_config();
        config.email.max_attempts = 3;
        let (repos, mailer) = mailer_with(config).await;

        let error = mailer
            .send_test("admin@example.com", Some("en"))
            .await
            .expect_err("nothing listens on port 1");
        assert!(
            error.to_string().contains("not retried automatically"),
            "the error must say the first failure is final: {error}"
        );

        let rows = repos.email_message.list_recent(10, None).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, Status::Failed.id());
        assert_eq!(rows[0].attempts, 1);
        assert_eq!(rows[0].next_attempt_at, 0, "no retry is scheduled");
        assert!(
            rows[0].body_enc.is_some(),
            "a manual retry can still send it"
        );

        // The background drainer does not pick the terminal test row up again.
        let report = mailer.drain_once().await.unwrap();
        assert_eq!(report.attempted(), 0);
        let after = repos
            .email_message
            .find_by_id(rows[0].id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.attempts, 1);
        assert_eq!(after.status, Status::Failed.id());
    }

    /// Queueing a message wakes the outbox worker, so a notification is delivered
    /// when it is queued, not at the next tick.
    #[tokio::test]
    async fn queueing_a_message_wakes_the_outbox_worker() {
        let (_repos, mailer) = mailer_with(ready_config()).await;
        let mailer = Arc::new(mailer);

        mailer
            .notify(
                MailKind::NewLogin,
                "user@example.com",
                Some(1),
                Some("en"),
                MailParams::default(),
            )
            .await;

        tokio::time::timeout(std::time::Duration::from_secs(1), mailer.wait_for_nudge())
            .await
            .expect("queueing a message wakes the worker");
    }

    /// A nudge that arrives while nobody is waiting is remembered.
    #[tokio::test]
    async fn a_nudge_is_not_lost_while_the_worker_is_busy() {
        let (_repos, mailer) = mailer_with(ready_config()).await;
        mailer.nudge();
        tokio::time::timeout(std::time::Duration::from_secs(1), mailer.wait_for_nudge())
            .await
            .expect("a nudge taken before the wait still wakes it");
    }

    #[tokio::test]
    async fn notifications_can_be_switched_off_individually() {
        let mut config = ready_config();
        config.email.notify_new_login = false;
        config.email.notify_new_device = false;
        let (repos, mailer) = mailer_with(config).await;

        mailer
            .notify(
                MailKind::NewLogin,
                "user@example.com",
                Some(1),
                Some("en"),
                MailParams::default(),
            )
            .await;
        mailer
            .notify(
                MailKind::NewDevice,
                "user@example.com",
                Some(1),
                Some("en"),
                MailParams::default(),
            )
            .await;
        assert!(
            repos
                .email_message
                .list_recent(10, None)
                .await
                .unwrap()
                .is_empty(),
            "switched-off kinds are not queued at all"
        );
    }

    /// A queued notification that cannot be delivered lands in the table as a failed
    /// row with the reason, its body still encrypted.
    #[tokio::test]
    async fn an_undeliverable_notification_leaves_an_auditable_row() {
        let (repos, mailer) = mailer_with(ready_config()).await;

        // Port 1 has nothing listening, and the settings allow two attempts.
        let row = mailer
            .queue(
                &mailer.settings(),
                MailKind::NewLogin,
                "user@example.com",
                Some(1),
                Some("en"),
                &MailParams {
                    display_name: Some("Ada".to_string()),
                    browser: Some("Firefox on Linux".to_string()),
                    ip: Some("203.0.113.7".to_string()),
                    ..Default::default()
                },
                chrono::Utc::now().timestamp(),
            )
            .await
            .unwrap();

        // Two drains with an explicit clock: the first retries with a backoff, the
        // second is the last attempt allowed.
        let settings = mailer.settings();
        let cipher = TokenCipher::from_master_key(b"test-secret");
        let start = chrono::Utc::now().timestamp();
        queue::drain(&repos, &cipher, &settings, &mailer.hello_name(), start)
            .await
            .unwrap();
        let after_first = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after_first.status, Status::Pending.id());
        assert!(after_first.next_attempt_at > start);

        queue::drain(
            &repos,
            &cipher,
            &settings,
            &mailer.hello_name(),
            after_first.next_attempt_at,
        )
        .await
        .unwrap();

        let after = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, Status::Failed.id());
        assert_eq!(after.attempts, 2);
        assert!(after.last_error.is_some(), "the failure reason is recorded");
        assert!(after.subject.contains("sign-in"));
        assert!(after.body_enc.is_some(), "a retryable row keeps its body");

        // Retention still sees the body as ciphertext, never the link.
        assert!(!after.body_enc.as_deref().unwrap().contains("http"));
    }
}
