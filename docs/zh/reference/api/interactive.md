---
description: 在浏览器里对你自己部署的 Nanofile 实例发起 API 请求。
aside: false
outline: false
---

# 交互式 API 参考

本页渲染一份 OpenAPI 3.1 文档，描述 `/api2/`、`/api/v2.1/` 与 `/api/` 上的全部
REST 接口：参数、鉴权与响应。每个接口末尾都有 Playground，可以向你自己选择的
服务器发起真实请求。

参考里的每个接口只描述一次，本页与接口自己的页面显示同一段描述。侧边栏的
**API 接口** 分组列出全部接口，按 tag 分组并带方法徽章。同步协议、WebDAV、通知
WebSocket 与传输 URL 是协议而不是 REST 资源，它们在 **协议** 分组下各自成页。

## 开始之前

- **使用 API 密钥，不要用密码。** 在 **设置 → API 密钥**
  （`/settings/api-keys/`）里创建一个只带所需能力的密钥，粘贴到 Playground 的
  授权字段。它按 `Authorization: Bearer <key>` 发送；旧的 `Token` 写法也接受。
- **把 Playground 指向你的实例。** 默认服务器是 `http://127.0.0.1:8082`；
  在 Playground 的服务器选择器里改成你的地址。本站与实例不同源，实例必须在
  [`server.cors_allowed_origins`](/zh/guide/configure/configuration) 中允许本站。
- **两步验证账号。** API 密钥不需要 OTP 验证码；开启两步验证的账号不要在本页
  用密码登录。

## 不能在这里试的接口

少数接口无法在本页的 Playground 里运行：

- 二进制下载：文件内容、文件版本、数据块与头像；
- multipart 上传：`POST /api2/repos/{repo_id}/file/` 与头像上传；
- `/api/keys/` 下的会话专用密钥管理接口：浏览器会话还需要 CSRF 令牌，而 API
  密钥按设计不能管理密钥。

## 完整规范

- [OpenAPI 3.1 文档（英文，JSON）](/nanofile/openapi.json)
- [OpenAPI 3.1 文档（中文，JSON）](/nanofile/openapi.zh.json)

<script setup lang="ts">
import { useData } from 'vitepress'
import { useTheme } from 'vitepress-openapi/client'
import spec from '../../../public/openapi.zh.json'

const { lang } = useData()
useTheme({
  i18n: {
    locale: lang.value.startsWith('zh') ? 'zh' : 'en',
    fallbackLocale: 'en',
  },
  server: { allowCustomServer: true },
  markdown: {
    // 描述在源文件里是硬折行的；软换行应渲染成空格而不是 <br>。
    config: (md) => md.set({ breaks: false }),
  },
})
</script>

<OASpec :spec="spec" group-by-tags lazy-rendering hide-info />
