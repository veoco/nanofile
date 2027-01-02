---
description: Where the database, blocks, index and caches live, and how to move them.
---
# Data directory

**Who this is for:** operators planning storage, backups or a move. **Before you start:** you can stop the server and you know where its configuration file is.

If you write a configuration file yourself, relative state paths resolve against
the binary's directory, so state defaults to `data/` next to the binary. A start
with no configuration file instead enters the first-run setup, which records
absolute paths under `~/.nanofile/data` (see below). The `[storage]`, `[index]` and
`[database]` sections of `config.toml` can name absolute paths instead and put each
part elsewhere.

## What the first-run setup decides

The first-run setup decides this once:

- it suggests `~/.nanofile/data` (next to the configuration file it is about to
  write),
- it offers `data/` next to the binary when that directory already exists, so an
  installation whose configuration file was deleted keeps its state,
- it records the result as **absolute** paths in `~/.nanofile/config.toml`.

Relative paths in a configuration file you write yourself resolve against the
binary's directory. Compatibility exception: if **any** relative state path — the
database file, `block_dir`, `temp_dir`, `thumbnail_dir` or `avatar_dir` under
`[storage]`, or `index_dir` under `[index]` — already exists under the process's
working directory, the whole set is kept as configured (relative to the working
directory), so an older deployment does not move its data. Otherwise every one of
them is resolved against the binary's directory.

## Layout

```
data/
├── nanofile.db        # database (WAL mode, mode 0600 on Unix)
├── nanofile.db-wal    # WAL journal
├── nanofile.log       # log file written by the first-run setup (rotated to .1, .2, …)
├── .nanofile.lock     # single-instance lock held while the server runs
├── blocks/            # file blocks: repos/{sha1(repo_id)}/{2-hex prefix}/{40-hex SHA-1}
├── temp/              # upload staging and request scratch
├── thumbnails/        # thumbnail cache
├── avatars/           # avatars
└── index/             # full-text search index
```

While the server runs it holds an OS-level lock on `.nanofile.lock` beside the
database; a second server process on the same data directory refuses to start.
The lock file is recreated at start and needs no backup.

The database file's `0600` mode is applied on Unix. Windows has no POSIX mode
bits; the service account's ACLs protect the file instead, and the data directory
must remain writable only by that account.

The first-run setup puts the log file here too: it points `[logging] file` at
`nanofile.log`, and rotated copies are kept as `nanofile.log.1`,
`nanofile.log.2`, … up to `logging.max_backups`. A configuration file you write
yourself leaves the log on stdout for a headless run; a desktop (tray) run writes
`nanofile.log` next to the binary unless `[logging] file` says otherwise.

`blocks/` also holds the bookkeeping dotfiles the encryption migration writes:
`.encryption_converted` (the block conversion finished) plus, while it runs,
`.encryption_convert.log` (its progress). Copy them with the directory; losing the
conversion marker costs one background conversion pass on the next start, not data.
A `.block_layout` file left by a release before 0.1.26 is no longer read or written
and can be deleted.

The parts are not alike, which matters when you back up or clean up:

| Item | Losing it | Rebuildable |
|---|---|---|
| `nanofile.db` | accounts, the library structure, share links and settings are gone | no |
| `blocks/` | all file content is gone | no |
| `index/` | search matches names only | yes, by re-indexing |
| `thumbnails/` | thumbnails regenerate from `blocks/` | yes |
| `avatars/` | the uploaded avatar originals are gone; derived sizes rebuild from them while they exist, but the originals cannot be recovered | no |
| `temp/` | nothing (upload staging and request scratch) | does not need backing up |

They are set by `block_dir`, `temp_dir`, `thumbnail_dir` and `avatar_dir` under
`[storage]`, `index_dir` under `[index]`, and `[database] url`.

`temp/` holds in-flight upload staging and request-private scratch directories
(`media_thumbs/`, `ocr/`, `face_scans/`, `staging/`). A request removes its own
files; leftovers from a killed request are swept at the next start, and the hourly
cleanup removes anything older than an hour while the server runs. Nothing in
`temp/` is needed to restore data.

Thumbnail cache rows are keyed by the source file object's `fs_id` as well as its
path and size: replacing a file at the same path regenerates its thumbnail even
when the mtime is unchanged, and rows from an older build with an empty `fs_id`
are regenerated on first request. Deleting or moving an entry clears or
invalidates its thumbnails, and deleting a library or purging it from the trash
removes that library's cache directory. The rest of `thumbnails/` is a
rebuildable cache that can be deleted with the server stopped.

## Moving one

::: warning
Stop the server first. A directory location takes effect on the next start, so
moving it while the server runs only means it keeps writing to the old place.
:::

1. Stop the service.
2. Move the directory (`mv /opt/nanofile/data /srv/nanofile-data`).
3. Point the corresponding key at the new **absolute** path — a relative one
   resolves against the binary's directory, not against the old location.
4. Start it, check the log for a directory that could not be used, then download
   one file to confirm.

The database path is `[database] url`, for example
`sqlite:/srv/nanofile-data/nanofile.db?mode=rwc`.

## Permissions

The user running the service has to read and write the whole data directory; in a
container that is uid/gid `1000:1000`:

```bash
chown -R 1000:1000 data
```

On Windows, installing the service grants the service account what it needs, see
[Windows service and desktop tray](/guide/deploy/desktop-and-service).

## Related

- [Backup, restore and upgrade](/guide/operate/backup-and-upgrade) — what must be backed
  up and how a restore goes.
- [Docker](/guide/deploy/docker) — mounting the data directory into the container.
- [Configuration](/guide/configure/configuration) — storage and database settings.
