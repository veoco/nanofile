# API keys and credentials

Source: `server/src/handler/api_key.rs`, `server/src/handler/credential.rs`,
`server/src/handler/devices.rs`, `server/src/service/api_key.rs`,
`server/src/domain/capability/`.

## Get the capability catalog {#get-api2-api-keys-catalog}

`GET /api/keys/catalog/`

Returns the capabilities, presets and lifetime options, so a client can render
the same picker as the settings page.

**Response `200`**

```json
{
  "capabilities": [
    { "id": "file.write", "domain": "file", "write": true, "enforced_by": ["POST /api2/repos/{repo_id}/file/"], "implies": ["file.read"] }
  ],
  "presets": [
    { "id": "webdav_rw", "capabilities": ["webdav.read", "webdav.write"] },
    { "id": "ci_upload", "capabilities": ["library.read", "file.read", "file.write", "upload_link.read", "upload_link.write"] }
  ],
  "ttl_presets_days": [7, 30, 90, 180, 365],
  "max_ttl_days": 0
}
```

The set of capabilities returned depends on whether the caller is an
administrator: the `admin.*` capabilities are only offered to admins.
`max_ttl_days` is `0` when the server sets no upper bound. `implies` lists the
transitive capabilities the grant also confers; each preset's `capabilities`
array is already fully expanded, so it includes the implied entries.

Requires an account session; API keys are rejected with `403`.

**Nanofile** — this route is served under `/api/`; it is not part of Seafile's API.

## List API keys {#get-api2-api-keys}

`GET /api/keys/`

**Response `200`**

```json
{
  "keys": [
    {
      "id": 1,
      "name": "backup script",
      "key_prefix": "a1b2c3d4",
      "capabilities": ["library.read", "file.read"],
      "all_repos": false,
      "repos": [{ "repo_id": "…", "permission": "r" }],
      "created_at": 1760000000,
      "expires_at": 1762592000,
      "last_used_at": 1760100000
    },
    {
      "id": 2,
      "name": "ci",
      "key_prefix": "f0e1d2c3",
      "capabilities": ["file.read", "file.write"],
      "all_repos": false,
      "repos": [{ "repo_id": "…", "permission": "rw" }],
      "created_at": 1760000000,
      "expires_at": null,
      "last_used_at": null
    }
  ]
}
```

Secrets are never returned here; only the first 8 characters are kept for
display. `last_used_at` is a Unix timestamp once the key has been used and
`null` until then; `expires_at` is `null` for a key created with `never`.
Requires an account session; API keys are rejected with `403`.

**Nanofile** — this route is served under `/api/`; it is not part of Seafile's API.

## Create an API key {#post-api2-api-keys}

`POST /api/keys/`

**Body** (JSON)

```json
{
  "name": "ci",
  "capabilities": ["file.read", "file.write"],
  "all_repos": false,
  "repo_permissions": [{ "repo_id": "…", "permission": "rw" }],
  "expires_in_days": 30,
  "never": false
}
```

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `name` | string | no | Display name, at most 255 characters. |
| `capabilities` | string[] | yes | Capability ids. |
| `all_repos` | bool | no | Apply to every library the account can see. Default `false`. |
| `repo_permissions` | array | yes when `all_repos` is `false`; must be omitted when it is `true` | `[{"repo_id": "…", "permission": "r" \| "rw"}]`, the libraries a scoped key may touch. A key that is not account-wide needs at least one entry, and the field may not be combined with `all_repos: true`. |
| `expires_in_days` | integer | one of | Lifetime in days. |
| `expires_at` | integer | one of | Absolute expiry, Unix seconds. |
| `never` | bool | one of | Never expire. Usable only when `max_ttl_days` is `0`; when the server configures a maximum lifetime, `never: true` answers `400`. |

Exactly one lifetime field is required. A key may not be created with a lifetime
beyond `auth.api_key_max_ttl_days`; that setting is `0` by default, and a
positive value also forbids `never` (`400` `keys may not be created without an
expiry`). The library scope must be valid too: a key with `all_repos: false`
needs at least one `repo_permissions` entry, while `all_repos: true` must not
carry any. The three lifetime forms are mutually exclusive, so this example
shows `expires_in_days`; the update operation below shows the `expires_at`
form instead.

**Response `200`** — the key view with an extra `key` field.

```json
{
  "id": 1,
  "name": "ci",
  "key_prefix": "a1b2c3d4",
  "capabilities": ["file.read", "file.write"],
  "all_repos": false,
  "repos": [{ "repo_id": "…", "permission": "rw" }],
  "created_at": 1760000000,
  "expires_at": 1762592000,
  "last_used_at": null,
  "key": "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
}
```

```json
{
  "id": 1,
  "name": "ci",
  "key_prefix": "a1b2c3d4",
  "capabilities": ["file.read", "file.write"],
  "all_repos": false,
  "repos": [{ "repo_id": "…", "permission": "rw" }],
  "created_at": 1760000000,
  "expires_at": 1762592000,
  "last_used_at": 1760100000,
  "key": "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
}
```

That plaintext value is returned **once**; only a hash is stored. A freshly
created key has `last_used_at: null` until it is first used.

Creating a key sends a best-effort notification email to the owner (it depends on
the mail settings and its delivery is not guaranteed).

Requires an account session; API keys are rejected with `403`.

**Nanofile** — this route is served under `/api/`; it is not part of Seafile's API.

## Get one API key {#get-api2-api-keys-id}

`GET /api/keys/{id}/`

Returns one key's view (same shape as a list item). Unknown ids and other users'
keys answer `404`.

**Response `200`**

```json
{
  "id": 1,
  "name": "backup script",
  "key_prefix": "a1b2c3d4",
  "capabilities": ["library.read", "file.read"],
  "all_repos": false,
  "repos": [{ "repo_id": "…", "permission": "r" }],
  "created_at": 1760000000,
  "expires_at": 1762592000,
  "last_used_at": 1760100000
}
```

Requires an account session; API keys are rejected with `403`.

**Nanofile** — this route is served under `/api/`; it is not part of Seafile's API.

## Update an API key {#put-api2-api-keys-id}

`PUT /api/keys/{id}/`

Accepts any subset of `name`, `capabilities`, `all_repos`,
`repo_permissions`, `expires_in_days`, `expires_at`, `never`, but the subset is
not enough on its own: the resulting state must be valid. `all_repos: true`
makes the key account-wide and must not carry bindings (a bare `all_repos: true`
clears the stored ones); `all_repos: false` needs a non-empty
`repo_permissions`, so turning an account-wide key back into a scoped one
without sending bindings answers `400`. Omitted fields are left alone; omitting
every lifetime field keeps the current expiry. A lifetime field, when present,
must be the only one.

**Body** (JSON)

```json
{
  "name": "renamed",
  "capabilities": ["file.read"],
  "all_repos": false,
  "repo_permissions": [{ "repo_id": "…", "permission": "r" }],
  "expires_at": 1760604800
}
```

**Response `200`** — the updated view.

```json
{
  "id": 1,
  "name": "renamed",
  "key_prefix": "a1b2c3d4",
  "capabilities": ["file.read"],
  "all_repos": false,
  "repos": [{ "repo_id": "…", "permission": "r" }],
  "created_at": 1760000000,
  "expires_at": 1760604800,
  "last_used_at": 1760100000
}
```

Requires an account session; API keys are rejected with `403`.

**Nanofile** — this route is served under `/api/`; it is not part of Seafile's API.

## Delete an API key {#delete-api2-api-keys-id}

`DELETE /api/keys/{id}/`

Revokes the key immediately.

**Response `200`** — `{"success": true}`.

Requires an account session; API keys are rejected with `403`.

**Nanofile** — this route is served under `/api/`; it is not part of Seafile's API.

## List credentials {#get-api2-credentials}

`GET /api/credentials/`

Every long-lived credential the account holds: client sessions, browser
sessions, sync tokens, trusted devices, and the number of API keys (whose
contents are only readable through the session-only key endpoints).

**Response `200`**

```json
{
  "client_sessions": [
    { "platform": "linux", "platform_display": "Linux", "device_id": "…", "device_name": "laptop", "client_version": "9.0.0", "created_at": 1760000000, "is_desktop_client": true }
  ],
  "browser_sessions": [{ "id": 1, "source": "web", "client": "…", "created_at": 1760000000 }],
  "sync_tokens": [{ "id": 1, "repo_id": "…", "repo_name": "Docs", "device_name": "laptop", "peer_ip": "192.0.2.10", "client_version": "9.0.0", "created_at": 1760000000, "last_sync_at": 1760000000, "expires_at": 1791536000 }],
  "device_trusts": [{ "id": 1, "device_id": "…", "device_name": "phone", "created_at": 1760000000, "expires_at": 1762592000 }],
  "api_key_count": 2
}
```

Token values are never included. `expires_at` on a sync token is `null` when the
server sets no sync-token lifetime (`auth.sync_token_ttl_days = 0`). Requires
`device.read`.

**Nanofile** — this route is served under `/api/`; it is not part of Seafile's API.

## Revoke one credential {#delete-api2-credentials-kind-id}

`DELETE /api/credentials/{kind}/{id}/`

`kind` is `browser_session`, `sync_token` or `device_trust`; `id` is the row id
from the inventory. Client devices are revoked as a whole through
[`DELETE /api2/devices/`](#delete-api2-devices), because one device owns several
credentials. Requires `device.write`.

**Response `200`** — `{"revoked": "sync_token", "id": 1}`.

**Nanofile** — this route is served under `/api/`; it is not part of Seafile's API.

## List devices {#get-api2-devices}

`GET /api2/devices/`

The Seafile-compatible device list. Nanofile returns one array containing every
credential row of the account, each tagged with a `kind`, so a client that only
reads the Seafile fields still finds the client devices. `kind` is `client`,
`browser_session`, `sync_token` or `device_trust`; the remaining fields depend on
it:

- `client` — `platform`, `device_id`, `device_name`, `client_version`,
  `last_accessed` (`YYYY-MM-DD HH:MM`, UTC), `is_desktop_client`.
- `browser_session` — `source`, `client`, `created_at`.
- `sync_token` — `repo_id`, `repo_name`, `device_name`, `peer_ip`,
  `client_version`, `created_at`, `last_sync_at`, `expires_at`.
- `device_trust` — `device_id`, `device_name`, `created_at`, `expires_at`.

Every entry also carries `kind` and a stable, non-secret identifier `key`;
`browser_session`, `sync_token` and `device_trust` entries carry the inventory
row `id` that `DELETE /api/credentials/{kind}/{id}/` takes.

**Response `200`**

```json
[
  {
    "kind": "client",
    "key": "linux:…",
    "platform": "linux",
    "device_id": "…",
    "device_name": "laptop",
    "client_version": "9.0.0",
    "last_accessed": "2026-10-24 09:00",
    "is_desktop_client": true
  },
  {
    "kind": "browser_session",
    "key": "browser:1",
    "id": 1,
    "source": "web",
    "client": "…",
    "created_at": 1760000000
  },
  {
    "kind": "sync_token",
    "key": "sync_token:1",
    "id": 1,
    "repo_id": "…",
    "repo_name": "Docs",
    "device_name": "laptop",
    "peer_ip": "192.0.2.10",
    "client_version": "9.0.0",
    "created_at": 1760000000,
    "last_sync_at": 1760000000,
    "expires_at": 1762592000
  },
  {
    "kind": "device_trust",
    "key": "device_trust:1",
    "id": 1,
    "device_id": "…",
    "device_name": "phone",
    "created_at": 1760000000,
    "expires_at": 1762592000
  }
]
```

Requires `device.read`.

## Unlink a device {#delete-api2-devices}

`DELETE /api2/devices/`

Revokes a credential. Two addressings are accepted:

- `platform` + `device_id` (form fields) unlink everything that device owns —
  the shape the official clients post. The response counts what was removed:
  `{"success": true, "deleted_api_tokens": 0, "deleted_s2fa_tokens": 0,
  "deleted_sync_tokens": 1}`.
- `kind` + `id` revoke one inventory row. The response names it:
  `{"success": true, "revoked": "sync_token", "id": 1}`.

**Response `200`** — `{"success": true, "revoked": "sync_token", "id": 1}` for the
`kind` + `id` addressing; the `platform` + `device_id` addressing answers the
`deleted_*` counters described above. Requires `device.write`.

**Seafile** — `GET`/`DELETE /api2/devices/` exist upstream with the same
addressings; Nanofile's response adds the extra credential kinds and their
`kind` tags. `api-keys` and `credentials` are Nanofile-only.
