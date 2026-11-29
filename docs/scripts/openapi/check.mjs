#!/usr/bin/env node
// Verifies that the committed OpenAPI documents are current and well formed.
//
//   npm run --prefix docs check
//
// Three guards live here:
//   1. the committed JSON is exactly what the generator would write now;
//   2. the English and Chinese documents describe the same operations;
//   3. every operation carries the fields the interactive page relies on.
//
// The authoritative route-table comparison lives in
// `server/tests/openapi_spec_test.rs`; this script keeps the docs side honest
// on its own, before `npm ci` has installed anything.
//
// Dependency-free on purpose: it must run before `npm ci`.

import { readFileSync } from 'node:fs';
import { dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

import {
  BINARY_OPERATIONS,
  PAGE_TAGS,
  PUBLIC_OPERATIONS,
  SESSION_ONLY_OPERATIONS,
} from './config.mjs';
import { buildSpec, operationsOf, readOperations, shapeKey } from './lib.mjs';
import { summaries } from './overlay.mjs';

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const errors = [];

function fail(message) {
  errors.push(message);
}

function manifestVersion() {
  const manifest = readFileSync(join(repoRoot, 'server', 'Cargo.toml'), 'utf8');
  const match = /^version\s*=\s*"([^"]+)"/m.exec(manifest);
  if (!match) throw new Error('server/Cargo.toml has no package version');
  return match[1];
}

function entryShape(entry) {
  const space = entry.indexOf(' ');
  return shapeKey(entry.slice(0, space), entry.slice(space + 1));
}

const PUBLIC_SHAPES = new Set(PUBLIC_OPERATIONS.map(entryShape));
const SESSION_ONLY_SHAPES = new Set(SESSION_ONLY_OPERATIONS.map(entryShape));
const BINARY_SHAPES = new Set(BINARY_OPERATIONS.map(entryShape));

const LOCALES = [
  {
    id: 'en',
    pages: join(repoRoot, 'docs', 'reference', 'api'),
    target: join(repoRoot, 'docs', 'public', 'openapi.json'),
  },
  {
    id: 'zh',
    pages: join(repoRoot, 'docs', 'zh', 'reference', 'api'),
    target: join(repoRoot, 'docs', 'public', 'openapi.zh.json'),
  },
];

const version = manifestVersion();
const specs = new Map();
const operationShapes = new Map();

for (const locale of LOCALES) {
  const label = relative(repoRoot, locale.target);
  const expected = buildSpec(readOperations(locale.pages), locale.id, version);
  let committed;
  try {
    committed = JSON.parse(readFileSync(locale.target, 'utf8'));
  } catch (error) {
    fail(`${label}: cannot read the committed document (${error.message})`);
    continue;
  }
  if (JSON.stringify(committed) !== JSON.stringify(expected)) {
    fail(`${label}: the committed document is stale; run "npm run --prefix docs openapi"`);
  }
  specs.set(locale.id, committed);
  operationShapes.set(
    locale.id,
    new Set(operationsOf(committed).map(({ method, path }) => shapeKey(method, path))),
  );
}

function validate(locale, spec) {
  const label = relative(repoRoot, LOCALES.find((entry) => entry.id === locale).target);
  if (!String(spec.openapi ?? '').startsWith('3.1')) fail(`${label}: openapi must be a 3.1 document`);
  if (!spec.info?.title) fail(`${label}: info.title is missing`);
  if (spec.info?.version !== version) {
    fail(`${label}: info.version must match server/Cargo.toml (${version})`);
  }
  const declaredTags = new Set((spec.tags ?? []).map((tag) => tag.name));
  const usedTags = new Set();
  const operationIds = new Set();

  for (const { method, path, operation } of operationsOf(spec)) {
    const where = `${label}: ${method} ${path}`;
    const shape = shapeKey(method, path);

    if (!operation.summary) fail(`${where}: summary is missing`);
    if (!operation.description) fail(`${where}: description is missing`);
    if (!operation.operationId) {
      fail(`${where}: operationId is missing`);
    } else if (operationIds.has(operation.operationId)) {
      fail(`${where}: duplicate operationId ${operation.operationId}`);
    } else {
      operationIds.add(operation.operationId);
    }

    if (!Array.isArray(operation.tags) || operation.tags.length === 0) {
      fail(`${where}: tags are missing`);
    } else {
      for (const tag of operation.tags) {
        if (!declaredTags.has(tag)) fail(`${where}: undeclared tag ${tag}`);
        usedTags.add(tag);
      }
    }

    const templateParams = [...path.matchAll(/\{([^}]+)\}/g)].map((match) => match[1]);
    if (!Array.isArray(operation.parameters)) {
      fail(`${where}: parameters must be an array`);
    } else {
      const pathParams = operation.parameters
        .filter((param) => param.in === 'path')
        .map((param) => param.name);
      if (
        templateParams.length !== pathParams.length ||
        templateParams.some((name) => !pathParams.includes(name))
      ) {
        fail(`${where}: path parameters do not match the template`);
      }
    }

    const responses = operation.responses ?? {};
    const codes = Object.keys(responses);
    if (codes.length === 0) fail(`${where}: responses are missing`);
    if (!codes.some((code) => /^[23]\d\d$/.test(code))) {
      fail(`${where}: no success response`);
    }

    const access = operation['x-nanofile-access'];
    if (!['public', 'session-only', 'capability'].includes(access)) {
      fail(`${where}: invalid x-nanofile-access ${access}`);
    }
    const security = operation.security ?? [];
    if (access === 'public' && security.length !== 0) {
      fail(`${where}: public operations must not require a credential`);
    }
    if (access === 'session-only' && !security.some((item) => item.sessionCookie)) {
      fail(`${where}: session-only operations must use the sessionCookie scheme`);
    }
    if (access === 'capability' && !security.some((item) => item.bearerAuth)) {
      fail(`${where}: capability operations must use bearerAuth`);
    }
    if (typeof operation['x-nanofile-try-it'] !== 'boolean') {
      fail(`${where}: x-nanofile-try-it must be a boolean`);
    }
    const multipart = Boolean(operation.requestBody?.content?.['multipart/form-data']);
    const expectedTryIt = !(
      access === 'session-only' ||
      BINARY_SHAPES.has(shape) ||
      multipart
    );
    if (operation['x-nanofile-try-it'] !== expectedTryIt) {
      fail(`${where}: x-nanofile-try-it should be ${expectedTryIt}`);
    }

    if (PUBLIC_SHAPES.has(shape) && access !== 'public') {
      fail(`${where}: listed as public in config.mjs but classified ${access}`);
    }
    if (SESSION_ONLY_SHAPES.has(shape) && access !== 'session-only') {
      fail(`${where}: listed as session-only in config.mjs but classified ${access}`);
    }
  }

  for (const tag of usedTags) {
    const localized = Object.values(PAGE_TAGS).map((entry) => entry[locale].name);
    if (!localized.includes(tag)) fail(`${label}: tag ${tag} is not in the page tag table`);
  }
  return usedTags;
}

for (const [locale, spec] of specs) {
  validate(locale, spec);
}

if (specs.size === 2) {
  const [en, zh] = ['en', 'zh'];
  const enShapes = operationShapes.get(en);
  const zhShapes = operationShapes.get(zh);
  for (const shape of enShapes) {
    if (!zhShapes.has(shape)) fail(`openapi.zh.json is missing the operation ${shape}`);
  }
  for (const shape of zhShapes) {
    if (!enShapes.has(shape)) fail(`openapi.json is missing the operation ${shape}`);
  }
  for (const [key, value] of Object.entries(summaries)) {
    if (!enShapes.has(key)) fail(`overlay summary ${key} matches no operation`);
    const enOperation = operationsOf(specs.get(en)).find(
      ({ method, path }) => shapeKey(method, path) === key,
    );
    const zhOperation = operationsOf(specs.get(zh)).find(
      ({ method, path }) => shapeKey(method, path) === key,
    );
    if (enOperation?.operation.summary !== value.en) {
      fail(`overlay summary ${key} is not applied in openapi.json`);
    }
    if (zhOperation?.operation.summary !== value.zh) {
      fail(`overlay summary ${key} is not applied in openapi.zh.json`);
    }
  }
}

if (errors.length > 0) {
  console.error(errors.map((error) => `openapi: ${error}`).join('\n'));
  console.error(`\n${errors.length} OpenAPI defect(s); see docs/dev/documentation.md.`);
  process.exit(1);
}

const en = operationsOf(specs.get('en')).length;
const zh = operationsOf(specs.get('zh')).length;
console.log(`openapi: ${en} operations (en), ${zh} (zh), ${Object.keys(summaries).length} overlay summaries`);
