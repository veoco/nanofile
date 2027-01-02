# WebDAV

Mount a library as a network drive. The implementation is a minimal WebDAV
provider aimed at the clients Windows, macOS, davfs2/gvfs and mobile apps use;
it is not a general-purpose WebDAV server.

Source: `server/src/webdav/`; tests: `server/tests/webdav_test.rs`.

## Endpoint

```
/dav/{repo_id}/
/dav/{repo_id}/{path}
```

The library root is `/dav/{repo_id}/`; `{path}` is the path inside the library,
percent-encoded per segment. The official Seafile WebDAV extension uses
`/seafdav`; Nanofile uses `/dav` and the library id in the path, so every address
is self-contained.

## Authentication

HTTP Basic: the username is the account's **email** and the password is a
**WebDAV API key**, created under *Settings → API keys* with a WebDAV preset.
This differs from Seafile, where the password is the account password: Nanofile
keys are scoped (`webdav.read` for a read-only mount, `webdav.read` +
`webdav.write` for read-write) and can be revoked independently.

A failed request answers `401` with
`WWW-Authenticate: Basic realm="nanofile webdav"`; repeated failures from one
address are throttled (`429`). Requests
are refused with `403` when `server.webdav_enabled` is off or when the library is
encrypted — WebDAV has no way to carry the library password.

## Methods

| Method | Behaviour |
| --- | --- |
| `OPTIONS` | `200`, `DAV: 1, 2`, `Allow: OPTIONS, GET, HEAD, PUT, MKCOL, DELETE, PROPFIND, PROPPATCH, MOVE, COPY, LOCK, UNLOCK`. |
| `PROPFIND` | `207 Multi-Status` listing the resource and, with a depth, its descendants. |
| `GET` | File bytes; `405` for a collection. |
| `HEAD` | The same headers as `GET`, no body. |
| `PUT` | Creates or replaces a file (`201` created, `204` replaced). |
| `MKCOL` | Creates a directory (`201`); `405` if it exists, `409` if the parent is missing. |
| `DELETE` | Removes a file or a directory tree (`204`). |
| `MOVE` | Moves inside the library (`201` created, `204` replaced). |
| `COPY` | Copies inside the library (`201` created, `204` replaced). |
| `PROPPATCH` | Accepted and answered `207` with an empty result; no property is stored. |
| `LOCK` | Accepted, answers `200` with a generated `opaquelocktoken`; WebDAV lock tokens are not stored and do not block requests. Seafile file locks are enforced separately (see below). |
| `UNLOCK` | `204`. |

Write methods require the key's `webdav.write` capability and `rw` permission on
the library; they answer `403` otherwise.

Errors distinguish the common failure modes instead of mapping everything to
`500`: a path locked by another account is `423` on `PUT`/`DELETE`/`MOVE`/`COPY`,
a missing source is `404`, a self/ancestor/subtree destination or a forbidden
operation is `403`, an invalid `Depth`/request is `400`, a missing or non-directory
parent (and a commit conflict) is `409`, and quota exhaustion is `507`.

## PROPFIND

The request body may be empty, `<D:propfind><D:allprop/></D:propfind>`,
`<D:propname/>`, or a `<D:prop>` selection. The server always returns the same
fixed property set; a `<D:prop>` selection does not trim it:

| Property | On | Value |
| --- | --- | --- |
| `D:resourcetype` | every resource | `<D:collection/>` for directories, empty for files |
| `D:displayname` | every resource | The library name for the root, otherwise the entry name |
| `D:getcontentlength` | files | Size in bytes; **absent for collections** |
| `D:getlastmodified` | every resource | RFC 1123 date |
| `D:getetag` | files | The FS object id, quoted — the same value `GET` returns in `ETag` |
| `D:supportedlock` | every resource | Empty element |
| `D:lockdiscovery` | every resource | Empty element |

`Depth` accepts `0`, `1` and `infinity` (the default). `Depth: infinity` on a
file is a `400`. A listing whose result would exceed
`server.max_propfind_entries` (default 100,000) is refused rather than truncated:
`403` with the RFC 4918 precondition body
`<D:error xmlns:D="DAV:"><D:propfind-finite-depth/></D:error>`, which tells the
client to retry shallower. This matches seafdav when infinite depth is disabled.

`href` values are absolute paths (`/dav/{repo_id}/…`), percent-encoded, with a
trailing slash on collections.

## GET and HEAD

The response carries a strong `ETag: "<fs_id>"`, the MIME type inferred from the
name, `Cache-Control: private, no-cache`, and the file bytes. A single
`Range` is honoured (the reply is `206` with `Content-Range`); an unsatisfiable
range on a non-empty file answers `416` with `Content-Range: bytes */<size>`, while
a zero-length file stays `200`. `If-None-Match` is evaluated before `Range`, so a
matching validator answers `304` even when a range was requested. `If-Range` keeps
the range only for a matching strong `ETag`: a weak `W/` validator or a date is a
non-match and returns the full `200` body without `Content-Range`. `HEAD` returns
the same headers without a body.

## PUT

The body is streamed into blocks as it arrives. The target's parent must exist
(`409` otherwise); an existing file is replaced, and `201` vs `204` says whether
the resource existed. A replaced file is not added to the file trash; earlier
versions remain in the library's history. The write respects Seafile file locks:
if another account holds a lock on the target, `PUT` answers `423` and the
existing file is left unchanged. `DELETE` answers `423` for the same condition.
WebDAV `LOCK` tokens are not part of this check (they are no-op compatibility
tokens). There is no `If-Match`/`If-Unmodified-Since` implementation.

## MOVE and COPY

`Destination` names the target (`/dav/{repo_id}/{path}`; an absolute URL is
accepted). The destination must be inside the same library (`403` otherwise) and
its parent must exist (`409`). `Overwrite: F` on an existing destination answers
`412`; the default `T` replaces it. The source must exist (`404`). A destination
that is the source itself, an ancestor of the source, or inside a directory being
moved/copied is refused with `403` before anything is changed. A lock on the
source or on an existing target is refused with `423`.

An overwriting MOVE or COPY replaces the destination in one commit: the target is
swapped atomically, and if source or target validation fails the current tree is
unchanged. A replaced destination is not added to the file trash; its content
stays in the library's commit history.

MOVE and COPY operate on whole trees. For a collection only `Depth: infinity` is
accepted; `Depth: 0`, `Depth: 1` and any other value answer `400`. For a file,
`Depth: 0` and `Depth: infinity` are accepted and anything else answers `400`.

A MOVE carries the source's path-keyed attachments — stars, tags, metadata
records and people-tag scan state — to the destination. A COPY starts without
them, and a replaced destination never passes its old attachments to the new
entry. A PUT that replaces a file at the same path keeps that path's attachments.

A same-library `COPY` is a reference copy: the new dirent points at the source's
`fs_id`, so blocks are shared, not duplicated.

## Known limitations

No `PROPPATCH` storage, no enforcement of WebDAV `LOCK` tokens, no
`If-Match`/`If-Modified-Since`, no `REPORT`, and no ACL properties. Seafile file
locks (created through sync or REST) are enforced on `PUT`/`DELETE`/`MOVE`/`COPY`.
Encrypted libraries are not served at all. These are listed on the
[compatibility page](/reference/api/compatibility#webdav).
