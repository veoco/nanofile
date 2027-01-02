# 历史、版本与回收站

## 一次提交的变更 {#get-api2-repo-history-changes-repo-id}

`GET /api2/repo_history_changes/{repo_id}/?commit_id=<id>`

返回某次提交引入的文件变更，按 seahub 资料库历史视图的分组排列。

**响应 `200`**

```json
{
  "new_files": [{ "path": "/notes.txt", "size": 1204 }],
  "deleted_files": [],
  "modified_files": [],
  "renamed_files": [],
  "new_dirs": [],
  "deleted_dirs": []
}
```

这里只比较文件，因此 `renamed_files`、`new_dirs` 与 `deleted_dirs` 永远是空数组：重命名表现为一次删除加一次新增，目录变更完全不报告。需要 `history.read`。

**Seafile** —— 这是 seahub 的内部历史接口（`ajax/repo/...`），不是官方参考的 `GET /api/v2.1/repos/{repo_id}/history/`，后者 Nanofile 没有实现。

## 文件历史 {#get-api-v2-1-repos-repo-id-file-history}

`GET /api/v2.1/repos/{repo_id}/file/history/?p=<path>&limit=<n>`

一个文件的版本，最新在前。`limit` 默认 25，上限 100；响应永远只有一页。

**响应 `200`**

```json
{
  "data": [
    {
      "commit_id": "…",
      "path": "/notes.txt",
      "size": 1204,
      "mtime": 1760000000,
      "last_modified_by": "user@example.com",
      "rev_file_id": "…",
      "rev_file_name": "notes.txt",
      "rev_desc": "Edited notes.txt",
      "file_name": "notes.txt",
      "file_size": 1204,
      "file_mtime": 1760000000,
      "file_type": "file"
    }
  ],
  "page": 1,
  "page_next": false
}
```

没有改变文件内容的提交会被跳过。需要 `history.read`。

## 下载某个版本 {#get-api2-repos-repo-id-file-revision}

`GET /api2/repos/{repo_id}/file/revision/?p=<path>&commit_id=<id>`

以 `Content-Disposition: attachment` 流式返回该提交中的文件字节。支持 `Range`、`Content-Length`、`If-None-Match`（验证器匹配时在判断 `Range` 之前返回 `304`）与 `If-Range`（只有匹配的强 `ETag` 才保留区间；弱校验值或日期返回完整的 `200` 正文）。需要 `history.read`。

| 查询参数 | 必填 | 含义 |
| --- | --- | --- |
| `p` | 是 | 文件路径。 |
| `commit_id` | 是 | 要读取的版本所在提交。 |

**响应头**

| 响应头 | 含义 |
| --- | --- |
| `Content-Disposition` | `attachment`；版本内容始终以下载方式返回。 |
| `Content-Length` | 恢复出的版本大小。 |
| `ETag` | 版本字节的强校验值。 |

要恢复这个版本，向 [`POST /api2/repos/{repo_id}/file/`](/zh/reference/api/files#post-api2-repos-repo-id-file) 发送 `operation=revert&commit_id=<id>`。

## 列出文件回收站 {#get-api-v2-1-repos-repo-id-trash}

`GET /api/v2.1/repos/{repo_id}/trash/?cursor=<ts>&limit=<n>`

按游标分页列出已删除条目，最新在前。`limit` 默认 50，上限 100。

**响应 `200`**

```json
{
  "items": [
    {
      "parent_dir": "/",
      "obj_name": "old.txt",
      "deleted_time": "2026-10-24T09:00:00+00:00",
      "deleted_time_ts": 1760000000,
      "commit_id": "…",
      "is_dir": false,
      "size": 1204,
      "obj_id": "…",
      "repo_id": "…",
      "repo_name": ""
    }
  ],
  "has_more": false
}
```

下一页把最后一项的 `deleted_time_ts` 作为 `cursor`。需要 `trash.read`。

## 清空文件回收站 {#delete-api-v2-1-repos-repo-id-trash}

`DELETE /api/v2.1/repos/{repo_id}/trash/`

清空资料库回收站。可选 JSON 请求体 `{"keep_days": <n>}` 保留最近 `n` 天删除的条目。

**响应 `200`** —— `{"success": true}`。需要 `trash.write`。

## 恢复已删除条目 {#post-api-v2-1-repos-repo-id-trash-revert-dirents}

`POST /api/v2.1/repos/{repo_id}/trash/revert-dirents/`

旧版恢复接口。请求体是 URL 编码表单，带 `commit_id` 与可选的冒号分隔 `file_names`，每项是完整路径；列表为空时不恢复任何条目（返回 `{"success": [], "failed": []}`）。

**请求体**（表单）—— `{"commit_id": "…", "file_names": "/old.txt:/photos"}`。

**响应 `200`**

```json
{ "success": [{ "path": "/old.txt", "is_dir": false }], "failed": [] }
```

需要 `trash.write`。Seafile 发送重复的 `path` 字段；Nanofile 读取一个冒号分隔的 `file_names` 字段。

## 列出文件回收站（分页） {#get-api-v2-1-repos-repo-id-trash2}

`GET /api/v2.1/repos/{repo_id}/trash2/?page=<n>&per_page=<n>`

网页界面使用的分页形状。`page` 默认 1，`per_page` 默认 50（上限 100）。

**响应 `200`**

```json
{ "items": [], "total_count": 0, "can_search": true }
```

条目字段与游标列表相同。需要 `trash.read`。

## 搜索回收站 {#get-api-v2-1-repos-repo-id-trash2-search}

`GET /api/v2.1/repos/{repo_id}/trash2/search/?q=<text>&page=&per_page=&op_users=&time_from=&time_to=&suffixes=`

过滤已删除条目。`q` 匹配被删除条目的名称；`op_users` 是逗号分隔的删除者列表；`time_from`/`time_to` 是 Unix 秒；`suffixes` 按扩展名过滤。

**响应 `200`** —— 同样的 `{items, total_count, can_search}` 结构。

```json
{
  "items": [
    {
      "parent_dir": "/",
      "obj_name": "old.txt",
      "deleted_time": "2026-10-24T09:00:00+00:00",
      "deleted_time_ts": 1760000000,
      "commit_id": "…",
      "is_dir": false,
      "size": 1204,
      "obj_id": "…",
      "repo_id": "…",
      "repo_name": ""
    }
  ],
  "total_count": 1,
  "can_search": true
}
```

需要 `trash.read`。

## 从回收站恢复 {#post-api-v2-1-repos-repo-id-trash2-revert}

`POST /api/v2.1/repos/{repo_id}/trash2/revert/`

恢复指定条目。请求体把提交 id 映射到完整路径：

**请求体**（JSON）

```json
{ "…": ["/old.txt", "/photos"] }
```

**响应 `200`** —— `{"success": [{"path": "/old.txt", "is_dir": false}], "failed": []}`。失败项带 `{"commit_id", "path", "error_msg"}`。需要 `trash.write`。

## 列出已删除资料库 {#get-api-v2-1-deleted-repos}

`GET /api/v2.1/deleted-repos/`

调用者回收站里的资料库。

**响应 `200`**

```json
[
  {
    "repo_id": "…",
    "repo_name": "Old library",
    "owner_email": "user@example.com",
    "owner_name": "User",
    "owner_contact_email": "user@example.com",
    "head_commit_id": "…",
    "size": 1204,
    "del_time": "2026-10-24T09:00:00+00:00",
    "org_id": -1,
    "encrypted": false
  }
]
```

需要 `library.read`。

## 恢复已删除资料库 {#post-api-v2-1-deleted-repos}

`POST /api/v2.1/deleted-repos/`

从回收站恢复资料库。请求体是 URL 编码表单（`repo_id=…`）或 JSON `{"repo_id": "…"}`。

**请求体**（表单）—— `{"repo_id": "…"}`。

**请求体**（JSON）—— `{"repo_id": "…"}`。

**响应 `200`** —— `{"success": true}`。需要 `library.delete`。

## 清空资料库回收站 {#delete-api-v2-1-deleted-repos}

`DELETE /api/v2.1/deleted-repos/`

永久删除调用者回收站里的所有资料库并回收其块。

**响应 `200`** —— `{"success": true}`。需要 `library.delete`。

## 清除一个已删除资料库 {#delete-api-v2-1-deleted-repos-repo-id}

`DELETE /api/v2.1/deleted-repos/{repo_id}/`

永久删除回收站里的一个资料库。

**响应 `200`** —— `{"success": true}`。需要 `library.delete`。

**Seafile** —— 官方参考用 seahub 的 path/`scan_stat` 形状记录 `GET /api/v2.1/repos/{repo_id}/trash/`。Nanofile 的版本按游标分页，返回的条目集不同（没有 `scan_stat`，但有 `deleted_time_ts`、`repo_id`、`repo_name`）。分页的 `/trash2/` 是 seahub 有、参考没写的接口。资料库级历史（`/api/v2.1/repos/{repo_id}/history/`）与快照相关接口没有实现。
