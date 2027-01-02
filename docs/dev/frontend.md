# Frontend

The web interface is server-rendered with Askama templates and progressively
enhanced with modular JavaScript. Frontend changes require a `cargo build`; there
is no hot reload.

## Templates and styles

- Templates live in `server/templates/` and are rendered by `server/src/ui/`.
- Tailwind input is `server/static/css/input.css`; the generated stylesheet is
  `server/static/css/app.css`.
- The favicon is embedded and served as the original SVG from
  `server/static/img/favicon.svg`. Only a `tray` build rasterizes it, for the
  tray icon and the Windows exe icon.

## JavaScript

- Source modules live in `server/frontend/` (`core/`, `browser/`, `pages/`).
- Entry points are `server/frontend/entries/*.js`.
- `server/build.rs` bundles each entry with esbuild into
  `server/static/js/*.bundle.js` and embeds the result in the binary.
- esbuild is required. Tailwind is optional only in the sense that a machine with
  no Tailwind binary at all falls back to a placeholder stylesheet and an unstyled
  UI; a Tailwind binary that is found but fails fails the build, so a broken
  toolchain cannot silently ship an unstyled deployment.

The bundle is compiled into the binary, so editing a frontend file does nothing
until `cargo build` runs.

The auth pages also load a separate `pow.bundle.js`; it does nothing unless the
server rendered a proof-of-work element. It is the browser half of the self-hosted challenge: it
solves `SHA-256(seed || nonce)` in time-bounded chunks, then fills the hidden
nonce. Its SHA-256 and solver live in `frontend/core/pow.js` and are covered by
Node's `--test` runner; without a rendered challenge the entry does nothing.

## Internationalization

The UI translations live in `server/locales/` (`en.toml`, `zh.toml`, plus the email
templates `email_en.toml` / `email_zh.toml`) and are compiled into the binary with
`include_flate!`, DEFLATE-compressed. Anonymous pages resolve the browser's
`Accept-Language` against English and Chinese and use `[ui] default_language`
when none matches. A signed-in account uses its saved preference; with none, or
an unsupported one, it follows `[ui] default_language` too rather than the
browser's language.

## Tests

```bash
node --test "server/frontend/**/*.test.js"
```

Browser end-to-end tests live in `e2e/` and run through Playwright; see
[Testing](/dev/testing).

## Related

- [Architecture](/dev/architecture) — how the frontend fits the server crates.
- [Testing](/dev/testing) — the full suite and CI matrix.
