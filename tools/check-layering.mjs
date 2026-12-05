#!/usr/bin/env node
// Layering guard: keep the server's module dependency directions honest.
//
// The layers are conventions, not compiler errors, so a `crate::service::...`
// import added inside `repository` compiles and is invisible in review. This
// script scans the source for cross-module references and fails on a direction
// the architecture doc forbids.
//
// Two kinds of reference are checked:
//   1. type paths (`crate::repository::...`), extracted with `crateTargets`;
//   2. direct repository-handle access (`state.repos.repo.find_by_id(..)`, and
//      a local `let repos = &state.repos;` alias), extracted with
//      `repoHandleTargets`. Passing the handle itself to a service
//      (`&state.repos`, `state.repos.clone()`) is plumbing and allowed; the
//      adapter must not read repository rows itself.
//
// Two escape hatches exist, both explicit: `ALLOWED` (a permanent, reasoned
// exception) and the known-debt baselines (`DEBT` for type paths,
// `DEBT_HANDLE` for handle access) where each entry names the direction and the
// files that may still hit it, so a *new* one cannot slip in while the old ones
// are cleaned up.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, sep } from "node:path";

const ROOT = process.cwd();
const SERVER_SRC = join(ROOT, "server", "src");

// A module may not reference any of these modules. Directions not listed are
// allowed (e.g. service -> repository, handler -> service, ui -> service).
const RULES = {
  repository: ["service", "handler", "ui", "webdav", "middleware", "tasks", "sandbox", "app", "routes", "fs"],
  domain: ["repository", "service", "handler", "ui", "webdav", "middleware", "tasks", "sandbox", "app", "routes"],
  fs: ["service", "handler", "ui", "webdav", "middleware", "app", "routes", "sandbox"],
  sandbox: ["service", "handler", "ui", "webdav", "middleware", "tasks", "app", "routes"],
  service: ["handler", "ui", "webdav", "middleware", "settings", "app", "routes"],
  tasks: ["handler", "ui", "webdav", "middleware", "app", "routes"],
  handler: ["repository", "sandbox", "app", "routes"],
  middleware: ["handler", "ui", "webdav", "tasks", "sandbox", "app", "routes"],
  ui: ["handler", "repository", "tasks", "sandbox", "fs", "app", "routes"],
  webdav: ["handler", "ui", "repository", "app", "routes"],
  settings: ["handler", "ui", "webdav", "middleware", "app", "routes"],
};

// Permanent exceptions: each one needs a reason. `files` are path prefixes
// relative to `server/src`.
const ALLOWED = [
  {
    from: "fs",
    to: "tasks",
    files: ["fs/core/gc.rs"],
    reason: "GC runs as a job; JobContext is its progress/cancel port",
  },
  {
    from: "handler",
    to: "fs",
    files: [
      "handler/sync/",
      "handler/web/share_view.rs",
      "handler/web/upload.rs",
      "handler/web/zip_download.rs",
      "handler/web/download.rs",
    ],
    reason: "sync protocol and page/upload adapters consume block/tree functions directly",
  },
  {
    from: "handler",
    to: "tasks",
    files: ["handler/async_batch.rs", "handler/reindex.rs"],
    reason: "entry points that submit and read background jobs",
  },
  {
    from: "service",
    to: "tasks",
    files: ["service/face_tags/", "service/index/", "service/mail/"],
    reason: "job bodies and the index scheduler; the task system is the service layer's executor",
  },
];

// Known debt: existing cross-layer edges that a later change removes. Each entry
// names one direction and the files that may keep it; any file not listed fails,
// so the debt cannot grow. Entries whose files stop hitting the edge are printed
// as stale by `--report` and are safe to delete.
const DEBT = [
  {
    from: "ui",
    to: "repository",
    files: [
      "ui/admintasks.rs",
      "ui/auth.rs",
      "ui/client_login.rs",
      "ui/files.rs",
      "ui/left_panel_cache.rs",
    ],
    reason: "pages read the rows they render; drain them behind services page by page",
  },
  {
    from: "ui",
    to: "tasks",
    files: ["ui/admintasks.rs"],
    reason: "the sysadmin task pages read the job registry and run history directly",
  },
  {
    from: "ui",
    to: "fs",
    files: ["ui/files.rs", "ui/trash.rs"],
    reason: "the file page and the trash page read the tree through the filesystem engine",
  },
  {
    from: "ui",
    to: "sandbox",
    files: ["ui/system_settings.rs"],
    reason: "the settings page runs the sandbox probe",
  },
  {
    from: "webdav",
    to: "repository",
    files: ["webdav/handlers.rs", "webdav/util.rs"],
    reason: "the WebDAV tree helpers read repository rows",
  },
];

// Known debt of the second kind: adapters in a module that may not reference
// `repository` read repository rows through `state.repos.<facade>.` instead of
// going through a service. Same ratchet as `DEBT`: only the files listed here
// may keep the edge; everything else fails the gate.
const DEBT_HANDLE = [
  {
    from: "handler",
    files: [
      "handler/api_key.rs",
      "handler/chunked_upload.rs",
      "handler/device_wipe.rs",
      "handler/file.rs",
      "handler/links.rs",
      "handler/password.rs",
      "handler/reindex.rs",
      "handler/repo_password.rs",
      "handler/sync/block.rs",
      "handler/sync/commit.rs",
      "handler/sync/fs.rs",
      "handler/sync/jwt_token.rs",
      "handler/sync/permission.rs",
      "handler/sync/quota.rs",
      "handler/trash.rs",
      "handler/users.rs",
      "handler/web/download.rs",
      "handler/web/link_gate.rs",
      "handler/web/share_view.rs",
      "handler/web/upload.rs",
      "handler/web/zip_download.rs",
    ],
    reason: "protocol/page adapters read repository rows directly; move each query into the service that owns it",
  },
  {
    from: "ui",
    files: [
      "ui/activities.rs",
      "ui/admintasks.rs",
      "ui/api_keys.rs",
      "ui/auth.rs",
      "ui/auth_extractor.rs",
      "ui/client_login.rs",
      "ui/email.rs",
      "ui/files.rs",
      "ui/repos.rs",
      "ui/settings.rs",
      "ui/shares_data.rs",
      "ui/starred.rs",
      "ui/two_factor.rs",
    ],
    reason: "pages read the rows they render; drain them behind services page by page",
  },
  {
    from: "webdav",
    files: [
      "webdav/auth.rs",
      "webdav/propfind.rs",
    ],
    reason: "the WebDAV auth and tree helpers read repository rows directly",
  },
];

const TOP_LEVEL = new Set([
  "app", "body_limit", "console", "desktop", "domain", "face_tags", "filters", "fs",
  "handler", "http", "i18n", "indexer", "logging", "middleware", "notification", "ocr",
  "repository", "restart", "routes", "sandbox", "serve", "service", "settings", "setup",
  "startup", "static_assets", "tasks", "thumbnail_util", "tray", "ui", "webdav",
]);

const violations = [];
const debtHits = new Set();
const debtHitEntries = new Set();
const handleDebtHits = new Map(); // `${from} -> repository ${rel}` -> site count
const handleHitEntries = new Set();

function walk(dir) {
  const out = [];
  for (const entry of readdirSync(dir)) {
    const path = join(dir, entry);
    if (statSync(path).isDirectory()) out.push(...walk(path));
    else if (entry.endsWith(".rs")) out.push(path);
  }
  return out;
}

// Strip comments and string/char literals; keep byte offsets roughly aligned so
// `#[cfg(test)]` brace matching still works on the cleaned text.
function stripNonCode(text) {
  let out = "";
  let i = 0;
  const n = text.length;
  while (i < n) {
    const c = text[i];
    const next = text[i + 1];
    if (c === "/" && next === "/") {
      while (i < n && text[i] !== "\n") i++;
      continue;
    }
    if (c === "/" && next === "*") {
      i += 2;
      while (i < n && !(text[i] === "*" && text[i + 1] === "/")) i++;
      i += 2;
      continue;
    }
    if (c === '"') {
      i++;
      while (i < n) {
        if (text[i] === "\\") i += 2;
        else if (text[i] === '"') { i++; break; }
        else i++;
      }
      out += " ";
      continue;
    }
    if (c === "r" && (next === '"' || next === "#") && /^r#*"/.test(text.slice(i, i + 4))) {
      const m = /^r(#*)"/.exec(text.slice(i));
      const hashes = m[1];
      const close = '"' + hashes;
      i += m[0].length;
      while (i < n && text.slice(i, i + close.length) !== close) i++;
      i += close.length;
      out += " ";
      continue;
    }
    if (c === "'") {
      // Lifetime (`'a`) or char literal (`'x'`, `'\n'`). Treat `'x'` as a literal.
      if (text[i + 2] === "'" || (text[i + 1] === "\\" && text[i + 3] === "'")) {
        i += text[i + 1] === "\\" ? 4 : 3;
        out += " ";
        continue;
      }
      out += c;
      i++;
      continue;
    }
    out += c;
    i++;
  }
  return out;
}

// Drop `#[cfg(test)] mod ... { ... }` blocks (their imports are not architecture).
function stripTestModules(code) {
  let text = code;
  const re = /#\[cfg\(test\)\]\s*mod\s+\w+\s*\{/g;
  for (;;) {
    const m = re.exec(text);
    if (!m) break;
    let depth = 1;
    let i = re.lastIndex;
    while (i < text.length && depth > 0) {
      if (text[i] === "{") depth++;
      else if (text[i] === "}") depth--;
      i++;
    }
    text = text.slice(0, m.index) + " ".repeat(i - m.index) + text.slice(i);
    re.lastIndex = m.index;
  }
  return text;
}

// Collect the top-level module names a `use`/path refers to, following brace
// groups and multi-line paths. Only the first segment after `crate::` (and the
// members of a group opened directly there) is a top-level module; deeper
// segments are just names inside it (`crate::service::mail::settings` names
// `service`, not `mail`/`settings`). A line-by-line regex missed nested braces
// and multi-line groups, hiding whole dependency directions.
function crateTargets(code) {
  const found = [];
  const keyword = new Set(["self", "super", "crate", "as"]);

  // Parse from a path boundary until the end of this `use`/path expression.
  // `record` says whether the names at this level are top-level modules.
  function parsePath(start, record, offset) {
    let i = start;
    for (;;) {
      while (i < code.length && /\s/.test(code[i])) i++;
      if (i >= code.length) return i;
      const c = code[i];
      if (c === ";" || c === ")") return i;
      if (c === "*") { i++; continue; }
      if (c === ",") { i++; continue; }
      if (c === "}") return i + 1;
      if (c === "{") { i = parsePath(i + 1, record, offset); continue; }
      const m = /^[A-Za-z_][A-Za-z0-9_]*/.exec(code.slice(i));
      if (!m) return i;
      if (record && !keyword.has(m[0])) found.push({ name: m[0], offset });
      i += m[0].length;
      while (i < code.length && /\s/.test(code[i])) i++;
      if (code.startsWith("as ", i)) {
        i += 3;
        while (i < code.length && /[A-Za-z0-9_]/.test(code[i])) i++;
        continue;
      }
      if (code.startsWith("::", i)) {
        i += 2;
        while (i < code.length && /\s/.test(code[i])) i++;
        if (code[i] === "{") {
          // A group under a named segment holds that segment's members, which
          // are not top-level modules.
          i = parsePath(i + 1, false, offset);
          continue;
        }
        // The next identifier is a deeper segment, not a top-level module.
        const deeper = /^[A-Za-z_][A-Za-z0-9_]*/.exec(code.slice(i));
        if (!deeper) continue;
        i += deeper[0].length;
        continue;
      }
      continue;
    }
  }

  const re = /crate\s*::/g;
  let match;
  while ((match = re.exec(code))) {
    const offset = match.index;
    const after = match.index + match[0].length;
    let i = after;
    while (i < code.length && /\s/.test(code[i])) i++;
    if (code[i] === "{") {
      parsePath(i + 1, true, offset);
    } else {
      const m = /^[A-Za-z_][A-Za-z0-9_]*/.exec(code.slice(i));
      if (m && !keyword.has(m[0])) found.push({ name: m[0], offset });
    }
  }
  return found;
}

// `state.repos` fields that are plumbing rather than row access: cloning the
// aggregate for a service constructor and re-borrowing it for a service call.
const HANDLE_ALLOWED_FIELDS = new Set(["clone", "as_ref"]);

// Collect direct repository-handle access: `state.repos.<facade>.` plus the same
// access through a local alias (`let repos = &state.repos; repos.<facade>.`).
// Only the field name and its offset are returned; the direction rule decides
// whether that module may touch a repository at all.
function repoHandleTargets(code) {
  const found = [];
  const direct = /state\s*\.\s*repos\s*\.\s*([A-Za-z_][A-Za-z0-9_]*)/g;
  let match;
  while ((match = direct.exec(code))) {
    if (HANDLE_ALLOWED_FIELDS.has(match[1])) continue;
    found.push({ field: match[1], offset: match.index, via: "state.repos" });
  }

  // `let repos = &state.repos;` (and the `state.repos` clone-free spelling) is
  // how several files shorten the path; follow those aliases inside the file.
  const aliases = new Set();
  const alias = /let\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*&?\s*state\s*\.\s*repos\s*;/g;
  while ((match = alias.exec(code))) aliases.add(match[1]);
  for (const name of aliases) {
    const use = new RegExp(`\\b${name}\\s*\\.\\s*([A-Za-z_][A-Za-z0-9_]*)`, "g");
    let hit;
    while ((hit = use.exec(code))) {
      if (HANDLE_ALLOWED_FIELDS.has(hit[1])) continue;
      // Skip the `name` in unrelated paths such as `repos.foo` that are a
      // different local; only a bare alias followed by a field is recorded.
      found.push({ field: hit[1], offset: hit.index, via: name });
    }
  }
  return found;
}

function lineOfOffset(code, offset) {
  let line = 1;
  for (let i = 0; i < offset; i++) if (code[i] === "\n") line++;
  return line;
}

if (process.argv.includes("--selftest")) {
  const samples = [
    ["use crate::{fs::y, service::{self, validators}};", ["fs", "service"]],
    ["use crate::{\n  fs::y,\n  ui::z,\n};", ["fs", "ui"]],
    ["type A = crate::repository::Model;", ["repository"]],
    ["use crate::fs::core::lock as l;", ["fs"]],
  ];
  for (const [code, expected] of samples) {
    const names = new Set(crateTargets(code).map((t) => t.name));
    for (const name of expected) {
      if (!names.has(name)) {
        console.error(`layering selftest: ${name} missing from ${JSON.stringify(code)} (got ${[...names]})`);
        process.exit(1);
      }
    }
  }

  // Handle detector: direct access and alias access are caught, plumbing is not.
  const handleSamples = [
    ["let x = state.repos.repo.find_by_id(id).await?;", ["repo"]],
    ["let repos = &state.repos; let u = repos.user.find_by_id(id).await?;", ["user"]],
    ["let repos = state.repos.clone();", []],
    ["let r = service::repo::load(&state.repos, id);", []],
    ["let repos = &state.repos; let _ = repos.clone();", []],
  ];
  for (const [code, expected] of handleSamples) {
    const fields = repoHandleTargets(code).map((t) => t.field);
    for (const field of expected) {
      if (!fields.includes(field)) {
        console.error(`layering selftest: handle ${field} missing from ${JSON.stringify(code)} (got ${fields})`);
        process.exit(1);
      }
    }
  }
  console.log("Layer guard selftest: ok");
  process.exit(0);
}

function moduleOf(file) {
  const rel = relative(SERVER_SRC, file).split(sep).join("/");
  const first = rel.split("/")[0];
  if (first.endsWith(".rs")) return [first.replace(/\.rs$/, ""), rel];
  return [first, rel];
}

function matchesAny(rel, prefixes) {
  return prefixes.some((p) => (p.endsWith("/") ? rel.startsWith(p) : rel === p));
}

for (const file of walk(SERVER_SRC)) {
  const [from, rel] = moduleOf(file);
  if (!RULES[from]) continue;
  let code = readFileSync(file, "utf8");
  code = stripTestModules(stripNonCode(code));
  for (const { name: to, offset } of crateTargets(code)) {
      if (!TOP_LEVEL.has(to) || to === from) continue;
      const denied = RULES[from]?.includes(to);
      if (!denied) continue;
      const allowed = ALLOWED.some((a) => a.from === from && a.to === to && matchesAny(rel, a.files));
      if (allowed) continue;
      const debtIndex = DEBT.findIndex(
        (d) => d.from === from && d.to === to && matchesAny(rel, d.files),
      );
      if (debtIndex >= 0) {
        debtHits.add(`${from} -> ${to} ${rel}`);
        debtHitEntries.add(debtIndex);
        continue;
      }
      violations.push({
        file: rel,
        line: lineOfOffset(code, offset),
        from,
        to,
        text: `crate::${to}`,
      });
  }

  // Second detector: an adapter reading rows through the repository handle is a
  // repository reference even when no `crate::repository` path appears.
  if (RULES[from]?.includes("repository")) {
    const seenOnLine = new Set();
    for (const hit of repoHandleTargets(code)) {
      const line = lineOfOffset(code, hit.offset);
      // A file that both writes `state.repos.x` and reaches the same row through
      // an alias would otherwise count and report the hit twice.
      const key = `${line}:${hit.field}`;
      if (seenOnLine.has(key)) continue;
      seenOnLine.add(key);
      const handleEntry = DEBT_HANDLE.findIndex(
        (d) => d.from === from && matchesAny(rel, d.files),
      );
      if (handleEntry >= 0) {
        const key = `${from} -> repository ${rel}`;
        handleDebtHits.set(key, (handleDebtHits.get(key) ?? 0) + 1);
        handleHitEntries.add(handleEntry);
        continue;
      }
      violations.push({
        file: rel,
        line,
        from,
        to: "repository",
        text: `repository handle: ${hit.via}.${hit.field}`,
      });
    }
  }
}

if (process.argv.includes("--report")) {
  console.log(`Known debt (${debtHits.size} edges):`);
  for (const hit of [...debtHits].sort()) console.log(`  ${hit}`);
  const stale = DEBT.map((entry, index) => ({ entry, index })).filter(
    ({ index }) => !debtHitEntries.has(index),
  );
  if (stale.length) {
    console.log(`Stale debt entries (${stale.length}) - remove them:`);
    for (const { entry } of stale) {
      console.log(`  ${entry.from} -> ${entry.to}: ${entry.files.join(", ")}`);
    }
  }

  const handleSites = [...handleDebtHits.values()].reduce((sum, n) => sum + n, 0);
  console.log(
    `Known handle debt (${handleSites} sites in ${handleDebtHits.size} file edges):`,
  );
  for (const [hit, sites] of [...handleDebtHits].sort()) console.log(`  ${hit} (${sites})`);
  const staleHandles = DEBT_HANDLE.map((entry, index) => ({ entry, index })).filter(
    ({ index }) => !handleHitEntries.has(index),
  );
  if (staleHandles.length) {
    console.log(`Stale handle-debt entries (${staleHandles.length}) - remove them:`);
    for (const { entry } of staleHandles) {
      console.log(`  ${entry.from} -> repository: ${entry.files.join(", ")}`);
    }
  }
}

if (violations.length) {
  console.error(`Layering violations: ${violations.length}`);
  for (const v of violations) {
    console.error(`  ${v.file}:${v.line}: ${v.from} -> ${v.to}: ${v.text}`);
  }
  console.error(
    "\nIf this is a deliberate, documented exception add it to ALLOWED (with a reason);" +
      " if it is existing debt add the file to DEBT so the debt cannot grow.",
  );
  process.exit(1);
}

console.log(`Layer guard: ok (${debtHits.size} known-debt edges)`);
