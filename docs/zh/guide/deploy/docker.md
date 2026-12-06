---
description: 运行已发布镜像、挂载数据目录并使用 compose。
---
# Docker 部署

**适合谁：** 运行已发布镜像的运维人员。**前置条件：** 有 Docker，以及 uid/gid 1000 可写的数据卷。

镜像是一个 `scratch` 容器，仅含 `nanofile` 一个二进制，没有配置文件、数据目录，也没有 `HOME`。它以 uid/gid `1000:1000` 运行，挂载的数据卷需对该用户可写。

## 让容器不进入首次初始化

下面两条示例都设置了 `NANOFILE_*` 变量，因此视为已配置。若容器**完全不带**环境变量启动，则会进入首次初始化：

- 初始化页面的地址会打印到容器 stdout，用 `docker logs <名称>` 即可取到。
- 初始化页面只接受容器本机（loopback）连接。Docker 默认网桥网络下，容器看到的对端是网桥网关，因此转发宿主机的发布端口（哪怕经 SSH 转发）仍会返回 403。可以先用 `-e NANOFILE_SETUP_REMOTE=1` 并发布端口（`-p 8082:8082`）启动容器一次，在 30 分钟窗口内允许远程初始化；或在可信主机上改用 `--network host` 启动。
- 镜像里没有 `HOME`，工作目录又是 `/`，uid 1000 无法写入，初始化因此无处写 `~/.nanofile/config.toml`。给它一个可写的 HOME 与工作目录，例如 `-e HOME=/data -w /data`，配置就会写到 `/data/.nanofile/config.toml`。
- 不想走初始化时，挂载一个**已经存在**的配置文件并用 `--config` 传入它的路径（显式指定的配置文件必须存在，否则拒绝启动），再用下面的 `adduser` 建管理员。

::: danger
初始化页面不带 TLS，且它的 URL 是一次性凭据。不要暴露给不可信网络：只在可信网络里、且只在 30 分钟的初始化窗口内使用 `NANOFILE_SETUP_REMOTE=1`。
:::

设置了 `NANOFILE_*` 变量就跳过设置页，此时在容器里创建第一个管理员：

```bash
docker exec -it nanofile /nanofile adduser --email admin@example.com
```

交互式密码提示需要终端；不带 `-it` 时进程会在读密码之前退出。脚本里改用标准输入喂密码：

```bash
printf '%s\n' 'secret123' | docker exec -i nanofile /nanofile adduser --email admin@example.com --password-stdin
```

或者挂载带 `[admin_init]` 的配置文件。生产环境把 `latest` 换成版本 tag；`latest` 会随每次发布移动。

## 主密钥

主密钥生成一次并长期保存。它派生跨站请求伪造（CSRF）签名密钥、同步令牌/基于时间的一次性密码（TOTP）/邮件队列的加密密钥、通知用的 JSON Web Token（JWT）密钥（未显式配置时）以及静态块密钥（未设置 `storage.encryption_key` 时）。

::: danger
会话 token 是随机值、库里只存 SHA-256 摘要，但服务端会在启动时记录主密钥指纹，指纹变化就清掉所有会话。轮换主密钥会让所有浏览器与 API 会话退出登录、同步客户端失效，旧密钥加密的数据在换回旧密钥前无法读出。
:::

```bash
mkdir -p data
openssl rand -hex 32 > nanofile-secret
chmod 600 nanofile-secret
```

## 带配置文件运行

```bash
docker run -d --name nanofile \
  -p 8082:8082 \
  -v "$PWD/data:/data" \
  -v "$PWD/config.toml:/etc/nanofile/config.toml:ro" \
  -e NANOFILE_CONFIG=/etc/nanofile/config.toml \
  -e NANOFILE_DATABASE_URL='sqlite:/data/nanofile.db?mode=rwc' \
  -e NANOFILE_STORAGE_BLOCK_DIR=/data/blocks \
  -e NANOFILE_STORAGE_TEMP_DIR=/data/temp \
  -e NANOFILE_INDEX_INDEX_DIR=/data/index \
  -e NANOFILE_SERVER_SECRET_KEY="$(cat nanofile-secret)" \
  ghcr.io/veoco/nanofile:latest
```

第一条示例里的 `config.toml` 必须在宿主机上真实存在：显式指定的配置文件不存在会拒绝启动，而宿主机文件缺失时 `docker run -v` 会先创建一个同名目录。第二条示例完全不需要配置文件——其余由内置默认值填充——只设置那些必须放在镜像之外的值：

```bash
docker run -d --name nanofile \
  -p 8082:8082 \
  -v "$PWD/data:/data" \
  -e NANOFILE_DATABASE_URL='sqlite:/data/nanofile.db?mode=rwc' \
  -e NANOFILE_STORAGE_BLOCK_DIR=/data/blocks \
  -e NANOFILE_STORAGE_TEMP_DIR=/data/temp \
  -e NANOFILE_SERVER_SECRET_KEY="$(cat nanofile-secret)" \
  ghcr.io/veoco/nanofile:latest
```

`nanofile-secret` 是[主密钥](#主密钥)一节生成、跨启动复用的持久值。镜像没有 Docker secrets 约定：主密钥以 `NANOFILE_SERVER_SECRET_KEY` 或配置文件里的 `server.secret_key` 传入，不会从 `/run/secrets` 读取。

## Compose 文件

```yaml
# docker-compose.yml
services:
  nanofile:
    image: ghcr.io/veoco/nanofile:latest
    restart: unless-stopped
    ports:
      - "8082:8082"
    volumes:
      - ./data:/data
      - ./config.toml:/etc/nanofile/config.toml:ro
    environment:
      NANOFILE_CONFIG: /etc/nanofile/config.toml
      NANOFILE_DATABASE_URL: sqlite:/data/nanofile.db?mode=rwc
      NANOFILE_STORAGE_BLOCK_DIR: /data/blocks
      NANOFILE_STORAGE_TEMP_DIR: /data/temp
      NANOFILE_SERVER_SECRET_KEY: ${NANOFILE_SECRET:?先在 .env 里设置 NANOFILE_SECRET}
```

`${NANOFILE_SECRET:?…}` 会在变量缺失时拒绝启动，而不是带着空主密钥起来；把[主密钥](#主密钥)一节生成的值写进 `.env` 的 `NANOFILE_SECRET` 即可。compose 文件同样挂载了 `config.toml`，因此那个文件也必须像第一条示例一样在宿主机上存在。

## 验证

- `docker logs nanofile` 显示监听已启动，且没有启动错误。
- `curl -fsS http://127.0.0.1:8082/health` 返回 200。
- 登录、上传一个文件，用同一个数据卷重启容器，再下载它。

## 升级与权限

升级后，已有数据目录可能属于别的 uid。重启前先让它对 `1000:1000` 可写：

```bash
chown -R 1000:1000 data
```

`--user` 可以覆盖镜像里的数字用户，但数据目录仍必须对服务实际运行的那个 uid 可写。

## 下一步

- [数据目录](/zh/guide/configure/data-directory) — 各个挂载目录里有什么。
- [配置](/zh/guide/configure/configuration) — 全部 `NANOFILE_*` 变量。
- [安全](/zh/guide/admin/security) — 主密钥与反向代理设置。
- [备份、恢复与升级](/zh/guide/operate/backup-and-upgrade) — 镜像标签（`latest`、`vX.Y.Z`、`edge`）分别适合谁。
