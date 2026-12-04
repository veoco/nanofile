//! At-rest encryption decorator for [`BlockStorageBackend`].
//!
//! The wrapper keeps the trait contract (`read_block` returns the bytes that were
//! written), so every caller is covered; GC only enumerates ids and removes blocks,
//! and the content-addressed id never changes. Ids keep their semantics
//! (`sha1(logical bytes)`, or `sha1(CBC ciphertext)` for client-encrypted repos).
//!
//! Modes: `Off` (plaintext), `On` (encrypt writes, decrypt reads), `Lazy` (writes
//! encrypted, reads accept pre-migration blocks during the window). Ciphertext is
//! either the versioned `NFE1 || key_id` header plus tag or a header-less legacy
//! tag, and a header-less block can also still be pre-encryption plaintext.
//! `decrypt` accepts both ciphertext formats, the tag probe tells legacy ciphertext
//! from plaintext, and reported sizes must derive from the *stored* format or
//! blocks under-report by six bytes.
//!
//! Upgrade compatibility: the header-less and plaintext forms are data written by
//! older releases; see `docs/dev/upgrade-compatibility.md`.

use async_trait::async_trait;
use std::io;

use crate::crypto::block_encryption::{BlockCipher, HEADER_LEN};
use crate::crypto::fs_id::sha1_hex;
use crate::storage::BlockStorageBackend;
use crate::storage::DynBlockStorage;

/// Runtime at-rest encryption mode. Decided once at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BlockEncryptionMode {
    /// Legacy: store bytes as received (plaintext, or client-encrypted CBC).
    #[default]
    Off,
    /// Every newly written block is encrypted; every read is decrypted.
    On,
    /// New writes encrypted; reads accept versioned ciphertext, header-less legacy
    /// ciphertext and pre-encryption plaintext.
    Lazy,
}

impl std::str::FromStr for BlockEncryptionMode {
    type Err = String;

    /// The one parser for the configuration word: the validator and the runtime
    /// mapper both call it, so a value cannot be accepted by one and silently
    /// mapped to `Off` by the other.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "on" => Ok(Self::On),
            "lazy" => Ok(Self::Lazy),
            _ => Err(format!(
                "block_encryption_mode {value:?} is not one of off, on, lazy"
            )),
        }
    }
}

impl std::fmt::Display for BlockEncryptionMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Lazy => "lazy",
        })
    }
}

/// Wraps an inner block store with server-side at-rest encryption.
pub struct EncryptingBlockStore {
    inner: DynBlockStorage,
    cipher: BlockCipher,
    mode: BlockEncryptionMode,
}

impl std::fmt::Debug for EncryptingBlockStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never render the key material (`BlockCipher::Debug` is keyless).
        f.debug_struct("EncryptingBlockStore")
            .field("inner", &self.inner)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl EncryptingBlockStore {
    /// Wrap `inner` in an at-rest-encrypting store.
    pub fn new(inner: DynBlockStorage, cipher: BlockCipher, mode: BlockEncryptionMode) -> Self {
        Self {
            inner,
            cipher,
            mode,
        }
    }

    /// Encrypt-write `data` under the caller-assigned `id`; never re-hashes, since the
    /// caller verified `sha1(data) == id`.
    async fn write_encrypted_with_id(
        &self,
        repo_id: &str,
        id: &str,
        data: &[u8],
    ) -> Result<String, io::Error> {
        let ct = self.encrypt_offload(data.to_vec()).await?;
        self.inner.write_block_with_id(repo_id, id, &ct).await
    }

    /// Read raw bytes and decrypt per `self.mode`: `lazy` treats a tag mismatch as a
    /// legacy plaintext block, `on` treats it as an error.
    async fn read_decrypted(&self, repo_id: &str, id: &str) -> Result<Vec<u8>, io::Error> {
        let raw = self.inner.read_block(repo_id, id).await?;
        self.decrypt_offload(id, raw).await
    }

    /// Encrypt on the blocking pool: AES-GCM-SIV is CPU-bound and would stall the
    /// async worker.
    async fn encrypt_offload(&self, data: Vec<u8>) -> Result<Vec<u8>, io::Error> {
        let cipher = self.cipher.clone();
        tokio::task::spawn_blocking(move || cipher.encrypt(&data))
            .await
            .map_err(|e| io::Error::other(e.to_string()))
    }

    /// Decrypt `raw` on the blocking thread pool, honoring `self.mode`.
    async fn decrypt_offload(&self, id: &str, raw: Vec<u8>) -> Result<Vec<u8>, io::Error> {
        let cipher = self.cipher.clone();
        let mode = self.mode;
        let id = id.to_string();
        tokio::task::spawn_blocking(move || match mode {
            BlockEncryptionMode::Off => Ok(raw),
            BlockEncryptionMode::On => cipher.decrypt(&raw).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "block at-rest decryption failed",
                )
            }),
            // During migration a block may still be plaintext. Decide by **format**, not by a
            // decryption failure: a block carrying `NFE1` that then fails authentication is
            // corrupt, and returning its bytes would defeat the integrity guarantee.
            BlockEncryptionMode::Lazy => {
                if !BlockCipher::looks_encrypted(&raw) {
                    // Header-less: legacy ciphertext or pre-encryption plaintext.
                    // The tag probe over the whole body is the only discriminator;
                    // verbatim would hand a 0.1.13/0.1.14 block back as ciphertext.
                    return match cipher.decrypt(&raw) {
                        Ok(plaintext) => Ok(plaintext),
                        Err(_) if sha1_hex(&raw) == id => Ok(raw),
                        Err(_) => Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "block at-rest decryption failed",
                        )),
                    };
                }
                match cipher.decrypt(&raw) {
                    Ok(plaintext) => Ok(plaintext),
                    Err(_) => {
                        // A block whose header looks versioned but whose body does not
                        // authenticate can be a pre-encryption plaintext that happens to
                        // start with `NFE1` (the format probe cannot tell the two apart for
                        // such content). The block id is `sha1(logical bytes)`, so only
                        // the actual plaintext matches it; a corrupt or tampered
                        // ciphertext cannot. This keeps the integrity guarantee while
                        // making that plaintext readable.
                        if sha1_hex(&raw) == id {
                            tracing::warn!(
                                block_id = %id,
                                "block starts with the at-rest magic but hashes as its own \
                                 plaintext; serving it as legacy plaintext"
                            );
                            Ok(raw)
                        } else {
                            Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "block at-rest decryption failed",
                            ))
                        }
                    }
                }
            }
        })
        .await
        .map_err(|e| io::Error::other(e.to_string()))?
    }
}

#[async_trait]
impl BlockStorageBackend for EncryptingBlockStore {
    async fn has_block(&self, repo_id: &str, block_id: &str) -> bool {
        self.inner.has_block(repo_id, block_id).await
    }

    async fn read_block(&self, repo_id: &str, block_id: &str) -> Result<Vec<u8>, io::Error> {
        self.read_decrypted(repo_id, block_id).await
    }

    async fn read_block_prefix(
        &self,
        repo_id: &str,
        block_id: &str,
        max: usize,
    ) -> Result<Vec<u8>, io::Error> {
        // The leading bytes are the *stored* header, so do not go through `read_decrypted`.
        self.inner.read_block_prefix(repo_id, block_id, max).await
    }

    async fn write_block(&self, repo_id: &str, data: &[u8]) -> Result<String, io::Error> {
        // The id is the sha1 of the *logical* bytes, so encrypt and write under it;
        // delegating to inner `write_block` would key the id on the ciphertext.
        let id = sha1_hex(data);
        self.write_encrypted_with_id(repo_id, &id, data).await
    }

    async fn write_block_with_id(
        &self,
        repo_id: &str,
        block_id: &str,
        data: &[u8],
    ) -> Result<String, io::Error> {
        self.write_encrypted_with_id(repo_id, block_id, data).await
    }

    async fn write_block_with_id_tracked(
        &self,
        repo_id: &str,
        block_id: &str,
        data: &[u8],
    ) -> Result<(String, bool), io::Error> {
        // Encrypt first, then delegate the tracked write so `was_new` reflects whether the
        // ciphertext file was created.
        let ct = self.encrypt_offload(data.to_vec()).await?;
        self.inner
            .write_block_with_id_tracked(repo_id, block_id, &ct)
            .await
    }

    async fn write_block_with_id_force(
        &self,
        repo_id: &str,
        block_id: &str,
        data: &[u8],
    ) -> Result<String, io::Error> {
        // `data` is plaintext, so encrypt and force-write the ciphertext: the trait default
        // would re-enter `write_block_with_id`, which skips an existing block.
        let ct = self.encrypt_offload(data.to_vec()).await?;
        self.inner
            .write_block_with_id_force(repo_id, block_id, &ct)
            .await
    }

    async fn remove_block(&self, repo_id: &str, block_id: &str) -> Result<(), io::Error> {
        self.inner.remove_block(repo_id, block_id).await
    }

    /// Ciphertext and plaintext carry the same id, so a batch delete needs no
    /// translation; forwarding keeps a backend's batch primitive in play.
    async fn remove_blocks(&self, repo_id: &str, block_ids: &[String]) -> Result<u64, io::Error> {
        self.inner.remove_blocks(repo_id, block_ids).await
    }

    /// Logical size of a stored block: must equal `read_block(..).len()`, because clients
    /// derive range/segmented offsets from it and `range_stream` skips by it, so a
    /// systematic error shifts everything after it.
    async fn block_size(&self, repo_id: &str, block_id: &str) -> Result<i64, io::Error> {
        let stored = self.inner.block_size(repo_id, block_id).await?;
        match self.mode {
            // Logical size equals the stored size for legacy plaintext blocks.
            BlockEncryptionMode::Off => Ok(stored),
            // GCM-SIV adds no padding, but the stored overhead differs: versioned ciphertext
            // carries the 6-byte `NFE1 || key_id` header and the 16-byte tag, while older
            // blocks carry only the tag. Decide by the stored header, not the constant.
            BlockEncryptionMode::On => {
                let prefix = self
                    .inner
                    .read_block_prefix(repo_id, block_id, HEADER_LEN)
                    .await?;
                let stored_len = usize::try_from(stored).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "negative stored block size")
                })?;
                let logical = BlockCipher::plaintext_len(&prefix, stored_len).map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "encrypted block shorter than its header and authentication tag",
                    )
                })?;
                i64::try_from(logical)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "block size overflow"))
            }
            // In the migration window a block may be versioned ciphertext, header-less
            // legacy ciphertext, or plaintext. A versioned block is sized from its
            // header alone; a header-less one needs the tag probe, because legacy
            // ciphertext is `TAG_LEN` bytes longer than the plaintext it wraps and
            // plaintext has no overhead at all.
            BlockEncryptionMode::Lazy => {
                let prefix = self
                    .inner
                    .read_block_prefix(repo_id, block_id, HEADER_LEN)
                    .await?;
                if BlockCipher::looks_encrypted(&prefix) {
                    let stored_len = usize::try_from(stored).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "negative stored block size")
                    })?;
                    let logical =
                        BlockCipher::plaintext_len(&prefix, stored_len).map_err(|_| {
                            io::Error::new(
                                io::ErrorKind::InvalidData,
                                "encrypted block shorter than its header and authentication tag",
                            )
                        })?;
                    return i64::try_from(logical).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "block size overflow")
                    });
                }
                // Header-less: the whole body is needed for the tag probe. The
                // conversion pass rewrites both legacy formats to versioned
                // ciphertext, so this cost disappears once the window closes.
                let raw = self.inner.read_block(repo_id, block_id).await?;
                let cipher = self.cipher.clone();
                let id = block_id.to_string();
                let logical = tokio::task::spawn_blocking(move || match cipher.decrypt(&raw) {
                    Ok(plaintext) => Ok(plaintext.len()),
                    Err(_) if sha1_hex(&raw) == id => Ok(raw.len()),
                    Err(_) => Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "block at-rest decryption failed",
                    )),
                })
                .await
                .map_err(|e| io::Error::other(e.to_string()))??;
                i64::try_from(logical)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "block size overflow"))
            }
        }
    }

    /// The stored file's age is unaffected by encryption: header and tag are written in
    /// the same `create`.
    async fn block_modified_secs(
        &self,
        repo_id: &str,
        block_id: &str,
    ) -> Result<Option<i64>, io::Error> {
        self.inner.block_modified_secs(repo_id, block_id).await
    }

    async fn stream_blocks_in_repo(
        &self,
        repo_id: &str,
        tx: tokio::sync::mpsc::Sender<String>,
    ) -> Result<(), io::Error> {
        self.inner.stream_blocks_in_repo(repo_id, tx).await
    }

    async fn convert_legacy_block(&self, repo_id: &str, block_id: &str) -> Result<bool, io::Error> {
        // The header is all that decides the format, and a converted block is what a
        // resumed or repeated pass mostly finds: probing the body made a re-scan read
        // every byte of the store again.
        let prefix = self
            .inner
            .read_block_prefix(repo_id, block_id, HEADER_LEN)
            .await?;
        let looks_versioned = BlockCipher::looks_encrypted(&prefix);
        // A versioned block is already converted — or corrupt. Re-encrypting would launder
        // the corruption into a "valid" block. The exception is plaintext that merely
        // starts with the version magic: its bytes hash to its own id, while a versioned
        // ciphertext's id is the hash of the *plaintext* it wraps, so the check below
        // tells them apart without weakening integrity.
        let raw = self.inner.read_block(repo_id, block_id).await?;
        let cipher = self.cipher.clone();
        let block_id_owned = block_id.to_string();
        let ct = tokio::task::spawn_blocking(move || {
            if looks_versioned {
                // Already converted: leave it alone. If it does not authenticate but
                // hashes to its own id, it is pre-encryption plaintext that merely
                // starts with the version magic; encrypting it is the format change
                // the pass exists for. Anything else is corrupt and must not be
                // laundered into a "valid" block.
                return match cipher.decrypt(&raw) {
                    Ok(_) => None,
                    Err(_) if sha1_hex(&raw) == block_id_owned => Some(cipher.encrypt(&raw)),
                    Err(_) => None,
                };
            }
            // Header-less: either legacy *plaintext* or legacy *ciphertext*. Only the
            // tag probe over the whole body can tell them apart, and it decides what
            // to re-encrypt: a body that decrypts is ciphertext, so its plaintext gets
            // re-encrypted (a format change, not content); anything else is plaintext
            // and is encrypted as-is. Encrypting raw ciphertext would double-encrypt it.
            match cipher.decrypt(&raw) {
                Ok(plaintext) => Some(cipher.encrypt(&plaintext)),
                Err(_) => Some(cipher.encrypt(&raw)),
            }
        })
        .await
        .map_err(|e| io::Error::other(e.to_string()))?;
        let Some(ct) = ct else {
            return Ok(false);
        };
        self.inner
            .write_block_with_id_force(repo_id, block_id, &ct)
            .await?;
        Ok(true)
    }

    async fn list_blocks(&self, repo_id: &str) -> Result<Vec<String>, io::Error> {
        self.inner.list_blocks(repo_id).await
    }

    async fn for_each_block_in_repo(
        &self,
        repo_id: &str,
        f: Box<dyn for<'a> FnMut(&'a str) + Send>,
    ) -> Result<(), io::Error> {
        self.inner.for_each_block_in_repo(repo_id, f).await
    }

    /// Encryption changes a block's length, not when it was written, so the age an
    /// enumeration reports is already the right one.
    async fn for_each_block_with_mtime(
        &self,
        repo_id: &str,
        f: Box<dyn for<'a> FnMut(&'a str, Option<i64>) + Send>,
    ) -> Result<(), io::Error> {
        self.inner.for_each_block_with_mtime(repo_id, f).await
    }

    async fn repo_dirs(&self) -> Result<Vec<(String, std::path::PathBuf)>, io::Error> {
        self.inner.repo_dirs().await
    }

    async fn repo_ids(&self) -> Result<Vec<String>, io::Error> {
        self.inner.repo_ids().await
    }

    async fn remove_repo(&self, repo_id: &str) -> Result<bool, io::Error> {
        self.inner.remove_repo(repo_id).await
    }

    fn invalidate_exists_cache(&self) {
        self.inner.invalidate_exists_cache();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::block_encryption::{MAGIC, TAG_LEN};
    use crate::storage::block_store::BlockStorage;
    use std::sync::Arc;

    /// One parser for the configuration word (validator and runtime mapper share it).
    #[test]
    fn encryption_mode_words_roundtrip() {
        for (word, expected) in [
            ("off", BlockEncryptionMode::Off),
            ("ON", BlockEncryptionMode::On),
            (" lazy ", BlockEncryptionMode::Lazy),
        ] {
            let parsed: BlockEncryptionMode = word.parse().expect("valid word");
            assert_eq!(parsed, expected, "{word:?}");
            assert_eq!(parsed.to_string(), expected.to_string());
        }
        assert!("enabled".parse::<BlockEncryptionMode>().is_err());
    }

    const MASTER: [u8; 32] = [0x42; 32];
    const REPO: &str = "cfcab3e0-9eb4-4c4f-92d0-87db2cd8290d";

    /// Build a raw store plus a decorator in `mode` over it, under a temp dir, so tests
    /// can write legacy plaintext through `raw` and inspect on-disk ciphertext. Returns
    /// the concrete `Arc<BlockStorage>` (which derefs to the raw store and unsize-
    /// coerces to `DynBlockStorage`).
    fn temp_store(
        mode: BlockEncryptionMode,
    ) -> (tempfile::TempDir, EncryptingBlockStore, Arc<BlockStorage>) {
        let dir = tempfile::tempdir().unwrap();
        let blocks = dir.path().join("data").join("blocks");
        std::fs::create_dir_all(&blocks).unwrap();
        let raw = Arc::new(BlockStorage::new(blocks));
        let decorator =
            EncryptingBlockStore::new(raw.clone(), BlockCipher::from_master_key(&MASTER), mode);
        (dir, decorator, raw)
    }

    #[tokio::test]
    async fn on_mode_roundtrip_and_ciphertext_on_disk() {
        let (dir, store, raw) = temp_store(BlockEncryptionMode::On);
        let data = b"secret plaintext block";
        let id = store.write_block(REPO, data).await.unwrap();

        assert_eq!(id, sha1_hex(data));
        assert_eq!(store.read_block(REPO, &id).await.unwrap(), data);

        let on_disk = raw.read_block(REPO, &id).await.unwrap();
        assert!(!on_disk.starts_with(data));

        // Logical block_size is the plaintext length; physical is +16 bytes.
        assert_eq!(
            store.block_size(REPO, &id).await.unwrap(),
            data.len() as i64
        );
        assert_eq!(on_disk.len(), data.len() + TAG_LEN + HEADER_LEN);
        drop(dir);
    }

    /// A preview must get plaintext even though the on-disk block carries a
    /// versioned header: the stored-bytes prefix is not a readable prefix.
    #[tokio::test]
    async fn the_logical_prefix_is_plaintext_not_the_stored_header() {
        for mode in [BlockEncryptionMode::On, BlockEncryptionMode::Lazy] {
            let (dir, store, raw) = temp_store(mode);
            let data = b"plaintext prefix for a preview";
            let id = store.write_block(REPO, data).await.unwrap();
            assert_ne!(raw.read_block(REPO, &id).await.unwrap(), data);

            let prefix = store
                .read_block_prefix_plaintext(REPO, &id, 9)
                .await
                .unwrap();
            assert_eq!(prefix, b"plaintext", "{mode:?}");
            drop(dir);
        }
    }

    #[tokio::test]
    async fn write_block_with_id_preserves_id() {
        let (dir, store, raw) = temp_store(BlockEncryptionMode::On);
        let data = b"caller-verified block";
        let id = sha1_hex(data);
        let returned = store.write_block_with_id(REPO, &id, data).await.unwrap();
        assert_eq!(returned, id);
        assert_eq!(store.read_block(REPO, &id).await.unwrap(), data);
        assert!(
            raw.read_block(REPO, &id).await.unwrap().len() == data.len() + TAG_LEN + HEADER_LEN
        );
        drop((dir, raw));
    }

    /// A pre-encryption plaintext block may begin with the at-rest magic by chance.
    /// The block id is `sha1(logical bytes)`, so a plaintext that hashes to its own
    /// id is served as plaintext instead of being taken for corrupt ciphertext — and
    /// the conversion pass encrypts it instead of skipping it forever.
    #[tokio::test]
    async fn lazy_mode_reads_plaintext_that_starts_with_the_magic() {
        let (dir, store, raw) = temp_store(BlockEncryptionMode::Lazy);
        let legacy: Vec<u8> = [MAGIC.as_slice(), &[0u8, 0u8], b"plain body"].concat();
        let legacy_id = raw.write_block(REPO, &legacy).await.unwrap();
        assert!(BlockCipher::looks_encrypted(&legacy));

        assert_eq!(store.read_block(REPO, &legacy_id).await.unwrap(), legacy);
        assert!(store.convert_legacy_block(REPO, &legacy_id).await.unwrap());
        assert_eq!(store.read_block(REPO, &legacy_id).await.unwrap(), legacy);
        // It is versioned ciphertext now, not the plaintext.
        assert!(BlockCipher::looks_encrypted(
            &raw.read_block(REPO, &legacy_id).await.unwrap()
        ));
        drop(dir);
    }

    /// A real versioned block whose tag no longer authenticates must stay an error:
    /// the sha1 escape hatch only matches plaintext, never tampered ciphertext.
    #[tokio::test]
    async fn lazy_mode_does_not_launder_corrupt_ciphertext() {
        let (dir, store, raw) = temp_store(BlockEncryptionMode::Lazy);
        let data = b"authenticated block".to_vec();
        let id = store.write_block(REPO, &data).await.unwrap();
        let mut on_disk = raw.read_block(REPO, &id).await.unwrap();
        let last = on_disk.len() - 1;
        on_disk[last] ^= 0xff;
        raw.write_block_with_id_force(REPO, &id, &on_disk)
            .await
            .unwrap();

        assert!(store.read_block(REPO, &id).await.is_err());
        assert!(
            !store.convert_legacy_block(REPO, &id).await.unwrap(),
            "a corrupt versioned block must not be re-encrypted into a valid one"
        );
        drop(dir);
    }

    #[tokio::test]
    async fn deterministic_encryption_same_ciphertext() {
        let (dir, store, raw) = temp_store(BlockEncryptionMode::On);
        let data = b"content-addressed dedup".to_vec();
        let id = store.write_block(REPO, &data).await.unwrap();
        let first = raw.read_block(REPO, &id).await.unwrap();

        // Removing the deduped block and rewriting the same content must reproduce the
        // same ciphertext.
        raw.remove_block(REPO, &id).await.unwrap();
        raw.invalidate_exists_cache();
        let id2 = store.write_block(REPO, &data).await.unwrap();
        assert_eq!(id2, id);
        assert_eq!(raw.read_block(REPO, &id).await.unwrap(), first);
        drop(dir);
    }

    #[tokio::test]
    async fn lazy_mode_reads_both_legacy_and_encrypted() {
        let (dir, store, raw) = temp_store(BlockEncryptionMode::Lazy);
        let legacy = b"pre-existing plaintext block".to_vec();
        let legacy_id = raw.write_block(REPO, &legacy).await.unwrap();
        let fresh = b"freshly encrypted block".to_vec();
        let fresh_id = store.write_block(REPO, &fresh).await.unwrap();

        assert_eq!(store.read_block(REPO, &legacy_id).await.unwrap(), legacy);
        assert_eq!(store.read_block(REPO, &fresh_id).await.unwrap(), fresh);
        assert_eq!(
            store.block_size(REPO, &legacy_id).await.unwrap(),
            legacy.len() as i64
        );
        assert_eq!(
            store.block_size(REPO, &fresh_id).await.unwrap(),
            fresh.len() as i64
        );
        drop(dir);
    }

    /// 0.1.13/0.1.14 wrote header-less ciphertext. During the migration window a
    /// header-less block is not necessarily plaintext: returning it verbatim served
    /// ciphertext as file content and sized it as if it carried no tag.
    #[tokio::test]
    async fn lazy_mode_reads_and_sizes_headerless_legacy_ciphertext() {
        let (dir, enc_store, raw) = temp_store(BlockEncryptionMode::On);
        let data = pseudo_block(7, 4096);
        let id = enc_store.write_block(REPO, &data).await.unwrap();
        strip_versioned_header(&raw, &id).await;

        let lazy = EncryptingBlockStore::new(
            raw.clone(),
            BlockCipher::from_master_key(&MASTER),
            BlockEncryptionMode::Lazy,
        );
        assert_eq!(lazy.read_block(REPO, &id).await.unwrap(), data);
        assert_eq!(lazy.block_size(REPO, &id).await.unwrap(), data.len() as i64);
        drop(dir);
    }

    /// A header-less block that neither decrypts nor hashes to its own id is
    /// corrupt; it must be neither served as plaintext nor sized as if it were.
    #[tokio::test]
    async fn lazy_mode_rejects_corrupt_headerless_ciphertext() {
        let (dir, enc_store, raw) = temp_store(BlockEncryptionMode::On);
        let data = pseudo_block(8, 4096);
        let id = enc_store.write_block(REPO, &data).await.unwrap();
        strip_versioned_header(&raw, &id).await;
        let mut corrupted = raw.read_block(REPO, &id).await.unwrap();
        corrupted[0] ^= 0xFF;
        raw.write_block_with_id_force(REPO, &id, &corrupted)
            .await
            .unwrap();
        raw.invalidate_exists_cache();

        let lazy = EncryptingBlockStore::new(
            raw.clone(),
            BlockCipher::from_master_key(&MASTER),
            BlockEncryptionMode::Lazy,
        );
        assert!(lazy.read_block(REPO, &id).await.is_err());
        assert!(
            lazy.block_size(REPO, &id).await.is_err(),
            "a corrupt header-less block must not be sized as plaintext"
        );
        drop(dir);
    }

    #[tokio::test]
    async fn on_mode_tamper_detected() {
        let (dir, store, raw) = temp_store(BlockEncryptionMode::On);
        let data = b"tamper me".to_vec();
        let id = store.write_block(REPO, &data).await.unwrap();

        let mut ct = raw.read_block(REPO, &id).await.unwrap();
        ct[0] ^= 0xFF;
        raw.remove_block(REPO, &id).await.unwrap();
        raw.write_block_with_id(REPO, &id, &ct).await.unwrap();

        // In `on` mode a tampered block is a hard read error.
        assert!(store.read_block(REPO, &id).await.is_err());
        drop((dir, store));
    }

    /// Sizing a versioned block must not decrypt it: the header and the stored
    /// length already determine the logical size. A corrupted body makes a read
    /// fail, which proves the size came from the header and not the plaintext.
    #[tokio::test]
    async fn lazy_block_size_does_not_decrypt_versioned_blocks() {
        let (dir, store, raw) = temp_store(BlockEncryptionMode::Lazy);
        let data = b"size comes from the header".to_vec();
        let id = store.write_block(REPO, &data).await.unwrap();

        let mut ciphertext = raw.read_block(REPO, &id).await.unwrap();
        let last = ciphertext.len() - 1;
        ciphertext[last] ^= 0xFF;
        raw.remove_block(REPO, &id).await.unwrap();
        raw.write_block_with_id(REPO, &id, &ciphertext)
            .await
            .unwrap();

        assert!(
            store.read_block(REPO, &id).await.is_err(),
            "the corrupted body must fail authentication"
        );
        assert_eq!(
            store.block_size(REPO, &id).await.unwrap(),
            data.len() as i64
        );
        drop(dir);
    }

    #[tokio::test]
    async fn lazy_mode_untampered_reads_plaintext_and_encrypted() {
        let (dir, store, _raw) = temp_store(BlockEncryptionMode::Lazy);
        let data = b"lazy plaintext block".to_vec();
        let id = store.write_block(REPO, &data).await.unwrap();
        assert_eq!(store.read_block(REPO, &id).await.unwrap(), data);
        drop(dir);
    }

    #[tokio::test]
    async fn on_mode_short_block_size_is_error() {
        let (dir, _store, raw) = temp_store(BlockEncryptionMode::Off);
        let short = b"tiny".to_vec();
        let id = raw.write_block(REPO, &short).await.unwrap();
        raw.invalidate_exists_cache();

        let on_store = EncryptingBlockStore::new(
            raw,
            BlockCipher::from_master_key(&MASTER),
            BlockEncryptionMode::On,
        );
        assert!(on_store.block_size(REPO, &id).await.is_err());
        drop(dir);
    }

    /// Deterministic pseudo-random bytes (no `rand`); `seed` keeps blocks distinct so
    /// dedup cannot collapse the fixture.
    fn pseudo_block(seed: u64, len: usize) -> Vec<u8> {
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15 ^ seed.wrapping_mul(0x9E37_79B9);
        (0..len)
            .map(|_| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (x >> 33) as u8
            })
            .collect()
    }

    /// Rewrite a stored block in the pre-`NFE1` header-less format: the same GCM-SIV
    /// body without the 6-byte header.
    async fn strip_versioned_header(raw: &BlockStorage, id: &str) {
        let stored = raw.read_block(REPO, id).await.unwrap();
        assert_eq!(&stored[..4], MAGIC.as_slice(), "fixture must be versioned");
        raw.write_block_with_id_force(REPO, id, &stored[HEADER_LEN..])
            .await
            .unwrap();
        raw.invalidate_exists_cache();
    }

    #[tokio::test]
    async fn on_mode_sizes_headerless_legacy_blocks_by_the_tag_only() {
        let (dir, store, raw) = temp_store(BlockEncryptionMode::On);
        let data = pseudo_block(1, 4096);
        let id = store.write_block(REPO, &data).await.unwrap();
        strip_versioned_header(&raw, &id).await;

        // Still readable: `decrypt` accepts the header-less legacy format.
        assert_eq!(store.read_block(REPO, &id).await.unwrap(), data);
        // Sizing follows the *stored* format; subtracting the versioned overhead
        // under-reported legacy blocks by 6 bytes and shifted segmented downloads.
        assert_eq!(
            store.block_size(REPO, &id).await.unwrap(),
            data.len() as i64
        );
        drop(dir);
    }

    /// The property the incident violated: block-list sizes must sum to the logical file
    /// size for mixed versioned and legacy blocks, and equal `read_block(..).len()`.
    #[tokio::test]
    async fn on_mode_reported_sizes_sum_to_the_logical_file_size_for_mixed_formats() {
        let (dir, store, raw) = temp_store(BlockEncryptionMode::On);
        let plaintexts: Vec<Vec<u8>> = [4096usize, 8192, 8192, 2048]
            .iter()
            .enumerate()
            .map(|(seed, len)| pseudo_block(seed as u64 + 1, *len))
            .collect();
        let mut ids = Vec::new();
        for data in &plaintexts {
            ids.push(store.write_block(REPO, data).await.unwrap());
        }
        // The first three blocks predate the versioned header (three skipped legacy blocks
        // produced an 18-byte gap); the last was written by the current build.
        for id in &ids[..3] {
            strip_versioned_header(&raw, id).await;
        }

        let mut total = 0i64;
        for (id, data) in ids.iter().zip(&plaintexts) {
            let size = store.block_size(REPO, id).await.unwrap();
            assert_eq!(
                size as usize,
                store.read_block(REPO, id).await.unwrap().len(),
                "block_size must equal read_block(..).len()"
            );
            assert_eq!(size, data.len() as i64);
            total += size;
        }
        assert_eq!(
            total,
            plaintexts.iter().map(|d| d.len() as i64).sum::<i64>()
        );
        drop(dir);
    }

    /// A header-less *ciphertext* block converted to the versioned format keeps its
    /// plaintext; encrypting the on-disk bytes would double-encrypt and serve garbage.
    #[tokio::test]
    async fn convert_legacy_ciphertext_keeps_the_plaintext_and_adds_the_header() {
        let (dir, store, raw) = temp_store(BlockEncryptionMode::On);
        let data = pseudo_block(11, 1024);
        let id = store.write_block(REPO, &data).await.unwrap();
        strip_versioned_header(&raw, &id).await;
        assert_eq!(
            raw.read_block(REPO, &id).await.unwrap().len(),
            data.len() + TAG_LEN
        );

        assert!(store.convert_legacy_block(REPO, &id).await.unwrap());
        // Format change only: same plaintext, same id, versioned bytes on disk.
        assert_eq!(store.read_block(REPO, &id).await.unwrap(), data);
        let stored = raw.read_block(REPO, &id).await.unwrap();
        assert_eq!(&stored[..4], MAGIC.as_slice());
        assert_eq!(stored.len(), data.len() + HEADER_LEN + TAG_LEN);
        // Idempotent: an already-versioned block is left alone.
        assert!(!store.convert_legacy_block(REPO, &id).await.unwrap());
        drop(dir);
    }

    /// Legacy *plaintext* is encrypted exactly once.
    #[tokio::test]
    async fn convert_legacy_plaintext_encrypts_it_once() {
        let (dir, store, raw) = temp_store(BlockEncryptionMode::On);
        let data = pseudo_block(13, 512);
        let id = raw.write_block(REPO, &data).await.unwrap();
        raw.invalidate_exists_cache();

        assert!(store.convert_legacy_block(REPO, &id).await.unwrap());
        assert_eq!(store.read_block(REPO, &id).await.unwrap(), data);
        let stored = raw.read_block(REPO, &id).await.unwrap();
        assert_eq!(&stored[..4], MAGIC.as_slice());
        assert_eq!(stored.len(), data.len() + HEADER_LEN + TAG_LEN);
        drop(dir);
    }

    /// A block shorter than the versioned header cannot carry one; the header read hands
    /// back fewer bytes than asked for, and the plaintext path must still take it.
    #[tokio::test]
    async fn convert_handles_a_block_shorter_than_the_header() {
        let (dir, store, raw) = temp_store(BlockEncryptionMode::Lazy);
        let data = b"hi".to_vec();
        let id = raw.write_block(REPO, &data).await.unwrap();
        raw.invalidate_exists_cache();

        assert!(store.convert_legacy_block(REPO, &id).await.unwrap());
        assert_eq!(store.read_block(REPO, &id).await.unwrap(), data);
        let stored = raw.read_block(REPO, &id).await.unwrap();
        assert_eq!(&stored[..4], MAGIC.as_slice());
        assert_eq!(stored.len(), data.len() + HEADER_LEN + TAG_LEN);
        drop(dir);
    }
}
