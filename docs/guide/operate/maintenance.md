---
description: Logs, garbage collection, the search index and block verification.
---
# Maintenance

**Who this is for:** operators doing routine maintenance. **Before you start:** you can stop the service and read its log.

The part you reach for in day-to-day running: reading the log, making disk space
actually come back, rebuilding the index, verifying blocks, and where to look
first when something misbehaves.

## Logs

`[logging]` decides where the log goes and how much of it is kept:

| Key | Effect |
|---|---|
| `logging.level` | the log level. |
| `logging.file_enabled` | write to a file instead of stdout. |
| `logging.file` | the log file path. |
| `logging.max_file_size_mb` | the cap on a single log file. |
| `logging.max_backups` | how many older files are kept. |

**The default is chosen for you**: desktop (tray) runs log to a file, headless
runs log to stdout. A desktop run also records the resolved path back into
`[logging] file`, so every later start uses the same file. A Windows service has
no desktop, and logs next to the binary in `nanofile.log`.

**Level and file caps are "needs a full process restart"**: they are decided
before the process starts, and the in-place "Restart server" button in the admin
console does not redo that step. Only stopping and starting the process applies
them.

Running in the background sends the log to stdout, so read it with
`journalctl -u nanofile -f` (systemd) or the container log; see
[Running in the background](/guide/deploy/running-in-background).

## Garbage collection

Garbage collection is **off by default** (`gc.enabled = false`): until it is
enabled, nothing is reclaimed and total disk usage only grows. With it on,
deleting a file does **not** hand the disk back immediately: a block is collected
on the next GC run only when no commit references it any more **and** it is older
than `gc.min_block_age_secs`:

| Key | Effect |
|---|---|
| `gc.enabled` | whether garbage collection runs (default `false`). |
| `gc.interval_hours` | how often it runs. |
| `gc.mode` | how a pass finds orphaned blocks: `audit` lists every library and diffs it against what its retained commits reference; `incremental` deletes only what history pruning just orphaned and needs no listing. |
| `gc.pending_ttl_hours` | how long a block an upload wrote but never committed is kept. `0` disables the block sweep. Otherwise it must be at least `storage.temp_upload_ttl_hours`; when that is `0` (resumable uploads never expire) it must be `0` too — the settings page rejects any combination that breaks either rule, and a start from a mismatched file logs a validation warning. With the sweep off, those blocks wait for an audit, and the ledger rows are still dropped after 30 days. |
| `gc.audit_interval_hours` | in `incremental` mode, how often each library's own full audit is due. A pass audits the libraries whose turn has come and prunes the rest incrementally. `0` disables the automatic audit. |
| `gc.min_block_age_secs` | how long a block must exist before an audit pass may delete it — the buffer for a block that was just uploaded and is not referenced yet. `incremental` passes do not need it because their plan is already filtered against the upload ledger. |

`audit` is the default mode: every pass lists every library and diffs it against
what its retained commits reference, so blocks a crashed upload left behind are
found in the same pass. It costs one listing per library per run.

`incremental` exists for storage backends where a listing is charged per request.
It prunes history and removes the prefix of a library that no longer exists without
listing. Uncommitted blocks are not lost either: an upload's blocks are recorded in
the upload ledger when they are written, and the ledger sweep runs in both modes,
so a restart in the middle of an upload does not hide them from the next pass; they
are collected once `gc.pending_ttl_hours` has passed without a commit. Each library
is also fully audited every `gc.audit_interval_hours`, so other unreachable blocks
are collected within one audit period.

Two protections apply to every pass:

- A library with write activity in the last hour is skipped for that pass — the
  scheduled job and a manual `nanofile gc` both read the upload ledger for that
  signal, so a separate process applies the same protection.
- A library whose stored objects cannot be read, or whose retained history
  references objects that are not stored yet, is skipped and reported while the
  rest of the pass continues.

Run `nanofile gc --dry-run` to see what a pass would remove without touching
anything.

Library history retention (`history_limit` and `history_ttl_days`) is applied
during GC passes. While collection is off, old commits and file versions are
kept even when a library's retention policy would otherwise prune them, and
deleting a file or library does not free disk until collection runs. Deleted
files and deleted libraries have **no automatic expiry**: they remain until the
trash is emptied, the library itself is purged, or an operator removes them
explicitly after a backup. The activity feed is different: it is pruned after 90
days (see [Scheduled cleanup](#scheduled-cleanup)).

All six are **"needs a restart"** rows: the **Restart server** button in the
settings page header applies them at once, because it rebuilds the settings
table, the caches and the background tasks in place. The rows that genuinely need
a full process restart are a different set (log level, log caps, tray), see
[Configuration](/guide/configure/configuration).

## Scheduled cleanup {#scheduled-cleanup}

Not everything is garbage collection. **Expired data cleanup** runs every hour as
a registered task and removes records whose only purpose has an expiry date:
expired account and handoff tokens, unverified accounts older than 14 days,
expired share and upload links, stale file locks, activity older than 90 days,
abandoned temporary uploads and leftover request scratch. Its run message names
how many of each it removed. A **Zip download cleanup** task removes expired
archive download tokens separately.

- **Activity** is recent history, not an audit log: summaries older than 90 days
  are deleted together with their detail rows, and deleting a user or a library
  removes their events from every feed at once. See
  [Web interface](/guide/use/web-interface).
- **Temporary uploads** are reclaimed after `storage.temp_upload_ttl_hours`;
  `0` disables that sweep, so in-flight resumable uploads never expire.
- **Scratch files** are request-private working files under `storage.temp_dir`:
  `media_thumbs/`, `ocr/`, `face_scans/` and `staging/`. A start sweeps all four
  unconditionally, and the hourly cleanup removes any file there older than one
  hour (younger ones may belong to a request still in flight).
- **Thumbnail cache** entries are not a cleanup task: they are keyed by the
  source file object's `fs_id` and removed or invalidated with the entry they
  belong to, and a library moved to trash or purged loses its thumbnail cache
  directory. The rest of `thumbnails/` is a rebuildable cache.

## The search index

| Key | Effect |
|---|---|
| `index.enabled` | whether full-text indexing runs. Off means search matches names only. |
| `index.index_dir` | the index directory. |
| `index.backfill_enabled` | whether existing content is backfilled into the index. |

These three are **"needs a restart"** rows as well, so the restart button applies
them.

A single file or a selection can be re-indexed from the web interface: the
**re-index** button in the details drawer, or the bulk **re-index** when several
entries are selected. `POST /api/reindex/` rebuilds a single library: its body is
`{"repo_id": ...}` and only the library owner or an administrator may call it.
There is no whole-site endpoint; rebuild each library in turn, or set
`index.backfill_enabled` and restart the server to backfill every library.

Search reads the index first: filenames, directories and extracted text all come
from it, with a bounded tree walk only as the fallback while an upload's pending
document or the first backfill pass is not there yet. A file whose name is missing
from results is usually waiting for that pass; a file whose content is missing has
not been extracted (check the sandbox) or was recorded as unsupported. Rows marked
**Approximate match** mean the exact query missed but the OCR-tolerant fallback
found a near spelling; if even those are absent, the OCR text may be too garbled to
match.

Indexing depends on document extraction inside the sandbox (PDF, Office, images,
…). While the sandbox is off, documents are not indexed — they are recorded as
retryable and picked up once it is back on. See [Sandbox](/guide/admin/sandbox).

Image and scanned-PDF text is a separate opt-in (`[ocr] enabled`): its text
joins the same documents, so a content search finds the words in a picture or a
scan page. Enabling OCR later re-examines images and PDFs that were previously
skipped, without rebuilding the document part of the index; a mixed PDF already
indexed through its text layer needs a re-index to add its scan pages. Disabling
it stops new OCR but leaves existing text until the repository is re-indexed.
See [Text in images and PDFs](/guide/use/ocr).

## Block and directory verification

`verify-blocks` and `verify-dir-order` are **read-only by default** and only write
with `--repair`. `migrate-blocks` is the opposite: it migrates straight away, and
only `--dry-run` makes it report without writing:

| Command | When to use it |
|---|---|
| `nanofile verify-blocks` | when you suspect block damage (disk errors, an interrupted copy, or after a restore). It checks each block against its SHA-1 and that a file's block sizes sum to its declared size. |
| `nanofile verify-dir-order` | only when the same server is used with the official clients and a client reports a directory structure problem: it checks that directory objects are stored in the order Seafile's spec requires. |
| `nanofile migrate-blocks` | to move from the old "one block directory for every library" layout to per-library directories. Startup does this by itself; the command estimates the copy volume up front or runs it while stopped. |
| `nanofile convert-blocks` | to finish or check the at-rest block encryption conversion. The `lazy` mode job converts in the background; this command completes it with the service stopped, or only reports with `--status`. `on` runs in the conversion window until the completion marker exists. |

`verify-blocks --repair` does not delete a bad block, it quarantines it under
`{block_dir}/.quarantine/` — the bytes are kept, and clients holding a good copy
re-upload it. Full options are in [Command line](/reference/cli).

## Task Management

Background jobs and load measurements are on **Task Management** — in the user
menu, next to System Settings; see [Monitoring](/guide/operate/monitoring) for
what each page shows and what to watch.

## Common problems

Start with the symptom list in [Troubleshooting](/guide/operate/troubleshooting). It
covers startup, clients and sync, search, thumbnails and media, email, uploads and the
reverse proxy.

## Related

- [Backup, restore and upgrade](/guide/operate/backup-and-upgrade) — offline backup and
  changing versions.
- [Configuration](/guide/configure/configuration) — when each setting takes effect.
- [Monitoring](/guide/operate/monitoring) — health, tasks and load.
- [Troubleshooting](/guide/operate/troubleshooting) — when something breaks.
- [Command line](/reference/cli) — every operator command.
- [Sandbox](/guide/admin/sandbox) — what the parsing child processes are confined to.
