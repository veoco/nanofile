//! Streaming ZIP helpers shared by the zip-task handler and the shared-link
//! directory view.

use futures::StreamExt;
use futures::io::AsyncWriteExt;
use std::sync::{Arc, OnceLock};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::io::ReaderStream;

use async_zip::tokio::write::ZipFileWriter;
use async_zip::{Compression, ZipEntryBuilder};

use crate::fs::core::tree::{
    read_fs_dir_data, read_fs_dir_data_batch, read_fs_file_data_batch, resolve_fs_id,
};
use crate::repository::Repositories;
use base::error::AppError;
use base::sanitize::validate_filename;
use infra::common::{EMPTY_SHA1, S_IFDIR};

/// Whether a stored dirent name may become a ZIP entry component.
///
/// Directory objects are validated when they arrive, but a tree written before
/// those checks existed (or by an older build) may still hold `a/b`, `..` or a
/// control character. Embedding such a name in an archive lets the extractor on
/// the client side write outside the target directory (Zip Slip), so the ZIP
/// walker re-checks every name it turns into an entry and skips the bad ones.
///
/// The check is about archive safety only, not about the stricter new-name rule
/// (`: * ? |`, trailing dot): an existing entry with such a name predates that
/// rule, is still addressable, and must be exported rather than silently dropped
/// from every archive.
fn is_usable_entry_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
        && name.len() <= base::sanitize::MAX_FILENAME_LEN
}

pub struct ZipFileEntry {
    /// Path within the zip archive (e.g. `"myfolder/file.txt"`).
    pub path_in_zip: String,
    pub block_ids: Vec<String>,
    /// Uncompressed size in bytes.
    pub size: i64,
}

/// Limits applied while collecting the file list for a zip archive.
#[derive(Clone, Copy)]
pub struct ZipLimits {
    /// Max files to include in one archive (0 = unlimited).
    pub max_entries: u64,
    /// Max total uncompressed bytes in one archive (0 = unlimited).
    pub max_bytes: u64,
}

fn check_zip_limits(entries: usize, total_bytes: u64, limits: ZipLimits) -> Result<(), AppError> {
    if limits.max_entries > 0 && entries as u64 >= limits.max_entries {
        return Err(AppError::TooManyRequests);
    }
    if limits.max_bytes > 0 && total_bytes > limits.max_bytes {
        return Err(AppError::TooManyRequests);
    }
    Ok(())
}

/// Cap on concurrent ZIP generation: each stream runs a deflate-heavy writer
/// plus block reads, so a flood could saturate CPU and disk. Callers queue on
/// the semaphore; the permit is released when the writer task finishes.
const MAX_CONCURRENT_ZIPS: usize = 2;

static ZIP_CONCURRENCY: OnceLock<Arc<Semaphore>> = OnceLock::new();

fn zip_semaphore() -> &'static Arc<Semaphore> {
    ZIP_CONCURRENCY.get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_ZIPS)))
}

/// Acquire a permit covering the full zip lifecycle (tree collection + zipping).
///
/// Callers must acquire it *before* `collect_*_entries`, so the recursive DB
/// traversal is gated too; acquiring queues rather than rejects.
pub async fn acquire_zip_permit() -> Result<OwnedSemaphorePermit, AppError> {
    zip_semaphore()
        .clone()
        .acquire_owned()
        .await
        .map_err(|e| AppError::Internal(format!("zip concurrency gate failed: {e}")))
}

/// Recursively collect all files under `dir_path`, prefixing entries with
/// `zip_prefix`.
pub async fn collect_dir_entries(
    repos: &Repositories,
    repo_id: &str,
    root_fs_id: &str,
    dir_path: &str,
    zip_prefix: &str,
    limits: ZipLimits,
) -> Result<Vec<ZipFileEntry>, AppError> {
    let dir_id = if dir_path == "/" {
        root_fs_id.to_string()
    } else {
        resolve_fs_id(repos, repo_id, root_fs_id, dir_path)
            .await
            .map_err(|e| AppError::NotFound(format!("Path not found: {e}")))?
    };

    let mut entries = Vec::new();
    let mut total_bytes: u64 = 0;
    // Level frontier: file ids are batched per level, so traversal costs
    // O(depth) queries instead of one per directory.
    let mut frontier: Vec<(String, String)> = vec![(dir_id, zip_prefix.to_string())];
    let mut pending_files: Vec<(String, String)> = Vec::new();

    let mut guard = crate::fs::core::traversal::TreeGuard::new();
    while !frontier.is_empty() {
        guard.enter_level()?;
        guard.visit(frontier.len())?;
        // Bail out before the next batched query once the entry cap is
        // exceeded, bounding both DB traversal and pending-file memory.
        if limits.max_entries > 0 && pending_files.len() as u64 >= limits.max_entries {
            return Err(AppError::TooManyRequests);
        }

        let ids: Vec<String> = frontier
            .iter()
            .map(|(fs_id, _)| fs_id.clone())
            .filter(|id| id != EMPTY_SHA1)
            .collect();
        let dir_map = read_fs_dir_data_batch(repos, repo_id, &ids).await?;
        let mut next: Vec<(String, String)> = Vec::new();

        for (fs_id, prefix) in &frontier {
            // Missing/EMPTY dirs are absent from the batch map → skip.
            let Some(dir_data) = dir_map.get(fs_id) else {
                continue;
            };

            for dirent in &dir_data.dirents {
                // Skip a tree entry whose name cannot be a single safe path
                // component (`../x`, `a/b`, a control character): it must not
                // reach the archive, neither as a file nor as a directory walk.
                if !is_usable_entry_name(&dirent.name) {
                    tracing::warn!(
                        repo_id,
                        name = %dirent.name,
                        "skipping a zip entry whose stored name is invalid"
                    );
                    continue;
                }

                let is_dir = dirent.mode & S_IFDIR != 0;
                let entry_path = if prefix.is_empty() {
                    dirent.name.clone()
                } else {
                    format!("{prefix}/{}", dirent.name)
                };

                if is_dir {
                    next.push((dirent.id.clone(), entry_path));
                } else {
                    pending_files.push((dirent.id.clone(), entry_path));
                }
            }
        }

        frontier = next;
    }

    if !pending_files.is_empty() {
        let file_ids: Vec<String> = pending_files.iter().map(|(id, _)| id.clone()).collect();
        let file_map = read_fs_file_data_batch(repos, repo_id, &file_ids).await?;
        for (fs_id, entry_path) in pending_files {
            if let Some(file_data) = file_map.get(&fs_id) {
                entries.push(ZipFileEntry {
                    path_in_zip: entry_path,
                    block_ids: file_data.block_ids.clone(),
                    size: file_data.size,
                });
                total_bytes = total_bytes.saturating_add(file_data.size.max(0) as u64);
            }
        }
    }

    check_zip_limits(entries.len(), total_bytes, limits)?;
    Ok(entries)
}

/// Collect files for the named dirents under `parent_dir`; a directory name
/// includes its whole subtree.
pub async fn collect_selected_entries(
    repos: &Repositories,
    repo_id: &str,
    root_fs_id: &str,
    parent_dir: &str,
    dirents: &[String],
    limits: ZipLimits,
) -> Result<Vec<ZipFileEntry>, AppError> {
    let parent_dir_id = resolve_fs_id(repos, repo_id, root_fs_id, parent_dir)
        .await
        .map_err(|e| AppError::NotFound(format!("Parent dir not found: {e}")))?;

    let dir_data = read_fs_dir_data(repos, repo_id, &parent_dir_id)
        .await
        .map_err(|e| AppError::NotFound(format!("Not a directory: {e}")))?;

    let mut all_files = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut pending_files: Vec<(String, String)> = Vec::new();

    for name in dirents {
        // The names in this request are client-supplied and name a *new* selection:
        // a traversal sequence, a control character or a name the platform cannot
        // store is a bad request, not a missing entry. The stored-tree walk below
        // stays lenient because a library may already contain names an older
        // release accepted; a whole-directory archive is a read-only export and
        // must not fail on them.
        if validate_filename(name).is_err() {
            return Err(AppError::BadRequest(format!(
                "invalid entry name: {name:?}"
            )));
        }

        let entry = dir_data
            .dirents
            .iter()
            .find(|d| d.name == *name)
            .ok_or_else(|| AppError::NotFound(format!("Entry not found: {name}")))?;

        let is_dir = entry.mode & S_IFDIR != 0;

        if is_dir {
            // Whole subtree: limits apply to it and to the aggregate below.
            let dir_path = if parent_dir == "/" {
                format!("/{name}")
            } else {
                format!("{parent_dir}/{name}")
            };
            let sub_files =
                collect_dir_entries(repos, repo_id, root_fs_id, &dir_path, name, limits).await?;
            for f in &sub_files {
                total_bytes = total_bytes.saturating_add(f.size.max(0) as u64);
            }
            all_files.extend(sub_files);
        } else {
            pending_files.push((entry.id.clone(), name.clone()));
        }

        // Re-check the aggregate budget on **every** iteration: each directory
        // name expands to a full subtree, so a post-loop check alone would let
        // memory grow without bound.
        check_zip_limits(all_files.len() + pending_files.len(), total_bytes, limits)?;
    }

    if !pending_files.is_empty() {
        let file_ids: Vec<String> = pending_files.iter().map(|(id, _)| id.clone()).collect();
        let file_map = read_fs_file_data_batch(repos, repo_id, &file_ids).await?;
        for (fs_id, name) in pending_files {
            let file_data = file_map
                .get(&fs_id)
                .ok_or_else(|| AppError::NotFound(format!("File data not found: {name}")))?;
            all_files.push(ZipFileEntry {
                path_in_zip: name,
                block_ids: file_data.block_ids.clone(),
                size: file_data.size,
            });
            total_bytes = total_bytes.saturating_add(file_data.size.max(0) as u64);
        }
    }

    check_zip_limits(all_files.len(), total_bytes, limits)?;
    Ok(all_files)
}

/// Stream a zip archive over an HTTP response body.
///
/// A `tokio::io::duplex` pipe connects the writer to the response body.
/// `async_zip` uses **data descriptors** (streaming mode), so no seeking back
/// is needed: the local header has zero CRC/size and the real values follow
/// the data. Blocks are read and decrypted with bounded concurrency by
/// [`stream_blocks`](crate::fs::core::stream_blocks) and written per entry in
/// order (the ZIP writer is single-threaded).
pub fn stream_zip(
    repo_id: String,
    block_store: infra::storage::DynBlockStorage,
    files: Vec<ZipFileEntry>,
    enc_key: Option<(Vec<u8>, Vec<u8>)>,
    permit: OwnedSemaphorePermit,
) -> impl futures::Stream<Item = Result<bytes::Bytes, std::io::Error>> {
    let (duplex_writer, duplex_reader) = tokio::io::duplex(64 * 1024);

    tokio::spawn(async move {
        // Holding the permit inside the writer task is what keeps
        // `MAX_CONCURRENT_ZIPS` honest: the deflate work and every block read run
        // here, after the handler's tree walk has released the semaphore permit it
        // took. Naming it here (rather than in the parameter list) is the whole
        // point: an unused `_permit` is dropped when this function returns.
        let _permit = permit;
        let mut zip = ZipFileWriter::with_tokio(duplex_writer);

        for entry in &files {
            let builder =
                ZipEntryBuilder::new(entry.path_in_zip.clone().into(), Compression::Deflate);

            // Streaming entry: data-descriptor mode, CRC-32 and sizes in the
            // local header stay zero and are written afterwards.
            let mut entry_writer = zip
                .write_entry_stream(builder)
                .await
                .map_err(|e| std::io::Error::other(e.to_string()))?;

            // Read + decrypt with bounded concurrency and write in order;
            // stream_blocks buffers so disk I/O and decryption overlap.
            let mut blocks = Box::pin(crate::fs::core::stream_blocks(
                repo_id.clone(),
                entry.block_ids.clone(),
                block_store.clone(),
                enc_key.clone(),
            ));
            while let Some(data) = blocks.next().await {
                let data = data?;
                entry_writer.write_all(&data).await?;
            }

            // Closing writes the data descriptor (CRC-32 and sizes) after
            // the data.
            entry_writer
                .close()
                .await
                .map_err(|e| std::io::Error::other(e.to_string()))?;
        }

        zip.close()
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;

        Ok::<(), std::io::Error>(())
    });

    crate::http::download::with_body_idle_timeout(ReaderStream::new(duplex_reader))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use infra::storage::{BlockStorageBackend, DynBlockStorage};

    /// In-memory store holding one incompressible block, so the zip writer cannot
    /// finish into a 64 KiB pipe before the reader consumes it.
    #[derive(Debug)]
    struct MockStore {
        data: Vec<u8>,
    }

    #[async_trait::async_trait]
    impl BlockStorageBackend for MockStore {
        async fn has_block(&self, _repo_id: &str, _block_id: &str) -> bool {
            true
        }
        async fn read_block(
            &self,
            _repo_id: &str,
            _block_id: &str,
        ) -> Result<Vec<u8>, std::io::Error> {
            Ok(self.data.clone())
        }
        async fn write_block(
            &self,
            _repo_id: &str,
            _data: &[u8],
        ) -> Result<String, std::io::Error> {
            unimplemented!()
        }
        async fn remove_block(
            &self,
            _repo_id: &str,
            _block_id: &str,
        ) -> Result<(), std::io::Error> {
            unimplemented!()
        }
        async fn block_size(&self, _repo_id: &str, _block_id: &str) -> Result<i64, std::io::Error> {
            Ok(self.data.len() as i64)
        }
        async fn list_blocks(&self, _repo_id: &str) -> Result<Vec<String>, std::io::Error> {
            unimplemented!()
        }
    }

    fn pseudo_random_bytes(len: usize) -> Vec<u8> {
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state & 0xff) as u8
            })
            .collect()
    }

    /// The permit must be held for the writer task's whole life, not dropped when
    /// `stream_zip` returns: the deflate pass and every block read happen after
    /// that point, so an uncaptured permit means `MAX_CONCURRENT_ZIPS` bounds
    /// nothing.
    #[tokio::test]
    async fn the_zip_writer_holds_its_permit_until_the_stream_is_consumed() {
        let data = pseudo_random_bytes(512 * 1024);
        let size = data.len() as i64;
        let store: DynBlockStorage = Arc::new(MockStore { data });
        let files = vec![ZipFileEntry {
            path_in_zip: "big.bin".to_string(),
            block_ids: vec!["b1".to_string()],
            size,
        }];

        // Take both global slots: the writer keeps one, this test keeps the other,
        // so a third acquisition succeeds only if the writer dropped its permit.
        let writer_permit = acquire_zip_permit().await.expect("zip permit");
        let held = acquire_zip_permit().await.expect("second zip permit");
        let mut stream = Box::pin(stream_zip(
            "permit-repo".to_string(),
            store,
            files,
            None,
            writer_permit,
        ));

        // The writer task is now blocked on the full duplex pipe and must still
        // hold the permit the handler handed over.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), acquire_zip_permit())
                .await
                .is_err(),
            "the writer task must hold the zip permit while the stream is unfinished"
        );

        while let Some(chunk) = stream.next().await {
            chunk.expect("zip chunk");
        }
        drop(held);
        let _permit = tokio::time::timeout(std::time::Duration::from_secs(5), acquire_zip_permit())
            .await
            .expect("the permit must be released when the writer task ends")
            .expect("zip permit");
    }
}
