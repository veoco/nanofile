# Building

This page is where compiling Nanofile from source lives. Running the server does
not require a build: see [Installing and first run](/guide/start/getting-started).

## Requirements

- **A stable Rust toolchain.** The workspace uses edition 2024.
- **Node.js and npm.** Only to provide `esbuild` and Tailwind, see below. CI uses
  Node 24.
- **Optional: `ffmpeg`.** Besides video thumbnails, the helper decodes the
  HEIC/HEIF/AVIF stills the image crate cannot read, so it also backs those
  thumbnails, the people-tag scan of those formats and their OCR. Without it
  those features are unavailable; the media tests skip on a development host,
  while CI installs the helper on every runner and fails the test if it is
  missing.
- **Only for a `tray` build:** a resource compiler on Windows; Linux needs no
  extra system package. See [Optional feature: `tray`](#optional-feature-tray).

## How the frontend reaches the binary

`server/build.rs` does three things before every build:

1. **Tailwind CSS** (optional) — compiles `static/css/input.css` into
   `static/css/app.css`. When no Tailwind is found at all it writes a placeholder
   stylesheet: the build still succeeds, but the UI is unstyled. A Tailwind binary
   that is found but fails **fails the build** — a broken toolchain must not ship
   an unstyled UI silently.
2. **esbuild** (required) — bundles the entry points under `frontend/entries/`
   into `static/js/*.bundle.js`. When no esbuild is found the build **fails**,
   because the scripts inlined in the templates depend on those artifacts.
3. **Tray icons** (only with the `tray` feature) — rasterized from
   `static/img/favicon.svg`, and on Windows embedded as exe resources.

Both tools are looked up as a standalone binary first — a file named after the
tool beside `build.rs`, then `PATH` — and only then in `node_modules/.bin/` of the
crate root and the workspace root. That is all the `npm ci` below is for.

A frontend change needs a `cargo build`; there is no hot reload. The frontend's
own conventions are in [Frontend](/dev/frontend).

## Basic build

```bash
npm ci                            # esbuild and Tailwind
cargo build --release -p server   # the binary is target/release/nanofile
./target/release/nanofile
```

For day-to-day work the debug build is faster:

```bash
cargo build --bin nanofile        # the binary is target/debug/nanofile
```

The two profiles differ at startup: a release build **refuses to start** without
a strong `server.secret_key` (set
`NANOFILE_SERVER_ALLOW_EPHEMERAL_SECRET_KEY=1` for local or CI use to allow an
ephemeral one instead), while a debug build generates an ephemeral one. Block
encryption overrides both: with at-rest block encryption enabled
(`storage.block_encryption_mode` other than `off`), the server refuses to start
without a strong key rather than generate an ephemeral one, because that key
would make every stored block permanently unreadable.

The ephemeral key is regenerated on every start, so everything derived from it
becomes unreadable after a restart — the encrypted sync tokens, TOTP (time-based
one-time password) seeds, queued mail bodies and saved secrets — and the start-up
fingerprint check clears every stored session, so sessions do not survive the
restart. See [Security](/guide/admin/security).

## Binary size and the performance probe

`[profile.release]` already uses fat LTO, one codegen unit and `strip`.
`panic = "abort"` is deliberately not used because the task executor and the
index extractor rely on catching panics. When a dependency change grows the
binary, check the per-crate split with:

```bash
cargo bloat --release --crates -n 60 -p server --bin nanofile
```

The release binary embeds the web assets and locale tables DEFLATE-compressed
(`include-flate`) and uses a dictionary-free CJK bigram analyzer for content, so
it carries no word list and links no C compression library. Keep the transitive
`include-flate` features at `deflate`: enabling `zstd` compiles `zstd-sys` into
every build, and CI rejects it.

The hot-path probe is `server/tests/perf_probe.rs`. It is `#[ignore]`d, so it
never runs in CI; run it before and after a performance change and diff the
`perf ...` lines (Linux reports the process's `VmRSS`):

```bash
cargo test -p server --release --test index perf_probe -- --ignored --nocapture
PERF_FILES=500 cargo test -p server --release --test index perf_probe -- --ignored --nocapture
```

## Optional feature: `tray`

`--features tray` builds a binary with a system tray menu:

```bash
cargo build --release -p server --features tray
```

- **Linux** needs no extra system package: the tray icon is a
  StatusNotifierItem service on the session bus, so the desktop has to host one
  (KDE natively, GNOME with the AppIndicator extension).
- **Windows** embeds the icon and version resources with `winresource`, which
  needs `rc.exe` or `llvm-rc`.
- **macOS** needs no extra system dependency; the tray icon is a template image
  the menu bar inverts itself.

The tray variants are built on the three native runner platforms (Linux amd64,
macOS arm64, Windows amd64); the cross rows build the headless binary. What the
tray itself does is in [Windows service and desktop tray](/guide/deploy/desktop-and-service).

## Embedded inference (people tags and OCR)

Every build compiles the YuNet detector, the PP-OCRv6 tiny OCR graphs, the
PP-LCNet page and text-line orientation classifiers and the automatic
people-tag pipeline: there is no Cargo feature to enable. The server has its own
small fixed-model runtime (the `inference/` crate): the ONNX files (about
14.3 MB in total) are embedded unchanged as the weight source, and each graph is
described by a committed Rust plan generated ahead of time. Both scanners stay
off until `[face_tags] enabled` or `[ocr] enabled` is set. Build with the normal
command:

```bash
cargo build --release -p server
```

The models are the upstream ONNX graphs unchanged: YuNet is MIT-licensed and
the PaddleOCR models are Apache-2.0. They are checked into `server/models/`; the
card, licences and SHA-256 live beside them. `tools/models/fetch_models.py`
downloads the pinned revisions, verifies every hash and extracts the recognition
dictionary. `tools/models/export_plan.py` is the only development-time tool: it
is stdlib-only Python that reads the unchanged ONNX graphs, folds their static
shape subgraphs, assigns workspace slots and rewrites
`inference/src/generated/`, which is committed. The shipped binary has no
ONNX parser, no ONNX Runtime and no BLAS. A test pins every generated plan to its
ONNX file's SHA-256, so refreshing a model without regenerating the plan fails
the tests instead of loading weights at the wrong offsets. CI's default
`cargo clippy`/`cargo test` and release/nightly builds all include it; the
release probes run `extract-worker --probe --profile faces` and
`--profile ocr`.

Both features are independent of the tray; the release tray variant uses
`--features tray`.

## Cross-compilation

Linux targets are linked with `cargo-zigbuild`:

```bash
cargo zigbuild --release --target aarch64-unknown-linux-musl
```

| Target | Use |
|---|---|
| `x86_64-unknown-linux-gnu` / `-musl` | Linux amd64 |
| `aarch64-unknown-linux-gnu` / `-musl` | Linux arm64 |
| `loongarch64-unknown-linux-gnu` / `-musl` | Linux LoongArch64 |
| `x86_64-pc-windows-msvc` | Windows amd64 |
| `aarch64-apple-darwin` | macOS Apple Silicon |

The toolchain is pinned: `cargo-zigbuild@0.24.1` with zig `0.16.0`, and the
archive is checked against its SHA-256 before it is unpacked — a replaced CDN or
tarball cannot inject a toolchain into the build. Zig 0.15+ raises the baseline
of the binaries it emits to glibc 2.31 / Linux 5.10; keep older hosts working
with a suffix such as `--target aarch64-unknown-linux-gnu.2.28`.

The musl artifacts are statically linked, and they are what the container image
(`FROM scratch`) ships.

## Verification

The commands to run before a change is pushed, and what CI runs in their place,
are in [Contributing](/dev/contributing) and [Testing](/dev/testing).

## Related

- [Architecture](/dev/architecture) — the crate layout and where the build
  script sits in it.
- [Frontend](/dev/frontend) — templates, styles and JavaScript conventions.
- [Testing](/dev/testing) — the Rust, frontend and browser suites.
- [CI and releases](/dev/ci-releases) — per-platform builds, the sandbox smoke
  test and the published artifacts.
- [Installing and first run](/guide/start/getting-started) — running it without
  building.
