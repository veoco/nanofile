# 上传与下载

## 下载文件字节 {#get-repos-repo-id-files-path}

`GET /repos/{repo_id}/files/{path}?dl=<0|1>`

用调用者自己的凭据（账号令牌、会话或 API 密钥）流式返回文件字节。`dl=1` 强制 `Content-Disposition: attachment`；默认内联，供预览使用。

支持 `Range`（单个区间；`416` 带 `Content-Range: bytes */<size>`）与针对文件块列表哈希的 `If-None-Match`；验证器匹配时，在判断 `Range` 之前返回 `304`。URL 稳定，所以响应带 `Cache-Control: private, no-cache`：文件修改后会重新验证，不会从一周前的缓存里取出。需要 `file.read`。

## 已上传字节 {#get-api-v2-1-repos-repo-id-file-uploaded-bytes}

`GET /api/v2.1/repos/{repo_id}/file-uploaded-bytes/?file_name=<name>&parent_dir=<dir>&blockids=<json>`

断点续传状态：服务器已经持有该文件的多少字节。暂存临时文件的实际偏移优先于已上传块数。

**响应 `200`** —— `{"uploadedBytes": 1048576}`，带 `Accept-Ranges: bytes`。

需要 `file.write`。

## 启动 ZIP 下载 {#post-api-v2-1-repos-repo-id-zip-task}

`POST /api/v2.1/repos/{repo_id}/zip-task/`

为选定条目创建压缩包令牌。

**请求体** —— JSON `{"parent_dir": "/", "dirents": ["a", "b"]}`，或 `multipart/form-data`（`parent_dir` 字段 + 重复的 `dirents` 字段，网页界面用这种）。

**响应 `200`** —— `{"zip_token": "…"}`。压缩包从 [`GET /zip/{token}`](#get-zip-token) 取。

请求的名称会去重并限制数量；空列表返回 `400`，选不出文件返回 `404`，超过单包条目/字节上限返回 `429`。需要 `file.read`。
