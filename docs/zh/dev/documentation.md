---
description: 如何撰写与审校 Nanofile 文档页面。
---
# 文档

站点用 VitePress 从 `docs/` 构建。每个英文页面在 `docs/zh/` 下都有简体中文镜像；两者在同一个提交里修改。本页是指南、参考与开发页面的写作规范。

## 页面类型

- **教程** —— 面向第一次使用者的线性路径。一个结果，尽量少解释，最后有验证。
- **操作指南** —— 给已经了解产品的人做一件事。前置条件、步骤、验证、排障。
- **解释** —— 说明某物是什么、为什么这样工作。不写编号步骤。
- **参考** —— 穷举式查找，通常放在 `/reference/`。指南链接过去，不复制。

## 页面模板

```md
---
description: 一句话说明本页解决什么问题。
---
# 任务或概念

一句话说明结果。**适合谁：** … **前置条件：** …

## Before you start
## Steps
## Verify
## Troubleshoot
## Related
```

解释页把 `Steps`/`Verify` 换成概念小节，并保持标题层级稳定。

## 语气与结构

- 任务页用第二人称和祈使句；解释页用陈述句。
- 一段只讲一件事。短段落优于长段落。
- 关键警告放在 `::: warning` 或 `::: danger` 块里，不要埋在段落中间。
- 每个任务页都有 **Verify** 小节和 **Related** 列表。
- 表格用于选项与对照，不用来写多步流程。
- 目标 80–120 行；超过约 200 行才拆分，线性教程如果拆开反而难跟可以留在一页。
- 一个主题只有一个所有者页面。其他页面链接过去，不重复同一段话。

## 术语

| English | 中文 |
|---|---|
| library | 资料库 |
| share link | 分享链接 |
| upload link | 上传链接 |
| WebDAV key | WebDAV 密钥 |
| API key | API 密钥 |
| sync token | 同步令牌 |
| session | 会话 |
| credential | 凭据 |
| site URL | 对外地址（`site_url`） |
| master secret | 主密钥 |
| sandbox | 沙盒 |
| full-text index | 全文索引 |
| backfill | 补扫 |
| re-index | 重新索引 |
| probe | 探针 |

用“资料库”，不要用“repo”，除非在引用 Seafile 路径或 API。页面与侧栏名用“任务”（Task Management），排队中与运行中的条目也用“任务”；运行记录列表里的单次后台运行用“作业”（job，界面即 Job/All jobs），指南首次出现时写“后台作业”。

## UI 文案

UI 文案以 `server/locales/en.toml` 与 `server/locales/zh.toml` 为准，不要凭记忆写。尤其是：

| English | 中文 |
|---|---|
| System Settings | 系统设置 |
| User Management | 用户管理 |
| Share Management | 分享管理 |
| Task Management | 任务管理 |
| Email Management | 邮件管理 |
| Restart server | 重启服务 |
| Sessions & Credentials | 会话与凭据 |
| Authentication | 身份验证 |
| Two-Factor Authentication | 两步验证 |

如果 UI 改了标签，在同一个改动里改 locale 文件和引用它的页面。

## 双语页面

- 英文是源语言。中文页面是完整镜像，不是摘要。
- 保持相同的标题层级和相同的页面集合。页面集合由 checker 对每一组强制检查，但标题层级只在指南上比较。
- 翻译正文；代码、命令、路径和字段名保持不变。
- 使用中文标点和中文引号。中文正文里不要留 ASCII 引号。
- 中文由母语者审校；checker 判断不了语义。

## README

两个根 README 是项目门面：GitHub 直接展示，发布流程还会把 `README.md` 复制进每个归档，所以文字要能离线独立成立。

- 特性列表是落地页摘要，不是更新日志：一个主题一条，每条一行，最多 8 条。首页 8 张卡片正好两行四列——VitePress 对「大于 3 且不是 3 的倍数」的数量渲染 `grid-4`，第 9 张会让第二行短一格。
- 同一组标签、同一顺序，也是站点首页卡片与 `what-is-nanofile` 的「它是什么」列表（该列表多一条「一个二进制」）。三处一起改；`node tools/check-readme.mjs` 会在不一致时失败。
- 细节写在 owner 页面。新能力并入已有的某条（管理后台、可选媒体）或替换掉一条，不要给某条再补一句。
- 两个 README 在同一个提交里改。
- README 里的站内链接是真实链接：移动页面时同步改 README，同一个脚本会把 `https://veoco.github.io/nanofile/` 下的每个链接对照 `docs/` 解析。

## 链接与锚点

- 站内链接用绝对路径和 clean URL：`/guide/use/files-and-sharing`，不要用相对的 `.md` 路径。
- 链接一个 API 接口写成 `/reference/api/operations/<operationId>`；checker 会对照已提交的 OpenAPI 文档解析这个 id。不要链接已删除的专题页——重定向是给读者的，不是给文档用的。
- 需要稳定的跨页链接时用显式 anchor（`## Sharing policy {#sharing-policy}`）。checker 会解析显式 anchor 与标题 slug。
- 移动页面时，在 `docs/public/` 下加静态重定向，并更新所有内部链接、sidebar、指南索引与 README。
- 不要把 `http://localhost` 写成自动链接；放进反引号里，免得 VitePress 把它当成死页面。

## 图片

- 图片放 `docs/public/images/`，文件名要有描述性。
- 每张图都要 alt 文本；有信息量时再加 caption。
- UI 截图使用固定的演示数据，不能有个人信息。对比度重要时提供亮/暗两版。
- 截图是维护成本：UI 变了就更新，否则不要放。

## 审校清单

- [ ] 页面说明适合谁、假设了什么。
- [ ] 任务页有前置条件、步骤和验证。
- [ ] 概念页解释“为什么”，不只说“是什么”。
- [ ] UI 文案与 locale 文件一致。
- [ ] 两种语言的所有内部链接和锚点都能解析。
- [ ] README 与站点首页、`what-is-nanofile` 列出同一组特性。
- [ ] 中文页面深度与标题结构一致。
- [ ] `npm run --prefix docs check` 与 `npm run --prefix docs build` 通过。
- [ ] 页面在 sidebar 中；关键页面还会从指南索引链接过去。

## API 参考

`docs/reference/api/` 只保留不描述单个接口的页面：

- `index.md` —— 概述：接口面、凭据、约定、限制。
- `interactive.md` —— 用 `vitepress-openapi` 渲染已提交的 OpenAPI 文档，按 tag 分组，每个接口带 Playground。
- `authentication.md` —— 凭据与 API 密钥模型。
- `compatibility.md` —— 与官方 Seafile API 参考的对照。
- `transfers.md`、`sync.md`、`webdav.md`、`notification.md` —— OpenAPI 文档覆盖不到的 HTTP 接口面：token 传输 URL 与协议。
- `operations/[operationId].md` —— VitePress 动态路由。它从已提交的文档渲染单个接口；`[operationId].paths.js` 枚举路由，`docs/.vitepress/config.mts` 用同一份文档生成 **API 接口** 侧边栏。两者都不手工维护。

侧边栏只按 `/reference/` 设一个键，所以参考区每个页面都能看到接口分组；当前页面属于某个分组时，该分组会自动展开。不要再加按页面的侧边栏键。

### OpenAPI 源

接口写在 `docs/openapi/<locale>/*.md`：每个接口一个 `##` 小节，含 marker、散文、示例与 Seafile 说明。一个小节可以记录一个接口，也可以记录同一路由的多个 method。文件名就是 tag（`files`、`sharing` 等）；它在 `docs/scripts/openapi/config.mjs` 里的描述会渲染在该 tag 分组的顶部。

- 英文文件开头有一行 `Source:`，列出该文件记录的 handler、service 与测试路径；中文镜像不重复这一行，因为两种语言里的路径相同。生成器只解析 `##` 小节，忽略包括这一行在内的其余内容；`check` 不校验它，所以路径移动时要记得一起改；`docs_api_reference_test` 只保证每个英文文件都有这一行、中文镜像不重复。
- 生成器（`docs/scripts/openapi/lib.mjs`）把小节的散文作为接口的 `description`：marker 与结构化的 Response、Body、Errors 标签会被去掉。只有「标签 + 一个示例」的行会消失；标签行若还接着解释，则保留解释（以及它引用的行内示例）。查询参数取自 marker 与查询表格，成功状态、请求/响应示例取自标签，随后把每个链接改写到接口页或已发布页。解析不了的链接会让构建失败，而不是发出死链。
- 请求体用 `**请求体**（媒体类型）` 引入；接受多种编码就重复该标签。标签行里点名多种编码时，生成器会全部声明。`**响应 \`NNN\`**` 引入响应；重复同一状态会追加另一种示例，示例会合并（`null` 与有类型的值相邻时变成 `anyOf: [type, null]`）。正文里任何反引号状态码都会生成一条带通用说明的响应，因此在句子里写到 `304`、`409`、`429` 等即可；带状态码与示例的 `**错误**` 标签会填入该状态码的正文。二进制接口（文件字节、缩略图、版本）改而声明 `application/octet-stream`，`BODYLESS_OPERATIONS` 里的路由不记录请求体，`EMPTY_RESPONSE_OPERATIONS` 里的路由只返回状态码、不记录响应内容。
- `**响应头**` 标签后接 `| 响应头 | 含义 |` 表格，把响应头挂到它上方的响应标签（没有则挂到成功响应）上。`| 字段 | 必填 | 含义 |` 表格会设置请求 schema 的 `required` 集合与字段说明；`| 查询 | 含义 |` 表格记录查询参数（可选的 `必填` 列把参数标为 required）。标签必须位于行首：Response/Body 标签出现在句子中间是源错误，因为标签前的散文会被归到错误的接口上。
- 这些示例是文档唯一的类型信息：服务端用 `serde_json` 值拼出 Seafile 的动态 JSON，没有可生成的 schema 元数据。因此示例必须是有效 JSON 且准确——从 handler 与测试里取。中英两份 payload 必须完全一致；`check` 会比较它们，并忽略本地化的 schema 说明。multipart 的文件字段会变成 `format: binary`，因此 multipart 请求体不需要 JSON 示例。
- 接口还带 `x-nanofile-success`，即文档记录的成功状态；checker 用它定位成功响应，而不是按响应键的顺序猜。
- `npm run --prefix docs openapi` 重写 `docs/public/openapi.json` 与 `docs/public/openapi.zh.json`；已提交文件过期时 `npm run --prefix docs check` 失败。
- operation 集合由两道守卫锁定：`openapi_spec_test` 把文档与 `capability::route_inventory()` 比较，`docs_api_reference` 把源目录与同一张表比较。新增接口时，能力表与源小节必须在同一个改动里。
- `docs/openapi/` 不作为页面渲染。一个接口只在源里描述一次：过去重复散文的专题页已删除，它们的 URL 在 `docs/public/` 下有静态重定向。
- VitePress 的本地搜索不会索引动态路由，接口页从侧边栏进入；概述、概念页与协议页仍可搜索。

## 命令

```bash
npm ci --prefix docs
npm run --prefix docs openapi
npm run --prefix docs check
npm run --prefix docs build
cargo test -p server --test api docs_api_reference
cargo test -p server --test api openapi_spec
```

checker 会遍历 `docs/guide`、`docs/reference` 与 `docs/dev`，比较中英页面集合、所有内部链接与锚点，以及**指南的** sidebar 覆盖；标题层级与 `description` frontmatter 只在指南上比较。它把指向动态接口页的链接对照已提交的 OpenAPI 文档解析，并要求 `MOVED` 清单里的每个页面都有静态重定向：移动页面时把旧 URL 加进那份清单。缺少 `description` 只是 warning，不是 error。checker 还会校验 compatibility 页的 Summary 计数与它的操作行是否一致。

## 相关

- [贡献指南](/zh/dev/contributing) —— 代码与提交规则。
- [测试](/zh/dev/testing) —— Rust、前端与浏览器套件。
- [构建](/zh/dev/build) —— 工具链与前端资源。
