//! Log initialization.
//!
//! Headless runs log to stdout; desktop runs log to a size-capped rotating file
//! whose resolved path is persisted back into config.toml. Rotation is a custom
//! [`MakeWriter`], since `tracing-appender` only rotates by time.

// `unsafe` is the Windows `MessageBoxW` fatal-error dialog; see
// `startup_message_box`.
#![cfg_attr(target_os = "windows", allow(unsafe_code))]

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once};

use tracing_subscriber::{EnvFilter, fmt::MakeWriter};

use infra::common::util::exe_dir;
use infra::config::Config;

/// Default log file name, resolved against the binary's directory.
const DEFAULT_LOG_FILE_NAME: &str = "nanofile.log";

/// Which kind of process is starting — decides the default log target.
pub enum Kind {
    /// The long-running HTTP server (headless or tray).
    Server,
    /// Short-lived CLI subcommands (`adduser`): interactive, always console.
    Cli,
}

/// Route panics through tracing so they reach the log file even in GUI-subsystem
/// Windows builds; the default hook still runs, keeping stderr output in headless builds.
pub fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("PANIC {info}");
        default_hook(info);
    }));
}

/// Report a failure raised *before* the subscriber exists, where there may be
/// nowhere to print: a service has no session and a tray build no console. The
/// reason goes to the default log file (`nanofile.log` next to the binary, then the
/// working directory — the configured path is unknown, because reading the
/// configuration is what failed) and, when `show_dialog` allows, to a native dialog.
pub fn report_startup_failure(error: &anyhow::Error, show_dialog: bool) {
    let message = format!("{error:#}");
    eprintln!("[nanofile] {message}");
    append_to_default_log(&message);

    if show_dialog {
        show_message_box("Nanofile", &dialog_text(&message, 2000));
    }
}

/// Append one line to the first writable default log location.
fn append_to_default_log(message: &str) {
    let mut candidates = Vec::new();
    if let Some(dir) = exe_dir() {
        candidates.push(dir.join(DEFAULT_LOG_FILE_NAME));
    }
    candidates.push(PathBuf::from(DEFAULT_LOG_FILE_NAME));
    for candidate in candidates {
        let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&candidate)
        else {
            continue;
        };
        let stamp = chrono::Utc::now().to_rfc3339();
        let _ = writeln!(file, "{stamp} ERROR nanofile: startup failed: {message}");
        return;
    }
}

/// The one place a GUI-subsystem build can explain itself without a log file.
#[cfg(target_os = "windows")]
fn startup_message_box(title: &str, text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    let title = wide(title);
    let text = wide(text);
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        )
    };
}

/// Keep a dialog readable; the full text stays in the log file.
pub fn dialog_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max_chars).collect();
    clipped.push('…');
    clipped
}

/// Show a native, best-effort dialog to the person at the machine: a Windows
/// message box, a macOS alert, or a Linux dialog helper. Used where a GUI build
/// has no console (fatal startup errors, tray failures) and for the first-run
/// setup timeout. Without a desktop session only the log receives the message.
pub fn show_message_box(title: &str, text: &str) {
    #[cfg(target_os = "windows")]
    startup_message_box(title, text);
    #[cfg(target_os = "macos")]
    macos_alert(title, text);
    #[cfg(target_os = "linux")]
    linux_dialog(title, text);
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    let _ = (title, text);
}

#[cfg(target_os = "macos")]
fn macos_alert(title: &str, text: &str) {
    if !server::desktop::has_desktop_session() {
        return;
    }
    let script = format!(
        "display alert {} message {} as critical",
        applescript_string(title),
        applescript_string(text)
    );
    match std::process::Command::new("osascript")
        .args(["-e", script.as_str()])
        .status()
    {
        Ok(_) => {}
        Err(e) => tracing::warn!("could not show the macOS alert: {e}"),
    }
}

/// One AppleScript string literal per line, joined with `return`, so a message
/// can contain newlines without embedding them in the script.
#[cfg(target_os = "macos")]
fn applescript_string(text: &str) -> String {
    text.split('\n')
        .map(|line| format!("\"{}\"", line.replace('\\', "\\\\").replace('"', "\\\"")))
        .collect::<Vec<_>>()
        .join(" & return & ")
}

#[cfg(target_os = "linux")]
fn linux_dialog(title: &str, text: &str) {
    if !server::desktop::has_desktop_session() {
        return;
    }
    let attempts: [(&str, Vec<&str>); 2] = [
        ("zenity", vec!["--error", "--title", title, "--text", text]),
        ("kdialog", vec!["--title", title, "--error", text]),
    ];
    for (program, args) in attempts {
        match std::process::Command::new(program).args(&args).status() {
            Ok(_) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                tracing::warn!("{program} failed: {e}");
                return;
            }
        }
    }
    // Not a dialog, but the best remaining desktop channel without zenity/kdialog.
    let _ = std::process::Command::new("notify-send")
        .args(["--urgency=critical", title, text])
        .status();
}

/// Initialize the global tracing subscriber.
///
/// `no_console` says there is no console a person can read, so the file is the only
/// useful default; `config_path` is used to persist the resolved log path.
pub fn init(config: &Config, kind: Kind, no_console: bool, config_path: &Path) {
    let want_file = match config.logging.file_enabled {
        Some(enabled) => enabled,
        None => match kind {
            Kind::Cli => false,
            // Windows GUI-subsystem builds have an invisible stdout whether or not the
            // tray is showing, and a service has no console at all.
            Kind::Server => no_console || cfg!(all(target_os = "windows", feature = "tray")),
        },
    };
    if !want_file {
        init_stdout(config);
        return;
    }

    match open_file_logging(config) {
        Err(e) => {
            eprintln!("[nanofile] WARN: cannot open a log file ({e}); logging to stdout");
            init_stdout(config);
        }
        Ok(backend) => {
            if config.logging.file.is_none() {
                persist_default_path(config_path, &backend.path);
            }
            tracing_subscriber::fmt()
                .with_env_filter(env_filter(config))
                // No ANSI color codes in the log file.
                .with_ansi(false)
                .with_writer(backend.handle.clone())
                .init();
            tracing::info!(
                "Logging to {} (max {} MiB per file, {} backup file(s))",
                backend.path.display(),
                config.logging.max_file_size_mb.max(1),
                config.logging.max_backups
            );
        }
    }
}

fn env_filter(config: &Config) -> EnvFilter {
    EnvFilter::builder()
        .with_default_directive(tracing_subscriber::filter::LevelFilter::INFO.into())
        .parse_lossy(filter_spec(&config.logging.level))
}

/// The filter directives the subscriber is built from.
///
/// `logging.level` is a filter specification, and `debug` there also switches on
/// tantivy's directory layer, which logs an `Open Read` line per index segment file:
/// megabytes a day that nobody diagnosing the server wants, in the same file where
/// the useful lines land. The dependency stays at WARN unless the operator named
/// tantivy themselves. `off` is left alone: it means silent, not "silent except
/// tantivy".
fn filter_spec(level: &str) -> String {
    let level = level.trim();
    if level.contains("tantivy") || level == "off" {
        return level.to_string();
    }
    if level.is_empty() {
        return "tantivy=warn".to_string();
    }
    format!("{level},tantivy=warn")
}

fn init_stdout(config: &Config) {
    tracing_subscriber::fmt()
        .with_env_filter(env_filter(config))
        .init();
}

struct FileBackend {
    handle: LogHandle,
    path: PathBuf,
}

/// Open the rotating log at the first candidate path that works (binary dir →
/// working directory), so a read-only binary directory degrades gracefully.
fn open_file_logging(config: &Config) -> io::Result<FileBackend> {
    let max_bytes = config
        .logging
        .max_file_size_mb
        .max(1)
        .saturating_mul(1024 * 1024);
    let backups = config.logging.max_backups;

    let mut last_err = None;
    for path in candidate_paths(config) {
        match RotatingLog::open(&path, max_bytes, backups) {
            Ok(handle) => {
                return Ok(FileBackend {
                    handle: LogHandle(Arc::new(handle)),
                    path,
                });
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "no log file location available")
    }))
}

/// The log file this configuration uses when it can be opened, i.e. the first
/// [`candidate_paths`] entry. The Windows service preflight uses it to tell whether
/// the account can write the log, whose fallback is stdout a service has no console for.
#[cfg(target_os = "windows")]
pub(crate) fn configured_log_path(config: &Config) -> Option<PathBuf> {
    candidate_paths(config).into_iter().next()
}

/// Log file candidates in preference order. Explicit absolute paths win; relative
/// paths resolve against the binary's directory (never the working directory, which
/// is `C:\Windows\System32` or `/` for login-started instances — see
/// [`infra::common::util::exe_dir`]), with the working directory as a fallback.
fn candidate_paths(config: &Config) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    match &config.logging.file {
        Some(file) => {
            let p = PathBuf::from(file);
            if p.is_absolute() {
                candidates.push(p);
            } else {
                if let Some(dir) = exe_dir() {
                    candidates.push(dir.join(&p));
                }
                candidates.push(p);
            }
        }
        None => {
            if let Some(dir) = exe_dir() {
                candidates.push(dir.join(DEFAULT_LOG_FILE_NAME));
            }
            candidates.push(PathBuf::from(DEFAULT_LOG_FILE_NAME));
        }
    }
    candidates
}

/// Bake the resolved default log path into config.toml so every later run —
/// including login-started instances — reads the same explicit path. Best effort:
/// a missing config file stays missing, and a write failure only warns.
fn persist_default_path(config_path: &Path, resolved: &Path) {
    if !config_path.is_file() {
        return;
    }
    if let Err(e) = infra::config::write_config_value(
        config_path,
        "logging",
        "file",
        &resolved.to_string_lossy(),
    ) {
        eprintln!(
            "[nanofile] WARN: could not persist the log file path to {}: {e}",
            config_path.display()
        );
    }
}

struct RotatingLog {
    path: PathBuf,
    max_bytes: u64,
    max_backups: u32,
    /// `None` while closed (after a rotation or a failed write); reopened
    /// lazily on the next event.
    state: Mutex<Option<(File, u64)>>,
}

impl RotatingLog {
    fn open(path: &Path, max_bytes: u64, max_backups: u32) -> io::Result<Self> {
        if let Some(dir) = path.parent()
            && !dir.as_os_str().is_empty()
        {
            // Create an owner-only directory for the log, but never tighten one that already
            // existed: `ensure_private_dir_only_if_created` chmods a pre-existing directory,
            // and turning a shared `/var/log` into 0700 breaks every other service there.
            infra::common::util::ensure_private_dir_only_if_created(dir)?;
        }
        // The file itself is owner-only regardless, so the log never depends on
        // the process umask or on the directory's mode.
        let file = open_owner_only(path, false)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            path: path.to_path_buf(),
            max_bytes,
            max_backups,
            state: Mutex::new(Some((file, written))),
        })
    }

    /// Write one formatted event, rotating first if the size cap would be exceeded.
    /// Never fails: failures close the file (the first is echoed to stderr) and later
    /// events retry the reopen, so logging cannot take the server down.
    fn write_chunk(&self, buf: &[u8]) {
        if buf.is_empty() {
            return;
        }
        let mut slot = match self.state.lock() {
            Ok(slot) => slot,
            Err(poisoned) => poisoned.into_inner(),
        };
        if slot.is_none() && self.reopen(&mut slot).is_err() {
            return;
        }
        let over_cap = self.max_bytes > 0
            && slot
                .as_ref()
                .is_some_and(|(_, written)| *written + buf.len() as u64 > self.max_bytes);
        if over_cap {
            self.rotate(&mut slot);
        }
        if let Some((file, written)) = slot.as_mut() {
            match file.write_all(buf) {
                Ok(()) => *written += buf.len() as u64,
                Err(e) => {
                    write_failed_once(&e);
                    *slot = None;
                }
            }
        }
    }

    fn rotate(&self, slot: &mut Option<(File, u64)>) {
        // Drop the handle first so the rename succeeds on Windows, which
        // refuses to rename open files.
        *slot = None;
        if self.max_backups == 0 {
            // No backups kept: start over in place.
            if let Ok(f) = open_owner_only(&self.path, true) {
                *slot = Some((f, 0));
            }
            return;
        }
        let _ = std::fs::remove_file(backup_path(&self.path, self.max_backups));
        for i in (1..self.max_backups).rev() {
            let _ = std::fs::rename(backup_path(&self.path, i), backup_path(&self.path, i + 1));
        }
        let _ = std::fs::rename(&self.path, backup_path(&self.path, 1));
        let _ = self.reopen(slot);
    }

    fn reopen(&self, slot: &mut Option<(File, u64)>) -> io::Result<()> {
        // Owner-only on every (re)create, not only the first: a rotated file is a
        // new file whose mode otherwise comes from the process umask, and an older
        // release's file may still be readable by other local users.
        let file = open_owner_only(&self.path, false)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        *slot = Some((file, written));
        Ok(())
    }
}

/// Open the log file owner-only, tightening an existing file's mode on Unix.
///
/// `truncate` is for the "no backups" rotation, which starts the file over; every
/// other open appends. The mode is set at creation *and* re-applied afterwards so a
/// file created by an older release cannot stay group/world-readable.
fn open_owner_only(path: &Path, truncate: bool) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).write(true);
    if truncate {
        opts.truncate(true);
    } else {
        opts.append(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(file)
}

fn backup_path(base: &Path, n: u32) -> PathBuf {
    let mut s = base.as_os_str().to_owned();
    s.push(format!(".{n}"));
    PathBuf::from(s)
}

fn write_failed_once(e: &io::Error) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        eprintln!("[nanofile] WARN: log file writes failing, giving up on them: {e}");
    });
}

impl<'a> MakeWriter<'a> for LogHandle {
    type Writer = RotatingWriter;

    fn make_writer(&'a self) -> Self::Writer {
        RotatingWriter(Arc::clone(&self.0))
    }
}

/// Cloneable handle to the rotating log, accepted by the tracing fmt builder.
#[derive(Clone)]
struct LogHandle(Arc<RotatingLog>);

struct RotatingWriter(Arc<RotatingLog>);

impl io::Write for RotatingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write_chunk(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_log(dir: &tempfile::TempDir, name: &str) -> PathBuf {
        dir.path().join(name)
    }

    /// `debug` is a request for this server's own detail, not for a search index's
    /// per-segment file chatter; an explicit tantivy directive still wins, and `off`
    /// stays off.
    #[test]
    fn a_debug_level_keeps_tantivy_at_warning() {
        assert_eq!(filter_spec("debug"), "debug,tantivy=warn");
        assert_eq!(filter_spec("trace"), "trace,tantivy=warn");
        assert_eq!(filter_spec("info"), "info,tantivy=warn");
        assert_eq!(filter_spec(" debug "), "debug,tantivy=warn");
        // Nothing configured: the subscriber's own INFO default decides.
        assert_eq!(filter_spec(""), "tantivy=warn");
        // An operator who named tantivy gets exactly what they asked for.
        assert_eq!(filter_spec("debug,tantivy=trace"), "debug,tantivy=trace");
        assert_eq!(filter_spec("off"), "off");
    }

    #[test]
    fn rotates_current_file_to_backup_when_cap_exceeded() {
        let dir = tempfile::tempdir().unwrap();
        let path = tmp_log(&dir, "nanofile.log");
        let log = RotatingLog::open(&path, 100, 2).unwrap();

        log.write_chunk(&[b'a'; 60]);
        assert_eq!(std::fs::read(&path).unwrap().len(), 60);

        log.write_chunk(&[b'b'; 60]);
        assert_eq!(
            std::fs::read(backup_path(&path, 1)).unwrap(),
            vec![b'a'; 60]
        );
        assert_eq!(std::fs::read(&path).unwrap(), vec![b'b'; 60]);
    }

    /// A rotated file is a *new* file: without an explicit mode it inherits the
    /// process umask (often 0644), so the first rotation of a run would drop the
    /// owner-only guarantee the log claims.
    #[cfg(unix)]
    #[test]
    fn a_rotated_log_stays_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = tmp_log(&dir, "nanofile.log");
        // Simulate a file written by an older release (group/world readable).
        std::fs::write(&path, vec![b'x'; 60]).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let log = RotatingLog::open(&path, 100, 1).unwrap();
        log.write_chunk(&[b'a'; 60]); // over the cap: rotate, then write

        for file in [path.clone(), backup_path(&path, 1)] {
            let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{} is not owner-only", file.display());
        }
    }

    #[test]
    fn shifts_backups_and_drops_the_oldest() {
        let dir = tempfile::tempdir().unwrap();
        let path = tmp_log(&dir, "nanofile.log");
        let log = RotatingLog::open(&path, 10, 2).unwrap();

        for tag in *b"1234" {
            log.write_chunk(&[tag; 12]); // each write rotates
        }
        // Four rotations: .log.2 / .log.1 / .log kept, nothing older.
        assert_eq!(
            std::fs::read(backup_path(&path, 2)).unwrap(),
            vec![b'2'; 12]
        );
        assert_eq!(
            std::fs::read(backup_path(&path, 1)).unwrap(),
            vec![b'3'; 12]
        );
        assert_eq!(std::fs::read(&path).unwrap(), vec![b'4'; 12]);
        assert!(!backup_path(&path, 3).exists());
    }

    #[test]
    fn appends_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = tmp_log(&dir, "nanofile.log");

        RotatingLog::open(&path, 10_000, 1)
            .unwrap()
            .write_chunk(b"first\n");
        RotatingLog::open(&path, 10_000, 1)
            .unwrap()
            .write_chunk(b"second\n");

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\nsecond\n");
    }

    #[test]
    fn zero_backups_truncates_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = tmp_log(&dir, "nanofile.log");
        let log = RotatingLog::open(&path, 10, 0).unwrap();

        log.write_chunk(&[b'x'; 20]);
        log.write_chunk(&[b'y'; 5]);

        let content = std::fs::read(&path).unwrap();
        assert_eq!(content, vec![b'y'; 5], "truncated on rotation");
        assert!(!backup_path(&path, 1).exists());
    }

    #[test]
    fn make_writer_routes_events_through_the_rotator() {
        let dir = tempfile::tempdir().unwrap();
        let path = tmp_log(&dir, "nanofile.log");
        let handle = LogHandle(Arc::new(RotatingLog::open(&path, 100_000, 1).unwrap()));

        let mut writer = handle.make_writer();
        writer.write_all(b"event line\n").unwrap();
        drop(writer);

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "event line\n");
    }

    #[test]
    fn default_candidates_prefer_the_binary_directory() {
        let mut config = Config::default();
        let candidates = candidate_paths(&config);
        assert!(!candidates.is_empty());
        assert_eq!(
            candidates[0].file_name().and_then(|n| n.to_str()),
            Some("nanofile.log")
        );
        if let Some(dir) = exe_dir() {
            assert_eq!(candidates[0].parent(), Some(dir.as_path()));
        }

        // A relative custom path resolves against the binary dir first, with
        // the raw (cwd-relative) path as fallback.
        config.logging.file = Some(PathBuf::from("logs/custom.log"));
        let candidates = candidate_paths(&config);
        assert_eq!(candidates.len(), 2);
        assert_eq!(
            candidates[0].file_name().and_then(|n| n.to_str()),
            Some("custom.log")
        );

        // Absolute paths are used verbatim, no fallback needed. Built from the
        // temp directory rather than a literal: `/var/log/…` is relative on
        // Windows, where an absolute path carries a drive letter.
        config.logging.file = Some(std::env::temp_dir().join("nanofile.log"));
        assert_eq!(candidate_paths(&config).len(), 1);
    }
}
