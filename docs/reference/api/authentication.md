---
description: The credentials Nanofile accepts, two-factor authentication, sessions and the API-key capability model.
---

# Authentication and credentials

Nanofile accepts four credentials. The [overview](/reference/api/#authentication)
lists which surface accepts which; this page explains how each one is obtained,
scoped and revoked.

::: tip Trying these requests
Use the [interactive reference](/reference/api/interactive) to send them from the
browser. There, authenticate with an API key, not a password: a key needs no OTP
code and does not depend on a browser session.
:::

## Account tokens

An account token is minted by
[`POST /api2/auth-token/`](/reference/api/operations/post-api2-auth-token) with the
account's username and password, and sent as `Authorization: Bearer <token>` (the
legacy `Authorization: Token <token>` works too) on every API surface. A token
lives until it is revoked, or for `auth.api_token_ttl_days` after it is issued (180
days by default); an expired token answers `401`. The configured lifetime must be
at least one day: `0` is rejected by settings saves and startup rather than
meaning "never expires", and the same positive lifetime applies to remembered
Web sessions and the invitation, client-login and SSO handoffs.

The login endpoint accepts a `multipart/form-data` body and device metadata
(`platform`, `device_id`, `device_name`, `client_version`), which the sessions
list displays. `GET /api2/auth/ping/` answers `"pong"` for any valid credential
and is the cheapest way to check one.
[`POST /api2/logout-device/`](/reference/api/operations/post-api2-logout-device)
revokes the token it was called with; a session cookie alone cannot name the
token to revoke.

### Two-factor authentication

The one-time password (OTP) is not part of the body; it travels in headers, matching
seahub:

| Header | Meaning |
| --- | --- |
| `X-SEAFILE-OTP` | The 6-digit time-based one-time password (TOTP) code. |
| `X-SEAFILE-S2FA` | A two-factor device-trust token issued by a previous login that asked to remember this device; send it back instead of the TOTP code. |
| `X-SEAFILE-2FA-TRUST-DEVICE` | `1` to trust this device for 90 days. |

A login that asks to trust the device and sends a valid code also receives an
`X-Seafile-S2FA` response header carrying that device-trust token. Store that value
and send it as `X-SEAFILE-S2FA` on the next login from the same device to skip the
code.

A refused login answers `400` with DRF's serializer shape
(`{"non_field_errors": ["…"]}`). The messages cover a disabled account, an
unverified email address, too many attempts, a missing OTP (with an
`X-Seafile-OTP: required` header) and an invalid OTP. Repeated failures lock the
client address out for `auth.lockout_duration_secs`.

### Client sign-in

The official clients have two browser flows on top of the token API:

- **Open in browser** — `POST /api2/client-login/` mints a single-use token; the
  client opens `{site_url}/client-login/?token=…`, which shows a confirmation
  form. The browser is signed in only after the reader submits it (a cross-site
  navigation can never silently replace an existing session). The token expires
  after 30 seconds and requires an account credential, not an API key.
- **Single sign-on** — `POST /api2/client-sso-link/` starts the flow the mobile
  and desktop clients use. The creation call is anonymous by protocol; it
  returns a link on the configured `server.site_url` (never the request's `Host`)
  and is rate limited per client address (`auth.sso_link_max_per_hour`).
  `GET /api2/client-sso-link/{token}/` polls it: `waiting`, then `success` with
  the account name and an `apiToken`, or `error`. The link can be completed, and a
  completed flow keeps returning the same `apiToken`, only within 300 seconds of
  the browser first opening the link; after that, polls answer
  `{"status":"error"}`. The client stores the token as its account token.
  `server.sso_enabled=false` closes the whole local-browser SSO flow: creating
  or polling a link answers `403`, the entry and completion pages answer `400`
  with `Feature is not enabled.`, and `server-info` stops advertising
  `client-sso-via-local-browser`. Links not yet completed stay unusable until the
  switch is turned back on; the separate `/client-login/` handoff is unaffected.

A client that was wiped remotely reports itself to
[`POST /api2/device-wiped/`](/reference/api/operations/post-api2-device-wiped),
which revokes that device's API tokens, sync tokens and two-factor device trust,
plus the account's outstanding ZIP download links and notification JWTs; other
devices and API keys are untouched. The call is public by protocol — the token
being revoked authenticates it, in the `Authorization` header or in a form field
— and refuses a token without device metadata (`400`, `token has no device`) or
one still pending two-factor verification.

## Sessions

Signing in at `/accounts/login/` sets the `seahub-session` cookie. A
state-changing request must also send `X-CSRFToken` matching the `sfcsrftoken`
cookie. The key-management operations accept only an account session (this
cookie, or an account token) — never an API key or a sync token.

## API keys

An API key is Nanofile's own credential for scripts and third-party tools: a set
of independently grantable capabilities plus a library scope. None of this is
part of Seafile's API and the official clients do not use it. A key is sent as
`Authorization: Bearer <key>`, like an account token, and it is limited to the
operations its capabilities cover and to the libraries in its scope. These limits
apply to API keys only: account tokens and browser sessions satisfy every
capability, so Seafile clients keep the upstream behavior of repo-tokens,
download-info, set-password and default-repo.

### Capabilities {#capabilities}

Capabilities are grouped by domain:

| Domain | Capability ids |
| --- | --- |
| account | `account.read`, `account.write` |
| device | `device.read`, `device.write` |
| library | `library.read`, `library.create`, `library.update`, `library.delete`, `library.password` |
| file | `file.read`, `file.write`, `file.delete` |
| trash | `trash.read`, `trash.write` |
| history | `history.read` |
| sharing | `share_link.read`, `share_link.write`, `upload_link.read`, `upload_link.write` |
| metadata | `metadata.read`, `metadata.write`, `tag.read`, `tag.write` |
| discovery | `star.read`, `star.write`, `activity.read`, `search.read`, `search.write`, `search.reindex` |
| sync | `sync.read`, `sync.write`, `sync.token` |
| notification | `notification.read` |
| webdav | `webdav.read`, `webdav.write` |
| admin | `admin.user.read`, `admin.user.write` |
| key | `key.read`, `key.write` (reserved: never granted, because key management is session-only) |

A write capability implies the matching read capability; `sync.token` also
implies `sync.write` and `sync.read`. A few grants reach further:
`trash.write` implies `file.delete` (which implies `file.write` and `file.read`);
`history.read` implies `file.read`; `metadata.read` implies `library.read`;
`tag.read` implies `metadata.read`; `search.write` and `search.reindex` imply
`search.read`. The catalog's `implies` field and a created key's expanded
capability list report the effective set. Unknown ids are rejected. Every
operation page names the capability it needs. The live list is
[`GET /api/keys/catalog/`](/reference/api/operations/get-api-keys-catalog), which
also returns each capability's `enforced_by` routes, `implies` closure and the
presets. `notification.read` gates a Seahub compatibility endpoint that always
reports `0`.

### Presets

The catalog exposes presets; they expand to ordinary capability sets and can be
edited before saving.

| Preset | Purpose |
| --- | --- |
| `sync_client_rw`, `sync_client_ro` | A third-party sync client |
| `webdav_rw`, `webdav_ro` | A WebDAV client |
| `ci_upload` | Upload into one library without deleting |
| `readonly_all` | Read-only across the user surface, including WebDAV reads |
| `full` | Everything except `admin.*` and the reserved `key.*` |

### Lifetime and scope

Exactly one lifetime field is required when a key is created: `expires_in_days`,
`expires_at` (Unix seconds) or `never`. The server may cap it
(`auth.api_key_max_ttl_days`). A key is either account-wide (`all_repos: true`)
or scoped to an explicit `repo_permissions` list of
`{"repo_id": "…", "permission": "r" | "rw"}`; a scoped key needs at least one
entry and the two forms cannot be combined.

The secret is returned once, at creation. Listing and reading keys expose only
the first 8 characters (`key_prefix`), never the secret.

### Key management is session-only

The operations under `/api/keys/` accept a browser session but never an API key:
a key that could mint or read another key could widen its own access. They are
listed in the reference with a session-cookie security requirement instead of a
bearer token, and the Playground cannot call them.

### Credential inventory and devices

Two read surfaces complete the picture. `GET /api/credentials/` lists the account's
client sessions, browser sessions, sync tokens and 2FA device trusts — plus an
`api_key_count`, since the keys themselves are managed under `/api/keys/` — with the
metadata needed to revoke one; `DELETE /api/credentials/{kind}/{id}/` revokes it.
`GET /api2/devices/` is the Seafile-compatible device list and
`DELETE /api2/devices/` unlinks a device, addressed by `platform` + `device_id` or
by the inventory row's `kind` + `id`, revoking the credentials behind it.

## Sync tokens

A library sync token is bound to one library and accepted only by `/seafhttp/`.
The official clients obtain it from the library's download-info operation; an API
key carrying `sync.read`/`sync.write` can call the sync protocol instead, within
the same library scope. Account tokens follow seahub's read-permission rule for
token issuance; the token itself carries no permission, and `/seafhttp` writes
are checked against the caller's current membership. An API key bound read-only
(`r`) does not receive a token from repo-tokens or download-info, because the
key's ceiling is not carried by the token. It can present the key itself as
`Seafile-Repo-Token` for read-only sync. Clients that need long-lived sync access
without an account password should use a key rather than mint a per-library
token.

## Where the operations are

The credential endpoints are in the **Authentication** and **API keys and
credentials** groups of the [interactive reference](/reference/api/interactive),
and the account and device endpoints in **Accounts and administration**. Each has
its own page in the sidebar.
