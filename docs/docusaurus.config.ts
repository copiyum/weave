import type { Config } from '@docusaurus/types'
import type { Options, ThemeConfig } from '@docusaurus/preset-classic'

const config: Config = {
  title: 'Weave',
  tagline: 'Authorization without a network hop',
  favicon: 'img/logo.svg',
  // Reserved placeholder; replace when the Cloudflare docs domain is known.
  url: 'https://weave.invalid',
  baseUrl: '/',
  organizationName: 'copiyum',
  projectName: 'weave',
  onBrokenLinks: 'throw',
  i18n: {
    defaultLocale: 'en',
    locales: ['en'],
  },
  presets: [
    [
      'classic',
      {
        docs: {
          path: 'content',
          routeBasePath: '/',
          sidebarPath: './sidebars.ts',
        },
        blog: false,
        sitemap: false,
        theme: {
          customCss: './src/css/custom.css',
        },
      } satisfies Options,
    ],
  ],
  themeConfig: {
    colorMode: {
      respectPrefersColorScheme: true,
    },
    navbar: {
      title: 'Weave',
      logo: {
        alt: 'Weave',
        src: 'img/logo.svg',
      },
      items: [
        { to: '/getting-started', label: 'Guide', position: 'left' },
        { to: '/model', label: 'Model', position: 'left' },
        { to: '/api', label: 'API', position: 'left' },
        {
          href: 'https://github.com/copiyum/weave',
          label: 'GitHub',
          position: 'right',
        },
      ],
    },
    footer: {
      style: 'dark',
      links: [
        {
          title: 'Documentation',
          items: [
            { label: 'Getting started', to: '/getting-started' },
            { label: 'Model language', to: '/model' },
            { label: 'API reference', to: '/api' },
          ],
        },
        {
          title: 'Project',
          items: [
            { label: 'GitHub', href: 'https://github.com/copiyum/weave' },
            { label: 'MIT License', href: 'https://github.com/copiyum/weave/blob/main/LICENSE' },
          ],
        },
      ],
      copyright: `Copyright © ${new Date().getFullYear()} Weave contributors`,
    },
  } satisfies ThemeConfig,
}

export default config
