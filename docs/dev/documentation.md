---
description: How to write and review a Nanofile documentation page.
---
# Documentation

The site is built with VitePress from `docs/`. Every English page has a Simplified
Chinese mirror under `docs/zh/`; both are changed in the same commit. This page is the
style guide for the guide, the reference and the developer pages.

## Page types

- **Tutorial** — a linear first-time path. One outcome, minimal explanation, a
  verification at the end.
- **How-to** — one task for somebody who already knows the product. Prerequisites,
  steps, verification, troubleshooting.
- **Explanation** — what something is and why it works that way. No numbered steps.
- **Reference** — exhaustive lookup, usually in `/reference/`. The guide links to it
  instead of copying it.

## Page template

```md
---
description: One sentence about the page.
---
# Task or concept

One-sentence outcome. **Who this is for:** … **Before you start:** …

## Before you start
## Steps
## Verify
## Troubleshoot
## Related
```

An explanation page swaps `Steps`/`Verify` for concept sections and keeps the heading
levels stable.

## Voice and structure

- Use the second person and the imperative for tasks; use the declarative for
  explanations.
- One idea per paragraph. Short paragraphs beat long ones.
- Put a critical warning in a `::: warning` or `::: danger` block, not in the middle
  of a paragraph.
- Every task page has a **Verify** section and a **Related** list.
- Tables are for options and comparisons, not for multi-step instructions.
- Aim for 80–120 lines. Split a page past about 200 lines, unless it is a
  linear tutorial whose steps are easier to follow on one page.
- One topic has one owner page. Link to it instead of repeating the same paragraph.

## Terminology

| English | 中文 |
|---|---|
| library | 资料库 |
| share link | 分享链接 |
| upload link | 上传链接 |
| WebDAV key | WebDAV 密钥 |
| API key | API 密钥 |
| sync token | 同步令牌 |
| session | 会话 |
| credential | 凭据 |
| site URL | 对外地址（`site_url`） |
| master secret | 主密钥 |
| sandbox | 沙盒 |
| full-text index | 全文索引 |
| backfill | 补扫 |
| re-index | 重新索引 |
| probe | 探针 |

Use “library”, not “repo”, except when quoting a Seafile path or API. Use “task” for
the Task Management page and its queued and live entries; use “job” for one
background run in its runs list (the UI’s “Job” and “All jobs”), and say
“background job” on first use in a guide.

## UI labels

UI labels come from `server/locales/en.toml` and `server/locales/zh.toml`, not from
memory. In particular:

| English | 中文 |
|---|---|
| System Settings | 系统设置 |
| User Management | 用户管理 |
| Share Management | 分享管理 |
| Task Management | 任务管理 |
| Email Management | 邮件管理 |
| Restart server | 重启服务 |
| Sessions & Credentials | 会话与凭据 |
| Authentication | 身份验证 |
| Two-Factor Authentication | 两步验证 |

If a label changes in the UI, change the locale file and the pages that name it in the
same change.

## Bilingual pages

- English is the source. The Chinese page is a complete mirror, not a summary.
- Keep the same heading levels and the same set of pages. The checker enforces the
  page set for every group, but compares heading levels only on the guide.
- Translate the prose; keep code, commands, paths and field names unchanged.
- Use Chinese punctuation and Chinese quotation marks. Do not leave ASCII quotes in
  Chinese prose.
- A native speaker reviews the Chinese page; the checker cannot judge meaning.

## READMEs

`README.md` and `README.zh-CN.md` are the project's landing page: GitHub shows
them, and the release workflow copies `README.md` into every archive, so the text
has to stand on its own offline.

- The Features list is a landing summary, not a changelog: one bullet per topic,
  one line each, at most eight. Eight cards are two rows of four on the home page,
  because VitePress renders a feature count above three that is not a multiple of
  three as `grid-4`; a ninth card leaves the second row short.
- The same labels, in the same order, are the site home page's cards and
  `what-is-nanofile`'s "What it is" list, which adds "One binary". Change the three
  surfaces together; `node tools/check-readme.mjs` fails when they disagree.
- Detail belongs on the owner page. A new capability joins an existing bullet
  (admin console, optional media) or replaces one; it does not grow the bullet a
  second sentence.
- Both READMEs change in the same commit.
- A site link in a README is a real link: moving a page means updating the
  READMEs, and the same script resolves every link under
  `https://veoco.github.io/nanofile/` against `docs/`.

## Links and anchors

- Site-internal links are absolute and clean: `/guide/use/files-and-sharing`, not a
  relative `.md` path.
- An API operation is linked as `/reference/api/operations/<operationId>`; the
  checker resolves the id against the committed OpenAPI documents. Do not link a
  removed topic page — the redirects exist for readers, not for the docs.
- A stable cross-page link uses an explicit anchor (`## Sharing policy {#sharing-policy}`).
  The checker resolves explicit anchors and heading slugs.
- Moving a page means adding a static redirect under `docs/public/` and updating every
  internal link, the sidebar, the guide index and the READMEs.
- Do not link to `http://localhost` as an autolink; put it in backticks so VitePress
  does not treat it as a dead page.

## Images

- Put images in `docs/public/images/`; give them a descriptive file name.
- Every image needs alt text and, when it carries meaning, a caption.
- UI screenshots use a fixed demo dataset with no personal data. Provide light and dark
  variants when the contrast matters.
- A screenshot is a maintenance cost: update it when the UI changes, or leave it out.

## Review checklist

- [ ] The page states who it is for and what it assumes.
- [ ] A task page has prerequisites, steps and a verification.
- [ ] A concept page explains “why”, not only “what”.
- [ ] UI labels match the locale files.
- [ ] Every internal link and anchor resolves, in both languages.
- [ ] The READMEs name the same features as the site home page and `what-is-nanofile`.
- [ ] The Chinese page has the same depth and heading structure.
- [ ] `npm run --prefix docs check` and `npm run --prefix docs build` pass.
- [ ] The page is in the sidebar; a key page is also linked from the guide index.

## API reference

`docs/reference/api/` holds only the pages that do not describe a single
operation:

- `index.md` — the overview: surfaces, credentials, conventions, limits.
- `interactive.md` — the committed OpenAPI document rendered with
  `vitepress-openapi`, grouped by tag and with a Playground per operation.
- `authentication.md` — the credential and API-key model.
- `compatibility.md` — the comparison with the official Seafile API reference.
- `transfers.md`, `sync.md`, `webdav.md`, `notification.md` — the HTTP surfaces
  the OpenAPI document does not cover: token transfer URLs and protocols.
- `operations/[operationId].md` — a VitePress dynamic route. It renders one
  operation from the committed document; `[operationId].paths.js` enumerates the
  routes, and `docs/.vitepress/config.mts` builds the **API operations** sidebar
  group from the same document. Neither is hand-maintained.

The sidebar is keyed once for `/reference/`, so the operation groups are
visible from every reference page and expand by themselves when the active page
is one of their operations. Do not add a per-page sidebar key.

### The OpenAPI source

`docs/openapi/<locale>/*.md` is where an endpoint is described: one `##` section
per operation, holding the marker, the prose, the examples and the Seafile note.
A section documents one operation, or several methods of one route. The file
name is the tag (`files`, `sharing`, …); its description in
`docs/scripts/openapi/config.mjs` renders at the top of the tag's group.

- The English file starts with a `Source:` line naming the handler, service and
  test paths the file documents; the Chinese mirror does not repeat it, because
  the paths are the same in both locales. The generator ignores everything
  outside the `##` sections — including this line — and `check` does not validate
  it, so keep it current when one of those paths moves;
  `docs_api_reference_test` only enforces that every English file has one and no
  Chinese mirror repeats it.
- The generator (`docs/scripts/openapi/lib.mjs`) uses the section's prose as the
  operation `description`: endpoint markers and the structural Response, Body and
  Errors labels are removed. A label line that is only a label plus one example
  disappears; a label line that continues with an explanation keeps the
  explanation (including the inline example it quotes). Query parameters come
  from the marker and the query table; the success status, request and response
  examples come from the labels; every link is rewritten to the operation page
  or a published page. A link it cannot resolve fails the build instead of
  shipping a dead link.
- A request body is introduced by `**Body** (media type)`; repeat the label for
  another accepted encoding. A label line that names several encodings declares
  all of them. `**Response \`NNN\`**` introduces a response; repeating the same
  status adds an alternative example and examples are merged (a `null` next to a
  typed value becomes `anyOf: [type, null]`). Every backticked status code in the
  prose becomes a response with a generic description, so documenting `304`,
  `409`, `429` and the like in a sentence is enough; a `**Errors**` label with a
  code and an example fills that status's body. Binary operations (file bytes,
  thumbnail, revision) declare `application/octet-stream` instead, the routes in
  `BODYLESS_OPERATIONS` document no body at all, and
  `EMPTY_RESPONSE_OPERATIONS` answers with a bare status and documents no
  content.
- A `**Headers**` label followed by a `| Header | Meaning |` table declares
  response headers on the response label above it (or on the success response).
  A `| Field | Required | Meaning |` table sets the request schema's `required`
  set and property descriptions; a `| Query | Meaning |` table documents the
  query parameters (an optional `Required` column marks a parameter required).
  Labels must start their line: a Response or Body label in the middle of a
  sentence is a source error, because the prose before it would be reflowed into
  the wrong operation.
- Those examples are the only typed shape the document carries: the server
  builds Seafile's dynamic JSON from `serde_json` values, so there is no schema
  metadata to generate. An example therefore has to be valid JSON and accurate
  — take it from the handler and its tests. The English and Chinese payloads
  must be identical; `check` compares them and ignores localized schema
  descriptions. Multipart file fields become `format: binary`, so a multipart
  body needs no JSON example.
- The operation also carries `x-nanofile-success`, the documented success status;
  the checker uses it instead of guessing from response-key order.
- `npm run --prefix docs openapi` rewrites `docs/public/openapi.json` and
  `docs/public/openapi.zh.json`; `npm run --prefix docs check` fails when the
  committed files are stale.
- The operation set is pinned twice: `openapi_spec_test` compares the document
  with `capability::route_inventory()`, and `docs_api_reference` compares the
  source tree with the same table. A new endpoint needs the capability table and
  a source section in the same change.
- `docs/openapi/` is not rendered as pages. An operation is described there and
  nowhere else: the topic pages that used to duplicate the prose are gone, and
  their URLs have a static redirect under `docs/public/`.
- VitePress local search does not index dynamic routes, so the operation pages
  are reached through the sidebar. The overview, the concept pages and the
  protocol pages stay searchable.

## Commands

```bash
npm ci --prefix docs
npm run --prefix docs openapi
npm run --prefix docs check
npm run --prefix docs build
cargo test -p server --test api docs_api_reference
cargo test -p server --test api openapi_spec
```

The checker walks `docs/guide`, `docs/reference` and `docs/dev`; it compares the
English and Chinese page sets, every internal link and anchor, and the **guide's**
sidebar coverage, and — on the guide only — the heading levels and the
`description` frontmatter. It resolves links to the dynamic operation pages
against the committed OpenAPI documents, and it requires a static redirect for
every page in its `MOVED` list: add the old URL there when you move a page. A
missing `description` is a warning, not an error. The checker also verifies the
compatibility page's Summary counts against its operation rows.

## Related

- [Contributing](/dev/contributing) — the code and commit rules.
- [Testing](/dev/testing) — the Rust, frontend and browser suites.
- [Building](/dev/build) — the toolchain and the frontend assets.
