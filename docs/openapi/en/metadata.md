# Metadata and search

Source: `server/src/handler/metadata.rs`, `server/src/handler/search.rs`,
`server/src/handler/reindex.rs`, `server/src/service/fs/metadata.rs`,
`server/src/service/fs/search.rs`; tests: `server/tests/metadata_test.rs`,
`server/tests/index_test.rs`, `server/tests/api_v21_test.rs`.

## Get metadata config {#get-api-v2-1-repos-repo-id-metadata}

`GET /api/v2.1/repos/{repo_id}/metadata/`

**Response `200`**

```json
{
  "enabled": true,
  "tags_enabled": true,
  "details_settings": "{}",
  "global_hidden_columns": [],
  "face_recognition_enabled": false,
  "summary_enabled": false,
  "show_view": true
}
```

Face recognition and summaries are reported off and cannot be enabled;
`show_view` is always `true`. Requires `metadata.read`.

The library has one metadata configuration row; the `PUT` below upserts it
atomically.

## Enable or disable metadata {#put-api-v2-1-repos-repo-id-metadata}

`PUT /api/v2.1/repos/{repo_id}/metadata/`

**Body** (JSON) — `{"enabled": true}` (defaults to `true` when absent).

**Response `200`** — `{"success": true}`. Requires `metadata.write`.

The official reference also has `DELETE` to disable metadata; Nanofile uses the
same `PUT` with `enabled: false`.

## List tags {#get-api-v2-1-repos-repo-id-metadata-tags}

`GET /api/v2.1/repos/{repo_id}/metadata/tags/?start=<n>&limit=<n>`

Library-wide tags. `limit` defaults to 1000 and is capped at 1000; `start` is an
offset capped at 10,000,000. `limit=0` returns no rows.

**Response `200`**

```json
{
  "results": [
    {
      "_id": "1",
      "_tag_name": "Important",
      "_tag_color": "#ff0000",
      "_tag_source": "manual",
      "_tag_key": null,
      "_tag_file_links": [],
      "_creator": "",
      "_last_modifier": "",
      "_ctime": "2026-10-24T09:00:00+00:00",
      "_mtime": "2026-10-24T09:00:00+00:00"
    }
  ],
  "metadata": []
}
```

`_tag_source` is `manual` for a tag a user created and `vision` for an
automatic people tag; `_tag_key` is its stable key (`person_any`,
`person_single`, `person_group`) and is `null` for a manual tag.

Requires `tag.read`.

## Create tags {#post-api-v2-1-repos-repo-id-metadata-tags}

`POST /api/v2.1/repos/{repo_id}/metadata/tags/`

**Body** (JSON) — `{"tags_data": [{"_tag_name": "Important", "_tag_color": "#ff0000"}]}`.
Names are de-duplicated; an empty name is skipped; colours are validated.

**Response `200`** — `{"tags": [<tag>]}` with the created tags. Requires `tag.write`.

```json
{
  "tags": [
    {
      "_id": "1",
      "_tag_name": "Important",
      "_tag_color": "#ff0000",
      "_tag_source": "manual",
      "_tag_key": null,
      "_tag_file_links": [],
      "_creator": "",
      "_last_modifier": "",
      "_ctime": "2026-10-24T09:00:00+00:00",
      "_mtime": "2026-10-24T09:00:00+00:00"
    }
  ]
}
```

## Update tags {#put-api-v2-1-repos-repo-id-metadata-tags}

`PUT /api/v2.1/repos/{repo_id}/metadata/tags/`

**Body** (JSON) — `{"tags_data": [{"tag_id": "1", "tag": {"_tag_name": "…", "_tag_color": "#00ff00"}}]}`.

**Response `200`** — `{"success": true}`. Requires `tag.write`.

## Delete tags {#delete-api-v2-1-repos-repo-id-metadata-tags}

`DELETE /api/v2.1/repos/{repo_id}/metadata/tags/`

**Body** (JSON) — `{"tag_ids": ["1", "2"]}`.

**Response `200`** — `{"success": true}`. Requires `tag.write`.

## Get the tags feature status {#get-api-v2-1-repos-repo-id-metadata-tags-status}

`GET /api/v2.1/repos/{repo_id}/metadata/tags-status/`

**Response `200`** — `{"enabled": true, "lang": "en"}`. Requires `tag.read`.

This read is a Nanofile addition; the official reference only has the write
operations.

## Enable tags {#put-api-v2-1-repos-repo-id-metadata-tags-status}

`PUT /api/v2.1/repos/{repo_id}/metadata/tags-status/`

Turns the tag feature on (the route itself is the request; there is no body).
**Response `200`** — `{"success": true}`. Requires `tag.write`.

## Disable tags {#delete-api-v2-1-repos-repo-id-metadata-tags-status}

`DELETE /api/v2.1/repos/{repo_id}/metadata/tags-status/`

Turns the tag feature off.

**Response `200`** — `{"success": true}`. Requires
`tag.write`.

## List files carrying a tag {#get-api-v2-1-repos-repo-id-metadata-tag-files-tag-id}

`GET /api/v2.1/repos/{repo_id}/metadata/tag-files/{tag_id}/?start=<n>&limit=<n>`

Files and folders tagged with `tag_id`, in the metadata record shape.

**Response `200`**

```json
{
  "results": [
    {
      "_id": "…",
      "_name": "notes.txt",
      "_parent_dir": "/",
      "_size": 1204,
      "_file_mtime": "2026-10-24T09:00:00+00:00",
      "_file_modifier": "user@example.com",
      "_tags": [{ "row_id": "1", "display_value": "Important" }]
    }
  ],
  "metadata": []
}
```

`start` and `limit` share the tag list's caps but have no defaults here: omit
`limit` and every file carrying the tag is returned in one page, so pass an
explicit `limit` (at most 1000). Requires `tag.read`.

## Set a file's tags {#put-api-v2-1-repos-repo-id-metadata-file-tags}

`PUT /api/v2.1/repos/{repo_id}/metadata/file-tags/`

**Body** (JSON) — `{"file_tags_data": [{"record_id": "…", "tags": ["1", "2"]}]}`.
The record id is the one returned by the record endpoint.

**Response `200`** — `{"success": true}`. Requires `tag.write`.

Removing an automatic (`vision`) tag records a per-file correction, so a later
scan does not add it back; adding it back clears the correction. This is what
makes the tag editor usable for automatic tags.

## Get a file's metadata record {#get-api-v2-1-repos-repo-id-metadata-record}

`GET /api/v2.1/repos/{repo_id}/metadata/record/?parent_dir=<dir>&file_name=<name>`

Resolves a file's metadata record, which is how the mobile clients find the
record id they need for tags.

**Response `200`**

```json
{
  "results": [
    {
      "_id": "…",
      "_name": "notes.txt",
      "_parent_dir": "/",
      "_size": 1204,
      "_file_mtime": "2026-10-24T09:00:00+00:00",
      "_file_modifier": "user@example.com",
      "_tags": [{ "row_id": "1", "display_value": "Important" }]
    }
  ],
  "metadata": [
    { "key": "_size", "name": "_size", "type": "number" },
    { "key": "_file_modifier", "name": "_file_modifier", "type": "text" },
    { "key": "_file_mtime", "name": "_file_mtime", "type": "date" },
    { "key": "_tags", "name": "_tags", "type": "link" },
    { "key": "_description", "name": "_description", "type": "long-text" }
  ]
}
```

The record sits in `results[0]`; its `_id` is the record id the tag endpoints
take. `metadata` is the fixed system-column list (`_size` is `number`,
`_file_modifier` is `text`, `_file_mtime` is `date`, `_tags` is `link` and
`_description` is `long-text`), not the library's user-defined columns. Stored
custom fields are merged into the record object. `file_name` may be sent as
`name`. Requires `metadata.read`.

## Update a file's metadata record {#put-api-v2-1-repos-repo-id-metadata-record}

`PUT /api/v2.1/repos/{repo_id}/metadata/record/`

**Body** (JSON) — `{"record_id": "…", "data": {"field": "value"}}`. Each key in
`data` writes one custom field: a `null` value removes that field, and fields
missing from `data` keep their stored value (this is a merge, not a replacement).
`_id` and `_tags` are ignored here; tags are changed through the file-tags
endpoint.

**Response `200`** — `{"success": true}`. Requires `metadata.write`.

One record is stored per library, path and key. Each field write is an atomic
upsert, so concurrent updates cannot create duplicate rows for the same key.

## Related users {#get-api-v2-1-repos-repo-id-related-users}

`GET /api/v2.1/repos/{repo_id}/related-users/`

The library's members, for the "modified by" filter.

**Response `200`**

```json
{
  "user_list": [
    { "email": "user@example.com", "name": "User", "contact_email": "user@example.com", "avatar_url": "https://files.example.com/avatar/render_primary/user@example.com/72/" }
  ]
}
```

Requires `library.read`.

## Search files in libraries {#get-api2-search}

`GET /api2/search/?q=<text>&per_page=<n>&page=<n>&search_repo=<id|all>&search_filename_only=<bool>&search_path=<dir>&obj_type=<file|dir>`

The legacy, library-spanning search the desktop client uses.

| Query | Meaning |
| --- | --- |
| `q` | Search text. Matches file names, and indexed content unless `search_filename_only` is true. |
| `per_page` | Hits per page, default 10, maximum 100. |
| `page` | Page number, default 1. |
| `search_repo` | A library id, or one of seahub's scope keywords (`all`, `mine`, `shared`, `group`, `public`, case-insensitive) — any keyword searches every library visible to the caller; empty does the same. |
| `search_filename_only` | Skip the content index; match names only. |
| `search_path` | Repo-absolute directory to search under. Requires `search_repo` to name a single library; other scope keywords return `400`. A missing directory is `404`. |
| `obj_type` | `file` or `dir` (also `folder`); empty returns both. |
| `search_ftypes` | Seahub category: `all`, `text`, `image`, `video`, `audio`, `document`, `pdf` or `custom`. |
| `ftype` | Comma-separated extensions, useful for clients that send a raw type filter. |
| `input_fexts` | Comma-separated extensions for `search_ftypes=custom`; a non-empty list takes precedence over the category. |
| `time_from`, `time_to` | Modification time bounds, Unix seconds, inclusive. |
| `size_from`, `size_to` | Size bounds in bytes, inclusive. |
| `with_permission` | Add the caller's `permission` (`rw`/`r`) to each result. |
| `sort` | `relevance` (default) or `modified` (newest first); applied across the whole hit set before pagination. |

An empty `q` is still a search for validation and metering: filter values, the
library scope and `search_path` are checked first (invalid values answer `400`, a
missing library or directory `404` as above), and the call counts against the
per-user search rate limit. The response is then an empty `200` result with
`total` 0; only a non-empty `q` queries the index.

**Response `200`**

```json
{
  "results": [
    {
      "repo_id": "…",
      "repo_name": "Docs",
      "name": "notes.txt",
      "oid": "…",
      "last_modified": 1760000000,
      "mtime": 1760000000,
      "fullpath": "/notes.txt",
      "size": 1204,
      "is_dir": false,
      "dir_url": "/libraries/<repo_id>/files/",
      "content_highlight": "",
      "name_highlight": "<mark>notes</mark>.txt",
      "match_type": "filename",
      "repo_type": "mine",
      "thumbnail_url": "",
      "open_url": "/libraries/<repo_id>/files/notes.txt",
      "breadcrumbs": [
        { "name": "Docs", "url": "/libraries/<repo_id>/files/" }
      ],
      "repo_owner_email": "owner@example.com",
      "repo_owner_name": "Owner",
      "repo_owner_contact_email": "owner@example.com"
    }
  ],
  "total": 1,
  "has_more": false,
  "total_capped": false,
  "facets": {
    "libraries": [
      { "repo_id": "…", "name": "Docs", "count": 1 }
    ],
    "file_types": [
      { "kind": "text", "count": 1 },
      { "kind": "document", "count": 0 },
      { "kind": "image", "count": 0 },
      { "kind": "video", "count": 0 },
      { "kind": "audio", "count": 0 },
      { "kind": "pdf", "count": 0 }
    ]
  }
}
```

Both `last_modified` and `mtime` are emitted because the desktop client reads the
former and iOS the latter. Requires `search.read`. Rate limited per user per
minute (`auth.search_max_per_minute`).

`repo_type` is `mine`, `shared` or `public`; `thumbnail_url` is the thumbnail
endpoint for a still image and empty otherwise; the owner fields let a client
show who shared the library. With `with_permission=true` each result also
carries `permission`.

`name_highlight` is the file name with the matching terms in `<mark>`, or empty
when no term matched; `match_type` is `filename`, `content`, `tag` or
`approximate`. `approximate` means the exact query missed and the result was recalled through
OCR-tolerant matching (bigram overlap or one-edit matching).
`total_capped` is true when the shared 200-hit budget was reached, so `total` is
then a lower bound.

`open_url` opens the file itself (the folder for a directory). `breadcrumbs`
walks from the library root to the result's parent folder, and every segment
carries its own URL. `facets.libraries` and `facets.file_types` are the counts
for the filter rail: the former follows hit order (the best hit's library first
under relevance), the latter uses the six fixed categories (`text`, `document`,
`image`, `video`, `audio`, `pdf`). Both facets are computed over the whole hit
set before pagination.

**Seafile** — same route and envelope, and the filters above are applied. Group
shares do not exist, so `search_repo=group` is an empty result; folder-level
permissions are not modelled, so the library permission is the result
permission. The shared 200-hit budget still bounds `total`.

## Search files by name in a library {#get-api-v2-1-search-file}

`GET /api/v2.1/search-file/?repo_id=<id>&q=<text>`

Filename-only search inside one library, in the shape the mobile clients parse.

**Response `200`**

```json
{ "data": [{ "path": "/notes.txt", "size": 1204, "mtime": "2026-10-24T09:00:00+00:00", "type": "file" }] }
```

Folders come first, then files, each by modification time descending. `type` is
`file` or `folder`. Requires `search.read` and the library must be inside the
credential's scope.

The path is registered with and without a trailing slash, because iOS sends the
former and Android the latter.

**Seafile** — same route and shape, but Nanofile caps the result at the shared
200-hit budget; upstream walks the whole tree.

## Search suggestions {#get-api-search-suggest}

`GET /api/search/suggest/?q=<text>&repo_id=<id>&limit=<n>`

Filename suggestions for the Web UI search box. This is a Nanofile-only endpoint:
it reads the filename field only, never content, and is safe to call from a
debounced keystroke.

**Response `200`**

```json
{
  "suggestions": [
    {
      "text": "notes.txt",
      "kind": "file",
      "repo_id": "…",
      "repo_name": "Docs",
      "fullpath": "/notes.txt"
    }
  ]
}
```

`kind` is `file` or `folder`. The optional `repo_id` narrows the suggestions to one
library and is checked like a normal search (missing library `404`, no permission
`403`). Requires `search.read` and is rate limited per user with the other search
calls.

## Update a file's indexed text {#post-api2-index-file-text}

`POST /api/index-file-text/`

Sets the full-text index content for one file, bypassing extraction. For
conversion services.

**Body** (JSON) — `{"repo_id": "…", "path": "/a.pdf", "text": "…"}`.

**Response `200`** — `{"status": "ok"}`. Library owner or administrator only;
requires `search.write` and full-text indexing enabled.

**Nanofile** — this route is served under `/api/`; it is not part of Seafile's API.

## Read a file's indexed text {#get-api2-repos-repo-id-file-index-text}

`GET /api/repos/{repo_id}/file/index-text/?p=<path>`

**Response `200`**

```json
{ "content": "…" }
```

```json
{ "content": null }
```

`content` is `null` when the file is not indexed. Requires `file.read` and
full-text indexing enabled.

**Nanofile** — this route is served under `/api/`; it is not part of Seafile's API.

## Reindex a file {#post-api2-repos-repo-id-file-reindex}

`POST /api/repos/{repo_id}/file/reindex/`

Reindexes one file synchronously.

**Body** (JSON) — `{"p": "/notes.txt"}`.

**Response `200`** — `{"status": "ok", "indexed": true}`. Requires write
permission on the library plus `search.reindex`; library owner or administrator
is not required.

**Nanofile** — this route is served under `/api/`; it is not part of Seafile's API.

## Rebuild a library's index {#post-api2-reindex}

`POST /api/reindex/`

Starts a background full-text rebuild.

**Body** (JSON) — `{"repo_id": "…"}`.

**Response `200`** — `{"status": "ok", "task_id": "…"}`. Owner or administrator
only; requires `search.reindex`. One rebuild per library at a time: submitting a
second one while the first is still queued or running answers `409`. The request
is rate limited per user per hour (`auth.reindex_max_per_hour`); exceeding it
answers `429`. A rebuild re-reads every file in the library, so text injected
with `POST /api/index-file-text/` is replaced by the extractor's output; use the
per-file reindex route to refresh one file without dropping that text.

**Nanofile** — this route is served under `/api/`; it is not part of Seafile's API.

## Reindex progress {#get-api2-reindex-progress}

`GET /api/reindex-progress/?task_id=<id>`

**Response `200`**

```json
{
  "state": "failed",
  "repo_id": "…",
  "done_count": 0,
  "total": 10,
  "indexed": 0,
  "skipped": 0,
  "error": "reindex interrupted by a server restart",
  "finished_at": 1760000000,
  "creator_id": 7
}
```

```json
{
  "state": "running",
  "repo_id": "…",
  "done_count": 4,
  "total": 10,
  "indexed": 0,
  "skipped": 0,
  "error": null,
  "finished_at": null,
  "creator_id": 7
}
```

`state` is `running`, `completed` or `failed`. `indexed` and `skipped` are
filled in when the run completes; while it is running or after a failure both
are `0`. `error` is `null` unless the task failed, and `finished_at` is `null`
until it ends, so a `running` task shows both as `null`; when the task ended,
`finished_at` is a Unix timestamp. Only the
task's creator or an administrator can read it; others get `404`. Requires
`search.reindex`.

**Nanofile** — this route is served under `/api/`; it is not part of Seafile's API.

**Seafile** — metadata config, tags, tag files, file tags, records and
related-users are the documented upstream routes. The metadata *views*, columns,
tag links, tag merge, the Seafile OCR endpoints and face-recognition endpoints
are not implemented. Nanofile's optional `[ocr]` feature feeds its own full-text
index and is not this API. The search endpoints match the reference; the indexing
controls are Nanofile's own `/api/` routes.
