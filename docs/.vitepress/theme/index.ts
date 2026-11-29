// VitePress theme: the stock theme plus the OpenAPI components.
//
// `vitepress-openapi/client` registers `OASpec`, `OAOperation`, the Playground
// and the rest globally; the pages only pass their own specification. Keep the
// stylesheet import here: it is needed on every page that renders a component.

import DefaultTheme from 'vitepress/theme';
import type { Theme } from 'vitepress';
import { theme } from 'vitepress-openapi/client';
import 'vitepress-openapi/dist/style.css';

export default {
  extends: DefaultTheme,
  enhanceApp(context) {
    return theme.enhanceApp(context);
  },
} satisfies Theme;
