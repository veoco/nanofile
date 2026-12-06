// Static configuration for the OpenAPI document generator.
//
// This module is dependency-free on purpose: `npm run check` runs the generator
// before `npm ci`, so only Node built-ins and sibling modules may be imported.

import { readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), '..', '..', '..')

/** The VitePress `base` setting, as an absolute path with a trailing slash. */
export function readSiteBase() {
  const config = readFileSync(join(repoRoot, 'docs', '.vitepress', 'config.mts'), 'utf8')
  const match = /^\s*base:\s*'([^']+)'/m.exec(config)
  if (match) return match[1].replace(/\/?$/, '/')
  // A base written in another quoting style would silently generate root-based
  // links; fail instead of guessing.
  if (/^\s*base\s*:/m.test(config)) {
    throw new Error("openapi: docs/.vitepress/config.mts must spell base as base: '/path/'")
  }
  return '/'
}

// The namespaces the interactive reference covers. Everything else the server
// serves (the sync protocol, WebDAV, the notification WebSocket and the
// transfer URLs) has hand-written pages and no OpenAPI representation.
export const API_PREFIXES = ['/api2/', '/api/v2.1/', '/api/']

// The one classified route outside the API namespaces: the web UI's file
// content endpoint accepts API keys, so `capability::route_inventory()` has to
// classify it and the interactive reference includes it.
export const EXTRA_PATHS = ['/repos/{repo_id}/files/{path}']

// Operations classified as `RouteAccess::Public` in
// `server/src/domain/capability.rs`. `server/tests/openapi_spec_test.rs`
// asserts this list against `required_access`, so a drift fails the test
// instead of shipping a wrong security requirement.
export const PUBLIC_OPERATIONS = [
  'POST /api2/auth-token/',
  'GET /api2/ping/',
  'GET /api2/server-info/',
  'POST /api2/device-wiped/',
  'POST /api2/client-sso-link/',
  'GET /api2/client-sso-link/{token}/',
  'GET /api/v2.1/upload-links/{token}/upload/',
]

// Operations classified as `RouteAccess::SessionOnly`: a browser session may
// call them, an API key may not (a key that could mint keys could widen its own
// access).
export const SESSION_ONLY_OPERATIONS = [
  'POST /api2/logout-device/',
  'POST /api2/client-login/',
  'GET /api/keys/catalog/',
  'GET /api/keys/',
  'POST /api/keys/',
  'GET /api/keys/{id}/',
  'PUT /api/keys/{id}/',
  'DELETE /api/keys/{id}/',
]

// Operations that answer with bytes instead of JSON. They keep their security
// requirement but are marked as not runnable from the playground.
export const BINARY_OPERATIONS = [
  'GET /api2/repos/{repo_id}/file/revision/',
  'GET /api2/repos/{repo_id}/thumbnail/',
  'GET /repos/{repo_id}/files/{path}',
]

// POST/PUT routes that take no request body: the credential is the request
// itself, the parameters ride on the query string, or the handler only acts on
// the route. The interactive page must not show a request-body schema for them.
export const BODYLESS_OPERATIONS = [
  'POST /api2/client-login/',
  'POST /api2/client-sso-link/',
  'POST /api2/default-repo/',
  'POST /api2/logout-device/',
  'PUT /api/v2.1/repos/{repo_id}/metadata/tags-status/',
]

// Routes whose success response has no body at all: the handler answers a bare
// status. The page keeps the status description but must not claim a JSON body.
export const EMPTY_RESPONSE_OPERATIONS = ['POST /api2/repos/{repo_id}/fileops/delete/']

// One tag per source file under `docs/openapi/<locale>/`. The description
// renders at the top of the tag's group in the interactive reference, so it
// carries the topic summary the old per-topic page used to have. Links are
// rewritten by `lib.mjs` before they reach the document.
export const TAGS = {
  authentication: {
    en: {
      name: 'Authentication',
      description:
        'Sign in, mint tokens and discard them. The credential model — account tokens, ' +
        'sessions, API keys and sync tokens — is explained in ' +
        '[Authentication and credentials](/reference/api/authentication).',
    },
    zh: {
      name: '认证',
      description:
        '登录、获取与注销令牌。账户令牌、会话、API 密钥与同步令牌这套凭据模型见' +
        '[认证与凭据](/zh/reference/api/authentication)。',
    },
  },
  'api-keys': {
    en: {
      name: 'API keys and credentials',
      description:
        'Scoped API keys and the inventory of everything long-lived an account holds. ' +
        'Key management is session-only: an API key can never mint or read another key. ' +
        'The capability list and presets are in ' +
        '[Authentication and credentials](/reference/api/authentication#capabilities).',
    },
    zh: {
      name: 'API 密钥与凭据',
      description:
        '带能力与资料库范围的 API 密钥，以及账号持有的全部长期凭据。密钥管理只接受会话：' +
        'API 密钥不能创建或读取其他密钥。能力清单与预设见' +
        '[认证与凭据](/zh/reference/api/authentication#capabilities)。',
    },
  },
  accounts: {
    en: {
      name: 'Accounts and administration',
      description:
        "The authenticated account's own profile and avatars, the small administrator user " +
        'surface, and the public server-information endpoints.',
    },
    zh: {
      name: '账号与管理',
      description: '账号自身的资料与头像、管理员用户接口，以及公开的服务器信息接口。',
    },
  },
  libraries: {
    en: {
      name: 'Libraries',
      description:
        "Libraries (Seafile's `repo`) are the top-level trees users sync and share: create, " +
        'inspect and delete them, mint their transfer links, and set the password of an ' +
        'encrypted library. Directory and file contents are tagged under ' +
        '**Directories** and **Files and batch operations**.',
    },
    zh: {
      name: '资料库',
      description:
        '资料库（Seafile 的 `repo`）是用户同步与分享的顶层目录树：创建、查看、删除，' +
        '签发传输链接，以及设置加密库的密码。目录与文件内容见 **目录** 与 **文件与批量操作**。',
    },
  },
  directories: {
    en: {
      name: 'Directories',
      description:
        'Walk, create, rename, move, promote and delete directories. Listings are where the ' +
        'Seafile clients are most sensitive: the legacy response carries an `oid` and a ' +
        '`dir_perm` header and every entry carries the caller\'s `permission`; see ' +
        '[Seafile compatibility](/dev/protocol#listing-responses).',
    },
    zh: {
      name: '目录',
      description:
        '遍历、创建、重命名、移动、提升与删除目录。目录列表是 Seafile 客户端最敏感之处：' +
        '旧接口的响应带 `oid` 与 `dir_perm` 头，每个条目带调用者的 `permission`，' +
        '原因见[与 Seafile 的兼容性](/zh/dev/protocol#listing-responses)。',
    },
  },
  files: {
    en: {
      name: 'Files and batch operations',
      description:
        'File metadata, single-file operations, the batch copy/move/delete APIs and the ' +
        'asynchronous task endpoints. Uploading and downloading bytes is on ' +
        '[Transfer URLs](/reference/api/transfers).',
    },
    zh: {
      name: '文件与批量操作',
      description:
        '文件元数据、单文件操作、批量复制/移动/删除接口与异步任务接口。' +
        '字节的上传与下载见[传输 URL](/zh/reference/api/transfers)。',
    },
  },
  transfers: {
    en: {
      name: 'Uploads and downloads',
      description:
        'The REST operations behind moving bytes: block downloads, resumable-upload state and ' +
        'the ZIP archive task. The capability URLs those operations hand out — `/files/`, ' +
        '`/blks/`, `/upload-api/` and the rest — are a protocol of their own, documented in ' +
        '[Transfer URLs](/reference/api/transfers).',
    },
    zh: {
      name: '上传与下载',
      description:
        '传输字节背后的 REST 接口：块下载、断点续传状态与 ZIP 归档任务。' +
        '这些接口签发的 capability URL（`/files/`、`/blks/`、`/upload-api/` 等）' +
        '属于另一套协议，见[传输 URL](/zh/reference/api/transfers)。',
    },
  },
  history: {
    en: {
      name: 'History, revisions and trash',
      description:
        "A file's version history and revision download, plus the two trash APIs: seahub's " +
        'cursor-based `/trash/` and the paged `/trash2/`.',
    },
    zh: {
      name: '历史、版本与回收站',
      description:
        '文件的版本历史与版本下载，以及两套回收站接口：seahub 的游标式 `/trash/` 与分页的 `/trash2/`。',
    },
  },
  sharing: {
    en: {
      name: 'Sharing',
      description:
        'Share links, upload links, administrator-managed library sharing, starring and the ' +
        'activity feed. Nanofile has no groups: the group routes are stateless stubs the ' +
        'official clients need on their load paths.',
    },
    zh: {
      name: '分享',
      description:
        '分享链接、上传链接、管理员维护的资料库共享、收藏与活动流。' +
        'Nanofile 没有群组：群组接口是官方客户端加载链路上的无状态桩。',
    },
  },
  metadata: {
    en: {
      name: 'Metadata and search',
      description:
        "Seafile's metadata service as Nanofile implements it, the tag endpoints, the two " +
        'search APIs and the indexing controls. Metadata is a Seafile Pro feature upstream; ' +
        'here it is always available and stores only tags and per-file key/value records.',
    },
    zh: {
      name: '元数据与搜索',
      description:
        'Nanofile 实现的 Seafile 元数据服务、标签接口、两套搜索接口与索引控制。' +
        '元数据在上游是 Pro 功能；这里始终可用，只存标签与单文件的键值记录。',
    },
  },
}

// The pages that stay published under `docs/reference/api/`, keyed by the
// source file name a link may name (`transfer` links point here). `''` is the
// overview page and `interactive` the all-operations page.
export const PUBLISHED_PAGES = new Set([
  '',
  'interactive',
  'authentication',
  'compatibility',
  'notification',
  'sync',
  'transfers',
  'webdav',
])

// A link that names a deleted page but keeps its own meaning: the target page
// for a bare `(/reference/api/<page>)` link.
export const PAGE_ALIASES = {
  'api-keys': 'authentication',
}

// Links whose anchor is not an operation id and does not live on a published
// page. The value names the published destination.
export const ANCHOR_ALIASES = {
  // Moved to the overview: the sharing model is a concept, not one operation.
  'library-sharing': { page: '' },
}

export const INFO = {
  en: {
    title: 'Nanofile API',
    description:
      'Every classified REST endpoint this server serves on `/api2/`, `/api/v2.1/` and `/api/` — ' +
      'the surface an API key or an account token can call. The sync protocol, WebDAV, the ' +
      'notification WebSocket and the transfer URLs are documented separately in the reference.',
  },
  zh: {
    title: 'Nanofile API',
    description:
      '本服务器在 `/api2/`、`/api/v2.1/` 与 `/api/` 上提供的、全部经过能力表分类的 REST 接口，' +
      '即 API 密钥或账户令牌可以调用的表面。同步协议、WebDAV、通知 WebSocket 与传输 URL ' +
      '在参考区的其他页面单独说明。',
  },
}

export const SERVERS = {
  en: [
    {
      url: 'http://127.0.0.1:8082',
      description:
        'A Nanofile instance on this machine. Change the URL in the playground to test another one.',
    },
  ],
  zh: [
    {
      url: 'http://127.0.0.1:8082',
      description: '本机上的 Nanofile 实例。在 Playground 里改成其他地址即可测试别的实例。',
    },
  ],
}

// Strings the generated responses reuse. `statuses` names the status codes the
// prose documents explicitly; a code outside the table falls back to the
// success/error wording by class.
export const L10N = {
  en: {
    success: 'Successful response.',
    binary: 'The file content, streamed as bytes.',
    authRequired: 'Missing or invalid credentials.',
    permissionDenied: 'The credential lacks the capability or library permission this call needs.',
    badRequest: 'The request is malformed or names a value the server rejects.',
    notFound: 'The library, file or entry does not exist.',
    errorResponse: 'Error response.',
    responseHeader: 'Response header.',
    pathParameter: 'Path parameter.',
    queryParameter: 'Query parameter.',
    oneOf: (values) => `One of: ${values.map((value) => `\`${value}\``).join(', ')}.`,
    requestBody: 'The request body; its fields are described above.',
    statuses: {
      304: 'Not modified; the request validator still matches.',
      400: 'The request is malformed or names a value the server rejects.',
      401: 'Missing or invalid credentials.',
      403: 'The credential lacks the capability or library permission this call needs.',
      404: 'The library, file or entry does not exist.',
      409: 'Conflict with the current state of the library or entry.',
      413: 'The request body exceeds the configured limit.',
      416: 'The requested range cannot be satisfied.',
      423: 'The file is locked by another account.',
      429: 'Rate limited; retry later.',
      440: "Seafile: the library's password is required.",
      441: "Seafile: the library's password hash (`magic`) is required.",
      442: 'Seafile: the uploaded entry exceeds the size limit.',
      443: 'Seafile: the storage quota is exceeded.',
      444: 'Seafile: the library was deleted.',
      445: 'Seafile: the library is corrupted.',
      446: 'Seafile: blocks are missing for an uploaded file.',
      500: 'Internal error.',
      503: 'Temporarily unavailable: the notification connection limit is reached.',
      520: 'Seafile: the operation failed.',
    },
  },
  zh: {
    success: '成功响应。',
    binary: '文件内容，以字节流返回。',
    authRequired: '缺少凭据或凭据无效。',
    permissionDenied: '凭据缺少该接口所需的能力或资料库权限。',
    badRequest: '请求格式错误，或引用了服务器不接受的值。',
    notFound: '资料库、文件或条目不存在。',
    errorResponse: '错误响应。',
    responseHeader: '响应头。',
    pathParameter: '路径参数。',
    queryParameter: '查询参数。',
    oneOf: (values) => `取值之一：${values.map((value) => `\`${value}\``).join('、')}。`,
    requestBody: '请求体；字段说明见接口描述。',
    statuses: {
      304: '未修改，请求的校验值仍然匹配。',
      400: '请求格式错误，或引用了服务器不接受的值。',
      401: '缺少凭据或凭据无效。',
      403: '凭据缺少该接口所需的能力或资料库权限。',
      404: '资料库、文件或条目不存在。',
      409: '与资料库或条目的当前状态冲突。',
      413: '请求体超过配置的上限。',
      416: '请求的范围无法满足。',
      423: '文件被其他账号锁定。',
      429: '被限流，请稍后重试。',
      440: 'Seafile：需要资料库密码。',
      441: 'Seafile：需要资料库密码哈希（`magic`）。',
      442: 'Seafile：上传的条目超过大小限制。',
      443: 'Seafile：超过存储配额。',
      444: 'Seafile：资料库已删除。',
      445: 'Seafile：资料库已损坏。',
      446: 'Seafile：上传的文件缺少块。',
      500: '内部错误。',
      503: '暂时不可用：通知连接数达到上限。',
      520: 'Seafile：操作失败。',
    },
  },
}
