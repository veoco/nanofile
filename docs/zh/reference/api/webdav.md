# WebDAV

把资料库挂载成网络驱动器。实现是最小化的 WebDAV 提供者，面向 Windows、macOS、davfs2/gvfs 与移动端使用的功能，不是通用 WebDAV 服务器。

源码：`server/src/webdav/`；测试：`server/tests/webdav_test.rs`。

## 端点

```
/dav/{repo_id}/
/dav/{repo_id}/{path}
```

资料库根是 `/dav/{repo_id}/`；`{path}` 是资料库内路径，按段百分号编码。官方 Seafile 的 WebDAV 扩展用 `/seafdav`；Nanofile 用 `/dav` 并把资料库 id 放进路径，每个地址都是自包含的。

## 认证

HTTP Basic：用户名是账号**邮箱**，密码是**WebDAV API 密钥**（在**设置 → API 密钥**里用 WebDAV 预设创建）。这与 Seafile 不同——那里密码是账号密码：Nanofile 的密钥是受限的（`webdav.read` 只读挂载，`webdav.read` + `webdav.write` 读写），并可单独吊销。

失败请求返回 `401` 与 `WWW-Authenticate: Basic realm="nanofile webdav"`；同一地址连续失败会被限流（`429`）。`server.webdav_enabled` 关闭或资料库加密时返回 `403`——WebDAV 没有传递库密码的通道。

## 方法

| 方法 | 行为 |
| --- | --- |
| `OPTIONS` | `200`，`DAV: 1, 2`，`Allow: OPTIONS, GET, HEAD, PUT, MKCOL, DELETE, PROPFIND, PROPPATCH, MOVE, COPY, LOCK, UNLOCK`。 |
| `PROPFIND` | `207 Multi-Status`，列出资源本身，带深度时还列出后代。 |
| `GET` | 文件字节；目录返回 `405`。 |
| `HEAD` | 与 `GET` 相同的头，无正文。 |
| `PUT` | 创建或替换文件（创建 `201`，替换 `204`）。 |
| `MKCOL` | 创建目录（`201`）；已存在 `405`，父目录缺失 `409`。 |
| `DELETE` | 删除文件或整棵目录（`204`）。 |
| `MOVE` | 库内移动（创建 `201`，替换 `204`）。 |
| `COPY` | 库内复制（创建 `201`，替换 `204`）。 |
| `PROPPATCH` | 接受并返回 `207` 空结果；不保存任何属性。 |
| `LOCK` | 接受，返回 `200` 与生成的 `opaquelocktoken`；WebDAV 锁令牌不保存、不阻塞请求。Seafile 文件锁另行检查（见下）。 |
| `UNLOCK` | `204`。 |

写方法需要密钥的 `webdav.write` 能力与资料库 `rw` 权限；否则 `403`。

错误会区分常见失败原因，而不是统一变成 `500`：被其他账号锁定的路径在 `PUT`/`DELETE`/`MOVE`/`COPY` 上返回 `423`，源不存在返回 `404`，目标是自身/祖先/子树或操作被禁止返回 `403`，无效的 `Depth`/请求返回 `400`，父目录缺失或不是目录（以及提交冲突）返回 `409`，配额耗尽返回 `507`。

## PROPFIND

请求体可以为空、`<D:propfind><D:allprop/></D:propfind>`、`<D:propname/>`，或 `<D:prop>` 选择。服务端总是返回同一组固定属性，`<D:prop>` 选择不会裁剪：

| 属性 | 出现于 | 值 |
| --- | --- | --- |
| `D:resourcetype` | 所有资源 | 目录为 `<D:collection/>`，文件为空 |
| `D:displayname` | 所有资源 | 根为资料库名，否则为条目名 |
| `D:getcontentlength` | 文件 | 字节数；**目录不返回** |
| `D:getlastmodified` | 所有资源 | RFC 1123 日期 |
| `D:getetag` | 文件 | FS 对象 id，带引号——与 `GET` 的 `ETag` 相同 |
| `D:supportedlock` | 所有资源 | 空元素 |
| `D:lockdiscovery` | 所有资源 | 空元素 |

`Depth` 接受 `0`、`1` 与 `infinity`（默认）。文件上的 `Depth: infinity` 返回 `400`。结果超过 `server.max_propfind_entries`（默认 100,000）的列表会被拒绝而不是截断：`403` 与 RFC 4918 前置条件正文 `<D:error xmlns:D="DAV:"><D:propfind-finite-depth/></D:error>`，提示客户端改用更浅的深度。这与 seafdav 关闭无限深度时的行为一致。

`href` 是绝对路径（`/dav/{repo_id}/…`），百分号编码，目录带尾斜杠。

## GET 与 HEAD

响应带强 `ETag: "<fs_id>"`、按名称推断的 MIME、`Cache-Control: private, no-cache` 与文件字节。支持单个 `Range`（返回 `206` 与 `Content-Range`）；非空文件上不可满足的区间返回 `416` 与 `Content-Range: bytes */<size>`，零字节文件仍是 `200`。`If-None-Match` 在 `Range` 之前求值，所以匹配的校验值即使带区间也返回 `304`。`If-Range` 只在给出匹配的强 `ETag` 时保留区间：弱 `W/` 校验值或日期不匹配，返回完整的 `200` 正文且不带 `Content-Range`。`HEAD` 返回相同头、无正文。

## PUT

请求体边到达边写入块。目标的父目录必须存在（否则 `409`）；已有文件被替换，`201`/`204` 表示资源此前是否存在。被替换的文件不会进入文件回收站；更早的版本保留在资料库历史中。写入遵守 Seafile 文件锁：其他账号锁定目标时，`PUT` 返回 `423` 且原文件保持不变；`DELETE` 在同样条件下返回 `423`。WebDAV 的 `LOCK` 令牌不参与该检查（它只是兼容用的 no-op 令牌）。没有实现 `If-Match`/`If-Unmodified-Since`。

## MOVE 与 COPY

`Destination` 指定目标（`/dav/{repo_id}/{path}`；也接受绝对 URL）。目标必须在同一资料库（否则 `403`），父目录必须存在（`409`）。目标已存在且 `Overwrite: F` 返回 `412`；默认 `T` 会替换。源必须存在（`404`）。目标是源自身、源的祖先，或位于被移动/复制的目录内部时，会在任何修改前返回 `403`；源或已有目标被锁定时返回 `423`。

覆盖式 `MOVE` 或 `COPY` 在一个提交里替换目标：目标被原子替换；源或目标校验失败时，当前目录树保持不变。被替换的目标不会进入文件回收站；其内容保留在资料库的提交历史中。

`MOVE` 与 `COPY` 都按整棵树处理。对目录只接受 `Depth: infinity`；`Depth: 0`、`Depth: 1` 与其他值都返回 `400`。对文件，`Depth: 0` 与 `Depth: infinity` 被接受，其他值返回 `400`。

`MOVE` 会把源上按路径关联的附属数据——星标、标签、元数据记录与人物标签扫描状态——带到目标；`COPY` 不会带上它们，被替换的目标也不会把自己的旧附属数据传给新条目。在同一路径上替换文件内容的 `PUT` 保留该路径原有的附属数据。

同库 `COPY` 是引用复制：新目录项指向源的 `fs_id`，块共享而不复制。

## 已知限制

不保存 `PROPPATCH`，不强制执行 WebDAV `LOCK` 令牌，没有 `If-Match`/`If-Modified-Since`，没有 `REPORT`，没有 ACL 属性。通过同步或 REST 创建的 Seafile 文件锁会在 `PUT`/`DELETE`/`MOVE`/`COPY` 上生效。加密资料库完全不做。完整清单见[兼容性页](/zh/reference/api/compatibility#webdav)。
