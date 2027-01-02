---
description: Read text in images and scanned PDF pages into the search index.
---
# Text in images and PDFs (OCR)

**Who this is for:** users enabling OCR for the search index. **Before you start:** the full-text index enabled, and the sandbox on.

Nanofile can read the text in images and in the scanned pages of a PDF and add
it to the full-text index. A screenshot, a photographed sign or a scanned page
becomes findable by the words it contains, not only by its file name. The
feature is off by default.

## Turning it on

OCR feeds the full-text index, so **the search index must be on first**
(`[index] enabled`). Then:

```toml
[ocr]
enabled = true
min_score = 0.55
max_side = 960
```

The same keys are on **System Settings → Maintenance → Text in images and PDFs
(OCR)**, or in `NANOFILE_OCR_ENABLED`, `NANOFILE_OCR_MIN_SCORE` and
`NANOFILE_OCR_MAX_SIDE`. Values saved on the settings page apply immediately,
without a restart. Environment variables are read at startup and always win; a
`[ocr]` value in the config file is only a startup bootstrap. The settings page is
the reference.

- `min_score` (0–1) is the recognition confidence a text line must reach to be
  indexed. Raise it to drop noisy lines; lower it to keep faint print.
- `max_side` is the longest edge the detector resizes a page to, rounded to the
  nearest multiple of 32 (320–1600). Larger values read smaller print and cost
  more CPU. PDF scan pages are rasterised at 200 DPI independently of this value;
  the knob sizes the detector's copy and its CPU cost.

Before detection, a small four-class model classifies the page orientation and
turns a scanned or photographed page upright; the page may be off by 0°, 90°, 180°
or 270°. After detection, a two-class model flips any individual line that is
still upside down — for example a rotated margin note or stamp. Both are part of
OCR and have no separate switch.

New uploads and syncs are read in the background. Existing images, and scanned
PDFs the index skipped earlier, are picked up by the low-load backfill pass.
Enabling OCR later does not need a full index rebuild. A mixed PDF that was
already indexed through its text layer is not re-read automatically; re-index
that library to add its scan pages. The backfill examines each file once, so
one with no text is not re-read on every pass.

## How a PDF is handled

There is no reliable document-level "scanned PDF" flag. Nanofile decides **per
page**: a page with at least 32 non-whitespace characters normally keeps its text
layer; a page below that threshold, or one whose text layer looks broken (mostly
replacement, private-use or control characters), is rendered and read by OCR. The
two kinds are merged back in page order. On a scan page a plausible short text layer
is kept beside the OCR text, a broken layer is replaced, and when OCR finds nothing
the text layer is used as the fallback.

The full classification rules, the renderer limits and the model details are in
[OCR internals](/dev/ocr).

## What is stored

Only the recognised **text**, as the file's content in the full-text index. No
image crop, page bitmap, text box, confidence value, orientation decision or
model state is stored per file.

The index directory is **not encrypted**, and the text can contain names,
addresses or document numbers. It is searchable by anyone who can already read
the library; library permissions are unchanged. Disabling `[ocr]` stops
new OCR but leaves the text already in the index until it is rebuilt (re-index
the library, or use `POST /api/reindex/`).

## Formats and limits

- PNG, JPEG, WebP, BMP, GIF, TIFF and ICO are decoded in the OCR worker.
- HEIC, HEIF and AVIF are decoded to a still frame through the configured
  `storage.ffmpeg_path` first; without `ffmpeg` those files are not OCR'd, and
  the file is recorded as a failed extraction that the backfill retries after its
  one-hour cooldown. The helper is `ffmpeg` only; `ffprobe` is not required.
- One image may be at most 32 MiB, and at most 300 text lines are recognised
  per image or PDF page. The text is capped at the same 8 MiB as document
  extraction.
- An image is processed at up to 40 megapixels; a larger one is downscaled to that
  budget before OCR, so very small text may still be lost. A rendered PDF page is
  rasterised at 200 DPI and capped at the same budget; a page larger than that is
  rendered at a smaller scale.
- A PDF is read whole, at most 32 MiB. Its text layer is limited by the existing
  2000-page extraction cap. There is no separate OCR page cap: the worker
  renders candidate pages until the 150-second soft deadline (below the
  profile's 180-second hard timeout) or the 8 MiB text cap. A long scan is
  therefore indexed partially; the remaining pages wait for a re-index, not a
  later backfill pass.
- Pages turned by 90°, 180° or 270°, and individual upside-down text lines, are
  corrected before recognition. When the page-orientation model is unsure, the
  other quarter turns are tried and the one that finds the most text wins; an
  uncertain line is read in both directions and the more confident result is kept.
  Other angles, handwriting, very small print, low-contrast photos and decorative
  fonts reduce accuracy.
- A large picture (long edge over 2400 px) is detected in up to 3x3 overlapping
  tiles, so small print in a screenshot or high-resolution photo is not lost to
  the detection downscale.
- Multi-column pages are read in a simple top-to-bottom order. Search is not
  affected, but the order in a highlight may differ from the page.
- Videos, images embedded in Office documents and archived files are **not**
  OCR'd.

## Search

Search works exactly as before: the OCR text is the document's content, so a
content search matches it and the result carries a highlighted snippet. The
"full-text index" section of a file's details shows the same text. Tags, file
names and permissions are unchanged.

## Verify

- Upload an image with text or a scanned PDF; wait for the index task.
- Search for a word that appears only in the image or scan; the result shows the
  snippet.
- Open the file's details; the full-text index section shows the recognised text.

## Models and licence

PP-OCRv6 tiny and the PP-LCNet orientation classifiers run on the server's own
runtime in the confined OCR worker. They are compiled into the binary and never
downloaded at runtime. The models are Apache-2.0; sources, revisions and limits are
in [OCR internals](/dev/ocr).

## Not the Seafile OCR endpoints

Seafile's per-repository OCR metadata endpoints are not implemented. This page
describes automatic OCR for Nanofile's own full-text index; it does not turn on
the Seafile OCR feature or create the Seafile metadata records.

## Troubleshooting

- **Images or PDFs are not searchable.** Check that both `index.enabled` and
  `ocr.enabled` are on, and that the sandbox is on. See
  [Sandbox](/guide/admin/sandbox); the OCR band shows whether this host can load
  the models.
- **A scanned PDF is not read.** A page is treated as a scan when it has fewer
  than 32 non-whitespace characters or its text layer looks broken; a plausible
  layer is trusted and kept. A scan page with no text layer should be read; check
  that the file is under 32 MiB and that the sandbox is on.
- **A very large image loses its small text.** An image over 40 megapixels is
  downscaled to that budget before OCR; large print survives, very small print may
  not. Upload a sharper or already-downscaled copy if the detail matters.
- **A mixed PDF still lacks its scan pages.** It was indexed before OCR was
  enabled; re-index the library. Enabling OCR later only re-examines files
  the index had skipped.
- **HEIC/AVIF images are not read.** Configure `storage.ffmpeg_path`. OCR records
  the missing helper as a failed extraction and the backfill retries it after the
  one-hour failure cooldown; a face scan is instead skipped and retried as soon as
  a decoder exists. See [Sandbox](/guide/admin/sandbox).
- **Everything is slow.** Lower `max_side`, raise `min_score`, or turn OCR off.
  A PDF scan stops at the 150-second soft deadline; the OCR worker is separate
  from document parsing and thumbnails, so it does not hold their permits while
  it runs.
- **A file still shows old text after disabling OCR.** The text is in the index
  until the library is re-indexed.
