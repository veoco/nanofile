---
description: 配置文件、环境变量与设置页如何分层。
---
# 配置

**适合谁：** 通过配置文件或环境变量修改设置的管理员。**前置条件：** 你能编辑配置文件，或修改服务进程的环境变量。

每个设置都有内置默认值。改一个设置有两个入口：

- **网页界面。** 「系统设置 → 设置」每个区域一页（服务器、安全、身份验证、速率限制、存储、加密、维护、沙盒、邮件、通知、高级），渲染了每一个设置，并可在浏览器里按名称、配置键、说明或 `NANOFILE_*` 变量名筛选。
- **`config.toml` 与 `NANOFILE_*` 环境变量。** 复制 [`config.toml.example`](https://github.com/veoco/nanofile/blob/main/config.toml.example)。模板刻意只保留两类键：网页无法保存的（主密钥、数据库 URL 与连接池大小、块 flush 策略、静态加密模式与独立密钥、首启管理员、日志文件），以及必须在网页可达之前就定下来的（对外地址、监听、状态目录、语言）。

设置页是完整参考：每一行说明这个设置做什么、哪个 `NANOFILE_*` 变量会覆盖它、当前值来自哪里，以及修改后是否需要重启。本文只解释分层方式与最常手改的键。

## 优先级

从高到低：

1. 环境变量（`NANOFILE_*`）。
2. 「系统设置」里保存的值（该键有保存值时才生效）。
3. 配置文件 —— 只对没有保存值的键生效；`config_override_keys` 里的键，以及 `config_policy = "override"` 时的所有键除外。
4. 内置默认值。

环境变量始终优先，且永不写回文件，因此容器部署主要依赖它们。在默认的 `config_policy = "bootstrap"` 下，保存值优先于文件：某个键一旦在网页里保存过，文件里的值对它就不再起作用。详见下文 `[settings]` 分层。

## 配置文件的查找顺序

先命中先得：

1. `--config <路径>`
2. `NANOFILE_CONFIG`
3. `./config.toml`（历史默认值，保证已有部署继续读原来的文件）
4. `~/.nanofile/config.toml` —— 首次初始化写出的用户级文件

只要设置了任何 `NANOFILE_*` 环境变量，就视为已配置，即使没有配置文件也不会进入首次初始化。例外是不决定配置本身的几个变量：`NANOFILE_DOTENV`、`NANOFILE_SETUP_REMOTE`、`NANOFILE_TEST_FFMPEG_PATH`、`NANOFILE_BUILD_TS`。

**`.env` 文件。** 在查找配置文件之前，程序会从当前工作目录或其最近的含 `.env` 的上级目录加载一个 `.env` 文件。其中的变量与导出的环境变量等价——已存在的环境变量优先——因此它也能提供 `NANOFILE_CONFIG` 和其他设置。设 `NANOFILE_DOTENV=0` 可跳过。在 Unix 上，组或其他用户可写的 `.env` 会被拒绝加载，因为共享目录里的 `.env` 可能提供主密钥或数据库 URL；组/其他用户可读的只会记一条警告。

显式指定的配置文件不存在（`--config` 或 `NANOFILE_CONFIG`）会**拒绝启动**，而不是悄悄退回内置默认值——那会以另一个端口、另一个数据库启动一个貌似的服务。

## 常用项

| 键 | 含义 |
|---|---|
| `server.site_url` | 对外访问地址（HTTPS 域名）。决定会话 cookie 的 `Secure` 属性、是否启用 HSTS（HTTP Strict Transport Security），也用于生成分享链接。 |
| `server.addr` / `server.port` | 监听地址与端口。默认 `0.0.0.0:8082`。 |
| `server.secret_key` | 主密钥，只能写在文件里；见[安全](/zh/guide/admin/security)。 |
| `storage.block_dir`、`storage.temp_dir`、`storage.thumbnail_dir`、`storage.avatar_dir`、`index.index_dir` | 状态目录。相对路径相对于二进制所在目录解析；绝对路径可放到其他位置。兼容例外：这一组相对路径中只要有一条在当前工作目录下已经存在，整组相对路径就保持原样（相对工作目录解析），因此老部署不会被迫搬数据。 |
| `storage.block_encryption_mode` | `off`、`on` 或 `lazy`。只能写在文件里。开启需要一次性转换已有块；`on` 在完成标记缺失时会先进入迁移读窗口并在后台把转换做完。见[静态加密块存储](/zh/guide/admin/security#at-rest-block-encryption)。 |
| `storage.block_flush` | `os`（默认）交给操作系统后台刷盘，与 Seafile 一致。`always` 每块 fsync，上传要等设备级刷盘，并发客户端可能被拖住数分钟。只能写在文件里。 |
| `server.cors_allowed_origins` | 允许从浏览器调用 REST API 的来源，例如单独部署、内嵌[交互式参考](/zh/reference/api/interactive)的文档站。为空时只允许 `server.site_url` 的来源。每项必须是 `scheme://host[:port]`。 |
| `server.encrypted_library_pwd_hash_algo` / `_params` | Seafile 11+ 加密资料库的密码校验算法（`pbkdf2_sha256` 或 `argon2id`）与成本。每次解锁都要重新计算该成本（KDF，即密钥派生函数），因此受服务端策略上限约束：PBKDF2 最多 1,000,000 次，Argon2id `t,m,p` 限于 `4,262144,8`。官方客户端默认值（1000 次、`2,102400,8`）远低于此。配置超过上限会在启动时失败；客户端创建的资料库超过上限会在创建时被拒绝。 |

存储上限：进行中的断点续传合计默认最多声明 32 GiB，单个压缩包默认最多 8 GiB。在存储页（或 `[storage]`）把对应项设为 `0` 即取消上限。

`server.max_chunk_size_mb` 限制单个断点续传分块（默认 32 MiB）。官方客户端发送 4 MiB 分块；这个上限用来避免单个请求缓冲任意多的内存。只有确实发送更大分块的客户端才需要调高它。

## 何时生效

大部分设置立即生效。监听地址、多数传输与请求上限、缓存目录在下次启动后生效；少数上限（如 `server.max_chunk_size_mb`）是立即生效的。设置页每一行都会说明属于哪种情况。

设置页页头的**「重启服务」**按钮会就地重启服务：进程与托盘图标不变；只有保存的地址与端口都没变时才沿用原监听 socket，地址变了会重新绑定，绑不上时设置页会显示提示横幅、继续用旧 socket 服务。设置表、数据库连接、缓存与后台任务全部重建，因此「需重启」的项会立即生效，管理员会话保持有效。

日志级别/文件上限，以及桌面托盘是否显示、托盘语言，在进程启动前就已决定。页面会单独标注「需完全重启进程」，只有停止再启动进程才能生效。

## `[settings]` 分层

`config.toml.example` 里有一个 `[settings]` 段，决定已保存设置的含义。它不能从网页修改。

- `config_policy = "bootstrap"`（默认）让配置文件成为首启种子：文件里的值给没有已保存值的键提供初始值，某个键被管理员保存后，文件里的值对它就不再起作用。环境变量仍然优先。
- `config_policy = "override"` 让配置文件对**所有** catalog 键生效，而不只是文件里写了的键（环境变量仍然优先）。文件没写的键回落到内置默认值，网页里保存的值全部不再生效；切到这个策略前，先把当前的界面保存值写进文件。
- `config_override_keys` 列出在 `"bootstrap"` 下仍由文件胜出的键。
- `refresh_interval_secs` 定期重读已保存设置，使别处做的修改（或从备份恢复的设置）无需重启即可生效——仅限立即生效类设置；需重启的设置仍需重启。`0` 表示关闭定期重读。

## 任务管理

**任务管理**（用户菜单里，与系统设置并列）显示服务器负载、后台运行与已注册的作业。每页显示什么、该关注什么，见[监控](/zh/guide/operate/monitoring)。

## 配置段

`[server]` 网络与功能开关；`[database]` 数据库连接；`[storage]` 存储目录与配额；`[auth]` 登录/密码/限流；`[ui]` 语言；`[sync]` 同步协议加固（`verify_fs_objects`、`max_tree_depth`、`max_tree_visits`）；`[email]` 发信；`[admin_init]` 首次启动自动建管理员；`[logging]` 日志；`[gc]` 垃圾回收；`[index]` 搜索；`[face_tags]`
自动人物标签；`[ocr]` 写入搜索索引的图片与扫描版 PDF 文字；`[sandbox]` 不可信解析的沙盒；`[notification]` 通知；`[tasks]` 后台任务；`[settings]` 文件与已保存设置的分层策略。

配置文件中没写的键使用内置默认值。服务器**不会改写配置文件**，你写的什么样就一直是什么样。唯一例外是 `[logging] file`：桌面运行会把解析出的日志路径记进去，好让后续每次启动都用同一个文件。

## 相关

- [网页界面](/zh/guide/use/web-interface) — 设置页在界面里的位置。
- [监控](/zh/guide/operate/monitoring) — 任务管理、负载与磁盘。
- [维护](/zh/guide/operate/maintenance) — 日志、垃圾回收与索引这些设置什么时候用得上。
- [后台运行与自启动](/zh/guide/deploy/running-in-background) — 服务化部署时怎么把配置传进去。
- [命令行](/zh/reference/cli) — 运维命令。
