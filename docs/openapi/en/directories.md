# Directories

Source: `server/src/handler/dir.rs`, `server/src/service/fs/dir.rs`;
tests: `server/tests/client_compat_test.rs`, `server/tests/api_v21_test.rs`.

## List items in a directory {#get-api2-repos-repo-id-dir}

`GET /api2/repos/{repo_id}/dir/?p=<path>&t=<f|d>&recursive=<0|1>`

Lists one directory. The path is absolute; `/` is the root.

| Query | Meaning |
| --- | --- |
| `p` | Directory path, default `/`. |
| `t` | `f` files only, `d` directories only. Any other value is a `400`. |
| `recursive` | `1` walks the whole subtree level by level (breadth-first). `_Internal` is hidden. A listing that would exceed `server.max_propfind_entries` entries (default 100,000; `0` removes the cap) answers `400` instead of returning a truncated list. |
| `reloaddir` | Ignored on this endpoint; the write operations are on the same route. |

**Response `200`** — a bare JSON array of dirents:

```json
[
  { "id": "…", "type": "dir", "name": "photos", "size": 0, "mtime": 1760000000, "permission": "rw", "modifier_email": "" },
  { "id": "…", "type": "file", "name": "notes.txt", "size": 1204, "mtime": 1760000000, "permission": "rw", "modifier_email": "user@example.com" }
]
```

Directories come first, then files, each sorted by lowercased name — seahub's
display order, not the stored object order. Recursive listings expand level by
level (breadth-first) and additionally carry `parent_dir`; file entries in both
plain and recursive listings carry `modifier_name` and
`modifier_contact_email`.

A locked file additionally carries `is_locked: true`, `locked_by_me` (whether the
caller holds the lock), `lock_owner`, `lock_owner_name` and `lock_time` (a unix
timestamp). Unlocked entries omit all five keys, which the official clients read
as "not locked". These fields are what let the desktop client offer **Unlock**
instead of **Lock**.

**Headers**

| Header | Meaning |
| --- | --- |
| `oid` | The listed directory's FS object id (40 hex characters); a library with no commit yet answers 40 zeros. |
| `dir_perm` | The caller's permission on the directory, `"rw"` or `"r"`. |

Requires read permission and `file.read`.

**Seafile** — same route, order and headers. `modifier_email` is present on every
entry, where seahub records it for files only; the official clients ignore it on
a directory.

## Create or rename a directory {#post-api2-repos-repo-id-dir}

`POST /api2/repos/{repo_id}/dir/`

Creates a directory, or renames one when `operation=rename`. The body may be
JSON, URL-encoded form or multipart.

Renaming a directory carries the path-keyed attachments of the directory and its
contents to the new path.

**Body** (JSON) — `{"p": "/new/folder"}` creates the directory; renaming sends
`{"operation": "rename", "p": "/photos", "newname": "archive"}`.

**Body** (form) — `{"p": "/new/folder"}`.

**Body** (multipart/form-data) — `{"p": "/new/folder"}`.

| Field | Required | Meaning |
| --- | --- | --- |
| `p` | yes | The new directory's absolute path (may also be the `p` query parameter). |
| `operation` | no | `rename` renames `p` to `newname` in place. |
| `newname` | for rename | The new basename. |

**Response `201`** — the JSON string `"success"` and a `Location` header
pointing at the new directory. With `reloaddir=true` the response is instead the
parent directory's listing (the bare array the iOS client expects), with the
same `oid`/`dir_perm` headers. Rename answers `"success"` with `200`.

**Headers**

| Header | Meaning |
| --- | --- |
| `Location` | URL of the created directory. |
| `oid` | FS object id of the created directory. |
| `dir_perm` | The caller's permission on it. |

Renaming onto a name that already exists in the same directory answers `409` and
changes nothing.

Requires write permission and `file.write`.

## Delete a directory {#delete-api2-repos-repo-id-dir}

`DELETE /api2/repos/{repo_id}/dir/?p=<path>`

Deletes the directory and everything under it, recording the deletion in the
library's trash. With `reloaddir=true` the response is the parent's listing.

**Response `200`** — `{"success": true}`.

Requires write permission and `file.delete`.

## List items in a directory (v2.1) {#get-api-v2-1-repos-repo-id-dir}

`GET /api/v2.1/repos/{repo_id}/dir/?p=<path>&t=<f|d>&recursive=<0|1>&with_thumbnail=<bool>`

The listing shape the mobile clients and the web interface use.

**Response `200`**

```json
{
  "user_perm": "rw",
  "dir_id": "…",
  "dirent_list": [
    {
      "type": "dir",
      "id": "…",
      "name": "photos",
      "mtime": 1760000000,
      "permission": "rw",
      "parent_dir": "/",
      "starred": false
    },
    {
      "type": "file",
      "id": "…",
      "name": "notes.txt",
      "size": 1204,
      "mtime": 1760000000,
      "permission": "rw",
      "parent_dir": "/",
      "starred": true,
      "modifier_email": "user@example.com",
      "modifier_name": "User",
      "modifier_contact_email": "user@example.com"
    }
  ]
}
```

`user_perm` equals every entry's `permission` (Nanofile has no per-folder
shares). With `with_thumbnail=true` each file entry gains
`encoded_thumbnail_src`, which is always the empty string; the clients treat
that as "build the thumbnail URL yourself". The recursive shape is not
identical to the plain one: its entries carry no `starred`, and `with_thumbnail`
has no effect on them. A recursive listing that would exceed
`server.max_propfind_entries` entries (default 100,000; `0` removes the cap)
answers `400` instead of returning a truncated list; the whole tree is assembled
in memory. A locked file carries the same five lock keys as the legacy listing.
The `oid`/`dir_perm` headers are set here too, with `dir_id` falling back to the
all-zero sentinel for a headless library.

**Headers**

| Header | Meaning |
| --- | --- |
| `oid` | The listed directory's FS object id; the all-zero sentinel for a headless library. |
| `dir_perm` | The caller's permission on the directory, `"rw"` or `"r"`. |

Requires read permission and `file.read`.

## Create a directory (v2.1) {#post-api-v2-1-repos-repo-id-dir}

`POST /api/v2.1/repos/{repo_id}/dir/`

**Body** (JSON) — `{"p": "/new/folder"}`. A JSON body is required; `p` as a
query parameter alone is not read.

**Response `200`** — `{"success": true}`. Requires write permission and
`file.write`.

## Delete a directory (v2.1) {#delete-api-v2-1-repos-repo-id-dir}

`DELETE /api/v2.1/repos/{repo_id}/dir/?p=<path>`

Same operation and response as the legacy path, including `reloaddir=true`.

**Response `200`** — `{"success": true}`, or the parent's listing with
`reloaddir=true`.

Requires `file.delete`.

## Directory detail {#get-api-v2-1-repos-repo-id-dir-detail}

`GET /api/v2.1/repos/{repo_id}/dir/detail/?path=<path>`

Metadata for one directory. The parameter is `path`, not `p`, and the root is
not accepted.

**Response `200`**

```json
{ "repo_id": "…", "path": "/photos", "name": "photos", "mtime": 1760000000, "permission": "rw" }
```

`mtime` is Unix seconds (a number). Requires `file.read`.

**Seafile** — same route; seahub reports `mtime` as an ISO 8601 string. The
Android model declares it as a number and never calls this endpoint.

## Create a library from a directory {#get-api2-repos-repo-id-dir-sub-repo}

`GET /api2/repos/{repo_id}/dir/sub_repo/?p=<path>`

Promotes one directory into a new library owned by the caller, copying its tree
and blocks. Because it is a state change on `GET`, a browser session must send
`X-CSRFToken`; bearer credentials are unaffected.

**Response `200`**

```json
{ "sub_repo_id": "…", "id": "…", "name": "photos", "desc": "", "size": 0, "encrypted": 0, "enc_version": 0, "owner": "user@example.com", "permission": "rw", "mtime": 1760000000 }
```

The new library starts with one commit. Requires `library.create` and write
permission on the source library.

The source library must not be encrypted: blocks are copied into a new plaintext
library, so an encrypted source answers `400` (`cannot create a sub-library from
an encrypted library`).

**Seafile** — `dir/`, `dir/detail/` and `dir/shared_items/` are the documented
upstream routes. `dir/shared_items/` now manages administrator library sharing
and is documented under [Sharing](/reference/api/sharing#get-api2-repos-repo-id-dir-shared-items).
A directory is renamed through the `dir/` POST's `operation=rename` and moved
through [`POST /api2/repos/{repo_id}/fileops/move/`](/reference/api/files#post-api2-repos-repo-id-fileops-move).
