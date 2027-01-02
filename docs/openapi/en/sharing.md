# Sharing

Source: `server/src/handler/links.rs`, `server/src/handler/share.rs`,
`server/src/handler/library_share.rs`,
`server/src/handler/starred.rs`, `server/src/handler/activities.rs`,
`server/src/handler/groups.rs`, `server/src/handler/smart_link.rs`,
`server/src/service/sharing/`; tests: `server/tests/share_link_test.rs`,
`server/tests/upload_link_test.rs`, `server/tests/library_sharing_test.rs`.

## List share links {#get-api2-shared-links}

`GET /api2/shared-links`

Every share link the caller created, restricted to libraries an API key may see.

**Response `200`**

```json
[
  {
    "token": "…",
    "link": "https://files.example.com/d/…/",
    "repo_id": "…",
    "path": "/photos",
    "created_at": 1760000000,
    "has_password": true,
    "expire_at": 1762592000,
    "s_type": "d",
    "view_cnt": 4,
    "description": "Team photos"
  }
]
```

`s_type` is `d` for a folder link and `f` for a file link. Requires
`share_link.read`.

## Create a share link {#post-api2-shared-links}

`POST /api2/shared-links`

The legacy creation endpoint. It takes JSON with `repo_id`, `path`, optional
`password` and optional `expires_at` (Unix seconds).

**Body** (JSON) — the fields above.

```json
{
  "repo_id": "…",
  "path": "/photos",
  "password": "s3cret",
  "expires_at": 1762592000
}
```

**Response `200`** — one item, in the same shape as a list item.

```json
{
  "token": "…",
  "link": "https://files.example.com/d/…/",
  "repo_id": "…",
  "path": "/photos",
  "created_at": 1760000000,
  "has_password": true,
  "expire_at": 1762592000,
  "s_type": "d",
  "view_cnt": 0,
  "description": null
}
```

Requires `share_link.write` and read access to the library; an encrypted library
is refused, as is the call when share downloads are disabled
(`server.share_download_enabled`).

## List share links (v2.1) {#get-api-v2-1-share-links}

`GET /api/v2.1/share-links/?repo_id=<id>&path=<path>`

Lists the caller's links. `repo_id` and `path` filter only when both are present:
with both, only the caller's links for that library at that exact path are
returned, the caller must be able to read the library (and a key must be bound to
it). With either one missing, the filter is ignored and every link the caller
created is returned.

**Response `200`** — an array of the same items as the legacy list.

```json
[
  {
    "token": "…",
    "link": "https://files.example.com/d/…/",
    "repo_id": "…",
    "path": "/photos",
    "created_at": 1760000000,
    "has_password": true,
    "expire_at": 1762592000,
    "s_type": "d",
    "view_cnt": 4,
    "description": "Team photos"
  }
]
```

Requires `share_link.read`.

## Create a share link (v2.1) {#post-api-v2-1-share-links}

`POST /api/v2.1/share-links/`

Accepts JSON or `application/x-www-form-urlencoded` (the desktop client posts a
form).

| Field | Required | Meaning |
| --- | --- | --- |
| `repo_id` | yes | Library id. |
| `path` | yes | Shared file or directory path. |
| `password` | no | Access password. |
| `expire_days` | no | Days until expiry: an integer (or decimal-integer string) from 0 to 36500. `0` means never expires; negative, fractional, non-numeric or out-of-range values answer `400`. |
| `expiration_time` | no | RFC 3339 expiry string, used when `expire_days` is absent; a non-string or malformed value answers `400`. |
| `description` | no | Free text stored with the link. |

**Body** (JSON) — the fields above; a form body uses the same names.

```json
{
  "repo_id": "…",
  "path": "/photos",
  "expire_days": 7
}
```

**Response `200`**

```json
{
  "token": "…",
  "link": "https://files.example.com/d/…/",
  "repo_id": "…",
  "repo_name": null,
  "path": "/photos",
  "obj_name": "photos",
  "s_type": "d",
  "is_dir": true,
  "username": null,
  "view_cnt": 0,
  "ctime": 1760000000,
  "expire_date": 1762592000,
  "is_expired": false,
  "has_password": false,
  "permissions": { "can_edit": false, "can_download": true, "can_upload": false },
  "password": null,
  "description": null
}
```

`repo_name`, `username` and `password` are always `null`; `permissions` is fixed
(links are download-only). Requires `share_link.write` and, for an API key,
write-level access to the library (a read-only `r` binding answers `403`).
Encrypted libraries answer `400`, and the server-wide
`server.share_download_enabled` switch must be on.

## Create multiple share links {#post-api-v2-1-multi-share-links}

`POST /api/v2.1/multi-share-links/`

Identical to `POST /api/v2.1/share-links/`; the Android client posts here.

**Body** (JSON) — the fields the single create reads.

```json
{
  "repo_id": "…",
  "path": "/photos",
  "expire_days": 7
}
```

**Response `200`**

```json
{
  "token": "…",
  "link": "https://files.example.com/d/…/",
  "repo_id": "…",
  "repo_name": null,
  "path": "/photos",
  "obj_name": "photos",
  "s_type": "d",
  "is_dir": true,
  "username": null,
  "view_cnt": 0,
  "ctime": 1760000000,
  "expire_date": 1762592000,
  "is_expired": false,
  "has_password": false,
  "permissions": { "can_edit": false, "can_download": true, "can_upload": false },
  "password": null,
  "description": null
}
```

## Get a share link {#get-api-v2-1-share-links-token}

`GET /api/v2.1/share-links/{token}/`

One of the caller's links, in the detail shape: the creation shape without
`s_type`. Requires `share_link.read`; another user's link is a `404`.

**Response `200`**

```json
{
  "token": "…",
  "link": "https://files.example.com/d/…/",
  "repo_id": "…",
  "repo_name": null,
  "path": "/photos",
  "obj_name": "photos",
  "is_dir": true,
  "username": null,
  "view_cnt": 0,
  "ctime": 1760000000,
  "expire_date": 1762592000,
  "is_expired": false,
  "has_password": false,
  "permissions": { "can_edit": false, "can_download": true, "can_upload": false },
  "password": null,
  "description": "Team photos"
}
```

## Update a share link {#put-api-v2-1-share-links-token}

`PUT /api/v2.1/share-links/{token}/`

Updates `password`, `expire_days` and/or `description` (JSON). Sending `null`
clears the field; omitting it leaves it alone.

**Body** (JSON) — only the fields to change.

```json
{
  "password": "s3cret",
  "expire_days": 7,
  "description": "Team photos"
}
```

**Response `200`** — the link in the legacy list shape (not the creation shape).

```json
{
  "token": "…",
  "link": "https://files.example.com/d/…/",
  "repo_id": "…",
  "path": "/photos",
  "created_at": 1760000000,
  "has_password": true,
  "expire_at": 1762592000,
  "s_type": "d",
  "view_cnt": 4,
  "description": "Team photos"
}
```

Requires `share_link.write`.

## Delete a share link (v2.1) {#delete-api-v2-1-share-links-token}

`DELETE /api/v2.1/share-links/{token}/`

**Response `200`** — `{"success": true}`. Requires `share_link.write`. Another
user's link is a `403`; a token that does not exist still answers `200` (the
delete is idempotent); a link outside the API key's library scope is hidden as
`404`.

## List upload links (v2.1) {#get-api-v2-1-upload-links}

`GET /api/v2.1/upload-links/?repo_id=<id>&path=<path>`

Same filters as the share-link list: they apply only when both `repo_id` and
`path` are present; otherwise all of the caller's upload links are returned.

**Response `200`** — an array of upload-link items:

```json
[
  { "token": "…", "repo_id": "…", "path": "/incoming", "has_password": false, "expire_at": null, "view_cnt": 0, "description": null },
  { "token": "…", "repo_id": "…", "path": "/incoming", "has_password": true, "expire_at": 1762592000, "view_cnt": 2, "description": "Team photos" }
]
```

Requires `upload_link.read`.

## Create an upload link (v2.1) {#post-api-v2-1-upload-links}

`POST /api/v2.1/upload-links/`

Same fields and encodings as the share-link creation.

**Body** (JSON) — the fields the share-link creation reads.

```json
{
  "repo_id": "…",
  "path": "/incoming",
  "expire_days": 7
}
```

**Response `200`** — the created link, with `link`, `ctime`, `obj_name` and the rest of the v2.1 fields.

```json
{
  "token": "…",
  "link": "https://files.example.com/u/…/",
  "repo_id": "…",
  "path": "/incoming",
  "ctime": 1760000000,
  "username": null,
  "expire_date": 1762592000,
  "is_expired": false,
  "has_password": false,
  "password": null,
  "description": null,
  "view_cnt": 0,
  "obj_name": "incoming"
}
```

Requires `upload_link.write` and write permission on the library (a read-only
member or a read-only API-key binding answers `403`). Encrypted libraries answer
`400`, and the server-wide `server.share_upload_enabled` switch must be on. The
target directory must already exist: a missing target answers `404` and a file
target answers `400`. `expire_days` follows the share-link rules (`0` means no
expiry); the response's `expire_date` and `is_expired` reflect the stored expiry.

## Get an upload link {#get-api-v2-1-upload-links-token}

`GET /api/v2.1/upload-links/{token}/`

One of the caller's upload links. Requires `upload_link.read`.

**Response `200`**

```json
{
  "token": "…",
  "repo_id": "…",
  "repo_name": "Docs",
  "path": "/incoming",
  "obj_name": "incoming",
  "view_cnt": 0,
  "ctime": 1760000000,
  "link": "https://files.example.com/u/…/",
  "username": "",
  "expire_date": 1762592000,
  "is_expired": false,
  "has_password": false,
  "description": "Team photos"
}
```

## Update an upload link {#put-api-v2-1-upload-links-token}

`PUT /api/v2.1/upload-links/{token}/`

Updates `password`, `expire_days` and/or `description`.

**Body** (JSON) — only the fields to change.

```json
{
  "password": "s3cret",
  "expire_days": 7,
  "description": "Team photos"
}
```

**Response `200`** — `{"success": true}`. Requires `upload_link.write`.

## Delete an upload link (v2.1) {#delete-api-v2-1-upload-links-token}

`DELETE /api/v2.1/upload-links/{token}/`

**Response `200`** — the bare JSON value `true` (the Android client parses it as
a boolean). Requires `upload_link.write`.

## Clean invalid upload links {#delete-api-v2-1-upload-links-clean-invalid}

`DELETE /api/v2.1/upload-links/clean-invalid/`

Deletes the caller's expired upload links and links whose library no longer
exists, returning how many were removed; paths are not checked, so a link whose
file or directory is gone is kept. A link in a library the credential may only
read (a read-only API-key binding) is skipped and not counted.

**Response `200`** — `{"success": true, "deleted": 2}`. Requires
`upload_link.write`.

## Get the anonymous upload URL {#get-api-v2-1-upload-links-token-upload}

`GET /api/v2.1/upload-links/{token}/upload/`

Mints the short-lived upload URL for a link holder, no account credential
needed.

**Response `200`** — `{"upload_link": "/upload-aj/<token>"}`.

A password-protected link needs the `visited_ufs_<token>` cookie that the
password page sets; otherwise `403`. Expired links are `404`; encrypted
libraries are refused. Refused when `server.share_upload_enabled` is off.

## List a library's upload links {#get-api-v2-1-repos-repo-id-upload-links}

`GET /api/v2.1/repos/{repo_id}/upload-links/`

The upload links the caller created for one library. Links created by other users
are not returned.

**Response `200`** — an array of upload-link items.

```json
[
  {
    "token": "…",
    "repo_id": "…",
    "repo_name": "Docs",
    "path": "/incoming",
    "obj_name": "incoming",
    "link": "https://files.example.com/u/…/",
    "view_cnt": 0,
    "ctime": 1760000000,
    "expire_date": null,
    "is_expired": false,
    "has_password": false,
    "description": null
  }
]
```

Requires read access and `upload_link.read`.

## List starred files {#get-api2-starredfiles}

`GET /api2/starredfiles/`

The legacy star list, intersected with libraries the caller can still access.

**Response `200`**

```json
[
  { "repo_id": "…", "path": "/notes.txt", "size": 1204, "last_modified": 1760000000, "is_dir": false },
  { "repo_id": "…", "path": "/photos", "size": null, "last_modified": null, "is_dir": true }
]
```

Requires `star.read`.

## List starred items {#get-api-v2-1-starred-items}

`GET /api/v2.1/starred-items/`

The v2.1 star list, grouped as libraries, folders and files.

**Response `200`**

```json
{
  "starred_item_list": [
    {
      "repo_id": "…",
      "repo_name": "Docs",
      "repo_encrypted": false,
      "is_dir": false,
      "path": "/notes.txt",
      "obj_name": "notes.txt",
      "mtime": "2026-10-24T09:00:00+00:00",
      "deleted": false,
      "user_email": "user@example.com",
      "user_name": "User",
      "user_contact_email": "user@example.com"
    }
  ]
}
```

Requires `star.read`.

## Star an item {#post-api-v2-1-starred-items}

`POST /api/v2.1/starred-items/`

**Body** (JSON) — `{"repo_id": "…", "path": "/notes.txt"}`.

**Body** (multipart/form-data) — `{"repo_id": "…", "path": "/notes.txt"}`.

The path must exist; starring `/` stars the library.

**Response `200`** — the starred item in the list shape.

```json
{
  "repo_id": "…",
  "repo_name": "Docs",
  "repo_encrypted": false,
  "is_dir": false,
  "path": "/notes.txt",
  "obj_name": "notes.txt",
  "mtime": "2026-10-24T09:00:00+00:00",
  "deleted": false,
  "user_email": "user@example.com",
  "user_name": "User",
  "user_contact_email": "user@example.com"
}
```

Requires `star.write` and read access to the library.

## Unstar an item {#delete-api-v2-1-starred-items}

`DELETE /api/v2.1/starred-items/?repo_id=<id>&path=<path>`

**Response `200`** — `{"success": true}`. An item that is not starred is a
`404`. Requires `star.write`.

## Activity feed {#get-api-v2-1-activities}

`GET /api/v2.1/activities/?page=<n>&per_page=<n>&repo_id=<id>&op_user=<email>`

File and library events visible to the caller. `page` defaults to 1 and
`per_page` to 25 (clamped to 100); `repo_id` and `op_user` filter the feed.

The feed covers the libraries the caller owns or is a member of, plus the
caller's own operations in libraries they have since left; public libraries are
not included, and an API key's library scope narrows it further. Activity is a
live feed, not an audit log: deleting a library or an account removes its events,
and events older than 90 days are pruned by the cleanup task. The Web
`/activities/` page shows the same events for the same account.

**Response `200`**

```json
{
  "events": [
    {
      "id": 1,
      "op_type": "create",
      "obj_type": "file",
      "repo_id": "…",
      "repo_name": "Docs",
      "path": "/notes.txt",
      "old_path": null,
      "commit_id": "…",
      "name": "notes.txt",
      "old_name": null,
      "author_email": "user@example.com",
      "author_name": "User",
      "author_contact_email": "user@example.com",
      "login_id": "",
      "avatar_url": "https://files.example.com/avatar/render_primary/user@example.com/256/",
      "user_name": "User",
      "user_email": "user@example.com",
      "details": [{ "repo_name": "Docs" }],
      "count": 1,
      "old_repo_name": null,
      "time": "2026-10-24T09:00:00+00:00"
    },
    {
      "id": 2,
      "op_type": "rename",
      "obj_type": "file",
      "repo_id": "…",
      "repo_name": "Docs",
      "path": "/notes.txt",
      "old_path": "/drafts/notes.txt",
      "commit_id": "…",
      "name": "notes.txt",
      "old_name": "notes-old.txt",
      "author_email": "user@example.com",
      "author_name": "User",
      "author_contact_email": "user@example.com",
      "login_id": "",
      "avatar_url": "https://files.example.com/avatar/render_primary/user@example.com/256/",
      "user_name": "User",
      "user_email": "user@example.com",
      "details": [{ "repo_name": "Docs" }],
      "count": 1,
      "old_repo_name": "Docs",
      "time": "2026-10-24T09:30:00+00:00"
    }
  ],
  "total_count": 2
}
```

The avatar URL is absolute because the Android client loads it directly.
`old_path`, `old_name` and `old_repo_name` are emitted on every event (seahub
emits them conditionally); the Android client expects `old_name` to exist on
rename events. Requires `activity.read`.

One sync commit is one event: its `create`/`delete` changes group per object
type, using `batch_create`/`batch_delete` when the group has more than one
object and `create`/`delete` for a single one. `count` is the exact number of
objects in that operation, while `details` returns at most 200 entries, so
`count` can be larger than `details.length`.

**Seafile** — same route and envelope. Nanofile records no comment or share
events, so the feed only carries file and library operations.

### List the user shares of a library {#get-api2-repos-repo-id-dir-shared-items}

`GET /api2/repos/{repo_id}/dir/shared_items/?p=/`

Returns the library's user shares as a **bare array** — the shape the official
desktop client's share dialog parses. Nanofile previously used this route for
download-link listings; those links are now listed by
`GET /api/v2.1/share-links/`.

**Response `200`**

```json
[
  {
    "share_type": "user",
    "user_info": {
      "name": "reader@example.com",
      "nickname": "Reader",
      "contact_email": "reader@example.com",
      "avatar_url": "https://files.example.com/avatar/render_primary/reader@example.com/72/"
    },
    "permission": "r",
    "is_admin": false
  }
]
```

`user_info.name` is the account's email (the desktop client uses it as the
username); `nickname` is the display name. Requires `library.read`, and only an
administrator who owns the library may call it.

### Share a library with a user {#put-api2-repos-repo-id-dir-shared-items}

`PUT /api2/repos/{repo_id}/dir/shared_items/?p=/`

Adds a user share, or replaces the permission if the user is already listed. The
body may be a form (`share_type=user&username=…&permission=r|rw`) as the desktop
client sends it, or JSON with the same fields. `permission` defaults to `r`.
Sharing a `private` library makes it `shared`.

**Body** (form) — the fields the desktop client sends.

```json
{
  "share_type": "user",
  "username": "reader@example.com",
  "permission": "rw"
}
```

**Body** (JSON) — `{"share_type": "user", "username": "reader@example.com", "permission": "rw"}`.

A public library cannot also list users (`400`); clear its public visibility
first. Encrypted libraries, the owner, unknown or inactive users, and any `p`
other than `/` are rejected. Requires `library.update`, and the caller must be
both an administrator and the library's owner.

The envelope carries the added share item and an empty failure list.

**Response `200`**

```json
{
  "success": [
    {
      "share_type": "user",
      "user_info": {
        "name": "reader@example.com",
        "nickname": "Reader",
        "contact_email": "reader@example.com",
        "avatar_url": "https://files.example.com/avatar/render_primary/reader@example.com/72/"
      },
      "permission": "rw",
      "is_admin": false
    }
  ],
  "failed": [],
  "virtual_repo_id": null
}
```

### Change a user's permission {#post-api2-repos-repo-id-dir-shared-items}

`POST /api2/repos/{repo_id}/dir/shared_items/?p=/&share_type=user&username=<email>`

The body carries `permission` (`r` or `rw`, form or JSON).

**Body** (JSON) — `{"permission": "rw"}`.

**Body** (form) — `{"permission": "rw"}`.

The user must already be shared; an unknown share is `404`. Requires
`library.update`, and the caller must be both an administrator and the library's
owner.

**Response `200`** — `{"success": true}`.

### Remove a user share {#delete-api2-repos-repo-id-dir-shared-items}

`DELETE /api2/repos/{repo_id}/dir/shared_items/?p=/&share_type=user&username=<email>`

Removes the grant. Removing the last member of a `shared` library reverts it to
`private`. The call is idempotent. Requires `library.update` and an
administrator who also owns the library.

**Response `200`** — `{"success": true}`.

### Leave a shared library {#delete-api2-beshared-repos-repo-id}

`DELETE /api2/beshared-repos/{repo_id}/?share_type=personal`

The recipient removes their own grant; the desktop client's **Leave share**
action calls this. `from=<owner>` is accepted and ignored. The owner cannot
leave their own library (`400`); a caller who is not a member gets `200` without
changing anything. Requires `library.update`.

**Response `200`** — `{"success": true}`.

### Search users {#get-api2-search-user}

`GET /api2/search-user/?q=<pattern>`

The desktop client's share dialog uses this for its user picker. Matches active
accounts by email substring, returns at most 50 results, and escapes `%`/`_`.
An empty query returns an empty list instead of the account directory. Requires
`admin.user.read` and an administrator account.

**Response `200`** — `{"users": [{"email": "…", "name": "Reader", "contact_email": "…", "avatar_url": "…"}]}`.

### Set a library's visibility {#put-api-v2-1-repos-repo-id-visibility}

`PUT /api/repos/{repo_id}/visibility/`

The body sets `visibility` to `private`, `shared` or `public` (JSON or form).

**Body** (JSON) — `{"visibility": "public"}`.

`private` and `public` clear the listed users in the same operation; `shared`
keeps them (and an empty list is allowed). Encrypted libraries can only be
`private`. Requires `library.update`, and the caller must be both an administrator
and the library's owner. This is a
Nanofile extension; the official clients have no endpoint for it.

**Response `200`** — `{"success": true}`.

**Nanofile** — this route is served under `/api/`; it is not part of Seafile's API.

## List groups {#get-api2-groups}

`GET /api2/groups/`

The desktop client's group dialog calls this before showing a share form. It
always answers an empty array: Nanofile has no groups.

**Response `200`** — `[]`.

Requires `library.read`.

## List groups (v2.1) {#get-api-v2-1-groups}

`GET /api/v2.1/groups/?with_repos=<0|1>`

The Android client's library-list chain calls this before loading libraries; a
`404` would reject the whole chain. Always an empty array. `with_repos` accepts
only `0` or `1`; anything else is a `400`.

**Response `200`** — `[]`.

Requires `library.read`.

## Smart link {#get-api-v2-1-smart-link}

`GET /api/v2.1/smart-link/?repo_id=<id>&path=<path>`

Returns a URL that resolves a file's current download endpoint, so a shared
"smart link" always points at the latest version.

**Response `200`** — `{"url": "https://files.example.com/api2/repos/<id>/file/?p=/notes.txt"}`.
The URL requires the reader's credential; it is not a public link. Requires
`file.read`.

**Seafile** — the official reference also documents a token-based smart-link
follow-up (`/api/v2.1/smart-links/{token}/`), which Nanofile does not implement.
