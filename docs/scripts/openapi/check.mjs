#!/usr/bin/env node
// Verifies that the committed OpenAPI documents are current and well formed.
//
//   npm run --prefix docs check
//
// Five guards live here:
//   1. the committed JSON is exactly what the generator would write now;
//   2. the English and Chinese documents describe the same operations and the
//      same request/response examples and schema structure (localized schema
//      descriptions are the only permitted difference);
//   3. every operation carries the fields the interactive page relies on,
//      documents a JSON example for its request body and success response, and
//      carries the schema derived from that example (never the old
//      `additionalProperties` placeholder);
//   4. every link in a description points at a page or operation page that
//      exists (the generator rewrites the authored links; this proves it);
//   5. a media type, status code or response header the source prose declares
//      reaches the document, and the description keeps no structural label.
//
// The authoritative route-table comparison lives in
// `server/tests/openapi_spec_test.rs`; this script keeps the docs side honest
// on its own, before `npm ci` has installed anything.
//
// Dependency-free on purpose: it must run before `npm ci`.

import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

import {
  BINARY_OPERATIONS,
  BODYLESS_OPERATIONS,
  EMPTY_RESPONSE_OPERATIONS,
  PUBLISHED_PAGES,
  PUBLIC_OPERATIONS,
  SESSION_ONLY_OPERATIONS,
  TAGS,
  readSiteBase,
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
const BODYLESS_SHAPES = new Set(BODYLESS_OPERATIONS.map(entryShape));
const EMPTY_RESPONSE_SHAPES = new Set(EMPTY_RESPONSE_OPERATIONS.map(entryShape));

/** Whether an `additionalProperties` keyword survives anywhere in a schema. */
function hasAdditionalProperties(value) {
  if (!value || typeof value !== 'object') return false;
  if (Object.prototype.hasOwnProperty.call(value, 'additionalProperties')) return true;
  return Object.values(value).some(hasAdditionalProperties);
}

/** Remove localized schema wording before comparing the two documents. */
function stripSchemaDescriptions(schema) {
  if (Array.isArray(schema)) return schema.map(stripSchemaDescriptions);
  if (!schema || typeof schema !== 'object') return schema;
  const out = {};
  for (const [key, value] of Object.entries(schema)) {
    if (key === 'description') continue;
    if (key === 'properties') {
      out.properties = {};
      for (const [name, property] of Object.entries(value)) {
        out.properties[name] = stripSchemaDescriptions(property);
      }
    } else if (['items', 'anyOf', 'oneOf', 'allOf'].includes(key)) {
      out[key] = stripSchemaDescriptions(value);
    } else {
      out[key] = value;
    }
  }
  return out;
}

function contentForComparison(content) {
  const out = {};
  for (const [contentType, media] of Object.entries(content ?? {})) {
    out[contentType] = media.schema
      ? { ...media, schema: stripSchemaDescriptions(media.schema) }
      : media;
  }
  return out;
}

/** The media-type content of an operation that both locales must share. */
function documentedContent(operation) {
  const success = operation['x-nanofile-success'];
  return {
    success: contentForComparison(operation.responses?.[success]?.content),
    request: contentForComparison(operation.requestBody?.content),
  };
}

// A dependency-free re-parse of the authored source, used to prove the
// generator did not drop a declared media type, status code or response header.
const COMPARE_MARKER = /^`(GET|POST|PUT|DELETE|PATCH) (\/[^`]*)`$/;
const COMPARE_FENCE = /^\s*(```|~~~)/;
const COMPARE_BODY = /^\*\*(?:Body|请求体)\*\*/;
const COMPARE_HEADERS = /^\*\*(?:Headers|Response headers|响应头)\*\*/;
const COMPARE_MEDIA = [
  ['multipart/form-data', /multipart\/form-data|multipart body/i],
  [
    'application/x-www-form-urlencoded',
    /URL[- ]?encoded|urlencoded|x-www-form-urlencoded|form body|form-encoded|\bform\b(?![-/])|URL ?编码|表单/i,
  ],
  ['application/json', /\bJSON\b|\bjson\b/i],
];

function mediaTypesInLine(line) {
  return COMPARE_MEDIA.filter(([, pattern]) => pattern.test(line)).map(([type]) => type);
}

/** The declarations one locale's source makes per operation. */
function readSourceDeclarations(locale) {
  const pagesDir = join(repoRoot, 'docs', 'openapi', locale);
  const declarations = new Map();
  for (const file of readdirSync(pagesDir).sort()) {
    if (!file.endsWith('.md')) continue;
    const pageKey = file.slice(0, -3);
    if (!TAGS[pageKey]) continue;
    const lines = readFileSync(join(pagesDir, file), 'utf8').split(/\r?\n/);
    const sections = [];
    let current = [];
    let fenced = false;
    for (const line of lines) {
      if (COMPARE_FENCE.test(line)) {
        fenced = !fenced;
        current.push(line);
        continue;
      }
      if (!fenced && /^(#{2,3})\s+/.test(line)) {
        sections.push(current);
        current = [];
        continue;
      }
      current.push(line);
    }
    sections.push(current);

    for (const section of sections) {
      const markers = [];
      let inFence = false;
      for (let index = 0; index < section.length; index += 1) {
        if (COMPARE_FENCE.test(section[index])) {
          inFence = !inFence;
          continue;
        }
        if (inFence) continue;
        const match = COMPARE_MARKER.exec(section[index].trim());
        if (match) markers.push({ method: match[1], path: match[2].split('?')[0], index });
      }
      for (let position = 0; position < markers.length; position += 1) {
        const marker = markers[position];
        const end = position + 1 < markers.length ? markers[position + 1].index : section.length;
        const segment = section.slice(marker.index + 1, end);
        const declaration = { media: new Set(), codes: new Set(), headers: new Set() };
        let segmentFence = false;
        for (let index = 0; index < segment.length; index += 1) {
          const line = segment[index];
          if (COMPARE_FENCE.test(line)) {
            segmentFence = !segmentFence;
            continue;
          }
          if (segmentFence) continue;
          const trimmed = line.trim();
          for (const code of trimmed.matchAll(/`(\d{3})`/g)) {
            const value = Number(code[1]);
            if (value >= 100 && value <= 599) declaration.codes.add(code[1]);
          }
          if (COMPARE_BODY.test(trimmed)) {
            for (const type of mediaTypesInLine(trimmed)) declaration.media.add(type);
          }
          if (!COMPARE_HEADERS.test(trimmed)) continue;
          let tableAt = index + 1;
          while (tableAt < segment.length && segment[tableAt].trim() === '') tableAt += 1;
          if (
            tableAt + 1 >= segment.length ||
            !/^\|/.test(segment[tableAt].trim()) ||
            !/^\|(?:\s*:?-{3,}:?\s*\|)+$/.test(segment[tableAt + 1].trim())
          ) {
            continue;
          }
          let row = tableAt + 2;
          for (; row < segment.length && /^\|/.test(segment[row].trim()); row += 1) {
            const first = segment[row].trim().replace(/^\|/, '').split('|')[0];
            for (const name of first.matchAll(/`([^`]+)`/g)) declaration.headers.add(name[1].trim());
          }
          index = row - 1;
        }
        declarations.set(shapeKey(marker.method, marker.path), declaration);
      }
    }
  }
  return declarations;
}

function walkSchema(schema, visit) {
  if (!schema || typeof schema !== 'object') return;
  visit(schema);
  if (schema.properties) {
    for (const property of Object.values(schema.properties)) walkSchema(property, visit);
  }
  for (const key of ['items', 'anyOf', 'oneOf', 'allOf']) {
    if (Array.isArray(schema[key])) schema[key].forEach((entry) => walkSchema(entry, visit));
    else if (schema[key]) walkSchema(schema[key], visit);
  }
}

const LOCALES = [
  {
    id: 'en',
    pages: join(repoRoot, 'docs', 'openapi', 'en'),
    target: join(repoRoot, 'docs', 'public', 'openapi.json'),
    docs: join(repoRoot, 'docs'),
  },
  {
    id: 'zh',
    pages: join(repoRoot, 'docs', 'openapi', 'zh'),
    target: join(repoRoot, 'docs', 'public', 'openapi.zh.json'),
    docs: join(repoRoot, 'docs', 'zh'),
  },
];

const version = manifestVersion();
const specs = new Map();
const operationShapes = new Map();
const operationIds = new Map();

for (const locale of LOCALES) {
  const label = relative(repoRoot, locale.target);
  let expected;
  try {
    expected = buildSpec(readOperations(locale.pages), locale.id, version);
  } catch (error) {
    fail(`${label}: cannot build the document: ${error.message}`);
    continue;
  }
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
  operationIds.set(
    locale.id,
    new Set(
      operationsOf(committed).map(({ operation }) => operation.operationId),
    ),
  );
}

const SITE_BASE = readSiteBase();

/** The site-relative path of a rewritten link, or `null` when the link is external. */
function internalTarget(target) {
  if (/^(?:[a-z][a-z0-9+.-]*:|\/\/)/i.test(target)) return null;
  if (!target.startsWith(SITE_BASE)) {
    fail(`internal link ${target} is not rewritten to the site base (${SITE_BASE})`);
    return null;
  }
  return target.slice(SITE_BASE.length).replace(/^\//, '').replace(/^zh\//, '');
}

function publishedPageExists(locale, page) {
  if (!PUBLISHED_PAGES.has(page)) return false;
  const file = page === '' ? 'index.md' : `${page}.md`;
  return existsSync(join(repoRoot, 'docs', locale === 'zh' ? 'zh' : '', 'reference', 'api', file));
}

function validateLinks(locale, where, text) {
  const label = `${locale}: ${where}`;
  const ids = operationIds.get(locale) ?? new Set();
  for (const match of text.matchAll(/\]\(([^)\s]+)\)/g)) {
    const target = match[1];
    const path = internalTarget(target);
    if (path === null) continue;
    const hashAt = path.indexOf('#');
    const pagePath = hashAt === -1 ? path : path.slice(0, hashAt);
    const page = pagePath.replace(/\/$/, '');
    if (page === 'reference/api') continue;
    const operation = /^reference\/api\/operations\/([a-z0-9-]+)$/.exec(page);
    if (operation) {
      if (!ids.has(operation[1])) {
        fail(`${label}: link to a missing operation page: ${target}`);
      }
      continue;
    }
    const reference = /^reference\/api\/([a-z0-9-]+)$/.exec(page);
    if (reference) {
      if (!publishedPageExists(locale, reference[1])) {
        fail(`${label}: link to a removed reference page: ${target}`);
      }
      continue;
    }
    if (page.startsWith('reference/')) {
      fail(`${label}: unexpected reference link: ${target}`);
      continue;
    }
    // A prose page: the file must exist, with the locale prefix it was written for.
    const docsRoot = join(repoRoot, 'docs');
    const localePath = locale === 'zh' ? join(docsRoot, 'zh') : docsRoot;
    const candidate = join(localePath, `${page}.md`);
    const candidateZh = join(localePath, page, 'index.md');
    if (!existsSync(candidate) && !existsSync(candidateZh)) {
      fail(`${label}: link to a missing page: ${target}`);
    }
  }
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
  const seenIds = new Set();

  for (const tag of spec.tags ?? []) {
    if (!tag.description) fail(`${label}: tag ${tag.name} has no description`);
    else validateLinks(locale, `tag ${tag.name}`, tag.description);
  }

  for (const { method, path, operation } of operationsOf(spec)) {
    const where = `${method} ${path}`;
    const shape = shapeKey(method, path);

    if (!operation.summary) fail(`${label}: ${where}: summary is missing`);
    if (!operation.description) {
      fail(`${label}: ${where}: description is missing`);
    } else {
      validateLinks(locale, where, operation.description);
    }
    if (!operation.operationId) {
      fail(`${label}: ${where}: operationId is missing`);
    } else if (seenIds.has(operation.operationId)) {
      fail(`${label}: ${where}: duplicate operationId ${operation.operationId}`);
    } else {
      seenIds.add(operation.operationId);
    }

    if (!Array.isArray(operation.tags) || operation.tags.length === 0) {
      fail(`${label}: ${where}: tags are missing`);
    } else {
      for (const tag of operation.tags) {
        if (!declaredTags.has(tag)) fail(`${label}: ${where}: undeclared tag ${tag}`);
        usedTags.add(tag);
      }
    }

    const templateParams = [...path.matchAll(/\{([^}]+)\}/g)].map((match) => match[1]);
    if (!Array.isArray(operation.parameters)) {
      fail(`${label}: ${where}: parameters must be an array`);
    } else {
      const pathParams = operation.parameters
        .filter((param) => param.in === 'path')
        .map((param) => param.name);
      if (
        templateParams.length !== pathParams.length ||
        templateParams.some((name) => !pathParams.includes(name))
      ) {
        fail(`${label}: ${where}: path parameters do not match the template`);
      }
    }

    const responses = operation.responses ?? {};
    const codes = Object.keys(responses);
    if (codes.length === 0) fail(`${label}: ${where}: responses are missing`);
    if (!codes.some((code) => /^[23]\d\d$/.test(code))) {
      fail(`${label}: ${where}: no success response`);
    }

    // Every JSON response and request body documents a captured example; the
    // schema is derived from it, so a missing example also means a missing
    // schema. Binary and empty responses are declared as such instead, and a
    // bodyless route must not document a body at all. Multipart bodies carry a
    // binary file field instead of a JSON example.
    const successCode = operation['x-nanofile-success'];
    if (typeof successCode !== 'string' || !/^[23]\d\d$/.test(successCode)) {
      fail(`${label}: ${where}: x-nanofile-success must be the 2xx/3xx success status`);
    } else if (!(successCode in responses)) {
      fail(`${label}: ${where}: x-nanofile-success (${successCode}) is not a response`);
    }
    if (EMPTY_RESPONSE_SHAPES.has(shape)) {
      if (responses[successCode]?.content !== undefined) {
        fail(`${label}: ${where}: an empty success response must not declare content`);
      }
    } else if (BINARY_SHAPES.has(shape)) {
      if (responses[successCode]?.content?.['application/octet-stream'] === undefined) {
        fail(`${label}: ${where}: a binary operation must declare application/octet-stream`);
      }
    } else {
      const media = responses[successCode]?.content?.['application/json'];
      if (!media) {
        fail(`${label}: ${where}: the success response does not declare application/json`);
      } else {
        if (media.example === undefined) {
          fail(`${label}: ${where}: the success response has no JSON example`);
        }
        if (!media.schema) {
          fail(`${label}: ${where}: the success response has no schema derived from its example`);
        }
      }
    }
    if (BODYLESS_SHAPES.has(shape) && operation.requestBody) {
      fail(`${label}: ${where}: a bodyless operation must not document a request body`);
    }
    for (const [contentType, media] of Object.entries(operation.requestBody?.content ?? {})) {
      if (media.example === undefined && contentType !== 'multipart/form-data') {
        fail(`${label}: ${where}: the ${contentType} request body has no example`);
      }
      if (!media.schema) {
        fail(`${label}: ${where}: the ${contentType} request body has no schema`);
      }
    }
    for (const [code, response] of Object.entries(responses)) {
      for (const [contentType, media] of Object.entries(response.content ?? {})) {
        if (hasAdditionalProperties(media.schema)) {
          fail(
            `${label}: ${where}: ${code} ${contentType} keeps an additionalProperties schema; ` +
              'describe the body with an example instead',
          );
        }
      }
    }
    for (const [contentType, media] of Object.entries(operation.requestBody?.content ?? {})) {
      if (hasAdditionalProperties(media.schema)) {
        fail(
          `${label}: ${where}: the ${contentType} request body keeps an additionalProperties schema; ` +
            'describe the body with an example instead',
        );
      }
    }

    const access = operation['x-nanofile-access'];
    if (!['public', 'session-only', 'capability'].includes(access)) {
      fail(`${label}: ${where}: invalid x-nanofile-access ${access}`);
    }
    const security = operation.security ?? [];
    if (access === 'public' && security.length !== 0) {
      fail(`${label}: ${where}: public operations must not require a credential`);
    }
    if (access === 'session-only' && !security.some((item) => item.sessionCookie)) {
      fail(`${label}: ${where}: session-only operations must use the sessionCookie scheme`);
    }
    if (access === 'capability' && !security.some((item) => item.bearerAuth)) {
      fail(`${label}: ${where}: capability operations must use bearerAuth`);
    }
    if (typeof operation['x-nanofile-try-it'] !== 'boolean') {
      fail(`${label}: ${where}: x-nanofile-try-it must be a boolean`);
    }
    const multipart = Boolean(operation.requestBody?.content?.['multipart/form-data']);
    const expectedTryIt = !(
      access === 'session-only' ||
      BINARY_SHAPES.has(shape) ||
      multipart
    );
    if (operation['x-nanofile-try-it'] !== expectedTryIt) {
      fail(`${label}: ${where}: x-nanofile-try-it should be ${expectedTryIt}`);
    }

    if (PUBLIC_SHAPES.has(shape) && access !== 'public') {
      fail(`${label}: ${where}: listed as public in config.mjs but classified ${access}`);
    }
    if (SESSION_ONLY_SHAPES.has(shape) && access !== 'session-only') {
      fail(`${label}: ${where}: listed as session-only in config.mjs but classified ${access}`);
    }
  }

  for (const tag of usedTags) {
    const localized = Object.values(TAGS).map((entry) => entry[locale].name);
    if (!localized.includes(tag)) fail(`${label}: tag ${tag} is not in the tag table`);
  }
  return usedTags;
}

for (const [locale, spec] of specs) {
  validate(locale, spec);
}

// Cross-check the generated operations against the authored source: a media
// type, status code or response header the prose declares must reach the
// document, and the description must not keep structural labels.
for (const [locale, spec] of specs) {
  const declarations = readSourceDeclarations(locale);
  for (const { method, path, operation } of operationsOf(spec)) {
    const shape = shapeKey(method, path);
    const declared = declarations.get(shape);
    if (!declared) continue;
    const where = `${locale}: ${method} ${path}`;

    if (/\*\*(?:Response `|响应 `|Body\*\*|请求体\*\*)/.test(operation.description ?? '')) {
      fail(`${where}: the description still contains a structural label`);
    }
    const content = operation.requestBody?.content ?? {};
    for (const type of declared.media) {
      if (!(type in content)) {
        fail(`${where}: the source declares a ${type} request body but the document has none`);
      }
    }
    for (const code of declared.codes) {
      if (!(code in (operation.responses ?? {}))) {
        fail(`${where}: the source documents ${code} but the response is missing`);
      }
    }
    const headerNames = new Set(
      Object.values(operation.responses ?? {}).flatMap((response) =>
        Object.keys(response.headers ?? {}),
      ),
    );
    for (const name of declared.headers) {
      if (!headerNames.has(name)) {
        fail(`${where}: the source declares the ${name} response header but the document has none`);
      }
    }

    // A multipart file field must be binary, not a string with a file name.
    for (const [contentType, media] of Object.entries(operation.requestBody?.content ?? {})) {
      if (contentType !== 'multipart/form-data' || !media.schema) continue;
      walkSchema(media.schema, (schema) => {
        for (const name of Object.keys(schema.properties ?? {})) {
          if (!/^(?:file|files|avatar)$/i.test(name)) continue;
          if (schema.properties[name].format !== 'binary') {
            fail(`${where}: the multipart ${name} field must declare format: binary`);
          }
        }
      });
    }
  }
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

  // The two locales document the same wire format: identical examples and
  // therefore identical schemas. Only the prose around them is translated.
  const enOperations = new Map(
    operationsOf(specs.get(en)).map(({ method, path, operation }) => [shapeKey(method, path), operation]),
  );
  const zhOperations = new Map(
    operationsOf(specs.get(zh)).map(({ method, path, operation }) => [shapeKey(method, path), operation]),
  );
  for (const [shape, enOperation] of enOperations) {
    const zhOperation = zhOperations.get(shape);
    if (!zhOperation) continue;
    if (
      JSON.stringify(documentedContent(enOperation)) !==
      JSON.stringify(documentedContent(zhOperation))
    ) {
      fail(
        `openapi.zh.json and openapi.json describe different request/response examples for ${shape}`,
      );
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
