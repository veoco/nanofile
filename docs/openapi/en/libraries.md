# Libraries

Source: `server/src/handler/repos.rs`, `server/src/handler/password.rs`,
`server/src/handler/chunked_upload.rs`,
`server/src/service/repo/service.rs`, `server/src/service/repo/password.rs`.

## List libraries {#get-api2-repos}

`GET /api2/repos/`

Returns every library the caller can reach: owned libraries, libraries shared
with them, and libraries an administrator published to all accounts. The official
clients apply their own ordering. A library-scoped API key only sees its bound
libraries.

**Response `200`**

```json
[
  {
    "id": "…",
    "name": "Docs",
    "desc": "",
    "owner": "user@example.com",
    "owner_name": "User",
    "encrypted": false,
    "size": 22020651,
    "mtime": 1760000000,
    "permission": "rw",
    "head_commit_id": "…",
    "version": 1,
    "repo_version": 1,
    "type": "repo",
    "virtual": false,
    "root": "…",
    "salt": null
  }
]
```

`type` is `repo` for an owned library, `srepo` for one shared with the caller,
and `grepo` for a library published to every account. A `grepo` entry has no
`groupid`, reports `owner: "Organization"`, and adds `share_from` /
`share_from_name` for the account that published it; the official desktop client
renders that combination in its "Shared with all" category.

`permission` is `"rw"` or `"r"`. `version` is the library format version;
SeaDrive's repo-list parser requires the key and skips entries whose value is 0.
The same value is also emitted as `repo_version`, the name the create and
download-info responses use. For an encrypted library the response also carries
`enc_version`, and `magic`/`random_key`/`salt` where the caller is entitled to
them. See [Sharing](/reference/api/sharing#library-sharing) for who may set a
library's visibility.

## Create a library {#post-api2-repos}

`POST /api2/repos/`

Creates a library owned by the caller. Bodies may be JSON, URL-encoded forms
(desktop client) or `multipart/form-data` (Android), chosen by `Content-Type`.

**Body** (JSON) — `{"name": "Docs", "desc": "Team documentation"}`.

**Body** (form) — `{"name": "Docs", "desc": "Team documentation"}`.

**Body** (multipart/form-data) — `{"name": "Docs", "desc": "Team documentation"}`.

| Field | Required | Meaning |
| --- | --- | --- |
| `name` | yes | Library name. |
| `desc` | no | Description. |
| `repo_id` | no | Client-chosen UUID for a cloned library. |
| `encrypted` | no | `1` marks an encrypted library. `magic`, `random_key` or an `enc_version` of `2` or more also make it encrypted; a `pwd_hash` only counts as encryption material when `pwd_hash_algo` is also present. |
| `enc_version` | for encrypted libraries | Encryption version; only `2` and `4` are accepted. A value of `2` or more forces an encrypted library, it is not ignored. |
| `magic`, `random_key`, `salt` | no | Encryption material a client computes itself: `magic` must be 64 hex characters, `random_key` 96, and `enc_version` 4 also requires a non-empty `salt`. When the `pwd_hash` triple is present, `magic` is dropped and the verifier is used instead. |
| `pwd_hash`, `pwd_hash_algo`, `pwd_hash_params` | no | The Seafile 11+ password verifier triple, sent when `/api2/server-info/` advertised an algorithm. The three fields must be sent together: without `pwd_hash_algo` the hash and params are silently discarded, so a lone `pwd_hash` creates a plain library unless `magic`/`random_key` or `enc_version >= 2` says otherwise — and if that request also sends `encrypted: 1` it answers `400` (`magic must be 64 hex chars`). |
| `passwd` | no | A plaintext password the server hashes itself. |

Encryption material is taken from the request, never guessed: send the whole
`pwd_hash` triple, or the client-side `magic`/`random_key`/`salt`, or a plaintext
`passwd` and let the server derive the rest.

**Response `200`** — the created library in the `GET /api2/repos/{repo_id}/` shape.

```json
{
  "id": "…",
  "name": "Docs",
  "desc": "Team documentation",
  "owner": "user@example.com",
  "owner_name": "user",
  "encrypted": false,
  "size": 0,
  "mtime": 1760000000,
  "permission": "rw",
  "head_commit_id": "0000000000000000000000000000000000000000",
  "version": 1,
  "type": "repo",
  "virtual": false,
  "root": null,
  "salt": null,
  "repo_version": 1,
  "repo_id": "…",
  "repo_name": "Docs",
  "email": "user@example.com"
}
```

Requires `library.create`. The sync daemon treats any other status as a
failure, so creation answers `200`, not `201`.

An encrypted library is created by a client, which alone holds the password; the
server stores `magic`/`random_key` (or the `pwd_hash` triple) and can never
decrypt its blocks. `passwd` is for clients that let the server derive those
values.

## Get a library {#get-api2-repos-repo-id}

`GET /api2/repos/{repo_id}/`

Returns one library's metadata in the list shape, including `permission` and
`head_commit_id`. A library with no commit yet reports `head_commit_id` as the
all-zero sentinel (`000…0`, the same value `GET /seafhttp/repo/{repo_id}/commit/HEAD`
answers) and `root: null`; official clients require a 40-character object id
there, so the sentinel stands in for "no HEAD".

**Response `200`**

```json
{
  "id": "…",
  "name": "Docs",
  "desc": "",
  "owner": "user@example.com",
  "owner_name": "User",
  "encrypted": false,
  "size": 22020651,
  "mtime": 1760000000,
  "permission": "rw",
  "head_commit_id": "…",
  "version": 1,
  "type": "repo",
  "virtual": false,
  "root": "…",
  "salt": null,
  "repo_version": 1
}
```

## Modify a library {#post-api2-repos-repo-id}

`POST /api2/repos/{repo_id}/?op=…`

Seafile overloads this path; the query's `op` selects the operation:

| `op` | Body | Meaning |
| --- | --- | --- |
| `rename` | `repo_name` (JSON, form or multipart) | Rename; owner only. |
| `update` | JSON `{repo_name?, description?, history_limit?, history_ttl_days?}` | Update metadata; owner only. |
| `setpassword` | `password` (JSON, form or multipart) | Verify an encrypted library's password; wrong password is `400` `Incorrect password`. |
| `checkpassword` | `magic` (JSON, form or multipart) | Check a client-computed `magic`. |
| *omitted* | `password` | The desktop client's password form; same as `setpassword`, but the response differs for a missing field. |

**Body** (JSON)

```json
{
  "repo_name": "Docs",
  "description": "Team documentation",
  "history_limit": 30,
  "history_ttl_days": 7
}
```

The fields depend on `op`: `rename` sends `repo_name`, the password operations
send `password` or `magic`, and `update` sends the metadata object.

**Response `200`** — `"success"` (a JSON string) for `rename`/`update`; the
password operations return `{"success": true}`.

Wrong-password checks share one per-(user, library) limiter; repeated failures
answer `429`. On this legacy path `rename`/`update` require `library.update`, and
the password operations also require `library.password`; v2.1's `set-password/`
needs `library.password` alone. An API key also needs write permission on the
library. Account tokens and browser sessions satisfy every capability, so their
behavior matches Seafile.

## Delete a library {#delete-api2-repos-repo-id}

`DELETE /api2/repos/{repo_id}/`

Moves the library to the trash. Its content is archived and can be restored from
the deleted-libraries endpoints, or permanently deleted from there.

**Response `200`** — `"success"`. Requires `library.delete`; owner only.

## List libraries (v2.1) {#get-api-v2-1-repos}

`GET /api/v2.1/repos/`

The v2.1 shape used by the mobile clients and the web interface.

**Response `200`**

```json
{
  "repos": [
    {
      "repo_id": "…",
      "repo_name": "Docs",
      "repo_desc": "",
      "permission": "rw",
      "encrypted": false,
      "type": "mine",
      "size": 22020651,
      "last_modified": "2026-10-24T09:00:00+00:00",
      "mtime": 1760000000,
      "owner_email": "user@example.com",
      "owner_name": "User",
      "owner_contact_email": "user@example.com"
    }
  ]
}
```

`type` is `mine` for a library the caller owns, `shared` for one shared with
them, and `public` for a library published to every account (read-only).
`last_modified` is RFC 3339; `mtime` is the same instant as Unix seconds. An
encrypted library with `enc_version` 3 or 4 also carries `salt`, the per-library
salt the client needs to derive its key; the key is omitted for other libraries.
Requires `library.read`.

## Get a library (v2.1) {#get-api-v2-1-repos-repo-id}

`GET /api/v2.1/repos/{repo_id}/`

One library, in the same shape as a list item.

**Response `200`**

```json
{
  "repo_id": "…",
  "repo_name": "Docs",
  "repo_desc": "",
  "permission": "rw",
  "encrypted": false,
  "type": "mine",
  "size": 22020651,
  "last_modified": "2026-10-24T09:00:00+00:00",
  "mtime": 1760000000,
  "owner_email": "user@example.com",
  "owner_name": "User",
  "owner_contact_email": "user@example.com"
}
```

Requires `library.read`.

## Delete a library (v2.1) {#delete-api-v2-1-repos-repo-id}

`DELETE /api/v2.1/repos/{repo_id}/`

Same operation as the legacy path.

**Response `200`** — `"success"`. Requires
`library.delete`.

## Get the default library {#get-api2-default-repo}

`GET /api2/default-repo/`

Seahub's primary-library lookup.

**Response `200`** — `{"exists": true, "repo_id": "…"}` or `{"exists": false}`.
Requires `library.read`. A bound key only sees a default library inside its scope.

## Create the default library {#post-api2-default-repo}

`POST /api2/default-repo/`

Finds the user's default library, creating one named "My Library" when the user
owns none. The route itself is the request; there is no body.

**Response `200`** — `{"repo_id": "…"}`. Requires `library.create`. A bound key
whose default library is outside its scope gets `403` instead of an inaccessible
library id.

## Mint sync tokens {#get-api2-repo-tokens}

`GET /api2/repo-tokens/?repos=<id>,<id>`

Returns one repository sync token per requested library the caller can read.
Tokens the caller cannot mint are omitted rather than failing the batch. Account
tokens follow seahub's read-permission rule when the token is minted; the token
itself carries no permission, and every `/seafhttp` write is checked against the
caller's current membership. An API key additionally requires the library not to
be a read-only (`r`) binding, because its ceiling is not carried by the token;
such a library is omitted.

**Response `200`**

```json
{ "…": "…" }
```

The map is `repo_id → token`. Tokens are accepted only by `/seafhttp/`
(`Seafile-Repo-Token`), expire after `auth.sync_token_ttl_days`, and die with
their library. Requires the `sync.token` capability, which implies `sync.write`
and `sync.read`. Because minting is a state change served on `GET`, a browser
session must send `X-CSRFToken`; bearer credentials need nothing extra.

**Seafile** — this is seahub's legacy `/api2/repo-tokens/`; the official API
reference documents the newer `/api/v2.1/repos/{repo_id}/repo-api-tokens/`
surface instead, which Nanofile does not implement. Use an API key when you need
a long-lived, scoped HTTP credential.

## Download info {#get-api2-repos-repo-id-download-info}

`GET /api2/repos/{repo_id}/download-info/`

The sync client's handshake: it returns the server-side library metadata plus a
fresh sync token.

**Response `200`**

```json
{
  "repo_id": "…",
  "repo_name": "Docs",
  "token": "…",
  "email": "user@example.com",
  "permission": "rw",
  "relay_id": null,
  "relay_addr": null,
  "relay_port": null,
  "enc_version": 0,
  "encrypted": "",
  "magic": null,
  "random_key": null,
  "salt": null,
  "repo_version": 1
}
```

`permission` is always present (`"rw"` or `"r"`); `encrypted` is `1` for an
encrypted library and the empty string otherwise. `magic`, `random_key` and
`salt` are always present and `null` for a plain library; an encrypted library
fills them (or the `pwd_hash` verifier) as applicable. A library whose password
is checked with a `pwd_hash` verifier reports `magic: null` and adds the
`pwd_hash`, `pwd_hash_algo` and `pwd_hash_params` keys. Requires read permission
and the `sync.token` capability; an API key also needs the library not to be a
read-only binding. The token carries no permission: sync writes are checked
against the caller's current membership. A read-only key cannot mint one for that
binding, so it should present the key itself as `Seafile-Repo-Token` for the sync
protocol.

Because this mints a credential on a `GET`, a browser session must send
`X-CSRFToken`; bearer credentials need nothing extra.

## Upload link {#get-api2-repos-repo-id-upload-link}

`GET /api2/repos/{repo_id}/upload-link/?p=<dir>&from=web&replace=1`

Returns an absolute URL the caller posts files to.

| Query | Meaning |
| --- | --- |
| `p` | Target directory, default `/`. |
| `from` | `web` returns the browser form endpoint (`/upload-aj/<token>`); otherwise the client endpoint (`/upload-api/<token>`). |
| `replace` | `1` asks the uploader to replace an existing file instead of failing. |

**Response `200`** — `"https://files.example.com/upload-aj/<token>"` for
`from=web`. Requires write
permission and `file.write`. Unlike the anonymous upload links, this one is also
minted for an encrypted library; the uploader must supply the library password
first (`?op=setpassword` or the v2.1 `set-password/`), otherwise the upload
answers
`440`. Because this mints a credential on a `GET`, a browser session must send
`X-CSRFToken`; bearer credentials need nothing extra.

The link's token is valid for one directory; see
[Uploads and downloads](/reference/api/transfers#post-upload-api-token).

## Update link {#get-api2-repos-repo-id-update-link}

`GET /api2/repos/{repo_id}/update-link/?p=<dir>&from=web`

Returns an absolute URL for updating existing files; the body is a JSON string,
as for the upload link.

**Response `200`** — `"https://files.example.com/update-api/<token>"`.

Requires write permission and `file.write`. Because this mints a credential on a
`GET`, a browser session must send `X-CSRFToken`; bearer credentials need
nothing extra.

## Upload blocks link {#get-api2-repos-repo-id-upload-blks-link}

`GET /api2/repos/{repo_id}/upload-blks-link/?p=<dir>`

Returns the URL for the chunked block upload endpoints used by the mobile
clients (`/upload-blks-api/<token>`). Encrypted libraries refuse it.

**Response `200`** — `"https://files.example.com/upload-blks-api/<token>"`.

Requires write permission and `file.write`. Because this mints a credential on a
`GET`, a browser session must send `X-CSRFToken`; bearer credentials need
nothing extra.

### Mobile block handshake {#post-api2-repos-repo-id-upload-blks-link}

`POST /api2/repos/{repo_id}/upload-blks-link/?p=<dir>`

The iOS large-file flow. The body is a form with `blklist`, a comma-separated
list of the client's block ids; the answer tells it which blocks this server
still needs and gives it the two URLs bound to one short-lived token.

**Body** (form) — `{"blklist": "…"}`.

**Response `200`**

```json
{
  "rawblksurl": "https://files.example.com/upload-raw-blks-api/<token>",
  "commiturl": "https://files.example.com/upload-blks-api/<token>?commitonly=true&ret-json=true",
  "blklist": ["…"]
}
```

Requires write permission and `file.write`; malformed block ids are rejected
with `400`.

## Update blocks link {#get-api2-repos-repo-id-update-blks-link}

`GET /api2/repos/{repo_id}/update-blks-link/?p=<dir>`

The update counterpart of the upload-blocks link, for updating an existing file
block by block. Encrypted libraries refuse it. Returns a URL on
`/update-blks-api/<token>`, whose commit body names the target with
`target_file`.

**Response `200`** — `"https://files.example.com/update-blks-api/<token>"`.

Requires write permission and `file.write`. Because this mints a credential on a
`GET`, a browser session must send `X-CSRFToken`; bearer credentials need
nothing extra.

## Block download link {#get-api2-repos-repo-id-files-file-id-blks-block-id-download-link}

`GET /api2/repos/{repo_id}/files/{file_id}/blks/{block_id}/download-link/`

Returns an absolute URL that serves one block of a file, used by mobile clients
that download blocks individually.

**Response `200`** — `"https://files.example.com/blks/<token>/<block_id>"`.
Requires read permission
and the `file.write` capability (the minted link is a transfer credential).
Because this mints a credential on a `GET`, a browser session must send
`X-CSRFToken`; bearer credentials need nothing extra.

Unlike seahub, the link is issued even when the account is over its storage
quota; quota is enforced on the write paths only.

## Set an encrypted library's password {#post-api-v2-1-repos-repo-id-set-password}

`POST /api/v2.1/repos/{repo_id}/set-password/`

Verifies the password of an encrypted library before a client downloads from it.

**Body** (JSON) — `{"password": "…"}`.

**Response `200`** — `{"success": true}`. A wrong password answers `440` with
`{"error_msg": "repo password is required"}`. Repeated failures answer `429`.
Requires read permission and the `library.password` capability.

**Seafile** — same route. The legacy `/api2/repos/{repo_id}/?op=setpassword`
form answers `400` instead, because the desktop client branches on status and iOS
matches the message.

## Change an encrypted library's password {#put-api-v2-1-repos-repo-id-set-password}

`PUT /api/v2.1/repos/{repo_id}/set-password/?operation=change-password`

Rotates the library-wide encryption password.

**Body** (JSON) — `{"old_password": "…", "new_password": "…"}`.

**Response `200`** — `{"success": true}`. Owner only, because rotating the
password rewrites the library-wide key material for every member. Repeated wrong
old passwords answer `429`.

With `?operation=check-password` the endpoint instead reports whether the current
user has already supplied the password: `{"is_set": true|false}`. Any other
operation is a `400`.

**Seafile** — same route and operations.
