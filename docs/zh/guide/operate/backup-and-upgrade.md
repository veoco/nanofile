---
description: 备份数据库与块、恢复，并安全升级。
---
# 备份、恢复与升级

**适合谁：** 对数据与版本负责的运维人员。**前置条件：** 一个备份目标，以及停服务的权限。

## 要备份什么

| 内容 | 是否必须 | 说明 |
|---|---|---|
| 配置文件（或环境变量的来源） | **必须** | 里面有主密钥 `server.secret_key`；丢失或更换它都会让加密数据无法恢复。见下方警告。 |
| `nanofile.db` | **必须** | 账号、资料库结构、分享链接、已保存的设置。 |
| `blocks/` | **必须** | 文件块的唯一副本，没有它就没有任何文件内容。 |
| `index/` | 可选 | 全文索引，可以由 `blocks/` 重建。 |
| `thumbnails/` | 可选 | 缩略图缓存，可由 `blocks/` 重建。 |
| `avatars/` | **建议备份** | 用户上传的头像原图——唯一副本，不存放在 `blocks/` 或数据库里。原图在时派生尺寸可重建，但该目录一旦丢失，原图无法恢复，只能让用户重新上传。 |
| `temp/` | 不需要 | 上传暂存与请求临时文件；恢复数据不需要这里。 |

::: danger
**丢失或更换主密钥，都会让由它加密的数据无法读取。**

- 备份配置文件，或提供 `server.secret_key` 的那个来源，并在服务器之外留一份副本。
- 丢失主密钥：同步客户端失效，TOTP 种子、队列邮件、已保存的密钥类设置与加密块都无法解密。
- 更换主密钥：下次启动时所有会话退出登录（服务端记录密钥指纹），同步客户端被打断，上述机密数据同样无法解密。
- 开了静态加密时，块密钥由 `storage.encryption_key` 提供——写在 `config.toml` 里，或通过 `NANOFILE_STORAGE_ENCRYPTION_KEY`/`_FILE` 提供（环境变量覆盖文件）。没有设置时由 `server.secret_key` 派生。服务端从不把这个密钥写回 `config.toml`，所以若它只来自环境变量，该来源要单独备份。

见[主密钥](/zh/guide/admin/security#主密钥)。
:::

配置与数据目录的位置见[数据目录](/zh/guide/configure/data-directory)。

## 停机备份（最省心）

```bash
sudo systemctl stop nanofile          # 或 docker stop nanofile
cp -a /opt/nanofile/config.toml /backup/
cp -a /opt/nanofile/data /backup/
sudo systemctl start nanofile
```

停掉服务后整体复制，数据库与块目录天然是同一时刻的状态，不必考虑 WAL 与顺序。

如果开了静态加密，块密钥的来源也要一起备份。密钥写在 `config.toml` 的
`storage.encryption_key` 时，它会随配置文件一起备份；若通过
`NANOFILE_STORAGE_ENCRYPTION_KEY` 或 `NANOFILE_STORAGE_ENCRYPTION_KEY_FILE` 提供，
环境变量会覆盖文件里的值，且不会被写回配置，所以要单独备份该来源——只备份配置文件
会让块解不开。

## 不停机备份

服务还在跑时做备份，这两点要注意：

- **不要直接复制数据库文件。** 它工作在 WAL 模式下，未合并的 `nanofile.db-wal` 会让复制出来的库停在旧状态。用 SQLite 自己的备份命令（需要主机上有 `sqlite3`）：

  ```bash
  sqlite3 /opt/nanofile/data/nanofile.db ".backup /backup/nanofile.db"
  ```

- **顺序：先备份数据库，再复制 `blocks/`。** SQLite 快照在开始时保持一致，而上传是先写块、后提交引用它的 commit。先取的数据库快照只会引用已经在磁盘上的块，之后复制块目录必然把它们全包含进来；期间多写的块没人引用，交给垃圾回收清理。反过来才危险：在块复制与数据库快照之间提交的 commit 可能引用复制时还不存在的块，恢复出的数据库就会指向缺失的块。

## 恢复

1. **停服务。**
2. **放回配置文件**，主密钥必须与备份时的那份一致。换了主密钥会在下次启动时让所有会话退出（服务端会记录密钥指纹），打断同步客户端，并让 TOTP 种子、队列邮件、已保存的密钥类设置以及由它派生的加密块无法使用。
3. **把数据库恢复到一个没有遗留 WAL 文件的数据目录。** 把整个备份恢复进一个全新的空数据目录。如果必须在原目录就地覆盖 `nanofile.db`，先停服务并删除 `nanofile.db-wal` 与 `nanofile.db-shm`，否则 SQLite 会把上一个实例的 WAL 重放进刚恢复的数据库。
4. **放回 `blocks/`**。
5. **检查权限**：运行服务的用户要对这些文件可读写；容器里是 uid/gid `1000:1000`（`chown -R 1000:1000 data`）。
6. **启动并看日志**：日志在哪见[维护](/zh/guide/operate/maintenance)。
7. **可选校验**：`nanofile verify-blocks` 会逐块核对内容与其 SHA-1，见[命令行](/zh/reference/cli)。

`index/` 不必强求一致：索引与另一套块目录混在一起时，把索引目录清空让它重建最简单。

**静态加密的部署**：`blocks/` 依赖块密钥与 `storage.block_encryption_mode`，这两者与块必须一起备份、一起恢复。块密钥是 `config.toml` 里的 `storage.encryption_key`，或 `NANOFILE_STORAGE_ENCRYPTION_KEY`/`_FILE`（环境变量优先）；服务端不会把它写回 `config.toml`。没有设置时由 `server.secret_key` 派生，因此恢复主密钥也就恢复了块密钥。详见[安全](/zh/guide/admin/security#at-rest-block-encryption)。

`blocks/` 里还有加密迁移写下的记账 dotfile：`.encryption_converted`。它随目录一起备份；恢复时丢了完成标记，代价是下次启动在后台补一遍转换，不是丢数据。0.1.26 之前版本留下的 `.block_layout` 已不再读写。

## 升级

1. **先备份。**
2. **停服务。**
3. **换二进制**：解开新归档，替换旧的那个文件；容器则是改镜像 tag 后重建容器。
4. **启动**，确认版本号（网页左下角）与日志都没有异常。
5. **看日志**：数据库迁移与块布局迁移都在启动时同步执行，早于服务器开始监听；任何一项失败都会导致启动失败，日志里会写明原因。任务管理列的是后台作业（例如 lazy 静态加密转换），不是迁移。见[监控](/zh/guide/operate/monitoring)。

几点值得一提：

- **别指望降级。** 数据库迁移只向前走，用旧版本打开新库可能直接起不来——所以第 1 步的备份不是可选项。
- **改名的设置会自动迁移。** 旧键名仍会被读取，已保存的值在升级时迁到新键，不需要手工改配置文件。
- **静态加密**：一直以 `on` 模式运行的部署没有转换完成标记。升级后的第一次启动会进入迁移读窗口并在后台写下标记，不需要人工步骤；这次启动的日志里会有告警，转换被中断也会续跑。见[静态加密块存储](/zh/guide/admin/security#at-rest-block-encryption)。
- **后台运行的部署**：换完二进制 `systemctl restart`（见[后台运行与自启动](/zh/guide/deploy/running-in-background)）；Windows 服务同样要先停再换，见[Windows 服务与桌面托盘](/zh/guide/deploy/desktop-and-service)。
- **容器**：`docker compose pull && docker compose up -d`，数据卷保持不变；升级后若权限不对，先 `chown -R 1000:1000 data`（见[Docker 部署](/zh/guide/deploy/docker)）。
- **旧数据格式仍会被读取。** 兼容层与最低可升级版本见[升级兼容性](/zh/dev/upgrade-compatibility)。

## 验证

- 对恢复出的块目录跑 `nanofile verify-blocks`，通过。
- 恢复出的实例版本一致，测试下载正常。
- 启动日志显示迁移均已成功完成。

## 版本渠道

| 标签 | 含义 |
|---|---|
| `ghcr.io/veoco/nanofile:latest` | 默认分支上的最新发布 |
| `ghcr.io/veoco/nanofile:vX.Y.Z`、`vX.Y` | 固定版本，生产环境推荐 |
| `ghcr.io/veoco/nanofile:edge` | nightly：每天 UTC 10:00 检查最新提交，只有当天有新提交时才构建；没有新提交就沿用上一次的镜像。包含尚未发布的改动。 |

预编译归档只有发布版本（`vX.Y.Z`），没有 `edge` 对应物。

## 相关

- [数据目录](/zh/guide/configure/data-directory) — 各个目录里有什么。
- [维护](/zh/guide/operate/maintenance) — 日志、垃圾回收与校验命令。
- [安全](/zh/guide/admin/security) — 主密钥与静态加密。
- [命令行](/zh/reference/cli) — `verify-blocks`、`verify-dir-order`、`migrate-blocks`。
