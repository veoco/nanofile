# Files and batch operations

Source: `server/src/handler/file.rs`, `server/src/handler/fileops.rs`,
`server/src/handler/batch.rs`, `server/src/handler/async_batch.rs`,
`server/src/handler/thumbnail.rs`, `server/src/handler/exif.rs`,
`server/src/service/fs/file.rs`; tests: `server/tests/client_compat_test.rs`,
`server/tests/api_v21_test.rs`.

## Download a file {#get-api2-repos-repo-id-file}

`GET /api2/repos/{repo_id}/file/?p=<path>&op=<download|view|downloadblks>`

Returns a time-limited download URL, not the bytes (the bytes come from
[`GET /repos/{repo_id}/files/{path}`](/reference/api/transfers#get-repos-repo-id-files-path)).

| Query | Meaning |
| --- | --- |
| `p` | File path. |
| `op` | `download` (default) and `view` both return the URL; `downloadblks` returns the block list. |

**Response `200`**

```json
"/files/<token>/<filename>"
```

The `oid` response header is the file's FS object id. With
`op=downloadblks` the body is instead:

```json
{ "file_id": "…", "blklist": ["…"], "encrypted": false, "enc_version": 0 }
```

**Headers**

| Header | Meaning |
| --- | --- |
| `oid` | The file's FS object id. |

Requires read permission and `file.read`. Encrypted libraries return encrypted
blocks; the client decrypts them with the library password. Because this mints a
download credential on a `GET`, a browser session must send `X-CSRFToken`; bearer
credentials need nothing extra.

**Seafile** — same route and operations.

## Create, upload, rename or move a file {#post-api2-repos-repo-id-file}

`POST /api2/repos/{repo_id}/file/?p=<path>&reloaddir=<true|false>`

Seafile's overloaded file endpoint. The body's shape selects the operation:

- **`multipart/form-data` with a `file` field** — uploads the file's bytes
  directly (the web interface and the Android client). `parent_dir` names the
  target directory, `replace=1` overwrites, and `operation=rename` with
  `newname` renames `p` instead.
- **URL-encoded form** — one of:
  - `operation=create` — creates an empty file at `?p=`.
  - `operation=rename` + `newname` — renames `?p=`.
  - `operation=move` + `dst_repo` + `dst_dir` — moves `?p=` to another directory
    (the same library only).
  - `operation=revert` + `commit_id` — restores `?p=` to the version from that
    commit and commits the change; the file is recreated if it was deleted. A
    file locked by another user answers `403` with `File <path> is locked`.

Renaming or moving a file carries its path-keyed attachments — stars, tags,
metadata records and people-tag scan state — to the new path and invalidates the
old thumbnails.

**Body** (multipart/form-data)

```json
{
  "file": "notes.pdf",
  "parent_dir": "/docs",
  "replace": "1"
}
```

**Body** (form) — `{"operation": "rename", "p": "/notes.txt", "newname": "old.txt"}`.

`reloaddir=true` answers with the affected directory's listing (the destination
directory for a move) instead of `"success"`.

**Response `200`** — `{"success": true}` or `"success"`, or the bare listing when
`reloaddir=true`.

Requires write permission and `file.write`.

## Lock or unlock a file {#put-api2-repos-repo-id-file}

`PUT /api2/repos/{repo_id}/file/?p=<path>`

Locks or unlocks a file for other sync clients. The request body is a
URL-encoded form with `operation=lock` or `operation=unlock`.

**Body** (form) — `{"operation": "lock"}`.

**Response `200`** — `{"success": true}`. Requires write permission and
`file.write`. A lock is exclusive: locking a path another user holds answers
`403` with the plain-text body `File <path> is locked`, and unlocking another
user's lock is also `403`. An unlock with no lock row is a success: the file is
already unlocked. Sync commits check locks by diffing the tree and reject a
commit that creates, edits, deletes, renames or moves a path held by another user
with the same `403` and plain-text body; commits that do not touch that path are
unaffected. REST and WebDAV operations that delete, overwrite, rename or move a
locked entry — including a `replace=1` upload — check locks too and answer `423`
with `{"error_msg": "File <path> is locked"}` (WebDAV may send the status without
a body). An upload that does not replace the locked file lands under a fresh name
and cannot touch the lock. A lock whose file is gone from the library is removed,
so it cannot block a later file at the same path.

## Delete a file {#delete-api2-repos-repo-id-file}

`DELETE /api2/repos/{repo_id}/file/?p=<path>`

Deletes a file and records it in the library's trash.

**Response `200`** — `{"success": true}`. Requires write permission and
`file.delete`.

## Create a file (v2.1) {#post-api-v2-1-repos-repo-id-file}

`POST /api/v2.1/repos/{repo_id}/file/`

Creates an empty file. The path is `p` in a JSON body, or the `?p=` query
parameter; the iOS client sends `operation=create` in a form body. With
`operation=rename` and `newname` the endpoint renames `p` instead.

**Body** (JSON) — `{"p": "/a.txt"}`.

**Body** (form) — `{"operation": "create", "p": "/a.txt"}`.

**Response `200`**

```json
{
  "type": "file",
  "repo_id": "…",
  "parent_dir": "/",
  "obj_name": "a.txt",
  "obj_id": "…",
  "size": 0,
  "mtime": "2026-10-24T09:00:00+00:00",
  "is_locked": false,
  "can_preview": true,
  "can_edit": true
}
```

Requires write permission and `file.write`.

## Delete a file (v2.1) {#delete-api-v2-1-repos-repo-id-file}

`DELETE /api/v2.1/repos/{repo_id}/file/?p=<path>`

Same operation and response as the legacy path.

**Response `200`** — `{"success": true}`.

Requires `file.delete`.

## File detail {#get-api2-repos-repo-id-file-detail}

`GET /api2/repos/{repo_id}/file/detail/?p=<path>`

Metadata for one file, including its last modifier and star state.

**Response `200`**

```json
{
  "id": "…",
  "type": "file",
  "name": "notes.txt",
  "permission": "rw",
  "mtime": 1760000000,
  "size": 1204,
  "last_modified": "2026-10-24T09:00:00+00:00",
  "last_modifier_name": "user@example.com",
  "last_modifier_email": "user@example.com",
  "last_modifier_contact_email": "user@example.com",
  "last_modifier_avatar": "https://files.example.com/avatar/render_primary/user@example.com/72/",
  "starred": false,
  "comment_total": 0,
  "can_edit": true
}
```

`comment_total` is always `0` (Nanofile has no comments). Requires `file.read`.

## EXIF metadata {#get-api2-repos-repo-id-file-exif}

`GET /api/repos/{repo_id}/file/exif/?p=<path>`

Returns the image's EXIF tags as a JSON object, or `null` when it has none (a
non-image, or a file the sandbox could not parse).

**Response `200`**

```json
{
  "DateTimeOriginal": "2026:10:20 15:04:05",
  "ExposureTime": "1/125",
  "FNumber": "2.8",
  "Flash": "0",
  "FocalLength": "23",
  "GPSLatitude": "31° 14′ 30.4″ N",
  "GPSLongitude": "121° 28′ 26.0″ E",
  "ISOSpeed": "400",
  "Make": "FUJIFILM",
  "Model": "X100V",
  "Orientation": "1",
  "PixelXDimension": "6240",
  "PixelYDimension": "4160",
  "Software": "Digital Camera X100V Ver2.10"
}
```

Requires `file.read`.

**Nanofile** — this route is served under `/api/`; it is not part of Seafile's API.

## Thumbnail {#get-api2-repos-repo-id-thumbnail}

`GET /api2/repos/{repo_id}/thumbnail/?p=<path>&size=<px>`

Returns an image thumbnail (JPEG when opaque, PNG when it has transparency).
`size` defaults to 48 and may not exceed 1024. The response carries a strong
`ETag` and `Cache-Control: private, max-age=604800`; `If-None-Match` matching
that ETag answers `304`.

**Headers**

| Header | Meaning |
| --- | --- |
| `ETag` | Strong validator for the thumbnail bytes. |
| `Cache-Control` | `private, max-age=604800`. |

Requires `file.read`. An encrypted library cannot be thumbnailed: its stored
bytes are ciphertext, so the attempt fails rather than revealing anything.

## Delete several files {#post-api2-repos-repo-id-fileops-delete}

`POST /api2/repos/{repo_id}/fileops/delete/?p=<dir>&reloaddir=<bool>`

Deletes several entries of one directory. The body is a URL-encoded form with
`file_names`, a colon-separated list of names.

**Body** (form) — `{"file_names": "one.txt:two.txt"}`.

The list holds at most 1000 names; repeated names are applied once, and a longer
list answers `400` (`too many dirents`).

**Response `200`** — empty body, or the directory listing when `reloaddir=true`; an empty name list is a no-op returning `{}`.

Requires write permission and `file.delete`.

## Copy several files {#post-api2-repos-repo-id-fileops-copy}

`POST /api2/repos/{repo_id}/fileops/copy/?p=<src-dir>&reloaddir=<bool>`

**Body** (URL-encoded form) — `{"file_names": "one.txt:two.txt", "dst_repo": "…", "dst_dir": "/target"}`:
`file_names` is colon-separated, `dst_repo` must be the same library and `dst_dir`
is the destination directory. The list holds at most 1000 names; repeated names
are applied once, and a longer list answers `400` (`too many dirents`).

**Response `200`** — an array of the new entries:

```json
[{ "repo_id": "…", "parent_dir": "/target", "obj_name": "a.txt" }]
```

With `reloaddir=true` the response is the **source** directory's listing.
Requires `file.write`.

## Move several files {#post-api2-repos-repo-id-fileops-move}

`POST /api2/repos/{repo_id}/fileops/move/?p=<src-dir>&reloaddir=<bool>`

Same request and response as copy, but moves. Moving inside one library is one
commit. Requires `file.write`. The name list has the same cap: at most 1000
names, repeated names applied once, and a longer list answers `400`.

Path-keyed attachments follow the moved entries.

**Body** (form) — `{"file_names": "one.txt:two.txt", "dst_repo": "…", "dst_dir": "/target"}`.

**Response `200`** — an array of the new entries, the same shape as copy:

```json
[{ "repo_id": "…", "parent_dir": "/target", "obj_name": "one.txt" }]
```

## Batch move (synchronous, v2.1) {#post-api-v2-1-repos-sync-batch-move-item}

`POST /api/v2.1/repos/sync-batch-move-item/`

**Body** (JSON)

```json
{
  "src_repo_id": "…",
  "src_parent_dir": "/a",
  "src_dirents": ["one.txt", "two"],
  "dst_repo_id": "…",
  "dst_parent_dir": "/b"
}
```

`src_repo_id` must equal `dst_repo_id`; cross-library moves answer `400`.
`src_dirents` holds at most 1000 names; repeated names are applied once, and a
longer list answers `400` (`too many dirents`).

Path-keyed attachments (stars, tags, metadata records, people-tag scan state)
follow the moved entries.

**Response `200`** — `{"success": true}`. Requires `file.write`.

## Batch copy (synchronous, v2.1) {#post-api-v2-1-repos-sync-batch-copy-item}

`POST /api/v2.1/repos/sync-batch-copy-item/`

Same body and limits as batch move: at most 1000 names, repeated names applied
once, and a longer list answers `400` (`too many dirents`).

**Body** (JSON)

```json
{
  "src_repo_id": "…",
  "src_parent_dir": "/a",
  "src_dirents": ["one.txt", "two"],
  "dst_repo_id": "…",
  "dst_parent_dir": "/b"
}
```

**Response `200`** — `{"success": true}`. Requires `file.write`.

## Batch delete {#post-api-v2-1-repos-batch-delete-item}

`POST /api/v2.1/repos/batch-delete-item/`

**Body** (JSON) — `{"repo_id": "…", "parent_dir": "/a", "dirents": ["one.txt"]}`.

**Response `200`** — `{"success": true}`.

`DELETE /api/v2.1/repos/batch-delete-item/`

Both methods are accepted; the body is the same.

**Body** (JSON) — `{"repo_id": "…", "parent_dir": "/a", "dirents": ["one.txt"]}`.
`dirents` holds at most 1000 names; repeated names are applied once, and a longer
list answers `400` (`too many dirents`).

**Response `200`** — `{"success": true}`. Requires `file.delete`.

**Seafile** — the official reference documents the `DELETE` form; Nanofile
accepts both because the desktop client uses `DELETE` and the web UI `POST`.

## Batch copy (asynchronous, v2.1) {#post-api-v2-1-repos-async-batch-copy-item}

`POST /api/v2.1/repos/async-batch-copy-item/`

Same body as the synchronous copy. Starts a background task. `src_repo_id`
must equal `dst_repo_id`: cross-library copy returns `400`, because the task
runs inside one library. `src_dirents` holds at most 1000 names; repeated names
are applied once, and a longer list answers `400` (`too many dirents`).

**Body** (JSON)

```json
{
  "src_repo_id": "…",
  "src_parent_dir": "/a",
  "src_dirents": ["one.txt", "two"],
  "dst_repo_id": "…",
  "dst_parent_dir": "/b"
}
```

**Response `200`** — `{"task_id": "…"}`. Poll it with
[`query-copy-move-progress`](#get-api-v2-1-query-copy-move-progress). Requires
`file.write`. A submission beyond the server's active-task budget (a
server-wide or per-account cap) answers `429`.

## Batch move (asynchronous, v2.1) {#post-api-v2-1-repos-async-batch-move-item}

`POST /api/v2.1/repos/async-batch-move-item/`

Same body as the synchronous move. `src_repo_id` must equal `dst_repo_id`:
cross-library move returns `400`, because the task runs inside one library.
`src_dirents` holds at most 1000 names; repeated names are applied once, and a
longer list answers `400` (`too many dirents`).

**Body** (JSON)

```json
{
  "src_repo_id": "…",
  "src_parent_dir": "/a",
  "src_dirents": ["one.txt", "two"],
  "dst_repo_id": "…",
  "dst_parent_dir": "/b"
}
```

**Response `200`** — `{"task_id": "…"}`. Requires `file.write`. A submission
beyond the server's active-task budget answers `429`.

## Copy or move task {#post-api-v2-1-copy-move-task}

`POST /api/v2.1/copy-move-task/`

The desktop client's combined entry point.

**Body** (JSON)

```json
{
  "src_repo_id": "…",
  "src_parent_dir": "/a",
  "src_dirents": ["one.txt", "two"],
  "dst_repo_id": "…",
  "dst_parent_dir": "/b",
  "operation": "move"
}
```

**Body** (form) — `{"src_repo_id": "…", "src_parent_dir": "/a", "dst_repo_id": "…", "dst_parent_dir": "/b", "src_dirent_name": "one.txt", "operation": "move"}`.

The body is the batch body plus `"operation": "copy"` (default) or `"move"`.
`src_dirents` holds at most 1000 names; repeated names are applied once, and a
longer list answers `400` (`too many dirents`).

`application/x-www-form-urlencoded` is also accepted, with the single-entry
fields the official desktop client sends: `src_repo_id`, `src_parent_dir`,
`dst_repo_id`, `dst_parent_dir`, `src_dirent_name` (one name instead of the
`src_dirents` array), optional `dirent_type` (`file` or `dir`; any other value
answers `400`, and the server detects the type itself), and `operation`. The
JSON body may likewise use `src_dirent_name` as a string in place of the array.

`src_repo_id` must equal `dst_repo_id`: cross-library operations
return `400`.

**Response `200`** — `{"task_id": "…"}`. Requires `file.write`. A submission
beyond the server's active-task budget answers `429`.

## Query copy or move progress {#get-api-v2-1-query-copy-move-progress}

`GET /api/v2.1/query-copy-move-progress/?task_id=<id>`

Reports one asynchronous copy/move task. Only the task's owner can read it; an
unknown, expired or foreign id is a `404`.

**Response `200`**

```json
{
  "state": "processing",
  "done": false,
  "failed": false,
  "successful": false,
  "description": "",
  "total": 3,
  "done_count": 0,
  "failed_count": 0,
  "cancelable": false
}
```

`state` is `processing`, `completed` or `failed`. While the task is in flight
`done_count` is `0`: the run records its completion, not per-entry progress, and
a completed task reports `done_count` equal to `total`. `cancelable` is always
`false`: a copy or a move runs to its commit without a checkpoint to stop at, so
the server can only let it finish.

**Seafile** — same route. The official reference also documents
`DELETE /api/v2.1/copy-move-task/` to cancel; Nanofile does not implement
cancellation.
