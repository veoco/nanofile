---
description: Try the Nanofile API from the browser against your own instance.
aside: false
outline: false
---

# Interactive API reference

This page renders the OpenAPI 3.1 document generated from the rest of this
reference: every REST operation on `/api2/`, `/api/v2.1/` and `/api/`, with its
parameters, authentication and responses. Each operation ends in a Playground
that sends a real request to a server you choose.

The [hand-written reference](/reference/api/) is the source of this page and
explains the Seafile differences in prose. Each operation also has its own page:
the **API operations** sidebar group lists every one, grouped by tag, with its
method badge.

## Before you start

- **Use an API key, not a password.** Create a key under **Settings → API Keys**
  (`/settings/api-keys/`) with only the capabilities you want to try, then paste
  it into the Playground's authorization field. It is sent as
  `Authorization: Bearer <key>`; the legacy `Token` spelling works too.
- **Point the Playground at your instance.** The default server is
  `http://127.0.0.1:8082`. Change it in the Playground's server selector. This
  site and your instance are different origins, so the instance must allow this
  site in [`server.cors_allowed_origins`](/guide/configure/configuration#frequently-changed-keys).
- **Two-factor accounts.** An API key needs no OTP code. Do not use the password
  login here when the account has two-factor authentication enabled.

## What cannot be tried here

A few operations cannot be used from this page:

- binary downloads: file content, file revisions, blocks and avatars;
- multipart uploads: `POST /api2/repos/{repo_id}/file/` and the avatar upload;
- the session-only key management routes under `/api/keys/`: a browser session
  would also need a CSRF token, and API keys are deliberately unable to manage
  keys.

## Full specification

- [OpenAPI 3.1 document (JSON)](/nanofile/openapi.json)

<script setup lang="ts">
import { useData } from 'vitepress'
import { useTheme } from 'vitepress-openapi/client'
import spec from '../../public/openapi.json'

const { lang } = useData()
useTheme({
  i18n: {
    locale: lang.value.startsWith('zh') ? 'zh' : 'en',
    fallbackLocale: 'en',
  },
  server: { allowCustomServer: true },
})
</script>

<OASpec :spec="spec" group-by-tags lazy-rendering hide-info />
