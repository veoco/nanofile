---
description: Accounts, registration, invitations, quotas and sharing policy.
---
# Users and sharing

**Who this is for:** administrators managing accounts, quotas and sharing policy. **Before you start:** an administrator account.

## Users

`adduser` creates an account. It is an administrator by default; `--regular`
creates a non-admin account.

```bash
./nanofile adduser --email admin@example.com
./nanofile adduser --email someone@example.com --regular
```

The password is read from an interactive prompt by default. `--password-stdin`
reads it from the first line of standard input, and `--password-file <path>` reads
it from a file; both keep it out of shell history and `ps` output.

`adduser` enforces `auth.password_min_length` and
`auth.require_strong_password` like every other password-setting path. Passing
`--ignore-password-policy` bypasses the policy for that account and prints a
warning; use it only as a deliberate, documented exception.

Invitation-code registration can be enabled in `[auth]` for self-registration.

### Registration modes

Two settings, both on **System Settings → Authentication**, decide whether
visitors can create an account:

| State | `auth.enable_registration` | `auth.require_invitation` |
|---|---|---|
| Registration closed | `false` | either |
| Invitation only (default) | `true` | `true` |
| Open registration | `true` | `false` |

Their environment variables are `NANOFILE_AUTH_ENABLE_REGISTRATION` and
`NANOFILE_AUTH_REQUIRE_INVITATION`. The old names — `auth.enable_invitations`
and `NANOFILE_AUTH_ENABLE_INVITATIONS` — are still accepted as deprecated
aliases, and a saved setting row is moved to the new key on upgrade.

Invitation registration is active immediately: the code is the proof.
**Open registration requires a working email setup.** The account is created
unverified, a verification link valid for 3 days is mailed to it, and the account
cannot sign in until the link is opened. A user who did not receive the message
can sign in with their password to send a new link (at most once every 5 minutes).
While outbound mail is off, paused or incomplete, the registration page answers
404 and the login page hides the **Create Account** link. Accounts that remain
unverified for 14 days are removed by the cleanup task.

Administrators can still create accounts directly; those accounts, accounts
created by `adduser`, the first-run administrator and invitation registrations
are all considered verified.

### Invitation codes

**Settings → Invitations** (admins only) generates them:

- a code generated without an email address can be used by **anybody**;
- one generated with an email address can only be used by **that address**;
- the list shows whether each code is unused, or who used it and when; codes can
  be copied, and only an unused code can be deleted.

### User management (admins)

**User Management** — in the user menu, next to System Settings — lists every
account and can create, edit and delete one: admin rights, active/inactive and an
individual space quota are all in the edit dialog. `adduser` is the command-line
equivalent, see [Command line](/reference/cli).

Two account-safety rules apply to every administrator:

- **The last active administrator is protected.** Demoting, deactivating or
  deleting the only remaining administrator is refused; promote or activate
  another administrator first. Concurrent changes are serialized, so two
  simultaneous demotions cannot leave the server without an administrator.
- **Changing or resetting a password revokes that account's credentials.**
  Sessions, sync tokens, API keys, 2FA device trusts, pending client-login
  handoffs, ZIP links and notification JWTs stop working, just as they do on a
  self-service password change. Deactivation and deletion revoke them too.
- **Deleting an account removes its activity.** The activity feed is live
  history, not an audit log: events performed by the deleted account disappear
  from every library's feed. Deleting a library likewise removes its events. See
  [Web interface](/guide/use/web-interface#activity).

### Space quota

Every account has one of three quota states, stored per user:

| State | `users.storage_quota` | Meaning |
|---|---|---|
| Own quota | `n` | At most `n` bytes |
| Unlimited | `0` | No limit for this account |
| Default quota | empty | Follows the server's default space quota |

**System Settings → Storage → Default space quota**
(`storage.default_user_quota_bytes`, default `0`) is the state a new account
starts in. Registration never copies a quota into the account, so a new
registration — by invitation or open — is bounded by this setting, and so is every
existing account that was never given a quota of its own. Environment variable:
`NANOFILE_STORAGE_DEFAULT_USER_QUOTA_BYTES`; `0` means unlimited.

Because the default is read on every upload, changing it re-bounds all of those
accounts at once, administrators included. Give one account its own quota (or `0`)
on the user page to exempt it. The old key `storage.max_storage_bytes` and its
variable `NANOFILE_STORAGE_MAX_STORAGE_BYTES` are still accepted as deprecated
aliases; the name was wrong, not the value — this is the quota of one account, not
a cap on every account together, and a saved setting row is moved to the new key on
upgrade.

A library belongs to exactly one account. Usage is the sum of `repos.size` over
the libraries the account owns, and every logical growth — an upload, a directory
copy, a trash/history restore, or a sub-library created from a folder — is checked
against the owner's quota at the moment it commits. An overwrite is charged only
for the size difference.

Administrators can publish a library they own to other accounts without copying
it: on **Libraries**, the row menu's **Sharing** dialog sets one of three
visibility modes — **Only me**, **Selected users** (read-only or read-write per
account) or **All users** (read-only).

Only an administrator who owns the library can change this; group sharing and
folder-level sharing are not implemented. A public library is readable by every
active account and can be synced read-only; the owner's quota still covers its
content.

An account that still owns a shared or public library cannot be deleted or demoted
from administrator until the sharing is revoked. See
[Library sharing](/reference/api/#library-sharing) for the wire contract.

`repo.size` is the logical size of the files in the library's HEAD, not the bytes on
disk. Deleting a file or a library frees quota immediately, while its blocks stay
until garbage collection reclaims them; thumbnails, the index and temporary uploads
are outside the account quota. There is no server-wide total cap: the quota is one
account's limit, so watch the data directory as well as the storage meter. See
[Monitoring](/guide/operate/monitoring).

If an upgraded instance reports an implausible size, run the manual **Usage
reconcile** job under **Task Management → Registered tasks**; it recomputes every
library from its HEAD tree.

## Sharing policy {#sharing-policy}

Users create share and upload links from the file browser; see
[Files and sharing](/guide/use/files-and-sharing#share-links). Administrators can see
every user's links under **Share Management** (in the user menu, next to System
Settings) and delete the dead ones.

Sharing has two switches, on **System Settings → Security → Sharing**:

Share Management opens and lists the live public URLs, which contain the bearer
tokens. Anyone who can read that page, an administrator session, or a database
backup can therefore use every active share and upload link. Treat administrator
accounts and backups as sensitive as the links themselves: protect admin
sessions, encrypt or tightly restrict backups, and delete links that are no
longer needed. The link tokens are stored in plaintext so the public routes can
look them up; this is an accepted threat-model property, not an authorization
bypass for ordinary accounts.

| Direction | Key | Environment |
|---|---|---|
| Download sharing (share links) | `server.share_download_enabled` | `NANOFILE_SERVER_SHARE_DOWNLOAD_ENABLED` |
| Upload sharing (upload links) | `server.share_upload_enabled` | `NANOFILE_SERVER_SHARE_UPLOAD_ENABLED` |

Both default to `true` and apply immediately. Turning one off hides that
direction's controls in the web UI and in the file browser's row menu, closes
its public pages (an existing `/f/`, `/d/` or `/u/` link answers as gone rather
than falling back to signed-in access), and rejects creating new links of that
kind. The other direction keeps working, and the **Shares** page keeps listing
whichever direction is still open; with both off its link disappears and the
page answers 404. Administrative sharing management stays available so dead
links can still be deleted.

Desktop and mobile clients have a single capability bit, `share-link-disabled`,
which follows download sharing: while share links are off, clients hide their
sharing menus entirely. Upload links created before the switch are refused on
use as well.

The single switch from older releases, `share_link_enabled` /
`NANOFILE_SERVER_SHARE_LINK_ENABLED`, is still read and closes both directions;
a saved value is moved to the two keys on upgrade.

## Verify

- Create a test user or invitation; the account can sign in under the intended
  registration mode.
- Set a per-user quota; an upload that exceeds it is refused, and an unlimited
  account still uploads.
- Toggle one sharing direction; the corresponding controls disappear and the other
  direction still works.

## Encrypted libraries

An encrypted library requires its password for uploads as well as reads. Without
it:

- web preview and download return 440,
- anonymous upload links cannot be created for, or used against, the library.

See [Security](/guide/admin/security) for the server-side settings and
[Account security](/guide/use/account-security) for credentials and API keys.
