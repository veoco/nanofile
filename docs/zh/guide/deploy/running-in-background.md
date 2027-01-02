---
description: 用 systemd、launchd 或容器重启策略运行 Nanofile。
---
# 后台运行与自启动

**适合谁：** 要在 Linux、macOS 或容器主机上长期运行 Nanofile 的运维人员。**前置条件：** 主机上的 root 或 sudo，以及一个专用服务用户。

托盘版在桌面上手动启动就够了；放到服务器或无人值守的机器上，就要让它跟系统一起起来、崩了能自己回来。Windows 的服务与托盘见[Windows 服务与桌面托盘](/zh/guide/deploy/desktop-and-service)，本页覆盖 Linux、macOS 与容器。

| 主机 | 方式 | 小节 |
|---|---|---|
| Linux | systemd unit | [Linux：systemd](#linux-systemd) |
| macOS | LaunchDaemon 或 LaunchAgent | [macOS：launchd](#macos-launchd) |
| 容器 | Docker 重启策略 | [容器：重启策略](#容器-重启策略) |

## 共用前提

不管用哪种方式，下面几条都成立：

- **相对路径以二进制所在目录为基准**（不是工作目录），因此把二进制、配置与数据目录放在一起最省心；想分开就用绝对路径，见[数据目录](/zh/guide/configure/data-directory)。
- **显式指定的配置文件不存在会拒绝启动**（`--config` 或 `NANOFILE_CONFIG`），不会悄悄用内置默认值——后台服务因此不会出现「服务起来了、却连错数据库」的情况。
- **release 构建没有主密钥会拒绝启动**，所以要让服务进程能读到 `server.secret_key`（配置文件，或 `NANOFILE_SERVER_SECRET_KEY`）。
- **不要用 root 跑。** 建一个专用用户，让它对配置与数据目录可读写即可。
- **日志默认去 stdout**（无头运行），因此交给 journald 或 launchd 收集就行；想写文件用 `[logging]`。
- **每个数据目录只运行一个服务进程。** 服务进程会在数据库旁的 `.nanofile.lock` 上取得操作系统级排他锁；同一目录上的第二个服务进程会在迁移或绑定端口之前以明确错误拒绝启动。不要用容器或副本共享同一个数据目录或 SQLite 数据库，每个部署使用自己的目录。`adduser`、`gc` 等短时维护命令不取得该锁，所以会写数据的手工维护前请先停掉服务。

## Linux：systemd {#linux-systemd}

```ini
# /etc/systemd/system/nanofile.service
[Unit]
Description=Nanofile
After=network.target

[Service]
Type=simple
User=nanofile
Group=nanofile
WorkingDirectory=/opt/nanofile
ExecStart=/opt/nanofile/nanofile --config /opt/nanofile/config.toml
Restart=always
RestartSec=5

[Install]
WantedBy=multi-user.target
```

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now nanofile
sudo systemctl status nanofile
journalctl -u nanofile -f        # 看日志
```

- 二进制放 `/opt/nanofile/`，配置与数据目录对它可读可写：`sudo chown -R nanofile:nanofile /opt/nanofile`。
- 崩溃与异常退出由 `Restart=always` 兜住；主动 `systemctl stop` 不会重启。
- 升级就是换掉二进制再 `sudo systemctl restart nanofile`，步骤见[备份、恢复与升级](/zh/guide/operate/backup-and-upgrade)。

**加固要一步一步来。** systemd 的隔离选项（`ProtectSystem=strict`、`PrivateTmp`、`ProtectHome` 等）会改变进程能看到的文件系统，而 Nanofile 的解析子进程本身就在建立自己的限制。先用上面的最小单元跑通，再逐项加固并重启验证，不要把一整套硬化选项一次加上。

## macOS：launchd {#macos-launchd}

在桌面上直接运行 `tray` 变体即可；要让它在后台随系统启动，用一个 LaunchDaemon（下面是模板，**未纳入本项目的 CI 验证**，路径与用户按实际安装替换）：

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!-- /Library/LaunchDaemons/io.github.veoco.nanofile.plist -->
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>io.github.veoco.nanofile</string>
    <key>ProgramArguments</key>
    <array>
        <string>/opt/nanofile/nanofile</string>
        <string>--config</string>
        <string>/opt/nanofile/config.toml</string>
    </array>
    <key>WorkingDirectory</key>
    <string>/opt/nanofile</string>
    <key>UserName</key>
    <string>nanofile</string>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>StandardOutPath</key>
    <string>/var/log/nanofile.log</string>
    <key>StandardErrorPath</key>
    <string>/var/log/nanofile.log</string>
</dict>
</plist>
```

```bash
sudo launchctl load -w /Library/LaunchDaemons/io.github.veoco.nanofile.plist
```

只想在登录后随用户启动，就放到 `~/Library/LaunchAgents/` 并用 `launchctl load -w` 加载（去掉 `UserName`）。

## 容器：重启策略 {#容器-重启策略}

Docker 自己就能看住进程：

```bash
docker run -d --name nanofile --restart=unless-stopped \
  -p 8082:8082 \
  -v "$PWD/data:/data" \
  -e NANOFILE_SERVER_SECRET_KEY="$(cat nanofile-secret)" \
  ghcr.io/veoco/nanofile:latest
```

`unless-stopped` 会在崩溃与 Docker 重启后拉起容器，但不会推翻你手动 `docker stop`。compose 里是 `restart: unless-stopped`。详见[Docker 部署](/zh/guide/deploy/docker)。

镜像里没有 `HOME`、也没有 shell，因此**后台运行所需的一切都要通过 `NANOFILE_*` 变量或挂载的配置文件给出**；首次初始化在容器里也无处写 `~/.nanofile/config.toml`。

## 验证

- `systemctl status nanofile` 或 `launchctl print` 显示服务在运行。
- 重启主机后，`curl -fsS http://127.0.0.1:8082/health` 返回 200。
- 启动日志 `starting nanofile server on <addr>:<port>` 里的监听地址与你配置的一致。普通启动不打印配置文件路径，只打印监听地址；处理相对状态路径时还会多一行解析基准目录。配置文件路径从 unit（`systemctl cat nanofile`）或 plist 的 `ProgramArguments` 里核对，数据位置见[数据目录](/zh/guide/configure/data-directory)。

## 相关

- [Windows 服务与桌面托盘](/zh/guide/deploy/desktop-and-service) — Windows 的托盘与 SCM 服务。
- [备份、恢复与升级](/zh/guide/operate/backup-and-upgrade) — 停服务、换二进制、换镜像。
- [数据目录](/zh/guide/configure/data-directory) — 这些东西放在哪。
- [配置](/zh/guide/configure/configuration) — 配置文件查找顺序与 `NANOFILE_*`。
