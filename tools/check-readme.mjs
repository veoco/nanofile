#!/usr/bin/env node
// README guard: the landing page's feature list is a copy of the site's, and
// copies drift.
//
// Three surfaces name the same features: the two root READMEs, the site home
// cards and `what-is-nanofile`'s "What it is" list. Nothing read them together,
// so the list grew a bullet with a release and OCR shipped into the READMEs but
// never reached the home page. The list is a landing summary, not a changelog:
// one line per topic, at most eight (eight cards are two rows of four in the
// site grid), and the same labels everywhere.
//
// It also resolves the READMEs' site links against `docs/`. A moved page leaves
// a dead link in the README that `check-docs.mjs` cannot see, because it never
// reads the READMEs.
//
// Run with: node tools/check-readme.mjs
// No dependencies: it must run before `npm ci`.

import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");

// Eight cards are two rows of four: VitePress renders a feature count above
// three that is not a multiple of three as `grid-4` (25% of the row at 960px).
// A ninth card leaves the second row short.
const MAX_BULLETS = 8;

// A Chinese character is about twice as wide, so 60 of them are the same
// 120-column budget the English list gets.
const LINE_LIMIT = { "README.md": 120, "README.zh-CN.md": 60 };

// A feature entry is `- **Label** — text`; the Chinese README uses the doubled
// em dash. The label is the name all three surfaces share.
const SURFACES = [
  {
    readme: "README.md",
    featureHeading: "## Features",
    bullet: /^- \*\*([^*]+)\*\* — (.+)$/,
    home: "docs/index.md",
    whatIs: "docs/guide/start/what-is-nanofile.md",
    whatIsHeading: "## What it is",
    ignored: "One binary",
  },
  {
    readme: "README.zh-CN.md",
    featureHeading: "## 功能",
    bullet: /^- \*\*([^*]+)\*\* —— (.+)$/,
    home: "docs/zh/index.md",
    whatIs: "docs/zh/guide/start/what-is-nanofile.md",
    whatIsHeading: "## 它是什么",
    ignored: "一个二进制",
  },
];

const SITE_LINK = /https:\/\/veoco\.github\.io\/nanofile\/([^\s)>"']*)/g;
const OPERATION = /^(zh\/)?reference\/api\/operations\/([a-z0-9-]+)$/;

const errors = [];

function report(location, message) {
  errors.push(`${location}: ${message}`);
}

function read(rel) {
  try {
    return readFileSync(join(ROOT, rel), "utf8");
  } catch (error) {
    report(rel, `cannot read it (${error.message})`);
    return null;
  }
}

function splitLines(text) {
  return text.split(/\r?\n/);
}

function findSection(lines, heading) {
  const start = lines.findIndex((line) => line.trim() === heading);
  if (start < 0) return null;
  let end = start + 1;
  while (end < lines.length && !/^## /.test(lines[end])) end += 1;
  return { start, end };
}

function normalizeLabel(label) {
  return label.trim().replace(/[.。]$/, "").trim();
}

function readFeatures(surface) {
  const text = read(surface.readme);
  if (text === null) return [];
  const lines = splitLines(text);
  const section = findSection(lines, surface.featureHeading);
  if (!section) {
    report(surface.readme, `missing the "${surface.featureHeading}" heading`);
    return [];
  }
  const entries = [];
  for (let i = section.start + 1; i < section.end; i += 1) {
    if (!lines[i].trim()) continue;
    const match = surface.bullet.exec(lines[i]);
    if (!match) {
      report(
        `${surface.readme}:${i + 1}`,
        "expected one line per feature, shaped `- **Label** — text`; move the " +
          "detail to the owner page instead of wrapping or appending",
      );
      continue;
    }
    entries.push({ line: i + 1, label: normalizeLabel(match[1]), text: lines[i] });
  }
  return entries;
}

function checkFeatureList(surface, entries) {
  if (entries.length === 0) {
    report(surface.readme, "the feature list is empty");
    return;
  }
  if (entries.length > MAX_BULLETS) {
    report(
      surface.readme,
      `lists ${entries.length} features; the list stays at ${MAX_BULLETS} ` +
        "(eight cards are two rows of four on the site home page)",
    );
  }
  const seen = new Set();
  for (const entry of entries) {
    const location = `${surface.readme}:${entry.line}`;
    if (!entry.label) report(location, "the feature label is empty");
    if (seen.has(entry.label)) report(location, `duplicate feature label "${entry.label}"`);
    seen.add(entry.label);
    const limit = LINE_LIMIT[surface.readme];
    if (entry.text.length > limit) {
      report(
        location,
        `the feature line is ${entry.text.length} characters; the limit is ` +
          `${limit}. A clause belongs on the owner page, not appended here`,
      );
    }
  }
}

function readHomeTitles(rel) {
  const text = read(rel);
  if (text === null) return [];
  const lines = splitLines(text);
  if (lines[0]?.trim() !== "---") {
    report(rel, "missing the frontmatter");
    return [];
  }
  const titles = [];
  for (let i = 1; i < lines.length && lines[i].trim() !== "---"; i += 1) {
    const match = /^\s*title:\s*(.+?)\s*$/.exec(lines[i]);
    if (match) titles.push(normalizeLabel(match[1]));
  }
  return titles;
}

function readWhatIsLabels(surface) {
  const text = read(surface.whatIs);
  if (text === null) return null;
  const lines = splitLines(text);
  const section = findSection(lines, surface.whatIsHeading);
  if (!section) {
    report(surface.whatIs, `missing the "${surface.whatIsHeading}" heading`);
    return null;
  }
  const labels = [];
  for (let i = section.start + 1; i < section.end; i += 1) {
    const match = /^- \*\*([^*]+)\*\*/.exec(lines[i]);
    if (match) labels.push(normalizeLabel(match[1]));
  }
  return labels;
}

function compareLabels(location, name, expected, actual) {
  const length = Math.max(expected.length, actual.length);
  for (let i = 0; i < length; i += 1) {
    if (expected[i] === actual[i]) continue;
    const want = expected[i] === undefined ? "nothing" : `"${expected[i]}"`;
    const got = actual[i] === undefined ? "nothing" : `"${actual[i]}"`;
    report(location, `${name} ${i + 1} is ${got} but the README lists ${want}`);
  }
}

function readOperationIds(rel) {
  const text = read(rel);
  if (text === null) return new Set();
  try {
    const spec = JSON.parse(text);
    const ids = new Set();
    for (const item of Object.values(spec.paths ?? {})) {
      for (const operation of Object.values(item)) {
        if (operation?.operationId) ids.add(operation.operationId);
      }
    }
    return ids;
  } catch (error) {
    report(rel, `cannot parse the OpenAPI document (${error.message})`);
    return new Set();
  }
}

function checkSiteLinks() {
  const ids = {
    en: readOperationIds("docs/public/openapi.json"),
    zh: readOperationIds("docs/public/openapi.zh.json"),
  };
  let count = 0;
  for (const surface of SURFACES) {
    const text = read(surface.readme);
    if (text === null) continue;
    const lines = splitLines(text);
    for (let i = 0; i < lines.length; i += 1) {
      for (const match of lines[i].matchAll(SITE_LINK)) {
        count += 1;
        const target = match[1].split("#")[0].split("?")[0];
        const operation = OPERATION.exec(target);
        if (operation) {
          const language = operation[1] === "zh/" ? "zh" : "en";
          if (!ids[language].has(operation[2])) {
            report(
              `${surface.readme}:${i + 1}`,
              `link target ${match[0]} is not an operation in the committed document`,
            );
          }
          continue;
        }
        const page = target === "" || target.endsWith("/") ? `${target}index` : target;
        if (!existsSync(join(ROOT, "docs", `${page}.md`))) {
          report(`${surface.readme}:${i + 1}`, `link target ${match[0]} has no page under docs/`);
        }
      }
    }
  }
  return count;
}

const features = new Map();
for (const surface of SURFACES) {
  const entries = readFeatures(surface);
  checkFeatureList(surface, entries);
  features.set(surface.readme, entries);
  const labels = entries.map((entry) => entry.label);

  const titles = readHomeTitles(surface.home);
  if (titles.length === 0) report(surface.home, "the home page lists no feature cards");
  else compareLabels(surface.home, "the home page card", labels, titles);

  const whatIs = readWhatIsLabels(surface);
  if (whatIs !== null) {
    if (!whatIs.includes(surface.ignored)) {
      report(
        surface.whatIs,
        `cannot find the ignored "${surface.ignored}" item; the guard assumes the ` +
          "page adds it to the README list",
      );
    }
    compareLabels(
      surface.whatIs,
      'the "What it is" item',
      labels,
      whatIs.filter((label) => label !== surface.ignored),
    );
  }
}

const en = features.get("README.md") ?? [];
const zh = features.get("README.zh-CN.md") ?? [];
if (en.length !== zh.length) {
  report(
    "README.zh-CN.md",
    `lists ${zh.length} features but README.md lists ${en.length}; the two ` +
      "READMEs change together",
  );
}

const linkCount = checkSiteLinks();

if (errors.length > 0) {
  for (const error of errors) console.error(`error: ${error}`);
  console.error(`\n${errors.length} README defect(s); see docs/dev/documentation.md.`);
  process.exit(1);
}
console.log(`readme check passed: ${en.length} features, ${linkCount} site links`);
