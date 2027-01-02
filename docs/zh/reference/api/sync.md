# 同步协议

桌面端与移动端守护进程使用的 `/seafhttp/` API。官方客户端使用**资料库同步令牌**；服务端也接受带 `sync.read`/`sync.write` 的 API 密钥（密钥另受自己的资料库范围限制）与会话/账号令牌。任何凭据都只能访问 URL 指定的资料库——不带库段的端点除外，例如 `accessible-repos` 返回令牌用户可同步的全部资料库。

协议规则——提交 id、FS 对象 id、目录顺序、空头哨兵——见 [Seafile 兼容性](/zh/dev/protocol)；本页记录协议端点。

源码：`server/src/handler/sync/`、`server/src/middleware/auth.rs`（`SyncAuth`）；测试：`server/tests/sync_test.rs`、`server/tests/sync_merge_test.rs`、`server/tests/client_compat_test.rs`。

## 认证

| 请求头 | 含义 |
| --- | --- |
| `Seafile-Repo-Token: <token>` | 资料库同步令牌。 |
| `Authorization: Token <token>` | 同一令牌，供使用标准头的客户端。 |

同步令牌构造上绑定一个资料库。把令牌用在另一个资料库的 URL 上返回 `403`，过期令牌或账号不再活跃也一样。`protocol-version` 与 `head-commits-multi` 不需要凭据（见下）。

带 `sync.read` 的 API 密钥除了 GET，还可以调用只读 POST 端点——`pack-fs`、`check-fs` 与 `check-blocks`；写端点需要 `sync.write`。密钥仍受其绑定的资料库范围限制。

## 状态码

除常规状态码外，守护进程依赖这些：

| 状态码 | 含义 |
| --- | --- |
| `400` | 请求格式错误，或缺少 `token` 头（`token is null`）。 |
| `403` | 无权限、跨库令牌，或 `File <path> is locked`。 |
| `443` | 上传会超过所有者的存储配额。 |
| `444` | 资料库已删除。 |
| `446` | 上传的文件缺少块。 |

## 协议版本 {#get-seafhttp-protocol-version}

`GET /seafhttp/protocol-version`

**响应 `200`** —— `{"version": 2}`。

## 头提交 {#get-seafhttp-repo-repo-id-commit-head}

`GET /seafhttp/repo/{repo_id}/commit/HEAD`

**响应 `200`** —— `{"is_corrupted": 0, "head_commit_id": "…"}`。`is_corrupted` 始终是整数 `0`；该字段没有计算真正的损坏等级。

尚无提交的资料库返回全零 SHA-1（`000…0`）；已删除的资料库返回 `444`，客户端会映射为「服务器上已删除」，而不是无限重试 `404`。

## 更新分支 {#put-seafhttp-repo-repo-id-commit-head}

`PUT /seafhttp/repo/{repo_id}/commit/HEAD?head=<commit_id>`

把资料库 HEAD 移到 `commit_id`，该提交必须已上传。这是同步的提交点：此前上传的块与 FS 对象从此可达。

**响应 `200`** —— 空正文。需要写权限。如果客户端取回后 HEAD 又变了，服务器会做与 seafile 相同的服务端合并：干净合并产生一个合并提交（描述 `Auto merge by system`），分支最终指向合并后的树，不会丢失更新。缺块在切换前返回 `446`。

## 获取提交 {#get-seafhttp-repo-repo-id-commit-commit-id}

`GET /seafhttp/repo/{repo_id}/commit/{commit_id}`

以 JSON 返回提交对象，形状是 Seafile 的 `CommitData`，加密资料库会带加密信息。正文是 JSON 文本，但响应的 `Content-Type` 是 `application/octet-stream`，不是 `application/json`。全零 id 返回一个合成的空提交，无提交资料库的客户端读的就是它。

## 上传提交 {#put-seafhttp-repo-repo-id-commit-commit-id}

`PUT /seafhttp/repo/{repo_id}/commit/{commit_id}`

保存一个提交对象。请求体是客户端计算 id 时用的 JSON。

**响应 `200`** —— 空正文。以下情况返回 `400`：请求体 `repo_id` 与 URL 不符、id 格式错误、id 与 URL 不符、id 不是提交字段的哈希。root id 不在这里校验，而在更新分支时校验。提交请求体超过 4 MiB 也返回 `400`（不是 `413`）。

## 多个资料库的头提交 {#post-seafhttp-repo-head-commits-multi}

`POST /seafhttp/repo/head-commits-multi/`

请求体：资料库 id 的 JSON 数组（最多 4096 个）。**响应 `200`** —— 每个 id 映射到头提交 id 的对象。

该端点与 `protocol-version` 按协议**不认证**：守护进程调用时不带凭据，因此多库端点改为严格校验 id。

## 列出 FS 对象 id {#get-seafhttp-repo-repo-id-fs-id-list}

`GET /seafhttp/repo/{repo_id}/fs-id-list/?server-head=<id>&client-head=<id>&dir-only=<value>`

客户端需要下载的 FS 对象 id。给了 `client-head` 时只返回两棵树的差异；否则返回整棵树。`dir-only` 按是否出现判断：带任意非空值（包括 `0`）都只返回目录对象；省略才返回全部对象。

**响应 `200`** —— 40 位十六进制 id 的 JSON 数组。缺少 `server-head` 或 id 非法返回 `400`；空头返回 `[]`。整树遍历本身也有上限：树深超过 `sync.max_tree_depth`（默认 512 层）或节点数超过 `sync.max_tree_visits`（默认 1,000,000）时返回 `400`，而不是不完整的列表；这么大的资料库需要调高这两个设置。

## 打包 FS 对象 {#post-seafhttp-repo-repo-id-pack-fs}

`POST /seafhttp/repo/{repo_id}/pack-fs/`

请求体：FS 对象 id 的 JSON 数组（较老客户端发 URL 编码的 `fs_ids` 表单），一次最多 32,768 个；超过返回 `400`，重复 id 只处理一次。**响应 `200`** —— `application/octet-stream`，zlib 打包的对象包。

请求的 id 读不到时返回 `500`，而不是返回不完整的包：守护进程会立刻无上限重试短包，静默少给会变成死循环。

## 检查 FS 对象 {#post-seafhttp-repo-repo-id-check-fs}

`POST /seafhttp/repo/{repo_id}/check-fs/`

请求体：FS 对象 id 的 JSON 数组，一次最多 32,768 个；超过返回 `400`，重复 id 只处理一次。**响应 `200`** —— 服务端缺少的 id，JSON 数组（与 `check-blocks` 同形；同步客户端解析的是数组而不是对象）。

## 接收 FS 对象 {#post-seafhttp-repo-repo-id-recv-fs}

`POST /seafhttp/repo/{repo_id}/recv-fs/`

请求体：FS 对象包（`pack-fs` 同一种编码）。对象按发送时的 id 保存；`sync.verify_fs_objects = strict`（默认）时，内容与 id 不符的对象返回 `400`。

**响应 `200`** —— 空正文。

## 检查块 {#post-seafhttp-repo-repo-id-check-blocks}

`POST /seafhttp/repo/{repo_id}/check-blocks/`

请求体：块 id 的 JSON 数组（或 URL 编码的 `block_ids` 表单），一次最多 32,768 个；超过返回 `400`，重复 id 只处理一次。**响应 `200`** —— 服务器没有的 id 数组。需要读权限：seafile-server 把它归为下载类端点（`sync_api.go`），客户端只用它跳过本地已有的块。

## 获取块 {#get-seafhttp-repo-repo-id-block-block-id}

`GET /seafhttp/repo/{repo_id}/block/{block_id}`

**响应 `200`** —— 块的原始字节。别的资料库有、本库没有的块返回 `404`：块按资料库存储，A 库的令牌不能读 B 库的内容。

## 上传块 {#put-seafhttp-repo-repo-id-block-block-id}

`PUT /seafhttp/repo/{repo_id}/block/{block_id}`

请求体：块的原始字节。id 必须等于正文的 SHA-1（否则 `400`）。上传作为未提交写入计入用户配额（超限 `443`）；更新分支时释放预留。

**响应 `200`** —— 空正文。需要写权限。

## 块映射 {#get-seafhttp-repo-repo-id-block-map-file-id}

`GET /seafhttp/repo/{repo_id}/block-map/{file_id}`

一个文件对象各块的字节长度，按块顺序。**响应 `200`** —— 整数 JSON 数组，每个块一项；客户端累加长度得到块偏移。文件对象带 `size` 时，各块长度之和必须等于它，不符返回 `500`。

## 权限检查 {#get-seafhttp-repo-repo-id-permission-check}

`GET /seafhttp/repo/{repo_id}/permission-check/?op=<upload|download>&client_id=<id>`

**响应 `200`** —— 空正文。只读成员请求 `upload` 得到 `403` 与 `{"reason": "no write permission"}`，守护进程能把它与普通拒绝区分开。已删除资料库返回 `444`；`op` 必须是 `upload` 或 `download`，`client_id` 发送时必须是 40 字符。该检查依据资料库成员身份，而不是 API 密钥的读写上限：只读密钥请求 `op=upload` 会得到 `200`，但所有写端点仍会执行 `sync.write` 检查并拒绝该密钥。

## 配额检查 {#get-seafhttp-repo-repo-id-quota-check}

`GET /seafhttp/repo/{repo_id}/quota-check/?delta=<bytes>`

上传前调用。**响应 `200`** 表示增量放得下；放不下返回 `443`；缺少或非法的 delta 返回 `400`。预检按 `usage + max(delta, 0) >= quota` 判定，达到或超过配额（包括 delta 为 0 或负数）也返回 `443`；提交时的门槛则是 `usage + delta > quota`，所以恰好满额的客户端可能在这里收到 `443`，而零增长的提交仍能成功。

## 通知 JWT {#get-seafhttp-repo-repo-id-jwt-token}

`GET /seafhttp/repo/{repo_id}/jwt-token`

**响应 `200`** —— `{"jwt_token": "…"}`，供通知 WebSocket（[通知 WebSocket](/zh/reference/api/notification)）使用。HS256，有效期 3 天，携带 `repo_id`、`username` 与 `exp`。通知服务未配置时返回 `404`。

## 加锁文件 {#put-seafhttp-repo-repo-id-lock-file}

`PUT /seafhttp/repo/{repo_id}/lock-file?p=<path>`

**响应 `200`** —— `{"success": true}`。需要写权限。锁是排他的：他人持有的路径不能加锁也不能解锁（`403`），见 [文件](/zh/reference/api/operations/put-api2-repos-repo-id-file)。

## 解锁文件 {#put-seafhttp-repo-repo-id-unlock-file}

`PUT /seafhttp/repo/{repo_id}/unlock-file?p=<path>`

**响应 `200`** —— `{"success": true}`。需要写权限。

## 列出已锁文件 {#post-seafhttp-repo-locked-files}

`POST /seafhttp/repo/locked-files`

请求体：`{"repo_id", "token", "ts"}` 条目的 JSON 数组。

**响应 `200`** —— `{"repo_id", "ts", "locked_files": [{"path", "by_me"}]}` 数组，`by_me` 为 `1` 表示自己加的锁，`0` 表示别人。

该端点不要求认证头，因此每个请求最多接受 1000 个条目和 1 MiB JSON（超过条目上限返回 `400`，超过请求体上限返回 `413`），并按来源地址各自拥有每分钟 120 次的预算（超出返回 `429`）。

## 目录权限 {#post-seafhttp-repo-folder-perm}

`POST /seafhttp/repo/folder-perm`

请求体：`{"repo_id", "token", "ts"}` 条目的 JSON 数组。

**响应 `200`** —— `{"repo_id", "ts", "user_perms": [{"path": "/", "permission": "rw"}], "group_perms": []}` 数组。Nanofile 没有目录级分享，所以只有根权限一项，`group_perms` 永远为空。令牌无效时返回空权限列表而不是错误。

与 `locked-files` 一样，这个匿名端点每个请求最多接受 1000 个条目和 1 MiB JSON（`400`/`413`），并按来源地址各自拥有每分钟 120 次的预算（`429`）。

## 可访问的资料库 {#get-seafhttp-accessible-repos}

`GET /seafhttp/accessible-repos`

这个路径和带尾斜杠的形式（`/seafhttp/accessible-repos/?repo_id=…`，SeaDrive 请求的就是它）都可用。

该端点是本页开头「凭据只限 URL 资料库」规则的例外：它按令牌用户作答，而不是按 URL 里的资料库。

令牌用户可同步的全部资料库，形状是 fileserver 的 `SharedRepo`。SeaDrive 守护进程用与 `/api2/repos/` 相同的那段代码解析这个响应，所以字段必须是它要求的：`version`、`id`、`head_commit_id`、`name`、`mtime`、`permission`、`type`、`owner`。尚无提交的资料库返回全零的 `head_commit_id` 哨兵。

**响应 `200`**

```json
[
  {
    "version": 1,
    "id": "…",
    "head_commit_id": "…",
    "name": "Docs",
    "mtime": 1760000000,
    "permission": "rw",
    "type": "repo",
    "owner": "user@example.com"
  }
]
```

**Seafile** —— `/seafhttp/` 的路径、参数与状态码与 seafile-server 的 fileserver 一致。Nanofile 不实现独立 seafile-server 的 relay/`jwt-token` 变体；由于没有目录级分享，`folder-perm` 只报告根权限。
