# API 密钥与凭据

## 获取能力目录 {#get-api2-api-keys-catalog}

`GET /api/keys/catalog/`

返回能力、预设与有效期选项，客户端可渲染与设置页相同的选择器。

**响应 `200`**

```json
{
  "capabilities": [
    { "id": "file.write", "domain": "file", "write": true, "enforced_by": ["POST /api2/repos/{repo_id}/file/"], "implies": ["file.read"] }
  ],
  "presets": [
    { "id": "webdav_rw", "capabilities": ["webdav.read", "webdav.write"] },
    { "id": "ci_upload", "capabilities": ["library.read", "file.read", "file.write", "upload_link.read", "upload_link.write"] }
  ],
  "ttl_presets_days": [7, 30, 90, 180, 365],
  "max_ttl_days": 0
}
```

返回的能力集合取决于调用者是否为管理员：`admin.*` 只提供给管理员。`max_ttl_days` 为 `0` 表示服务器不设上限。`implies` 列出该授予同时带来的传递能力；每个预设的 `capabilities` 数组已经完整展开，因此也包含这些隐含能力。

需要账号会话；API 密钥会被拒绝（`403`）。

**Nanofile** —— 此接口位于 `/api/` 下，不属于 Seafile 的 API。

## 列出 API 密钥 {#get-api2-api-keys}

`GET /api/keys/`

**响应 `200`**

```json
{
  "keys": [
    {
      "id": 1,
      "name": "backup script",
      "key_prefix": "a1b2c3d4",
      "capabilities": ["library.read", "file.read"],
      "all_repos": false,
      "repos": [{ "repo_id": "…", "permission": "r" }],
      "created_at": 1760000000,
      "expires_at": 1762592000,
      "last_used_at": 1760100000
    },
    {
      "id": 2,
      "name": "ci",
      "key_prefix": "f0e1d2c3",
      "capabilities": ["file.read", "file.write"],
      "all_repos": false,
      "repos": [{ "repo_id": "…", "permission": "rw" }],
      "created_at": 1760000000,
      "expires_at": null,
      "last_used_at": null
    }
  ]
}
```

这里永远不返回密钥本体，只保留前 8 个字符用于显示。密钥用过一次后 `last_used_at` 是 Unix 时间戳，此前为 `null`；用 `never` 创建的密钥 `expires_at` 为 `null`。需要账号会话；API 密钥会被拒绝（`403`）。

**Nanofile** —— 此接口位于 `/api/` 下，不属于 Seafile 的 API。

## 创建 API 密钥 {#post-api2-api-keys}

`POST /api/keys/`

**请求体**（JSON）

```json
{
  "name": "ci",
  "capabilities": ["file.read", "file.write"],
  "all_repos": false,
  "repo_permissions": [{ "repo_id": "…", "permission": "rw" }],
  "expires_in_days": 30,
  "never": false
}
```

| 字段 | 类型 | 必填 | 含义 |
| --- | --- | --- | --- |
| `name` | string | 否 | 显示名，最长 255 字符。 |
| `capabilities` | string[] | 是 | 能力 id。 |
| `all_repos` | bool | 否 | 适用于账号可见的所有资料库，默认 `false`。 |
| `repo_permissions` | array | `all_repos` 为 `false` 时必填；为 `true` 时必须省略 | `[{"repo_id": "…", "permission": "r" \| "rw"}]`，受限密钥可访问的资料库。非全库密钥至少要给一项，且不能与 `all_repos: true` 同时出现。 |
| `expires_in_days` | integer | 三选一 | 有效天数。 |
| `expires_at` | integer | 三选一 | 绝对过期时间，Unix 秒。 |
| `never` | bool | 三选一 | 永不过期。仅当 `max_ttl_days` 为 `0` 时可用；服务器配置了最长有效期时，`never: true` 返回 `400`。 |

必须且只能给一个有效期字段。有效期不能超过 `auth.api_key_max_ttl_days`（该值默认 `0`；设为正数时也禁止 `never`，返回 `400` `keys may not be created without an expiry`）。库范围也必须合法：`all_repos: false` 的密钥至少要有一项 `repo_permissions`，`all_repos: true` 则不能带任何项。三种有效期形式互斥，因此本示例展示 `expires_in_days`，`expires_at` 形式在下面的更新操作中展示。

**响应 `200`** —— 密钥视图外加一个 `key` 字段。

```json
{
  "id": 1,
  "name": "ci",
  "key_prefix": "a1b2c3d4",
  "capabilities": ["file.read", "file.write"],
  "all_repos": false,
  "repos": [{ "repo_id": "…", "permission": "rw" }],
  "created_at": 1760000000,
  "expires_at": 1762592000,
  "last_used_at": null,
  "key": "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
}
```

```json
{
  "id": 1,
  "name": "ci",
  "key_prefix": "a1b2c3d4",
  "capabilities": ["file.read", "file.write"],
  "all_repos": false,
  "repos": [{ "repo_id": "…", "permission": "rw" }],
  "created_at": 1760000000,
  "expires_at": 1762592000,
  "last_used_at": 1760100000,
  "key": "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
}
```

明文只返回**一次**，服务端只存哈希。刚创建的密钥在首次使用前 `last_used_at` 为 `null`。

创建成功后会向所有者发送一封通知邮件（尽力发送，不保证送达，取决于邮件设置）。

需要账号会话；API 密钥会被拒绝（`403`）。

**Nanofile** —— 此接口位于 `/api/` 下，不属于 Seafile 的 API。

## 获取单个 API 密钥 {#get-api2-api-keys-id}

`GET /api/keys/{id}/`

返回一个密钥的视图（与列表项相同）。未知 id 或别人的密钥返回 `404`。

**响应 `200`**

```json
{
  "id": 1,
  "name": "backup script",
  "key_prefix": "a1b2c3d4",
  "capabilities": ["library.read", "file.read"],
  "all_repos": false,
  "repos": [{ "repo_id": "…", "permission": "r" }],
  "created_at": 1760000000,
  "expires_at": 1762592000,
  "last_used_at": 1760100000
}
```

需要账号会话；API 密钥会被拒绝（`403`）。

**Nanofile** —— 此接口位于 `/api/` 下，不属于 Seafile 的 API。

## 更新 API 密钥 {#put-api2-api-keys-id}

`PUT /api/keys/{id}/`

接受 `name`、`capabilities`、`all_repos`、`repo_permissions`、`expires_in_days`、`expires_at`、`never` 的任意子集，但最终状态必须合法。`all_repos: true` 把密钥改为全库，不能带绑定（只给 `all_repos: true` 会清掉已存的绑定）；`all_repos: false` 要求非空的 `repo_permissions`，所以把全库密钥改回受限范围却不给绑定会返回 `400`。省略的字段保持不变；三个有效期字段都省略时保留当前过期时间；出现时必须只有一个。

**请求体**（JSON）

```json
{
  "name": "renamed",
  "capabilities": ["file.read"],
  "all_repos": false,
  "repo_permissions": [{ "repo_id": "…", "permission": "r" }],
  "expires_at": 1760604800
}
```

**响应 `200`** —— 更新后的视图。

```json
{
  "id": 1,
  "name": "renamed",
  "key_prefix": "a1b2c3d4",
  "capabilities": ["file.read"],
  "all_repos": false,
  "repos": [{ "repo_id": "…", "permission": "r" }],
  "created_at": 1760000000,
  "expires_at": 1760604800,
  "last_used_at": 1760100000
}
```

需要账号会话；API 密钥会被拒绝（`403`）。

**Nanofile** —— 此接口位于 `/api/` 下，不属于 Seafile 的 API。

## 删除 API 密钥 {#delete-api2-api-keys-id}

`DELETE /api/keys/{id}/`

立即吊销。

**响应 `200`** —— `{"success": true}`。

需要账号会话；API 密钥会被拒绝（`403`）。

**Nanofile** —— 此接口位于 `/api/` 下，不属于 Seafile 的 API。

## 列出凭据 {#get-api2-credentials}

`GET /api/credentials/`

账号持有的全部长期凭据：客户端会话、浏览器会话、同步令牌、受信设备，以及 API 密钥数量（内容只能通过仅限会话的密钥接口读取）。

**响应 `200`**

```json
{
  "client_sessions": [
    { "platform": "linux", "platform_display": "Linux", "device_id": "…", "device_name": "laptop", "client_version": "9.0.0", "created_at": 1760000000, "is_desktop_client": true }
  ],
  "browser_sessions": [{ "id": 1, "source": "web", "client": "…", "created_at": 1760000000 }],
  "sync_tokens": [{ "id": 1, "repo_id": "…", "repo_name": "Docs", "device_name": "laptop", "peer_ip": "192.0.2.10", "client_version": "9.0.0", "created_at": 1760000000, "last_sync_at": 1760000000, "expires_at": 1791536000 }],
  "device_trusts": [{ "id": 1, "device_id": "…", "device_name": "phone", "created_at": 1760000000, "expires_at": 1762592000 }],
  "api_key_count": 2
}
```

不包含令牌本体。服务器不设同步令牌有效期（`auth.sync_token_ttl_days = 0`）时，同步令牌的 `expires_at` 为 `null`。需要 `device.read`。

**Nanofile** —— 此接口位于 `/api/` 下，不属于 Seafile 的 API。

## 吊销单个凭据 {#delete-api2-credentials-kind-id}

`DELETE /api/credentials/{kind}/{id}/`

`kind` 是 `browser_session`、`sync_token` 或 `device_trust`；`id` 是清单里的行 id。客户端设备要整台吊销，走 [`DELETE /api2/devices/`](#delete-api2-devices)，因为一台设备持有多个凭据。需要 `device.write`。

**响应 `200`** —— `{"revoked": "sync_token", "id": 1}`。

**Nanofile** —— 此接口位于 `/api/` 下，不属于 Seafile 的 API。

## 列出设备 {#get-api2-devices}

`GET /api2/devices/`

Seafile 兼容的设备列表。Nanofile 把所有凭据行放在一个数组里，每条带 `kind`，只读 Seafile 字段的客户端仍能找到客户端设备。`kind` 为 `client`、`browser_session`、`sync_token` 或 `device_trust`，其余字段随 `kind` 变化：

- `client` —— `platform`、`device_id`、`device_name`、`client_version`、`last_accessed`（`YYYY-MM-DD HH:MM`，UTC）、`is_desktop_client`。
- `browser_session` —— `source`、`client`、`created_at`。
- `sync_token` —— `repo_id`、`repo_name`、`device_name`、`peer_ip`、`client_version`、`created_at`、`last_sync_at`、`expires_at`。
- `device_trust` —— `device_id`、`device_name`、`created_at`、`expires_at`。

每条还带 `kind` 与稳定、非机密的标识 `key`；`browser_session`、`sync_token` 与 `device_trust` 条目另带清单行 `id`，即 `DELETE /api/credentials/{kind}/{id}/` 使用的 id。

**响应 `200`**

```json
[
  {
    "kind": "client",
    "key": "linux:…",
    "platform": "linux",
    "device_id": "…",
    "device_name": "laptop",
    "client_version": "9.0.0",
    "last_accessed": "2026-10-24 09:00",
    "is_desktop_client": true
  },
  {
    "kind": "browser_session",
    "key": "browser:1",
    "id": 1,
    "source": "web",
    "client": "…",
    "created_at": 1760000000
  },
  {
    "kind": "sync_token",
    "key": "sync_token:1",
    "id": 1,
    "repo_id": "…",
    "repo_name": "Docs",
    "device_name": "laptop",
    "peer_ip": "192.0.2.10",
    "client_version": "9.0.0",
    "created_at": 1760000000,
    "last_sync_at": 1760000000,
    "expires_at": 1762592000
  },
  {
    "kind": "device_trust",
    "key": "device_trust:1",
    "id": 1,
    "device_id": "…",
    "device_name": "phone",
    "created_at": 1760000000,
    "expires_at": 1762592000
  }
]
```

需要 `device.read`。

## 解绑设备 {#delete-api2-devices}

`DELETE /api2/devices/`

吊销一个凭据。支持两种寻址：

- `platform` + `device_id`（表单字段）吊销该设备持有的全部凭据——官方客户端发这种。响应会给出删除计数：`{"success": true, "deleted_api_tokens": 0, "deleted_s2fa_tokens": 0, "deleted_sync_tokens": 1}`。
- `kind` + `id` 吊销清单里的单行。响应会指明被吊销的条目：`{"success": true, "revoked": "sync_token", "id": 1}`。

**响应 `200`** —— `kind` + `id` 寻址返回 `{"success": true, "revoked": "sync_token", "id": 1}`；`platform` + `device_id` 寻址返回上面三个 `deleted_*` 计数。需要 `device.write`。

**Seafile** —— `GET`/`DELETE /api2/devices/` 上游存在，寻址方式相同；Nanofile 的响应增加了额外凭据类型与 `kind` 标记。`api-keys` 与 `credentials` 是 Nanofile 独有。
