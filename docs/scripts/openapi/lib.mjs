// Builds the OpenAPI document from the hand-written API reference pages.
//
// The reference pages are the prose source of truth; this module turns their
// section headings and endpoint markers into operations. `generate.mjs` writes
// the result, `check.mjs` re-runs it in memory and compares against the
// committed files, and `server/tests/openapi_spec_test.rs` pins the operation
// set to `capability::route_inventory()`.
//
// Dependency-free on purpose: `npm run check` runs before `npm ci`.

import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';

import {
  API_PREFIXES,
  BINARY_OPERATIONS,
  EXTRA_PATHS,
  INFO,
  L10N,
  PAGE_TAGS,
  PUBLIC_OPERATIONS,
  SERVERS,
  SESSION_ONLY_OPERATIONS,
  readSiteBase,
} from './config.mjs';
import { summaries } from './overlay.mjs';

const METHODS = ['GET', 'POST', 'PUT', 'DELETE', 'PATCH'];
const METHOD_ORDER = new Map(METHODS.map((method, index) => [method, index]));
const FENCE = /^\s*(```|~~~)/;
const HEADING = /^(#{2,3})\s+(.*)$/;
const MARKER = /^`(GET|POST|PUT|DELETE|PATCH) (\/[^`]*)`$/;
const GENERIC_MARKER = /^`(GET|POST|PUT|DELETE|PATCH) \//;
const LABEL = /^\*\*(Body|Response|Errors?|Seafile|Nanofile)\b/;
const BODY_METHODS = new Set(['POST', 'PUT', 'PATCH']);

const MAX_DESCRIPTION = 600;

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

/** Collapse inline markdown into one line of plain-ish text for an OpenAPI description. */
function cleanInline(text) {
  return text
    .replace(/\[([^\]]+)\]\(\/[^/][^)]*\)/g, '$1')
    .replace(/\{#[^}]*\}/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

function clamp(text) {
  if (text.length <= MAX_DESCRIPTION) return text;
  const cut = text.slice(0, MAX_DESCRIPTION);
  const lastSpace = cut.lastIndexOf(' ');
  return `${cut.slice(0, lastSpace > MAX_DESCRIPTION / 3 ? lastSpace : MAX_DESCRIPTION)}…`;
}

/** The first paragraph after `start`, stopping at headings, markers, tables and quotes. */
function collectParagraph(body, start) {
  let index = start;
  while (index < body.length && body[index].trim() === '') index += 1;
  const lines = [];
  let fenced = false;
  for (; index < body.length; index += 1) {
    const line = body[index];
    const trimmed = line.trim();
    if (FENCE.test(line)) break;
    if (trimmed === '') break;
    if (HEADING.test(line)) break;
    if (GENERIC_MARKER.test(trimmed)) break;
    if (trimmed.startsWith('|') || trimmed.startsWith('>')) break;
    if (/^[-*]\s/.test(trimmed)) break;
    if (/^\*\*Response/.test(trimmed)) break;
    lines.push(trimmed);
  }
  return lines.join(' ');
}

/** The paragraph immediately before `index`; used when a marker has no text after it. */
function paragraphBefore(body, index) {
  let cursor = index - 1;
  while (cursor >= 0 && body[cursor].trim() === '') cursor -= 1;
  if (cursor < 0) return '';
  const lines = [];
  for (; cursor >= 0; cursor -= 1) {
    const line = body[cursor];
    const trimmed = line.trim();
    if (trimmed === '') break;
    if (FENCE.test(line) || HEADING.test(line) || GENERIC_MARKER.test(trimmed)) break;
    if (trimmed.startsWith('|') || trimmed.startsWith('>')) break;
    lines.unshift(trimmed);
  }
  return lines.join(' ');
}

/**
 * The first prose paragraph anywhere in the section, skipping labels
 * (`**Body**`, `**Response**`, …), code blocks, tables and endpoint markers.
 * Sections that open with a response block still get a usable description from
 * the paragraph after it.
 */
function firstProseParagraph(body) {
  let index = 0;
  let fenced = false;
  while (index < body.length) {
    const line = body[index];
    const trimmed = line.trim();
    if (FENCE.test(line)) {
      fenced = !fenced;
      index += 1;
      continue;
    }
    if (fenced) {
      index += 1;
      continue;
    }
    if (
      trimmed === '' ||
      HEADING.test(line) ||
      GENERIC_MARKER.test(trimmed) ||
      trimmed.startsWith('|') ||
      trimmed.startsWith('>') ||
      LABEL.test(trimmed)
    ) {
      index += 1;
      continue;
    }
    const paragraph = collectParagraph(body, index);
    if (paragraph && !LABEL.test(paragraph)) return paragraph;
    index += 1;
  }
  return '';
}

const BODY_MENTIONS = [
  { type: 'multipart/form-data', pattern: /multipart\/form-data|multipart body/i },
  {
    type: 'application/x-www-form-urlencoded',
    pattern: /URL[- ]?encoded|urlencoded|x-www-form-urlencoded|form body|form-encoded|\ba form\b/i,
  },
  { type: 'application/json', pattern: /\bJSON\b|\bjson\b/ },
];

/**
 * The body's primary content type, decided by the earliest mention in the
 * section: a section that says "JSON, URL-encoded forms or multipart, chosen by
 * Content-Type" is JSON-first, while one that opens with "multipart/form-data
 * with a file field" is a multipart upload. The playground sends the primary
 * type; the prose lists the alternatives.
 */
function requestContentTypes(method, sectionText) {
  if (!BODY_METHODS.has(method)) return [];
  let best = null;
  for (const mention of BODY_MENTIONS) {
    const match = mention.pattern.exec(sectionText);
    if (!match) continue;
    if (best === null || match.index < best.index) best = { type: mention.type, index: match.index };
  }
  return [best ? best.type : 'application/json'];
}

/** The first `**Response \`NNN\`**` line after the marker. */
function successStatus(body, markerIndex) {
  for (let index = markerIndex + 1; index < body.length; index += 1) {
    const line = body[index];
    if (GENERIC_MARKER.test(line.trim())) break;
    const match = /\*\*Response `(\d{3})`\*\*/.exec(line);
    if (match) return match[1];
  }
  return '200';
}

/** A marker's `<...>` hint is a type, not an enumeration, unless it lists choices. */
function querySchema(values) {
  return values.length > 1 ? { type: 'string', enum: values } : { type: 'string' };
}

/** Remove structural labels from a paragraph, leaving the prose behind them. */
function unwrapLabels(text) {
  if (!text) return '';
  const withoutLabel = text
    .replace(/^\*\*(Body|Response|Errors?|Seafile|Nanofile)(\s*`[^`]*`)?\*\*\s*(\([^)]*\))?\s*[—–-]?\s*/i, '')
    .trim();
  return withoutLabel.replace(/^`[^`]*`\.\s*/, '').trim();
}

/** The first `json` block after a `**Response` line, when it parses as JSON. */
function responseExample(body, markerIndex) {
  let sawResponse = false;
  let fenced = false;
  let language = '';
  let lines = [];
  for (let index = markerIndex + 1; index < body.length; index += 1) {
    const line = body[index];
    if (FENCE.test(line)) {
      if (!fenced) {
        fenced = true;
        language = line.trim().replace(/^```/, '').trim();
        lines = [];
      } else {
        fenced = false;
        if (sawResponse && /^json/i.test(language)) {
          try {
            return JSON.parse(lines.join('\n'));
          } catch {
            // Not a JSON payload (a placeholder or a fragment); keep looking.
          }
        }
      }
      continue;
    }
    if (fenced) {
      lines.push(line);
      continue;
    }
    if (/Response/.test(line)) sawResponse = true;
    if (GENERIC_MARKER.test(line.trim())) break;
  }
  return undefined;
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

function looksLikeFragment(text) {
  // Sentence fragments start mid-word or after a label: lowercase, a closing
  // bracket, a code span, or punctuation left behind by the previous block.
  return !text || /^[a-z()[\]{}`*_>]/.test(text) || /^[-\u2013\u2014]/.test(text);
}

function operationsInPage(text) {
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
    const sectionProse = cleanInline(unwrapLabels(firstProseParagraph(section.body)));
    for (const marker of markers) {
      const after = cleanInline(unwrapLabels(collectParagraph(section.body, marker.index + 1)));
      const before = after ? '' : cleanInline(unwrapLabels(paragraphBefore(section.body, marker.index)));
      const description =
        [after, before, sectionProse].find((candidate) => !looksLikeFragment(candidate)) ?? '';
      operations.push({
        method: marker.method,
        path: marker.path,
        query: marker.query,
        title,
        anchor: section.anchor,
        description: clamp(description),
        contentTypes: requestContentTypes(marker.method, sectionText),
        successStatus: successStatus(section.body, marker.index),
        example: responseExample(section.body, marker.index),
        has400: /`400`/.test(sectionText),
        has404: /`404`/.test(sectionText),
      });
    }
  }
  return operations;
}

/**
 * Parse every reference page under `pagesDir` into operations, one per
 * `(method, normalized path)` pair. Duplicate spellings (the trailing-slash
 * variants of `/api/v2.1/search-file/`) keep the first occurrence.
 */
export function readOperations(pagesDir) {
  const operations = new Map();
  for (const file of readdirSync(pagesDir).sort()) {
    if (!file.endsWith('.md')) continue;
    const pageKey = file.slice(0, -3);
    if (!PAGE_TAGS[pageKey]) continue;
    const text = readFileSync(join(pagesDir, file), 'utf8');
    for (const operation of operationsInPage(text)) {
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
    description: labels.queryParameter,
    schema: querySchema(param.values),
  }));
}

function errorResponse(description) {
  return {
    description,
    content: {
      'application/json': { schema: { type: 'object', additionalProperties: true } },
    },
  };
}

function buildRequestBody(operation, labels) {
  if (operation.contentTypes.length === 0) return undefined;
  const content = {};
  for (const type of operation.contentTypes) {
    content[type] =
      type === 'multipart/form-data'
        ? {
            schema: {
              type: 'object',
              additionalProperties: true,
              properties: { file: { type: 'string', format: 'binary' } },
            },
          }
        : { schema: { type: 'object', additionalProperties: true } };
  }
  return { required: false, description: labels.requestBody, content };
}

function buildResponses(operation, labels, binary) {
  const content = binary
    ? {
        'application/octet-stream': { schema: { type: 'string', format: 'binary' } },
      }
    : {
        'application/json': {
          schema: { type: 'object', additionalProperties: true },
          ...(operation.example === undefined ? {} : { example: operation.example }),
        },
      };
  const responses = {
    [operation.successStatus]: {
      description: binary ? labels.binary : labels.success,
      content,
    },
  };
  if (operation.access !== 'public') {
    responses['401'] = errorResponse(labels.authRequired);
  }
  responses['403'] = errorResponse(labels.permissionDenied);
  if (operation.has400) responses['400'] = errorResponse(labels.badRequest);
  if (operation.has404) responses['404'] = errorResponse(labels.notFound);
  return responses;
}

function referenceLink(operation, locale, siteBase) {
  const localePrefix = locale === 'zh' ? 'zh/' : '';
  const anchor = operation.anchor ? `#${operation.anchor}` : '';
  return `${siteBase}${localePrefix}reference/api/${operation.pageKey}${anchor}`;
}

function buildOperation(operation, locale, siteBase) {
  const labels = L10N[locale];
  const access = accessOf(operation.method, operation.path);
  const binary = isBinary(operation.method, operation.path);
  const requestBody = buildRequestBody(operation, labels);
  const multipart = operation.contentTypes.includes('multipart/form-data');
  const description = operation.description || labels.seeReference;
  const result = {
    summary: summaryOf(operation, locale),
    description: `${description}\n\n[${labels.fullReference}](${referenceLink(operation, locale, siteBase)})`,
    operationId: operationIdOf(operation),
    tags: [PAGE_TAGS[operation.pageKey][locale].name],
    parameters: [
      ...pathParameters(operation.path, labels),
      ...queryParameters(operation.query, labels),
    ],
  };
  if (requestBody) result.requestBody = requestBody;
  result.responses = buildResponses({ ...operation, access }, labels, binary);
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
  const siteBase = readSiteBase();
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
      siteBase,
    );
  }
  return {
    openapi: '3.1.0',
    info: {
      title: INFO[locale].title,
      version,
      description: INFO[locale].description,
    },
    servers: SERVERS[locale],
    tags: Object.values(PAGE_TAGS).map((tag) => tag[locale]),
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
