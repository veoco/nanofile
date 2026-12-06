// Builds the OpenAPI document from the authored operation source.
//
// `docs/openapi/<locale>/*.md` is the source of truth for endpoint prose: one
// section per operation, with the marker, its prose, its examples and its
// Seafile note. This module turns those sections into operations.
//
// Operations describe their wire shape with JSON examples: a request body is
// introduced by `**Body** (media type)` and a response by
// `**Response \`NNN\`**`; the example may be inline in the label line or in the
// fenced JSON block below it, and repeating a label adds another example (or
// another body media type). Schemas are derived from those examples — the
// server builds Seafile's dynamic JSON from `serde_json` values, so there is no
// type metadata to generate from. A field table (`| Field | Required | ... |`)
// supplies the required set and field descriptions; a `**Headers**` table
// declares response headers. Backticked status codes anywhere in an operation's
// prose become response entries.
//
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
// Structural labels that start a line. Response/Body/Errors labels introduce
// examples; the generator removes them (and the examples) from the operation
// description, because the operation page renders those sections itself.
// Seafile/Nanofile notes stay in the description: the page has no separate
// section for them.
const RESPONSE_LABEL = /^\*\*(?:Response|响应)\s*`(\d{3})`\*\*/;
const BODY_LABEL = /^\*\*(?:Body|请求体)\*\*/;
const HEADERS_LABEL = /^\*\*(?:Headers|Response headers|响应头)\*\*/;
const ERRORS_LABEL = /^\*\*(?:Errors?|错误)\*\*/;
const ANY_LABEL = new RegExp(
  `${RESPONSE_LABEL.source}|${BODY_LABEL.source}|${ERRORS_LABEL.source}`,
);
// A structural label that is not at the start of a line would lose its prose
// from the description and its example would be parsed from the wrong place;
// `readOperations` rejects the source instead of guessing.
const MIDLINE_LABEL = /\*\*(?:Response|响应)\s*`\d{3}`\*\*|\*\*(?:Body|请求体)\*\*/;
// Seafile and Nanofile notes are prose, not structural labels.
const NOTE_LABEL = /^\*\*(?:Seafile|Nanofile)\*\*/;

const BODY_MENTIONS = [
  { type: 'multipart/form-data', pattern: /multipart\/form-data|multipart body/i },
  {
    type: 'application/x-www-form-urlencoded',
    pattern:
      /URL[- ]?encoded|urlencoded|x-www-form-urlencoded|form body|form-encoded|\bform\b(?![-/])|URL ?编码|表单/i,
  },
  { type: 'application/json', pattern: /\bJSON\b|\bjson\b/i },
];
// Statuses whose response body is defined to be empty.
const NO_CONTENT_STATUS = (code) =>
  /^1\d\d$/.test(code) || code === '204' || code === '304' || code === '416';
const FILE_FIELD = /^(?:file|files|avatar)$/i;

function isStatus(value) {
  const code = Number(value);
  return Number.isInteger(code) && code >= 100 && code <= 599;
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

/** A code span whose content is valid JSON. */
function isJsonSpan(raw) {
  const text = raw.trim();
  const shaped =
    /^[[{]/.test(text) || /^".*"$/.test(text) || ['true', 'false', 'null'].includes(text);
  if (!shaped) return false;
  try {
    JSON.parse(text);
    return true;
  } catch {
    return false;
  }
}

/** The JSON values a line spells in code spans, status codes and placeholders excluded. */
function inlineJsonValues(line) {
  const values = [];
  for (const match of line.matchAll(/`([^`\n]+)`/g)) {
    if (!isJsonSpan(match[1])) continue;
    values.push(JSON.parse(match[1].trim()));
  }
  return values;
}

/**
 * The examples that belong to one label: consecutive fenced JSON blocks (or a
 * standalone JSON code span) directly after the label, skipping blank lines.
 * `consumed` holds the line indices the description must drop.
 */
function collectExamples(lines, start, end) {
  const values = [];
  const consumed = new Set();
  let index = start;
  while (true) {
    while (index < end && lines[index].trim() === '') index += 1;
    if (index >= end) break;
    if (FENCE.test(lines[index])) {
      const language = fenceLanguage(lines[index]);
      if (!['', 'json'].includes(language)) break;
      const body = [];
      let close = -1;
      for (let inner = index + 1; inner < end; inner += 1) {
        if (FENCE.test(lines[inner])) {
          close = inner;
          break;
        }
        body.push(lines[inner]);
      }
      if (close === -1) break;
      let value;
      try {
        value = JSON.parse(body.join('\n'));
      } catch {
        break;
      }
      values.push(value);
      for (let line = index; line <= close; line += 1) consumed.add(line);
      index = close + 1;
      continue;
    }
    const trimmed = lines[index].trim();
    const span = /^`([^`]*)`/.exec(trimmed);
    if (!span || !isJsonSpan(span[1])) break;
    // A span with prose after it is a sentence that quotes an example, not a
    // second example of this label; stop instead of stealing it.
    if (!/^[。.．,，、;；:：\s—–-]*$/.test(trimmed.slice(span[0].length))) break;
    values.push(JSON.parse(span[1].trim()));
    consumed.add(index);
    index += 1;
  }
  return { values, consumed, next: index };
}

/** Media types mentioned in a line, in the order they appear. */
function mentionedMediaTypes(line) {
  const found = [];
  for (const mention of BODY_MENTIONS) {
    const match = mention.pattern.exec(line);
    if (match) found.push({ type: mention.type, index: match.index });
  }
  found.sort((left, right) => left.index - right.index);
  return [...new Set(found.map((entry) => entry.type))];
}

/**
 * The request media types a `**Body**` label declares. An explicit mention on
 * the label line wins (a line that names JSON and form documents both); a label
 * with no mention falls back to the section's first mention, then to JSON.
 */
function bodyTypesForLabel(labelLine, sectionText) {
  const types = mentionedMediaTypes(labelLine);
  if (types.length > 0) return types;
  const section = mentionedMediaTypes(sectionText);
  return [section[0] ?? 'application/json'];
}

/** Split a Markdown table row on unescaped pipes. */
function splitTableRow(line) {
  const text = line.trim().replace(/^\|/, '').replace(/\|$/, '');
  return text.split(/(?<!\\)\|/).map((cell) => cell.trim().replace(/\\\|/g, '|'));
}

function isTableSeparator(line) {
  return /^\|(?:\s*:?-{3,}:?\s*\|)+$/.test(line.trim());
}

/** A Markdown table starting at `start`, or `null`. */
function parseTableAt(lines, start, end) {
  if (start + 1 >= end || !isTableSeparator(lines[start + 1])) return null;
  const header = splitTableRow(lines[start]);
  const rows = [];
  let index = start + 2;
  for (; index < end; index += 1) {
    if (!/^\|/.test(lines[index].trim())) break;
    rows.push(splitTableRow(lines[index]));
  }
  return { header, rows, next: index };
}

function plainCell(cell) {
  return cell.replace(/`/g, '').replace(/\*/g, '').trim();
}

/**
 * Field and query tables in one operation segment. Body tables supply the
 * request schema's required set and property descriptions; query tables supply
 * the parameter descriptions. Tables whose first column is neither `Field` nor
 * `Query` (operation tables, response tables) are ignored.
 */
function fieldSpecsFromTables(lines, start, end) {
  const body = new Map();
  const query = new Map();
  let fenced = false;
  for (let index = start; index < end; index += 1) {
    if (FENCE.test(lines[index])) {
      fenced = !fenced;
      continue;
    }
    if (fenced || !/^\|/.test(lines[index].trim()) || index + 1 >= end) continue;
    if (!isTableSeparator(lines[index + 1])) continue;
    const table = parseTableAt(lines, index, end);
    if (!table) continue;
    const header = table.header.map(plainCell);
    const first = header[0] ?? '';
    const kind = /^(?:field|字段)/i.test(first)
      ? body
      : /^(?:query|查询)/i.test(first)
        ? query
        : null;
    if (!kind) continue;
    const requiredColumn = header.findIndex((cell) => /required|必填|是否必填/i.test(cell));
    const meaningColumn = header.findIndex((cell) => /meaning|含义|说明|描述/i.test(cell));
    for (const row of table.rows) {
      const names = [...row[0].matchAll(/`([^`]+)`/g)].map((match) => match[1].trim());
      if (names.length === 0) continue;
      const requiredCell = requiredColumn >= 0 ? (row[requiredColumn] ?? '').trim() : '';
      const required = /^(?:yes|是|必填|required|true|需要)$/i.test(requiredCell);
      const meaning = meaningColumn >= 0 ? (row[meaningColumn] ?? '').trim() : '';
      for (const name of names) {
        const previous = kind.get(name) ?? {};
        kind.set(name, {
          required: previous.required === true || required,
          description: meaning || previous.description,
        });
      }
    }
    index = table.next - 1;
  }
  return { body, query };
}

/**
 * The prose left when a structural label is removed from a description. A line
 * that was only a label and one example disappears; a line that continues with
 * an explanation keeps the explanation (and the inline example it quotes).
 */
function labelProse(line) {
  const trimmed = line.trim();
  const match = ANY_LABEL.exec(trimmed);
  if (!match) return trimmed;
  let rest = trimmed.slice(match[0].length);
  // `**Body** (JSON)` names the media type, not prose.
  rest = rest.replace(/^\s*[（(][^）)]*[）)]/, '');
  rest = rest.replace(/^\s*[—–-]+/, '').trimStart();
  if (!rest) return '';
  const span = /^`([^`]*)`/.exec(rest);
  if (span && isJsonSpan(span[1])) {
    const tail = rest
      .slice(span[0].length)
      .replace(/^[。.．,，、;；:：\s—–-]+/, '')
      .trim();
    if (!tail) return '';
  }
  const prose = rest.replace(/\s+/g, ' ').trim();
  return prose.replace(/^([a-z])/, (letter) => letter.toUpperCase());
}

/**
 * The prose of one source section, with the endpoint markers, the structural
 * labels of example blocks and the examples themselves removed. What survives
 * is what a reader needs on the operation page: the explanation, tables of
 * fields and query values, response headers and the Seafile note.
 */
function describeSection(body, consumed) {
  const out = [];
  for (let index = 0; index < body.length; index += 1) {
    if (consumed.has(index)) continue;
    const line = body[index];
    const trimmed = line.trim();
    if (GENERIC_MARKER.test(trimmed)) continue;
    if (NOTE_LABEL.test(trimmed)) {
      out.push(line);
      continue;
    }
    if (ANY_LABEL.test(trimmed)) {
      const prose = labelProse(line);
      if (prose) out.push(prose);
      continue;
    }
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

function isPlainObject(value) {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function scalarSchema(value) {
  if (typeof value === 'number') {
    return { type: Number.isInteger(value) ? 'integer' : 'number', example: value };
  }
  if (typeof value === 'boolean') return { type: 'boolean', example: value };
  return { type: 'string', example: value };
}

/**
 * A JSON schema that describes one captured example. The examples are the only
 * typed shape the source prose carries, so the schema is derived from them:
 * object and array structure, scalar types, and the example itself on every
 * node. The viewer renders this as the operation's Schema tab and regenerates
 * the JSON sample from it.
 */
function schemaFromExample(value) {
  if (value === null) return { type: 'null' };
  if (Array.isArray(value)) {
    return { type: 'array', items: mergedSchemaFromExamples(value), example: value };
  }
  if (isPlainObject(value)) {
    const properties = {};
    for (const [key, item] of Object.entries(value)) properties[key] = schemaFromExample(item);
    return { type: 'object', properties, example: value };
  }
  return scalarSchema(value);
}

/**
 * Merge two schemas derived from different examples: objects union their
 * properties, arrays merge their items, and conflicting types become `anyOf`.
 * A `null` next to a typed schema becomes `anyOf: [type, null]`, which is how
 * an optional field is expressed.
 */
function mergeSchemas(left, right) {
  if (JSON.stringify(left) === JSON.stringify(right)) return left;
  if (left.type === 'null') return { anyOf: [right, { type: 'null' }] };
  if (right.type === 'null') return { anyOf: [left, { type: 'null' }] };
  if (left.type === 'object' && right.type === 'object') {
    const properties = { ...left.properties };
    for (const [key, schema] of Object.entries(right.properties)) {
      properties[key] = key in properties ? mergeSchemas(properties[key], schema) : schema;
    }
    const merged = { type: 'object', properties };
    if (left.example !== undefined) merged.example = left.example;
    return merged;
  }
  if (left.type === 'array' && right.type === 'array') {
    const merged = { type: 'array', items: mergeSchemas(left.items, right.items) };
    if (left.example !== undefined) merged.example = left.example;
    return merged;
  }
  return { anyOf: [left, right] };
}

/** The item schema shared by every element of one array example. */
function mergedSchemaFromExamples(values) {
  if (values.length === 0) return {};
  return values.map(schemaFromExample).reduce((left, right) => mergeSchemas(left, right));
}

/** The schema for one or more examples; multiple examples are merged. */
function schemaFromExamples(values) {
  if (values.length === 0) return undefined;
  return mergedSchemaFromExamples(values);
}

/** Attach the request body's required set and field descriptions from its table. */
function enrichSchema(schema, specs) {
  if (!schema || schema.type !== 'object' || !schema.properties || specs.size === 0) return schema;
  const required = [];
  for (const [name, property] of Object.entries(schema.properties)) {
    const spec = specs.get(name);
    if (!spec) continue;
    if (spec.description && !property.description) property.description = spec.description;
    if (spec.required) required.push(name);
  }
  if (required.length > 0) schema.required = [...new Set(required)];
  return schema;
}

/** The request body schema for `multipart/form-data`: file fields are binary. */
function multipartSchema(example) {
  if (example === undefined) {
    return { type: 'object', properties: { file: { type: 'string', format: 'binary' } } };
  }
  const schema = schemaFromExample(example);
  delete schema.example;
  if (schema.type === 'object') {
    for (const [name, property] of Object.entries(schema.properties)) {
      if (FILE_FIELD.test(name)) {
        schema.properties[name] = { type: 'string', format: 'binary' };
      } else {
        delete property.example;
      }
    }
  }
  return schema;
}

/**
 * Split one operation's source segment into its request bodies, responses,
 * response headers, error example, the status codes its prose mentions, and the
 * line indices the description must drop.
 */
function parseSegment(lines, start, end, sectionText) {
  const bodies = new Map();
  const responses = new Map();
  const headers = [];
  const errors = [];
  const codes = new Set();
  const consumed = new Set();
  let lastStatus = null;

  for (let index = start; index < end; index += 1) {
    const line = lines[index];
    if (FENCE.test(line)) continue;
    const trimmed = line.trim();
    for (const match of trimmed.matchAll(/`(\d{3})`/g)) {
      if (isStatus(match[1])) codes.add(match[1]);
    }
    if (GENERIC_MARKER.test(trimmed)) continue;

    const response = RESPONSE_LABEL.exec(trimmed);
    if (response) {
      lastStatus = response[1];
      const inline = inlineJsonValues(trimmed);
      const collected = collectExamples(lines, index + 1, end);
      for (const lineIndex of collected.consumed) consumed.add(lineIndex);
      let entry = responses.get(response[1]);
      if (!entry) {
        entry = { status: response[1], examples: [] };
        responses.set(response[1], entry);
      }
      if (inline.length > 0) entry.examples.push(inline[0]);
      entry.examples.push(...collected.values);
      index = collected.next - 1;
      continue;
    }

    if (BODY_LABEL.test(trimmed)) {
      const types = bodyTypesForLabel(trimmed, sectionText);
      const inline = inlineJsonValues(trimmed);
      const collected = collectExamples(lines, index + 1, end);
      for (const lineIndex of collected.consumed) consumed.add(lineIndex);
      for (const type of types) {
        let entry = bodies.get(type);
        if (!entry) {
          entry = { type, examples: [] };
          bodies.set(type, entry);
        }
        if (inline.length > 0) entry.examples.push(inline[0]);
        entry.examples.push(...collected.values);
      }
      index = collected.next - 1;
      continue;
    }

    if (HEADERS_LABEL.test(trimmed)) {
      let tableAt = index + 1;
      while (tableAt < end && lines[tableAt].trim() === '') tableAt += 1;
      const table = tableAt < end ? parseTableAt(lines, tableAt, end) : null;
      if (table) {
        for (const row of table.rows) {
          const names = [...row[0].matchAll(/`([^`]+)`/g)].map((match) => match[1].trim());
          if (names.length === 0) continue;
          const description = row.slice(1).join(' ').trim();
          for (const name of names) headers.push({ status: lastStatus, name, description });
        }
        index = table.next - 1;
      }
      continue;
    }

    const errorsLabel = ERRORS_LABEL.exec(trimmed);
    if (errorsLabel) {
      const errorCodes = [...trimmed.matchAll(/`(\d{3})`/g)]
        .map((match) => match[1])
        .filter(isStatus);
      const collected = collectExamples(lines, index + 1, end);
      if (collected.values.length > 0) {
        errors.push({ codes: errorCodes, examples: collected.values });
      }
      for (const lineIndex of collected.consumed) consumed.add(lineIndex);
      index = collected.next - 1;
      continue;
    }
  }

  return {
    bodies: [...bodies.values()],
    responses: [...responses.values()],
    headers,
    errors,
    codes,
    consumed,
    specs: fieldSpecsFromTables(lines, start, end),
  };
}

function sectionsOf(text) {
  const sections = [];
  let current = { title: '', anchor: '', level: 0, body: [] };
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
          level: heading[1].length,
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

/** Reject label spellings the parser cannot attribute to one operation. */
function assertLabelsAtLineStart(lines, file) {
  let fenced = false;
  for (let index = 0; index < lines.length; index += 1) {
    if (FENCE.test(lines[index])) {
      fenced = !fenced;
      continue;
    }
    if (fenced) continue;
    const trimmed = lines[index].trim();
    if (MIDLINE_LABEL.test(trimmed) && !ANY_LABEL.test(trimmed)) {
      throw new Error(
        `openapi: ${file}:${index + 1}: a Response/Body label must start a line ` +
          '(move the prose before it to its own line)',
      );
    }
  }
}

function successStatusOf(segment) {
  return segment.responses.find((entry) => /^[23]\d\d$/.test(entry.status))?.status ?? '200';
}

function operationsInPage(text, pageKey, file) {
  const operations = [];
  const sections = sectionsOf(text);
  assertLabelsAtLineStart(text.split(/\r?\n/), file);
  for (const section of sections) {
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
    if (markers.length === 0) {
      if (section.level === 3 && section.body.some((line) => line.trim() !== '')) {
        throw new Error(
          `openapi: ${file}: a level-3 heading with content but no operation marker ` +
            `("${section.title}") would be dropped; keep one marker per heading or use bold labels`,
        );
      }
      continue;
    }

    const title = cleanInline(section.title);
    const sectionText = section.body.join('\n');
    const parsed = markers.map((marker, position) => {
      const end = position + 1 < markers.length ? markers[position + 1].index : section.body.length;
      return parseSegment(section.body, marker.index + 1, end, sectionText);
    });
    const consumed = new Set();
    for (const segment of parsed) {
      for (const lineIndex of segment.consumed) consumed.add(lineIndex);
    }
    const description = describeSection(section.body, consumed);
    for (let position = 0; position < markers.length; position += 1) {
      const marker = markers[position];
      const segment = parsed[position];
      operations.push({
        method: marker.method,
        path: marker.path,
        query: marker.query,
        title,
        anchor: section.anchor,
        description,
        bodies: segment.bodies,
        responses: segment.responses,
        headers: segment.headers,
        errors: segment.errors,
        codes: segment.codes,
        specs: segment.specs,
        successStatus: successStatusOf(segment),
      });
    }
  }
  return operations;
}

/**
 * Parse every source page under `pagesDir` into operations, one per
 * `(method, normalized path)` pair. A duplicate spelling is a source error:
 * keeping one silently would hide an operation and its examples.
 */
export function readOperations(pagesDir) {
  const operations = new Map();
  for (const file of readdirSync(pagesDir).sort()) {
    if (!file.endsWith('.md')) continue;
    const pageKey = file.slice(0, -3);
    if (!TAGS[pageKey]) continue;
    const text = readFileSync(join(pagesDir, file), 'utf8');
    for (const operation of operationsInPage(text, pageKey, file)) {
      const key = shapeKey(operation.method, operation.path);
      if (operations.has(key)) {
        const previous = operations.get(key);
        throw new Error(
          `openapi: ${file}: ${operation.method} ${operation.path} duplicates the section ` +
            `already parsed from ${previous.pageKey}.md`,
        );
      }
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

function queryParameters(query, labels, specs) {
  return query.map((param) => {
    const spec = specs.get(param.name);
    return {
      name: param.name,
      in: 'query',
      required: spec?.required === true,
      description:
        spec?.description ??
        (param.values.length > 1 ? labels.oneOf(param.values) : labels.queryParameter),
      schema: querySchema(param.values),
    };
  });
}

function statusDescription(code, labels) {
  if (labels.statuses[code]) return labels.statuses[code];
  if (/^[23]\d\d$/.test(code)) return labels.success;
  return labels.errorResponse;
}

function errorResponse(description) {
  // The error bodies are Seafile's, and their keys differ per failure; the
  // description says what the code means, so the document claims only that the
  // body is JSON unless an example was captured.
  return {
    description,
    content: { 'application/json': {} },
  };
}

function buildRequestBody(operation, labels) {
  if (operation.bodyless) return undefined;
  const content = {};
  const entries = operation.bodies;
  for (const entry of entries) {
    if (entry.type === 'multipart/form-data') {
      content[entry.type] = {
        schema: enrichSchema(
          multipartSchema(entry.examples[0]),
          operation.specs.body,
        ),
      };
      continue;
    }
    const schema = entry.examples.length > 0
      ? enrichSchema(schemaFromExamples(entry.examples), operation.specs.body)
      : { type: 'object' };
    const media = { schema };
    if (entry.examples.length > 0) media.example = entry.examples[0];
    content[entry.type] = media;
  }
  if (Object.keys(content).length === 0) return undefined;
  const required = [...operation.specs.body.values()].some((spec) => spec.required === true);
  return { required, description: labels.requestBody, content };
}

function buildResponses(operation, labels, binary, emptyResponse) {
  const responses = {};
  const success = { description: binary ? labels.binary : labels.success };
  if (binary) {
    success.content = { 'application/octet-stream': {} };
  } else if (!emptyResponse) {
    const entry = operation.responses.find((response) => response.status === operation.successStatus);
    const media = {};
    if (entry && entry.examples.length > 0) {
      media.schema = schemaFromExamples(entry.examples);
      media.example = entry.examples[0];
    }
    success.content = { 'application/json': media };
  }
  responses[operation.successStatus] = success;

  const codes = [...new Set([
    ...operation.responses.map((entry) => entry.status),
    ...operation.codes,
  ])]
    .filter(isStatus)
    .sort((left, right) => Number(left) - Number(right));
  for (const code of codes) {
    if (code === operation.successStatus) continue;
    const entry = operation.responses.find((response) => response.status === code);
    const response = { description: statusDescription(code, labels) };
    if (!NO_CONTENT_STATUS(code)) {
      const media = {};
      if (entry && entry.examples.length > 0) {
        media.schema = schemaFromExamples(entry.examples);
        media.example = entry.examples[0];
      }
      response.content = { 'application/json': media };
    }
    responses[code] = response;
  }

  // Captured `**Errors**` examples fill the matching error response.
  for (const error of operation.errors) {
    for (const code of error.codes) {
      const response = responses[code];
      if (!response || !response.content?.['application/json']) continue;
      if (response.content['application/json'].example !== undefined) continue;
      response.content['application/json'].schema = schemaFromExamples(error.examples);
      response.content['application/json'].example = error.examples[0];
    }
  }

  if (operation.access !== 'public' && !responses['401']) {
    responses['401'] = errorResponse(labels.authRequired);
  }
  if (!responses['403']) responses['403'] = errorResponse(labels.permissionDenied);

  for (const header of operation.headers) {
    const status = header.status && responses[header.status] ? header.status : operation.successStatus;
    const response = responses[status];
    if (!response) continue;
    response.headers ??= {};
    response.headers[header.name] = {
      description: header.description || labels.responseHeader,
      schema: { type: 'string' },
    };
  }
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
  const requestBody = bodyless ? undefined : buildRequestBody({ ...operation, bodyless }, labels);
  const multipart = !bodyless && operation.bodies.some(
    (entry) => entry.type === 'multipart/form-data',
  );
  const result = {
    summary: summaryOf(operation, locale),
    description: rewriteLinks(operation.description, operation.pageKey),
    operationId: operationIdOf(operation),
    tags: [TAGS[operation.pageKey][locale].name],
    parameters: [
      ...pathParameters(operation.path, labels),
      ...queryParameters(operation.query, labels, operation.specs.query),
    ],
  };
  if (requestBody) result.requestBody = requestBody;
  result.responses = buildResponses({ ...operation, access }, labels, binary, emptyResponse);
  result.security = securityOf(access);
  result['x-nanofile-access'] = access;
  result['x-nanofile-success'] = operation.successStatus;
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
      a.path < b.path ? -1 : a.path > b.path ? 1 : METHOD_ORDER.get(a.method) - METHOD_ORDER.get(b.method),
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
