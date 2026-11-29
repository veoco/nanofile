# Uploads and downloads

Source: `server/src/handler/web/upload.rs`,
`server/src/handler/web/download.rs`,
`server/src/handler/web/zip_download.rs`,
`server/src/handler/file.rs`; tests: `server/tests/sync_test.rs`,
`server/tests/upload_link_test.rs`.

## Download file bytes {#get-repos-repo-id-files-path}

`GET /repos/{repo_id}/files/{path}?dl=<0|1>`

Streams a file's bytes with the caller's own credential (account token, session
or API key). `dl=1` forces `Content-Disposition: attachment`; the default is
inline, which is what the preview uses.

Supports `Range` (single range; `416` carries `Content-Range: bytes */<size>`)
and `If-None-Match` against a hash of the file's block list. A matching
validator answers `304` before `Range` is considered. Because the URL is stable,
the response is `Cache-Control: private, no-cache`: an edit is revalidated, never
served from a week-old cache. Requires `file.read`.

## Uploaded bytes {#get-api-v2-1-repos-repo-id-file-uploaded-bytes}

`GET /api/v2.1/repos/{repo_id}/file-uploaded-bytes/?file_name=<name>&parent_dir=<dir>&blockids=<json>`

Resumable-upload state: how many bytes of this file the server already holds.
A staged temp file's offset wins over the count of uploaded blocks.

**Response `200`** — `{"uploadedBytes": 1048576}`, with
`Accept-Ranges: bytes`.

Requires `file.write`.

## Start a ZIP download {#post-api-v2-1-repos-repo-id-zip-task}

`POST /api/v2.1/repos/{repo_id}/zip-task/`

Creates a token for a zip archive of selected entries.

**Body** — JSON `{"parent_dir": "/", "dirents": ["a", "b"]}`, or
`multipart/form-data` with a `parent_dir` field and repeated `dirents` fields
(what the web interface posts).

**Response `200`** — `{"zip_token": "…"}`. The archive is fetched from
[`GET /zip/{token}`](#get-zip-token).

The requested names are de-duplicated and bounded; an empty list is a `400`, a
selection with no files a `404`, and exceeding the per-archive entry/byte caps
`429`. Requires `file.read`.

## Download one block (Nanofile namespace) {#get-api-transfers-blks-token-file-id-block-id}

`GET /api/transfers/blks/{token}/{file_id}/{block_id}`

The earlier self-contained spelling of the block URL, with the file id in the
path. It is still served from the Nanofile namespace so links handed out before
the change keep working. The token is minted by
[`GET /api2/repos/{repo_id}/files/{file_id}/blks/{block_id}/download-link/`](/reference/api/libraries#get-api2-repos-repo-id-files-file-id-blks-block-id-download-link)
and names the file whose blocks it may serve; the endpoint still checks that the
requested block belongs to that file. Blocks are content-addressed and immutable,
so the response carries `Cache-Control: max-age=3600`.

**Nanofile** — this spelling is not part of Seafile's API; the fileserver shape
`/blks/{token}/{block_id}` is on [Transfer URLs](/reference/api/transfers#get-blks-token-block-id).

