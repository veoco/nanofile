use std::sync::Arc;
use std::time::Instant;

use crate::domain::permission::RepoScope;
use crate::repository::Repositories;
use crate::service::permission::accessible_repo_ids;
use base::error::AppError;
use infra::common::EMPTY_SHA1;
use infra::serialization::S_IFDIR;

/// Cap the total result set so a huge repo can't force a full-tree walk (and unbounded memory) on
/// every search. Phase 1 (content) and Phase 2 (filename) share this budget.
const MAX_SEARCH_RESULTS: usize = 200;

/// A search slower than this logs at WARN. Diagnostic only: the hard timeout is enforced by the
/// indexer query path, and the walk is bounded by `MAX_SEARCH_RESULTS`.
const SLOW_SEARCH_WARN_MS: u128 = 300;

/// Largest page size the search endpoint accepts.
///
/// 100 matches the official clients: the iOS app requests `per_page=100` and the Android app 20,
/// and neither expects more than it asked for, so clamping cannot truncate a client-visible page.
pub const MAX_SEARCH_PER_PAGE: i32 = 100;

/// Largest page number the search endpoint accepts; only keeps the computed offset inside `i64`.
pub const MAX_SEARCH_PAGE: i32 = 10_000;

/// A single file search result entry.
#[derive(serde::Serialize, Clone)]
pub struct FileSearchResult {
    pub repo_id: String,
    pub repo_name: String,
    pub name: String,
    pub oid: String,
    pub last_modified: i64,
    /// iOS reads `mtime` (numeric), the desktop client reads `last_modified`; emit both so every
    /// client gets a valid timestamp.
    pub mtime: i64,
    pub fullpath: String,
    pub size: i64,
    pub is_dir: bool,
    /// URL pointing to the directory containing this file (or the directory itself).
    pub dir_url: String,
    /// HTML snippet with `<mark>` highlighting around the content match; empty for a filename-only
    /// match.
    pub content_highlight: String,
    /// The file name with the matching terms wrapped in `<mark>`, HTML-escaped; empty
    /// when no term matches (render the plain name instead).
    pub name_highlight: String,
    /// What produced the match: `filename`, `content` or `tag`.
    pub match_type: String,
    /// Category of the result's library: `mine`, `shared` or `public`.
    pub repo_type: String,
    /// Thumbnail endpoint URL for a still image; empty for other files and folders.
    pub thumbnail_url: String,
    /// The URL that opens the file itself, or the folder for a directory.
    pub open_url: String,
    /// Clickable folder path from the library root down to the parent directory.
    pub breadcrumbs: Vec<SearchBreadcrumb>,
    pub repo_owner_email: String,
    pub repo_owner_name: String,
    /// Address clients may use to contact the owner; the account email here.
    pub repo_owner_contact_email: String,
    /// The caller's permission on the library (`rw`/`r`), present only when the
    /// request asked for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    /// Relevance score from the index. Internal ordering only, never serialized.
    #[serde(skip)]
    pub score: f32,
    /// Which phase produced the hit: 0 tag, 1 index, 2 tree-walk fallback. Internal
    /// ordering only, never serialized.
    #[serde(skip)]
    pub source: u8,
    /// Resolved through an approximate fallback (OCR typo, CJK bigram overlap).
    /// Internal ordering only; the serialized `match_type` carries the same fact.
    #[serde(skip)]
    pub approximate: bool,
}

/// One clickable segment of a result's folder path.
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct SearchBreadcrumb {
    pub name: String,
    pub url: String,
}

/// One library bucket for the search filter rail.
#[derive(Debug, Clone, serde::Serialize)]
pub struct LibraryFacet {
    pub repo_id: String,
    pub name: String,
    pub count: i32,
}

/// One file-type bucket in the right-side filter rail.
#[derive(Debug, Clone, serde::Serialize)]
pub struct FileTypeFacet {
    pub kind: String,
    pub count: i32,
}

/// Counts the UI needs to populate the filter rail.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SearchFacets {
    pub libraries: Vec<LibraryFacet>,
    pub file_types: Vec<FileTypeFacet>,
}

impl SearchFacets {
    /// Count the full hit set before pagination. Library order follows the hit
    /// order; file types use the fixed order of the rail.
    fn from_hits(hits: &[FileSearchResult]) -> Self {
        use std::collections::HashMap;
        let mut libraries: Vec<LibraryFacet> = Vec::new();
        let mut library_index: HashMap<&str, usize> = HashMap::new();
        let mut kind_counts: HashMap<&'static str, i32> = HashMap::new();
        for hit in hits {
            let index = *library_index
                .entry(hit.repo_id.as_str())
                .or_insert_with(|| {
                    libraries.push(LibraryFacet {
                        repo_id: hit.repo_id.clone(),
                        name: hit.repo_name.clone(),
                        count: 0,
                    });
                    libraries.len() - 1
                });
            libraries[index].count += 1;
            if !hit.is_dir {
                *kind_counts
                    .entry(crate::service::fs::search_filters::file_kind(&hit.name))
                    .or_default() += 1;
            }
        }
        let file_types = ["text", "document", "image", "video", "audio", "pdf"]
            .into_iter()
            .map(|kind| FileTypeFacet {
                kind: kind.to_string(),
                count: kind_counts.get(kind).copied().unwrap_or(0),
            })
            .collect();
        Self {
            libraries,
            file_types,
        }
    }
}

/// What to search for, and whose access it is searched under.
///
/// One implementation serves both the JSON endpoints and the Web UI page: the two used to be
/// separate copies of the same pipeline (filename walk, content index, dedup, ordering), which
/// drifted in query count, access scoping and result caps.
pub struct SearchRequest<'a> {
    pub q: &'a str,
    pub user_id: i32,
    /// Result order across the whole hit set, before pagination.
    pub sort: SearchSort,
    /// A single library id, a seahub scope keyword (`all`/`mine`/`shared`/`group`/`public`), or
    /// `None` for every accessible library.
    pub search_repo: Option<&'a str>,
    /// Filename-only mode matches names only.
    pub filename_only: bool,
    /// The caller's library allow-list (a bound API key narrows it).
    pub repo_scope: &'a RepoScope,
    /// Repo-absolute directory to restrict results to.
    pub path_prefix: Option<&'a str>,
    /// Restrict to files or to directories.
    pub obj_type: Option<crate::indexer::FilterObjType>,
    /// Restrict file results to these lower-case extensions. `Some(empty)` matches
    /// no file.
    pub suffixes: Option<&'a [String]>,
    pub time_from: Option<i64>,
    pub time_to: Option<i64>,
    pub size_from: Option<u64>,
    pub size_to: Option<u64>,
    /// Attach the caller's library permission to every result.
    pub with_permission: bool,
}

/// The categories one search may see, plus the per-library labels the results
/// carry. Resolved before the index query so its allow-list and the result
/// enrichment cannot disagree.
struct ScopeContext {
    ids: Vec<String>,
    repo_types: std::collections::HashMap<String, &'static str>,
    permissions: std::collections::HashMap<String, String>,
}

/// Result order applied to the whole hit set, before pagination.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SearchSort {
    #[default]
    Relevance,
    Modified,
}

/// One page of results, plus the totals the endpoints report.
pub struct SearchPage {
    pub results: Vec<FileSearchResult>,
    pub total: i32,
    pub has_more: bool,
    /// The shared result budget was reached, so `total` is a lower bound.
    pub capped: bool,
    /// Library and file-type counts for the full hit set, before pagination.
    pub facets: SearchFacets,
}

/// One filename suggestion for the search box.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SearchSuggestion {
    /// Text to insert into the search box; the file or folder name.
    pub text: String,
    /// `file` or `folder`.
    pub kind: &'static str,
    pub repo_id: String,
    pub repo_name: String,
    pub fullpath: String,
}

pub struct SearchService {
    repos: Arc<Repositories>,
    indexer: Option<crate::indexer::TextIndexer>,
}

impl SearchService {
    pub fn new(repos: Arc<Repositories>, indexer: Option<crate::indexer::TextIndexer>) -> Self {
        Self { repos, indexer }
    }

    /// Search files across all accessible repos, returning one page of the collected hits.
    pub async fn search(
        &self,
        req: &SearchRequest<'_>,
        per_page: i32,
        page: i32,
    ) -> Result<SearchPage, AppError> {
        let hits = self.collect_hits(req).await?;

        // Clamp defensively here too: every caller must get bounded pagination, and the offset
        // below must not overflow.
        let per_page = per_page.clamp(1, MAX_SEARCH_PER_PAGE);
        let page = page.clamp(1, MAX_SEARCH_PAGE);
        let total = hits.len() as i32;
        let facets = SearchFacets::from_hits(&hits);
        // Both operands are clamped already, but compute in `i64` so a future change to the clamps
        // cannot silently overflow `i32` (a debug panic, a wrapped offset in release).
        let offset = (i64::from(page) - 1).saturating_mul(i64::from(per_page)) as usize;
        let page_end = offset.saturating_add(per_page as usize);

        let mut results = if offset < hits.len() {
            let end = page_end.min(hits.len());
            hits[offset..end].to_vec()
        } else {
            Vec::new()
        };
        if !req.filename_only {
            self.materialize_highlights(req.q, &mut results).await;
            for hit in &mut results {
                if hit.approximate {
                    hit.match_type = "approximate".to_string();
                } else if hit.source != 0 {
                    hit.match_type = if hit.is_dir || hit.content_highlight.is_empty() {
                        "filename".to_string()
                    } else {
                        "content".to_string()
                    };
                }
            }
        }
        let has_more = page_end < hits.len();
        let capped = hits.len() >= MAX_SEARCH_RESULTS;

        Ok(SearchPage {
            results,
            total,
            has_more,
            capped,
            facets,
        })
    }

    /// Filename suggestions for the search box's combobox.
    ///
    /// This is deliberately not a content search: it only reads the filename field,
    /// so a keystroke does not trigger a full-text query. It is scoped exactly like
    /// normal search (accessible libraries, bound-key scope, optional library).
    pub async fn suggest(
        &self,
        q: &str,
        user_id: i32,
        repo_id: Option<&str>,
        repo_scope: &RepoScope,
        limit: usize,
    ) -> Result<Vec<SearchSuggestion>, AppError> {
        let q = q.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let Some(indexer) = &self.indexer else {
            return Ok(Vec::new());
        };
        let mut ids: Vec<String> = accessible_repo_ids(&self.repos, user_id, repo_scope)
            .await?
            .into_iter()
            .collect();
        if let Some(repo_id) = repo_id {
            if !ids.iter().any(|id| id == repo_id) {
                return Ok(Vec::new());
            }
            ids.retain(|id| id == repo_id);
        }
        ids.sort();
        let limit = limit.clamp(1, 10);
        let candidates = indexer.suggest_filenames(q, &ids, limit).await?;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        let unique_repo_ids: Vec<String> = {
            let mut unique: Vec<String> = candidates
                .iter()
                .map(|candidate| candidate.repo_id.clone())
                .collect();
            unique.sort();
            unique.dedup();
            unique
        };
        let repos = self.repos.repo.find_by_ids(&unique_repo_ids).await?;
        let repo_names: std::collections::HashMap<&str, &str> = repos
            .iter()
            .map(|repo| (repo.id.as_str(), repo.name.as_str()))
            .collect();

        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            if !seen.insert((candidate.repo_id.clone(), candidate.fullpath.clone())) {
                continue;
            }
            let Some(repo_name) = repo_names.get(candidate.repo_id.as_str()) else {
                continue;
            };
            out.push(SearchSuggestion {
                text: candidate.filename,
                kind: if candidate.is_dir { "folder" } else { "file" },
                repo_id: candidate.repo_id,
                repo_name: (*repo_name).to_string(),
                fullpath: candidate.fullpath,
            });
            if out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    /// Materialize content snippets for the hits a caller is about to return.
    ///
    /// Hits must already be resolved against the FS tree: this only reads stored
    /// content, so a path that no longer resolves was dropped before this point.
    /// Directory hits and hits without indexed content keep an empty snippet.
    pub async fn materialize_highlights(&self, q: &str, hits: &mut [FileSearchResult]) {
        let Some(indexer) = &self.indexer else {
            return;
        };
        let pairs: Vec<(String, String)> = hits
            .iter()
            .filter(|hit| !hit.is_dir)
            .map(|hit| (hit.repo_id.clone(), hit.fullpath.clone()))
            .collect();
        if pairs.is_empty() {
            return;
        }
        match indexer.content_highlights(q, &pairs).await {
            Ok(highlights) => {
                let mut highlights = highlights.into_iter();
                for hit in hits.iter_mut().filter(|hit| !hit.is_dir) {
                    hit.content_highlight = highlights.next().unwrap_or_default();
                }
            }
            Err(e) => tracing::warn!("search highlight failed: {e}"),
        }
    }

    /// Whether the library exists, independent of the caller's permission.
    ///
    /// `/api/v2.1/search-file/` answers 404 for a missing library before the
    /// permission check turns it into 403, matching the reference server.
    pub async fn repo_exists(&self, repo_id: &str) -> Result<bool, AppError> {
        Ok(self.repos.repo.find_by_id(repo_id).await?.is_some())
    }

    /// Display name of a library, if it exists.
    pub async fn repo_name(&self, repo_id: &str) -> Result<Option<String>, AppError> {
        Ok(self
            .repos
            .repo
            .find_by_id(repo_id)
            .await?
            .map(|repo| repo.name))
    }

    /// Whether `path` is an existing directory in the library's HEAD.
    pub async fn dir_exists(&self, repo_id: &str, path: &str) -> Result<bool, AppError> {
        let head = crate::fs::core::repo_head(&self.repos, repo_id).await?;
        if head.head_commit_id.is_none() || head.root_id == EMPTY_SHA1 {
            return Ok(path == "/");
        }
        Ok(
            crate::fs::core::resolve_dir_fs_id(&self.repos, repo_id, &head.root_id, path)
                .await
                .is_ok(),
        )
    }

    /// Collect every hit the caller may see, up to the shared result budget.
    ///
    /// Callers that paginate themselves (the Web UI page, `/api/v2.1/search-file/`) use this
    /// directly instead of requesting one enormous page from [`SearchService::search`].
    pub async fn collect_hits(
        &self,
        req: &SearchRequest<'_>,
    ) -> Result<Vec<FileSearchResult>, AppError> {
        let q = req.q.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let started = Instant::now();
        let query_len = q.len();

        let scope = self
            .resolve_scope(req.user_id, req.search_repo, req.repo_scope)
            .await?;
        let repo_ids = scope.ids.clone();
        let filters = crate::indexer::QueryFilters {
            path_prefix: req
                .path_prefix
                .map(|prefix| prefix.trim_end_matches('/').to_string())
                .filter(|prefix| !prefix.is_empty()),
            obj_type: req.obj_type,
            suffixes: req.suffixes.map(|suffixes| suffixes.to_vec()),
            time_from: req.time_from,
            time_to: req.time_to,
            size_from: req.size_from,
            size_to: req.size_to,
        };
        // `repo_ids` is the caller's access-control allow-list: an empty list must never be handed
        // to the indexer as "no filter" (that leaked every repo's filenames and content snippets).
        // The indexer also fails closed on an empty list; this early return keeps it explicit here.
        let has_accessible_repos = !repo_ids.is_empty();
        let repo_count = repo_ids.len();
        let scope_ms = started.elapsed().as_millis();

        let mut seen = std::collections::HashSet::new();
        let mut all_results: Vec<FileSearchResult> = Vec::new();

        // Phase 0: tag names and the people-tag aliases. This runs before full
        // text so an exact tag hit is not pushed out by content matches.
        let tag_started = Instant::now();
        if has_accessible_repos && !req.filename_only && all_results.len() < MAX_SEARCH_RESULTS {
            let alias_keys = tag_keys_for_query(q);
            let q_lower = q.to_lowercase();
            for found_repo_id in &repo_ids {
                if all_results.len() >= MAX_SEARCH_RESULTS {
                    break;
                }
                let tags = match self.repos.repo_tag.find_by_repo_id(found_repo_id).await {
                    Ok(tags) => tags,
                    Err(_) => continue,
                };
                let matching: Vec<_> = tags
                    .into_iter()
                    .filter(|tag| {
                        tag.name.to_lowercase() == q_lower
                            || tag
                                .label_key
                                .as_deref()
                                .is_some_and(|key| alias_keys.contains(&key))
                    })
                    .collect();
                if matching.is_empty() {
                    continue;
                }
                let head = match crate::fs::core::repo_head(&self.repos, found_repo_id).await {
                    Ok(head) if head.head_commit_id.is_some() && head.root_id != EMPTY_SHA1 => head,
                    _ => continue,
                };
                for tag in matching {
                    if all_results.len() >= MAX_SEARCH_RESULTS {
                        break;
                    }
                    let links = match self
                        .repos
                        .file_tag
                        .find_by_repo_and_tag_id(found_repo_id, tag.id, None, None)
                        .await
                    {
                        Ok(links) => links,
                        Err(_) => continue,
                    };
                    let remaining = MAX_SEARCH_RESULTS - all_results.len();
                    let paths: Vec<String> = links
                        .into_iter()
                        .take(remaining)
                        .map(|link| link.file_path)
                        .filter(|path| seen.insert((found_repo_id.clone(), path.clone())))
                        .collect();
                    if paths.is_empty() {
                        continue;
                    }
                    let highlights = vec![String::new(); paths.len()];
                    let metas = self
                        .resolve_file_metadata_batch(
                            found_repo_id,
                            &head.repo.name,
                            &head.root_id,
                            &paths,
                            &highlights,
                        )
                        .await;
                    all_results.extend(
                        metas
                            .into_iter()
                            .flatten()
                            .map(|mut hit| {
                                hit.source = 0;
                                hit.score = 0.0;
                                hit
                            })
                            .filter(|hit| hit_matches_filters(hit, &filters)),
                    );
                }
            }
        }
        let tag_ms = tag_started.elapsed().as_millis();

        // Phase 1: full-text (content) search via Tantivy, in full-text mode only. Filename-only
        // mode skips it because the FS tree walk below is the authoritative filename matcher and
        // covers binary files the index never sees.
        let index_started = Instant::now();
        let mut index_hits = 0usize;
        let index_budget = MAX_SEARCH_RESULTS.saturating_sub(all_results.len());
        if has_accessible_repos
            && index_budget > 0
            && let Some(indexer) = &self.indexer
        {
            match indexer
                .search_candidates_with_filters(
                    q,
                    &repo_ids,
                    index_budget,
                    0,
                    req.filename_only,
                    &filters,
                )
                .await
            {
                Ok((candidates, _total)) => {
                    index_hits = candidates.len();
                    self.add_index_candidates(candidates, &mut seen, &mut all_results, 1, &filters)
                        .await;
                }
                Err(e) => {
                    tracing::warn!("Tantivy search failed: {e}");
                }
            }
        }
        let index_ms = index_started.elapsed().as_millis();

        // Exact matching found nothing. Try the curated OCR confusion table first:
        // it is a precise phrase match on a corrected spelling and works for short
        // queries where bigram overlap has too little signal.
        if all_results.is_empty()
            && has_accessible_repos
            && let Some(indexer) = &self.indexer
        {
            match indexer
                .search_ocr_variants(
                    q,
                    &repo_ids,
                    MAX_SEARCH_RESULTS,
                    req.filename_only,
                    &filters,
                )
                .await
            {
                Ok(candidates) if !candidates.is_empty() => {
                    self.add_index_candidates(candidates, &mut seen, &mut all_results, 1, &filters)
                        .await;
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("OCR variant search failed: {e}"),
            }
        }

        // Exact matching found nothing. CJK OCR errors are usually a character
        // substitution, which breaks both adjacent bigrams but leaves the rest:
        // recall through the bigram overlap before the ASCII typo fallback.
        if all_results.is_empty()
            && has_accessible_repos
            && let Some(indexer) = &self.indexer
        {
            match indexer
                .search_approximate(
                    q,
                    &repo_ids,
                    MAX_SEARCH_RESULTS,
                    req.filename_only,
                    &filters,
                )
                .await
            {
                Ok(candidates) if !candidates.is_empty() => {
                    self.add_index_candidates(candidates, &mut seen, &mut all_results, 1, &filters)
                        .await;
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("approximate search failed: {e}"),
            }
        }

        // Exact and prefix matching found nothing: try one edit on a single
        // ASCII word (a typo), before the tree walk. Filename-only queries still
        // get fuzzy filename terms; content is only searched in full mode.
        if all_results.is_empty()
            && has_accessible_repos
            && let Some(indexer) = &self.indexer
            && let Some(fuzzy) = fuzzy_keyword(q)
            && let Ok(candidates) = indexer
                .search_fuzzy(&fuzzy, &repo_ids, MAX_SEARCH_RESULTS, req.filename_only)
                .await
        {
            self.add_index_candidates(candidates, &mut seen, &mut all_results, 1, &filters)
                .await;
        }
        let after_index = all_results.len();

        // Phase 2: the tree walk is the safety net, not the primary filename
        // matcher. It runs when the index is unavailable/empty/still warming, or
        // when the index returned fewer results than the shared budget — the
        // window where an upload's pending name or a not-yet-backfilled legacy
        // file would otherwise be missed. Bounded by time so a zero-match query
        // over a huge library cannot walk forever.
        let needs_walk = self.indexer.is_none() || all_results.len() < MAX_SEARCH_RESULTS;
        let walk_deadline = Instant::now() + std::time::Duration::from_millis(300);
        let (repos_map, commits_map) = if needs_walk {
            let repos_map: std::collections::HashMap<String, _> = self
                .repos
                .repo
                .find_by_ids(&repo_ids)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|r| (r.id.clone(), r))
                .collect();
            let head_commit_ids: Vec<String> = repos_map
                .values()
                .filter_map(|r| r.head_commit_id.clone())
                .collect();
            let commits_map: std::collections::HashMap<String, _> = self
                .repos
                .commit
                .find_by_commit_ids(&head_commit_ids)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|c| (c.commit_id.clone(), c))
                .collect();
            (repos_map, commits_map)
        } else {
            (Default::default(), Default::default())
        };

        // Phase 2 only tops up the budget left over from Phase 1; once the cap is reached the walk
        // stops, so a huge repo cannot force a full traversal on every search.
        let walk_started = Instant::now();
        let phase2_budget = MAX_SEARCH_RESULTS.saturating_sub(all_results.len());
        if needs_walk && phase2_budget > 0 {
            for repo_id in &repo_ids {
                if Instant::now() >= walk_deadline {
                    tracing::debug!("filename walk stopped at its time budget");
                    break;
                }
                let Some(repo_record) = repos_map.get(repo_id) else {
                    continue;
                };
                let Some(head_commit_id) = &repo_record.head_commit_id else {
                    continue;
                };
                let Some(head) = commits_map.get(head_commit_id) else {
                    continue;
                };
                if head.root_id == EMPTY_SHA1 {
                    continue;
                }

                let remaining = walk_deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                if tokio::time::timeout(
                    remaining,
                    search_fs_tree(
                        &self.repos,
                        repo_id,
                        &repo_record.name,
                        &head.root_id,
                        "",
                        q,
                        &mut all_results,
                        &mut seen,
                        phase2_budget,
                        &filters,
                    ),
                )
                .await
                .is_err()
                {
                    tracing::debug!("filename walk for {repo_id} stopped at its time budget");
                    break;
                }
            }
        }

        all_results.sort_by(|a, b| {
            a.source
                .cmp(&b.source)
                .then_with(|| b.score.total_cmp(&a.score))
                .then_with(|| b.is_dir.cmp(&a.is_dir))
                .then_with(|| a.name.cmp(&b.name))
        });
        for hit in &mut all_results {
            hit.name_highlight = crate::indexer::build_name_highlight(&hit.name, q);
            hit.match_type = if hit.approximate {
                "approximate".to_string()
            } else if hit.source == 0 {
                "tag".to_string()
            } else if hit.is_dir || hit.content_highlight.is_empty() {
                "filename".to_string()
            } else {
                "content".to_string()
            };
        }
        if req.sort == SearchSort::Modified {
            all_results.sort_by(|a, b| {
                b.mtime
                    .cmp(&a.mtime)
                    .then_with(|| a.is_dir.cmp(&b.is_dir))
                    .then_with(|| a.name.cmp(&b.name))
            });
        }
        self.enrich_results(&mut all_results, &scope, req.with_permission)
            .await;
        let elapsed_ms = started.elapsed().as_millis();
        let walk_ms = walk_started.elapsed().as_millis();
        let walk_hits = all_results.len().saturating_sub(after_index);
        if elapsed_ms >= SLOW_SEARCH_WARN_MS {
            tracing::warn!(
                elapsed_ms,
                query_len,
                repos = repo_count,
                scope_ms,
                tag_ms,
                index_ms,
                walk_ms,
                index_hits,
                walk_hits,
                results = all_results.len(),
                filename_only = req.filename_only,
                "search is slow"
            );
        } else {
            tracing::debug!(
                elapsed_ms,
                query_len,
                repos = repo_count,
                scope_ms,
                tag_ms,
                index_ms,
                walk_ms,
                index_hits,
                walk_hits,
                results = all_results.len(),
                filename_only = req.filename_only,
                "search"
            );
        }
        Ok(all_results)
    }

    /// Resolve scored index candidates into hit records, deduplicating against
    /// the hits already collected and applying the filters the query path cannot
    /// see (the fuzzy fallback).
    async fn add_index_candidates(
        &self,
        candidates: Vec<crate::indexer::IndexCandidate>,
        seen: &mut std::collections::HashSet<(String, String)>,
        all_results: &mut Vec<FileSearchResult>,
        source: u8,
        filters: &crate::indexer::QueryFilters,
    ) {
        let mut unique_hits: Vec<crate::indexer::IndexCandidate> = Vec::new();
        for hit in candidates {
            if seen.insert((hit.repo_id.clone(), hit.fullpath.clone())) {
                unique_hits.push(hit);
            }
        }
        let mut by_repo: std::collections::HashMap<String, Vec<usize>> =
            std::collections::HashMap::new();
        for (idx, hit) in unique_hits.iter().enumerate() {
            by_repo.entry(hit.repo_id.clone()).or_default().push(idx);
        }

        for (found_repo_id, indices) in by_repo {
            let head = match crate::fs::core::repo_head(&self.repos, &found_repo_id).await {
                Ok(head) if head.head_commit_id.is_some() && head.root_id != EMPTY_SHA1 => head,
                _ => continue,
            };
            let fullpaths: Vec<String> = indices
                .iter()
                .map(|&i| unique_hits[i].fullpath.clone())
                .collect();
            let highlights = vec![String::new(); fullpaths.len()];
            let metas = self
                .resolve_file_metadata_batch(
                    &found_repo_id,
                    &head.repo.name,
                    &head.root_id,
                    &fullpaths,
                    &highlights,
                )
                .await;
            for (index, meta) in indices.iter().zip(metas) {
                if let Some(mut hit) = meta {
                    hit.score = unique_hits[*index].score;
                    hit.source = source;
                    hit.approximate = unique_hits[*index].approximate;
                    if hit_matches_filters(&hit, filters) {
                        all_results.push(hit);
                    }
                }
            }
        }
    }

    /// Resolve the categories one search may see and the labels its results carry.
    async fn resolve_scope(
        &self,
        user_id: i32,
        search_repo: Option<&str>,
        repo_scope: &RepoScope,
    ) -> Result<ScopeContext, AppError> {
        use crate::domain::repo_visibility::RepoVisibility;
        use std::collections::{HashMap, HashSet};

        let owned = self.repos.repo.find_by_owner_id(user_id).await?;
        let members = self.repos.member.find_by_user_id(user_id).await?;
        let public = self
            .repos
            .repo
            .find_by_visibility(RepoVisibility::Public.as_str())
            .await?;

        let owned_ids: HashSet<String> = owned.iter().map(|repo| repo.id.clone()).collect();
        let member_permissions: HashMap<String, String> = members
            .iter()
            .map(|member| (member.repo_id.clone(), member.permission.clone()))
            .collect();
        let public_ids: HashSet<String> = public.iter().map(|repo| repo.id.clone()).collect();
        // Provisioning gives the owner a `repo_members` row too, so membership
        // alone is not "shared with me": subtract the libraries the caller owns.
        let shared_ids: HashSet<String> = member_permissions
            .keys()
            .filter(|repo_id| !owned_ids.contains(*repo_id))
            .cloned()
            .collect();
        let all_ids: HashSet<String> = owned_ids
            .iter()
            .chain(shared_ids.iter())
            .chain(public_ids.iter())
            .cloned()
            .collect();
        let mut ids = repo_scope.filter_read(all_ids);

        let filter = search_repo.map(str::trim).filter(|value| !value.is_empty());
        let keyword = filter
            .map(|value| value.to_ascii_lowercase())
            .filter(|value| {
                matches!(
                    value.as_str(),
                    "all" | "mine" | "shared" | "group" | "public"
                )
            });
        if let Some(keyword) = keyword {
            ids = match keyword.as_str() {
                "mine" => ids.intersection(&owned_ids).cloned().collect(),
                "shared" => ids.intersection(&shared_ids).cloned().collect(),
                "public" => ids.intersection(&public_ids).cloned().collect(),
                // No group shares exist yet; the scope is accepted and empty.
                "group" => HashSet::new(),
                _ => ids,
            };
        } else if let Some(repo_id) = filter {
            // A specific repo the caller cannot access leaves the list empty,
            // which means "no access" — never "no filter".
            ids.retain(|id| id == repo_id);
        }

        let mut repo_types: HashMap<String, &'static str> = HashMap::new();
        let mut permissions: HashMap<String, String> = HashMap::new();
        for repo_id in &ids {
            let owned_here = owned_ids.contains(repo_id);
            let public_here = public_ids.contains(repo_id);
            let member_permission = member_permissions.get(repo_id);
            let repo_type = if owned_here {
                "mine"
            } else if public_here {
                "public"
            } else {
                "shared"
            };
            let permission = if owned_here {
                "rw".to_string()
            } else if let Some(permission) = member_permission {
                permission.clone()
            } else {
                "r".to_string()
            };
            repo_types.insert(repo_id.clone(), repo_type);
            permissions.insert(repo_id.clone(), permission);
        }

        let mut ids: Vec<String> = ids.into_iter().collect();
        ids.sort();
        Ok(ScopeContext {
            ids,
            repo_types,
            permissions,
        })
    }

    /// Attach the library labels, owner contact and thumbnail URLs the Pro search
    /// response carries. Batched: one repo query and one user query per page.
    async fn enrich_results(
        &self,
        hits: &mut [FileSearchResult],
        scope: &ScopeContext,
        with_permission: bool,
    ) {
        if hits.is_empty() {
            return;
        }
        let mut repo_ids: Vec<String> = hits.iter().map(|hit| hit.repo_id.clone()).collect();
        repo_ids.sort();
        repo_ids.dedup();
        let repos = self
            .repos
            .repo
            .find_by_ids(&repo_ids)
            .await
            .unwrap_or_default();
        let mut owner_ids: Vec<i32> = repos.iter().map(|repo| repo.owner_id).collect();
        owner_ids.sort_unstable();
        owner_ids.dedup();
        let users = self
            .repos
            .user
            .find_by_ids(&owner_ids)
            .await
            .unwrap_or_default();
        let repo_map: std::collections::HashMap<&str, _> =
            repos.iter().map(|repo| (repo.id.as_str(), repo)).collect();
        let user_map: std::collections::HashMap<i32, _> =
            users.iter().map(|user| (user.id, user)).collect();

        for hit in hits {
            hit.repo_type = scope
                .repo_types
                .get(&hit.repo_id)
                .copied()
                .unwrap_or_default()
                .to_string();
            if with_permission {
                hit.permission = scope.permissions.get(&hit.repo_id).cloned();
            }
            if let Some(repo) = repo_map.get(hit.repo_id.as_str())
                && let Some(owner) = user_map.get(&repo.owner_id)
            {
                hit.repo_owner_email = owner.email.clone();
                hit.repo_owner_contact_email = owner.email.clone();
                hit.repo_owner_name = owner
                    .display_name
                    .clone()
                    .or_else(|| owner.name.clone())
                    .unwrap_or_else(|| owner.email.clone());
            }
            if !hit.is_dir {
                let suffix = hit
                    .name
                    .rsplit_once('.')
                    .map(|(_, suffix)| suffix.to_ascii_lowercase())
                    .unwrap_or_default();
                if crate::thumbnail_util::is_thumbnail_image_ext(&suffix) {
                    hit.thumbnail_url = format!(
                        "/api2/repos/{}/thumbnail/?p={}&size={}",
                        hit.repo_id,
                        crate::service::urls::encode_repo_path(&hit.fullpath),
                        crate::thumbnail_util::THUMBNAIL_SIZE_LARGE
                    );
                }
            }
        }
    }

    /// Resolve file metadata for many fullpaths of a single repo in a shared batched walk, returning
    /// `None` for paths that no longer resolve. `repo_name`/`root_id` are resolved once per repo by
    /// the caller (see [`SearchService::collect_hits`]).
    async fn resolve_file_metadata_batch(
        &self,
        repo_id: &str,
        repo_name: &str,
        root_id: &str,
        fullpaths: &[String],
        highlights: &[String],
    ) -> Vec<Option<FileSearchResult>> {
        if root_id == EMPTY_SHA1 || fullpaths.is_empty() {
            return vec![None; fullpaths.len()];
        }

        let metas: Vec<(String, String)> = fullpaths
            .iter()
            .map(|fullpath| {
                let segments: Vec<&str> = fullpath
                    .trim_start_matches('/')
                    .split('/')
                    .filter(|s| !s.is_empty())
                    .collect();
                let name = segments.last().map(|s| s.to_string()).unwrap_or_default();
                let parent_path = if segments.len() <= 1 {
                    String::from("/")
                } else {
                    format!("/{}", segments[..segments.len() - 1].join("/"))
                };
                (name, parent_path)
            })
            .collect();

        // Resolve every parent path in one batched walk (a "/" parent resolves to root_id itself).
        let targets: Vec<(String, String)> = metas
            .iter()
            .map(|(_, parent_path)| (root_id.to_string(), parent_path.clone()))
            .collect();
        let Ok(resolved) =
            crate::fs::core::resolve_fs_ids_batch(&self.repos, repo_id, &targets).await
        else {
            return vec![None; fullpaths.len()];
        };

        let mut parent_ids: Vec<String> = resolved.iter().filter_map(|r| r.clone()).collect();
        parent_ids.sort();
        parent_ids.dedup();
        let Ok(dir_map) =
            crate::fs::core::read_fs_dir_data_batch(&self.repos, repo_id, &parent_ids).await
        else {
            return vec![None; fullpaths.len()];
        };

        let mut results = Vec::with_capacity(fullpaths.len());
        for (i, fullpath) in fullpaths.iter().enumerate() {
            let (name, _) = &metas[i];
            let Some(parent_fs_id) = &resolved[i] else {
                results.push(None);
                continue;
            };
            let Some(dir_data) = dir_map.get(parent_fs_id) else {
                results.push(None);
                continue;
            };
            let Some(entry) = dir_data.dirents.iter().find(|d| d.name.as_str() == name) else {
                results.push(None);
                continue;
            };

            let is_dir = entry.mode & S_IFDIR != 0;
            let encoded = |path: &str| crate::service::urls::encode_repo_path(path);
            let dir_url = if is_dir {
                format!("/libraries/{repo_id}/files/{}", encoded(fullpath))
            } else {
                let parent = infra::common::util::parent_path_from(fullpath);
                format!("/libraries/{repo_id}/files/{}", encoded(parent))
            };

            let (open_url, breadcrumbs) = result_links(repo_id, repo_name, fullpath);
            results.push(Some(FileSearchResult {
                repo_id: repo_id.to_string(),
                repo_name: repo_name.to_string(),
                name: entry.name.clone(),
                oid: entry.id.clone(),
                last_modified: entry.mtime,
                mtime: entry.mtime,
                fullpath: fullpath.clone(),
                size: entry.size,
                is_dir,
                dir_url,
                content_highlight: highlights.get(i).cloned().unwrap_or_default(),
                name_highlight: String::new(),
                match_type: String::new(),
                score: 0.0,
                source: 1,
                approximate: false,
                repo_type: String::new(),
                thumbnail_url: String::new(),
                open_url,
                breadcrumbs,
                repo_owner_email: String::new(),
                repo_owner_name: String::new(),
                repo_owner_contact_email: String::new(),
                permission: None,
            }));
        }
        results
    }
}

/// Direct URL for a result and the clickable folder path above it.
fn result_links(repo_id: &str, repo_name: &str, fullpath: &str) -> (String, Vec<SearchBreadcrumb>) {
    let encode = crate::service::urls::encode_repo_path;
    let open_url = format!("/libraries/{repo_id}/files/{}", encode(fullpath));
    let parent = infra::common::util::parent_path_from(fullpath);
    let mut breadcrumbs = vec![SearchBreadcrumb {
        name: repo_name.to_string(),
        url: format!("/libraries/{repo_id}/files/"),
    }];
    let mut cumulative = String::new();
    for segment in parent
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
    {
        cumulative.push('/');
        cumulative.push_str(segment);
        breadcrumbs.push(SearchBreadcrumb {
            name: segment.to_string(),
            url: format!("/libraries/{repo_id}/files/{}", encode(&cumulative)),
        });
    }
    (open_url, breadcrumbs)
}

/// One or more ASCII words, long enough that one edit is a typo rather than a
/// different word.
fn fuzzy_keyword(query: &str) -> Option<String> {
    let query = query.trim();
    if !(4..=64).contains(&query.len()) {
        return None;
    }
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return None;
    }
    words
        .iter()
        .all(|word| !word.is_empty() && word.chars().all(|c| c.is_ascii_alphabetic()))
        .then(|| query.to_ascii_lowercase())
}

/// Whether a resolved hit satisfies the push-down filters. The index query
/// applies the same predicates; tag and tree-walk hits go through this so all
/// three sources agree.
fn hit_matches_filters(hit: &FileSearchResult, filters: &crate::indexer::QueryFilters) -> bool {
    if let Some(prefix) = filters.path_prefix.as_deref()
        && hit.fullpath != prefix
        && !hit.fullpath.starts_with(&format!("{prefix}/"))
    {
        return false;
    }
    if let Some(obj_type) = filters.obj_type {
        let wanted_dir = obj_type == crate::indexer::FilterObjType::Dir;
        if hit.is_dir != wanted_dir {
            return false;
        }
    }
    if let Some(suffixes) = filters.suffixes.as_deref() {
        if hit.is_dir {
            return false;
        }
        let suffix = hit
            .name
            .rsplit_once('.')
            .map(|(_, suffix)| suffix.to_ascii_lowercase())
            .unwrap_or_default();
        if !suffixes.iter().any(|wanted| wanted == &suffix) {
            return false;
        }
    }
    if let Some(from) = filters.time_from
        && hit.mtime < from
    {
        return false;
    }
    if let Some(to) = filters.time_to
        && hit.mtime > to
    {
        return false;
    }
    let size = hit.size.max(0) as u64;
    if let Some(from) = filters.size_from
        && size < from
    {
        return false;
    }
    if let Some(to) = filters.size_to
        && size > to
    {
        return false;
    }
    true
}

/// Recursively search the FS tree for files/directories whose name contains the keyword.
///
/// Stops early once `results.len()` reaches `max_results`, so a huge repo doesn't force a full
/// traversal when the budget is already filled.
async fn search_fs_tree(
    repos: &Repositories,
    repo_id: &str,
    repo_name: &str,
    root_fs_id: &str,
    base_path: &str,
    keyword: &str,
    results: &mut Vec<FileSearchResult>,
    seen: &mut std::collections::HashSet<(String, String)>,
    max_results: usize,
    filters: &crate::indexer::QueryFilters,
) {
    let keyword_lower = keyword.to_lowercase();
    // Level frontier: each level reads all its directories with one batched `IN` query
    // (O(#dirs) → O(depth)).
    let mut frontier: Vec<(String, String)> = vec![(root_fs_id.to_string(), base_path.to_string())];
    let max_depth = crate::fs::core::traversal::max_tree_depth();
    let mut depth = 0usize;

    while !frontier.is_empty() && results.len() < max_results {
        // Cycle guard: this helper returns no error, so cap the depth and
        // stop rather than expanding forever.
        depth += 1;
        if depth > max_depth {
            tracing::warn!(
                repo_id,
                max_depth,
                "file-tree search hit the traversal depth cap; truncating"
            );
            break;
        }
        let ids: Vec<String> = frontier
            .iter()
            .map(|(fs_id, _)| fs_id.clone())
            .filter(|id| id != EMPTY_SHA1)
            .collect();
        let dir_map = match crate::fs::core::read_fs_dir_data_batch(repos, repo_id, &ids).await {
            Ok(m) => m,
            Err(_) => break,
        };
        let mut next: Vec<(String, String)> = Vec::new();

        for (fs_id, path) in &frontier {
            // Missing/EMPTY dirs are absent from the batch map → skip.
            let Some(dir_data) = dir_map.get(fs_id) else {
                continue;
            };

            for entry in &dir_data.dirents {
                // The reserved `_Internal` tree is not part of what a search may reveal.
                if crate::service::fs::dir::is_reserved_internal(&entry.name) {
                    continue;
                }

                let full_path = if path.is_empty() {
                    format!("/{}", entry.name)
                } else if path.starts_with('/') {
                    format!("{}/{}", path, entry.name)
                } else {
                    format!("/{}/{}", path, entry.name)
                };

                if entry.name.to_lowercase().contains(&keyword_lower) {
                    let key = (repo_id.to_string(), full_path.clone());
                    if seen.insert(key) {
                        let is_dir = entry.mode & S_IFDIR != 0;
                        let dir_url = if is_dir {
                            format!("/libraries/{}/files{}", repo_id, full_path)
                        } else {
                            let parent = full_path
                                .rsplit_once('/')
                                .map(|(parent, _)| parent)
                                .unwrap_or("/");
                            format!("/libraries/{}/files{}", repo_id, parent)
                        };
                        let (open_url, breadcrumbs) = result_links(repo_id, repo_name, &full_path);
                        let hit = FileSearchResult {
                            repo_id: repo_id.to_string(),
                            repo_name: repo_name.to_string(),
                            name: entry.name.clone(),
                            oid: entry.id.clone(),
                            last_modified: entry.mtime,
                            mtime: entry.mtime,
                            fullpath: full_path.clone(),
                            size: entry.size,
                            is_dir,
                            dir_url,
                            content_highlight: String::new(),
                            name_highlight: String::new(),
                            match_type: String::new(),
                            score: 0.0,
                            source: 2,
                            approximate: false,
                            repo_type: String::new(),
                            thumbnail_url: String::new(),
                            open_url,
                            breadcrumbs,
                            repo_owner_email: String::new(),
                            repo_owner_name: String::new(),
                            repo_owner_contact_email: String::new(),
                            permission: None,
                        };
                        if hit_matches_filters(&hit, filters) {
                            results.push(hit);
                        }
                        if results.len() >= max_results {
                            return;
                        }
                    }
                }

                if entry.mode & S_IFDIR != 0 {
                    next.push((entry.id.clone(), full_path));
                }
            }
        }

        frontier = next;
    }
}

/// People-tag aliases, so a search for a translated label still finds the files
/// the automatic tag was attached to.
fn tag_keys_for_query(query: &str) -> Vec<&'static str> {
    crate::face_tags::labels::keys_for_query(query)
}
