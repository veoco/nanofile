//! Single-instance lock for a data directory.
//!
//! Authentication caches, capability tokens, rate limiters, tasks and the
//! full-text index writer are process-local. Two server processes against the
//! same database would silently disagree about revocations, split the
//! in-memory token maps, and fight over the index and background jobs. This
//! module makes "one server per data directory" an enforced startup invariant
//! with an OS-level exclusive lock, not just a deployment note.
//!
//! The lock is held by the server process for its whole lifetime (including
//! across an in-place restart) and is released by the operating system when the
//! process exits or crashes — so a stale PID file can never block the next
//! start. The lock file sits beside the SQLite database (the directory is what
//! "the data directory" means for the database), and is empty apart from a
//! best-effort PID note for operators.
//!
//! Short-lived maintenance commands (`adduser`, `gc`, ...) do not take this
//! lock; they are serialized by SQLite and do not run the server's in-memory
//! authentication cache. The lock is what makes the process-local cache in
//! [`crate::repository::auth_cache`] safe: without it, a revocation in one
//! server process would take up to the cache TTL to reach another (AUD-SEC-06).

// The only way to take an OS-level file lock is a direct `flock` / `LockFileEx`
// call; every unsafe block in this module is limited to that primitive.
#![allow(unsafe_code)]

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use infra::config::Config;

/// Name of the lock file inside the database directory.
pub const LOCK_FILE_NAME: &str = ".nanofile.lock";

/// An exclusive OS-level lock on a data directory.
#[derive(Debug)]
pub struct InstanceLock {
    file: File,
    path: PathBuf,
}

impl InstanceLock {
    /// Take the lock for the data directory configured in `config`.
    ///
    /// The directory is the SQLite database's parent when the database is a
    /// file (the normal case); for an in-memory/non-file database the block
    /// directory is used instead, since that is the shared state directory.
    pub fn acquire(config: &Config) -> anyhow::Result<Self> {
        let dir = data_directory(config);
        infra::common::util::ensure_private_dir(&dir).map_err(|error| {
            anyhow::anyhow!(
                "cannot create the data directory {} ({error}); a server process needs \
                 write access to it to acquire the single-instance lock",
                dir.display()
            )
        })?;
        Self::acquire_in(&dir)
    }

    /// Take the lock in an explicit directory (used by tests and callers that
    /// already resolved the data directory).
    pub fn acquire_in(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join(LOCK_FILE_NAME);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| {
                anyhow::anyhow!(
                    "cannot open the data-directory lock file {} ({error})",
                    path.display()
                )
            })?;
        lock_exclusive(&file, &path)?;

        // Best-effort operator hint; failing to write it must not release or
        // invalidate the lock we already hold.
        let _ = file.set_len(0);
        let mut handle = &file;
        let _ = writeln!(handle, "{}", std::process::id());

        Ok(Self { file, path })
    }

    /// Path of the lock file, for startup logging.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // Closing the descriptor releases the lock on every platform; unlock
        // explicitly first so a long-lived File value is tidy.
        unlock(&self.file);
    }
}

/// The directory whose lock represents this installation's shared state.
fn data_directory(config: &Config) -> PathBuf {
    config
        .state_dirs()
        .into_iter()
        .find(|(field, _)| *field == "database.url")
        .map(|(_, dir)| dir)
        .unwrap_or_else(|| config.storage.block_dir.clone())
}

fn already_locked(path: &Path) -> anyhow::Error {
    anyhow::anyhow!(
        "another nanofile instance is already using this data directory (lock file {}); \
         only one server process may run against a data directory at a time",
        path.display()
    )
}

#[cfg(unix)]
fn lock_exclusive(file: &File, path: &Path) -> anyhow::Result<()> {
    use std::os::unix::io::AsRawFd;

    // `flock` locks are tied to this open file description and are dropped when
    // the process exits or crashes, so there is no stale lock to clean up.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::WouldBlock {
        return Err(already_locked(path));
    }
    Err(anyhow::anyhow!(
        "cannot lock the data-directory lock file {} ({error})",
        path.display()
    ))
}

#[cfg(unix)]
fn unlock(file: &File) {
    use std::os::unix::io::AsRawFd;
    unsafe {
        libc::flock(file.as_raw_fd(), libc::LOCK_UN);
    }
}

#[cfg(windows)]
fn lock_exclusive(file: &File, path: &Path) -> anyhow::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    let handle = file.as_raw_handle() as HANDLE;
    let locked = unsafe {
        LockFileEx(
            handle,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            u32::MAX,
            u32::MAX,
            &mut overlapped,
        )
    };
    if locked != 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    // ERROR_LOCK_VIOLATION (33) or ERROR_SHARING_VIOLATION (32): the byte range
    // is already held by another open handle/process.
    if matches!(error.raw_os_error(), Some(32) | Some(33)) {
        return Err(already_locked(path));
    }
    Err(anyhow::anyhow!(
        "cannot lock the data-directory lock file {} ({error})",
        path.display()
    ))
}

#[cfg(windows)]
fn unlock(file: &File) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
    use windows_sys::Win32::System::IO::OVERLAPPED;

    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    let handle = file.as_raw_handle() as HANDLE;
    unsafe {
        UnlockFileEx(handle, 0, u32::MAX, u32::MAX, &mut overlapped);
    }
}
