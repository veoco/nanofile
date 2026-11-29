// 每个 OpenAPI operation 一页：`/zh/reference/api/operations/{operationId}`。
// 侧边栏由 `docs/.vitepress/config.mts` 按 tag 分组生成；页面集合与侧边栏都来自
// 已提交的 OpenAPI 文档。

import { usePaths } from 'vitepress-openapi'
import spec from '../../../../public/openapi.zh.json' with { type: 'json' }

export default {
  paths() {
    return usePaths({ spec })
      .getPathsByVerbs()
      .map(({ operationId, summary }) => ({
        params: {
          operationId,
          pageTitle: summary,
        },
      }))
  },
}
