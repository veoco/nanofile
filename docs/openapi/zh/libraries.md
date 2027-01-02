# 资料库

## 列出资料库 {#get-api2-repos}

`GET /api2/repos/`

返回调用者能访问的全部资料库：自己拥有的、共享给调用者的，以及管理员公开给所有账号的。官方客户端会自行排序。绑定资料库的 API 密钥只能看到范围内的库。

**响应 `200`**

```json
[
  {
    "id": "…",
    "name": "Docs",
    "desc": "",
    "owner": "user@example.com",
    "owner_name": "User",
    "encrypted": false,
    "size": 22020651,
    "mtime": 1760000000,
    "permission": "rw",
    "head_commit_id": "…",
    "version": 1,
    "repo_version": 1,
    "type": "repo",
    "virtual": false,
    "root": "…",
    "salt": null
  }
]
```

`type` 对调用者自己拥有的是 `repo`，共享给调用者的是 `srepo`，管理员公开给所有账号的是 `grepo`。`grepo` 条目没有 `groupid`，`owner` 为 `"Organization"`，并额外带发布者的 `share_from` / `share_from_name`；官方桌面客户端把这种组合显示在「Shared with all」分类。

`permission` 是 `"rw"` 或 `"r"`。`version` 是资料库格式版本；SeaDrive 的 repo 列表解析器要求这个键，值为 0 的条目会被跳过。同一个值也会以 `repo_version` 出现，那是创建与 download-info 响应使用的字段名。加密资料库还会带 `enc_version`，以及调用者有权拿到的 `magic`/`random_key`/`salt`。谁能设置可见性见[分享](/zh/reference/api/sharing#library-sharing)。

## 创建资料库 {#post-api2-repos}

`POST /api2/repos/`

创建归调用者所有的资料库。请求体可以是 JSON、URL 编码表单（桌面端）或 `multipart/form-data`（Android），按 `Content-Type` 选择。

**请求体**（JSON）—— `{"name": "Docs", "desc": "Team documentation"}`。

**请求体**（表单）—— `{"name": "Docs", "desc": "Team documentation"}`。

**请求体**（multipart/form-data）—— `{"name": "Docs", "desc": "Team documentation"}`。

| 字段 | 必填 | 含义 |
| --- | --- | --- |
| `name` | 是 | 资料库名称。 |
| `desc` | 否 | 描述。 |
| `repo_id` | 否 | 克隆时客户端指定的 UUID。 |
| `encrypted` | 否 | 加密资料库填 `1`；带 `magic`、`random_key` 或 `enc_version` 为 `2` 及以上也会被视为加密；`pwd_hash` 只有同时带 `pwd_hash_algo` 才算加密材料。 |
| `enc_version` | 加密库必填 | 加密版本，只接受 `2` 或 `4`。值为 `2` 及以上会强制创建加密资料库，而不会被当作未加密请求忽略。 |
| `magic`、`random_key`、`salt` | 否 | 客户端自己计算的加密材料：`magic` 必须是 64 位十六进制，`random_key` 96 位；`enc_version` 为 `4` 时还要求非空的 `salt`。带 `pwd_hash` 三元组时 `magic` 会被丢弃，改用校验器。 |
| `pwd_hash`、`pwd_hash_algo`、`pwd_hash_params` | 否 | Seafile 11+ 的密码校验三元组，`/api2/server-info/` 声明算法时发送。三个字段必须一起发送：没有 `pwd_hash_algo` 时哈希与参数会被静默丢弃，单独发 `pwd_hash` 会创建明文资料库（除非同时带 `magic`/`random_key` 或 `enc_version >= 2`）；若该请求还带 `encrypted: 1`，则返回 `400`（`magic must be 64 hex chars`）。 |
| `passwd` | 否 | 明文密码，由服务器自行计算上述值。 |

加密材料一律取自请求，不做猜测：要么发完整的 `pwd_hash` 三元组，要么发客户端计算的 `magic`/`random_key`/`salt`，要么只发明文 `passwd` 让服务器代算其余部分。

**响应 `200`** —— 创建的资料库，形状同 `GET /api2/repos/{repo_id}/`。

```json
{
  "id": "…",
  "name": "Docs",
  "desc": "Team documentation",
  "owner": "user@example.com",
  "owner_name": "user",
  "encrypted": false,
  "size": 0,
  "mtime": 1760000000,
  "permission": "rw",
  "head_commit_id": "0000000000000000000000000000000000000000",
  "version": 1,
  "type": "repo",
  "virtual": false,
  "root": null,
  "salt": null,
  "repo_version": 1,
  "repo_id": "…",
  "repo_name": "Docs",
  "email": "user@example.com"
}
```

需要 `library.create`。同步守护进程把其他状态码都视为失败，所以这里返回 `200` 而不是 `201`。

加密资料库由客户端创建，密码只在客户端；服务器只保存 `magic`/`random_key`（或 `pwd_hash` 三元组），永远无法解密其块。`passwd` 供让服务器代算的客户端使用。

## 获取资料库 {#get-api2-repos-repo-id}

`GET /api2/repos/{repo_id}/`

返回一个资料库的元数据，形状同列表项，包含 `permission` 与 `head_commit_id`。尚无提交的资料库把 `head_commit_id` 报成全零哨兵（`000…0`，与 `GET /seafhttp/repo/{repo_id}/commit/HEAD` 一致），`root` 为 `null`：官方客户端要求这里必须是 40 位对象 id，所以用哨兵表示「没有 HEAD」。

**响应 `200`**

```json
{
  "id": "…",
  "name": "Docs",
  "desc": "",
  "owner": "user@example.com",
  "owner_name": "User",
  "encrypted": false,
  "size": 22020651,
  "mtime": 1760000000,
  "permission": "rw",
  "head_commit_id": "…",
  "version": 1,
  "type": "repo",
  "virtual": false,
  "root": "…",
  "salt": null,
  "repo_version": 1
}
```

## 修改资料库 {#post-api2-repos-repo-id}

`POST /api2/repos/{repo_id}/?op=…`

Seafile 复用了这个路径，查询参数 `op` 选择操作：

| `op` | 请求体 | 含义 |
| --- | --- | --- |
| `rename` | `repo_name`（JSON、表单或 multipart） | 重命名；仅所有者。 |
| `update` | JSON `{repo_name?, description?, history_limit?, history_ttl_days?}` | 更新元数据；仅所有者。 |
| `setpassword` | `password`（JSON、表单或 multipart） | 校验加密资料库密码；错误返回 `400` `Incorrect password`。 |
| `checkpassword` | `magic`（JSON、表单或 multipart） | 校验客户端计算的 `magic`。 |
| *省略* | `password` | 桌面端的密码表单；等价于 `setpassword`，但缺字段时响应不同。 |

**请求体**（JSON）

```json
{
  "repo_name": "Docs",
  "description": "Team documentation",
  "history_limit": 30,
  "history_ttl_days": 7
}
```

字段由 `op` 决定：`rename` 发 `repo_name`，密码操作发 `password` 或 `magic`，`update` 发元数据对象。

**响应 `200`** —— `rename`/`update` 返回 JSON 字符串 `"success"`；密码操作返回 `{"success": true}`。

所有密码校验按用户与资料库共用一个限流器；连续失败返回 `429`。这条旧版路径上的 `rename`/`update` 需要 `library.update`，密码操作还需要 `library.password`；v2.1 的 `set-password/` 只要求 `library.password`。API 密钥还需要该库的写权限；账号令牌与浏览器会话不受能力限制，行为与 Seafile 一致。

## 删除资料库 {#delete-api2-repos-repo-id}

`DELETE /api2/repos/{repo_id}/`

把资料库移入回收站。内容会被归档，可从已删资料库接口恢复或永久删除。

**响应 `200`** —— JSON 字符串 `"success"`。需要 `library.delete`；仅所有者。

## 列出资料库（v2.1） {#get-api-v2-1-repos}

`GET /api/v2.1/repos/`

移动端与网页界面使用的 v2.1 形状。

**响应 `200`**

```json
{
  "repos": [
    {
      "repo_id": "…",
      "repo_name": "Docs",
      "repo_desc": "",
      "permission": "rw",
      "encrypted": false,
      "type": "mine",
      "size": 22020651,
      "last_modified": "2026-10-24T09:00:00+00:00",
      "mtime": 1760000000,
      "owner_email": "user@example.com",
      "owner_name": "User",
      "owner_contact_email": "user@example.com"
    }
  ]
}
```

`type` 对调用者自己拥有的资料库是 `mine`，共享给调用者的是 `shared`，管理员公开给所有账号的是 `public`（只读）。`last_modified` 是 RFC 3339；`mtime` 是同一时刻的 Unix 秒。`enc_version` 为 3 或 4 的加密资料库还会带 `salt`，客户端用它派生密钥；其他资料库不含这个键。需要 `library.read`。

## 获取资料库（v2.1） {#get-api-v2-1-repos-repo-id}

`GET /api/v2.1/repos/{repo_id}/`

形状同列表项的单个资料库。

**响应 `200`**

```json
{
  "repo_id": "…",
  "repo_name": "Docs",
  "repo_desc": "",
  "permission": "rw",
  "encrypted": false,
  "type": "mine",
  "size": 22020651,
  "last_modified": "2026-10-24T09:00:00+00:00",
  "mtime": 1760000000,
  "owner_email": "user@example.com",
  "owner_name": "User",
  "owner_contact_email": "user@example.com"
}
```

需要 `library.read`。

## 删除资料库（v2.1） {#delete-api-v2-1-repos-repo-id}

`DELETE /api/v2.1/repos/{repo_id}/`

与旧路径同一操作。

**响应 `200`** —— `"success"`。需要 `library.delete`。

## 获取默认资料库 {#get-api2-default-repo}

`GET /api2/default-repo/`

seahub 的主资料库查询。

**响应 `200`** —— `{"exists": true, "repo_id": "…"}` 或 `{"exists": false}`。需要 `library.read`。受限密钥只能看到其绑定范围内的默认库。

## 创建默认资料库 {#post-api2-default-repo}

`POST /api2/default-repo/`

查找用户的默认资料库；用户没有任何库时创建一个名为「My Library」的库。路由本身即请求，没有请求体。

**响应 `200`** —— `{"repo_id": "…"}`。需要 `library.create`。受限密钥的默认库不在其绑定范围内时返回 `403`，而不是交出一个无法访问的库。

## 签发同步令牌 {#get-api2-repo-tokens}

`GET /api2/repo-tokens/?repos=<id>,<id>`

为每个调用者可读的资料库返回一个同步令牌。调用者无权签发的库会被忽略，而不是让整批失败。账号令牌与 seahub 一样按读权限签发；令牌本身不携带权限，`/seafhttp` 的写请求仍按调用者当前成员权限判断。API 密钥还要求该资料库不是只读绑定（`r`），因为令牌不携带密钥上限；这类库会被省略。

**响应 `200`**

```json
{ "…": "…" }
```

映射是 `repo_id → token`。令牌只在 `/seafhttp/`（`Seafile-Repo-Token`）被接受，有效期为 `auth.sync_token_ttl_days`，并随资料库一起失效。需要 `sync.token` 能力（同时隐含 `sync.write` 与 `sync.read`）。签发是 `GET` 上的状态变更，浏览器会话必须带 `X-CSRFToken`；bearer 凭据不需要。

**Seafile** —— 这是 seahub 的旧版 `/api2/repo-tokens/`；官方参考记录的是更新的 `/api/v2.1/repos/{repo_id}/repo-api-tokens/` 接口面，Nanofile 没有实现。需要长期、受限的 HTTP 凭据请用 API 密钥。

## 下载信息 {#get-api2-repos-repo-id-download-info}

`GET /api2/repos/{repo_id}/download-info/`

同步客户端的握手：返回服务端资料库元数据加一个新同步令牌。

**响应 `200`**

```json
{
  "repo_id": "…",
  "repo_name": "Docs",
  "token": "…",
  "email": "user@example.com",
  "permission": "rw",
  "relay_id": null,
  "relay_addr": null,
  "relay_port": null,
  "enc_version": 0,
  "encrypted": "",
  "magic": null,
  "random_key": null,
  "salt": null,
  "repo_version": 1
}
```

`permission` 恒存在（`"rw"` 或 `"r"`）；加密资料库的 `encrypted` 为 `1`，否则为空字符串。`magic`、`random_key` 与 `salt` 恒存在，明文资料库为 `null`，加密资料库按实际情况填值（或改用 `pwd_hash` 校验器）。用 `pwd_hash` 校验密码的资料库 `magic` 为 `null`，并额外带 `pwd_hash`、`pwd_hash_algo` 与 `pwd_hash_params` 键。需要读权限与 `sync.token` 能力；API 密钥还需要该库不是只读绑定。令牌本身不携带权限，同步写请求按调用者当前成员权限判断。只读密钥无法为该绑定签发令牌，应直接把密钥本身作为 `Seafile-Repo-Token` 调用同步协议。

由于这是在 `GET` 上签发凭据，浏览器会话必须带 `X-CSRFToken`；bearer 凭据不需要。

## 上传链接 {#get-api2-repos-repo-id-upload-link}

`GET /api2/repos/{repo_id}/upload-link/?p=<dir>&from=web&replace=1`

返回调用者上传文件用的绝对 URL。

| 查询参数 | 含义 |
| --- | --- |
| `p` | 目标目录，默认 `/`。 |
| `from` | `web` 返回浏览器表单接口（`/upload-aj/<token>`），否则返回客户端接口（`/upload-api/<token>`）。 |
| `replace` | `1` 表示同名文件替换而不是失败。 |

**响应 `200`** —— URL 的 JSON 字符串；`from=web` 时例如 `"https://files.example.com/upload-aj/<token>"`。需要写权限与 `file.write`。与匿名上传链接不同，加密资料库也会签发该链接；上传前必须先提供库密码（`?op=setpassword` 或 v2.1 `set-password/`），否则上传返回 `440`。由于这是在 `GET` 上签发凭据，浏览器会话必须带 `X-CSRFToken`；bearer 凭据不需要。

链接令牌只对一个目录有效，见 [上传与下载](/zh/reference/api/transfers#post-upload-api-token)。

## 更新链接 {#get-api2-repos-repo-id-update-link}

`GET /api2/repos/{repo_id}/update-link/?p=<dir>&from=web`

返回更新已有文件的绝对 URL；正文是 JSON 字符串，与上传链接相同。

**响应 `200`** —— `"https://files.example.com/update-api/<token>"`。

需要写权限与 `file.write`。由于这是在 `GET` 上签发凭据，浏览器会话必须带 `X-CSRFToken`；bearer 凭据不需要。

## 上传块链接 {#get-api2-repos-repo-id-upload-blks-link}

`GET /api2/repos/{repo_id}/upload-blks-link/?p=<dir>`

返回移动端使用的分块上传接口 URL（`/upload-blks-api/<token>`）。加密资料库拒绝。

**响应 `200`** —— `"https://files.example.com/upload-blks-api/<token>"`。

需要写权限与 `file.write`。由于这是在 `GET` 上签发凭据，浏览器会话必须带 `X-CSRFToken`；bearer 凭据不需要。

### 移动端块上传握手 {#post-api2-repos-repo-id-upload-blks-link}

`POST /api2/repos/{repo_id}/upload-blks-link/?p=<dir>`

iOS 大文件流程。请求是表单，字段 `blklist` 为逗号分隔的块 id；响应告诉客户端服务器还缺哪些块，并给出绑定同一短命令牌的两个 URL。

**请求体**（表单）—— `{"blklist": "…"}`。

**响应 `200`**

```json
{
  "rawblksurl": "https://files.example.com/upload-raw-blks-api/<token>",
  "commiturl": "https://files.example.com/upload-blks-api/<token>?commitonly=true&ret-json=true",
  "blklist": ["…"]
}
```

需要写权限与 `file.write`；非法块 id 返回 `400`。

## 更新块链接 {#get-api2-repos-repo-id-update-blks-link}

`GET /api2/repos/{repo_id}/update-blks-link/?p=<dir>`

更新块上传，用于逐块更新已有文件。加密资料库拒绝。返回 `/update-blks-api/<token>` 形式的 URL，提交时用 `target_file` 指定目标文件。

**响应 `200`** —— `"https://files.example.com/update-blks-api/<token>"`。

需要写权限与 `file.write`。由于这是在 `GET` 上签发凭据，浏览器会话必须带 `X-CSRFToken`；bearer 凭据不需要。

## 块下载链接 {#get-api2-repos-repo-id-files-file-id-blks-block-id-download-link}

`GET /api2/repos/{repo_id}/files/{file_id}/blks/{block_id}/download-link/`

返回逐块下载文件时使用的绝对 URL。

**响应 `200`** —— URL 的 JSON 字符串，例如 `"https://files.example.com/blks/<token>/<block_id>"`。需要读权限与 `file.write` 能力（生成的链接是传输凭据）。由于这是在 `GET` 上签发凭据，浏览器会话必须带 `X-CSRFToken`；bearer 凭据不需要。

与 seahub 不同，账号超出存储配额时也能取得该链接；配额只在上传/写入路径强制。

## 设置加密资料库密码 {#post-api-v2-1-repos-repo-id-set-password}

`POST /api/v2.1/repos/{repo_id}/set-password/`

在客户端下载加密资料库前校验密码。

**请求体**（JSON）—— `{"password": "…"}`。

**响应 `200`** —— `{"success": true}`。密码错误返回 `440` 与 `{"error_msg": "repo password is required"}`。连续失败返回 `429`。需要读权限与 `library.password` 能力。

**Seafile** —— 路由相同。旧版 `/api2/repos/{repo_id}/?op=setpassword` 表单返回 `400`，因为桌面端按状态码分支、iOS 按消息匹配。

## 修改加密资料库密码 {#put-api-v2-1-repos-repo-id-set-password}

`PUT /api/v2.1/repos/{repo_id}/set-password/?operation=change-password`

轮换资料库级加密密码。

**请求体**（JSON）—— `{"old_password": "…", "new_password": "…"}`。

**响应 `200`** —— `{"success": true}`。仅所有者，因为轮换会重写所有成员的库级密钥材料。旧密码连续错误返回 `429`。

带 `?operation=check-password` 时改为报告当前用户是否已提供密码：`{"is_set": true|false}`。其他操作返回 `400`。

**Seafile** —— 路由与操作相同。
