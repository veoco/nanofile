# 测试

## Rust

```bash
cargo nextest run --workspace
```

这就是本地跑法；CI 另外加 `--profile ci` 开启单测重试、OCR 并发上限与 JUnit
输出。nextest 让每个测试独立进程，一个测试的进程级沙箱状态不会影响另一个。
`cargo test --workspace` 仍会跑同一套测试，但合并后的集成测试 group 每个
target 共享一个进程，所以全量套件的隔离契约以 nextest 为准，而不是 libtest。

nextest 不跑文档测试，另外用 `cargo test --workspace --doc` 跑。OCR 用例单独
放在 `ocr-tests` job 里跑（linux-amd64、macos-arm64 与 windows-amd64），与主套件
并行，用来覆盖各平台的沙箱模型 profile；test profile 会给推理内核开优化（见根
`Cargo.toml`），所以这个 job 的耗时由构建而不是模型前向决定。

`cargo nextest run --workspace` 会跑单元测试与 `server/tests/` 下的集成测试；
文档测试用上面的 `cargo test --workspace --doc`。workspace 套件是主门禁。
`server/tests/docs_api_reference_test.rs` 把 API 参考与路由表、被链接的显式锚点
钉在一起，见 [API 参考](/zh/reference/api/)。

docs workflow 还会跑 `npm run --prefix docs check`，比较中英页面集合、指南标题
层级、内部链接与锚点，以及指南的 sidebar 覆盖，见[文档](/zh/dev/documentation)。

可选的 tray feature 默认不编译，因此它的单元测试要显式开启：

```bash
cargo test -p server --features tray --bin nanofile
```

自动人物标签与内嵌 YuNet 模型默认就在测试集里；单独跑它们：

```bash
cargo nextest run -p server --test media -E 'test(/face_tags/)'
```

## 前端

```bash
node --test "server/frontend/**/*.test.js"
```

## 源码卫生

```bash
node tools/check-comments.mjs
node tools/check-layering.mjs --report
```

注释检查拒绝乱码与无法渲染的模块文档；分层守卫按[架构](/zh/dev/architecture)的规则拒绝非法的模块依赖方向，`--report` 会打印已知债务基线，严格模式同样会执行它。

## 浏览器端到端

e2e 在真实浏览器里驱动一个真实服务器。先构建 debug 二进制，因为测试会启动它：

```bash
npm ci
cargo build --bin nanofile
npm ci --prefix e2e
npx --prefix e2e playwright install chromium
npm run --prefix e2e test
```

`e2e/global-setup.ts` 启动服务器，`e2e/global-teardown.ts` 停止它。全新机器上浏览器缺系统库时，再跑 `npx --prefix e2e playwright install-deps chromium`。

## 媒体测试与 ffmpeg

媒体测试需要真实的 `ffmpeg`。用 `NANOFILE_TEST_FFMPEG_PATH` 指给它：

```bash
NANOFILE_TEST_FFMPEG_PATH="$(command -v ffmpeg)" cargo nextest run --workspace
```

没有 ffmpeg 时媒体测试会被跳过。CI 在每个 runner 上都安装 ffmpeg，因此媒体断言是在 CI 上真正测过的，而不是被静默跳过。

## 沙盒探针

`server/tests/sandbox_probe_test.rs` 断言每个沙盒 profile 的类型化报告、平台机制 token、解析器的产物、整条媒体流水线，以及检测器的一次前向。它检查什么见[沙盒内部](/zh/dev/sandbox)。

## 性能探针

`server/tests/perf_probe.rs` 测量存在性缓存、内容定义分块（CDC）吞吐、PBKDF2 以及一个 HTTP 上传/列表/历史场景。每个用例都带 `#[ignore]`，保证测试套件仍然确定；用 release 模式跑，并对比 `perf ...` 行：

```bash
cargo test -p server --release --test index perf_probe -- --ignored --nocapture
```

release profile 说明与 `cargo bloat` 命令见[构建](/zh/dev/build#二进制体积与性能探针)。

## CI 跑什么

| Job | 平台 | 内容 |
|---|---|---|
| `lint` | Linux | `cargo fmt --check`、clippy、rustdoc、依赖守卫 |
| `comment-hygiene` | Linux | 错位的模块文档与 mojibake |
| `commit-messages` | Linux | 每条提交信息中主题与正文之间的空行 |
| `readme` | Linux | README 特性列表与站内链接 |
| `layering` | Linux | 模块依赖方向 |
| `lint-platforms` | macOS、Windows | 针对平台 `cfg` 代码的 clippy 与 rustdoc |
| `tray-check` | Linux、macOS、Windows | `tray` feature 的 clippy 与单元测试 |
| `tests` | Linux x86_64/arm64、macOS arm64、Windows amd64 | Rust 套件（不含 OCR） |
| `ocr-tests` | Linux amd64、macOS arm64、Windows amd64 | OCR 用例，并行 |
| `cross-check` | Linux | 编译并 lint 四个没有 runner 的目标 |
| `frontend-test` | Linux | `node --test` |
| `e2e` | Linux | Playwright |
| `audit` | Linux | `cargo audit` |

完整定义见 [`ci.yml`](https://github.com/veoco/nanofile/blob/main/.github/workflows/ci.yml)。工作流整体布局见 [CI 与发布](/zh/dev/ci-releases)。
