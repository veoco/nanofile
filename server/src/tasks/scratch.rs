//! Sweep request-private scratch files left behind by a killed request or worker.
//!
//! `{temp_dir}/media_thumbs/`, `ocr/`, `face_scans/` and `staging/` hold files that a
//! request creates and its guard removes when it finishes. A crash or `kill -9` skips
//! the guard, so the startup path sweeps these directories unconditionally before any
//! request can race it (see `main.rs`). Once the server is running, the same
//! directories can grow again when a request is killed; the periodic
//! `ExpiredDataCleanup` pass therefore sweeps them too, but only files older than a
//! grace period: a file inside the grace window may belong to an in-flight decode,
//! face scan or staged upload, and deleting it underneath that request would turn a
//! harmless leftover into a failed operation.

use std::path::Path;
use std::time::SystemTime;

/// Scratch directories under `storage.temp_dir` that are swept periodically.
pub const SCRATCH_DIRS: [&str; 4] = ["media_thumbs", "ocr", "face_scans", "staging"];

/// How long a scratch file is left alone before the periodic sweep may reclaim it.
///
/// Requests finish these files within seconds or minutes; an hour gives a slow
/// decode or upload ample room while still returning abandoned bytes to the disk
/// within one cleanup cycle.
pub const SCRATCH_GRACE_SECS: u64 = 3600;

/// Remove top-level files in the scratch directories whose modification time is
/// strictly older than `older_than`, returning how many were removed.
///
/// Missing directories, unreadable entries and files that cannot be deleted (for
/// example, still open on Windows) are skipped: a leftover costs disk, it must not
/// fail the cleanup pass. Subdirectories are not entered — the scratch layout is
/// flat and request-private.
pub async fn purge_abandoned_scratch(temp_dir: &Path, older_than: SystemTime) -> u64 {
    let mut removed = 0u64;
    for name in SCRATCH_DIRS {
        let directory = temp_dir.join(name);
        let Ok(mut entries) = tokio::fs::read_dir(&directory).await else {
            continue;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let Ok(metadata) = entry.metadata().await else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let Ok(modified) = metadata.modified() else {
                continue;
            };
            if modified < older_than && tokio::fs::remove_file(entry.path()).await.is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn write_with_age(path: &Path, age: Duration) {
        std::fs::write(path, b"scratch").unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
    }

    /// The periodic sweep removes abandoned files from every scratch directory,
    /// keeps files young enough to belong to an in-flight request, ignores
    /// subdirectories and missing directories, and reports the removed count.
    #[tokio::test]
    async fn the_periodic_sweep_removes_only_abandoned_scratch_files() {
        let root = tempfile::tempdir().unwrap();
        let old = Duration::from_secs(2 * SCRATCH_GRACE_SECS);
        let fresh = Duration::from_secs(5);

        for name in SCRATCH_DIRS {
            let dir = root.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            write_with_age(&dir.join("abandoned.bin"), old);
            write_with_age(&dir.join("in-flight.bin"), fresh);
        }
        // A nested directory is not a request file and must stay untouched.
        let nested = root.path().join("ocr").join("keep");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("inner.bin"), b"keep").unwrap();

        let older_than = SystemTime::now() - Duration::from_secs(SCRATCH_GRACE_SECS);
        assert_eq!(purge_abandoned_scratch(root.path(), older_than).await, 4);

        for name in SCRATCH_DIRS {
            let dir = root.path().join(name);
            assert!(
                !dir.join("abandoned.bin").exists(),
                "{name} should have been swept"
            );
            assert!(
                dir.join("in-flight.bin").exists(),
                "{name} kept the file inside the grace window"
            );
        }
        assert!(nested.join("inner.bin").exists());
        assert_eq!(
            purge_abandoned_scratch(root.path(), older_than).await,
            0,
            "a second sweep finds nothing to remove"
        );
        assert_eq!(
            purge_abandoned_scratch(&root.path().join("absent"), older_than).await,
            0,
            "a missing temp directory is not an error"
        );
    }
}
