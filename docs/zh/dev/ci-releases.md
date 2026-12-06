# CI 与发布

三个工作流负责构建与发布，另一个负责部署本站。

## `ci.yml`

在每次 push/PR 到 `main`、`master` 或 `develop` 时运行，也可以手动“Run workflow”。路径过滤器决定哪些 job 运行：

- **`lint`**（Linux）—— `cargo fmt --check`、整个 workspace 的 clippy、rustdoc 与依赖守卫。
- **`comment-hygiene`**（Linux）—— 用 `node tools/check-comments.mjs` 检查错位的模块文档与 mojibake。
- **`commit-messages`**（Linux）—— 用 `node tools/check-commits.mjs` 拒绝主题后没有空行、正文从第二行开始的提交；release changelog 只读每条提交信息的第一行。
- **`readme`**（Linux）—— 用 `node tools/check-readme.mjs` 让 README 的特性列表与站内链接跟站点保持一致。
- **`layering`**（Linux）—— 用 `node tools/check-layering.mjs` 把 `docs/dev/architecture.md` 里的模块依赖方向变成门禁；它先跑自身的 `--selftest`，防止扫描器回归漏掉 import。
- **`lint-platforms`**（macOS、Windows）—— 针对 Linux runner 永远不会编译的 `cfg` 代码跑 clippy 与 rustdoc。
- **`tray-check`**（Linux、macOS、Windows）—— 可选 tray feature 的 clippy 与单元测试。
- **`tests`**（Linux x86_64 与 arm64、macOS arm64、Windows amd64）—— Rust 套件（不含 OCR）。
- **`ocr-tests`**（Linux amd64、macOS arm64、Windows amd64）—— OCR 用例，与主套件并行。
- **`cross-check`**（Linux）—— 编译并 lint 四个没有 runner 的 Linux 目标（`x86_64-unknown-linux-musl`、`aarch64-unknown-linux-musl`、`loongarch64-unknown-linux-gnu`、`loongarch64-unknown-linux-musl`）。
- **`frontend-test`** —— `node --test`。
- **`e2e`** —— 用 debug 二进制跑 Playwright。
- **`audit`** —— `cargo audit`。

强推（force-push）或手动触发会忽略过滤器跑全部 job，因为历史被改写后，与上一个提交的 diff 不可信。`commit-messages` 不挂路径过滤器：提交信息不是路径，每次 push 或 PR 都有。

### 固定 action

Action 固定到完整 commit SHA，tag 写在行尾注释里，因此被移动或劫持的 tag 无法向 CI 注入代码。Dependabot 刻意未启用：刷新 pin 时解析新 tag，并更新每一处出现。

### 依赖守卫

`lint` job 会在以下情况失败：

- 有未使用的直接依赖（`cargo machete`），或
- `aws-lc-rs`、`aws-lc-sys`、`rav1e`、`ravif`、`zstd-sys`、`jieba-rs`、`tract`（及其 `tract-*` crate）、`ort`/`ort-sys`、`onnxruntime`/`onnxruntime-sys`、`openblas-src`、`accelerate-src` 重新进入依赖图。AWS-LC 经 `reqwest` 的默认 TLS 进来，ravif/rav1e 经 `image` 的默认格式进来（因此 `server/Cargo.toml` 的 dev-dependencies 关掉了这些默认特性），`zstd-sys` 经 `include-flate` 的默认特性进来；其余是项目自研推理运行时刻意替代的推理运行时、分词器与 BLAS 库。

`cargo audit` 只在发现漏洞时失败；unmaintained crate 只作为 warning 报告。`.cargo/audit.toml` 显式忽略一条公告：`RUSTSEC-2026-0592`，即 `url` 的 `Url::origin()` 栈溢出——服务器从不调用该函数，而补丁会改变带 Windows 路径的 `sqlite://` URL 的解析方式，因此暂不升级。

### 构建缓存

Rust 构建通过 `Swatinem/rust-cache` 共享，分成三个 `shared-key` 家族：`nanofile-v2` 只放 check 产物（clippy 与 rustdoc，不链接），`nanofile-build-v2` 放链接后的 dev/test 产物，`nanofile-cross` 放 `cross-check` 写出的交叉目标 check 单元。缓存条目不可覆盖——先保存该 key 的 job 决定它之后的内容——因此 job 必须写入与自身产物匹配的家族。check-only 条目落到 build job 的 key 上，会让该 job 每次运行都重编译整棵依赖图。

## `nightly.yml`

每天 10:00 UTC 运行。定时运行先检查最新提交是否来自今天；手动运行跳过该检查。它构建多架构镜像并发布为 `ghcr.io/veoco/nanofile:edge`，同时对每个原生构建产物与已推送镜像的沙盒做冒烟测试（`extract-worker --probe`）。

## `release.yml`

在 `v*.*.*` tag 上运行，或手动指定版本。它的第一个 job 是 `gate`：查该 tag 指向的提交最近一次 `ci.yml` 运行，结论不是 `success` 就拒绝构建，因此过早打 tag——或在红色构建之后打 tag——都发不出未经验证的二进制。只在 CI 绿后再打 tag。之后工作流才构建每个平台与架构，对原生构建的产物跑同一份沙盒探针，构建多架构容器镜像并发布：

- 带版本号的镜像（`v<version>`、`v<major>.<minor>`，默认分支上还有 `latest`），
- 带归档与发布说明的 GitHub Release。

交叉构建的产物（musl、arm64 与 loong64）不会在 runner 上实际运行，镜像探针也只跑 runner 自身的架构。发布归档包含 README。changelog 取每条提交信息的第一行，因此正文从第二行开始也不会被并进发布说明。

## `docs.yml`

每次 `docs/` 变更时构建本站，并在 `main` 上部署到 GitHub Pages。PR 只构建不部署，因此死链会让 PR 失败。`check` job 会在同一次变更里跑指南 checker 与 Rust API 参考测试，因此只改文档的 PR 也不会跳过它们。本地命令见[贡献指南](/zh/dev/contributing)。

## 相关

- [测试](/zh/dev/testing) — 每个 job 跑什么。
- [贡献指南](/zh/dev/contributing) — 本地等价命令。
