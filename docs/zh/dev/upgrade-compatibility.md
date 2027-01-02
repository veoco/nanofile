---
description: 本服务仍会读取哪些由旧版本写入的数据，以及每个兼容层何时可以移除。
---
# 升级兼容性

Nanofile 会读取自 0.1.0 起每个版本写入的数据：0.1.0 是最低支持的可升级来源版本，处于该下限的部署可以直接升级到当前版本，不需要中间版本，也不需要手工转换数据。

下面这些层是升级契约，不是遗留代码：每一层都让升级或恢复无需手工转换即可继续工作。删除任何一层之前，都必须先在发布说明中提高最低支持的可升级来源版本，并在同一次改动中更新本页。

## 兼容层

| 兼容层 | 旧数据的写入版本 | 代码位置 | 移除条件 |
|---|---|---|---|
| 遗留的扁平块布局迁移（`blocks/<2hex>/<id>` → 按资料库分目录），包括 `migrate-blocks` 命令行 | ≤0.1.14 写入的块，当时 `blocks/` 还是单一的 `blocks/<2hex>/<id>` 目录树 | `server/src/fs/core/block_migration.rs`、`infra/src/storage/block_store.rs` 中的遗留辅助函数、`server/src/main.rs` 的启动流程 | 当最低来源版本为 0.1.15 或更新时可移除。 |
| 块加密转换与无头部密文读取，包括 `convert-blocks` | 明文块由 ≤0.1.12 写入，无头部密文由 0.1.13–0.1.14 写入；并且 `storage.block_encryption_mode` 为 `off` 时仍会创建明文存储 | `server/src/fs/core/block_encryption_convert.rs`、`infra/src/storage/encrypting_block_store.rs`、`lazy` 启动窗口 | 只能随存储格式决策一起移除：它也是把现有明文存储就地加密的方式。 |
| 为无头部块少报 6 字节而做补偿的范围读取 | 同上两个版本，现已由上一行的转换处理 | `server/src/fs/core/download.rs`、`server/src/http/download.rs` | 当所有存储都已完成转换，且 `storage.block_encryption_mode` 不再是 `off`/`lazy` 时可移除。 |
| 遗留密码哈希（`hex(salt):hex(hash)`，不含 cost） | ≤0.1.14；登录成功时惰性重哈希 | `server/src/service/auth/password.rs` | 只有在为自 0.1.15 起从未登录过的账号强制重置密码后，才能移除。 |
| 明文同步令牌（启动时补上 `enc1:` AEAD 前缀） | ≤0.1.14 | `server/src/repository/sync_token.rs`、`server/src/main.rs` 的启动流程 | 当最低来源版本为 0.1.15 或更新时可移除；在此之前启动扫描必须保留，这样恢复旧备份仍然可用。 |
| 由占位符派生的通知签名密钥（`nanofile-notification-secret`） | v0.1.0 的配置模板 | `server/src/main.rs` | 当最低来源版本为 0.1.2 或更新时可移除。 |
| `instance_meta` 中缺失的会话指纹行 | 这不是旧的应用数据：它是升级时避免让所有人退出登录的方式 | `server/src/service/auth/session_fingerprint.rs` | 除非会话策略改变，否则保留。 |
| 旧的缩略图尺寸与文件名方案（数据库清理迁移 + 启动时清理缓存 + 惰性删除 `{path}_{size}.png`） | ≤0.1.14 的界面与命名 | `server/src/service/fs/thumbnail.rs`、`migration/src/m20260918_000002_purge_legacy_thumbnail_sizes.rs`、启动流程 | 当最低来源版本为 0.1.15 或更新时可移除，或整体清理一次缩略图缓存后移除。 |
| 锁路径以 `/` 开头存储（读取时规范化，惰性重写） | ≤0.1.22 | `server/src/fs/core/lock.rs`、`server/src/service/fs/file.rs` 与 `dir.rs` 中的查找逻辑 | 当最低来源版本为 0.1.23 或更新时可移除；锁记录是临时数据，因此做一次归一化也可以移除。 |
| 旧扁平文件标签（`file_tags(repo_id, file_path, tag_name)`） | 0.1.0–0.1.8；0.1.9 的标签重设计原本会直接丢弃它们 | `migration/src/m20260807_000001_stage_legacy_file_tags.rs` 暂存旧行，`migration/src/m20270102_000002_backfill_legacy_file_tags.rs` 创建标签定义与关联 | 当最低来源版本为 0.1.9 或更新时可移除。 |
| 活动详情回退到 `activities.detail` JSON（`item_count = 0`） | ≤0.1.22 | `server/src/service/activity/mod.rs` | 只有在 `activity_items` 的一次性补扫发布后才能移除；旧记录没有别的来源。 |
| 明文 TOTP 种子（无 `totp1:` 前缀） | ≤0.1.14 | `infra/src/crypto/totp_encryption.rs` | 当存在对 `user_2fa.totp_secret` 的启动重写时可移除（种子记录本身就是数据，只靠版本下限没有用）。 |
| 明文令牌值（无 `enc1:` 前缀） | ≤0.1.14 的同步令牌、瞬态 SSO（单点登录）记录、队列邮件与已保存的密钥类设置 | `infra/src/crypto/token_encryption.rs` | 当所有值都在启动时被重写后可移除；同步令牌的启动扫描已经覆盖了它那一半。 |
| `notification.accept_legacy_event_tokens` 开关（接受用未拆分根密钥签名的事件 JSON Web Token（JWT）） | v0.1.0–v0.1.9 的外部发布者；该开关默认关闭 | `server/src/notification/handler.rs`、`infra/src/settings/catalog.rs`、`infra/src/config.rs` | 在发布一个宣布它、并让它默认保持关闭的版本之后移除。 |
| 遗留默认配置路径 `./config.toml` | 0.1.18 及更早的部署 | `infra/src/config.rs` | 当最低来源版本为 0.1.19 或更新，且升级指南已告知运维人员移动该文件时可移除。 |
| 改名的设置与配置键（配置文件键、环境变量、serde 别名、已保存的设置行） | ≤0.1.19 | `infra/src/config.rs`、`infra/src/settings/mod.rs`（`RENAMED_KEYS`）、各重命名迁移 | 当最低来源版本为 0.1.20 或更新时可移除（四个输入层各有自己的时间点）。 |
| 会接管二进制旁边 `data/` 目录的首次运行探测 | 首次运行设置页（0.1.19）之前的部署 | `server/src/setup/plan.rs` | 当首次运行设置不再需要这一提示时可移除；两种选择风险都低。 |
| 遗留的 `history.write` 能力 id | 0.1.15–0.1.24 期间签发的密钥，其存储的能力列表可能仍写着它 | `migration/src/m20261130_000003_strip_retired_capabilities.rs` | **已于 0.1.26 移除**：该迁移一次性重写存储的行，使能力解析器重新严格。 |

## 按设计永久保留

数据库迁移链只追加：已经发布的迁移从不被编辑、重命名或删除，包括 no-op 占位迁移（如 `migration/src/m20260604_000003_create_sdoc_comments.rs`）以及重命名与数据清理迁移。删除一个已应用的迁移会让 sea-orm 拒绝打开数据库：版本仍记录在 `seaql_migrations` 中，而它指向的文件已不存在，后续所有迁移都会被挡住。因此，即使某个转换的输入已不可能存在，它失去的也只是上表所列的读侧代码，迁移本身保留。

## 已删资料库的回收站快照

现在删除资料库时，会在内容归档之外写入一份带版本的可恢复状态快照（资料库属性，含客户端加密参数、成员、标签、收藏、元数据与人脸扫描记录）。由早于快照机制的版本创建的回收站条目没有这一行。

通过 API 恢复这类旧条目会返回 `409`：缺失的属性包含加密材料，用默认值重建可能把加密资料库静默变成不可读的明文。内容归档会原样保留。请从备份恢复，或在核对该旧条目内容后使用运维工具修复；升级后新删除的资料库会带快照，可正常恢复。

## 重复的元数据与缩略图行

元数据与缩略图表过去允许重复的业务键。迁移 `m20270102_000002_metadata_unique_keys` 会为每个键保留最新的一行（id 最大者）——`metadata_config` 每库一行，`metadata_records` 每（库、路径、键）一行，`thumbnails` 每（库、路径、尺寸）一行——然后建立唯一索引。无需运维操作。加入内容标识列之前写入的缩略图行 `fs_id` 为空；这类缩略图第一次被请求时会重新生成，而不是直接返回旧缓存。

## 不属于升级兼容性的内容

- **Seafile 协议兼容性。** `/api2/`、`/api/v2.1/` 接口、`/seafhttp` 端点、同步线上格式，以及加密资料库的 magic 与 `pwd_hash`，单独记录在 [Seafile 兼容性](/zh/dev/protocol)：那是与其他实现之间的兼容，不是与 Nanofile 自己的旧数据兼容。
- **0.1.25 添加、0.1.26 移除的 URL 过渡垫片。** 它们是给客户端的过渡拼写，不是旧数据，现在已删除：被移除的 `/avatars/...`、`/api/transfers/blks/...` 与 `/settings/{devices,display-name,language,avatar}/` 拼写列在[行为差异](/zh/reference/api/compatibility#behaviour)中；客户端必须使用当前路由。
- **已失效的 `blocks/.block_layout` 文件。** 0.1.26 起不再写入或读取它；它只是遗留的记账文件，可以从数据目录中删除。

## 如何审计

每个保留层的入口都带有注释 `// Upgrade compatibility: see docs/dev/upgrade-compatibility.md`，因此

```bash
grep -rn "Upgrade compatibility" server infra
```

会列出表格背后的代码。移除任何一层都从发布说明开始：先提高最低支持的可升级来源版本；注释与表格行在同一次改动中删除，不能更早。
