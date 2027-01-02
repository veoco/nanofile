---
description: A tour of the Nanofile web interface, including libraries, the file browser, search, trash and settings.
---
# Web interface

Once you are signed in, the file manager is what you see first. This page is a tour
of the frame, the library list and the main browsing areas. For uploads, moves,
versions, sharing and trash actions, see [Files and sharing](/guide/use/files-and-sharing).

**Who this is for:** anybody using the browser interface. **Before you start:** an
account and at least read permission on a library.

## The frame

- **Left rail** — the library tree on top, with its own filter box, and a "Browse"
  block below it: starred, shares, trash, activity. At the bottom, your storage meter
  and the version.
- **Top-bar search box** — Enter opens the search page, see [Search](#search).
- **Details drawer** — rises from the bottom when you select an entry, see
  [The file browser](#the-file-browser).

Administrators also see the **System Settings** entry in the user menu; the admin
console is covered in [Configuration](/guide/configure/configuration) and
[Users and sharing](/guide/admin/users-and-sharing).

## Libraries

`/libraries/` lists the libraries you can reach, sortable by name, modified time or
size, searchable, and filterable by sharing state (**All**, **Private**, **Shared**,
**Public**).

- **New library** sits in the page header. The web interface creates a **regular**
  library; an **encrypted library is created by a client** (it carries a lock badge in
  the list), and its password is entered in the client — the server cannot supply it.
- Libraries **shared with you** and libraries an administrator made **public** also
  appear here. You can open and sync them, but only the owner gets the edit/delete
  menu.
- Each row names its sharing state — "Shared with me" for a recipient, "Shared" for
  the owner, "Public" for a published library — and the library icon gains a small
  person or globe emblem; the rail's library tree uses the same emblems. The
  description sits under the name; the owner's name, shown to recipients, moves into
  the badge's tooltip.
- The **⋯** menu on a row opens **edit**: change the name and description, set
  **history retention** (how many versions to keep, how many days to keep them;
  applied by garbage collection), and see that library's WebDAV address. A library owner who is also an administrator
  gets **Sharing** here; it sets the library to **Only me**, **Selected users** or
  **All users (read-only)**; see
  [Users and sharing](/guide/admin/users-and-sharing#sharing-policy).
- Deleting a library moves it to the **Deleted Libraries** tab of the trash; it does
  not vanish on the spot, and the entry has no automatic expiry.

## The file browser

`/libraries/<library id>/files/` is the file manager.

### Views

- **List** — name, size, modified time.
- **Grid** — tiles with thumbnails.
- **Gallery** — images and videos grouped by month. An audio-only file has no
  picture to show, so the gallery leaves it out; it is still in the list and grid.

### Preview

Double-click a row, or preview from the details drawer, to open the quick preview:
images, audio, video, and text-like files — source code, configuration, CSV, logs —
render in the browser. Formats the browser cannot render (PDF and Office documents,
for instance) get a download link instead of a fake preview — but their text is still
indexed, so search finds them.

The **details drawer** expands from the bottom when an entry is selected. Beyond type,
size and modified time it holds:

- **Star** — starred entries appear under "Starred".
- **Tags** — free-text labels of your own.
- **EXIF** — the shooting metadata of a photo.
- **Full-text index** — the text the indexer extracted from this file, plus a
  **Reindex** button; a file that is not indexed shows only the fixed "Not indexed"
  note.
- **Share links / upload links** — the links already issued for this file.

The drawer has no inline player: its summary thumbnail is the still frame, and the
quick preview plays videos and audio. Uploads, moves, versions and link creation are
in [Files and sharing](/guide/use/files-and-sharing).

## Starred

`/starred/` lists every file and folder you starred. Stars are per-user and do not
affect anybody else.

## Shares

`/shares/` lists the links you created, in two tabs: **Share Links** (others
download) and **Upload Links** (others upload). Change a password, an expiry or a
description, or delete a link. See
[Files and sharing](/guide/use/files-and-sharing#manage-existing-links).

## Trash

`/trash/` has two tabs:

- **Deleted Files** — deleted files, searchable, restorable, and emptied with
  **Empty Trash**.
- **Deleted Libraries** — whole libraries, restorable or deleted for good.

Emptying is final: do not press it on something you might want back. The procedure
is in [Files and sharing](/guide/use/files-and-sharing#versions-and-trash).

## Activity {#activity}

`/activities/` is the live file-activity feed: events created, modified, renamed,
moved or deleted in the libraries you can reach, newest first, 25 per page with
newer/older links. Each entry links back to its library and directory.

- **Scope.** The feed covers the libraries you own or are a member of, plus your
  own operations in libraries you have since left. A **public** library is
  readable by every account but its activity is not broadcast to non-members;
  only its owner and members see it. The API's `/api/v2.1/activities/` feed and
  this page apply the same rules.
- **Retention.** Events are kept for 90 days. The hourly
  [Expired data cleanup](/guide/operate/maintenance#scheduled-cleanup) removes
  older events and their detail rows; there is no longer-term activity archive.
- **Deletion.** This is a live feed, not an audit log: deleting a library removes
  its events immediately, and deleting an account removes the events that account
  performed from every feed. Restoring a deleted library does not bring its
  activity back.
- **Filters.** The page also accepts the API's `repo_id` and `op_user` query
  parameters to narrow the feed.

## Search

`/search/` reads the index first, so file names, folder names and extracted text
all come from the same index. It searches two scopes:

- By default it searches **names and content** — the content comes from the text the
  indexer extracted, so PDFs and Office documents are findable too, and a result
  shows the matching snippet. With `[ocr] enabled`, text recognised in images and in
  PDF pages without a text layer is part of that content as well; see
  [Text in images and PDFs](/guide/use/ocr).
- Turn on **filename only** to match names alone.

The search page keeps the normal app shell: the top-bar search box and the
sidebar library filter stay available, alongside the page's own command row. The
**Filters** rail on the right narrows a search before any result is read:
library scope (all, my libraries, shared with me, public), the libraries themselves
with hit counts, object type (files, folders), file type (text, documents, images,
video, audio, PDF), modification time, size, custom extensions, and **filename
only**. "Shared with me" excludes libraries you own; a library you shared with
others is still yours, not shared with you. Below 1280px the rail becomes a
**Filters** sheet; its **Apply filters** button commits the selection. Active
filters can be removed together with **Clear filters**; every filter state is
stored in the URL, so a link is shareable and the back/forward buttons restore
it. Changing a filter updates the list in place; it does not reload the page.
The file-type category and the custom-extension field clear each other, because
the extension list takes precedence over the category on the server.

The page uses the same full-width frame as the rest of the app: the result stream
takes the available width and the filter rail stays pinned to the right edge, with
the command row capped at a readable width. Results are one flat list: relevance
order across all libraries, or global modification order after switching to **Newest
first** in the result header's **Sort** control. Each result shows the highlighted
file name and matching content underneath, with an image thumbnail on the right.
The second line is the full clickable folder path from the library root, plus size
and time: the file name opens the file, and each path segment opens that folder.
Long snippets are clipped to one line.

Results are paged 20 at a time. The pager below the list shows the visible range
and numbered page links; every page is a normal URL, so opening a result and
pressing Back returns to the same page and restores the previous scroll position.
Filters and the sort order are carried into every page link, and changing a filter
returns to the first page. A search is capped at 200 hits, so there are at most ten
pages.

Searches also tolerate OCR errors in indexed text. When the exact query finds
nothing, a Chinese query can be recalled through overlapping bigrams; an English
word can carry one typo. The list then opens with an explanation that the results
are approximate, and the snippet highlights whichever fragments were actually
found. This is best-effort: a very short or very garbled query may still miss.

The page remembers recent searches (in the browser only); press `/` to focus the
search box. While typing, a suggestion list offers matching file names from the
index; the arrow keys move through it and Enter opens the selected match.

Starting a search from the top bar while inside a library keeps that context: the
search page shows a removable **Library** chip (and a **Folder** chip when you were
in a subfolder), and only that library/folder is searched until the chip is removed.

A path filter only applies when one library is selected: if a hand-edited URL
carries `search_path` without a library, the page ignores the path instead of
applying it across every accessible library. The API follows the same rule by
answering `400` when `search_path` is sent without a single library.

When nothing is found the page shows a compact empty state: with filters active
it offers **Clear filters**; otherwise it can focus the query box or clear the
search. A one-line note below reminds you that a file uploaded or imported just
now may still be waiting for the index. A failed in-place filter refresh keeps
the results already shown and offers a retry.

## Your settings

Pages under `/settings/`:

| Page | Use |
|---|---|
| Overview | account information |
| Account | display name, avatar, language |
| Security | two-factor authentication, password |
| Sessions & Credentials | devices that signed in, sync tokens, revocation |
| API keys | keys for third-party tools, including WebDAV keys |
| Invitations (admins) | generate registration invitation codes |

Two-factor authentication and credentials are covered in
[Account security](/guide/use/account-security).

Language follows your saved choice first. With no saved choice, signed-in pages
use the server's `ui.default_language`; the sign-in and other anonymous pages use
the browser's language when it is supported and `ui.default_language` otherwise.
English and Chinese are supported, and an unrecognised preference falls back to
the default.

## Keyboard and accessibility

| Shortcut | Action |
|---|---|
| `/` | focus the search box |
| `g` then `l` | libraries |
| `g` then `s` | starred |
| `g` then `t` | trash |
| `g` then `a` | activity |
| `g` then `p` | your settings |

Dialogs are named and move focus inside when they open: Tab and Shift+Tab stay
within the dialog, Escape closes it, and the page behind it is inert until it
closes. Focus returns to the control that opened the dialog. On any page the
first Tab offers **Skip to main content**, which jumps to the main area.

## Next steps

- [Files and sharing](/guide/use/files-and-sharing) — upload, organize, version and
  share.
- [Connecting clients](/guide/use/clients) — the official Seafile clients and WebDAV.
- [Users and sharing](/guide/admin/users-and-sharing) — accounts, quotas and link
  policy.
- [Maintenance](/guide/operate/maintenance) — where to look when search or thumbnails
  do not work.
