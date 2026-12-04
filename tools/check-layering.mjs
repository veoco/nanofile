#!/usr/bin/env node
// Layering guard: keep the server's module dependency directions honest.
//
// The layers are conventions, not compiler errors, so a `crate::service::...`
// import added inside `repository` compiles and is invisible in review. This
// script scans the source for cross-module references and fails on a direction
// the architecture doc forbids. Two escape hatches exist, both explicit:
// `ALLOWED` (a permanent, reasoned exception) and `DEBT` (a known violation with
// a named file, so a *new* one cannot slip in while the old ones are cleaned up).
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

const TOP_LEVEL = new Set([
  "app", "body_limit", "console", "desktop", "domain", "face_tags", "filters", "fs",
  "handler", "http", "i18n", "indexer", "logging", "middleware", "notification", "ocr",
  "repository", "restart", "routes", "sandbox", "serve", "service", "settings", "setup",
  "startup", "static_assets", "tasks", "thumbnail_util", "tray", "ui", "webdav",
]);

const violations = [];
const debtHits = new Set();
const debtHitEntries = new Set();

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
