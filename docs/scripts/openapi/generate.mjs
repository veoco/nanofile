#!/usr/bin/env node
// Writes the committed OpenAPI documents from the hand-written API reference.
//
//   npm run --prefix docs openapi
//
// Run it after changing a reference page, the route table or the overlay.
// `npm run --prefix docs check` fails when the committed files are stale.
//
// Dependency-free on purpose: `npm run check` executes it before `npm ci`.

import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

import { buildSpec, readOperations } from './lib.mjs';

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');

export function packageVersion() {
  const manifest = readFileSync(join(repoRoot, 'server', 'Cargo.toml'), 'utf8');
  const match = /^version\s*=\s*"([^"]+)"/m.exec(manifest);
  if (!match) throw new Error('server/Cargo.toml has no package version');
  return match[1];
}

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

const version = packageVersion();
for (const locale of LOCALES) {
  const operations = readOperations(locale.pages);
  const spec = buildSpec(operations, locale.id, version);
  writeFileSync(locale.target, `${JSON.stringify(spec, null, 2)}\n`);
  console.log(
    `${locale.id}: ${operations.length} operations -> ${relative(repoRoot, locale.target)}`,
  );
}
