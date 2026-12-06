# Nanofile

[English](README.md) | [简体中文](README.zh-CN.md)

Nanofile 是一个可自行部署的文件同步与分享服务。它兼容 Seafile 的同步协议与接口，官方桌面端、移动端客户端可直接连接；同时自带网页界面，无需另装 seaf-server + seahub。

**文档：** <https://veoco.github.io/nanofile/zh/> · [English](https://veoco.github.io/nanofile/)

## 功能

- **兼容 Seafile 的同步** —— 官方 Seafile 桌面端与移动端客户端自动同步资料库。
- **网页界面** —— 浏览、预览、上传、下载、收藏、搜索，以及动态与回收站。
- **分享** —— 分享链接支持密码、过期时间与查看次数，以及匿名上传链接。
- **账号与安全** —— 两步验证（TOTP）、受信设备、登录失败锁定、会话与 API 密钥。
- **管理后台** —— 用户、配额、注册、邮件、资料库共享、系统设置与后台任务。
- **受限解析** —— 所有读取用户内容的解析器都在有界子进程中运行。
- **自动人物标签** —— 可选的人脸检测给照片打上「人物 / 单人 / 合影」标签。
- **图片与 PDF 文字识别（OCR）** —— 可选的本地 OCR 让扫描件与图片里的文字可被搜索。

## 快速开始

从 [GitHub Releases](https://github.com/veoco/nanofile/releases) 下载对应平台的归档——`nanofile-v<版本>-<后缀>.tar.gz`（Windows 是 `.zip`），带 `-tray` 的变体多了桌面托盘菜单——然后运行里面的二进制：

```bash
tar xzf nanofile-v1.2.3-linux-amd64.tar.gz
cd nanofile-v1.2.3-linux-amd64
chmod +x nanofile
./nanofile
```

既没有配置文件、环境里也没有任何 `NANOFILE_*` 变量时，会进入首次初始化。它会起一个一次性页面 `http://127.0.0.1:8082/setup/<token>`；该页面只接受本机连接（远程首次运行请用 SSH 隧道，或设置 `NANOFILE_SETUP_REMOTE=1`）。页面会创建第一个管理员，写出 `~/.nanofile/config.toml`，并在同一个端口上启动服务。删掉该文件即可重新初始化；但重新初始化会生成新的主密钥，只有不打算保留数据时才这样做（旧主密钥加密的块将无法解密）。

如果想自己管理配置，只要存在配置文件就不会进入初始化：

```bash
cp config.toml.example config.toml
chmod 600 config.toml             # 文件里存有主密钥
openssl rand -hex 32              # 把输出填入下面的 secret_key
./nanofile --config config.toml
```

示例里的 `secret_key` 是空值，而 release 构建要求强主密钥，空着会拒绝启动：用 `openssl rand -hex 32` 生成后写入 `[server] secret_key`，或导出 `NANOFILE_SERVER_SECRET_KEY`。

服务监听 <http://localhost:8082>。创建管理员（首次初始化时设置页会替你做）：

```bash
./nanofile adduser --email admin@example.com
```

`--regular` 创建普通用户。更多见[安装与首次运行](https://veoco.github.io/nanofile/zh/guide/start/getting-started)。

## Docker

镜像为 `scratch` 容器，仅含二进制，以 uid/gid `1000:1000` 运行，挂载的数据卷需对该用户可写。

```bash
mkdir -p data
openssl rand -hex 32 > nanofile-secret
chmod 600 nanofile-secret

docker run -d --name nanofile \
  -p 8082:8082 \
  -v "$PWD/data:/data" \
  -e NANOFILE_DATABASE_URL='sqlite:/data/nanofile.db?mode=rwc' \
  -e NANOFILE_STORAGE_BLOCK_DIR=/data/blocks \
  -e NANOFILE_STORAGE_TEMP_DIR=/data/temp \
  -e NANOFILE_SERVER_SECRET_KEY="$(cat nanofile-secret)" \
  ghcr.io/veoco/nanofile:latest
```

主密钥生成一次并长期保存：更换后下次启动时所有会话都会退出登录，同步客户端失效，已加密块无法解密，用该密钥加密的其他数据（如 TOTP 种子、队列中的邮件）也会失效；若怀疑密钥泄露，请单独吊销 API key。配置文件方式、容器内首次初始化的注意事项与升级权限见 [Docker 部署](https://veoco.github.io/nanofile/zh/guide/deploy/docker)。

## 文档

| | |
|---|---|
| [什么是 Nanofile？](https://veoco.github.io/nanofile/zh/guide/start/what-is-nanofile) | 特性、Seafile 兼容范围与限制 |
| [安装与首次运行](https://veoco.github.io/nanofile/zh/guide/start/getting-started) | 下载归档或镜像、首次初始化、管理员 |
| [网页界面](https://veoco.github.io/nanofile/zh/guide/use/web-interface) | 资料库、文件浏览、搜索与回收站 |
| [文件与分享](https://veoco.github.io/nanofile/zh/guide/use/files-and-sharing) | 上传下载、版本、分享与上传链接 |
| [客户端接入](https://veoco.github.io/nanofile/zh/guide/use/clients) | Seafile 客户端、WebDAV、API 密钥 |
| [配置](https://veoco.github.io/nanofile/zh/guide/configure/configuration) | 配置文件、`NANOFILE_*`、设置页 |
| [HTTPS 与反向代理](https://veoco.github.io/nanofile/zh/guide/deploy/https-and-reverse-proxy) | nginx/Caddy、TLS、受信代理 |
| [后台运行与自启动](https://veoco.github.io/nanofile/zh/guide/deploy/running-in-background) | systemd、launchd、容器重启策略 |
| [备份、恢复与升级](https://veoco.github.io/nanofile/zh/guide/operate/backup-and-upgrade) | 备份数据、恢复、换版本 |
| [维护](https://veoco.github.io/nanofile/zh/guide/operate/maintenance) | 日志、垃圾回收、校验 |
| [故障排查](https://veoco.github.io/nanofile/zh/guide/operate/troubleshooting) | 按症状排查常见问题 |
| [安全](https://veoco.github.io/nanofile/zh/guide/admin/security) | 主密钥、绑定地址、PoW |
| [API 参考](https://veoco.github.io/nanofile/zh/reference/api/) | 全部 HTTP 接口，以及与 Seafile 官方 API 的对比 |
| [命令行](https://veoco.github.io/nanofile/zh/reference/cli) | 全部运维命令 |
| [开发](https://veoco.github.io/nanofile/zh/dev/architecture) | 架构、测试、CI |

## 开发

项目是包含五个 crate 的 Cargo workspace：`base`（领域类型）、`infra`（数据库、存储、加密、配置）、`inference`（内嵌模型的固定执行计划运行时）、`server`（HTTP、同步协议、WebDAV、网页界面）与 `migration`。依赖方向 `base → infra → server`；`migration` 与 `inference` 都是被 `server` 消费的叶子 crate。

环境要求：稳定的 Rust 工具链（edition 2024）与 Node.js（CI 使用 24，用于前端打包工具）；`ffmpeg` 可选，用于媒体缩略图。

```bash
npm ci                            # esbuild 与 Tailwind
cargo build --release -p server   # 产物是 target/release/nanofile
cargo test --workspace
node --test "server/frontend/**/*.test.js"
```

`tray` feature 与交叉编译见[构建](https://veoco.github.io/nanofile/zh/dev/build)，浏览器套件、平台矩阵与依赖规则见[测试](https://veoco.github.io/nanofile/zh/dev/testing)与[贡献指南](https://veoco.github.io/nanofile/zh/dev/contributing)。

## 许可证

MIT
