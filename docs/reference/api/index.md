---
description: Every HTTP surface Nanofile serves, the conventions it follows, and where the endpoint reference lives.
---

# API reference

Nanofile speaks Seafile's wire format — the request and response shapes, status
codes and protocol messages that Seafile's clients understand. This section covers
every HTTP surface the server serves:

- the **REST API** on `/api2/` and `/api/v2.1/`, which the official desktop,
  mobile and sync clients call;
- Nanofile's own **`/api/` namespace**, which Seafile does not have: API keys, the
  credential inventory, EXIF metadata and the search index controls;
- the **sync protocol**, **WebDAV**, the **notification WebSocket** and the
  **transfer URLs**, each on its own page, because they are protocols rather than
  REST resources.

The REST operations are documented once, as an OpenAPI 3.1 contract. The
[interactive reference](/reference/api/interactive) renders that document: it
groups the operations by topic and gives each one a Playground that sends a real
request to a server you choose. Every operation also has its own page — the
**API operations** group in the sidebar — carrying the same description, the
capability it needs, its parameters, its responses and the Playground. The
document itself is downloadable from
[`openapi.json`](/openapi.json) (English) and
[`openapi.zh.json`](/openapi.zh.json) (Chinese).

[Seafile API compatibility](/reference/api/compatibility) is the
endpoint-by-endpoint comparison with the official Seafile API reference: which
operations are the same, which differ, and which upstream operations this server
does not implement.

## Surfaces

| Prefix | What it serves |
| --- | --- |
| `/api2/` | The legacy Seafile REST API. The official desktop and mobile clients still use much of it. |
| `/api/v2.1/` | The newer REST API used by the web interface and the mobile clients. |
| `/api/` | Nanofile-specific API — API keys, the credential inventory, search/index controls, EXIF and library visibility. Not part of Seafile's API. |
| `/seafhttp/` | The sync protocol between a client daemon and the server. See [Sync protocol](/reference/api/sync). |
| `/dav/{repo_id}/` | WebDAV. See [WebDAV](/reference/api/webdav). |
| `/notification` | The WebSocket the clients subscribe to for library updates. See [Notification WebSocket](/reference/api/notification). |
| `/files/`, `/blks/`, `/upload-api/`, `/upload-aj/`, `/upload-blks-api/`, `/upload-raw-blks-api/`, `/update-api/`, `/update-aj/`, `/update-blks-api/`, `/zip/`, `/repos/{repo_id}/files/` | Byte transfers. These are the URLs the API returns or the web interface calls; see [Transfer URLs](/reference/api/transfers). |
| `/health` | Operational health probe; answers `200` with the process generation header. Not part of the API and not covered by the OpenAPI document. |

`GET /api2/server-info/` reports the Seafile version this server advertises
(`server.version`, `8.0.0` by default). Clients gate features on that string;
the reference describes the routes this server actually serves, not only the
ones that version implies.

### Public pages

A share link's `link` field points at an HTML page rather than an API endpoint:

| URL | Serves |
| --- | --- |
| `/f/{token}` | A shared file's preview and download page. `POST` submits the password form. |
| `/d/{token}` | A shared folder's listing page. `POST` submits the password form. |
| `/d/{token}/files/{path}` | One file inside a shared folder. |
| `/u/{token}` | An upload link's anonymous upload page. `POST` uploads (with the password form). |

These pages are for browsers; API clients use the share-link and upload-link
operations under **Sharing**.

## Authentication {#authentication}

Every REST operation requires one of the four credentials below, unless it is
marked public. WebDAV authenticates with HTTP Basic (account email plus a WebDAV
API key; see [WebDAV](/reference/api/webdav)), and `/notification/events` with a
signed event JWT (see [Notification WebSocket](/reference/api/notification)).

| Credential | How it is sent | Where it is accepted |
| --- | --- | --- |
| Account token | `Authorization: Bearer <token>`; the legacy `Authorization: Token <token>` is accepted too | Every `/api2/`, `/api/v2.1/` and `/api/` endpoint |
| Session cookie | `seahub-session` cookie, set by signing in at `/accounts/login/`; state-changing requests also need `X-CSRFToken` matching the `sfcsrftoken` cookie | The same API surfaces; the key-management routes accept only an account session — the `seahub-session` cookie or an account token from `POST /api2/auth-token/` — never an API key or a sync token |
| API key | `Authorization: Bearer <key>` for the REST surfaces; on `/seafhttp/`, `Seafile-Repo-Token: <key>` (or `Authorization: Token <key>`) instead | The API surfaces, including Nanofile's `/api/`, limited to the key's capabilities and library scope; with `sync.read`/`sync.write` it also serves `/seafhttp/`, within the same library scope |
| Sync token | `Seafile-Repo-Token: <token>` (or `Authorization: Token <token>`) | `/seafhttp/` only, bound to one library |

`/seafhttp/` accepts a library sync token (what the official clients use), an API
key carrying `sync.read`/`sync.write`, or an account token; the library named in
the URL must be within the credential's scope.

An account token is minted by
[`POST /api2/auth-token/`](/reference/api/operations/post-api2-auth-token) with the
account's username and password. API keys are Nanofile's own credential, with
explicit capabilities and a library scope; the capability model, the presets and
the token-versus-key rules are on
[Authentication and credentials](/reference/api/authentication).

Public operations are
`POST /api2/auth-token/`, `GET /api2/ping/`, `GET /api2/server-info/`, both
`/api2/client-sso-link/` endpoints, `POST /api2/device-wiped/`,
`GET /api/v2.1/upload-links/{token}/upload/`. Everything
else answers `401` without a credential.

A read-only library membership (`r`) satisfies read operations only; writes
answer `403`. An API key additionally needs the matching capability — every
operation page names the capability it requires.

## Library sharing {#library-sharing}

A library is visible only to its owner by default. An **administrator** who owns
a library can set one of three mutually exclusive visibility modes:

| Visibility | Who can see it | Permission |
| --- | --- | --- |
| `private` | the owner | `rw` |
| `shared` | the accounts in `repo_members` | per member: `r` or `rw` (default `r`) |
| `public` | every active account | `r` only |

Only an administrator who owns the library may change any of this; there is no
group sharing and no folder-level sharing (the `p` parameter must be `/`).
Encrypted libraries can only be `private`. These are Nanofile extensions to the
Seafile surface: the official clients render a `shared` library as `srepo`
("Shared with me") and a `public` library as `grepo` with no group id ("Shared
with all"). The `related-users` operation lists the owner and the explicit
members, not every account that can read a public library. The wire contract is
under **Sharing** in the sidebar.

## Terminology

- **Library** (`repo`) — a top-level synced tree. Its id is a 36-character UUID
  and appears in every path as `{repo_id}`.
- **Dirent** — one directory entry. A dirent is a file or a directory, with its
  name, size, modification time and permission.
- **Commit** — an immutable snapshot of a library. Its id is the 40-character
  SHA-1 computed as described in [Seafile compatibility](/dev/protocol#commit-ids).
- **FS object** — a stored file or directory object; its id (`oid`, `fs_id`) is
  the SHA-1 of its serialized form. Directory objects are Seafile version 1.
- **Permission** — read-only `"r"` or read-write `"rw"`. See
  [Library sharing](#library-sharing).

## Requests

- Bodies are JSON (`application/json`), URL-encoded forms, or
  `multipart/form-data` where the operation documents it. An endpoint that
  accepts several encodings parses by `Content-Type`.
- Path parameters are shown as `{repo_id}`; query parameters are separate. Path
  values must be URL-encoded.
- File and directory paths are absolute (`/a/b.txt`) and are passed as `p` (or
  `path`) query parameters, not as URL segments.
- Seafile overloads `POST` on a resource path: `POST /api2/repos/{repo_id}/file/`
  creates, renames, moves or reverts depending on the form's `operation` field;
  copying goes through `/fileops/copy/` and the async-batch endpoints. The operation
  descriptions list the accepted operations.
- Seafile-style boolean query parameters (`reloaddir` and the like) accept
  `true`/`false` case-insensitively, matching seahub's comparison. Typed boolean
  parameters parsed by serde accept only lowercase `true`/`false`.

## Responses

Successful bodies are JSON unless the operation streams bytes. Errors are JSON
with an `error_msg` field:

```json
{ "error_msg": "Library not found." }
```

Two shapes are special:

- A failed authentication answers `401` with both DRF's `detail` and Seafile's
  `error_msg`, so either client style reads a message:
  `{"detail": "…", "error_msg": "…"}`.
- The login endpoint reports failures as DRF serializer errors:
  `{"non_field_errors": ["…"]}`. On the sync commit and file-lock paths a locked
  file answers `403` with the plain text `File <path> is locked`, because the
  sync daemon parses that body with a regular expression. A REST or WebDAV
  deletion of a file locked by another account answers `423` instead (an
  `error_msg` JSON body on REST, an empty body on WebDAV).

### Status codes

| Status | Meaning |
| --- | --- |
| `200` | Success. |
| `201` | Created (directory creation). |
| `204` | Success with no body (WebDAV); REST deletions answer `200` with `{"success": true}`. |
| `400` | Malformed request, missing parameter, or invalid value. |
| `401` | Missing or invalid credential. |
| `403` | Authenticated but not allowed: read-only library, missing capability, disabled account. |
| `404` | The object does not exist or is not visible to the caller. |
| `408` | The request exceeded `server.request_timeout_secs`; API requests get a JSON `error_msg`, Web pages render the 408 error page. |
| `409` | Conflict, e.g. the library HEAD moved while a change was being committed, replacing a directory with a file, or creating a user that already exists. |
| `413` | The request body exceeds the configured limit. |
| `423` | A REST or WebDAV deletion targets a file locked by another account (JSON `error_msg` on REST, empty body on WebDAV). |
| `429` | Rate limited. |
| `440` | Seafile: the library password is required. |
| `441` | Seafile: the library password hash (`magic`) is required, or the write target does not exist. |
| `442` | Seafile: the uploaded entry exceeds the size limit. |
| `443` | Seafile: the storage quota is exceeded. |
| `444` | Seafile: the library was deleted. |
| `445` | Seafile: the library is corrupted. |
| `446` | Seafile: blocks are missing for an uploaded file. |
| `500` | Internal error. |
| `503` | Temporarily unavailable: the notification WebSocket connection limit is reached. There is no HTTP maintenance mode. |
| `520` | Seafile: the operation failed. |

## Ids and timestamps

- `repo_id` is a 36-character UUID. `commit_id`, `file_id`, `fs_id`, `oid` and
  `block_id` are 40-character lowercase SHA-1 hex strings.
- Most timestamps are Unix epoch **seconds** encoded as JSON numbers. A few
  newer endpoints use RFC 3339 strings (`file/detail/`, `search-file`), and
  `dir/detail/` reports a numeric `mtime` where seahub reports a string. The
  operation that behaves differently says so.

## Limits and policies

- JSON and form bodies are capped by `server.max_json_body_mb` (64 MiB by
  default); upload routes use `server.max_upload_size_mb` (4096 MiB).
- A request times out after `server.request_timeout_secs` (600 seconds).
- Search is limited per user per minute (`auth.search_max_per_minute`); login
  failures trigger a per-address lockout (`auth.max_login_attempts`).
- Pagination defaults and caps are documented per operation. `search` defaults
  to 10 hits per page with a maximum of 100; `search-file` is capped at 200 hits
  in total; the activity feed defaults to 25; the trash defaults to 50.
- CORS is answered for the origins in `server.cors_allowed_origins` (the site
  URL by default) on the API and transfer routes. WebDAV deliberately does not
  get the CORS layer. Cross-origin browser calls authenticate with a bearer
  account token or API key; the server does not send
  `Access-Control-Allow-Credentials`, does not allow `X-CSRFToken` in
  preflight, and the session cookie is `SameSite=Lax`, so a cross-origin page
  cannot use a cookie session together with CSRF protection.

## Compatibility with Seafile

Each operation page ends with a **Seafile** note. The full comparison — every
operation in the official API reference, grouped the way that reference groups
them, plus the endpoints Seafile's server has but its reference does not
document — is in [Seafile API compatibility](/reference/api/compatibility).

- **Same** — the same method and path template; the response is documented on
  the operation page and may carry Nanofile-specific additions.
- **Differs** — the feature exists but the method, path, credential or response
  shape is different; the note says how.
- **Missing** — not implemented; the note gives the closest alternative.
