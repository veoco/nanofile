// One page per OpenAPI operation: `/reference/api/operations/{operationId}`.
// The sidebar groups these pages by tag in `docs/.vitepress/config.mts`; both
// the page set and the sidebar come from the committed OpenAPI document.

import { usePaths } from 'vitepress-openapi'
import spec from '../../../public/openapi.json' with { type: 'json' }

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
