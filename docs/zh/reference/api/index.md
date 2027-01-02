---
description: Nanofile 提供的全部 HTTP 接口面、它遵循的约定，以及接口参考放在哪里。
---

# API 参考

Nanofile 讲 Seafile 的线上格式——Seafile 客户端所理解的请求与响应形状、状态码与协议消息。本节覆盖服务器提供的全部 HTTP 接口面：

- `/api2/` 与 `/api/v2.1/` 上的 **REST API**，官方桌面端、移动端与同步客户端在用；
- Nanofile 自有的 **`/api/` 命名空间**，Seafile 没有这部分：API 密钥、凭据清单、EXIF 元数据与搜索索引控制；
- **同步协议**、**WebDAV**、**通知 WebSocket** 与**传输 URL**，它们各自单独成页，因为它们是协议而不是 REST 资源。

REST 接口只描述一次，形式是一份 OpenAPI 3.1 契约。[交互式参考](/zh/reference/api/interactive) 渲染这份文档：按主题分组，每个接口都带一个向自选服务器发真实请求的 Playground。每个接口还各自有一页——侧边栏里的 **API 接口** 分组——承载同样的描述、所需能力、参数、响应与 Playground。文档本身可以从 [`openapi.json`](/openapi.json)（英文）与 [`openapi.zh.json`](/openapi.zh.json)（中文）下载。

[与 Seafile 的兼容性](/zh/reference/api/compatibility) 是与官方 Seafile API 参考的逐接口对照：哪些一致、哪些有差异、哪些上游接口本服务器没有实现。

## 接口面

| 前缀 | 用途 |
| --- | --- |
| `/api2/` | 旧版 Seafile REST API。官方桌面端与移动端客户端仍大量使用。 |
| `/api/v2.1/` | 较新的 REST API，网页界面与移动端使用。 |
| `/api/` | Nanofile 自有 API —— API 密钥、凭据清单、搜索/索引控制、EXIF 与资料库可见性。不属于 Seafile 的 API。 |
| `/seafhttp/` | 客户端守护进程与服务器之间的同步协议，见 [同步协议](/zh/reference/api/sync)。 |
| `/dav/{repo_id}/` | WebDAV，见 [WebDAV](/zh/reference/api/webdav)。 |
| `/notification` | 客户端订阅资料库更新的 WebSocket，见 [通知 WebSocket](/zh/reference/api/notification)。 |
| `/files/`、`/blks/`、`/upload-api/`、`/upload-aj/`、`/upload-blks-api/`、`/upload-raw-blks-api/`、`/update-api/`、`/update-aj/`、`/update-blks-api/`、`/zip/`、`/repos/{repo_id}/files/` | 字节传输。API 返回这些 URL，网页界面也直接调用；见 [传输 URL](/zh/reference/api/transfers)。 |
| `/health` | 运行状态探针，返回 `200` 与进程代号头。不属于 API，也不在 OpenAPI 文档里。 |

`GET /api2/server-info/` 返回本服务器对外声明的 Seafile 版本（`server.version`，默认 `8.0.0`）。客户端据此裁剪功能；本参考描述服务器实际提供的路由，而不只是该版本号所暗示的那些路由。

### 公开页面

分享链接的 `link` 字段指向 HTML 页面而非 API 接口：

| URL | 提供什么 |
| --- | --- |
| `/f/{token}` | 被分享文件的预览与下载页。`POST` 提交密码表单。 |
| `/d/{token}` | 被分享目录的列表页。`POST` 提交密码表单。 |
| `/d/{token}/files/{path}` | 被分享目录中的单个文件。 |
| `/u/{token}` | 上传链接的匿名上传页。`POST` 上传（带密码表单）。 |

这些页面面向浏览器；API 客户端使用 **分享** 分组下的分享链接与上传链接接口。

## 认证 {#authentication}

除标注为公开的接口外，每个 REST 接口都要求以下四种凭据之一。WebDAV 用 HTTP Basic（账号邮箱加 WebDAV API 密钥，见 [WebDAV](/zh/reference/api/webdav)），`/notification/events` 用签名的事件 JWT（见 [通知 WebSocket](/zh/reference/api/notification)）。

| 凭据 | 发送方式 | 适用范围 |
| --- | --- | --- |
| 账号令牌 | `Authorization: Bearer <token>`；也接受旧式 `Authorization: Token <token>` | 全部 `/api2/`、`/api/v2.1/` 与 `/api/` 接口 |
| 会话 Cookie | 在 `/accounts/login/` 登录后设置的 `seahub-session`；改变状态的请求还需 `X-CSRFToken`，值来自 `sfcsrftoken` Cookie | 同样的 API 接口；密钥管理路由只接受账号会话——`seahub-session` Cookie 或 `POST /api2/auth-token/` 换来的账号令牌——API 密钥与同步令牌都会被拒 |
| API 密钥 | REST 接口面用 `Authorization: Bearer <key>`；在 `/seafhttp/` 上改用 `Seafile-Repo-Token: <key>`（或 `Authorization: Token <key>`） | API 接口，包括 Nanofile 的 `/api/`，受密钥的能力与资料库范围限制；带 `sync.read`/`sync.write` 时也用于 `/seafhttp/`，同样受库范围限制 |
| 同步令牌 | `Seafile-Repo-Token: <token>`（或 `Authorization: Token <token>`） | 仅 `/seafhttp/`，构造上绑定一个资料库 |

`/seafhttp/` 接受库同步令牌（官方客户端用这种）、带 `sync.read`/`sync.write` 的 API 密钥，或账号令牌；URL 中的资料库必须在凭据的范围内。

账号令牌由 [`POST /api2/auth-token/`](/zh/reference/api/operations/post-api2-auth-token) 用账号密码换取。API 密钥是 Nanofile 自己的凭据，带显式的能力与资料库范围；能力模型、预设以及令牌与密钥的区别见 [认证与凭据](/zh/reference/api/authentication)。

公开接口是 `POST /api2/auth-token/`、`GET /api2/ping/`、`GET /api2/server-info/`、两个 `/api2/client-sso-link/` 接口、`POST /api2/device-wiped/`、`GET /api/v2.1/upload-links/{token}/upload/`。其余接口没有凭据一律 `401`。

资料库只读成员（`r`）只能读；写操作返回 `403`。API 密钥还需要对应能力——每个接口页会写明所需的能力 id。

## 资料库共享 {#library-sharing}

资料库默认只对所有者可见。拥有该资料库的**管理员**可以在三种互斥的可见性之间设置：

| 可见性 | 谁能看到 | 权限 |
| --- | --- | --- |
| `private` | 所有者 | `rw` |
| `shared` | `repo_members` 中的账号 | 按成员：`r` 或 `rw`（默认 `r`） |
| `public` | 全部启用中的账号 | 仅 `r` |

只有拥有该资料库的管理员可以改动这些；没有群组共享，也没有目录级共享（`p` 参数必须是 `/`）。加密资料库只能是 `private`。这些是 Nanofile 对 Seafile 接口面的扩展：官方客户端把 `shared` 资料库显示为 `srepo`（“Shared with me”），把 `public` 资料库显示为没有群组 id 的 `grepo`（“Shared with all”）。`related-users` 接口列出所有者和显式成员，而不是所有能读公开资料库的账号。线上契约在侧边栏 **分享** 分组下。

## 术语

- **资料库**（`repo`）—— 一棵顶层同步树。id 是 36 位 UUID，在路径里写作 `{repo_id}`。
- **目录项**（dirent）—— 一个目录条目，可能是文件或目录，带名称、大小、修改时间与权限。
- **提交**（commit）—— 资料库的不可变快照，id 是按 [Seafile 兼容性](/zh/dev/protocol#提交-id) 计算出的 40 位 SHA-1。
- **FS 对象** —— 存储的文件或目录对象，id（`oid`、`fs_id`）是其序列化形式的 SHA-1。目录对象是 Seafile version 1。
- **权限** —— 只读 `"r"` 或读写 `"rw"`。见[资料库共享](#library-sharing)。

## 请求

- 请求体是 JSON（`application/json`）、URL 编码表单，或接口注明的 `multipart/form-data`；同时接受多种编码的接口按 `Content-Type` 分支解析。
- 路径参数写作 `{repo_id}`；查询参数单独列出。路径值必须 URL 编码。
- 文件与目录路径是绝对路径（`/a/b.txt`），通过 `p`（或 `path`）查询参数传递，不作为 URL 段。
- Seafile 在同一路径上重载 `POST`：`POST /api2/repos/{repo_id}/file/` 按表单里的 `operation` 创建、重命名、移动或回退；复制走 `/fileops/copy/` 与 async-batch 端点。接口描述里列出支持的操作。
- Seafile 风格的布尔查询参数（`reloaddir` 等）按 seahub 的规则大小写不敏感地接受 `true`/`false`；serde 解析的带类型布尔参数只接受小写 `true`/`false`。

## 响应

成功响应是 JSON，除非接口直接流式返回字节。错误是带 `error_msg` 字段的 JSON：

```json
{ "error_msg": "Library not found." }
```

有两种特殊形状：

- 认证失败返回 `401`，同时带 DRF 的 `detail` 与 Seafile 的 `error_msg`，两种客户端都能读到消息：`{"detail": "…", "error_msg": "…"}`。
- 登录失败使用 DRF 的序列化错误：`{"non_field_errors": ["…"]}`。锁冲突在同步提交与文件加锁路径返回 `403` 与纯文本 `File <path> is locked`，因为同步守护进程用正则解析这段正文；REST 或 WebDAV 删除被其他账号锁定的文件则返回 `423`（REST 带 `error_msg` JSON 正文，WebDAV 为空正文）。

### 状态码

| 状态码 | 含义 |
| --- | --- |
| `200` | 成功。 |
| `201` | 已创建（建目录）。 |
| `204` | 成功但无正文（WebDAV）；REST 删除返回 `200` 与 `{"success": true}`。 |
| `400` | 请求格式错误、缺少参数或取值非法。 |
| `401` | 缺少或无效凭据。 |
| `403` | 已认证但无权：只读资料库、缺少能力、账号被禁用。 |
| `404` | 对象不存在或对调用者不可见。 |
| `408` | 请求超过 `server.request_timeout_secs`；API 请求返回 JSON `error_msg`，网页渲染 408 错误页。 |
| `409` | 冲突，例如提交期间资料库 HEAD 已前移、用文件替换目录，或创建同名用户。 |
| `413` | 请求体超过配置上限。 |
| `423` | REST 或 WebDAV 删除被其他账号锁定的文件（REST 返回 JSON `error_msg`，WebDAV 为空体）。 |
| `429` | 被限流。 |
| `440` | Seafile：需要资料库密码。 |
| `441` | Seafile：需要资料库密码哈希（`magic`），或写入目标不存在。 |
| `442` | Seafile：上传条目超过大小限制。 |
| `443` | Seafile：超过存储配额。 |
| `444` | Seafile：资料库已删除。 |
| `445` | Seafile：资料库已损坏。 |
| `446` | Seafile：上传的文件缺少块。 |
| `500` | 内部错误。 |
| `503` | 暂时不可用：通知 WebSocket 连接数达到上限。没有 HTTP 维护模式响应。 |
| `520` | Seafile：操作失败。 |

## ID 与时间

- `repo_id` 是 36 位 UUID。`commit_id`、`file_id`、`fs_id`、`oid`、`block_id` 是 40 位小写 SHA-1 十六进制字符串。
- 多数时间戳是 **Unix 秒**（JSON 数字）。少数较新接口用 RFC 3339 字符串（`file/detail/`、`search-file`），而 `dir/detail/` 返回数字 `mtime`，seahub 返回字符串。行为不同的接口会自己说明。

## 限制与策略

- JSON 与表单请求体受 `server.max_json_body_mb` 限制（默认 64 MiB）；上传路由用 `server.max_upload_size_mb`（4096 MiB）。
- 请求超时为 `server.request_timeout_secs`（默认 600 秒）。
- 搜索按用户每分钟限流（`auth.search_max_per_minute`）；登录失败触发按地址的锁定（`auth.max_login_attempts`）。
- 分页默认值与上限见各接口。`search` 默认每页 10 条、最多 100；`search-file` 总共最多 200 条；动态默认 25 条；回收站默认 50 条。
- API 与传输路由按 `server.cors_allowed_origins`（默认站点 URL）应答 CORS。WebDAV 刻意不套 CORS 层。
- 跨源浏览器调用使用 bearer 账号令牌或 API key 认证；服务端不发送 `Access-Control-Allow-Credentials`，预检也不允许 `X-CSRFToken`，且会话 Cookie 为 `SameSite=Lax`，因此跨源页面不能使用“会话 Cookie + CSRF”模式。

## 与 Seafile 的关系

每个接口页末尾都有 **Seafile** 说明。完整对照——官方 API 参考中的每个操作、按官方分组排列，以及 Seafile 服务端有但参考没写的接口——见 [与 Seafile API 的兼容性](/zh/reference/api/compatibility)。

- **一致** —— method 与路径模板相同；响应以接口页为准，允许 Nanofile 特有的附加字段。
- **有差异** —— 功能存在，但 method、路径、凭据或响应形状不同；说明写清差异。
- **未实现** —— 没有对应实现；说明给出最接近的替代方式。
