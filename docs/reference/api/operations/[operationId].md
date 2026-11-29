---
aside: false
outline: false
title: API operation
---

<script setup lang="ts">
import { useData, useRoute } from 'vitepress'
import { useTheme } from 'vitepress-openapi/client'
import spec from '../../../public/openapi.json'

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
    // Descriptions are hard-wrapped in the source; a soft line break is a
    // space, not a <br>.
    config: (md) => md.set({ breaks: false }),
  },
})
</script>

<!-- The response tabs (reka-ui) render differently on the server and on the
client; hydrating them in place logs a mismatch. The operation is interactive
content anyway, so render it client-side only. -->
<ClientOnly>
  <OAOperation :operationId="operationId" :spec="spec" />
  <template #fallback>
    <p>Loading the operation…</p>
  </template>
</ClientOnly>
