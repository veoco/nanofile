import { defineConfig } from 'vitepress'
import { useSidebar } from 'vitepress-openapi'
import enSpec from '../public/openapi.json'
import zhSpec from '../public/openapi.zh.json'

/** Sidebar groups for the per-operation pages, grouped by tag. */
function operationSidebar(spec: unknown, linkPrefix: string) {
  const document = spec as { tags?: Array<{ name?: string }> }
  const tags = (document.tags ?? [])
    .map((tag) => tag.name)
    .filter((name): name is string => Boolean(name))
  const sidebarSpec = spec as NonNullable<Parameters<typeof useSidebar>[0]>['spec']
  return useSidebar({ spec: sidebarSpec })
    .generateSidebarGroups({ linkPrefix, tags })
    .map((group) => ({ ...group, collapsed: true }))
}

const enOperationSidebar = operationSidebar(enSpec, '/reference/api/operations/')
const zhOperationSidebar = operationSidebar(zhSpec, '/zh/reference/api/operations/')

type ReferenceLabels = {
  apiReference: string
  overview: string
  interactive: string
  authentication: string
  compatibility: string
  operations: string
  protocols: string
  sync: string
  transfers: string
  webdav: string
  notification: string
  commandLine: string
  cli: string
}

const EN_REFERENCE: ReferenceLabels = {
  apiReference: 'API reference',
  overview: 'Overview',
  interactive: 'Interactive reference',
  authentication: 'Authentication and credentials',
  compatibility: 'Seafile compatibility',
  operations: 'API operations',
  protocols: 'Protocols',
  sync: 'Sync protocol',
  transfers: 'Transfer URLs',
  webdav: 'WebDAV',
  notification: 'Notification WebSocket',
  commandLine: 'Command line',
  cli: 'Command line'
}

const ZH_REFERENCE: ReferenceLabels = {
  apiReference: 'API 参考',
  overview: '概述',
  interactive: '交互式参考',
  authentication: '认证与凭据',
  compatibility: '与 Seafile API 的兼容性',
  operations: 'API 接口',
  protocols: '协议',
  sync: '同步协议',
  transfers: '传输 URL',
  webdav: 'WebDAV',
  notification: '通知 WebSocket',
  commandLine: '命令行',
  cli: '命令行'
}

/**
 * The reference section's sidebar. It is keyed once for the whole section, so
 * the operation groups are visible from every reference page instead of
 * appearing only after navigating into an operation. A collapsed group expands
 * on its own when it holds the active page (VitePress' sidebar control).
 */
function referenceSidebar(
  localePrefix: string,
  labels: ReferenceLabels,
  groups: ReturnType<typeof operationSidebar>
) {
  return [
    {
      text: labels.apiReference,
      items: [
        { text: labels.overview, link: `${localePrefix}/reference/api/` },
        { text: labels.interactive, link: `${localePrefix}/reference/api/interactive` },
        { text: labels.authentication, link: `${localePrefix}/reference/api/authentication` },
        { text: labels.compatibility, link: `${localePrefix}/reference/api/compatibility` }
      ]
    },
    {
      text: labels.operations,
      items: groups
    },
    {
      text: labels.protocols,
      items: [
        { text: labels.sync, link: `${localePrefix}/reference/api/sync` },
        { text: labels.transfers, link: `${localePrefix}/reference/api/transfers` },
        { text: labels.webdav, link: `${localePrefix}/reference/api/webdav` },
        { text: labels.notification, link: `${localePrefix}/reference/api/notification` }
      ]
    },
    {
      text: labels.commandLine,
      items: [{ text: labels.cli, link: `${localePrefix}/reference/cli` }]
    }
  ]
}

const enReferenceSidebar = referenceSidebar('', EN_REFERENCE, enOperationSidebar)
const zhReferenceSidebar = referenceSidebar('/zh', ZH_REFERENCE, zhOperationSidebar)

const enSidebar = {
  '/guide/': [
    {
      text: 'Start here',
      items: [
        { text: 'Nanofile guide', link: '/guide/' },
        { text: 'What is Nanofile?', link: '/guide/start/what-is-nanofile' },
        { text: 'Choose a deployment', link: '/guide/start/choose-deployment' },
        { text: 'Installing and first run', link: '/guide/start/getting-started' }
      ]
    },
    {
      text: 'Using Nanofile',
      items: [
        { text: 'Web interface', link: '/guide/use/web-interface' },
        { text: 'Files and sharing', link: '/guide/use/files-and-sharing' },
        { text: 'Connecting clients', link: '/guide/use/clients' },
        { text: 'Account security', link: '/guide/use/account-security' },
        { text: 'Automatic people tags', link: '/guide/use/people-tags' },
        { text: 'Text in images and PDFs (OCR)', link: '/guide/use/ocr' }
      ]
    },
    {
      text: 'Deployment',
      items: [
        { text: 'Docker', link: '/guide/deploy/docker' },
        { text: 'Running in the background', link: '/guide/deploy/running-in-background' },
        { text: 'Windows service and desktop tray', link: '/guide/deploy/desktop-and-service' },
        { text: 'HTTPS and reverse proxy', link: '/guide/deploy/https-and-reverse-proxy' }
      ]
    },
    {
      text: 'Configuration',
      items: [
        { text: 'Configuration', link: '/guide/configure/configuration' },
        { text: 'Data directory', link: '/guide/configure/data-directory' },
        { text: 'Email notifications', link: '/guide/configure/email' }
      ]
    },
    {
      text: 'Administration and security',
      items: [
        { text: 'Users and sharing', link: '/guide/admin/users-and-sharing' },
        { text: 'Security', link: '/guide/admin/security' },
        { text: 'Sandbox', link: '/guide/admin/sandbox' }
      ]
    },
    {
      text: 'Operations',
      items: [
        { text: 'Backup, restore and upgrade', link: '/guide/operate/backup-and-upgrade' },
        { text: 'Maintenance', link: '/guide/operate/maintenance' },
        { text: 'Monitoring', link: '/guide/operate/monitoring' },
        { text: 'Troubleshooting', link: '/guide/operate/troubleshooting' }
      ]
    }
  ],
  '/reference/': enReferenceSidebar,
  '/dev/': [
    {
      text: 'Development',
      items: [
        { text: 'Architecture', link: '/dev/architecture' },
        { text: 'Upgrade compatibility', link: '/dev/upgrade-compatibility' },
        { text: 'Building', link: '/dev/build' },
        { text: 'Seafile compatibility', link: '/dev/protocol' },
        { text: 'Sandbox internals', link: '/dev/sandbox' },
        { text: 'OCR internals', link: '/dev/ocr' },
        { text: 'Frontend', link: '/dev/frontend' },
        { text: 'Testing', link: '/dev/testing' },
        { text: 'CI and releases', link: '/dev/ci-releases' },
        { text: 'Contributing', link: '/dev/contributing' },
        { text: 'Documentation', link: '/dev/documentation' }
      ]
    }
  ]
}

const zhSidebar = {
  '/zh/guide/': [
    {
      text: '上手',
      items: [
        { text: 'Nanofile 指南', link: '/zh/guide/' },
        { text: '什么是 Nanofile？', link: '/zh/guide/start/what-is-nanofile' },
        { text: '选择部署方式', link: '/zh/guide/start/choose-deployment' },
        { text: '安装与首次运行', link: '/zh/guide/start/getting-started' }
      ]
    },
    {
      text: '使用 Nanofile',
      items: [
        { text: '网页界面', link: '/zh/guide/use/web-interface' },
        { text: '文件与分享', link: '/zh/guide/use/files-and-sharing' },
        { text: '客户端接入', link: '/zh/guide/use/clients' },
        { text: '账号安全', link: '/zh/guide/use/account-security' },
        { text: '自动人物标签', link: '/zh/guide/use/people-tags' },
        { text: '图片与 PDF 文字识别（OCR）', link: '/zh/guide/use/ocr' }
      ]
    },
    {
      text: '部署',
      items: [
        { text: 'Docker 部署', link: '/zh/guide/deploy/docker' },
        { text: '后台运行与自启动', link: '/zh/guide/deploy/running-in-background' },
        { text: 'Windows 服务与桌面托盘', link: '/zh/guide/deploy/desktop-and-service' },
        { text: 'HTTPS 与反向代理', link: '/zh/guide/deploy/https-and-reverse-proxy' }
      ]
    },
    {
      text: '配置',
      items: [
        { text: '配置', link: '/zh/guide/configure/configuration' },
        { text: '数据目录', link: '/zh/guide/configure/data-directory' },
        { text: '邮件通知', link: '/zh/guide/configure/email' }
      ]
    },
    {
      text: '管理与安全',
      items: [
        { text: '用户与分享', link: '/zh/guide/admin/users-and-sharing' },
        { text: '安全', link: '/zh/guide/admin/security' },
        { text: '沙盒', link: '/zh/guide/admin/sandbox' }
      ]
    },
    {
      text: '运维',
      items: [
        { text: '备份、恢复与升级', link: '/zh/guide/operate/backup-and-upgrade' },
        { text: '维护', link: '/zh/guide/operate/maintenance' },
        { text: '监控', link: '/zh/guide/operate/monitoring' },
        { text: '故障排查', link: '/zh/guide/operate/troubleshooting' }
      ]
    }
  ],
  '/zh/reference/': zhReferenceSidebar,
  '/zh/dev/': [
    {
      text: '开发',
      items: [
        { text: '架构', link: '/zh/dev/architecture' },
        { text: '升级兼容性', link: '/zh/dev/upgrade-compatibility' },
        { text: '构建', link: '/zh/dev/build' },
        { text: 'Seafile 兼容性', link: '/zh/dev/protocol' },
        { text: '沙盒内部', link: '/zh/dev/sandbox' },
        { text: 'OCR 内部', link: '/zh/dev/ocr' },
        { text: '前端', link: '/zh/dev/frontend' },
        { text: '测试', link: '/zh/dev/testing' },
        { text: 'CI 与发布', link: '/zh/dev/ci-releases' },
        { text: '贡献指南', link: '/zh/dev/contributing' },
        { text: '文档', link: '/zh/dev/documentation' }
      ]
    }
  ]
}

const editPattern = 'https://github.com/veoco/nanofile/edit/main/docs/:path'

export default defineConfig({
  title: 'Nanofile',
  description: 'A wire-compatible Seafile server written in Rust.',
  base: '/nanofile/',
  cleanUrls: true,
  lastUpdated: true,
  // Dynamic operation pages carry their title in the route params; the sidebar
  // entry is derived from the same OpenAPI document.
  transformPageData(pageData) {
    const pageTitle = pageData.params?.pageTitle
    if (typeof pageTitle === 'string') pageData.title = pageTitle
  },
  sitemap: {
    hostname: 'https://veoco.github.io',
    // VitePress builds sitemap URLs without the deployment base; the site lives
    // under /nanofile/, so prefix each entry (and its locale alternate).
    transformItems: (items) => {
      const withBase = (url: string) => `/nanofile/${url.replace(/^\/+/, '')}`
      return items.map((item) => ({
        ...item,
        url: withBase(item.url),
        links: item.links?.map((link) => ({
          ...link,
          url: withBase(link.url)
        }))
      }))
    }
  },
  head: [['link', { rel: 'icon', href: '/nanofile/favicon.svg' }]],
  themeConfig: {
    logo: '/favicon.svg',
    socialLinks: [
      { icon: 'github', link: 'https://github.com/veoco/nanofile' }
    ],
    outline: { level: [2, 3], label: 'On this page' },
    docFooter: { prev: 'Previous page', next: 'Next page' },
    lastUpdated: { text: 'Last updated' },
    darkModeSwitchLabel: 'Appearance',
    lightModeSwitchTitle: 'Switch to light theme',
    darkModeSwitchTitle: 'Switch to dark theme',
    sidebarMenuLabel: 'Menu',
    returnToTopLabel: 'Return to top',
    langMenuLabel: 'Change language',
    skipToContentLabel: 'Skip to content',
    search: {
      provider: 'local',
      options: {
        translations: {
          button: { buttonText: 'Search', buttonAriaLabel: 'Search' },
          modal: {
            displayDetails: 'Display detailed list',
            resetButtonTitle: 'Reset search',
            backButtonTitle: 'Close search',
            noResultsText: 'No results for',
            footer: {
              selectText: 'to select',
              selectKeyAriaLabel: 'enter',
              navigateText: 'to navigate',
              navigateUpKeyAriaLabel: 'up arrow',
              navigateDownKeyAriaLabel: 'down arrow',
              closeText: 'to close',
              closeKeyAriaLabel: 'escape'
            }
          }
        },
        locales: {
          zh: {
            translations: {
              button: { buttonText: '搜索', buttonAriaLabel: '搜索' },
              modal: {
                displayDetails: '显示详细列表',
                resetButtonTitle: '清除搜索',
                backButtonTitle: '关闭搜索',
                noResultsText: '未找到结果',
                footer: {
                  selectText: '选择',
                  selectKeyAriaLabel: '回车',
                  navigateText: '切换',
                  navigateUpKeyAriaLabel: '上箭头',
                  navigateDownKeyAriaLabel: '下箭头',
                  closeText: '关闭',
                  closeKeyAriaLabel: 'Esc'
                }
              }
            }
          }
        }
      }
    },
    editLink: {
      pattern: editPattern,
      text: 'Edit this page'
    },
    footer: {
      message: 'Released under the MIT License.',
      copyright: 'Copyright © 2026 veoco'
    }
  },
  locales: {
    root: {
      label: 'English',
      lang: 'en-US',
      themeConfig: {
        nav: [
          { text: 'Guide', link: '/guide/' },
          { text: 'Reference', link: '/reference/api/' },
          { text: 'Development', link: '/dev/architecture' }
        ],
        sidebar: enSidebar
      }
    },
    zh: {
      label: '简体中文',
      lang: 'zh-CN',
      link: '/zh/',
      themeConfig: {
        nav: [
          { text: '指南', link: '/zh/guide/' },
          { text: '参考', link: '/zh/reference/api/' },
          { text: '开发', link: '/zh/dev/architecture' }
        ],
        sidebar: zhSidebar,
        outline: { level: [2, 3], label: '本页目录' },
        docFooter: { prev: '上一页', next: '下一页' },
        lastUpdated: { text: '最后更新' },
        darkModeSwitchLabel: '外观',
        lightModeSwitchTitle: '切换到浅色主题',
        darkModeSwitchTitle: '切换到深色主题',
        sidebarMenuLabel: '菜单',
        returnToTopLabel: '回到顶部',
        langMenuLabel: '切换语言',
        skipToContentLabel: '跳到内容',
        editLink: {
          pattern: editPattern,
          text: '在 GitHub 上编辑此页'
        },
        footer: {
          message: '基于 MIT 许可证发布。',
          copyright: '版权所有 © 2026 veoco'
        }
      }
    }
  }
})
