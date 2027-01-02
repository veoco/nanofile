// Windows tray builds are GUI-subsystem binaries: no console window is ever shown,
// so logs go to a file instead (see logging.rs).
#![cfg_attr(
    all(target_os = "windows", feature = "tray"),
    windows_subsystem = "windows"
)]

use clap::Parser;
use rand::Rng;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
    Set,
};
use sea_orm_migration::MigratorTrait;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::oneshot;

use infra::config::{Config, EnvKeys};
use infra::db::establish_connection;
use server::AppState;

mod console;
mod logging;

#[cfg(feature = "tray")]
mod tray;

/// Auto-start registrations (login entry, Windows service) the tray menu drives,
/// compiled everywhere so its helpers stay testable but reachable only on Windows.
mod startup;

/// Nanofile — a Seafile-compatible sync server
#[derive(Parser)]
#[command(name = "nanofile", version, about)]
struct Cli {
    /// Path to config.toml (overrides NANOFILE_CONFIG and the default).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Start a server even when this installation's Windows service is registered.
    /// Diagnostics only: a session server can keep the service from binding.
    #[arg(long, hide = true, global = true)]
    allow_session_server: bool,
    /// Where an elevated service helper writes its failure reason for the tray.
    #[cfg(target_os = "windows")]
    #[arg(long, hide = true, global = true)]
    error_file: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Parser)]
enum Command {
    /// Start the HTTP server (default)
    Server,
    /// Create a new user account (admin by default, use --regular for non-admin)
    Adduser {
        /// Email address (also used as login name)
        #[arg(long)]
        email: Option<String>,
        /// Password. Visible in shell history and in `ps` output, so prefer the
        /// interactive prompt, --password-stdin or --password-file.
        #[arg(long)]
        password: Option<String>,
        /// Read the password from the first line of standard input
        #[arg(
            long,
            default_value_t = false,
            conflicts_with_all = ["password", "password_file"]
        )]
        password_stdin: bool,
        /// Read the password from this file (whitespace trimmed, like
        /// NANOFILE_ADMIN_INIT_PASSWORD_FILE)
        #[arg(
            long,
            value_name = "PATH",
            conflicts_with_all = ["password", "password_stdin"]
        )]
        password_file: Option<PathBuf>,
        /// Create a regular (non-admin) user
        #[arg(long, default_value_t = false)]
        regular: bool,
        /// Bypass the configured password policy (auth.password_min_length /
        /// auth.require_strong_password) for this account. Not recommended: a weak
        /// administrator password is a security risk.
        #[arg(long, default_value_t = false)]
        ignore_password_policy: bool,
    },
    /// Migrate the legacy flat block layout (`blocks/<2hex>/<id>`) to the
    /// per-library layout (automatic at startup; `--dry-run` pre-flights the copy).
    MigrateBlocks {
        /// Only report what would be copied; touch nothing.
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
    /// Convert pre-encryption plaintext blocks to versioned at-rest ciphertext.
    /// The server does this in the background in `lazy` mode; run it with the
    /// server stopped to finish the conversion, or to record the completion
    /// marker for a store that has always run in `on` mode.
    ConvertBlocks {
        /// Report whether the conversion has completed and change nothing.
        /// Exits non-zero when it has not.
        #[arg(long, default_value_t = false)]
        status: bool,
    },
    /// Remove block storage that no library references any more: unreachable
    /// blocks, and the whole prefix of a library that no longer exists.
    /// `--dry-run` reports what it would remove.
    Gc {
        /// Report what would be removed; touch nothing.
        #[arg(long, default_value_t = false)]
        dry_run: bool,
        /// Override `[gc] mode` for this run. `audit` lists every library's blocks
        /// and also finds what a crashed upload left behind; `incremental` deletes
        /// only what pruning history just orphaned, with no listing.
        #[arg(long, value_name = "audit|incremental")]
        mode: Option<String>,
    },
    /// Verify stored blocks against their content-addressed ids and file objects
    /// against the sizes they declare. Read-only unless `--repair` is given.
    VerifyBlocks {
        /// Report only (the default); rejects `--repair`.
        #[arg(long, default_value_t = false, conflicts_with = "repair")]
        dry_run: bool,
        /// Quarantine blocks whose bytes do not hash to their id, so a client
        /// holding a good copy re-uploads them. Bytes are never deleted.
        #[arg(long, default_value_t = false)]
        repair: bool,
        /// Restrict the check to one library.
        #[arg(long, value_name = "REPO_ID")]
        repo: Option<String>,
        /// Machine-readable report on stdout.
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Verify that every directory object reachable from a library's HEAD is
    /// stored in seafile's canonical (descending by name) order, which makes its
    /// `fs_id` reproducible by an official client. Read-only unless `--repair`.
    VerifyDirOrder {
        /// Report only (the default); rejects `--repair`.
        #[arg(long, default_value_t = false, conflicts_with = "repair")]
        dry_run: bool,
        /// Append one normalizing commit per affected library; history is not
        /// rewritten and no object is deleted, so clients see an ordinary update.
        #[arg(long, default_value_t = false)]
        repair: bool,
        /// Restrict the check to one library.
        #[arg(long, value_name = "REPO_ID")]
        repo: Option<String>,
        /// Machine-readable report on stdout.
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Windows service control. `run` is what the registered service's binary
    /// path calls; `install`/`uninstall` need administrator rights.
    #[cfg(target_os = "windows")]
    Service {
        #[command(subcommand)]
        action: startup::service::ServiceAction,
    },
    /// Run one confined job (`sandbox::worker`).
    ///
    /// Spawned for sandbox-backed work (document extraction, image decode, EXIF
    /// and ffmpeg thumbnails) so the parser runs under the address-space, CPU and
    /// timeout limits and the platform confinement. Hidden: it reads one request
    /// from stdin, and `--selftest` reports what the sandbox could establish.
    #[command(hide = true)]
    ExtractWorker {
        /// The parent wrapped this process in the platform runner (macOS
        /// `sandbox-exec`): files, network and process creation are not its to confine.
        #[arg(long, default_value_t = false)]
        seatbelt: bool,
        /// Report the confinement this host can give, then exit.
        #[arg(long, default_value_t = false)]
        selftest: bool,
        /// Run the probe a serving process runs at startup, print what it found,
        /// and exit non-zero when the worker is unavailable.
        #[arg(long, default_value_t = false)]
        probe: bool,
        /// Which pipeline this child confines itself for.
        #[arg(
            long,
            value_name = "documents|images|media|faces|ocr",
            default_value = "documents"
        )]
        profile: String,
        /// `sandbox.enabled` is false: refuse before reading a request.
        #[arg(long, default_value_t = false)]
        sandbox_off: bool,
        /// The configured media helper the media profile may execute.
        #[arg(long, value_name = "PATH")]
        ffmpeg: Option<String>,
        /// The one scratch source the media profile may read.
        #[arg(long, value_name = "PATH")]
        src: Option<String>,
        /// A file the parent created that no profile grants; reading it must be
        /// refused for the files layer to count. Startup probe only, never a request.
        #[arg(long, value_name = "PATH")]
        probe_path: Option<String>,
    },
}

/// Commands sent from the tray menu (and, on Windows, the service control
/// handler). Defined unconditionally so `run_server` keeps a stable signature.
#[allow(dead_code)]
enum TrayCommand {
    Quit,
}

/// A tokio channel, not std: the run loop restarts in place and must keep waiting on
/// the same receiver (`recv(&mut self)`); senders are off-runtime threads, so an
/// unbounded send never blocks them.
type TrayCmdReceiver = tokio::sync::mpsc::UnboundedReceiver<TrayCommand>;

/// Whether a configured secret has adequate length/entropy. A 64-character value
/// is raw hex (matching `decode_master_key`); anything else needs 32+ raw bytes.
fn secret_is_strong(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    if s.len() == 64 {
        return s.chars().all(|c| c.is_ascii_hexdigit());
    }
    s.len() >= 32
}

/// Whether a secret that passed [`secret_is_strong`] still looks like a placeholder
/// or a single repeated character. Every key in the system (sessions, CSRF,
/// sync-token encryption, at-rest blocks, notification JWTs) derives from it, so warn
/// rather than refuse: refusing would break an existing deployment on upgrade.
fn secret_looks_low_entropy(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return true;
    };
    if chars.all(|c| c == first) {
        return true;
    }
    let lowered = s.to_ascii_lowercase();
    ["changeme", "secret", "password", "example", "nanofile"]
        .iter()
        .any(|placeholder| lowered.contains(placeholder))
}

/// Whether an explicitly configured notification signing key is too weak. Empty or
/// the legacy placeholder is not: it is replaced by a 256-bit key derived from
/// `server.secret_key`.
fn notification_key_is_weak(key: &str) -> bool {
    !key.is_empty() && key != "nanofile-notification-secret" && !secret_is_strong(key)
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // The elevated service helper suppresses its own dialog when the tray gave it
    // a file to write the reason to; the tray then shows one localized dialog.
    #[cfg(target_os = "windows")]
    if let Some(path) = &cli.error_file {
        startup::service::set_error_file(path.clone());
    }

    let command = cli.command.unwrap_or(Command::Server);

    // The extraction worker runs first: a child process with no state that must not
    // need a config file, a database or a log target. Confining itself is its first
    // act (`worker::run`).
    if let Command::ExtractWorker {
        seatbelt,
        selftest,
        probe,
        profile,
        sandbox_off,
        ffmpeg,
        src,
        probe_path,
    } = &command
    {
        let profile =
            server::sandbox::Profile::parse(profile).unwrap_or(server::sandbox::Profile::Documents);
        // The requirement the child judges itself by: the master switch, and nothing
        // else. The resource bound is read from its own report, so parent and child
        // apply the same rule.
        let requirement = server::sandbox::Requirement::new(!sandbox_off);
        // What the media profile may reach: these paths come from the parent on the
        // command line because the rules they become must be installed before the
        // request is read.
        let grants = server::sandbox::Grants {
            helper: ffmpeg.as_deref().map(std::path::Path::new),
            source: src.as_deref().map(std::path::Path::new),
        };
        // `--probe` runs the parent's half of the startup check and applies the
        // requirement to the report it gets back, so the pair must be known here; the
        // server takes the same path through `lib.rs`.
        server::sandbox::worker::configure_requirement(requirement);
        if let Some(helper) = &grants.helper {
            server::sandbox::worker::configure_helper(helper.to_path_buf());
        }
        if *probe {
            return server::sandbox::worker::probe_report(profile);
        }
        let job = if *selftest {
            server::sandbox::worker::Job::Selftest
        } else {
            server::sandbox::worker::Job::Extract
        };
        let external = server::sandbox::worker::External { runner: *seatbelt };
        return server::sandbox::worker::run(
            job,
            external,
            profile,
            requirement,
            grants,
            probe_path.as_deref().map(std::path::Path::new),
        );
    }
    // A service is the server without a desktop: no console, no session dialog, and
    // never a tray icon. Everything else is the ordinary headless server.
    #[cfg(target_os = "windows")]
    let service_run = matches!(
        command,
        Command::Service {
            action: startup::service::ServiceAction::Run
        }
    );
    #[cfg(not(target_os = "windows"))]
    let service_run = false;
    let serving = matches!(command, Command::Server) || service_run;

    // A `service install|uninstall|start|stop` helper shows its own dialogs; the
    // tray must not add a second one when the helper fails before its command arm
    // (for example, on a config file that disappeared between the check and the
    // elevated start).
    #[cfg(target_os = "windows")]
    let service_helper = matches!(
        &command,
        Command::Service { action } if !matches!(action, startup::service::ServiceAction::Run)
    );

    // A config file named on the command line or by `NANOFILE_CONFIG` has to exist:
    // auto-start entries and service registrations record these paths, and falling back
    // to defaults would quietly start a *second* instance against the default database
    // and port instead of reporting the broken reference. Failing here is before the
    // subscriber exists, so the reason is delivered by hand: a log file, and a dialog
    // only when there is a desktop.
    let (loaded, resolved_config) = match Config::load_for_start_with_path(cli.config.as_deref()) {
        Ok(loaded) => loaded,
        Err(e) => {
            // Only a tray-launched helper (which carries the error file) suppresses
            // the dialog here; a manual start keeps it.
            #[cfg(target_os = "windows")]
            let helper_has_error_file = service_helper && cli.error_file.is_some();
            #[cfg(not(target_os = "windows"))]
            let helper_has_error_file = false;
            let show_dialog = !service_run && !helper_has_error_file;
            logging::report_startup_failure(&e, show_dialog);
            // The helper writes the reason where the tray reads it; the tray then
            // shows the single localized dialog.
            #[cfg(target_os = "windows")]
            if service_helper {
                startup::service::write_startup_error(&e);
                std::process::exit(startup::service::EXIT_REPORTED);
            }
            return Err(e);
        }
    };
    let mut config = loaded.config;
    let mut env_keys = loaded.env_keys;

    // The path this start resolved: what an auto-start entry records, what log
    // persistence writes, and where a first-run setup writes. One source of truth.
    let config_path: PathBuf = resolved_config.path.clone();

    // Panics must reach the log file even in GUI-subsystem Windows builds, so hook first.
    logging::install_panic_hook();

    // Every `service …` action runs without a console in a GUI-subsystem build, and its
    // user-visible failure channel is a message box; the log file keeps the record.
    #[cfg(target_os = "windows")]
    let service_command = matches!(command, Command::Service { .. });
    #[cfg(not(target_os = "windows"))]
    let service_command = false;

    #[cfg(feature = "tray")]
    let (tray_mode, headless_reason) = match command {
        Command::Server => match tray::run_mode(&config) {
            tray::RunMode::Tray => (true, None),
            tray::RunMode::Headless(reason) => (false, Some(reason)),
        },
        _ => (false, None),
    };
    #[cfg(not(feature = "tray"))]
    let (tray_mode, headless_reason): (bool, Option<&'static str>) = (false, None);

    // CLI subcommands may be interactive and GUI-subsystem builds have no console, so
    // reattach before any output. A serving process and the elevated helper have no
    // parent console for `AttachConsole` to find.
    if !serving {
        console::attach_parent_console();
    }

    logging::init(
        &config,
        if serving || service_command {
            logging::Kind::Server
        } else {
            logging::Kind::Cli
        },
        // A service, its installer and a tray build have no console: all want the log.
        tray_mode || service_run || service_command,
        &config_path,
    );
    if let Some(reason) = headless_reason {
        tracing::info!("{reason}");
    }

    // A serving start with no configuration file and nothing handed to it by the
    // environment is an installation nobody has set up yet, not a deployment to report
    // an error about: it serves the setup page, writes the collected secret and state
    // paths to the per-user configuration file, and hands the listener over so the
    // server starts on the socket the page was served on. Deliberately before the
    // relative-path resolution and secret checks below.
    let mut setup_listener: Option<server::restart::BoundListener> = None;
    if matches!(command, Command::Server)
        && !service_run
        && infra::config::needs_first_run_setup(&resolved_config)
    {
        tracing::info!(
            config = %config_path.display(),
            "no configuration file and no NANOFILE_* environment variable: starting the \
             first-run setup"
        );
        let defaults = server::setup::SetupDefaults::detect(&config);
        let rt = tokio::runtime::Runtime::new()?;
        match rt.block_on(server::setup::run(config_path.clone(), config, defaults))? {
            server::setup::SetupOutcome::Completed { listener, .. } => {
                setup_listener = listener;
                // Everything below reads the configuration the page just wrote.
                let (reloaded, _) = Config::load_for_start_with_path(Some(&config_path))?;
                config = reloaded.config;
                env_keys = reloaded.env_keys;
            }
            server::setup::SetupOutcome::Aborted => return Ok(()),
            server::setup::SetupOutcome::Expired => {
                // A GUI-subsystem build has no console, so the log file and this box are
                // the only routes to a person; a server has nobody to dismiss a box.
                logging::show_message_box(
                    "Nanofile",
                    "Nanofile could not be set up: the configuration page was not completed in \
                     time. Start Nanofile again to get a new setup page, and see nanofile.log \
                     for the address it was served on.",
                );
                anyhow::bail!(
                    "first-run setup was not completed; start the program again to retry"
                );
            }
        }
    }

    // State paths default to relative, and a login-started instance's working directory
    // has nothing to do with the installation (a Windows `Run` value cannot carry a start
    // directory), so `data/nanofile.db` would land wherever the process happened to start.
    let state_base = infra::config::state_path_base();
    let resolutions = config.resolve_state_paths(&state_base);
    let rewritten: Vec<&str> = resolutions
        .iter()
        .filter(|resolution| resolution.rewritten)
        .map(|resolution| resolution.field)
        .collect();
    if !rewritten.is_empty() {
        tracing::info!(
            base = %state_base.display(),
            fields = ?rewritten,
            "relative state paths resolved against the installation directory"
        );
    }
    let kept: Vec<&str> = resolutions
        .iter()
        .filter(|resolution| !resolution.rewritten)
        .map(|resolution| resolution.field)
        .collect();
    if !kept.is_empty() {
        tracing::info!(
            cwd = %std::env::current_dir().unwrap_or_default().display(),
            fields = ?kept,
            "relative state paths already present in the working directory kept as configured"
        );
    }

    // Release builds require an explicit, high-entropy secret: the storage master key,
    // the CSRF/notification JWT keys and the sync-token encryption key are all derived
    // from it, so an ephemeral secret makes encrypted data unreadable after a restart
    // and rotates sessions. Debug builds keep the zero-config behaviour; only
    // `nanofile server` needs it, so CLI subcommands are not blocked.
    let is_dev = cfg!(debug_assertions);
    let allow_ephemeral = std::env::var("NANOFILE_SERVER_ALLOW_EPHEMERAL_SECRET_KEY")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let needs_secret = matches!(command, Command::Server) || service_run;

    if !secret_is_strong(&config.server.secret_key) {
        if is_dev || allow_ephemeral || !needs_secret {
            // An ephemeral key is regenerated on every start, which invalidates every key
            // derived from it. With at-rest block encryption that is irreversible data
            // loss; refuse rather than start a deployment that destroys its own data.
            if needs_secret
                && config.storage.block_encryption_mode()
                    != infra::storage::encrypting_block_store::BlockEncryptionMode::Off
            {
                anyhow::bail!(
                    "storage encryption is enabled but the server secret key is not set: an \
                     ephemeral key would be regenerated on every start, making every stored \
                     block permanently unreadable. Set NANOFILE_SERVER_SECRET_KEY (or \
                     [server] secret_key) to a strong, persisted value."
                );
            }
            if config.server.secret_key.is_empty() {
                let mut key = [0u8; 32];
                rand::rng().fill_bytes(&mut key);
                config.server.secret_key = hex::encode(key);
            }
            tracing::warn!(
                "Server secret key is not explicitly configured with a strong value; \
                 set NANOFILE_SERVER_SECRET_KEY (or [server] secret_key) to persist it."
            );
        } else {
            anyhow::bail!(
                "NANOFILE_SERVER_SECRET_KEY / [server] secret_key must be set to a \
                 high-entropy value of at least 32 bytes (64 hex chars is recommended) \
                 in release builds; generate one with `openssl rand -hex 32`. \
                 Set NANOFILE_SERVER_ALLOW_EPHEMERAL_SECRET_KEY=1 to override for \
                 local/CI use."
            );
        }
    }

    if secret_is_strong(&config.server.secret_key)
        && secret_looks_low_entropy(&config.server.secret_key)
        && needs_secret
        && !is_dev
        && !allow_ephemeral
    {
        anyhow::bail!(
            "server secret_key passes the length check but looks like a placeholder or a \
             repeated character. Every session, CSRF, sync-token and at-rest key is derived \
             from it; generate one with `openssl rand -hex 32`."
        );
    }
    if secret_is_strong(&config.server.secret_key)
        && secret_looks_low_entropy(&config.server.secret_key)
    {
        tracing::warn!(
            "server secret_key passes the length/format check but looks low-entropy              (repeated characters or a placeholder). Every session, CSRF, sync-token \
             and at-rest key is derived from it; generate one with `openssl rand -hex 32`."
        );
    }

    if let Some(key) = &config.storage.encryption_key
        && !secret_is_strong(key)
    {
        if is_dev || allow_ephemeral || !needs_secret {
            tracing::warn!(
                "NANOFILE_STORAGE_ENCRYPTION_KEY is shorter than 32 bytes; \
                 use `openssl rand -hex 32` for adequate strength."
            );
        } else {
            anyhow::bail!(
                "NANOFILE_STORAGE_ENCRYPTION_KEY(_FILE) must be at least 32 bytes \
                 of high entropy (64 hex chars); generate one with `openssl rand -hex 32`."
            );
        }
    }

    // The encrypted-library version and password-hash algorithm are echoed to every client
    // and taken verbatim as the `enc_version` / KDF, so a bad value breaks all creation.
    if let Err(message) = config.server.validate_encrypted_library() {
        anyhow::bail!("{message}");
    }
    // `api_token_ttl_days = 0` is no longer a "never expire" mode: it used to be
    // read differently by API login and by the handoff paths. Reject it in every
    // command so a legacy config fails loudly instead of minting permanent
    // bearer tokens.
    if config.auth.api_token_ttl_days == 0 {
        anyhow::bail!(
            "auth.api_token_ttl_days must be at least 1 day; 0 (never expire) is no longer \
             supported. Set a positive lifetime (for example 180) in the config file, \
             NANOFILE_AUTH_API_TOKEN_TTL_DAYS, or the security settings."
        );
    }

    if config.notification.private_key.is_empty()
        || config.notification.private_key == "nanofile-notification-secret"
    {
        // Upgrade compatibility: the v0.1.0 config template wrote the placeholder;
        // see docs/dev/upgrade-compatibility.md.
        use sha2::Digest;
        let mut hasher = sha2::Sha256::new();
        hasher.update(b"notify-v1:");
        hasher.update(config.server.secret_key.as_bytes());
        config.notification.private_key = hex::encode(hasher.finalize());
    }

    // An explicitly configured notification signing key must also be strong: guessing
    // it lets an attacker mint subscription JWTs for any repository (and event JWTs,
    // when `accept_legacy_event_tokens` is on).
    if notification_key_is_weak(&config.notification.private_key) {
        if is_dev || allow_ephemeral || !needs_secret {
            tracing::warn!(
                "[notification] private_key is shorter than 32 bytes; use \
                 `openssl rand -hex 32`, or leave it empty to derive one from \
                 the server secret key."
            );
        } else {
            anyhow::bail!(
                "[notification] private_key / NANOFILE_NOTIFICATION_PRIVATE_KEY must \
                 be at least 32 bytes of high entropy (64 hex chars is recommended); \
                 generate one with `openssl rand -hex 32`, or leave it empty to \
                 derive it from the server secret key."
            );
        }
    }

    // `Config::validate` is advisory at startup, so enforce this one here: an
    // unparsable mode used to read as `Off`, silently writing plaintext blocks
    // (or making previously encrypted blocks unreadable) after a config typo.
    if let Err(e) = config.storage.validate_block_encryption_mode() {
        anyhow::bail!("{e}");
    }
    // Same reason for the flush policy: an unparsable value reads as `always`, so a
    // typo would not weaken durability, but it would also not do what it says.
    if let Err(e) = config.storage.validate_block_flush() {
        anyhow::bail!("{e}");
    }
    // A converted store cannot be read in `off` mode: the encrypting wrapper is
    // absent there, so the stored ciphertext would be served as file bytes.
    if let Err(e) =
        server::fs::core::block_encryption_convert::BlockEncryptionConverter::validate_startup_mode(
            &config,
        )
    {
        anyhow::bail!("{e}");
    }

    let enc_mode = config.storage.block_encryption_mode();
    if enc_mode != infra::storage::encrypting_block_store::BlockEncryptionMode::Off
        && config.storage.encryption_key.is_none()
    {
        use sha2::Digest;
        let mut hasher = sha2::Sha256::new();
        hasher.update(b"storage-encrypt-v1:");
        hasher.update(config.server.secret_key.as_bytes());
        config.storage.encryption_key = Some(hex::encode(hasher.finalize()));
        tracing::info!(
            "Storage encryption key auto-derived from server secret key. \
             Set NANOFILE_STORAGE_ENCRYPTION_KEY(_FILE) to use a dedicated key."
        );
    }

    // A `server` start must not race this installation's Windows service: the
    // service owns the address, and a session server would keep it from binding at
    // the next boot. The role is decided once here, for the tray and the headless
    // path alike.
    let role = if matches!(&command, Command::Server) {
        let probed_config = startup::absolute_path(&config_path);
        let service = startup::role::service(&probed_config);
        let busy = tray_mode && setup_listener.is_none() && startup::role::port_busy(&config);
        let role = startup::role::decide(tray_mode, &service, busy, cli.allow_session_server);
        tracing::info!(role = role.as_str(), "startup role");
        role
    } else {
        startup::role::Role::ServeHeadless
    };

    match command {
        Command::Server => {
            if role == startup::role::Role::Refuse {
                // A headless start cannot show a tray, so a login entry that names
                // this executable would only start a process that refuses on every
                // login. Remove our own entry; another installation's is left alone.
                #[cfg(all(target_os = "windows", feature = "tray"))]
                if !config.server.tray {
                    use startup::login::{LoginEntry as _, PlatformLogin};
                    if let Ok(exe) = std::env::current_exe() {
                        let login = PlatformLogin::new(exe, config_path.clone());
                        match login.retire_ours() {
                            Ok(true) => tracing::info!(
                                "removed the login tray entry: the tray is disabled in this \
                                 configuration"
                            ),
                            Ok(false) => {}
                            Err(e) => {
                                tracing::warn!("could not remove the login tray entry: {e:#}");
                            }
                        }
                    }
                }
                #[cfg(all(target_os = "windows", feature = "tray"))]
                let (title, message) = {
                    let t = tray::language(&config);
                    (
                        t.tr("tray.notify_title"),
                        t.trf(
                            "tray.refuse_service_registered",
                            &[("url", config.server.site_url.trim_end_matches('/'))],
                        ),
                    )
                };
                #[cfg(not(all(target_os = "windows", feature = "tray")))]
                let (title, message) = (
                    "Nanofile",
                    "this installation's Windows service is registered, so this start will \
                     not bind the configured address; start the service instead"
                        .to_string(),
                );
                tracing::error!("{title}: {message}");
                // Diagnostic escape hatch, not part of the user-facing message.
                tracing::info!(
                    "pass --allow-session-server to start a diagnostic session server anyway"
                );
                #[cfg(all(target_os = "windows", feature = "tray"))]
                logging::show_message_box(title, &message);
                anyhow::bail!("{message}");
            }
            // With the tray feature compiled in and a desktop session present, the tray
            // event loop owns the main thread and the server runs on background workers.
            #[cfg(feature = "tray")]
            match role {
                startup::role::Role::ServeAndTray => {
                    tray::run(config, env_keys, config_path, setup_listener, true)
                }
                startup::role::Role::TrayClient => {
                    tray::run(config, env_keys, config_path, setup_listener, false)
                }
                _ => {}
            }

            let rt = tokio::runtime::Runtime::new()?;
            // A tray build can still run headless (`server.tray = false`): resolve
            // the language here because `config` moves into the server.
            #[cfg(feature = "tray")]
            let headless_lang = tray::language(&config);
            let result = rt.block_on(run_server_flow(config, env_keys, None, setup_listener));
            // A fatal server error would otherwise only reach the log file, and the
            // user would just see the icon (or window) disappear.
            #[cfg(feature = "tray")]
            if let Err(e) = &result {
                let detail = logging::dialog_text(&format!("{e:#}"), 2000);
                let text =
                    headless_lang.trf("tray.server_failed_body", &[("detail", detail.as_str())]);
                logging::show_message_box(headless_lang.tr("tray.notify_title"), &text);
            }
            result
        }
        Command::Adduser {
            email,
            password,
            password_stdin,
            password_file,
            regular,
            ignore_password_policy,
        } => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                let db = establish_connection(&config.database).await?;
                migration::Migrator::up(&db, None).await?;
                adduser(
                    db,
                    config,
                    email,
                    password,
                    password_stdin,
                    password_file,
                    regular,
                    ignore_password_policy,
                )
                .await
            })
        }
        Command::MigrateBlocks { dry_run } => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                let db = establish_connection(&config.database).await?;
                migration::Migrator::up(&db, None).await?;
                infra::common::util::ensure_private_dir(&config.storage.block_dir)?;
                let mode = if dry_run {
                    server::fs::core::block_migration::MigrationMode::DryRun
                } else {
                    server::fs::core::block_migration::MigrationMode::Apply
                };
                let report = server::fs::core::block_migration::BlockLayoutMigration::run(
                    &db,
                    &config.storage.block_dir,
                    mode,
                )
                .await?;
                println!("{}", report.summary());
                if !report.missing_block_ids.is_empty() {
                    println!(
                        "missing blocks (first {}): {}",
                        report.missing_block_ids.len(),
                        report.missing_block_ids.join(", ")
                    );
                }
                anyhow::Ok(())
            })
        }
        Command::ConvertBlocks { status } => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                if config.storage.block_encryption_mode()
                    == infra::storage::encrypting_block_store::BlockEncryptionMode::Off
                {
                    anyhow::bail!(
                        "storage.block_encryption_mode is \"off\": set it to \"lazy\" (or \"on\") \
                         and provide the encryption key before converting"
                    );
                }
                infra::common::util::ensure_private_dir(&config.storage.block_dir)?;
                let store = server::fs::core::block_verify::open_block_store(&config)?;
                if status {
                    let status = server::fs::core::block_encryption_convert::BlockEncryptionConverter::status(
                        &store,
                        &config.storage.block_dir,
                    )
                    .await?;
                    println!("{}", status.summary());
                    if !status.converted {
                        // Non-zero so a script can gate the switch to "on" without parsing.
                        std::process::exit(1);
                    }
                    return anyhow::Ok(());
                }
                let report = server::fs::core::block_encryption_convert::BlockEncryptionConverter::convert_legacy_blocks(
                    &store,
                    &config.storage.block_dir,
                    None,
                )
                .await?;
                println!("{}", report.summary());
                anyhow::Ok(())
            })
        }
        Command::Gc { dry_run, mode } => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                let db = establish_connection(&config.database).await?;
                migration::Migrator::up(&db, None).await?;
                infra::common::util::ensure_private_dir(&config.storage.block_dir)?;
                let store = server::fs::core::block_verify::open_block_store(&config)?;
                let repos =
                    server::repository::Repositories::without_secrets(std::sync::Arc::new(db));

                // The configuration file and `NANOFILE_*` decide the defaults (`gc.mode`
                // is a restart-time setting, so a saved row in the admin console is not
                // consulted here); `--mode` wins for this run.
                let mut policy = server::fs::core::gc::GcPolicy::new(config.gc.min_block_age_secs);
                policy.dry_run = dry_run;
                policy.pending_ttl_secs = config.gc.pending_ttl_hours.saturating_mul(3600);
                // The configured mode is this run's default; `--mode` overrides it. The
                // fallback is the safe plan (audit), never the cheap one, in case the
                // configuration was not validated on this path.
                policy.mode = config.gc.mode.parse().unwrap_or_default();
                if let Some(mode) = mode {
                    policy.mode = mode.parse().map_err(|_| {
                        anyhow::anyhow!("unknown --mode {mode:?}: expected audit or incremental")
                    })?;
                    // An explicit mode is what the operator asked for this run; the
                    // schedule's periodic audit must not override it.
                    policy.audit_interval_secs = 0;
                } else {
                    // A plain `gc` stands in for the scheduled pass, including the
                    // periodic audit when one is due.
                    policy.audit_interval_secs =
                        config.gc.audit_interval_hours.saturating_mul(3600);
                }

                let report = server::fs::core::gc::GcManager::garbage_collect_report(
                    &repos, &store, policy, None,
                )
                .await?;
                println!("{}", if dry_run { "would remove:" } else { "removed:" });
                // A library has its own audit schedule, so one pass can audit some
                // libraries and prune others incrementally.
                let scan_mode = match (report.audited_repos, report.incremental_repos) {
                    (0, 0) => match policy.mode {
                        server::fs::core::gc::GcMode::Audit => "audit",
                        server::fs::core::gc::GcMode::Incremental => "incremental",
                    },
                    (0, _) => "incremental",
                    (_, 0) => "audit",
                    _ => "mixed",
                };
                println!("  scan mode:            {scan_mode}");
                println!("  pruned objects:       {}", report.pruned_objects);
                println!("  deleted blocks:       {}", report.deleted_blocks);
                println!("  expired pending:      {}", report.expired_pending);
                println!("  removed repositories: {}", report.removed_repos);
                println!("  skipped (too young):  {}", report.skipped_fresh);
                println!("  skipped (busy):       {}", report.busy_repos);
                println!("  skipped (failed):     {}", report.failed_repos);
                println!("  skipped (incomplete): {}", report.incomplete_repos);
                println!("  skipped (head moved): {}", report.moved_repos);
                anyhow::Ok(())
            })
        }
        Command::VerifyBlocks {
            dry_run: _,
            repair,
            repo,
            json,
        } => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                let db = establish_connection(&config.database).await?;
                migration::Migrator::up(&db, None).await?;
                infra::common::util::ensure_private_dir(&config.storage.block_dir)?;
                let store = server::fs::core::block_verify::open_block_store(&config)?;
                let report = server::fs::core::block_verify::BlockVerify::run(
                    &db,
                    &store,
                    &config.storage.block_dir,
                    repo.as_deref(),
                    repair,
                )
                .await?;
                report.print(json);
                if report.has_findings() {
                    // Non-zero so a monitoring wrapper notices without parsing the report.
                    std::process::exit(1);
                }
                anyhow::Ok(())
            })
        }
        Command::VerifyDirOrder {
            dry_run: _,
            repair,
            repo,
            json,
        } => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                let db = establish_connection(&config.database).await?;
                migration::Migrator::up(&db, None).await?;
                let report =
                    server::fs::core::dir_order::DirOrder::run(&db, repo.as_deref(), repair)
                        .await?;
                report.print(json);
                if report.has_findings() {
                    // Non-zero so a monitoring wrapper notices without parsing the report.
                    std::process::exit(1);
                }
                anyhow::Ok(())
            })
        }
        // `run` never returns on its own: the SCM owns this process from
        // `StartServiceCtrlDispatcherW`, and the server runs inside `ServiceMain`.
        #[cfg(target_os = "windows")]
        Command::Service { action } => {
            let is_run = matches!(&action, startup::service::ServiceAction::Run);
            match startup::service::run_cli(action, &config, &config_path, env_keys) {
                Ok(()) => Ok(()),
                // `run_cli` wrote the reason to the tray's error file (or showed it
                // when run by hand); mark the failure for the waiting tray.
                Err(_) if !is_run => std::process::exit(startup::service::EXIT_REPORTED),
                Err(e) => Err(e),
            }
        }
        // Handled by the early return above, before any configuration is read.
        Command::ExtractWorker { .. } => Ok(()),
    }
}

/// DB setup plus server startup — shared by the headless, tray (`tray::run` spawns
/// this onto its background runtime) and Windows service paths.
///
/// An administrator restart from `/sysadmin/settings/` does *not* return: the server
/// is torn down through the normal shutdown and rebuilt from the settings table,
/// keeping the listening socket across the gap (see `server::restart`).
///
/// `listener` is the socket a completed first-run setup was already serving on:
/// handing it in keeps the port, which Windows refuses to rebind while the setup
/// page's connection sits in `TIME_WAIT`.
async fn run_server_flow(
    config: Config,
    env_keys: EnvKeys,
    mut tray_cmd: Option<TrayCmdReceiver>,
    mut listener: Option<server::restart::BoundListener>,
) -> anyhow::Result<()> {
    // One server process per data directory. The authentication caches,
    // capability tokens, rate limiters, background tasks and index writer are
    // process-local; a second process would quietly bypass revocations and
    // fight over the rest. Acquire before any migration or DB write, and hold
    // for the whole process lifetime (including an in-place restart).
    let instance_lock = server::instance_lock::InstanceLock::acquire(&config)?;
    tracing::info!(
        lock_file = %instance_lock.path().display(),
        "acquired the data-directory lock"
    );

    // Built once, outside the generation loop, for the same reason the listener is: an
    // in-place restart rebuilds `AppState`, and a run submitted before it must still
    // be pollable after it.
    let tasks = server::tasks::TaskSystem::new(
        server::tasks::TaskLimits::default(),
        tokio_util::sync::CancellationToken::new(),
    );
    // The full-text writer is process state too: it owns an exclusive lock on
    // the index directory, and the previous generation's job bodies can still
    // hold a clone while this generation starts.
    let mut indexer: Option<server::indexer::TextIndexer> = None;
    let mut first = true;
    loop {
        // Every generation gets a new number, which `/health` reports and the
        // browser's "restarting" page waits to change.
        let generation = server::restart::next_generation();
        tracing::info!(generation, "starting a server generation");
        let db = establish_connection(&config.database).await?;
        migration::Migrator::up(&db, None).await?;
        // The stored sessions belong to the master secret that was current when
        // they were minted. A changed key must revoke them before the listener
        // opens; the first start only records the fingerprint.
        let revoked =
            server::service::auth::session_fingerprint::enforce(&db, &config.server.secret_key)
                .await?;
        if revoked > 0 {
            tracing::warn!(
                revoked,
                "server.secret_key changed since the last start; revoked every account session"
            );
        }
        let reason = run_server(
            db,
            config.clone(),
            env_keys.clone(),
            tray_cmd.as_mut(),
            &mut listener,
            first,
            &tasks,
            &mut indexer,
        )
        .await?;
        if !reason.should_restart() {
            return Ok(());
        }
        tracing::info!("Restarting the server in place");
        first = false;
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_server(
    db: DatabaseConnection,
    config: Config,
    env_keys: EnvKeys,
    mut tray_cmd: Option<&mut TrayCmdReceiver>,
    listener: &mut Option<server::restart::BoundListener>,
    first: bool,
    tasks: &Arc<server::tasks::TaskSystem>,
    indexer: &mut Option<server::indexer::TextIndexer>,
) -> anyhow::Result<server::restart::StopReason> {
    // Read the saved settings before anything is built: a value an administrator saved must
    // decide the bind address, the data directories, the caches and other startup captures.
    let settings_repo =
        server::repository::settings::DbSettingsRepository::new(Arc::new(db.clone()));
    let layers = server::settings::SettingsLayers::load(&settings_repo, &config, env_keys).await?;
    let cipher = infra::crypto::token_encryption::TokenCipher::from_master_key(
        config.server.secret_key.as_bytes(),
    );
    let (startup, broken_secrets) = server::settings::service::resolve_startup(&layers, &cipher);
    for key in &broken_secrets {
        tracing::warn!(
            key = %key,
            "a saved secret cannot be decrypted any more (the server secret_key changed); \
             re-enter it at /sysadmin/settings/"
        );
    }
    if let Err(e) = startup.validate() {
        tracing::warn!(
            "the effective configuration does not validate: {e}; the server will still start"
        );
    }
    let config = startup;
    // A saved legacy `0` can still be read from the settings table; refuse to
    // serve with it rather than falling back to the old split semantics.
    if config.auth.api_token_ttl_days == 0 {
        anyhow::bail!(
            "auth.api_token_ttl_days = 0 is no longer supported; set a positive lifetime \
             (for example 180) in /sysadmin/settings/ or the config file and restart"
        );
    }

    // These read the layered config, not the file: a saved value is what the server runs
    // with, and an advisory about the other one is noise.

    // While `site_url` is unconfigured the request Host is echoed into
    // download/block URLs so LAN clients get a reachable address. That value is
    // client-supplied, so an attacker who can make a client use their hostname
    // (DNS rebinding, wildcard vhost) receives that client's capability token.
    if config.server.site_url_is_default() && config.server.allowed_hosts.is_empty() {
        if config.server.trust_request_host {
            tracing::warn!(
                "site_url is still the built-in default and server.allowed_hosts is empty: \
                 download/block URLs will echo a syntactically valid request Host header, \
                 which is attacker-influenced behind a wildcard vhost or a proxy that \
                 forwards arbitrary Host values. Set server.site_url to the address \
                 clients use (at /sysadmin/settings/ or in the file), restrict \
                 server.allowed_hosts, or disable the echo with \
                 server.trust_request_host = false."
            );
        } else {
            tracing::info!(
                "site_url is still the built-in default; download/block URLs will use it \
                 verbatim (server.trust_request_host = false)."
            );
        }
    }

    // `0` is not "use the default" for the sync-token lifetime either: it means
    // repository sync tokens never expire.
    if config.auth.sync_token_ttl_days == 0 {
        tracing::warn!("auth.sync_token_ttl_days = 0: repository sync tokens will NEVER expire.");
    }

    // With GC off nothing reclaims blocks no commit references (an upload abandoned
    // before its final chunk, a sync whose branch update failed). Block writes are
    // still charged as uncommitted writes (`service::fs::quota::reserve_block_bytes`),
    // so quota bounds one user but total disk usage only grows.
    if !config.gc.enabled {
        tracing::warn!(
            "gc.enabled = false: blocks and FS objects that no commit references are \
             never reclaimed. Per-user quota still bounds how much one user may write, \
             but total disk usage only grows. Enable [gc] to reclaim them."
        );
    }

    tracing::info!(
        "starting nanofile server on {}:{}",
        config.server.addr,
        config.server.port
    );

    // Private data directories are created with owner-only permissions (the log
    // directory too, via `logging::init`), so the operator's umask does not decide.
    // Failures name the setting and the directory: under a service the only report is
    // a log line, and "Permission denied" without the path is not actionable.
    // The directory list lives in one place: `Config::state_dirs` is also what the
    // startup checks and preflight walk. The database's directory is skipped here
    // because SQLite creates it together with the file.
    for (field, dir) in config
        .state_dirs()
        .into_iter()
        .filter(|(field, _)| *field != "database.url")
    {
        infra::common::util::ensure_private_dir(&dir).map_err(|e| {
            anyhow::anyhow!(
                "cannot create or write the {field} directory {} ({e}); the account this \
                 process runs as needs write access to it",
                dir.display()
            )
        })?;
    }

    // The legacy flat layout (`blocks/<2hex>/<id>`) has no read path in the running
    // server, so this must complete *before* anything serves: with the legacy tree
    // present every download would 404. A resumable copy that then removes it.
    // Upgrade compatibility: see docs/dev/upgrade-compatibility.md.
    {
        let report = server::fs::core::block_migration::BlockLayoutMigration::run(
            &db,
            &config.storage.block_dir,
            server::fs::core::block_migration::MigrationMode::Apply,
        )
        .await?;
        if report.already_migrated {
            tracing::debug!("{}", report.summary());
        } else {
            tracing::info!("{}", report.summary());
        }
        if report.missing_sources > 0 {
            tracing::warn!(
                missing = report.missing_sources,
                sample = ?report.missing_block_ids,
                "referenced blocks were already missing from the legacy block store; \
                 their files will report missing blocks until restored from a backup"
            );
        }
    }

    // A writer killed mid-block leaves a `{block_id}.{uuid}.tmp` beside the block:
    // writes publish atomically, so it is never the block itself, but it would linger
    // forever. The layout migration above already swept them on both of its paths.

    // The DB half runs in the `purge_legacy_thumbnail_sizes` migration; the bytes on
    // disk can only go here, where the cache directory is known, and only once (a
    // marker file records it). Spawned rather than awaited: a cache file is regenerated.
    // Upgrade compatibility: see docs/dev/upgrade-compatibility.md.
    {
        let thumbnail_dir = config.storage.thumbnail_dir.clone();
        tokio::spawn(async move {
            match server::service::fs::thumbnail::purge_legacy_cache_files(&thumbnail_dir).await {
                // A no-op pass stays off the INFO log so a normal boot stays quiet.
                Ok(report) if report.ran => {
                    tracing::info!("thumbnail cache purge: {}", report.summary())
                }
                Ok(_) => tracing::debug!("thumbnail cache purge: already done, skipped"),
                Err(e) => tracing::warn!(
                    dir = %thumbnail_dir.display(),
                    "thumbnail cache purge failed; it will retry on the next start: {e}"
                ),
            }
        });
    }

    // Media thumbnail scratch files an earlier run could not remove: a process killed
    // mid-request does not delete its own. Swept before serving, so no request races one.
    {
        let removed =
            server::service::fs::thumbnail::purge_media_scratch(&config.storage.temp_dir).await;
        if removed > 0 {
            tracing::info!("removed {removed} leftover media thumbnail scratch files");
        }
    }

    // The same sweep for the other request-private scratch directories: OCR stills,
    // face-scan copies and (when the session upload form is used) staged upload
    // bodies. Their files are request-scoped, so anything present now is debris.
    for (name, removed) in [
        (
            "ocr",
            server::service::fs::scratch::purge_stale_files(&config.storage.temp_dir.join("ocr"))
                .await,
        ),
        (
            "face_scans",
            server::service::fs::scratch::purge_stale_files(
                &config.storage.temp_dir.join("face_scans"),
            )
            .await,
        ),
        (
            "staging",
            server::service::fs::scratch::purge_stale_files(
                &config.storage.temp_dir.join("staging"),
            )
            .await,
        ),
    ] {
        if removed > 0 {
            tracing::info!("removed {} leftover {} scratch files", removed, name);
        }
    }

    let temp_file_manager = server::service::upload::temp_file::TempFileManager::new(
        config.storage.temp_dir.clone(),
        config.storage.max_temp_uploads,
        config.storage.max_temp_upload_bytes,
    )
    .await;

    // Reuse the live writer when this restart did not change the switch or the
    // directory; opening a second writer would fail its exclusive lock.
    let generation_indexer =
        server::indexer::for_generation(indexer, config.index.enabled, &config.index.index_dir);

    let state = Arc::new(AppState::new_with_layers_tasks_and_indexer(
        db,
        layers,
        temp_file_manager,
        tasks.clone(),
        generation_indexer,
    ));
    // Say what the layering decided: superseded values, pending restarts, unknown
    // rows, unreadable secrets.
    state.settings.log_startup_diagnostics();
    // Follow the settings table, so a change made on another instance reaches this
    // one without a restart.
    state.spawn_settings_refresh();

    // Rewrite legacy plaintext sync tokens as AEAD ciphertext: non-disruptive (clients keep
    // presenting the same raw token) and it must happen before the HTTP server serves.
    // Upgrade compatibility: see docs/dev/upgrade-compatibility.md.
    server::repository::sync_token::encrypt_legacy_sync_tokens(
        state.db.as_ref(),
        &state.token_cipher,
    )
    .await?;

    if let (Some(admin_email), Some(admin_password)) = (
        &state.config().admin_init.email,
        &state.config().admin_init.password,
    ) {
        let count = infra::entity::user::Entity::find()
            .count(state.db.as_ref())
            .await?;
        if count == 0 {
            tracing::info!("No users found; creating initial admin user");
            server::service::auth::bootstrap::create_first_admin(
                state.db.as_ref(),
                admin_email,
                admin_password,
                server::service::auth::bootstrap::AdminPolicy::from_config(&state.config()),
            )
            .await?;
            tracing::info!("Admin user '{}' created", admin_email);
        } else {
            tracing::debug!(
                "Users already exist (count={}), skipping admin auto-creation",
                count
            );
        }
    }

    let app = server::app::build_app(state.clone());

    // A restart keeps the original socket and hands this generation a duplicate, so
    // the port is never rebound (Windows refuses a bind while a drained connection
    // sits in TIME_WAIT). Only a *changed* address rebinds, and that path retries.
    let addr = format!("{}:{}", config.server.addr, config.server.port);
    match server::restart::BoundListener::acquire(listener, &addr, !first).await {
        Ok(()) => server::restart::clear_failure(),
        Err(e) => {
            let Some(current) = listener.as_ref() else {
                return Err(anyhow::anyhow!("failed to bind {addr}: {e}"));
            };
            // The restart cannot move to the saved address. Serving nothing would be worse
            // than serving the old one, so keep the socket that works and record why:
            // `/sysadmin/settings/` shows it, long after the RESTART response was sent.
            server::restart::note_failure(format!(
                "the restart could not bind {addr} ({e}); still listening on {}",
                current.addr()
            ));
        }
    }

    let bound = listener
        .as_ref()
        .expect("a listener is bound once `acquire` has succeeded");
    let bound_addr = bound.addr().to_string();
    let conn_listener = bound.to_tokio()?;
    tracing::info!("listening on {}", bound_addr);

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    // ConnectInfo exposes the TCP peer address to handlers so rate limiting can use
    // the real client IP instead of the spoofable X-Forwarded-For header.
    let header_read_timeout = match config.server.header_read_timeout_secs {
        0 => None,
        secs => Some(std::time::Duration::from_secs(secs)),
    };
    let server_handle = tokio::spawn(async move {
        server::serve::serve_with_timeouts(conn_listener, app, shutdown_rx, header_read_timeout)
            .await
    });

    let ctrl_c = tokio::signal::ctrl_c();
    let terminate = async {
        #[cfg(unix)]
        {
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("failed to install SIGTERM handler")
                .recv()
                .await;
        }
        #[cfg(not(unix))]
        std::future::pending::<()>().await;
    };
    // Tray and service control send on a tokio channel that is *reused* across restarts
    // (`recv()` borrows), so a restart cannot disconnect the menu's Quit item.
    let tray_quit = async {
        if let Some(rx) = tray_cmd.as_mut() {
            while let Some(cmd) = rx.recv().await {
                if matches!(cmd, TrayCommand::Quit) {
                    return;
                }
            }
        }
        std::future::pending::<()>().await;
    };
    let admin_restart = state.restart.wait();

    // The serving task is watched here, not only at shutdown: a listener that
    // fails (a non-transient accept error, a panic in the accept loop) ends it
    // while the process keeps running and waiting for a signal — a silently dead
    // server. Exiting non-zero lets the service manager restart it instead.
    let mut server_handle = server_handle;

    let reason = tokio::select! {
        _ = ctrl_c => {
            tracing::info!("Received SIGINT (Ctrl+C)");
            server::restart::StopReason::Shutdown
        }
        _ = terminate => {
            tracing::info!("Received SIGTERM");
            server::restart::StopReason::Shutdown
        }
        _ = tray_quit => {
            tracing::info!("Quit requested from the tray");
            server::restart::StopReason::Shutdown
        }
        _ = admin_restart => {
            tracing::info!("Restart requested from the admin UI");
            server::restart::StopReason::Restart
        }
        result = &mut server_handle => {
            match result {
                Ok(Ok(())) => {
                    tracing::error!("HTTP server stopped without a shutdown request");
                    return Err(anyhow::anyhow!(
                        "HTTP server stopped accepting connections without a shutdown request"
                    ));
                }
                Ok(Err(e)) => {
                    tracing::error!("HTTP server failed: {e}");
                    return Err(anyhow::anyhow!("HTTP server failed: {e}"));
                }
                Err(e) => {
                    tracing::error!("HTTP server task panicked: {e}");
                    return Err(anyhow::anyhow!("HTTP server task panicked: {e}"));
                }
            }
        }
    };

    tracing::info!("Shutdown signal received, starting graceful shutdown...");

    let _ = shutdown_tx.send(());
    match tokio::time::timeout(std::time::Duration::from_secs(25), &mut server_handle).await {
        Ok(Ok(Ok(()))) => tracing::info!("Server finished normally"),
        Ok(Ok(Err(e))) => tracing::error!("Server error: {e}"),
        Ok(Err(e)) => tracing::error!("Server task panicked: {e}"),
        Err(_) => {
            // Proceeding without stopping the task would leave this generation's
            // connections and `AppState` alive in the background while a restart
            // builds the next generation beside them.
            tracing::warn!("Drain timed out after 25s, aborting the serving task");
            server_handle.abort();
            let _ = server_handle.await;
        }
    }

    tracing::info!("Stopping background tasks...");
    state.shutdown_token.cancel();

    // Record anything this generation started that has not finished: otherwise a
    // client polling a task id submitted just before the restart gets a 404 from the
    // next generation. Bounded so a wedged job cannot hold the restart open.
    state.tasks.drain(std::time::Duration::from_secs(5)).await;

    if let Some(ref mgr) = state.notification_manager {
        mgr.shutdown().await;
    }

    if let Some(ref indexer) = state.indexer {
        // A commit wedged on fsync must not hold the restart open: this is the
        // last step of shutdown, and the debounced commits already wrote the
        // documents. A timeout loses at most the trailing writes, which the next
        // start re-indexes.
        match tokio::time::timeout(std::time::Duration::from_secs(30), indexer.commit_async()).await
        {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::error!("Failed to commit indexer during shutdown: {e}"),
            Err(_) => tracing::error!("Timed out committing the indexer during shutdown"),
        }
    }

    // DB connection is dropped when `state` goes out of scope;
    // the OS handles final file descriptor cleanup.

    tracing::info!("Server shutdown complete");

    Ok(reason)
}

/// Read a password from the first line of `reader`, trimmed like
/// `NANOFILE_ADMIN_INIT_PASSWORD_FILE`, so a trailing newline or CRLF never gets in.
fn read_password_line<R: std::io::BufRead>(reader: R) -> anyhow::Result<String> {
    let mut line = String::new();
    let mut reader = reader;
    reader.read_line(&mut line)?;
    let password = line.trim();
    if password.is_empty() {
        anyhow::bail!("no password provided on standard input");
    }
    Ok(password.to_owned())
}

#[allow(clippy::too_many_arguments)]
async fn adduser(
    db: DatabaseConnection,
    config: Config,
    email: Option<String>,
    password: Option<String>,
    password_stdin: bool,
    password_file: Option<PathBuf>,
    regular: bool,
    ignore_password_policy: bool,
) -> anyhow::Result<()> {
    use infra::entity::user;

    let email = match email {
        Some(e) => e,
        None => {
            print!("email: ");
            std::io::stdout().flush()?;
            let mut input = String::new();
            std::io::stdin().read_line(&mut input)?;
            input.trim().to_owned()
        }
    };

    let password = match (password, password_stdin, password_file) {
        // A command-line password is readable by every local user through `ps` and
        // lands in the shell history; keep it working for scripts that already rely
        // on it, but steer the operator elsewhere.
        (Some(p), _, _) => {
            eprintln!(
                "warning: --password is visible in shell history and process listings; \
                 prefer the interactive prompt, --password-stdin or --password-file"
            );
            p
        }
        (None, true, _) => read_password_line(std::io::stdin().lock())?,
        (None, false, Some(path)) => {
            let file = std::fs::File::open(&path).map_err(|e| {
                anyhow::anyhow!("cannot read password file '{}': {e}", path.display())
            })?;
            read_password_line(std::io::BufReader::new(file))?
        }
        (None, false, None) => rpassword::prompt_password("password: ")?,
    };

    // The CLI is not a password-policy back door: creating an administrator with
    // a one-character password must be a deliberate, visible exception.
    if ignore_password_policy {
        eprintln!(
            "warning: --ignore-password-policy bypasses auth.password_min_length and \
             auth.require_strong_password; this account may be easier to compromise"
        );
    } else if let Err(message) = server::service::auth::password::validate_password(
        &password,
        config.auth.password_min_length,
        config.auth.require_strong_password,
    ) {
        anyhow::bail!(
            "password rejected by the configured password policy: {message}\nPass \
             --ignore-password-policy to create this account anyway (not recommended)."
        );
    }

    let exists = user::Entity::find()
        .filter(user::Column::Email.eq(&email))
        .one(&db)
        .await?;

    if exists.is_some() {
        anyhow::bail!("user '{}' already exists", email);
    }

    let password_hash = server::service::auth::password::hash_password(
        &password,
        config.auth.password_hash_iterations,
    );
    let now = chrono::Utc::now().timestamp();

    let is_admin = !regular;
    let model = user::ActiveModel {
        id: sea_orm::NotSet,
        email: Set(email.clone()),
        password_hash: Set(password_hash),
        is_active: Set(true),
        is_admin: Set(is_admin),
        created_at: Set(now),
        last_login_at: Set(None),
        email_verified: Set(true),
        storage_quota: sea_orm::NotSet,
        name: sea_orm::NotSet,
        display_name: sea_orm::NotSet,
        language: sea_orm::NotSet,
        credential_epoch: sea_orm::NotSet,
    };

    model.insert(&db).await?;
    println!("user '{}' created successfully", email);
    Ok(())
}

#[cfg(test)]
mod cli_password_tests {
    use super::read_password_line;

    #[test]
    fn reads_first_line_and_trims_line_ending() {
        let pw = read_password_line(std::io::Cursor::new(b"secret123\n")).unwrap();
        assert_eq!(pw, "secret123");
        // CRLF (e.g. a file written on Windows) must not keep the CR.
        let pw = read_password_line(std::io::Cursor::new(b"secret123\r\n")).unwrap();
        assert_eq!(pw, "secret123");
        // Only the first line is used, and surrounding whitespace is trimmed
        // exactly like the *_FILE environment variables.
        let pw = read_password_line(std::io::Cursor::new(b"  secret123  \nignored\n")).unwrap();
        assert_eq!(pw, "secret123");
    }

    #[test]
    fn rejects_empty_input() {
        assert!(read_password_line(std::io::Cursor::new(b"")).is_err());
        assert!(read_password_line(std::io::Cursor::new(b"\n")).is_err());
        assert!(read_password_line(std::io::Cursor::new(b"   \n")).is_err());
    }
}

#[cfg(test)]
mod secret_strength_tests {
    use super::{notification_key_is_weak, secret_is_strong};

    #[test]
    fn rejects_empty_and_placeholder() {
        assert!(!secret_is_strong(""));
        assert!(!secret_is_strong("short-secret"));
    }

    #[test]
    fn accepts_64_hex_and_long_raw() {
        assert!(secret_is_strong(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        ));
        assert!(secret_is_strong("a-32-byte-plus-raw-secret-value!!!"));
    }

    #[test]
    fn rejects_non_hex_64_char_value() {
        // 64 chars that are not hex would panic in `decode_master_key`.
        assert!(!secret_is_strong(&"z".repeat(64)));
    }

    #[test]
    fn notification_key_only_weak_when_explicitly_set() {
        // Derived (empty) and legacy placeholder values are replaced at startup by
        // a 256-bit derived key, so they are not reportable here.
        assert!(!notification_key_is_weak(""));
        assert!(!notification_key_is_weak("nanofile-notification-secret"));
        assert!(!notification_key_is_weak(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        ));
        assert!(!notification_key_is_weak(
            "a-32-byte-plus-raw-secret-value!!!"
        ));
        assert!(notification_key_is_weak("abc"));
        assert!(notification_key_is_weak("nanofile-notify"));
        assert!(notification_key_is_weak(&"z".repeat(64)));
    }
}
