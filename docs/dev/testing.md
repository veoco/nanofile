# Testing

## Rust

```bash
cargo nextest run --workspace
```

`cargo nextest run --workspace` is the local equivalent; CI adds `--profile ci`
for per-test retries, the OCR concurrency cap and JUnit output. nextest gives
every test its own process, so one test's process-global sandbox state cannot
reach another. `cargo test --workspace` still runs the same tests, but the
grouped integration targets share one process per target, so the full-suite
isolation contract is nextest's, not libtest's.

nextest does not run doctests, so run `cargo test --workspace --doc` too. The OCR
cases run in their own `ocr-tests` job on linux-amd64, macos-arm64 and
windows-amd64, in parallel with the main rows: they exercise each platform's
sandboxed model profile. The test profile optimizes the inference kernels (see
the root `Cargo.toml`), so the job is build-bound rather than model-bound.

`cargo nextest run --workspace` runs the unit tests and the integration tests
under `server/tests/`; the doctest command above covers the documentation tests.
The workspace suite is the main gate. `server/tests/docs_api_reference_test.rs`
keeps the API reference tied to the route table and the explicit anchors it links
to; see [API reference](/reference/api/).

The docs workflow also runs `npm run --prefix docs check`, which compares the
English and Chinese page sets, the guide heading levels, internal links and
anchors, and the guide's sidebar coverage; see
[Documentation](/dev/documentation).

The optional tray feature is compiled out by default, so its unit tests need the
feature explicitly:

```bash
cargo test -p server --features tray --bin nanofile
```

Automatic people tags and the embedded YuNet model are in the default test set;
run them on their own with:

```bash
cargo nextest run -p server --test media -E 'test(/face_tags/)'
```

## Frontend

```bash
node --test "server/frontend/**/*.test.js"
```

## Source hygiene

```bash
node tools/check-comments.mjs
node tools/check-layering.mjs --report
```

The comment checker rejects mojibake and module docs that would not render. The
layering guard fails on a module dependency direction forbidden by
[Architecture](/dev/architecture); `--report` prints the known-debt baseline that
the strict run also enforces.

## Browser end-to-end

The e2e runner drives a real server in a browser. Build the debug binary first,
because the tests start it:

```bash
npm ci
cargo build --bin nanofile
npm ci --prefix e2e
npx --prefix e2e playwright install chromium
npm run --prefix e2e test
```

`e2e/global-setup.ts` starts the server; `e2e/global-teardown.ts` stops it. On a
fresh machine, the browser's system libraries may need
`npx --prefix e2e playwright install-deps chromium`.

## Media tests and ffmpeg

The media tests need a real `ffmpeg`. Point the suite at one with
`NANOFILE_TEST_FFMPEG_PATH`:

```bash
NANOFILE_TEST_FFMPEG_PATH="$(command -v ffmpeg)" cargo nextest run --workspace
```

Without ffmpeg the media tests are skipped. CI installs ffmpeg on every runner, so
the media assertions are measured there rather than silently skipped.

## Sandbox probe

`server/tests/sandbox_probe_test.rs` asserts each sandbox profile's typed report,
the platform's mechanism tokens, the parsers' products, the media pipeline and the
detector's forward pass end to end. See [Sandbox internals](/dev/sandbox) for what
it checks.

## Performance probe

`server/tests/perf_probe.rs` measures the block-existence cache, content-defined
chunking (CDC) throughput, PBKDF2 and an HTTP upload/list/history scenario. Every
case is `#[ignore]`d so the suite stays deterministic; run it in release mode and
diff the `perf ...` lines:

```bash
cargo test -p server --release --test index perf_probe -- --ignored --nocapture
```

See [Building](/dev/build#binary-size-and-the-performance-probe) for the release
profile notes and the `cargo bloat` command.

## What CI runs

| Job | Platforms | What it does |
|---|---|---|
| `lint` | Linux | `cargo fmt --check`, clippy, rustdoc, dependency guards |
| `comment-hygiene` | Linux | misplaced module documents and mojibake |
| `commit-messages` | Linux | the subject/body blank line in each commit message |
| `readme` | Linux | the README feature list and its site links |
| `layering` | Linux | module dependency directions |
| `lint-platforms` | macOS, Windows | clippy and rustdoc for the platform-specific `cfg` code |
| `tray-check` | Linux, macOS, Windows | clippy and unit tests for the `tray` feature |
| `tests` | Linux x86_64/arm64, macOS arm64, Windows amd64 | the Rust suite minus OCR |
| `ocr-tests` | Linux amd64, macOS arm64, Windows amd64 | the OCR cases, in parallel |
| `cross-check` | Linux | compiles and lints four targets with no runner |
| `frontend-test` | Linux | `node --test` |
| `e2e` | Linux | Playwright |
| `audit` | Linux | `cargo audit` |

The full definitions are in
[`ci.yml`](https://github.com/veoco/nanofile/blob/main/.github/workflows/ci.yml).
See [CI and releases](/dev/ci-releases) for the workflow layout.
