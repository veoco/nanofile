// Builds the OpenAPI document from the authored operation source.
//
// `docs/openapi/<locale>/*.md` is the source of truth for endpoint prose: one
// section per operation, with the marker, its prose, its examples and its
// Seafile note. This module turns those sections into operations.
// A request or response body is described by its JSON example:
// `schemaFromExample` derives the schema the interactive page renders from it,
// because the server's Seafile-compatible payloads are built from `serde_json`
// values and carry no type metadata to generate from.
// `generate.mjs` writes the result, `check.mjs` re-runs it in memory and
// compares against the committed files, and `server/tests/openapi_spec_test.rs`
// pins the operation set to `capability::route_inventory()`.
//
// Dependency-free on purpose: `npm run check` runs before `npm ci`.

import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { parseAnchors, splitFrontmatter } from '../lib/markdown.mjs';
import {
  ANCHOR_ALIASES,
  API_PREFIXES,
  BINARY_OPERATIONS,
  BODYLESS_OPERATIONS,
  EMPTY_RESPONSE_OPERATIONS,
  EXTRA_PATHS,
  INFO,
  L10N,
  PAGE_ALIASES,
  PUBLISHED_PAGES,
  PUBLIC_OPERATIONS,
  SERVERS,
  SESSION_ONLY_OPERATIONS,
  TAGS,
  readSiteBase,
} from './config.mjs';
import { summaries } from './overlay.mjs';

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');

const METHODS = ['GET', 'POST', 'PUT', 'DELETE', 'PATCH'];
const METHOD_ORDER = new Map(METHODS.map((method, index) => [method, index]));
const FENCE = /^\s*(```|~~~)/;
const HEADING = /^(#{2,3})\s+(.*)$/;
const MARKER = /^`(GET|POST|PUT|DELETE|PATCH) (\/[^`]*)`$/;
const GENERIC_MARKER = /^`(GET|POST|PUT|DELETE|PATCH) \//;
// A structural label at the start of a line. Both locales use one:
// `**Response \`200\`**` / `**响应 \`200\`**`, `**Body** (JSON)` /
// `**请求体**（JSON）`, `**Seafile** — same route.` A bare label followed by a
// JSON block introduces the example the responses or request-body section
// renders, so the prose drops it; a labelled sentence stays prose.
const LABEL =
  /^\*\*(Response|响应头|响应|Headers?|Body|请求体|Errors?|错误|Seafile|Nanofile)(?:\s*`[^`]*`)?\*\*/;
const LABEL_ANYWHERE =
  /\*\*(Response|响应头|响应|Headers?|Body|请求体|Errors?|错误|Seafile|Nanofile)(?:\s*`[^`]*`)?\*\*/;
const BODY_METHODS = new Set(['POST', 'PUT', 'PATCH']);

function kindOf(word) {
  if (word === 'Response' || word === '响应') return 'response';
  if (word === 'Body' || word === '请求体') return 'body';
  return 'other';
}

/** The kind of a label at the start of a line (`response`, `body` or `other`). */
function labelKind(line) {
  const match = LABEL.exec(line.trim());
  return match ? kindOf(match[1]) : null;
}

/**
 * The kind of the first structural label anywhere in the line. Chinese prose
 * often embeds the label in a sentence (`立即吊销。**响应 \`200\`** —— ...`), so
 * example scanning cannot require the label to start the line.
 */
function labelKindAnywhere(line) {
  const match = LABEL_ANYWHERE.exec(line);
  return match ? kindOf(match[1]) : null;
}

/** The fence's language tag, lowercased (`json`, `yaml`, ... or `''`). */
function fenceLanguage(line) {
  return line
    .trim()
    .replace(/^(?:```|~~~)/, '')
    .trim()
    .toLowerCase();
}

/** Strip the catch-all spelling and the trailing slash used for identity. */
export function normalizePath(path) {
  const withoutCatchAll = path.replace(/\{\*([^}]*)\}/g, '{$1}');
  const trimmed = withoutCatchAll.replace(/\/+$/, '');
  return trimmed === '' ? '/' : trimmed;
}

function pathShape(path) {
  const segments = normalizePath(path)
    .split('/')
    .filter((segment) => segment.length > 0);
  return segments
    .map((segment) => (segment.startsWith('{') && segment.endsWith('}') ? '*' : segment.toLowerCase()))
    .join('/');
}

/** `(method, path)` identity: literal segments compared case-insensitively, parameters wildcarded. */
export function shapeKey(method, path) {
  return `${method.toUpperCase()} /${pathShape(path)}`;
}

function configEntry(key) {
  return shapeKey(key.slice(0, key.indexOf(' ')), key.slice(key.indexOf(' ') + 1));
}

function matchesOneOf(entries, method, path) {
  const key = shapeKey(method, path);
  return entries.some((entry) => configEntry(entry) === key);
}

/** The OpenAPI path template: braces kept, catch-all `*` dropped. */
function specPath(rawPath) {
  return rawPath.replace(/\{\*([^}]*)\}/g, '{$1}');
}

function isClassifiedPath(path) {
  if (API_PREFIXES.some((prefix) => path.startsWith(prefix))) return true;
  const shape = pathShape(path);
  return EXTRA_PATHS.some((extra) => pathShape(extra) === shape);
}

function parseQuery(query) {
  if (!query) return [];
  const params = [];
  for (const part of query.split('&')) {
    if (!part) continue;
    const equals = part.indexOf('=');
    const name = (equals === -1 ? part : part.slice(0, equals)).trim();
    if (!name) continue;
    const rawValue = equals === -1 ? '' : part.slice(equals + 1);
    const angle = /^<([^>]*)>$/.exec(rawValue);
    const values = angle
      ? angle[1]
          .split('|')
          .map((value) => value.trim())
          .filter(Boolean)
      : [];
    params.push({ name, values });
  }
  return params;
}

/** A standalone `` `METHOD /path?query` `` line, or `null`. */
function parseMarker(line) {
  const match = MARKER.exec(line.trim());
  if (!match) return null;
  const [rawPath, query] = match[2].split('?');
  if (!isClassifiedPath(rawPath)) return null;
  return { method: match[1], path: specPath(rawPath), query: parseQuery(query) };
}

/** Collapse inline markdown into one line of plain-ish text for a summary. */
function cleanInline(text) {
  return text
    .replace(/\[([^\]]+)\]\(\/[^/][^)]*\)/g, '$1')
    .replace(/\{#[^}]*\}/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

/**
 * The prose of one source section, with the endpoint marker, the structural
 * labels of example blocks and the examples themselves removed. What survives
 * is what a reader needs on the operation page: the explanation, tables of
 * fields and query values, and the Seafile note. Both locales are handled the
 * same way, so the English and Chinese pages show the same material even
 * though only the prose differs.
 */
function describeSection(body) {
  const out = [];
  let fence = null;
  let pending = null;
  for (const line of body) {
    if (fence) {
      if (FENCE.test(line)) {
        if (!fence.drop) out.push(line);
        fence = null;
      } else if (!fence.drop) {
        out.push(line);
      }
      continue;
    }
    if (FENCE.test(line)) {
      // A JSON block right after a bare Response/Body label is the example the
      // responses or request-body section already renders; any other block is
      // part of the explanation and stays.
      const drop = pending !== null && ['', 'json'].includes(fenceLanguage(line));
      fence = { drop };
      if (!drop) out.push(line);
      pending = null;
      continue;
    }
    const trimmed = line.trim();
    if (GENERIC_MARKER.test(trimmed)) {
      pending = null;
      continue;
    }
    const label = LABEL.exec(trimmed);
    if (label) {
      const rest = trimmed
        .slice(label[0].length)
        .replace(/^\s*[—–-][—–-]?\s*/, '')
        .trim();
      // A label whose only remainder is the media type (`**Body** (JSON)`) is
      // structural, like a bare label: the request-body section renders it.
      if (rest && !/^[(（][^)）]*[)）][。.]?$/.test(rest)) out.push(line);
      // A labelled sentence keeps its prose, but a JSON block right after it is
      // still the example the responses or request-body section renders.
      const kind = labelKind(line);
      pending = kind === 'response' || kind === 'body' ? kind : null;
      continue;
    }
    if (trimmed) pending = null;
    out.push(line);
  }
  return out
    .join('\n')
    .replace(/[ \t]+$/gm, '')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}

/** A standalone `<...>` hint is a type, not an enumeration, unless it lists choices. */
function querySchema(values) {
  return values.length > 1 ? { type: 'string', enum: values } : { type: 'string' };
}

/** The JSON values a line spells in code spans, status codes and placeholders excluded. */
function inlineJsonValues(line) {
  const values = [];
  for (const match of line.matchAll(/`([^`\n]+)`/g)) {
    const raw = match[1].trim();
    const shaped =
      /^[[{]/.test(raw) || /^".*"$/.test(raw) || ['true', 'false', 'null'].includes(raw);
    if (!shaped) continue;
    try {
      values.push(JSON.parse(raw));
    } catch {
      // A placeholder such as `{"tags": [<tag>]}` is not JSON; skip it.
    }
  }
  return values;
}

/**
 * The JSON example for one operation: the first JSON value under a structural
 * label of `kind` (`response` or `body`) in `body[start..end)`. The value may be
 * inline on the label line, or in the fenced JSON block after it; a line that
 * starts with a JSON code span also counts. Scanning never steals a value from
 * ordinary prose or a table row (a cell such as `Default \`false\`` is not an
 * example), and stops at the next structural label.
 */
function labeledExample(body, start, end, kind) {
  for (let index = start; index < end; index += 1) {
    const line = body[index];
    if (labelKindAnywhere(line) !== kind) continue;
    const inline = inlineJsonValues(line);
    if (inline.length > 0) return inline[0];
    let next = index + 1;
    while (next < end && body[next].trim() === '') next += 1;
    if (next >= end) return undefined;
    const candidate = body[next];
    if (labelKindAnywhere(candidate) !== null) return undefined;
    if (!FENCE.test(candidate)) {
      // A standalone JSON value on its own line, e.g. `` `{"success": true}` ``.
      if (!/^`[[{"]/.test(candidate.trim()) && !/^`(?:true|false|null)`/.test(candidate.trim())) {
        return undefined;
      }
      const values = inlineJsonValues(candidate);
      return values.length > 0 ? values[0] : undefined;
    }
    const language = fenceLanguage(candidate);
    if (!['', 'json'].includes(language)) return undefined;
    const lines = [];
    for (let inner = next + 1; inner < end; inner += 1) {
      if (!FENCE.test(body[inner])) {
        lines.push(body[inner]);
        continue;
      }
      try {
        return JSON.parse(lines.join('\n'));
      } catch {
        return undefined;
      }
    }
    return undefined;
  }
  return undefined;
}

/** The first `**Response \`NNN\`**` / `**响应 \`NNN\`**` line after the marker. */
function successStatus(body, markerIndex) {
  for (let index = markerIndex + 1; index < body.length; index += 1) {
    const line = body[index];
    if (GENERIC_MARKER.test(line.trim())) break;
    const match = /\*\*(?:Response|响应)\s*`(\d{3})`\*\*/.exec(line);
    if (match) return match[1];
  }
  return '200';
}

const BODY_MENTIONS = [
  { type: 'multipart/form-data', pattern: /multipart\/form-data|multipart body/i },
  {
    type: 'application/x-www-form-urlencoded',
    pattern:
      /URL[- ]?encoded|urlencoded|x-www-form-urlencoded|form body|form-encoded|\bform\b|URL ?编码|表单/i,
  },
  { type: 'application/json', pattern: /\bJSON\b|\bjson\b/i },
];

/**
 * The media type a `**Body** (JSON)` / `**请求体**（JSON）` label names, or
 * `null` when the label does not name one. The first mention on the label line
 * wins, matching the prose convention: "default URL-encoded form; JSON and
 * multipart are also accepted" is a form body. An explicit label wins over the
 * section-wide heuristic.
 */
function labeledContentType(body, start, end) {
  for (let index = start; index < end; index += 1) {
    const line = body[index];
    if (labelKindAnywhere(line) !== 'body') continue;
    let best = null;
    for (const mention of BODY_MENTIONS) {
      const match = mention.pattern.exec(line);
      if (!match) continue;
      if (best === null || match.index < best.index) best = { type: mention.type, index: match.index };
    }
    return best ? best.type : null;
  }
  return null;
}


/**
 * The body's primary content type, decided by the earliest mention in the
 * section: a section that says "JSON, URL-encoded forms or multipart, chosen by
 * Content-Type" is JSON-first, while one that opens with "multipart/form-data
 * with a file field" is a multipart upload. The playground sends the primary
 * type; the prose lists the alternatives.
 */
function requestContentTypes(method, sectionText, body, start, end) {
  if (!BODY_METHODS.has(method)) return [];
  const labeled = labeledContentType(body, start, end);
  if (labeled) return [labeled];
  let best = null;
  for (const mention of BODY_MENTIONS) {
    const match = mention.pattern.exec(sectionText);
    if (!match) continue;
    if (best === null || match.index < best.index) best = { type: mention.type, index: match.index };
  }
  return [best ? best.type : 'application/json'];
}

function sectionsOf(text) {
  const sections = [];
  let current = { title: '', anchor: '', body: [] };
  let fenced = false;
  for (const line of text.split(/\r?\n/)) {
    if (FENCE.test(line)) {
      fenced = !fenced;
      current.body.push(line);
      continue;
    }
    if (!fenced) {
      const heading = HEADING.exec(line);
      if (heading) {
        sections.push(current);
        const rawTitle = heading[2].trim();
        const anchor = /\{#([^}]+)\}\s*$/.exec(rawTitle);
        current = {
          title: (anchor ? rawTitle.slice(0, anchor.index) : rawTitle).trim(),
          anchor: anchor ? anchor[1] : '',
          body: [],
        };
        continue;
      }
    }
    current.body.push(line);
  }
  sections.push(current);
  return sections;
}

function operationsInPage(text, pageKey) {
  const operations = [];
  for (const section of sectionsOf(text)) {
    if (!section.title) continue;
    const markers = [];
    let fenced = false;
    for (let index = 0; index < section.body.length; index += 1) {
      if (FENCE.test(section.body[index])) {
        fenced = !fenced;
        continue;
      }
      if (fenced) continue;
      const marker = parseMarker(section.body[index]);
      if (marker) markers.push({ ...marker, index });
    }
    if (markers.length === 0) continue;

    const title = cleanInline(section.title);
    const sectionText = section.body.join('\n');
    const description = describeSection(section.body);
    for (let position = 0; position < markers.length; position += 1) {
      const marker = markers[position];
      const end = position + 1 < markers.length ? markers[position + 1].index : section.body.length;
      const example = labeledExample(section.body, marker.index + 1, end, 'response');
      const requestExample = labeledExample(section.body, marker.index + 1, end, 'body');
      operations.push({
        method: marker.method,
        path: marker.path,
        query: marker.query,
        title,
        anchor: section.anchor,
        description,
        contentTypes: requestContentTypes(marker.method, sectionText, section.body, marker.index, end),
        successStatus: successStatus(section.body, marker.index),
        example,
        requestExample,
        has400: /`400`/.test(sectionText),
        has404: /`404`/.test(sectionText),
      });
    }
  }
  return operations;
}

/**
 * Parse every source page under `pagesDir` into operations, one per
 * `(method, normalized path)` pair. Duplicate spellings (the trailing-slash
 * variants of `/api/v2.1/search-file/`) keep the first occurrence.
 */
export function readOperations(pagesDir) {
  const operations = new Map();
  for (const file of readdirSync(pagesDir).sort()) {
    if (!file.endsWith('.md')) continue;
    const pageKey = file.slice(0, -3);
    if (!TAGS[pageKey]) continue;
    const text = readFileSync(join(pagesDir, file), 'utf8');
    for (const operation of operationsInPage(text, pageKey)) {
      const key = shapeKey(operation.method, operation.path);
      if (operations.has(key)) continue;
      operations.set(key, { ...operation, pageKey });
    }
  }
  return [...operations.values()];
}

function accessOf(method, path) {
  if (matchesOneOf(PUBLIC_OPERATIONS, method, path)) return 'public';
  if (matchesOneOf(SESSION_ONLY_OPERATIONS, method, path)) return 'session-only';
  return 'capability';
}

function isBinary(method, path) {
  return matchesOneOf(BINARY_OPERATIONS, method, path);
}

function summaryOf(operation, locale) {
  const override = summaries[shapeKey(operation.method, operation.path)];
  return override ? override[locale] : operation.title;
}

function operationIdOf(operation) {
  return `${operation.method} ${operation.path}`
    .toLowerCase()
    .replace(/[{}*]/g, '')
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '');
}

function securityOf(access) {
  if (access === 'public') return [];
  if (access === 'session-only') return [{ sessionCookie: [] }];
  return [{ bearerAuth: [] }];
}

function pathParameters(path, labels) {
  return [...path.matchAll(/\{([^}]+)\}/g)].map((match) => ({
    name: match[1],
    in: 'path',
    required: true,
    description: labels.pathParameter,
    schema: { type: 'string' },
  }));
}

function queryParameters(query, labels) {
  return query.map((param) => ({
    name: param.name,
    in: 'query',
    required: false,
    description: param.values.length > 1 ? labels.oneOf(param.values) : labels.queryParameter,
    schema: querySchema(param.values),
  }));
}

/**
 * A JSON schema that describes one captured request or response example. The
 * examples are the only typed shape the source prose carries, so the schema is
 * derived from them: object and array structure, scalar types, and the example
 * itself on every node. The viewer renders this as the operation's Schema tab
 * and regenerates the JSON sample from it, which replaces the "any object"
 * schema and the fake `additionalProperties` row it used to render.
 */
function schemaFromExample(value) {
  if (value === null) return { type: 'null' };
  if (Array.isArray(value)) {
    return { type: 'array', items: mergeItemSchemas(value.map(schemaFromExample)), example: value };
  }
  if (typeof value === 'object') {
    const properties = {};
    for (const [key, item] of Object.entries(value)) properties[key] = schemaFromExample(item);
    return { type: 'object', properties, example: value };
  }
  if (typeof value === 'number') {
    return { type: Number.isInteger(value) ? 'integer' : 'number', example: value };
  }
  if (typeof value === 'boolean') return { type: 'boolean', example: value };
  return { type: 'string', example: value };
}

/**
 * The item schema shared by every element of one array example. Objects merge
 * their keys (first occurrence wins), scalars keep the first element, and a
 * heterogeneous array falls back to `anyOf`.
 */
function mergeItemSchemas(schemas) {
  if (schemas.length === 0) return {};
  const types = new Set(schemas.map((schema) => schema.type));
  if (types.size > 1) return { anyOf: schemas };
  const [first] = schemas;
  if (first.type !== 'object') return first;
  const properties = {};
  for (const schema of schemas) {
    for (const [key, property] of Object.entries(schema.properties)) {
      if (!(key in properties)) properties[key] = property;
    }
  }
  return { type: 'object', properties };
}

function errorResponse(description) {
  // The error bodies are Seafile's, and their keys differ per failure; the
  // description says what the codes mean, so the document claims only that the
  // body is JSON.
  return {
    description,
    content: { 'application/json': {} },
  };
}

function buildRequestBody(operation, labels) {
  if (operation.contentTypes.length === 0) return undefined;
  const content = {};
  for (const type of operation.contentTypes) {
    if (operation.requestExample !== undefined) {
      content[type] = {
        schema: schemaFromExample(operation.requestExample),
        example: operation.requestExample,
      };
    } else if (type === 'multipart/form-data') {
      content[type] = {
        schema: {
          type: 'object',
          properties: { file: { type: 'string', format: 'binary' } },
        },
      };
    } else {
      content[type] = { schema: { type: 'object' } };
    }
  }
  return { required: false, description: labels.requestBody, content };
}

function buildResponses(operation, labels, binary, emptyResponse) {
  const success = { description: binary ? labels.binary : labels.success };
  if (binary) {
    // The response is bytes, not JSON: name the content type but claim no
    // schema, so the page shows the byte-stream description only.
    success.content = { 'application/octet-stream': {} };
  } else if (!emptyResponse) {
    const media = {};
    if (operation.example !== undefined) {
      media.schema = schemaFromExample(operation.example);
      media.example = operation.example;
    }
    success.content = { 'application/json': media };
  }
  const responses = { [operation.successStatus]: success };
  if (operation.access !== 'public') {
    responses['401'] = errorResponse(labels.authRequired);
  }
  responses['403'] = errorResponse(labels.permissionDenied);
  if (operation.has400) responses['400'] = errorResponse(labels.badRequest);
  if (operation.has404) responses['404'] = errorResponse(labels.notFound);
  return responses;
}

/**
 * Rewrites a link written in a source page into the URL the published site
 * serves. Prose moved out of the reference pages must not keep pointing at
 * pages that no longer exist: an operation anchor becomes the operation page, a
 * surviving page keeps its own URL, and a removed topic falls back to the
 * interactive reference. An anchor nothing answers is an authoring error, so it
 * fails the build instead of shipping a dead link.
 */
function createLinkRewriter(locale, operationIds) {
  const siteBase = readSiteBase();
  const localePrefix = locale === 'zh' ? 'zh/' : '';
  const pagesDir = join(repoRoot, 'docs', locale === 'zh' ? 'zh' : '', 'reference', 'api');
  const anchorCache = new Map();

  function anchorSet(page) {
    if (anchorCache.has(page)) return anchorCache.get(page);
    const file = join(pagesDir, page === '' ? 'index.md' : `${page}.md`);
    const anchors = existsSync(file)
      ? parseAnchors(splitFrontmatter(readFileSync(file, 'utf8')).body)
      : null;
    anchorCache.set(page, anchors);
    return anchors;
  }

  function pageUrl(page) {
    return `${siteBase}${localePrefix}reference/api/${page}`;
  }

  function operationUrl(operationId) {
    return `${siteBase}${localePrefix}reference/api/operations/${operationId}`;
  }

  /** Resolve one `/reference/api[/<page>][#anchor]` target. */
  function resolveReference(page, anchor, from) {
    const where = from ? `linked from ${from}.md` : 'generated';
    if (anchor) {
      if (operationIds.has(anchor)) return operationUrl(anchor);
      const alias = ANCHOR_ALIASES[anchor];
      if (alias) {
        if (alias.operation) return operationUrl(alias.operation);
        const anchors = anchorSet(alias.page);
        if (anchors?.has(anchor)) return `${pageUrl(alias.page)}#${anchor}`;
        throw new Error(`openapi: anchor "${anchor}" (${where}) is aliased to a page that lost it`);
      }
      if (PUBLISHED_PAGES.has(page)) {
        const anchors = anchorSet(page);
        if (anchors?.has(anchor)) return `${pageUrl(page)}#${anchor}`;
        throw new Error(
          `openapi: /reference/api/${page}#${anchor} (${where}) names no anchor on the published page`,
        );
      }
      throw new Error(
        `openapi: /reference/api/${page}#${anchor} (${where}) points at a removed page; ` +
          'add an ANCHOR_ALIASES entry or fix the source',
      );
    }
    if (PUBLISHED_PAGES.has(page)) return pageUrl(page);
    const alias = PAGE_ALIASES[page];
    if (alias) return pageUrl(alias);
    // A bare link to a removed topic: the interactive reference covers it.
    return pageUrl('interactive');
  }

  function rewriteTarget(raw, from) {
    const target = raw.trim();
    if (!target) return raw;
    if (/^(?:[a-z][a-z0-9+.-]*:|\/\/)/i.test(target)) return raw;
    if (target.startsWith('#')) {
      return resolveReference(from, decodeURIComponent(target.slice(1)), from);
    }
    if (!target.startsWith('/')) return raw;
    const hashAt = target.indexOf('#');
    const pathPart = hashAt === -1 ? target : target.slice(0, hashAt);
    const hash = hashAt === -1 ? '' : decodeURIComponent(target.slice(hashAt + 1));

    let path = pathPart;
    if (path.startsWith('/zh/')) path = path.slice(4);
    else path = path.replace(/^\//, '');

    if (path === 'reference/api' || path === 'reference/api/') {
      return resolveReference('', hash, from);
    }
    const reference = /^reference\/api\/([a-z0-9-]+)\/?$/.exec(path);
    if (reference) return resolveReference(reference[1], hash, from);
    if (path.startsWith('reference/api/')) {
      throw new Error(
        `openapi: unsupported reference link /${path}${hash ? `#${hash}` : ''}` +
          `${from ? ` (linked from ${from}.md)` : ''}`,
      );
    }
    // Every other site-internal link keeps its locale and gains the site base.
    return `${siteBase}${localePrefix}${path}${hash ? `#${hash}` : ''}`;
  }

  return function rewriteLinks(text, from) {
    return text.replace(/\]\(([^)\s]+)\)/g, (_match, target) => `](${rewriteTarget(target, from)})`);
  };
}

function buildOperation(operation, locale, rewriteLinks) {
  const labels = L10N[locale];
  const access = accessOf(operation.method, operation.path);
  const binary = isBinary(operation.method, operation.path);
  const bodyless = matchesOneOf(BODYLESS_OPERATIONS, operation.method, operation.path);
  const emptyResponse = matchesOneOf(EMPTY_RESPONSE_OPERATIONS, operation.method, operation.path);
  const requestBody = bodyless ? undefined : buildRequestBody(operation, labels);
  const multipart = !bodyless && operation.contentTypes.includes('multipart/form-data');
  const result = {
    summary: summaryOf(operation, locale),
    description: rewriteLinks(operation.description, operation.pageKey),
    operationId: operationIdOf(operation),
    tags: [TAGS[operation.pageKey][locale].name],
    parameters: [
      ...pathParameters(operation.path, labels),
      ...queryParameters(operation.query, labels),
    ],
  };
  if (requestBody) result.requestBody = requestBody;
  result.responses = buildResponses({ ...operation, access }, labels, binary, emptyResponse);
  result.security = securityOf(access);
  result['x-nanofile-access'] = access;
  result['x-nanofile-try-it'] = !(access === 'session-only' || binary || multipart);
  return result;
}

function securitySchemes(locale) {
  return {
    bearerAuth: {
      type: 'http',
      scheme: 'bearer',
      description:
        locale === 'zh'
          ? '账户令牌或 API 密钥，写成 `Authorization: Bearer <token>`（服务端也接受 `Token` 前缀）。'
          : 'An account token or API key, sent as `Authorization: Bearer <token>` (the legacy `Token` prefix is accepted too).',
    },
    sessionCookie: {
      type: 'apiKey',
      in: 'cookie',
      name: 'seahub-session',
      description:
        locale === 'zh'
          ? '浏览器会话 Cookie。改变状态的请求还必须在 `X-CSRFToken` 头里带上 `sfcsrftoken` 的值；Playground 不使用这种凭据。'
          : 'The browser session cookie. State-changing requests must also send the `sfcsrftoken` value in `X-CSRFToken`; the playground does not use this credential.',
    },
  };
}

/** Assemble the OpenAPI 3.1 document for one locale. */
export function buildSpec(operations, locale, version) {
  const operationIds = new Set(operations.map(operationIdOf));
  const rewriteLinks = createLinkRewriter(locale, operationIds);
  const paths = {};
  const sorted = [...operations].sort(
    (a, b) =>
      a.path.localeCompare(b.path) ||
      METHOD_ORDER.get(a.method) - METHOD_ORDER.get(b.method),
  );
  for (const operation of sorted) {
    paths[operation.path] ??= {};
    paths[operation.path][operation.method.toLowerCase()] = buildOperation(
      operation,
      locale,
      rewriteLinks,
    );
  }
  const tags = Object.entries(TAGS).map(([pageKey, entry]) => ({
    ...entry[locale],
    description: rewriteLinks(entry[locale].description, pageKey),
  }));
  return {
    openapi: '3.1.0',
    info: {
      title: INFO[locale].title,
      version,
      description: INFO[locale].description,
    },
    servers: SERVERS[locale],
    tags,
    components: { securitySchemes: securitySchemes(locale) },
    paths,
  };
}

/** Every `(method, path template)` in a spec, normalized for comparison. */
export function operationsOf(spec) {
  const out = [];
  for (const [path, item] of Object.entries(spec.paths ?? {})) {
    for (const method of METHODS) {
      if (item[method.toLowerCase()]) out.push({ method, path, operation: item[method.toLowerCase()] });
    }
  }
  return out;
}
