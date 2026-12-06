# Nanofile

[English](README.md) | [简体中文](README.zh-CN.md)

Nanofile is a self-hosted file sync and sharing server. It implements the Seafile
sync protocol and APIs, so the official Seafile desktop and mobile clients connect
to it directly, and it ships its own web interface without a separate seaf-server +
seahub stack.

**Documentation:** <https://veoco.github.io/nanofile/> · [中文](https://veoco.github.io/nanofile/zh/)

## Features

- **Seafile-compatible sync** — the official Seafile desktop and mobile clients keep libraries in sync.
- **Web interface** — browse, preview, upload, download, star, search, activity feed and trash.
- **Sharing** — share links with a password, an expiry and a view count, plus anonymous upload links.
- **Accounts and security** — two-factor authentication, trusted devices, login lockout, sessions and API keys.
- **Admin console** — users, quotas, registration, email, library sharing, system settings and background tasks.
- **Confined parsing** — every parser that reads user content runs in a bounded child process.
- **Automatic people tags** — optional local face detection labels photos People, Single person or Group photo.
- **Text in images and PDFs (OCR)** — optional local OCR makes the text in images and scanned pages searchable.

## Quick start

Download an archive for your platform from
[GitHub Releases](https://github.com/veoco/nanofile/releases) — `nanofile-v<version>-<suffix>.tar.gz`
(`.zip` on Windows), with `-tray` variants that add a desktop tray menu — and run
the binary inside it:

```bash
tar xzf nanofile-v1.2.3-linux-amd64.tar.gz
cd nanofile-v1.2.3-linux-amd64
chmod +x nanofile
./nanofile
```

A start with no configuration file and no `NANOFILE_*` variable runs the first-run
setup. It serves a one-time page at `http://127.0.0.1:8082/setup/<token>`; the
page is reachable from this machine only (use an SSH tunnel, or set
`NANOFILE_SETUP_REMOTE=1` for a remote first run). The page creates the first
administrator, writes `~/.nanofile/config.toml` and starts the server on the same
port. Delete that file to run the setup again — a fresh setup generates a new
master secret, so only do that when there is no data to keep (encrypted blocks
written under the old secret would become unreadable).

To manage the configuration yourself instead, a config file keeps the setup from
running:

```bash
cp config.toml.example config.toml
chmod 600 config.toml             # it holds the master secret
openssl rand -hex 32              # paste the output into secret_key below
./nanofile --config config.toml
```

The example leaves `secret_key` empty, and a release build refuses to start
without a strong value: generate one with `openssl rand -hex 32` and write it to
`[server] secret_key` (or export `NANOFILE_SERVER_SECRET_KEY`).

The server listens on <http://localhost:8082>. Create an administrator (the setup
page does this on a first run):

```bash
./nanofile adduser --email admin@example.com
```

`--regular` creates a non-admin account. More in the
[getting started guide](https://veoco.github.io/nanofile/guide/start/getting-started).

## Docker

The image is a `scratch` container holding only the binary. It runs as uid/gid
`1000:1000`, so the data volume must be writable by that user.

```bash
mkdir -p data
openssl rand -hex 32 > nanofile-secret
chmod 600 nanofile-secret

docker run -d --name nanofile \
  -p 8082:8082 \
  -v "$PWD/data:/data" \
  -e NANOFILE_DATABASE_URL='sqlite:/data/nanofile.db?mode=rwc' \
  -e NANOFILE_STORAGE_BLOCK_DIR=/data/blocks \
  -e NANOFILE_STORAGE_TEMP_DIR=/data/temp \
  -e NANOFILE_SERVER_SECRET_KEY="$(cat nanofile-secret)" \
  ghcr.io/veoco/nanofile:latest
```

The master secret is generated once and reused: rotating it signs out every
session at the next start, breaks sync clients, makes encrypted blocks unreadable
and invalidates other data encrypted with it, such as TOTP secrets and queued
mail. Revoke API keys explicitly if the key leaked. See the
[Docker guide](https://veoco.github.io/nanofile/guide/deploy/docker) for the config-file
variant, the first-run caveat and upgrade permissions.

## Documentation

| | |
|---|---|
| [What is Nanofile?](https://veoco.github.io/nanofile/guide/start/what-is-nanofile) | Features, Seafile compatibility, limitations |
| [Installing and first run](https://veoco.github.io/nanofile/guide/start/getting-started) | Download an archive or the image, first run, administrator |
| [Web interface](https://veoco.github.io/nanofile/guide/use/web-interface) | Libraries, the file browser, search and trash |
| [Files and sharing](https://veoco.github.io/nanofile/guide/use/files-and-sharing) | Upload, download, versions, share and upload links |
| [Connecting clients](https://veoco.github.io/nanofile/guide/use/clients) | Seafile clients, WebDAV, API keys |
| [Configuration](https://veoco.github.io/nanofile/guide/configure/configuration) | Config file, `NANOFILE_*`, settings pages |
| [HTTPS and reverse proxy](https://veoco.github.io/nanofile/guide/deploy/https-and-reverse-proxy) | nginx/Caddy, TLS, trusted proxies |
| [Running in the background](https://veoco.github.io/nanofile/guide/deploy/running-in-background) | systemd, launchd, container restart policy |
| [Backup, restore and upgrade](https://veoco.github.io/nanofile/guide/operate/backup-and-upgrade) | Backing up data, restoring, changing versions |
| [Maintenance](https://veoco.github.io/nanofile/guide/operate/maintenance) | Logs, garbage collection, verification |
| [Troubleshooting](https://veoco.github.io/nanofile/guide/operate/troubleshooting) | Common problems by symptom |
| [Security](https://veoco.github.io/nanofile/guide/admin/security) | Master secret, bind address, PoW |
| [API reference](https://veoco.github.io/nanofile/reference/api/) | Every HTTP endpoint, plus the Seafile comparison |
| [CLI reference](https://veoco.github.io/nanofile/reference/cli) | Every operator command |
| [Development](https://veoco.github.io/nanofile/dev/architecture) | Architecture, testing, CI |

## Development

The project is a Cargo workspace of five crates: `base` (domain types), `infra`
(database, storage, crypto, config), `inference` (the embedded models' fixed-plan
runtime), `server` (HTTP, sync protocol, WebDAV, web UI) and `migration`.
Dependencies flow `base → infra → server`; `migration` and `inference` are leaf
crates consumed by `server`.

Requirements: a stable Rust toolchain (edition 2024) and Node.js (CI uses 24) for
the frontend bundler; `ffmpeg` is optional and enables media thumbnails.

```bash
npm ci                            # esbuild and Tailwind
cargo build --release -p server   # the binary is target/release/nanofile
cargo test --workspace
node --test "server/frontend/**/*.test.js"
```

See [Building](https://veoco.github.io/nanofile/dev/build) for the `tray` feature
and cross-compilation, and [Testing](https://veoco.github.io/nanofile/dev/testing)
and [Contributing](https://veoco.github.io/nanofile/dev/contributing) for the
browser suite, the platform matrix and the dependency rules.

## License

MIT
