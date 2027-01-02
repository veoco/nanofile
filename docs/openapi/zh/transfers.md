# 上传与下载

## 下载文件字节 {#get-repos-repo-id-files-path}

`GET /repos/{repo_id}/files/{path}?dl=<0|1>&op=<view|download>`

用调用者自己的凭据（账号令牌、会话或 API 密钥）流式返回文件字节。`dl=1` 是 Nanofile 强制附件的别名；`op` 沿用 seahub 的 `FILE_SERVER_ROOT` 约定：`download` 强制 `Content-Disposition: attachment`（官方前端的下载按钮），`view` 强制内联（官方前端的预览）。其他 `op` 返回 `400`。两个参数都不给时，响应不设置 `Content-Disposition`，由浏览器决定。

支持 `Range`（单个区间；`416` 带 `Content-Range: bytes */<size>`）、`If-Range` 与针对文件块列表哈希的 `If-None-Match`；匹配的 `If-None-Match` 验证器在判断 `Range` 之前返回 `304`。`If-Range` 只在给出匹配的强 `ETag` 时保留区间；弱（`W/`）校验值或日期不匹配，返回完整的 `200` 正文且不带 `Content-Range`。URL 稳定，所以响应带 `Cache-Control: private, no-cache`：文件修改后会重新验证，不会从一周前的缓存里取出。需要 `file.read`。

**响应头**

| 响应头 | 含义 |
| --- | --- |
| `Content-Disposition` | `op=download` 或 `dl=1` 时为 `attachment`；内联预览时不设置。 |
| `ETag` | 由文件块列表派生的强校验值。 |
| `Cache-Control` | `private, no-cache`。 |

## 已上传字节 {#get-api-v2-1-repos-repo-id-file-uploaded-bytes}

`GET /api/v2.1/repos/{repo_id}/file-uploaded-bytes/?file_name=<name>&parent_dir=<dir>&blockids=<block_id>,<block_id>`

断点续传状态。该字段有两种含义，取两者中较大的值：

- 当 `parent_dir`/`file_name` 对应的暂存临时文件存在时，`uploadedBytes` 是该文件的当前长度（字节）。分块可能乱序到达，所以这个长度可能大于已连续收到的字节数；最终提交要求直到声明大小的每个字节都被覆盖，有缺口时返回 `400`（`resumable upload is incomplete: …`）。
- 否则它不是字节数，而是 `blockids` 中本资料库已存储的块 id 个数。`blockids` 是逗号分隔的块 id 列表，不是 JSON；省略或空列表时为 `0`。

**响应 `200`** —— `{"uploadedBytes": 3145728}`（暂存临时文件的长度），带 `Accept-Ranges: bytes`。

需要 `file.write`。

## 启动 ZIP 下载 {#post-api-v2-1-repos-repo-id-zip-task}

`POST /api/v2.1/repos/{repo_id}/zip-task/`

为选定条目创建压缩包令牌。

**请求体**（JSON）—— `{"parent_dir": "/", "dirents": ["a", "b"]}`。

**请求体**（multipart/form-data）—— `{"parent_dir": "/", "dirents": ["a", "b"]}`。

multipart 体使用 `parent_dir` 字段与重复的 `dirents` 字段（网页界面用这种）。

**响应 `200`** —— `{"zip_token": "…"}`。压缩包从 [`GET /zip/{token}`](#get-zip-token) 取。

请求的名称会去重，数量上限为 1000（与批量接口相同，超出返回 `400` `too many dirents`）；空列表返回 `400`，所选条目中没有任何文件时返回 `404`，超过单包条目/字节上限返回 `429`。需要 `file.read`。
