---
description: Nanofile 接受的四种凭据、两步验证、会话，以及 API 密钥的能力模型。
---

# 认证与凭据

Nanofile 接受四种凭据。[概述](/zh/reference/api/#authentication) 列出哪种接口面接受哪一种；本页解释每种凭据如何获取、限定范围与吊销。

::: tip 在线试一下
用[交互式参考](/zh/reference/api/interactive)在浏览器里直接发这些请求。那里请用 API 密钥而不是密码：密钥不需要 OTP 验证码，也不依赖浏览器会话。
:::

## 账号令牌

账号令牌由 [`POST /api2/auth-token/`](/zh/reference/api/operations/post-api2-auth-token) 用账号的用户名与密码换取，之后以 `Authorization: Bearer <token>`（旧式 `Authorization: Token <token>` 也可以）发送到所有 API 接口。令牌一直有效，直到被吊销，或到 `auth.api_token_ttl_days`（默认 180 天）为止；过期后请求返回 `401`。该寿命至少为 1 天：`0` 会被设置保存和启动校验拒绝，不再表示“永不过期”；同一正数寿命适用于记住我的 Web 会话以及邀请、client-login 与 SSO 交接。

登录接口接受 `multipart/form-data` 请求体与设备信息（`platform`、`device_id`、`device_name`、`client_version`），会话列表会显示这些字段。`GET /api2/auth/ping/` 对任何有效凭据返回 `"pong"`，是检查凭据最省事的方式。[`POST /api2/logout-device/`](/zh/reference/api/operations/post-api2-logout-device) 吊销本次请求使用的令牌；只有会话 Cookie 时无法指明要吊销哪个令牌。

### 两步验证

一次性密码（OTP）不在请求体里，而是走请求头，与 seahub 一致：

| 请求头 | 含义 |
| --- | --- |
| `X-SEAFILE-OTP` | 6 位基于时间的一次性密码（TOTP）验证码。 |
| `X-SEAFILE-S2FA` | 之前登录并要求记住本设备时签发的两步验证设备信任令牌；再次登录时用它代替 TOTP 验证码。 |
| `X-SEAFILE-2FA-TRUST-DEVICE` | 设为 `1` 表示信任该设备 90 天。 |

要求信任设备且验证码正确的登录，响应还会带 `X-Seafile-S2FA` 头，携带的就是这个设备信任令牌。保存该值，下次从同一设备登录时作为 `X-SEAFILE-S2FA` 发送即可跳过验证码。

被拒绝的登录返回 `400`，形状是 DRF 的序列化错误（`{"non_field_errors": ["…"]}`）。消息覆盖账号禁用、邮箱未验证、尝试过多、缺少 OTP（同时设置 `X-Seafile-OTP: required` 头）与 OTP 无效。连续失败会让客户端地址在 `auth.lockout_duration_secs` 内被锁定。

### 客户端登录

官方客户端在令牌接口之上还有两条浏览器流程：

- **在浏览器中打开** —— `POST /api2/client-login/` 签发一次性令牌；客户端随后打开 `{site_url}/client-login/?token=…`，页面先显示确认表单。读者提交后才完成浏览器登录（跨站导航无法静默替换已有会话）。令牌 30 秒后过期，且要求账号凭据，不接受 API 密钥。
- **单点登录** —— `POST /api2/client-sso-link/` 启动移动端与桌面端使用的流程。创建调用按协议匿名；返回的链接始终使用配置的 `server.site_url`（从不使用请求的 `Host`），并按客户端地址限流（`auth.sso_link_max_per_hour`）。`GET /api2/client-sso-link/{token}/` 轮询它：先是 `waiting`，然后 `success` 带账号名与 `apiToken`，或 `error`。链接只能在浏览器首次打开后的 300 秒内完成；已完成流程也只在同一窗口内持续返回同一个 `apiToken`，之后轮询返回 `{"status":"error"}`。客户端把它存为账号令牌。
  `server.sso_enabled=false` 会关闭整个本地浏览器 SSO 流程：创建或轮询链接返回 `403`，入口页与完成页返回 `400` 与 `Feature is not enabled.`，`server-info` 也不再广告 `client-sso-via-local-browser`。尚未完成的链接在重新开启该开关前不可用；独立的 `/client-login/` 交接流程不受影响。

被远程擦除的客户端向 [`POST /api2/device-wiped/`](/zh/reference/api/operations/post-api2-device-wiped) 上报自己，该调用吊销这台设备的 API 令牌、同步令牌与两步验证设备信任，以及该账号未使用的 ZIP 下载链接与通知 JWT；其他设备与 API 密钥不受影响。调用按协议公开——用被吊销的令牌自身认证，放在 `Authorization` 头或表单字段里——并拒绝没有设备信息的令牌（`400`、`token has no device`）或仍处于两步验证等待状态的令牌。

## 会话

在 `/accounts/login/` 登录后设置 `seahub-session` Cookie。改变状态的请求还必须发送与 `sfcsrftoken` Cookie 匹配的 `X-CSRFToken`。密钥管理接口只接受账号会话（该 Cookie，或账号令牌），从不接受 API 密钥或同步令牌。

## API 密钥

API 密钥是 Nanofile 自己的凭据，供脚本与第三方工具使用：一组可独立授予的能力，加上资料库范围。这不属于 Seafile 的 API，官方客户端也不使用。密钥像账号令牌一样以 `Authorization: Bearer <key>` 发送，范围受其能力与资料库限制。这些限制只针对 API 密钥：账号令牌与浏览器会话满足所有能力，因此 Seafile 客户端在 repo-tokens、download-info、set-password 与 default-repo 上的行为与上游一致。

### 能力 {#capabilities}

能力按域分组：

| 域 | 能力 id |
| --- | --- |
| account | `account.read`、`account.write` |
| device | `device.read`、`device.write` |
| library | `library.read`、`library.create`、`library.update`、`library.delete`、`library.password` |
| file | `file.read`、`file.write`、`file.delete` |
| trash | `trash.read`、`trash.write` |
| history | `history.read` |
| sharing | `share_link.read`、`share_link.write`、`upload_link.read`、`upload_link.write` |
| metadata | `metadata.read`、`metadata.write`、`tag.read`、`tag.write` |
| discovery | `star.read`、`star.write`、`activity.read`、`search.read`、`search.write`、`search.reindex` |
| sync | `sync.read`、`sync.write`、`sync.token` |
| notification | `notification.read` |
| webdav | `webdav.read`、`webdav.write` |
| admin | `admin.user.read`、`admin.user.write` |
| key | `key.read`、`key.write`（保留：永不授予，因为密钥管理只接受会话） |

写能力隐含对应的读能力；`sync.token` 还隐含 `sync.write` 与 `sync.read`。少数授予会走得更远：`trash.write` 隐含 `file.delete`（进而 `file.write` 与 `file.read`）；`history.read` 隐含 `file.read`；`metadata.read` 隐含 `library.read`；`tag.read` 隐含 `metadata.read`；`search.write` 与 `search.reindex` 隐含 `search.read`。目录接口的 `implies` 字段与创建后的密钥能力列表都会给出实际生效的集合。未知 id 会被拒绝。每个接口页都写明它需要的能力。实时清单是 [`GET /api/keys/catalog/`](/zh/reference/api/operations/get-api-keys-catalog)，它同时返回每个能力的 `enforced_by` 路由、`implies` 闭包与预设。`notification.read` 把关的是一个永远返回 `0` 的 seahub 兼容接口。

### 预设

目录接口会返回预设；它们展开为普通的能力集合，保存前可以修改。

| 预设 | 用途 |
| --- | --- |
| `sync_client_rw`、`sync_client_ro` | 第三方同步客户端 |
| `webdav_rw`、`webdav_ro` | WebDAV 客户端 |
| `ci_upload` | 上传进一个资料库，不带删除权限 |
| `readonly_all` | 用户接口面上的只读，包含 WebDAV 读取 |
| `full` | 除 `admin.*` 与保留的 `key.*` 之外的全部 |

### 有效期与范围

创建密钥时必须且只能给一个有效期字段：`expires_in_days`、`expires_at`（Unix 秒）或 `never`。服务器可能设上限（`auth.api_key_max_ttl_days`）。密钥要么是账号级（`all_repos: true`），要么限定在显式的 `repo_permissions` 列表上，每项是 `{"repo_id": "…", "permission": "r" | "rw"}`；限定范围的密钥至少需要一个条目，两种形式不能混用。

密钥只在创建时返回一次。列表与读取接口只暴露前 8 个字符（`key_prefix`），从不返回密钥本身。

### 密钥管理只接受会话

`/api/keys/` 下的接口接受浏览器会话，但从不接受 API 密钥：能创建或读取其他密钥的密钥，就能扩大自己的权限。它们在参考里标的是会话 Cookie 安全要求而不是 bearer 令牌，Playground 也无法调用。

### 凭据清单与设备

还有两组读取接口。`GET /api/credentials/` 列出账号的客户端会话、浏览器会话、同步令牌与两步验证设备信任——外加只读的 `api_key_count`，因为 API 密钥本身在 `/api/keys/` 下管理——并带吊销所需的元信息；`DELETE /api/credentials/{kind}/{id}/` 吊销其中一条。`GET /api2/devices/` 是 Seafile 兼容的设备列表，`DELETE /api2/devices/` 解绑设备，用 `platform` + `device_id` 或清单行的 `kind` + `id` 寻址，同时吊销它背后的凭据。

## 同步令牌

资料库同步令牌绑定一个资料库，只被 `/seafhttp/` 接受。官方客户端从资料库的 download-info 接口取得它；带 `sync.read`/`sync.write` 的 API 密钥也可以在同一库范围内调用同步协议。账号令牌与 seahub 一样按读权限签发；令牌本身不携带权限，`/seafhttp` 的写请求仍按调用者当前成员权限判断。只读绑定（`r`）的 API 密钥不会从 repo-tokens 或 download-info 取得令牌，因为令牌不携带密钥上限；它可以直接把密钥作为 `Seafile-Repo-Token` 做只读同步。需要长期同步访问而又不想持有账号密码的客户端，应该用密钥，而不是为每个库签发令牌。

## 接口在哪里

凭据相关接口在[交互式参考](/zh/reference/api/interactive)的 **认证** 与 **API 密钥与凭据** 分组里，账号与设备接口在 **账号与管理** 分组里。每个接口在侧边栏都有自己的页面。
