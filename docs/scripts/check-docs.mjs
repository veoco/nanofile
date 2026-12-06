#!/usr/bin/env node
// Documentation guard for the VitePress site.
//
// Checks that the English and Chinese trees describe the same pages and
// headings, that every internal link and anchor resolves, and that every guide
// page is reachable from the sidebar. Run with:
//
//   node docs/scripts/check-docs.mjs
//
// No dependencies: the script must run before `npm ci --prefix docs`.

import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  parseAnchors,
  parseHeadings,
  splitFrontmatter
} from './lib/markdown.mjs'

const scriptDir = path.dirname(fileURLToPath(import.meta.url))
const repoRoot = path.resolve(scriptDir, '../..')
const docsDir = path.join(repoRoot, 'docs')
const configFile = path.join(docsDir, '.vitepress/config.mts')

const errors = []
const warnings = []

const SECTIONS = [
  { name: 'guide', en: 'guide', zh: 'zh/guide' },
  { name: 'reference', en: 'reference', zh: 'zh/reference' },
  { name: 'dev', en: 'dev', zh: 'zh/dev' }
]

function walk(dir) {
  if (!fs.existsSync(dir)) return []
  const files = []
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === 'node_modules' || entry.name === '.vitepress') continue
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) files.push(...walk(full))
    else if (entry.isFile() && entry.name.endsWith('.md')) files.push(full)
  }
  return files
}

function read(file) {
  return fs.readFileSync(file, 'utf8')
}

function stripFences(body) {
  const lines = []
  let fenced = false
  for (const line of body.split('\n')) {
    if (/^\s*(```|~~~)/.test(line)) {
      fenced = !fenced
      lines.push('')
      continue
    }
    lines.push(fenced ? '' : line)
  }
  return lines.join('\n')
}

function parseLinks(body) {
  const links = []
  const text = stripFences(body)
  for (const match of text.matchAll(/\]\(([^)\s]+)(?:\s+"[^"]*")?\)/g)) links.push(match[1])
  return links
}

function fileUrl(file) {
  const rel = path.relative(docsDir, file).split(path.sep).join('/').replace(/\.md$/, '')
  return '/' + rel
}

function urlAliases(url) {
  const aliases = new Set([url])
  if (url.endsWith('/index')) aliases.add(url.slice(0, -'/index'.length) || '/')
  if (url === '/index') aliases.add('/')
  return aliases
}

/**
 * The VitePress deployment base as an absolute path with a trailing slash.
 *
 * Internal links are written without it: VitePress prepends the base when it
 * renders a page. A link that spells the base out again is served one directory
 * too deep, which a rendered-page check would catch but a source check would
 * not.
 */
function readSiteBase() {
  if (!fs.existsSync(configFile)) return '/'
  const config = read(configFile)
  const match = /^\s*base:\s*'([^']+)'/m.exec(config)
  if (match) return match[1].replace(/\/?$/, '/')
  if (/^\s*base\s*:/m.test(config)) {
    report(configFile, "cannot parse base: write it as base: '/path/'")
  }
  return '/'
}
const siteBase = readSiteBase()

function normalizeUrl(url) {
  const parsed = new URL(url, 'https://nanofile.invalid')
  let pathname = decodeURIComponent(parsed.pathname)
  pathname = pathname.replace(/\.md$/, '')
  if (pathname.length > 1 && pathname.endsWith('/')) pathname = pathname.slice(0, -1)
  return { pathname, hash: parsed.hash ? decodeURIComponent(parsed.hash.slice(1)) : '' }
}

function pageKey(file, root) {
  return fileUrl(file).replace(new RegExp(`^/${root}/`), '')
}

const pages = new Map() // url -> { file, section, language, headings, anchors }
const sectionPages = new Map()

for (const section of SECTIONS) {
  for (const language of ['en', 'zh']) {
    const root = language === 'en' ? section.en : section.zh
    const files = walk(path.join(docsDir, root))
    const list = []
    for (const file of files) {
      const text = read(file)
      const { body } = splitFrontmatter(text)
      const headings = parseHeadings(body)
      const anchors = parseAnchors(body, headings)
      const url = fileUrl(file)
      const entry = { file, section, language, url, headings, anchors, body }
      list.push(entry)
      for (const alias of urlAliases(url)) pages.set(alias, entry)
    }
    sectionPages.set(`${section.name}:${language}`, list)
  }
}

function report(location, message) {
  errors.push(`${location}: ${message}`)
}

/** The operation ids of one committed OpenAPI document. */
function readOperationIds(file) {
  try {
    const spec = JSON.parse(fs.readFileSync(file, 'utf8'))
    const ids = new Set()
    for (const item of Object.values(spec.paths ?? {})) {
      for (const operation of Object.values(item)) {
        if (operation?.operationId) ids.add(operation.operationId)
      }
    }
    return ids
  } catch (error) {
    report(path.relative(repoRoot, file), `cannot read the OpenAPI document (${error.message})`)
    return new Set()
  }
}

// The per-operation pages are VitePress dynamic routes, so the page map cannot
// see them; their ids come from the committed documents instead.
const operationIds = {
  en: readOperationIds(path.join(docsDir, 'public', 'openapi.json')),
  zh: readOperationIds(path.join(docsDir, 'public', 'openapi.zh.json'))
}

function warn(location, message) {
  warnings.push(`${location}: ${message}`)
}

// 1. Page-set parity.
for (const section of SECTIONS) {
  const en = sectionPages.get(`${section.name}:en`) ?? []
  const zh = sectionPages.get(`${section.name}:zh`) ?? []
  const enKeys = new Set(en.map((p) => pageKey(p.file, section.en)))
  const zhKeys = new Set(zh.map((p) => pageKey(p.file, section.zh)))
  for (const key of enKeys) {
    if (!zhKeys.has(key)) report(`docs/${section.en}/${key}.md`, `missing Chinese mirror docs/${section.zh}/${key}.md`)
  }
  for (const key of zhKeys) {
    if (!enKeys.has(key)) report(`docs/${section.zh}/${key}.md`, `missing English original docs/${section.en}/${key}.md`)
  }
}

// 2. Guide heading parity and one H1 per page.
for (const language of ['en', 'zh']) {
  const list = sectionPages.get(`guide:${language}`) ?? []
  for (const page of list) {
    const h1 = page.headings.filter((h) => h.level === 1)
    if (h1.length !== 1) report(page.file, `expected exactly one level-one heading, found ${h1.length}`)
    if (page.headings[0]?.level !== 1) report(page.file, 'the first heading must be level one')
  }
}
const enGuide = sectionPages.get('guide:en') ?? []
for (const page of enGuide) {
  const key = pageKey(page.file, 'guide')
  const mirror = (sectionPages.get('guide:zh') ?? []).find((p) => pageKey(p.file, 'zh/guide') === key)
  if (!mirror) continue
  const enLevels = page.headings.map((h) => h.level).join(',')
  const zhLevels = mirror.headings.map((h) => h.level).join(',')
  if (enLevels !== zhLevels) {
    report(mirror.file, `heading levels differ from English (${enLevels} vs ${zhLevels})`)
  }
}

// 3. Internal links and anchors.
for (const section of SECTIONS) {
  for (const language of ['en', 'zh']) {
    const root = language === 'en' ? section.en : section.zh
    for (const page of sectionPages.get(`${section.name}:${language}`) ?? []) {
      const baseDir = path.posix.dirname(page.url)
      for (let href of parseLinks(page.body)) {
        if (/^(?:[a-z][a-z0-9+.-]*:|\/\/)/i.test(href)) continue
        if (siteBase !== '/' && href.startsWith(siteBase)) {
          report(
            page.file,
            `internal link ${href} must not spell out the deployment base (${siteBase}); ` +
              'write the base-less path and let VitePress prepend it'
          )
          continue
        }
        const asset = href.split('#')[0].split('?')[0]
        if (/\.(?:png|jpe?g|webp|svg|gif|ico|pdf|zip|txt|css|js|json|toml)$/i.test(asset)) {
          // An asset is not a page: check the file it points at. Absolute paths
          // resolve under docs/public, relative ones from the page's directory.
          const file = asset.startsWith('/')
            ? path.join(docsDir, 'public', decodeURIComponent(asset.slice(1)))
            : path.resolve(path.dirname(page.file), decodeURIComponent(asset))
          if (!fs.existsSync(file)) report(page.file, `linked asset does not exist: ${href}`)
          continue
        }
        if (href.startsWith('#')) {
          const anchor = decodeURIComponent(href.slice(1))
          if (anchor && !page.anchors.has(anchor) && !page.anchors.has(anchor.toLowerCase())) {
            report(page.file, `missing same-page anchor #${anchor}`)
          }
          continue
        }
        if (!href.startsWith('/')) {
          const resolved = new URL(href, `https://nanofile.invalid${baseDir}/`).pathname
          href = decodeURIComponent(resolved)
        }
        const { pathname, hash } = normalizeUrl(href)
        const operation = /^\/(zh\/)?reference\/api\/operations\/([a-z0-9-]+)$/.exec(pathname)
        if (operation) {
          const ids = operationIds[operation[1] ? 'zh' : 'en']
          if (!ids.has(operation[2])) report(page.file, `link target does not exist: ${href}`)
          continue
        }
        const target = pages.get(pathname)
        if (!target) {
          report(page.file, `link target does not exist: ${href}`)
          continue
        }
        if (hash) {
          if (!target.anchors.has(hash) && !target.anchors.has(hash.toLowerCase())) {
            report(page.file, `link target ${href} has no anchor #${hash}`)
          }
        }
      }
    }
  }
}

// 4. Sidebar coverage.
if (!fs.existsSync(configFile)) {
  report('docs/.vitepress/config.mts', 'file is missing')
} else {
  const config = read(configFile)
  const sidebarLinks = new Set()
  for (const match of config.matchAll(/link:\s*'(\/[^']+)'/g)) sidebarLinks.add(match[1])
  for (const language of ['en', 'zh']) {
    const prefix = language === 'en' ? '/guide' : '/zh/guide'
    const inSidebar = new Set()
    for (const link of sidebarLinks) {
      if (link === prefix || link.startsWith(`${prefix}/`)) {
        const normalized = link === prefix || link.endsWith('/') ? `${link === prefix ? prefix : link}index` : link
        inSidebar.add(normalized)
      }
    }
    for (const page of sectionPages.get(`guide:${language}`) ?? []) {
      const url = page.url
      const normalized = url.endsWith('/index') ? url : url
      if (!inSidebar.has(normalized) && !inSidebar.has(url)) {
        report(page.file, `page is not listed in the ${language === 'en' ? 'English' : 'Chinese'} guide sidebar`)
      }
    }
  }
}

// 5. Description frontmatter. This becomes an error once every page is updated;
// until then it is reported as a warning so the structural guard can land first.
for (const language of ['en', 'zh']) {
  for (const page of sectionPages.get(`guide:${language}`) ?? []) {
    const frontmatter = splitFrontmatter(read(page.file)).frontmatter
    const match = /^description:\s*(.*)$/m.exec(frontmatter)
    const description = match?.[1]?.trim().replace(/^['"]|['"]$/g, '') ?? ''
    if (!description) warn(page.file, 'missing a non-empty description in frontmatter')
  }
}

// 6. Every moved page must have a static redirect in docs/public.
const MOVED = [
  ['/guide/start/web-interface', '/guide/use/web-interface'],
  ['/guide/start/clients', '/guide/use/clients'],
  ['/guide/start/people-tags', '/guide/use/people-tags'],
  ['/guide/start/ocr', '/guide/use/ocr'],
  ['/guide/admin/account-security', '/guide/use/account-security'],
  // The per-topic endpoint pages became the interactive reference and the
  // per-operation pages; the key-management prose moved into the credentials
  // page.
  ['/reference/api/accounts', '/reference/api/interactive'],
  ['/reference/api/api-keys', '/reference/api/authentication'],
  ['/reference/api/directories', '/reference/api/interactive'],
  ['/reference/api/files', '/reference/api/interactive'],
  ['/reference/api/history', '/reference/api/interactive'],
  ['/reference/api/libraries', '/reference/api/interactive'],
  ['/reference/api/metadata', '/reference/api/interactive'],
  ['/reference/api/sharing', '/reference/api/interactive']
]
for (const [from, to] of MOVED) {
  for (const prefix of ['', '/zh']) {
    const oldUrl = `${prefix}${from}`
    const targetUrl = `${prefix}${to}`
    const target = pages.get(targetUrl)
    if (!target) {
      report(`redirect ${oldUrl}`, `target ${targetUrl} does not exist`)
      continue
    }
    const redirectFile = path.join(docsDir, 'public', `${oldUrl.replace(/^\//, '')}.html`)
    if (!fs.existsSync(redirectFile)) {
      report(oldUrl, `missing static redirect ${path.relative(repoRoot, redirectFile)}`)
      continue
    }
    const html = read(redirectFile)
    if (!html.includes(targetUrl)) report(redirectFile, `does not point at ${targetUrl}`)
  }
}

// 7. The compatibility page's Summary must agree with its operation rows.
//
// Both tables are hand-maintained, and a status change in the body has already
// drifted from the Summary once. Count the status cells per official section and
// compare them with the Summary row (and the Total with the section sums); the
// two language versions must agree as well.
const COMPAT_SECTIONS = [
  'authentication',
  'Via Repo-Token',
  'Account Operations - User',
  'Account Operations - System Admin',
  'Metadata Operations - User'
]
const COMPAT_STATUSES = new Map([
  ['Same', 'Same'],
  ['一致', 'Same'],
  ['Differs', 'Differs'],
  ['有差异', 'Differs'],
  ['Missing', 'Missing'],
  ['未实现', 'Missing'],
  ['N/A', 'N/A'],
  ['不适用', 'N/A']
])

function compatSummary(text) {
  const rows = new Map()
  let inSummary = false
  for (const line of text.split('\n')) {
    if (/^##\s+(?:Summary|汇总)/.test(line)) {
      inSummary = true
      continue
    }
    if (inSummary && /^##\s+/.test(line)) break
    if (!inSummary || !line.startsWith('|')) continue
    const cells = line
      .split('|')
      .slice(1, -1)
      .map((cell) => cell.trim().replace(/^\*\*|\*\*$/g, ''))
    if (cells.length !== 6 || !/^\d+$/.test(cells[1])) continue
    rows.set(cells[0], cells.slice(1).map(Number))
  }
  return rows
}

function compatBodyCounts(text) {
  const counts = new Map(
    COMPAT_SECTIONS.map((name) => [
      name,
      { total: 0, Same: 0, Differs: 0, Missing: 0, 'N/A': 0 }
    ])
  )
  let current = null
  for (const line of text.split('\n')) {
    const heading = /^##\s+(.+?)\s*$/.exec(line)
    if (heading) {
      const name = heading[1].replace(/\s*\{#[^}]*\}\s*$/, '').trim()
      current = counts.get(name) ?? null
      continue
    }
    if (!current || !line.startsWith('|')) continue
    const cells = line.split('|').slice(1, -1).map((cell) => cell.trim())
    if (cells.length < 2) continue
    const status = COMPAT_STATUSES.get(cells[1])
    if (!status) continue
    current.total += 1
    current[status] += 1
  }
  return counts
}

const compatSummaries = new Map()
for (const [language, file] of [
  ['English', path.join(docsDir, 'reference/api/compatibility.md')],
  ['Chinese', path.join(docsDir, 'zh/reference/api/compatibility.md')]
]) {
  if (!fs.existsSync(file)) {
    report(path.relative(repoRoot, file), 'compatibility page is missing')
    continue
  }
  const location = path.relative(repoRoot, file).split(path.sep).join('/')
  const text = read(file)
  const summary = compatSummary(text)
  compatSummaries.set(language, summary)
  const counts = compatBodyCounts(text)
  for (const section of COMPAT_SECTIONS) {
    const expected = summary.get(section)
    if (!expected) {
      report(location, `Summary has no "${section}" row`)
      continue
    }
    const got = counts.get(section)
    const actual = [got.total, got.Same, got.Differs, got.Missing, got['N/A']]
    if (expected.join(',') !== actual.join(',')) {
      report(
        location,
        `Summary "${section}" is ${expected.join('/')} but its rows are ${actual.join('/')} ` +
          '(operations/Same/Differs/Missing/N/A)'
      )
    }
  }
  const total = summary.get('Total')
  if (!total) {
    report(location, 'Summary has no Total row')
  } else {
    for (let column = 0; column < 5; column += 1) {
      const sum = COMPAT_SECTIONS.reduce(
        (acc, section) => acc + (summary.get(section)?.[column] ?? 0),
        0
      )
      if (total[column] !== sum) {
        report(
          location,
          `Summary Total column ${column + 1} is ${total[column]} but the sections add up to ${sum}`
        )
      }
    }
  }
}

const enSummary = compatSummaries.get('English')
const zhSummary = compatSummaries.get('Chinese')
if (enSummary && zhSummary) {
  for (const row of ['Total', ...COMPAT_SECTIONS]) {
    const en = enSummary.get(row)
    const zh = zhSummary.get(row)
    if (!en || !zh) continue
    if (en.join(',') !== zh.join(',')) {
      report(
        'docs/reference/api/compatibility.md',
        `Summary "${row}" differs between the English and Chinese pages`
      )
    }
  }
}

// 8. Report.
for (const warning of warnings) console.warn(`warning: ${warning}`)
for (const error of errors) console.error(`error: ${error}`)
const summary = `${errors.length} error(s), ${warnings.length} warning(s)`
if (errors.length > 0) {
  console.error(summary)
  process.exit(1)
}
console.log(`docs check passed: ${summary}`)
