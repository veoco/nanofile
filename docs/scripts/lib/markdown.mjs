// Markdown shape helpers shared by the documentation guards.
//
// `check-docs.mjs` validates links between the published pages; the OpenAPI
// checker validates the links carried in operation descriptions. Both need the
// same idea of what a heading's anchor is, so it lives here.
//
// Dependency-free on purpose: both callers run before `npm ci`.

/** Split a leading YAML frontmatter block from the page body. */
export function splitFrontmatter(text) {
  if (!text.startsWith('---\n')) return { frontmatter: '', body: text }
  const end = text.indexOf('\n---\n', 4)
  if (end === -1) return { frontmatter: '', body: text }
  return { frontmatter: text.slice(4, end), body: text.slice(end + 5) }
}

/** Inline markdown reduced to the text a reader sees. */
export function cleanHeadingText(value) {
  return value
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    .replace(/<[^>]+>/g, '')
    .replace(/[*_`]/g, '')
    .replace(/\s*\{#[^}]+\}\s*$/, '')
    .trim()
}

/** VitePress' heading slug. */
export function slugify(value) {
  return encodeURIComponent(cleanHeadingText(value).toLowerCase().replace(/\s+/g, '-'))
}

/** A looser slug: CJK headings do not percent-encode the way VitePress does. */
export function lenientSlug(value) {
  return cleanHeadingText(value)
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\s-]/gu, '')
    .trim()
    .replace(/\s+/g, '-')
}

/**
 * `[{ level, text }]` for every heading outside a fenced code block.
 * `body` may include the frontmatter; the caller usually passes the body only.
 */
export function parseHeadings(body) {
  const headings = []
  let fenced = false
  for (const line of body.split('\n')) {
    if (/^\s*(```|~~~)/.test(line)) {
      fenced = !fenced
      continue
    }
    if (fenced) continue
    const match = /^(#{1,6})\s+(.*)$/.exec(line)
    if (match) headings.push({ level: match[1].length, text: cleanHeadingText(match[2]) })
  }
  return headings
}

/** Every anchor a page answers to: explicit `{#anchor}` plus heading slugs. */
export function parseAnchors(body, headings = parseHeadings(body)) {
  const anchors = new Set()
  for (const match of body.matchAll(/\{#([^}]+)\}/g)) anchors.add(match[1])
  for (const heading of headings) {
    const slug = slugify(heading.text)
    anchors.add(slug)
    anchors.add(decodeURIComponent(slug))
    anchors.add(slug.toLowerCase())
    anchors.add(lenientSlug(heading.text))
  }
  return anchors
}
