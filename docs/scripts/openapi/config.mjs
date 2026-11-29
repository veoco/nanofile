// Static configuration for the OpenAPI document generator.
//
// This module is dependency-free on purpose: `npm run check` runs the generator
// before `npm ci`, so only Node built-ins and sibling modules may be imported.

import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');

/** The VitePress `base` setting, as an absolute path with a trailing slash. */
export function readSiteBase() {
  const config = readFileSync(join(repoRoot, 'docs', '.vitepress', 'config.mts'), 'utf8');
  const match = /^\s*base:\s*'([^']+)'/m.exec(config);
  return match ? match[1].replace(/\/?$/, '/') : '/';
}

// The namespaces the interactive reference covers. Everything else the server
// serves (the sync protocol, WebDAV, the notification WebSocket and the
// transfer URLs) has hand-written pages and no OpenAPI representation.
export const API_PREFIXES = ['/api2/', '/api/v2.1/', '/api/'];

// The one classified route outside the API namespaces: the web UI's file
// content endpoint accepts API keys, so `capability::route_inventory()` has to
// classify it and the interactive reference includes it.
export const EXTRA_PATHS = ['/repos/{repo_id}/files/{path}'];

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
  'GET /api/transfers/blks/{token}/{file_id}/{block_id}',
];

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
];

// Operations that answer with bytes instead of JSON. They keep their security
// requirement but are marked as not runnable from the playground.
export const BINARY_OPERATIONS = [
  'GET /api2/avatars/user/{email}/resized/{size}/',
  'GET /api2/repos/{repo_id}/file/revision/',
  'GET /repos/{repo_id}/files/{path}',
  'GET /api/transfers/blks/{token}/{file_id}/{block_id}',
];

// One tag per reference page, so the interactive reference groups operations
// the same way the hand-written reference does.
export const PAGE_TAGS = {
  authentication: {
    en: { name: 'Authentication', description: 'Sign in, mint tokens and manage client logins.' },
    zh: { name: '认证', description: '登录、获取令牌与管理客户端登录。' },
  },
  'api-keys': {
    en: {
      name: 'API keys and credentials',
      description: 'Scoped API keys and the account credential inventory.',
    },
    zh: { name: 'API 密钥与凭据', description: '带能力与资料库范围的 API 密钥，以及账号凭据清单。' },
  },
  accounts: {
    en: { name: 'Accounts and administration', description: 'Account information and the administrator user API.' },
    zh: { name: '账号与管理', description: '账号信息与管理员用户接口。' },
  },
  libraries: {
    en: { name: 'Libraries', description: 'Create, inspect and manage libraries.' },
    zh: { name: '资料库', description: '创建、查看与管理资料库。' },
  },
  directories: {
    en: { name: 'Directories', description: 'Walk, create, rename and delete directories.' },
    zh: { name: '目录', description: '遍历、创建、重命名与删除目录。' },
  },
  files: {
    en: {
      name: 'Files and batch operations',
      description: 'File metadata, single-file operations and batch jobs.',
    },
    zh: { name: '文件与批量操作', description: '文件元数据、单文件操作与批量任务。' },
  },
  transfers: {
    en: { name: 'Uploads and downloads', description: 'The URLs the API hands out for moving bytes.' },
    zh: { name: '上传与下载', description: 'API 返回的、用于传输字节的 URL。' },
  },
  history: {
    en: {
      name: 'History, revisions and trash',
      description: 'Commits, file history, revisions and deleted content.',
    },
    zh: { name: '历史、版本与回收站', description: '提交、文件历史、版本与已删除内容。' },
  },
  sharing: {
    en: { name: 'Sharing', description: 'Share links, upload links and library sharing.' },
    zh: { name: '分享', description: '分享链接、上传链接与资料库共享。' },
  },
  metadata: {
    en: { name: 'Metadata and search', description: 'Tags, metadata records, search and the full-text index.' },
    zh: { name: '元数据与搜索', description: '标签、元数据记录、搜索与全文索引。' },
  },
};

export const INFO = {
  en: {
    title: 'Nanofile API',
    description:
      'Every REST endpoint this server serves on `/api2/`, `/api/v2.1/` and `/api/`. ' +
      'The sync protocol, WebDAV and the notification WebSocket are documented separately.',
  },
  zh: {
    title: 'Nanofile API',
    description:
      '本服务器在 `/api2/`、`/api/v2.1/` 与 `/api/` 上提供的全部 REST 接口。' +
      '同步协议、WebDAV 与通知 WebSocket 另有文档。',
  },
};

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
};

// Strings the generated descriptions and response summaries reuse.
export const L10N = {
  en: {
    success: 'Successful response.',
    binary: 'The file content, streamed as bytes.',
    authRequired: 'Missing or invalid credentials.',
    permissionDenied: 'The credential lacks the capability or library permission this call needs.',
    badRequest: 'The request is malformed or names a value the server rejects.',
    notFound: 'The library, file or entry does not exist.',
    pathParameter: 'Path parameter.',
    queryParameter: 'Query parameter.',
    requestBody: 'The request body; see the endpoint reference for its fields.',
    seeReference: 'See the endpoint reference for the full description.',
    fullReference: 'Full reference',
  },
  zh: {
    success: '成功响应。',
    binary: '文件内容，以字节流返回。',
    authRequired: '缺少凭据或凭据无效。',
    permissionDenied: '凭据缺少该接口所需的能力或资料库权限。',
    badRequest: '请求格式错误，或引用了服务器不接受的值。',
    notFound: '资料库、文件或条目不存在。',
    pathParameter: '路径参数。',
    queryParameter: '查询参数。',
    requestBody: '请求体；字段说明见对应的参考页。',
    seeReference: '完整说明见对应的参考页。',
    fullReference: '完整参考',
  },
};
