---
description: Configure SMTP, watch the queue and troubleshoot delivery.
---
# Email notifications

**Who this is for:** administrators configuring password reset, verification or notifications. **Before you start:** an SMTP server and the credentials for it.

Mail is unavailable until SMTP is configured and switched on.

## Where it is configured

Every SMTP field is an ordinary setting, edited under **System Settings →
Email**; each row on that page also shows where its current value comes from
(environment variable, saved setting, configuration file, or built-in default) and
names the `NANOFILE_*` variable that overrides it.

The fields you usually touch:

| Key | Effect |
|---|---|
| `email.enabled` | the master switch. While it is off nothing is delivered, and the registration page that depends on mail answers 404. |
| `email.paused` | pause delivery. While paused nothing is queued and nothing is sent: password-reset and verification mail cannot go out and notifications are dropped. Messages already in the queue stay queued. |
| `email.host`, `email.port` | the SMTP server address and port. |
| `email.tls` | `starttls`, `tls` or `none`. Choosing `none` earns a plaintext warning on the admin page. |
| `email.username`, `email.password` | the SMTP credentials. |
| `email.from_address`, `email.from_name` | the sender address and display name. |
| `email.timeout_secs` | the per-connection timeout. |
| `email.max_attempts` | how many delivery attempts one message gets. |

As environment variables, for instance `NANOFILE_EMAIL_ENABLED=1` and
`NANOFILE_EMAIL_HOST=smtp.example.com`.

## What is sent

- password-reset links,
- open-registration email-verification links (such an account cannot sign in
  until the link is opened),
- a notice when an API key is created.

Sign-in notices are three separate switches: `email.notify_new_login` (a new
sign-in), `email.notify_new_device` (a new device) and
`email.notify_api_key_created`.

## Keep secrets out of the process list

Secret values such as the password can be read from a file through a `*_FILE`
variable, for example `NANOFILE_EMAIL_PASSWORD_FILE`, which keeps them off the
command line and out of `ps` output. Only `storage.encryption_key`,
`email.password` and `admin_init.password` have a file variant, and the settings
page names the ordinary `NANOFILE_*` variable, not the `*_FILE` one.

## The queue, and where to look when mail does not go out

**Email Management** (`/sysadmin/email/`, in the user menu next to System Settings)
is where delivery is watched:

- **Status** — whether the switch is on, whether delivery is ready (naming
  whatever is missing), and whether it is paused.
- **Test message** — send one to an address you control; the quickest way to
  confirm a configuration.
- **Outbox** — how many messages are pending, sent and failed, and a way to clear
  the finished ones.
- **Queue** — every message with its recipient, state and attempt count; a failed
  one can be retried or deleted.

A message that will not go out is retried up to `email.max_attempts` and then
stays failed until you deal with it in the queue. Delivery failures live in this
queue, not in Task Management.

## Verify

1. Send a test message from **Email Management** to an address you control; check
   the inbox and the queue.
2. Request a password reset for a test account; confirm the message arrives and the
   link works.
3. If open registration is on, register a test account and open the verification
   link.

## Related

- [Configuration](/guide/configure/configuration) — precedence and the settings pages.
- [Account security](/guide/use/account-security) — what a sign-in notice covers.
- [Users and sharing](/guide/admin/users-and-sharing) — open registration needs working
  mail.
