---
aside: false
outline: false
title: API 接口
---

<script setup lang="ts">
import { useData, useRoute } from 'vitepress'
import { useTheme } from 'vitepress-openapi/client'
import spec from '../../../../public/openapi.zh.json'

const route = useRoute()
const operationId = route.data.params.operationId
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

<!-- 响应状态切换的 Tabs（reka-ui）在服务端与客户端渲染不一致，原地注水会报不匹配。
接口内容本来就是交互式的，因此只在客户端渲染。 -->
<ClientOnly>
  <OAOperation :operationId="operationId" :spec="spec" />
  <template #fallback>
    <p>正在加载接口…</p>
  </template>
</ClientOnly>
