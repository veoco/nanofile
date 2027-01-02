---
description: Which data written by older releases this server still reads, and when each compatibility layer can be removed.
---
# Upgrade compatibility

Nanofile reads data written by every release since 0.1.0: 0.1.0 is the minimum
supported upgrade source version, and an installation on that floor upgrades to the
current release directly, without intermediate versions and without a manual data
conversion.

The layers below are the upgrade contract, not leftover code: each one keeps an
upgrade or a restore working without a manual conversion. Deleting one requires
first raising the minimum supported upgrade source version in a release note and
updating this page in the same change.

## Layers

| Layer | Old data written by | Where it lives | Removal condition |
|---|---|---|---|
| Legacy flat block layout migration (`blocks/<2hex>/<id>` → per-repository directories), including the `migrate-blocks` CLI | Blocks written by ≤0.1.14, when `blocks/` was a single `blocks/<2hex>/<id>` tree | `server/src/fs/core/block_migration.rs`, the legacy helpers in `infra/src/storage/block_store.rs`, startup in `server/src/main.rs` | Removable when the minimum source version is 0.1.15 or newer. |
| Block-encryption conversion and header-less ciphertext reads, including `convert-blocks` | Plaintext blocks written by ≤0.1.12; header-less ciphertext written by 0.1.13–0.1.14; and a plaintext store is still created while `storage.block_encryption_mode` is `off` | `server/src/fs/core/block_encryption_convert.rs`, `infra/src/storage/encrypting_block_store.rs`, the `lazy` startup window | Remove only together with a store-format decision: it is also how an existing plaintext store is encrypted in place. |
| Range reads that compensate for header-less blocks being reported 6 bytes short | 0.1.13–0.1.14; the pass above converts these stores | `server/src/fs/core/download.rs`, `server/src/http/download.rs` | Removable once every store has run the conversion and `storage.block_encryption_mode` is no longer `off`/`lazy`. |
| Legacy password hashes (`hex(salt):hex(hash)` with no cost) | ≤0.1.14; rehashed lazily on a successful login | `server/src/service/auth/password.rs` | Removable only with a forced password reset for accounts that have not signed in since 0.1.15. |
| Plaintext sync tokens (`enc1:` AEAD prefix added at startup) | ≤0.1.14 | `server/src/repository/sync_token.rs`, startup in `server/src/main.rs` | Removable when the minimum source version is 0.1.15 or newer; the startup pass must stay meanwhile so restoring an old backup still works. |
| Notification signing key derived from a placeholder (`nanofile-notification-secret`) | The v0.1.0 config template | `server/src/main.rs` | Removable when the minimum source version is 0.1.2 or newer. |
| Session fingerprint row missing from `instance_meta` | Not old application data: it is how an upgrade avoids signing everyone out | `server/src/service/auth/session_fingerprint.rs` | Keep unless the session policy changes. |
| Old thumbnail sizes and file-name scheme (DB purge migration + startup cache purge + lazy deletion of `{path}_{size}.png`) | ≤0.1.14 UI and naming | `server/src/service/fs/thumbnail.rs`, `migration/src/m20260918_000002_purge_legacy_thumbnail_sizes.rs`, startup | Removable when the minimum source version is 0.1.15 or newer, or by purging the whole thumbnail cache once. |
| Lock paths stored with a leading `/` (normalized on read, lazily rewritten) | ≤0.1.22 | `server/src/fs/core/lock.rs`, lookups in `server/src/service/fs/file.rs` and `dir.rs` | Removable when the minimum source version is 0.1.23 or newer; lock rows are temporary data, so a one-time normalization would also allow it. |
| Legacy flat file tags (`file_tags(repo_id, file_path, tag_name)`) | 0.1.0–0.1.8; the 0.1.9 tag redesign would otherwise drop them | `migration/src/m20260807_000001_stage_legacy_file_tags.rs` stages the old rows, `migration/src/m20270102_000002_backfill_legacy_file_tags.rs` creates tag definitions and associations | Removable when the minimum source version is 0.1.9 or newer. |
| Activity detail fallback to `activities.detail` JSON (`item_count = 0`) | ≤0.1.22 | `server/src/service/activity/mod.rs` | Removable only after a one-time backfill of `activity_items` ships; the old rows have no other source. |
| Plaintext TOTP seeds (no `totp1:` prefix) | ≤0.1.14 | `infra/src/crypto/totp_encryption.rs` | Removable once a startup rewrite of `user_2fa.totp_secret` exists (the seed rows are the data, so a version floor alone does not help). |
| Plaintext token values (no `enc1:` prefix) | ≤0.1.14 sync tokens, transient SSO (single sign-on) rows, queued mail and saved setting secrets | `infra/src/crypto/token_encryption.rs` | Removable once every value is rewritten at startup; the sync-token pass already covers its half. |
| `notification.accept_legacy_event_tokens` switch (accepts event JSON Web Tokens (JWTs) signed with the undivided root key) | External publishers from v0.1.0–v0.1.9; the switch defaults off | `server/src/notification/handler.rs`, `infra/src/settings/catalog.rs`, `infra/src/config.rs` | Remove after a release that announces it and keeps it off by default. |
| Legacy default config path `./config.toml` | Deployments up to 0.1.18 | `infra/src/config.rs` | Removable when the minimum source version is 0.1.19 or newer and the upgrade guide tells operators to move the file. |
| Renamed settings and configuration keys (config-file keys, environment variables, serde alias, saved-setting rows) | Up to 0.1.19 | `infra/src/config.rs`, `infra/src/settings/mod.rs` (`RENAMED_KEYS`), the rename migrations | Removable when the minimum source version is 0.1.20 or newer (each of the four input layers has its own point). |
| Setup probe that adopts a `data/` directory next to the binary | Deployments that predate the first-run setup page (0.1.19) | `server/src/setup/plan.rs` | Removable when first-run setup no longer needs the hint; low risk either way. |
| Legacy `history.write` capability id | Keys minted 0.1.15–0.1.24, whose stored capability list may still name it | `migration/src/m20261130_000003_strip_retired_capabilities.rs` | **Removed in 0.1.26**: the migration rewrites the stored rows once, so the capability parser is strict again. |

## Kept forever by design

The database migration chain is append-only: a migration that has shipped is never
edited, renamed or removed, including a no-op placeholder such as
`migration/src/m20260604_000003_create_sdoc_comments.rs` and the rename and
data-cleanup migrations. Deleting an applied migration makes sea-orm refuse to open
the database: the version is still recorded in `seaql_migrations`, the file it names
is missing, and every later migration is blocked. A conversion whose input can no
longer exist therefore keeps its migration and loses only the read-side code above.

## Declared widths are not storage limits

SQLite does not enforce `CHAR`/`VARCHAR` lengths, and several long-lived token
columns were declared `char(40)` while their rows hold longer values:

| Table.column | Declared | Actually stored |
|---|---|---|
| `api_tokens.token` | `char(40)` | 64-character SHA-256 hex of the token |
| `s2fa_tokens.token` | `char(40)` | 64-character SHA-256 hex |
| `sync_tokens.token` | `char(40)` | `enc1:` AEAD ciphertext (about 117 characters) |
| `sso_login_tokens.api_token` | `char(40)` | `enc1:` AEAD ciphertext |

Importers, export validators, test fixtures and any future move to a stricter
database must treat these columns as text and accept the actual values; do not
truncate or reject them from the declared width. A migration to a database that
enforces lengths has to widen these columns first. The current application is
unaffected because SQLite stores the full strings.

## Deleted-library trash snapshots

Deleting a library now writes a versioned snapshot of its restorable state
(repository attributes including client-side encryption parameters, members,
tags, stars, metadata and face-scan records) alongside the content archive. A
trash entry created by a release that predates snapshots has no such row.

Restoring such a legacy entry through the API is refused with `409`: the missing
attributes include encryption material, and reconstructing the library with
defaults could silently turn an encrypted library into unreadable plaintext. The
content archive is left intact. Restore the library from a backup, or recover it
with operator tooling after verifying what the old entry contained; a library
deleted after the upgrade gets a snapshot and restores normally.

## Duplicate metadata and thumbnail rows

The metadata and thumbnail tables used to allow duplicate business keys. The
`m20270102_000002_metadata_unique_keys` migration keeps the newest row (the
highest id) for each key — one `metadata_config` row per library, one
`metadata_records` row per library, path and key, and one `thumbnails` row per
library, path and size — and then adds unique indexes. No operator action is
needed. Thumbnail rows written before the content-identity column was added have
an empty `fs_id`; the first request for such a thumbnail regenerates it instead
of serving it.

## What is not upgrade compatibility

- **Seafile protocol compatibility.** The `/api2/` and `/api/v2.1/` surfaces, the
  `/seafhttp` endpoints, the sync wire shapes, and the encrypted-library magic and
  `pwd_hash` are documented separately in [Seafile compatibility](/dev/protocol):
  they are compatibility with other implementations, not with Nanofile's own old
  data.
- **The URL shims added in 0.1.25 and removed in 0.1.26.** They were transition
  spellings for clients, not old data, and they are gone. The removed
  `/avatars/...`, `/api/transfers/blks/...` and
  `/settings/{devices,display-name,language,avatar}/` spellings are listed under
  [behaviour differences](/reference/api/compatibility#behaviour); clients have to
  use the current routes.
- **The inert `blocks/.block_layout` file.** 0.1.26 no longer writes or reads it; it
  is leftover bookkeeping that can be deleted from a data directory.

## How to audit

Each retained layer's entry point carries a
`// Upgrade compatibility: see docs/dev/upgrade-compatibility.md` comment, so

```bash
grep -rn "Upgrade compatibility" server infra
```

lists the code behind the table above. Removing a layer starts with a release note
that raises the minimum supported upgrade source version; the comment and the row go
in the same change, and not before.
