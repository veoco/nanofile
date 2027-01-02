---
description: Upload, download, organize, version and share files from the web interface.
---
# Files and sharing

This page covers the file manager itself: getting files in and out, organizing them,
restoring them, and creating share or upload links. For the surrounding interface,
see [Web interface](/guide/use/web-interface).

**Who this is for:** anybody signed in to the web interface. **Before you start:**
uploads, moves, deletes and upload-link creation need read/write permission on the
library; creating a download share link needs read permission only; a read-only
library still allows downloads.

## Upload and download

### Upload

- Use **Upload**, **Upload Folder** or **New Folder** in the toolbar.
- Or drag files or a folder from your desktop and drop them onto the file list; they
  go into the directory you are viewing.
- A progress panel opens in the bottom-right corner. You can minimise it while the
  upload continues.
- A `.zip` you upload is stored as an ordinary file. Nanofile does not extract
  archives or import their contents; ZIP is used only for download archives.

### Download

- A file downloads directly.
- A folder downloads as a zip archive.
- To download several entries, select them and use **download** in the details
  drawer.

## Views and preview

The file browser has three views:

- **List** — name, size and modified time.
- **Grid** — tiles with thumbnails.
- **Gallery** — images and videos grouped by month. Audio-only files have no
  thumbnail, so the gallery leaves them out; they remain in the list and grid.

Double-click a row, or use **preview** in the details drawer, to open the quick
preview. Images, audio, video and text-like files (source code, configuration, CSV,
logs) render in the browser. PDFs and Office documents get a download link instead
of a fake preview, but their text is still indexed for search.

## Organize files

- The row's **⋯** menu has **rename** and **delete**.
- Select several entries to bulk **download**, **move**, **copy**, **reindex** or
  **delete**.
- The details drawer shows type, size, modified time, stars, tags, EXIF and the
  extracted full-text index. It also carries the **Reindex** button for one file.
- Deleting a file moves it to the trash; it does not free the block immediately. See
  [Maintenance](/guide/operate/maintenance) for garbage collection.
- Renaming or moving an entry carries its stars, tags, metadata records and
  people-tag scan state to the new path and invalidates the old thumbnails.
  Deleting an entry clears those attachments; restoring it from the trash brings
  back the content only.
- A copy does not carry the source's stars, tags, metadata or people-tag state.
  When a move or copy replaces an existing destination, the old destination's
  attachments are not passed to the incoming entry.
- Replacing a file by uploading over it, or replacing a destination by a move or
  copy, does not put the old content in the trash: earlier versions remain in the
  library's history. Only an explicit delete moves an entry to the trash.

## Versions and trash

- **History** on a file opens its version history; earlier versions are reachable
  from there.
- **Trash → Deleted Files** holds deleted files. They are searchable and restorable,
  and the tab has **Empty Trash**.
- **Trash → Deleted Libraries** holds whole deleted libraries. They can be restored
  or deleted for good.

Emptying the trash is final. Restore first, or download a copy before you empty it.
Neither trash tab expires automatically, and history retention is applied only
when garbage collection runs; see [Logs and maintenance](/guide/operate/maintenance).

Deleting a library to the trash or purging it from **Deleted Libraries** removes
its thumbnail cache directory; thumbnails regenerate from blocks after a restore.

## Shared libraries

A **shared library** is different from a share link: it is visible to signed-in
accounts (and can be synced by the official clients), not to anonymous visitors.
Libraries an administrator shared with you appear on `/libraries/` with a status
badge and their description; the list can also be filtered by sharing state.
Read-only libraries still open, download and sync; the toolbar buttons still
appear, but write actions such as uploads and new folders are rejected by the
server. A library owner who is also an administrator sets the audience from the
library row's **Sharing** dialog: **Only me**, **Selected users** or **All users
(read-only)**. See
[Users and sharing](/guide/admin/users-and-sharing#sharing-policy).

## Share links

A share link lets somebody without an account download a file or a folder.

1. Select the file or folder and choose **Get Share Link** in the row menu or the
   details drawer.
2. Set a password and an expiry time (or none).
3. Copy the link and send it.

The link opens a public page with the file or folder. A password-protected link asks
for the password first. An expired link answers as gone. The links list shows each
link's view count; there is no view limit.

## Upload links

An upload link lets somebody without an account upload into the current library and
directory. Create it the same way as a share link, then send the link. The recipient
does not need a Nanofile account.

- Upload links support a password and an expiry time.
- The target directory must already exist; a missing or non-directory target is
  refused. An expiry of `0` days means the link never expires; negative,
  fractional or non-numeric day counts are rejected.
- They cannot target an encrypted library: an anonymous visitor has no cached
  library key, so the server cannot write the uploaded content.
- An upload link created before an administrator turned upload sharing off is refused
  on use.

## Manage existing links

**Shares** in the left rail lists the links you created, in two tabs: **Share
Links** and **Upload Links**. For each link you can:

- keep, replace or remove the password;
- change or clear the expiry (1, 7 or 30 days, or no expiry);
- edit the description;
- delete the link.

An administrator can see every user's links under **Share Management** (in the
user menu, next to System Settings) and delete the dead ones. The switches that
turn download sharing or upload sharing off are on **System Settings → Security →
Sharing**; see
[Users and sharing](/guide/admin/users-and-sharing#sharing-policy).

## Verify

- Open a new share link in a private window; confirm the password prompt and the
  download.
- Open an upload link in a private window and upload a small file; confirm it appears
  in the target directory.
- Delete a test file, restore it from **Trash → Deleted Files**, and download it again.

## Related

- [Web interface](/guide/use/web-interface) — the surrounding interface and search.
- [Users and sharing](/guide/admin/users-and-sharing) — sharing policy and quotas.
- [Account security](/guide/use/account-security) — sessions, two-factor and revocation.
- [Maintenance](/guide/operate/maintenance) — garbage collection and index rebuilds.
