# 元数据与搜索

## 获取元数据配置 {#get-api-v2-1-repos-repo-id-metadata}

`GET /api/v2.1/repos/{repo_id}/metadata/`

**响应 `200`**

```json
{
  "enabled": true,
  "tags_enabled": true,
  "details_settings": "{}",
  "global_hidden_columns": [],
  "face_recognition_enabled": false,
  "summary_enabled": false,
  "show_view": true
}
```

人脸识别与摘要报告为关闭，且无法开启；`show_view` 恒为 `true`。需要 `metadata.read`。

每个资料库只有一行元数据配置；下面的 `PUT` 以原子 upsert 更新它。

## 启用或停用元数据 {#put-api-v2-1-repos-repo-id-metadata}

`PUT /api/v2.1/repos/{repo_id}/metadata/`

**请求体**（JSON）—— `{"enabled": true}`（缺席时默认 `true`）。

**响应 `200`** —— `{"success": true}`。需要 `metadata.write`。

官方参考另有 `DELETE` 停用；Nanofile 用同一个 `PUT` 加 `enabled: false`。

## 列出标签 {#get-api-v2-1-repos-repo-id-metadata-tags}

`GET /api/v2.1/repos/{repo_id}/metadata/tags/?start=<n>&limit=<n>`

资料库级标签。`limit` 默认 1000、上限 1000；`start` 是偏移，上限 10,000,000。`limit=0` 返回空。

**响应 `200`**

```json
{
  "results": [
    {
      "_id": "1",
      "_tag_name": "Important",
      "_tag_color": "#ff0000",
      "_tag_source": "manual",
      "_tag_key": null,
      "_tag_file_links": [],
      "_creator": "",
      "_last_modifier": "",
      "_ctime": "2026-10-24T09:00:00+00:00",
      "_mtime": "2026-10-24T09:00:00+00:00"
    }
  ],
  "metadata": []
}
```

`_tag_source` 为 `manual` 表示用户创建的标签，`vision` 表示自动人物标签；
`_tag_key` 是稳定键（`person_any`、`person_single`、`person_group`），手动
标签为 `null`。

需要 `tag.read`。

## 创建标签 {#post-api-v2-1-repos-repo-id-metadata-tags}

`POST /api/v2.1/repos/{repo_id}/metadata/tags/`

**请求体**（JSON）—— `{"tags_data": [{"_tag_name": "Important", "_tag_color": "#ff0000"}]}`。名称会去重，空名称跳过，颜色会校验。

**响应 `200`** —— `{"tags": [<tag>]}`。需要 `tag.write`。

```json
{
  "tags": [
    {
      "_id": "1",
      "_tag_name": "Important",
      "_tag_color": "#ff0000",
      "_tag_source": "manual",
      "_tag_key": null,
      "_tag_file_links": [],
      "_creator": "",
      "_last_modifier": "",
      "_ctime": "2026-10-24T09:00:00+00:00",
      "_mtime": "2026-10-24T09:00:00+00:00"
    }
  ]
}
```

## 更新标签 {#put-api-v2-1-repos-repo-id-metadata-tags}

`PUT /api/v2.1/repos/{repo_id}/metadata/tags/`

**请求体**（JSON）—— `{"tags_data": [{"tag_id": "1", "tag": {"_tag_name": "…", "_tag_color": "#00ff00"}}]}`。

**响应 `200`** —— `{"success": true}`。需要 `tag.write`。

## 删除标签 {#delete-api-v2-1-repos-repo-id-metadata-tags}

`DELETE /api/v2.1/repos/{repo_id}/metadata/tags/`

**请求体**（JSON）—— `{"tag_ids": ["1", "2"]}`。

**响应 `200`** —— `{"success": true}`。需要 `tag.write`。

## 获取标签功能状态 {#get-api-v2-1-repos-repo-id-metadata-tags-status}

`GET /api/v2.1/repos/{repo_id}/metadata/tags-status/`

**响应 `200`** —— `{"enabled": true, "lang": "en"}`。需要 `tag.read`。

这个读接口是 Nanofile 的补充；官方参考只有写操作。

## 启用标签 {#put-api-v2-1-repos-repo-id-metadata-tags-status}

`PUT /api/v2.1/repos/{repo_id}/metadata/tags-status/`

开启标签功能（路由本身即请求，没有请求体）。

**响应 `200`** —— `{"success": true}`。需要 `tag.write`。

## 停用标签 {#delete-api-v2-1-repos-repo-id-metadata-tags-status}

`DELETE /api/v2.1/repos/{repo_id}/metadata/tags-status/`

关闭标签功能。

**响应 `200`** —— `{"success": true}`。需要 `tag.write`。

## 列出带某标签的文件 {#get-api-v2-1-repos-repo-id-metadata-tag-files-tag-id}

`GET /api/v2.1/repos/{repo_id}/metadata/tag-files/{tag_id}/?start=<n>&limit=<n>`

带 `tag_id` 的文件与目录，使用元数据记录形状。

**响应 `200`**

```json
{
  "results": [
    {
      "_id": "…",
      "_name": "notes.txt",
      "_parent_dir": "/",
      "_size": 1204,
      "_file_mtime": "2026-10-24T09:00:00+00:00",
      "_file_modifier": "user@example.com",
      "_tags": [{ "row_id": "1", "display_value": "Important" }]
    }
  ],
  "metadata": []
}
```

`start` 与 `limit` 的上限同标签列表，但这里都没有默认值：省略 `limit` 会一页返回带该标签的全部文件，因此请显式传 `limit`（最大 1000）。需要 `tag.read`。

## 设置文件的标签 {#put-api-v2-1-repos-repo-id-metadata-file-tags}

`PUT /api/v2.1/repos/{repo_id}/metadata/file-tags/`

**请求体**（JSON）—— `{"file_tags_data": [{"record_id": "…", "tags": ["1", "2"]}]}`。record id 来自记录接口。

**响应 `200`** —— `{"success": true}`。需要 `tag.write`。

移除自动（`vision`）标签会记下一条按文件的纠正记录，之后扫描不会再加回；重新加回会清除该纠正。标签编辑器之所以能管理自动标签，靠的就是这一点。

## 获取文件的元数据记录 {#get-api-v2-1-repos-repo-id-metadata-record}

`GET /api/v2.1/repos/{repo_id}/metadata/record/?parent_dir=<dir>&file_name=<name>`

解析文件的元数据记录，移动端据此拿到打标签所需的 record id。

**响应 `200`**

```json
{
  "results": [
    {
      "_id": "…",
      "_name": "notes.txt",
      "_parent_dir": "/",
      "_size": 1204,
      "_file_mtime": "2026-10-24T09:00:00+00:00",
      "_file_modifier": "user@example.com",
      "_tags": [{ "row_id": "1", "display_value": "Important" }]
    }
  ],
  "metadata": [
    { "key": "_size", "name": "_size", "type": "number" },
    { "key": "_file_modifier", "name": "_file_modifier", "type": "text" },
    { "key": "_file_mtime", "name": "_file_mtime", "type": "date" },
    { "key": "_tags", "name": "_tags", "type": "link" },
    { "key": "_description", "name": "_description", "type": "long-text" }
  ]
}
```

记录在 `results[0]`，其 `_id` 就是打标签接口所需的 record id。`metadata` 是固定的系统列清单（`_size` 为 `number`、`_file_modifier` 为 `text`、`_file_mtime` 为 `date`、`_tags` 为 `link`、`_description` 为 `long-text`），不是资料库的自定义列。保存的自定义字段会合并进记录对象。`file_name` 也可以写成 `name`。需要 `metadata.read`。

## 更新文件的元数据记录 {#put-api-v2-1-repos-repo-id-metadata-record}

`PUT /api/v2.1/repos/{repo_id}/metadata/record/`

**请求体**（JSON）—— `{"record_id": "…", "data": {"field": "value"}}`。`data` 中的每个键写入一个自定义字段：值为 `null` 会删除该字段，未出现在 `data` 中的字段保留原值（这是合并，不是整体替换）。`_id` 与 `_tags` 会被忽略；标签请通过文件标签接口修改。

**响应 `200`** —— `{"success": true}`。需要 `metadata.write`。

每个（资料库、路径、键）只保存一条记录。每次字段写入都是原子 upsert，因此并发更新不会为同一个键产生重复行。

## 相关用户 {#get-api-v2-1-repos-repo-id-related-users}

`GET /api/v2.1/repos/{repo_id}/related-users/`

资料库成员，供「最后修改者」过滤使用。

**响应 `200`**

```json
{
  "user_list": [
    { "email": "user@example.com", "name": "User", "contact_email": "user@example.com", "avatar_url": "https://files.example.com/avatar/render_primary/user@example.com/72/" }
  ]
}
```

需要 `library.read`。

## 搜索资料库中的文件 {#get-api2-search}

`GET /api2/search/?q=<text>&per_page=<n>&page=<n>&search_repo=<id|all>&search_filename_only=<bool>&search_path=<dir>&obj_type=<file|dir>`

桌面端使用的旧版跨库搜索。

| 查询参数 | 含义 |
| --- | --- |
| `q` | 搜索文本。匹配文件名；`search_filename_only` 为真时只匹配文件名。 |
| `per_page` | 每页条数，默认 10，最大 100。 |
| `page` | 页码，默认 1。 |
| `search_repo` | 资料库 id，或 seahub 的范围关键字之一（`all`、`mine`、`shared`、`group`、`public`，不区分大小写）——任一关键字都会搜索调用者可见的全部资料库；留空同理。 |
| `search_filename_only` | 跳过正文索引，只匹配文件名。 |
| `search_path` | 限定到资料库内的某个目录（路径以 `/` 开头）。要求 `search_repo` 指向单个资料库；换成范围关键字会返回 `400`，目录不存在返回 `404`。 |
| `obj_type` | `file` 或 `dir`（也接受 `folder`）；留空表示两者都返回。 |
| `search_ftypes` | seahub 类别：`all`、`text`、`image`、`video`、`audio`、`document`、`pdf` 或 `custom`。 |
| `ftype` | 逗号分隔的扩展名，供直接传类型过滤的客户端使用。 |
| `input_fexts` | `search_ftypes=custom` 时使用的逗号分隔扩展名；非空时优先于类别。 |
| `time_from`、`time_to` | 修改时间范围，Unix 秒，包含边界。 |
| `size_from`、`size_to` | 大小范围，字节，包含边界。 |
| `with_permission` | 在每个结果里附带调用者的 `permission`（`rw`/`r`）。 |
| `sort` | `relevance`（默认）或 `modified`（最近修改优先）；在分页前对整个命中集排序。 |

空 `q` 仍然是一次完整的搜索校验与计量：先检查过滤值、资料库范围与 `search_path`（非法值返回 `400`，资料库或目录不存在按上面的规则返回 `404`），并计入每用户搜索限流。随后返回空的 `200` 结果（`total` 为 0）；只有非空 `q` 才会真正查询索引。

**响应 `200`**

```json
{
  "results": [
    {
      "repo_id": "…",
      "repo_name": "Docs",
      "name": "notes.txt",
      "oid": "…",
      "last_modified": 1760000000,
      "mtime": 1760000000,
      "fullpath": "/notes.txt",
      "size": 1204,
      "is_dir": false,
      "dir_url": "/libraries/<repo_id>/files/",
      "content_highlight": "",
      "name_highlight": "<mark>notes</mark>.txt",
      "match_type": "filename",
      "repo_type": "mine",
      "thumbnail_url": "",
      "open_url": "/libraries/<repo_id>/files/notes.txt",
      "breadcrumbs": [
        { "name": "Docs", "url": "/libraries/<repo_id>/files/" }
      ],
      "repo_owner_email": "owner@example.com",
      "repo_owner_name": "Owner",
      "repo_owner_contact_email": "owner@example.com"
    }
  ],
  "total": 1,
  "has_more": false,
  "total_capped": false,
  "facets": {
    "libraries": [
      { "repo_id": "…", "name": "Docs", "count": 1 }
    ],
    "file_types": [
      { "kind": "text", "count": 1 },
      { "kind": "document", "count": 0 },
      { "kind": "image", "count": 0 },
      { "kind": "video", "count": 0 },
      { "kind": "audio", "count": 0 },
      { "kind": "pdf", "count": 0 }
    ]
  }
}
```

同时输出 `last_modified` 与 `mtime`，因为桌面端读前者、iOS 读后者。需要 `search.read`，并按用户每分钟限流（`auth.search_max_per_minute`）。

`repo_type` 为 `mine`、`shared` 或 `public`；`thumbnail_url` 对静态图片给出缩略图接口地址，其他情况为空；owner 字段用于展示资料库的共享者。`with_permission=true` 时每个结果还带 `permission`。

`name_highlight` 是命中词用 `<mark>` 包起来的文件名，没有命中词时为空；`match_type` 为 `filename`、`content`、`tag` 或 `approximate`。`approximate` 表示精确查询未命中，结果通过 OCR 容错匹配（bigram 重叠或一次编辑距离）召回。达到共用的 200 条预算时 `total_capped` 为真，此时 `total` 只是下界。

`open_url` 直接打开文件本身（目录则为该目录）。`breadcrumbs` 从资料库根走到结果所在父目录，每一段都带自己的 URL。`facets.libraries` 与 `facets.file_types` 是给筛选栏用的计数：前者按命中顺序给出资料库计数（相关度排序时命中最优的资料库在前），后者固定为六个类别（`text`、`document`、`image`、`video`、`audio`、`pdf`）。两个 facet 都在分页前对整个命中集统计。

**Seafile** —— 路由与外层结构相同，上面的过滤参数都会生效。群组共享尚未实现，因此 `search_repo=group` 返回空结果；没有目录级权限，结果里的权限就是资料库权限。结果总数仍受共用的 200 条预算限制。

## 按名称搜索资料库中的文件 {#get-api-v2-1-search-file}

`GET /api/v2.1/search-file/?repo_id=<id>&q=<text>`

单个资料库内的文件名搜索，形状是移动端解析的。

**响应 `200`**

```json
{ "data": [{ "path": "/notes.txt", "size": 1204, "mtime": "2026-10-24T09:00:00+00:00", "type": "file" }] }
```

目录在前、文件在后，各自按修改时间倒序。`type` 是 `file` 或 `folder`。需要 `search.read`，且资料库必须在凭据范围内。

路径同时注册了带尾斜杠与不带尾斜杠两种形式，因为 iOS 发前者、Android 发后者。

**Seafile** —— 路由与形状相同，但 Nanofile 把结果限制在共用的 200 条预算内；上游遍历整棵树。

## 搜索建议 {#get-api-search-suggest}

`GET /api/search/suggest/?q=<text>&repo_id=<id>&limit=<n>`

Web UI 搜索框的文件名建议。这是 Nanofile 自有接口：只读文件名字段，不读正文，适合在输入防抖后调用。

**响应 `200`**

```json
{
  "suggestions": [
    {
      "text": "notes.txt",
      "kind": "file",
      "repo_id": "…",
      "repo_name": "Docs",
      "fullpath": "/notes.txt"
    }
  ]
}
```

`kind` 为 `file` 或 `folder`。可选的 `repo_id` 把建议限定到一个资料库，校验方式与普通搜索一致（资料库不存在 `404`，无权限 `403`）。需要 `search.read`，并与其他搜索调用共用按用户限流。

## 更新文件的索引文本 {#post-api2-index-file-text}

`POST /api/index-file-text/`

直接设置某个文件的全文索引内容，跳过提取。供转换服务使用。

**请求体**（JSON）—— `{"repo_id": "…", "path": "/a.pdf", "text": "…"}`。

**响应 `200`** —— `{"status": "ok"}`。仅资料库所有者或管理员；需要 `search.write`，且全文索引开启。

**Nanofile** —— 此接口位于 `/api/` 下，不属于 Seafile 的 API。

## 读取文件的索引文本 {#get-api2-repos-repo-id-file-index-text}

`GET /api/repos/{repo_id}/file/index-text/?p=<path>`

**响应 `200`**

```json
{ "content": "…" }
```

```json
{ "content": null }
```

文件未索引时 `content` 为 `null`。需要 `file.read`，且全文索引开启。

**Nanofile** —— 此接口位于 `/api/` 下，不属于 Seafile 的 API。

## 重建单个文件的索引 {#post-api2-repos-repo-id-file-reindex}

`POST /api/repos/{repo_id}/file/reindex/`

同步重建一个文件的索引。

**请求体**（JSON）—— `{"p": "/notes.txt"}`。

**响应 `200`** —— `{"status": "ok", "indexed": true}`。需要该资料库的写权限与 `search.reindex`，不要求资料库所有者或管理员。

**Nanofile** —— 此接口位于 `/api/` 下，不属于 Seafile 的 API。

## 重建资料库索引 {#post-api2-reindex}

`POST /api/reindex/`

启动后台全文重建。

**请求体**（JSON）—— `{"repo_id": "…"}`。

**响应 `200`** —— `{"status": "ok", "task_id": "…"}`。仅所有者或管理员；需要 `search.reindex`。同一资料库同时只有一个重建任务：前一个仍在排队或运行时再次提交返回 `409`。请求按用户每小时限流（`auth.reindex_max_per_hour`），超限返回 `429`。重建会重新读取资料库中的每个文件，因此通过 `POST /api/index-file-text/` 注入的文本会被提取结果替换；只想刷新单个文件时改用单文件重建接口，以保留注入文本。

**Nanofile** —— 此接口位于 `/api/` 下，不属于 Seafile 的 API。

## 重建进度 {#get-api2-reindex-progress}

`GET /api/reindex-progress/?task_id=<id>`

**响应 `200`**

```json
{
  "state": "failed",
  "repo_id": "…",
  "done_count": 0,
  "total": 10,
  "indexed": 0,
  "skipped": 0,
  "error": "reindex interrupted by a server restart",
  "finished_at": 1760000000,
  "creator_id": 7
}
```

```json
{
  "state": "running",
  "repo_id": "…",
  "done_count": 4,
  "total": 10,
  "indexed": 0,
  "skipped": 0,
  "error": null,
  "finished_at": null,
  "creator_id": 7
}
```

`state` 为 `running`、`completed` 或 `failed`。`indexed` 与 `skipped` 在任务完成时才填入；运行中或失败后两者都是 `0`。`error` 只在任务失败时非空，`finished_at` 在任务结束前为 `null`，因此 `running` 时两者都是 `null`；任务结束后 `finished_at` 是 Unix 时间戳。只有任务创建者或管理员能读；其他人返回 `404`。需要 `search.reindex`。

**Nanofile** —— 此接口位于 `/api/` 下，不属于 Seafile 的 API。

**Seafile** —— 元数据配置、标签、标签文件、文件标签、记录与 related-users 都是官方记录的上游路由。元数据的视图、列、标签链接、标签合并、Seafile 的 OCR 接口与人脸识别接口没有实现。Nanofile 可选的 `[ocr]` 服务于自己的全文索引，不是这套 API。搜索接口与参考一致；索引控制是 Nanofile 自己 `/api/` 下的路由。
