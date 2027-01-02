# 目录

## 列出目录内容 {#get-api2-repos-repo-id-dir}

`GET /api2/repos/{repo_id}/dir/?p=<path>&t=<f|d>&recursive=<0|1>`

列出一个目录。路径是绝对路径，`/` 是根。

| 查询参数 | 含义 |
| --- | --- |
| `p` | 目录路径，默认 `/`。 |
| `t` | `f` 只看文件，`d` 只看目录。其他值返回 `400`。 |
| `recursive` | `1` 按层遍历整棵子树（广度优先）；`_Internal` 被隐藏。结果超过 `server.max_propfind_entries` 条（默认 100,000；`0` 表示不设上限）时返回 `400`，不会返回截断列表。 |
| `reloaddir` | 本接口忽略；写操作在同一路由上。 |

**响应 `200`** —— 目录项的裸 JSON 数组：

```json
[
  { "id": "…", "type": "dir", "name": "photos", "size": 0, "mtime": 1760000000, "permission": "rw", "modifier_email": "" },
  { "id": "…", "type": "file", "name": "notes.txt", "size": 1204, "mtime": 1760000000, "permission": "rw", "modifier_email": "user@example.com" }
]
```

目录在前、文件在后，各自按小写名称排序——这是 seahub 的展示顺序，不是对象存储顺序。递归列表按层展开（广度优先），条目额外带 `parent_dir`；普通列表与递归列表的文件条目都带 `modifier_name` 与 `modifier_contact_email`。

被锁定的文件额外带 `is_locked: true`、`locked_by_me`（调用者是否持锁）、`lock_owner`、`lock_owner_name` 与 `lock_time`（unix 时间戳）。未锁定条目省略这五个键，官方客户端把「没有」当成「未锁定」。正是这些字段让桌面客户端显示**解锁**而不是**加锁**。

**响应头**

| 响应头 | 含义 |
| --- | --- |
| `oid` | 所列出目录的 FS 对象 id（40 位十六进制）；尚无提交的资料库返回全零。 |
| `dir_perm` | 调用者对该目录的权限，`"rw"` 或 `"r"`。 |

需要读权限与 `file.read`。

**Seafile** —— 路由、顺序与响应头相同。`modifier_email` 出现在每个条目上，而 seahub 只对文件记录；官方客户端在目录条目上会忽略它。

## 创建或重命名目录 {#post-api2-repos-repo-id-dir}

`POST /api2/repos/{repo_id}/dir/`

创建目录；`operation=rename` 时重命名。请求体可以是 JSON、URL 编码表单或 multipart。

重命名目录会把该目录及其内容的按路径关联附属数据带到新路径。

**请求体**（JSON）—— `{"p": "/new/folder"}` 创建目录；重命名发送
`{"operation": "rename", "p": "/photos", "newname": "archive"}`。

**请求体**（表单）—— `{"p": "/new/folder"}`。

**请求体**（multipart/form-data）—— `{"p": "/new/folder"}`。

| 字段 | 必填 | 含义 |
| --- | --- | --- |
| `p` | 是 | 新目录的绝对路径（也可作为查询参数 `p`）。 |
| `operation` | 否 | `rename` 把 `p` 就地改名为 `newname`。 |
| `newname` | rename 时 | 新基名。 |

**响应 `201`** —— 创建返回指向新目录的 `Location` 头与 JSON 字符串 `"success"`。带 `reloaddir=true` 时改为返回父目录的列表（iOS 客户端期望的裸数组），带同样的 `oid`/`dir_perm` 头。重命名返回 `200` 与 `"success"`。

**响应头**

| 响应头 | 含义 |
| --- | --- |
| `Location` | 新目录的 URL。 |
| `oid` | 新目录的 FS 对象 id。 |
| `dir_perm` | 调用者对新目录的权限。 |

改名到同目录里已存在的名字返回 `409`，不做任何修改。

需要写权限与 `file.write`。

## 删除目录 {#delete-api2-repos-repo-id-dir}

`DELETE /api2/repos/{repo_id}/dir/?p=<path>`

删除目录及其全部内容，并记入资料库回收站。带 `reloaddir=true` 时返回父目录列表。

**响应 `200`** —— `{"success": true}`。

需要写权限与 `file.delete`。

## 列出目录内容（v2.1） {#get-api-v2-1-repos-repo-id-dir}

`GET /api/v2.1/repos/{repo_id}/dir/?p=<path>&t=<f|d>&recursive=<0|1>&with_thumbnail=<bool>`

移动端与网页界面使用的列表形状。

**响应 `200`**

```json
{
  "user_perm": "rw",
  "dir_id": "…",
  "dirent_list": [
    {
      "type": "dir",
      "id": "…",
      "name": "photos",
      "mtime": 1760000000,
      "permission": "rw",
      "parent_dir": "/",
      "starred": false
    },
    {
      "type": "file",
      "id": "…",
      "name": "notes.txt",
      "size": 1204,
      "mtime": 1760000000,
      "permission": "rw",
      "parent_dir": "/",
      "starred": true,
      "modifier_email": "user@example.com",
      "modifier_name": "User",
      "modifier_contact_email": "user@example.com"
    }
  ]
}
```

`user_perm` 等于每个条目的 `permission`（Nanofile 没有目录级分享）。带 `with_thumbnail=true` 时每个文件条目多一个 `encoded_thumbnail_src`，永远是空字符串；客户端把它当作「自己拼缩略图 URL」的信号。递归列表的形状与普通列表不同：条目不带 `starred`，`with_thumbnail` 对它也不生效。结果超过 `server.max_propfind_entries` 条（默认 100,000；`0` 表示不设上限）时返回 `400`，不会截断；整棵树是在内存中组装的。被锁定的文件与旧版列表一样带那五个锁字段。这里也设置 `oid`/`dir_perm` 头，无提交资料库的 `dir_id` 用全零哨兵。

**响应头**

| 响应头 | 含义 |
| --- | --- |
| `oid` | 所列出目录的 FS 对象 id；无提交资料库用全零哨兵。 |
| `dir_perm` | 调用者对该目录的权限，`"rw"` 或 `"r"`。 |

需要读权限与 `file.read`。

## 创建目录（v2.1） {#post-api-v2-1-repos-repo-id-dir}

`POST /api/v2.1/repos/{repo_id}/dir/`

**请求体**（JSON）—— `{"p": "/new/folder"}`。必须给 JSON 体，只把 `p` 放在查询参数不会被读取。

**响应 `200`** —— `{"success": true}`。需要写权限与 `file.write`。

## 删除目录（v2.1） {#delete-api-v2-1-repos-repo-id-dir}

`DELETE /api/v2.1/repos/{repo_id}/dir/?p=<path>`

与旧路径同一操作与响应，包括 `reloaddir=true`。

**响应 `200`** —— `{"success": true}`，或带 `reloaddir=true` 时的父目录列表。

需要 `file.delete`。

## 目录详情 {#get-api-v2-1-repos-repo-id-dir-detail}

`GET /api/v2.1/repos/{repo_id}/dir/detail/?path=<path>`

一个目录的元数据。参数是 `path` 而不是 `p`，不接受根目录。

**响应 `200`**

```json
{ "repo_id": "…", "path": "/photos", "name": "photos", "mtime": 1760000000, "permission": "rw" }
```

`mtime` 是 Unix 秒（数字）。需要 `file.read`。

**Seafile** —— 路由相同；seahub 的 `mtime` 是 ISO 8601 字符串。Android 模型把它声明为数字，而且从不调用该接口。

## 从目录创建资料库 {#get-api2-repos-repo-id-dir-sub-repo}

`GET /api2/repos/{repo_id}/dir/sub_repo/?p=<path>`

把一个目录提升为调用者拥有的新资料库，复制其树与块。由于是 `GET` 上的状态变更，浏览器会话必须带 `X-CSRFToken`；bearer 凭据不受影响。

**响应 `200`**

```json
{ "sub_repo_id": "…", "id": "…", "name": "photos", "desc": "", "size": 0, "encrypted": 0, "enc_version": 0, "owner": "user@example.com", "permission": "rw", "mtime": 1760000000 }
```

新资料库带一个提交。需要 `library.create` 与源资料库的写权限。

源资料库不能是加密资料库：块会被原样复制进新的明文资料库，因此加密源返回 `400`（`cannot create a sub-library from an encrypted library`）。

**Seafile** —— `dir/`、`dir/detail/`、`dir/shared_items/` 是官方记录的上游路由。`dir/shared_items/` 现在用于管理员共享库，见[分享](/zh/reference/api/sharing#get-api2-repos-repo-id-dir-shared-items)。目录重命名通过 `dir/` POST 的 `operation=rename`，移动通过 [`POST /api2/repos/{repo_id}/fileops/move/`](/zh/reference/api/files#post-api2-repos-repo-id-fileops-move)。
