---
description: How Nanofile classifies PDF pages, renders scans and runs the OCR models.
---
# OCR internals

[Text in images and PDFs](/guide/use/ocr) covers setup, privacy and the operator-facing
limits. This page records the implementation details behind that behaviour.

## Page classification

There is no reliable document-level "scanned PDF" flag, so Nanofile decides per page:

- `lopdf` extracts the page's text layer. A page with at least 32 non-whitespace
  characters is normally a text page and keeps that text. A layer with a high share
  of replacement, private-use or control characters, or one that is mostly
  non-alphanumeric, is treated as broken and the page as scan-like instead.
- A page below the threshold, or with a broken layer, is scan-like. The confined OCR
  worker renders it with the pure-Rust `hayro` rasterizer and reads it with PP-OCRv6.
- The two kinds are merged back in page order. A plausible text page keeps its text
  layer; on a scan page a plausible short layer is kept and the OCR lines that are
  not already there are appended, while a broken layer is replaced by the OCR text.
  When OCR finds nothing, the text layer is kept.

A PDF whose text layer was produced by an earlier OCR pass is trusted as text when
each page reaches the threshold and its layer is not broken; it is not OCR'd again.
A text-heavy page with an illustration also counts as a text page; words inside the
illustration are not read. That is a deliberate trade-off: there is no producer
check, image-count heuristic or separate flag.

Pages that contain only vector lettering and no text layer are not guaranteed: the
renderer is built without embedded fonts, so such a page may render without readable
glyphs. The target is raster scan pages.

## Rendering and limits

- `hayro` is asked only for pages that need pixels; the PDF text layer stays with
  `lopdf`.
- A PDF is read whole, at most 32 MiB. Its text layer is bounded by the existing
  2000-page extraction cap.
- OCR has no separate page cap: the worker renders candidate pages until the
  150-second soft deadline (below the profile's 180-second hard timeout) or the 8 MiB
  text cap. A long scan is indexed partially; the remaining pages wait for a re-index,
  not a later backfill pass.
- Scan pages are rasterised at 200 DPI, independently of `max_side`: the detector
  sees a downscaled copy, while the recognition crops come from the 200-DPI raster.
  The raster is capped at 40 megapixels (the same budget as a decoded image); a page
  larger than that is rendered at a smaller scale instead of being skipped.
- Pictures whose long edge exceeds 2400 px are split into up to 3x3 overlapping tiles
  for detection, and boxes a tile boundary cut in half are joined again before
  recognition. This keeps small print in a large screenshot or photo at roughly the
  detection input's scale; a page rendered at 200 DPI (about 2200 px on its long
  edge) is not tiled.
- A low-contrast picture gets a percentile luminance stretch before detection; a
  normal page is recognised on the unchanged pixels. A picture whose long edge is
  below 800 px is enlarged to the detection scale first, because the detector does
  not enlarge small inputs on its own.
- A line whose recognition score is below 0.85 is retried with padded, slightly
  enlarged and sharpened crops; the highest-scoring reading wins. A page spends at
  most 64 extra recognition passes on retries.
- A sparse page (at most 24 boxes) whose lines are mostly upside down is turned a
  half turn and re-detected, which catches a confidently wrong page-orientation
  result on a page with very little text.
- PNG, JPEG, WebP, BMP, GIF, TIFF and ICO are decoded in the OCR worker. HEIC, HEIF and
  AVIF are decoded to a still frame through the configured `storage.ffmpeg_path`
  first.
- One image may be at most 32 MiB, and at most 300 text lines are recognised per image
  or PDF page. The text is capped at the same 8 MiB as document extraction.
- A four-class model turns a page that was scanned or photographed a quarter turn off
  upright (90°, 180° or 270°). When its score is below 0.9, the other quarter turns
  are ranked by how much text they detect and the winner is used instead. A two-class
  model flips an individual upside-down text line; below a score of 0.8 both
  directions are recognised and the more confident decoding wins. The sparse-page
  check above uses the same line classifier to double-check the whole page. Other
  angles, handwriting, very small print, low-contrast photos and decorative fonts
  reduce accuracy.
- Multi-column pages are read in a simple top-to-bottom order. Search is not affected,
  but the order in a highlight may differ from the page.
- Videos, images embedded in Office documents and archived files are not OCR'd.

## Models

PP-OCRv6 tiny (detection and recognition) and the PP-LCNet page and text-line
orientation classifiers run on the server's own fixed-model runtime in the confined
OCR worker. The ONNX files are embedded unchanged and their operator plans are
generated at development time; nothing is downloaded at runtime. The models are
Apache-2.0; sources, revisions and limits are in `server/models/MODEL_CARD.md`.

PDF scan pages are rasterized by `hayro`, a pure-Rust renderer (Apache-2.0 OR MIT); the
PDF text layer is still read by `lopdf`.

## Stored data

Only the recognised **text** is stored, as the file's content in the full-text index.
No image crop, page bitmap, text box, confidence value, orientation decision or model
state is stored per file.

The index directory is **not encrypted**, and the text can contain names, addresses or
document numbers. It is searchable by anyone who can already read the library; library
permissions are unchanged. Disabling `[ocr]` stops new OCR but leaves the text already
in the index until it is rebuilt (re-index the library, or use `POST /api/reindex/`).

## Related

- [Text in images and PDFs](/guide/use/ocr) — setup, privacy and operator limits.
- [Sandbox internals](/dev/sandbox) — the confined worker the OCR model runs in.
- [Architecture](/dev/architecture) — where the OCR service sits.
