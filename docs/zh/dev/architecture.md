# 架构

Nanofile 是一个包含五个 crate 的 Cargo workspace。依赖方向是单向的：`base → infra → server`；`migration` 与 `inference` 由 `server` 使用，而 `inference` 只依赖两个数值内核库。

| Crate | 职责 |
|---|---|
| `base` | 纯类型、`AppError`、路径规范化、MIME 与 User-Agent 助手。默认不依赖 axum 或数据库，除非启用 `with-axum` / `with-sea-orm` feature。 |
| `infra` | 数据库实体与连接、配置、加密、块存储、序列化、限流、设置目录与运行时快照、事件。 |
| `server` | HTTP handler 与页面、service、`AppState`、Seafile 同步协议、WebDAV、网页界面、文件系统引擎、沙盒、任务与可选托盘。 |
| `inference` | 内嵌模型的定计划推理运行时：算子执行器、f32 内核与生成好的计划。无 ONNX 解析器，不依赖 server。 |
| `migration` | SeaORM 数据库迁移。 |

## `server` 内部

| 模块 | 职责 |
|---|---|
| `handler` | HTTP 端点：同步 API、REST API、上传、下载。对 service 的薄适配；协议/页面适配器可以直接使用文件系统引擎。 |
| `ui` | Askama 渲染的网页及其表单处理，包括管理后台。 |
| `http` | `handler`、`ui`、`webdav` 共享的表现层支持：文件下载响应构造（Range、ETag、Content-Disposition）与有界 multipart 读取。 |
| `service` | 业务逻辑与用例：认证、同步、文件、分享、动态、邮件、搜索、通知、权限、上传状态。它编排一个用例；跨表的原子操作由拥有事务的单个 repository 或 `fs` 方法完成——service 从不自己开事务（见「持久化与事务」）。 |
| `repository` | 账号、令牌、提交、文件与分享的数据库访问：trait 接口、SeaORM 实现、缓存装饰器、窄事务聚合，以及活动日志写入。 |
| `domain` | 共享授权模型：能力、凭据、资料库范围、令牌过期、提交/`fs_id` 计算（`fs_id` 是目录对象的 SHA-1 标识）。不持有数据库或 HTTP 句柄。 |
| `fs` | Seafile 文件系统引擎：树操作、提交、合并、回收站、垃圾回收、块校验与迁移；也拥有跨提交/文件对象的多表事务操作。 |
| `middleware` | 认证与能力执行、CSP（Content-Security-Policy）、CSRF（跨站请求伪造）、请求上限、路由审计。 |
| `webdav` | 建立在同一套资料库与文件服务之上的 WebDAV 接口。 |
| `indexer` | 全文索引（Tantivy）与喂给它的沙盒提取器。 |
| `ocr` | 全文索引所用的 PP-OCRv6 tiny 推理、页面与文本行方向分类器及 DB/CTC 后处理。 |
| `sandbox` | 解析用户内容的受限子进程。 |
| `tasks` | 后台作业的注册表、队列、执行器与运行历史。作业体调用 service；service 通过 `service::index::IndexScheduler` 提交工作。 |
| `settings` | 分层设置服务：已保存的行、生效值与管理端保存路径。运行时快照（`RuntimeConfig`）位于 `infra::settings`。 |
| `startup`、`tray` | 自动启动注册与可选的桌面托盘。 |
| `restart`、`serve`、`app`、`routes` | 进程生命周期、监听器、路由与应用状态。 |

## 领域模型

`domain` 放的是授权模型而不是持久化实体：`Capability`/`CapabilitySet`（路由表按方法字符串分类）、`Credential`（会话、API 密钥或同步令牌及其资料库范围）、`RepoScope`（每个绑定库的 `r`/`rw` 上限，读写过滤分开）、令牌过期规则、设备与会话来源取值，以及仓储返回的 API-key 视图（`ApiKeyLookup`、`ApiKeyBinding`）。它可以引用 `infra::entity` 的数据形状，但不持有数据库连接或 HTTP 类型；需要成员行的检查位于 `service::permission`。

## 依赖规则

分层是目录约定；下表中的 repository 边界另有编译器强制，其余方向由 CI 里的 `tools/check-layering.mjs` 检查：

| 模块 | 不得引用 |
|---|---|
| `repository` | `service`、`handler`、`ui`、`webdav`、`middleware`、`tasks`、`sandbox`、`app`、`routes`、`fs` |
| `domain` | `repository`、`service`、`handler`、`ui`、`webdav`、`middleware`、`tasks`、`sandbox`、`app`、`routes` |
| `fs` | `service`、`handler`、`ui`、`webdav`、`middleware`、`sandbox`、`app`、`routes` |
| `sandbox` | `service`、`handler`、`ui`、`webdav`、`middleware`、`tasks`、`app`、`routes` |
| `service` | `handler`、`ui`、`webdav`、`middleware`、`settings`、`app`、`routes` |
| `tasks` | `handler`、`ui`、`webdav`、`middleware`、`app`、`routes` |
| `handler` | `repository`、`sandbox`、`app`、`routes` |
| `middleware` | `handler`、`ui`、`webdav`、`tasks`、`sandbox`、`app`、`routes` |
| `ui` | `handler`、`repository`、`tasks`、`sandbox`、`fs`、`app`、`routes` |
| `webdav` | `handler`、`ui`、`repository`、`app`、`routes` |
| `settings` | `handler`、`ui`、`webdav`、`middleware`、`app`、`routes` |

未列出的方向允许（例如 `service → repository`、`handler → service`、`repository → domain`）。以下四个例外是刻意保留的，理由写在守卫脚本里：

- `fs/core/gc.rs` 接收任务的 `JobContext` 用于进度与取消：GC 本身就是一个 job。
- `handler` 的协议/页面适配器（`handler/sync/`、`handler/web/{share_view,upload,zip_download,download}.rs`）直接使用块与树函数，而不是绕一层 service。
- `handler/async_batch.rs` 与 `handler/reindex.rs` 提交并读取后台作业。
- `service/{face_tags,index,mail}` 是作业体与索引调度器；任务系统是 service 层的执行器。

守卫检查的是**类型路径**：不允许引用 `repository` 的模块里出现 `crate::repository::...` 引用即失败。仓储聚合本身已不在 `AppState` 的公开形状里：`AppState` 按 facade 暴露 service 工厂（`state.file_service()`、`state.repo_service()` 等），而 `Arc<Repositories>` 放在 `service::registry::Services`，其访问器是 `pub(in crate::service)`。因此适配器根本叫不出这个句柄——适配器侧新增一条查询是编译错误，而不是评审意见。守卫保留句柄探测作为第二道防线，以防将来又出现裸字段。

`node tools/check-layering.mjs --report` 会打印 `DEBT` 基线（类型路径；为空），并检查 `service` 之外的模块没有调用 registry 访问器。新的违规会让门禁失败。基线按「方向 + 文件」登记，基线之外的文件会失败，因此债务无法增长；`--report` 还会列出不再命中的条目，可以直接删除。

两套基线都为空。handlers、Web UI、WebDAV 与 middleware 只通过工厂与 facade 访问仓储：文件浏览器、管理端任务控制台、同步与 Web 协议适配器、设置、认证、分享、回收站与账号页面现在都走 service（`service::fs::{browse,tree}`、`service::admin::{tasks,sandbox_page}`、`service::sharing::page`、`service::activity`、`service::mail::admin`、`service::auth::{session,client_login,two_factor,request}`、`service::permission`，以及 `service::facades` 里面向适配器的 facade）。保持这个做法：新查询放进拥有它的 service，并给适配器加工厂或 facade 方法，而不是把聚合传来传去。

## 请求流

请求先经过 `middleware`：凭据被分类为会话、API 密钥或同步令牌，路由所需的能力在**一张表**里查找。然后进入 `handler`，由它调用 `service`；service 通过 `repository` 与 `fs` 访问数据库和块存储。`infra` 提供配置、存储与加密。

能力表让鉴权保持统一：会话满足所有能力，密钥只携带被授予的能力，未分类的路由一律拒绝而不是放行。同步侧见[Seafile 兼容性](/zh/dev/protocol)。

协议适配器是唯一被允许的“第二入口”：同步协议、WebDAV 与匿名分享/上传页面可以直接调用 `fs` 引擎的树与块函数，因为这些 handler 本身就是协议。业务写仍属于 service；handler 不直接碰 repository。

## 持久化与事务

`repository` 是 CRUD 边界：每个聚合一个 trait、一个 SeaORM 实现、认证缓存的装饰器，以及活动日志写入。但它不是唯一的数据库路径：`fs` 在跨表操作（树更新 + 提交 + HEAD、归档 + 删除、回收站恢复）中也会直接读写实体；`tasks::setup`/`indexer` 为自己的簿记使用连接。

事务边界遵循一条规则：**多表不变量由拥有事务的单个 repository 方法写入**，而不是由 service 组合多次 repository 调用。例子有 `history_prune`（一次清理的 commit 与文件对象行）、`provisioning`（资料库行 + 所有者成员关系）与 `head_commit`（提交行 + HEAD 的 CAS）。没有通用 Unit of Work；必须原子的流程就得到一个窄方法。允许滞后的工作（活动日志、索引调度）在事务之后尽力而为。

## 搜索管线

搜索索引是状态目录下的一个 Tantivy 索引，由 `indexer::TextIndexer` 管理。schema 为每个路径保存一条文档：唯一的 `doc_key`（`repo_id` + `fullpath`）、资料库 id、路径、文件名、提取出的正文，以及正文的三种分析形式——中日韩双字（bigram）加拉丁词、用于文件名子串匹配的逐字符序列、让单字在任意位置都可搜到的中日韩单字（unigram）。所有分析器共用同一个归一化过滤器（NFC、全角折叠、希腊 sigma、阿拉伯语与希伯来语变音符号），索引与查询的拼写因此能对上。fast field 保存状态（`fs_id`、提取器版本、状态、尝试时间）和过滤值（`is_dir`、mtime、size、suffix），读文档状态时不需要解码存储的正文。

写入经由 `service::index::IndexScheduler`，它合并上传、同步提交、重命名与目录删除产生的任务。新上传先写一条只含文件名的 pending 文档，因此正文提取完成前名字就可搜；提取完成后替换它。目录也有自己的文档。后台任务会把每个资料库与 HEAD 对账，删除陈旧文档、补齐缺失文档；提交按待写操作数与静默时间合并，避免回填为每个文件生成一个段。

`SearchService` 是 JSON 接口与 Web UI 共用的唯一读路径：先解析调用者可访问的资料库（自有、成员、公开），把范围、路径、对象类型、后缀、时间与大小过滤下推到索引查询，再把命中路径对 HEAD 解析出元数据，并且只为即将返回的那一页生成命中片段。只有索引填不满结果预算时才运行有上限的目录遍历（刚上传、升级后的首轮）。精确未命中时，英文按单词做一次编辑距离回退；中文用 bigram 重叠召回和小型 OCR 混淆字表做短语扩展，这些结果标记为 `approximate`。搜索框输入时还会走只查文件名的建议查询。`/api2/search/` 与 `/api/v2.1/search-file/` 把这套结果整理成 Seafile 客户端需要的形状。群组共享和目录级权限尚未建模。

## 后台任务

`tasks` 是一个作业注册表、一个有界运行存储和一个执行器。工作从一个入口进入：`TaskSystem::submit` 调度之后会按 id 查询的工作。它产生可轮询的作业运行，可取消的作业还能停止。

常驻事件监听没有所有者、进度或终态，因此它是服务而不是作业。作业自己声明是每次运行都记录（`EveryRun`），还是只记录有内容可报的运行（`Notable`）；手动触发的运行总是记录，失败也总是记录。

## 设置

`infra::settings::catalog` 是 `Config` 字段的唯一目录。每个条目写明它的 `NANOFILE_*` 变量、如何解析，以及修改后何时生效。环境变量层就是按这张表应用的，因此新增设置不可能漏接变量，管理界面也不可能宣传服务器不读的变量。可替换的快照本身（`RuntimeConfig`）位于 `infra::settings`；`server::settings` 负责分层与持久化保存。见[配置](/zh/guide/configure/configuration)。

## 构建与前端

`server/build.rs` 编译 Tailwind 样式表，并用 esbuild 打包前端入口。改前端后需要重新 `cargo build`，没有热重载。环境要求、`tray` feature 与交叉编译见[构建](/zh/dev/build)，前端约定见[前端](/zh/dev/frontend)。

## 相关

- [构建](/zh/dev/build) — 从源码编译：工具链、前端资源、交叉编译目标。
- [Seafile 兼容性](/zh/dev/protocol) — 提交 id、`fs_id`、能力。
- [沙盒内部](/zh/dev/sandbox) — 受限 worker。
- [测试](/zh/dev/testing) — 测试套件与平台矩阵。
- [CI 与发布](/zh/dev/ci-releases) — 工作流。
- [升级兼容性](/zh/dev/upgrade-compatibility) —— 本服务仍会读取的旧版本数据。

## 部署假设：每个状态目录一个服务进程

服务按「一个进程独占自己的数据库与数据目录」来设计。后台工作在进程内协调，并依赖该数据库里持久化的作业日志，而作业日志假定自己只有一个执行者：两个进程指向同一个 SQLite 文件与块存储时，会各自恢复并运行同一批作业、争抢设置缓存、重复调度 tick。每个数据库/数据目录只跑一个 `nanofile` 进程（要扩容就给每个部署独立的数据目录），重启用 restart 接口替换该进程，而不是再起一个。
