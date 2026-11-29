// Hand-curated overrides for the generated OpenAPI operations.
//
// Most operations take their summary from the reference page's section
// heading. A section that documents two operations on the same route needs a
// distinct summary per operation, which the headings cannot provide; those live
// here. Keys are `method + path shape` (see `shapeKey` in `lib.mjs`): literal
// segments lowercased, path parameters written as `*`.
//
// `check.mjs` fails when a key stops matching a generated operation, so a
// removed endpoint cannot leave stale entries behind.

export const summaries = {
  'DELETE /api/v2.1/repos/batch-delete-item': {
    en: 'Batch delete files and folders (DELETE)',
    zh: '批量删除文件与目录（DELETE）',
  },
  'POST /api/v2.1/repos/batch-delete-item': {
    en: 'Batch delete files and folders (POST)',
    zh: '批量删除文件与目录（POST）',
  },
  'GET /api/transfers/blks/*/*/*': {
    en: 'Download one block (pre-move URL)',
    zh: '下载单个数据块（旧 URL）',
  },
};
