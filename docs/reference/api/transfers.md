---
description: The capability URLs that move bytes — downloads, uploads, block transfers and ZIP archives.
---

# Transfer URLs

Moving bytes happens in two halves. The REST operations — the file-content
endpoint, resumable-upload state, the block download and the ZIP task — are in
the **Uploads and downloads** group of the
[interactive reference](/reference/api/interactive). This page documents the URLs
those operations hand out and the clients post to.

Most of these URLs are not authenticated with an account token directly: the API
mints a short-lived **capability URL** (`/files/<token>/<filename>`,
`/upload-api/<token>`, `/blks/<token>/…`) and the client fetches or posts to it.
The link operations live in the **Libraries** group
([`GET /api2/repos/{repo_id}/upload-link/`](/reference/api/operations/get-api2-repos-repo-id-upload-link)
and its siblings).

## How a transfer works

1. The client calls
   [`GET /api2/repos/{repo_id}/upload-link/`](/reference/api/operations/get-api2-repos-repo-id-upload-link)
   (or `.../update-link/`), which returns an absolute URL carrying a token bound
   to that library, user and directory.
2. The client posts `multipart/form-data` to that URL. The link endpoints accept
   the same form: an optional `parent_dir` (upload) or `target_file` (update), a
   `relative_path`, a `replace` flag, and one `file` part per file.
3. For a download,
   [`GET /api2/repos/{repo_id}/file/`](/reference/api/operations/get-api2-repos-repo-id-file)
   returns a `/files/<token>/<filename>` URL; fetching it streams the bytes and
   supports `Range`, `If-Range` and `If-None-Match`.

Tokens are in-memory and short lived. They are re-checked against the library's
current membership on use, so revoking access invalidates outstanding links.

## Download a file by link {#get-files-token-filename}

`GET /files/{token}/{filename}`

Streams the file named when the token was minted; the filename segment only
feeds `Content-Disposition` and the content type, exactly like seafile-server's
`accessCB` (the token is the authority). Same `Range`, `If-Range` and
`If-None-Match` handling as
[the file-content endpoint](/reference/api/operations/get-repos-repo-id-files-path).
The token's permission is re-checked on every request; an invalid or expired
token is a `400`.

The token URL is unique per issuance, so it is cacheable for an hour
(`Cache-Control: max-age=3600`).

## Download one block {#get-blks-token-block-id}

`GET /blks/{token}/{block_id}`

Serves one block of a file, for clients that decrypt block by block. Blocks are
content-addressed and immutable, so they carry `Cache-Control: max-age=3600`.

The URL keeps the fileserver's two-segment shape; the token is minted by
[`GET /api2/repos/{repo_id}/files/{file_id}/blks/{block_id}/download-link/`](/reference/api/operations/get-api2-repos-repo-id-files-file-id-blks-block-id-download-link),
is bound to the library and caller, and names the file whose blocks it may
serve. The endpoint still checks that the requested block belongs to that file.

## Upload a file {#post-upload-api-token}

`POST /upload-api/{token}`

Uploads one or more files to the directory named by `parent_dir`, which
defaults to the directory bound into the token when omitted. The body is
`multipart/form-data`:

| Field | Required | Meaning |
| --- | --- | --- |
| `file` | yes | File contents; the part's filename is the entry name. Repeat the part for multiple files. |
| `parent_dir` | no | Target directory; defaults to the token's directory. It must exist or be created below the library root. |
| `relative_path` | no | Sub-path below the target; must not start with `/`. `//` in `parent_dir` is rejected. |
| `replace` | no | `1`/`true` replaces an existing file; a directory at that path answers `409`. Ignored for a token from a share upload link, which is add-only (see [Upload a file from the browser](#post-upload-aj-token)). |
| `last_modify` | no | RFC 3339 mtime for a single file. |
| `last_modify_list` | no | Comma-separated RFC 3339 mtimes, one per file. |

`POST /upload-aj/{token}` answers a JSON array of the committed files. The
`-api` form answers the file id as plain text, or tab-separated ids for a
multi-file request; `ret-json` switches it to the same JSON array.

```json
[{ "id": "…", "name": "notes.txt", "size": 1204 }]
```

**Resumable uploads** — send `Content-Range: bytes <start>-<end>/<total>` and
`Content-Length`; each chunk is staged in a temp file and the final chunk
commits. The final chunk only commits when the ranges received so far cover every
byte of the declared total from offset 0: a gap (for example, a restart that lost
the temp file and resumed at the final chunk) or changing the declared size
mid-upload is a `400`. A chunked request carries exactly one file.
`/upload-aj/{token}`, `/upload-api/{token}`, `/update-aj/{token}` and
`/update-api/{token}` implement this; `/api2/repos/{repo_id}/file/` rejects a
request carrying `Content-Range` with `400`. See
[uploaded bytes](/reference/api/operations/get-api-v2-1-repos-repo-id-file-uploaded-bytes).

Requires a write token. For an encrypted library the library key must be cached
first: supply the library password through `?op=setpassword` (or the v2.1
`set-password/`); minting the repo upload link itself does not do that. A
shareable upload link (`/api/v2.1/upload-links/`) is refused for an encrypted
library.

## Upload a file from the browser {#post-upload-aj-token}

`POST /upload-aj/{token}`

The browser form target, same multipart fields and response as
[`POST /upload-api/{token}`](#post-upload-api-token). The web interface reaches
it through the `from=web` upload link.

The token handed out by a share upload link (`/api/v2.1/upload-links/`) is
**add-only**: `replace=1` is ignored, and a file whose name already exists is
stored under a unique name (`name (1).ext`) instead of overwriting it. The public
upload page never sends `replace`, and this keeps an anonymous link holder from
replacing files the link creator already had in the directory.

## Update a file {#post-update-api-token}

`POST /update-api/{token}`

`POST /update-aj/{token}`

Replaces an existing file's contents. Multipart body with:

| Field | Required | Meaning |
| --- | --- | --- |
| `file` | yes | New contents; exactly one file part. |
| `target_file` | yes | Absolute path of the existing file. A missing target answers `441`. |
| `relative_path` | no | Sub-path below the file's directory. |
| `last_modify` | no | RFC 3339 mtime. |
| `head` | no | Accepted for the desktop client's optimistic base; the commit is serialized on the current HEAD. |

`replace` is kept for symmetry; an update always replaces. A request without
`file` (or `target_file`) answers `400` and changes nothing. The default success
body is the file id as plain text; `ret-json` answers
`[{"id": "…", "name": "…", "size": 1204}]`.

`POST /update-aj/{token}` takes the same fields and answers the JSON array.

`/update-api/{token}` and `/update-aj/{token}` also implement resumable uploads
(`Content-Range` with one file part); see
[Upload a file](#post-upload-api-token).

## Upload blocks {#post-upload-blks-api-token}

`POST /upload-blks-api/{token}`

The mobile clients' block-level upload, minted by the upload-blocks link.

Without `commitonly`, each `file` part is one block: the part's filename is the
block id and must equal `sha1(contents)`; a mismatch is a `400`. Every block is
charged to the quota as it is stored (`443` when over).

With `commitonly`, the request is a form with `parent_dir`, `file_name`,
`blockids` (a JSON array), `file_size` and an optional `replace`; the server
assembles the file from blocks already uploaded. `blockids` may be empty only
for a zero-byte file. The success body is the file id as plain text — or
`[{"id": "…", "name": "…", "size": 0}]` when `ret-json` is present. With
`replace=1`, a `file_name` that names an existing directory is refused with
`409`: a file never replaces a collection.

Encrypted libraries are refused: this API names blocks by the plaintext SHA-1,
which cannot hold for server-side encryption.

### Raw blocks {#post-upload-raw-blks-api-token}

`POST /upload-raw-blks-api/{token}`

The raw half of the mobile block flow, minted by
[`POST /api2/repos/{repo_id}/upload-blks-link/`](/reference/api/operations/post-api2-repos-repo-id-upload-blks-link)
together with the commit URL. Each `file` part is one block: the part's filename
is the block id and must equal `sha1(contents)`. The response is
`{"success": true}`; the block list is committed through
`/upload-blks-api/{token}?commitonly=true`.

## Update blocks {#post-update-blks-api-token}

`POST /update-blks-api/{token}`

The update counterpart, minted by the update-blocks link
([`GET /api2/repos/{repo_id}/update-blks-link/`](/reference/api/operations/get-api2-repos-repo-id-update-blks-link)).
The body is the commit form: `target_file` (the existing file's absolute path),
`blockids` (a JSON array) and `file_size`; `commitonly` goes in the query
string. The server replaces that file in place. A missing target answers `441`
(`SEAF_HTTP_RES_NOT_EXISTS`), and a target that is a directory is refused with
`409`.

The block ids must already be in the store (upload them through the
`/upload-blks-api/{token}` block phase first). Encrypted libraries are refused
for the same reason as the upload form.

## Download the ZIP archive {#get-zip-token}

`GET /zip/{token}`

Streams the archive and consumes the token. The entry list is fixed when the
token is minted; on use the server only re-checks the user's permission, so a
revoked user cannot download an archive minted before the revocation. One
download per token. The token itself is minted by
[`POST /api/v2.1/repos/{repo_id}/zip-task/`](/reference/api/operations/post-api-v2-1-repos-repo-id-zip-task).

## Rendered assets {#get-avatar-image}

`GET /avatar/render_primary/{email}/{size}/`

The image bytes behind the avatar URL that
[`GET /api2/avatars/user/{email}/resized/{size}/`](/reference/api/operations/get-api2-avatars-user-email-resized-size)
returns. Served without authentication, because avatar URLs are embedded in
pages and clients; an unknown user or an account without an avatar gets the
default-avatar SVG. Thumbnails are generated and cached on first access
(`Cache-Control: private, max-age=86400`).

The path is seahub's public `avatar_render_primary` view — the one its
`primary_avatar` template tag points `<img>` at. Seahub answers that view with a
redirect to `/media/avatars/…`; this server has no `/media` prefix and serves
the bytes directly instead, so a browser gets the image either way.

## Seafile differences {#seafile-differences}

The transfer flow and field names match seahub. Differences:

- the returned upload/update URLs are `/upload-api/<token>` and
  `/update-api/<token>` rather than `/seafhttp/upload-api/<token>` (clients use
  the returned URL verbatim);
- the download URL is `/files/<token>/<filename>` at the root, the same path the
  fileserver registers;
- `POST /api2/repos/{repo_id}/file/` also accepts a direct multipart upload,
  which the official reference does not document;
- a missing `parent_dir` falls back to the directory bound into the token, which
  the fileserver instead rejects;
- `head` on an update is accepted but the commit is serialized on the current
  HEAD; `replace` also accepts `true`.
