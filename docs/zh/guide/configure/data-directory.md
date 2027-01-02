---
description: 数据库、块、索引与缓存放在哪里，以及如何搬移。
---
# 数据目录

**适合谁：** 规划存储、备份或迁移的运维人员。**前置条件：** 能停掉服务，并且知道配置文件在哪。

自己写配置文件时，相对状态路径以二进制所在目录为基准，所以数据默认在二进制旁的 `data/`。不带配置文件的启动会进入首次初始化，把绝对路径写到 `~/.nanofile/data`（见下）。配置文件的 `[storage]`、`[index]` 与 `[database]` 段可以指定绝对路径，把各部分放到别处。

## 首次初始化决定的位置

首次初始化会把这个位置定下来：

- 默认建议 `~/.nanofile/data`（与它即将写出的配置文件同目录），
- 如果二进制旁已经存在 `data/`，则默认沿用该目录——配置文件被删、数据还在的安装不会因此看起来「数据丢了」，
- 并把结果以**绝对路径**写进 `~/.nanofile/config.toml`。

自己写的配置文件里的相对路径以二进制所在目录为基准。兼容例外：这一组相对状态路径——数据库文件、`[storage]` 的 `block_dir`、`temp_dir`、`thumbnail_dir`、`avatar_dir`，以及 `[index]` 的 `index_dir`——只要有**任意一条**在进程当前工作目录下已经存在，整组就保持原样（相对工作目录解析），以免老部署被搬走数据；否则它们全部按二进制所在目录解析。

## 目录结构

```
data/
├── nanofile.db        # 数据库（WAL 模式，Unix 下权限 0600）
├── nanofile.db-wal    # WAL 日志
├── nanofile.log       # 首次初始化写下的日志文件（轮转为 .1、.2 等）
├── .nanofile.lock     # 服务运行期间持有的单实例锁
├── blocks/            # 文件块：repos/{库id的sha1}/{2位前缀}/{40位SHA-1}
├── temp/              # 上传暂存与请求临时文件
├── thumbnails/        # 缩略图缓存
├── avatars/           # 头像
└── index/             # 全文搜索索引
```

服务运行期间会在数据库旁持有 `.nanofile.lock` 的操作系统级锁；同一数据目录上的第二个服务进程会拒绝启动。锁文件在启动时重建，不需要备份。

数据库文件的 `0600` 权限只在 Unix 上设置。Windows 没有 POSIX 权限位，改由服务账号的 ACL 保护该文件；数据目录仍应只允许该账号写入。

首次初始化也会把日志放在这里：它让 `[logging] file` 指向 `nanofile.log`，并保留轮转副本 `nanofile.log.1`、`nanofile.log.2` 等，数量上限由 `logging.max_backups` 决定。自己写配置文件时，无头运行把日志留在 stdout；桌面（托盘）运行会把 `nanofile.log` 写到二进制旁，除非 `[logging] file` 另有指定。

`blocks/` 里还有加密迁移写下的几个 dotfile：启用静态加密时 `.encryption_converted`（块转换已完成），转换进行中还有 `.encryption_convert.log`（进度）。它们随目录一起备份；丢了完成标记的代价是下次启动在后台补一遍转换，不是丢数据。0.1.26 之前版本留下的 `.block_layout` 已不再读写，可以直接删除。

各部分的性质不一样，备份与清理时区别对待：

| 目录 | 丢了会怎样 | 可否重建 |
|---|---|---|
| `nanofile.db` | 账号、资料库结构、分享链接、设置全部丢失 | 不能 |
| `blocks/` | 所有文件内容丢失 | 不能 |
| `index/` | 搜索只匹配文件名 | 可以，重建索引即可 |
| `thumbnails/` | 缩略图可由 `blocks/` 重新生成 | 可以 |
| `avatars/` | 用户上传的头像原图丢失；原图在时派生尺寸可重建，原图本身无法恢复 | 原图不能 |
| `temp/` | 无影响（上传暂存与请求临时文件） | 不需要备份 |

对应的设置：`[storage]` 的 `block_dir`、`temp_dir`、`thumbnail_dir`、`avatar_dir`，`[index]` 的 `index_dir`，以及 `[database] url`。

`temp/` 保存进行中的上传暂存，以及按请求私有的 scratch 目录（`media_thumbs/`、`ocr/`、`face_scans/`、`staging/`）。请求结束时会删掉自己的文件；被终止的请求留下的文件会在下次启动时清扫，服务运行期间则由每小时的清理任务删除超过一小时的文件。`temp/` 里没有任何恢复数据所需的内容。

缩略图缓存行除路径与尺寸外，还用源文件对象的 `fs_id` 作键：在同一路径替换文件时，即使 mtime 没变也会重新生成缩略图；旧版本写入、`fs_id` 为空的缓存行会在第一次请求时重新生成。删除或移动条目会清除或使其缩略图失效；删除资料库或从回收站彻底删除它会移除该库的缓存目录。`thumbnails/` 的其余部分是可重建缓存，停服后可以删除。

## 想换个位置

::: warning
先停掉服务，再动目录。目录位置属于「下次启动生效」的设置，服务还在跑时移动目录，只会让它继续往旧位置写。
:::

1. 停服务。
2. 把目录移到新位置（`mv /opt/nanofile/data /srv/nanofile-data`）。
3. 在配置文件里把对应的键改成**绝对路径**（相对路径是相对二进制目录解析的，不是相对旧位置）。
4. 启动，确认日志里没有「目录不可用」，再随手下载一个文件验证。

数据库的路径改的是 `[database] url`，例如 `sqlite:/srv/nanofile-data/nanofile.db?mode=rwc`。

## 权限

运行服务的用户要对整个数据目录可读写；容器里是 uid/gid `1000:1000`：

```bash
chown -R 1000:1000 data
```

Windows 服务会由安装过程为服务账号授予所需权限，见[Windows 服务与桌面托盘](/zh/guide/deploy/desktop-and-service)。

## 相关

- [备份、恢复与升级](/zh/guide/operate/backup-and-upgrade) — 哪些必须备份、怎么恢复。
- [Docker 部署](/zh/guide/deploy/docker) — 把数据目录挂载进容器。
- [配置](/zh/guide/configure/configuration) — 存储与数据库设置。
