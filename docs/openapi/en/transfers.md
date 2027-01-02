# Uploads and downloads

Source: `server/src/handler/web/upload.rs`,
`server/src/handler/web/download.rs`,
`server/src/handler/web/zip_download.rs`,
`server/src/handler/file.rs`; tests: `server/tests/sync_test.rs`,
`server/tests/upload_link_test.rs`.

## Download file bytes {#get-repos-repo-id-files-path}

`GET /repos/{repo_id}/files/{path}?dl=<0|1>&op=<view|download>`

Streams a file's bytes with the caller's own credential (account token, session
or API key). `dl=1` is Nanofile's alias for an attachment; `op` follows seahub's
`FILE_SERVER_ROOT` convention, where `download` forces
`Content-Disposition: attachment` (the official frontend's download button) and
`view` forces inline (its preview). Any other `op` is a `400`. With neither
parameter the response sets no `Content-Disposition`, so the browser decides.

Supports `Range` (single range; `416` carries `Content-Range: bytes */<size>`),
`If-Range` and `If-None-Match` against a hash of the file's block list. A matching
`If-None-Match` validator answers `304` before `Range` is considered. `If-Range`
keeps the range only when it names a matching strong `ETag`; a weak (`W/`)
validator or a date is a non-match and returns the full `200` body without
`Content-Range`. Because the URL is stable, the response is
`Cache-Control: private, no-cache`: an edit is revalidated, never served from a
week-old cache. Requires `file.read`.

**Headers**

| Header | Meaning |
| --- | --- |
| `Content-Disposition` | `attachment` for `op=download` or `dl=1`; absent for an inline view. |
| `ETag` | Strong validator derived from the file's block list. |
| `Cache-Control` | `private, no-cache`. |

## Uploaded bytes {#get-api-v2-1-repos-repo-id-file-uploaded-bytes}

`GET /api/v2.1/repos/{repo_id}/file-uploaded-bytes/?file_name=<name>&parent_dir=<dir>&blockids=<block_id>,<block_id>`

Resumable-upload state. The field has two different meanings, and the larger
value wins:

- When a staged temp file exists for `parent_dir`/`file_name`, `uploadedBytes` is
  that file's current length in bytes. Chunks may have arrived out of order, so
  the length can exceed the number of bytes received contiguously; the final
  commit requires every byte up to the declared size to be covered, and a gap
  answers `400` (`resumable upload is incomplete: …`).
- Otherwise it is not a byte count: it is the number of block ids in `blockids`
  that this library already stores. `blockids` is a comma-separated list of block
  ids, not JSON, and an absent or empty list means `0`.

**Response `200`** — `{"uploadedBytes": 3145728}` (the staged temp file's length),
with `Accept-Ranges: bytes`.

Requires `file.write`.

## Start a ZIP download {#post-api-v2-1-repos-repo-id-zip-task}

`POST /api/v2.1/repos/{repo_id}/zip-task/`

Creates a token for a zip archive of selected entries.

**Body** (JSON) — `{"parent_dir": "/", "dirents": ["a", "b"]}`.

**Body** (multipart/form-data) — `{"parent_dir": "/", "dirents": ["a", "b"]}`.

The multipart body uses a `parent_dir` field and repeated `dirents` fields
(what the web interface posts).

**Response `200`** — `{"zip_token": "…"}`. The archive is fetched from
[`GET /zip/{token}`](#get-zip-token).

The requested names are de-duplicated and capped at 1000, the same limit as the
batch endpoints (a longer list is a `400` `too many dirents`); an empty list is a
`400`, a selection with no files a `404`, and exceeding the per-archive
entry/byte caps `429`. Requires `file.read`.
