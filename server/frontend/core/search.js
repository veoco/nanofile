// search — search page behavior: recent searches, filter updates without a page
// reload, result rendering, infinite scroll with retry, and the row action menu.
import { formatFileSize } from "./format.js";
import { addMenuItem, registerRowMenu } from "./row-menu.js";
import { copyText } from "./clipboard.js";
import { Toast } from "./toast.js";
import { __t } from "./i18n.js";

var RECENT_KEY = "nf.search.recent";
var RECENT_MAX = 8;
var DEFAULT_PER_PAGE = 20;
var RESULT_BUDGET = 200;

/* ── Recent searches ─────────────────────────────────────────────────── */

function readRecent() {
  try {
    var raw = window.localStorage.getItem(RECENT_KEY);
    var parsed = raw ? JSON.parse(raw) : [];
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter(function (value) {
        return typeof value === "string" && value.trim() !== "";
      })
      .slice(0, RECENT_MAX);
  } catch (e) {
    return [];
  }
}

function writeRecent(items) {
  try {
    window.localStorage.setItem(RECENT_KEY, JSON.stringify(items));
  } catch (e) {
    // Private mode / storage disabled: recent searches are a convenience, not a
    // requirement, so the page works without them.
  }
}

function rememberSearch(query) {
  var value = (query || "").trim();
  if (!value) return;
  var items = readRecent().filter(function (item) {
    return item.toLowerCase() !== value.toLowerCase();
  });
  items.unshift(value);
  writeRecent(items.slice(0, RECENT_MAX));
  renderRecent();
}

function renderRecent() {
  var box = document.getElementById("search-recent");
  var list = document.getElementById("search-recent-list");
  var searchForm = document.querySelector(".js-search-form");
  if (!box || !list) return;
  var items = readRecent();
  if (!items.length) {
    box.hidden = true;
    list.textContent = "";
    return;
  }
  box.hidden = false;
  list.textContent = "";
  var input = searchForm ? searchForm.querySelector(".js-search-input") : null;
  items.forEach(function (query) {
    var button = document.createElement("button");
    button.type = "button";
    button.className = "nf-search-recent-item";
    button.textContent = query;
    button.title = query;
    button.addEventListener("click", function () {
      if (!searchForm || !input) return;
      input.value = query;
      searchForm.requestSubmit();
    });
    list.appendChild(button);
  });
}

/* ── Form and filter state ───────────────────────────────────────────── */

var form = document.querySelector(".js-search-form");
var input = form ? form.querySelector(".js-search-input") : null;
var toggle = form ? form.querySelector(".js-search-toggle") : null;
var resultsList = document.getElementById("search-results");
var emptyState = document.getElementById("search-empty");
var resultsRegion = document.querySelector(".js-search-region");
var sentinel = document.getElementById("scroll-sentinel");
var spinner = document.getElementById("loading-spinner");
var loadError = document.getElementById("search-load-error");
var retryLoad = document.getElementById("search-retry");
var moreButton = document.getElementById("search-load-more");
var countLabel = document.querySelector(".js-search-count");
var cappedLabel = document.querySelector(".js-search-capped");
var queryError = document.getElementById("search-query-error");
var queryRetry = document.getElementById("search-query-retry");
var moreFilters = document.querySelector(".js-search-more-filters");
var moreFiltersCount = document.querySelector(".js-search-more-count");
var rowTemplate = document.getElementById("search-row-template");

var state = {
  page: resultsList ? parseInt(resultsList.dataset.page, 10) || 1 : 1,
  perPage: resultsList
    ? parseInt(resultsList.dataset.perPage, 10) || DEFAULT_PER_PAGE
    : DEFAULT_PER_PAGE,
  query: input ? input.value.trim() : "",
  hasMore: resultsList ? resultsList.dataset.hasMore === "true" : false,
  loading: false,
  request: null,
  params: new URLSearchParams(),
};

function paramsFromForm() {
  var params = new URLSearchParams();
  if (!form) return params;
  var data = new FormData(form);
  data.forEach(function (value, key) {
    var text = String(value).trim();
    // "all" and empty values are the server defaults; leaving them out keeps the
    // shareable URL and the API request short.
    if (text === "" || text === "all") return;
    params.append(key, text);
  });
  var sortSelect = document.getElementById("search-sort");
  if (sortSelect && sortSelect.value && sortSelect.value !== "relevance") {
    params.set("sort", sortSelect.value);
  }
  return params;
}

function formFromParams(params) {
  if (!form) return;
  var fields = form.querySelectorAll("[name]");
  for (var i = 0; i < fields.length; i++) {
    var field = fields[i];
    if (field.type === "hidden") {
      field.value = params.get(field.name) || "";
      continue;
    }
    if (field.type === "checkbox") {
      field.checked = params.has(field.name);
      continue;
    }
    var value = params.get(field.name);
    field.value = value === null ? defaultControlValue(field) : value;
  }
  syncMoreFiltersCount();
}

function defaultControlValue(field) {
  if (field.tagName === "SELECT") return "all";
  return "";
}

function syncResetVisibility() {
  var reset = document.getElementById("search-reset-filters");
  if (!reset || !form) return;
  var active =
    !!form.querySelector('[name="search_filename_only"]:checked') ||
    !!form.querySelector('[name="input_fexts"]') &&
      String(form.querySelector('[name="input_fexts"]').value).trim() !== "";
  ["search_repo", "obj_type", "search_ftypes", "time_range", "size_range"].forEach(
    function (name) {
      var field = form.querySelector('[name="' + name + '"]');
      if (field && String(field.value) !== "" && String(field.value) !== "all") {
        active = true;
      }
    }
  );
  var repo = form.querySelector('[name="search_repo_id"]');
  var path = form.querySelector('[name="search_path"]');
  if ((repo && repo.value) || (path && path.value)) active = true;
  reset.classList.toggle("hidden", !active);
}

function syncMoreFiltersCount() {
  syncResetVisibility();
  if (!moreFiltersCount || !form) return;
  var count = 0;
  ["time_range", "size_range", "input_fexts"].forEach(function (name) {
    var field = form.querySelector('[name="' + name + '"]');
    if (field && String(field.value).trim() !== "") count += 1;
  });
  moreFiltersCount.textContent = String(count);
  moreFiltersCount.classList.toggle("hidden", count === 0);
}

function pushSearchUrl(params) {
  var url = "/search/?" + params.toString();
  history.pushState({ search: true }, "", url);
}

function setQueryError(active) {
  if (queryError) queryError.classList.toggle("hidden", !active);
}

function setQueryBusy(active) {
  if (!resultsRegion) return;
  resultsRegion.setAttribute("aria-busy", active ? "true" : "false");
  resultsRegion.classList.toggle("nf-search-region-busy", active);
}

/* ── Filename suggestions ────────────────────────────────────────────── */

var suggestBox = document.getElementById("search-suggest");
var suggestTimer = null;
var suggestController = null;
var suggestions = [];
var suggestIndex = -1;

function hideSuggestions() {
  if (!suggestBox || !input) return;
  suggestBox.hidden = true;
  suggestBox.textContent = "";
  suggestions = [];
  suggestIndex = -1;
  input.setAttribute("aria-expanded", "false");
}

function selectSuggestion(index) {
  if (!input || index < 0 || index >= suggestions.length) return;
  var choice = suggestions[index];
  hideSuggestions();
  input.value = choice.text;
  if (resultsList) submitSearch();
  else if (form) form.requestSubmit();
}

function renderSuggestions(items) {
  if (!suggestBox || !input) return;
  suggestions = items;
  suggestIndex = -1;
  suggestBox.textContent = "";
  if (!items.length) {
    suggestBox.hidden = true;
    input.setAttribute("aria-expanded", "false");
    return;
  }
  items.forEach(function (item, index) {
    var button = document.createElement("button");
    button.type = "button";
    button.className = "nf-suggest-item";
    button.setAttribute("role", "option");
    button.setAttribute("aria-selected", "false");
    button.id = "search-suggest-" + index;
    var name = document.createElement("span");
    name.className = "nf-suggest-name";
    name.textContent = item.text;
    button.appendChild(name);
    if (item.kind === "folder") {
      var kind = document.createElement("span");
      kind.className = "nf-suggest-repo";
      kind.textContent = __t("ft.folder");
      button.appendChild(kind);
    } else {
      var repo = document.createElement("span");
      repo.className = "nf-suggest-repo";
      repo.textContent = item.repo_name || "";
      button.appendChild(repo);
    }
    button.addEventListener("mousedown", function (event) {
      // Keep the input focused: a blur before click would hide the list.
      event.preventDefault();
      selectSuggestion(index);
    });
    suggestBox.appendChild(button);
  });
  suggestBox.hidden = false;
  input.setAttribute("aria-expanded", "true");
}

async function loadSuggestions(query) {
  if (!suggestBox) return;
  if (suggestController) suggestController.abort();
  suggestController = new AbortController();
  var params = new URLSearchParams({ q: query, limit: "6" });
  if (form) {
    var repo = form.querySelector('[name="search_repo_id"]');
    if (repo && repo.value) params.set("repo_id", repo.value);
  }
  try {
    var response = await fetch("/api/search/suggest/?" + params.toString(), {
      signal: suggestController.signal,
      credentials: "same-origin",
    });
    if (!response.ok) throw new Error("HTTP " + response.status);
    var data = await response.json();
    if (!input || input.value.trim() !== query) return;
    renderSuggestions(data.suggestions || []);
  } catch (e) {
    if (e && e.name === "AbortError") return;
    hideSuggestions();
  }
}

function scheduleSuggestions() {
  if (!input || !suggestBox) return;
  clearTimeout(suggestTimer);
  var query = input.value.trim();
  if (!query) {
    hideSuggestions();
    return;
  }
  suggestTimer = setTimeout(function () {
    loadSuggestions(query);
  }, 180);
}

if (input && suggestBox) {
  input.addEventListener("input", scheduleSuggestions);
  input.addEventListener("focus", function () {
    if (input.value.trim()) scheduleSuggestions();
  });
  document.addEventListener("click", function (event) {
    if (!event.target.closest(".nf-search-row")) hideSuggestions();
  });
}

/* ── Result rows ─────────────────────────────────────────────────────── */

function rowPrototype() {
  if (rowTemplate && rowTemplate.content) {
    var fromTemplate = rowTemplate.content.querySelector("li.nf-hitrow");
    if (fromTemplate) return fromTemplate.cloneNode(true);
  }
  return resultsList ? resultsList.querySelector("li.nf-hitrow") : null;
}

function slot(li, name) {
  return (
    li.querySelector('[data-f="' + name + '"]') ||
    li.querySelector('[data-t="' + name + '"]')
  );
}

function downloadUrl(item) {
  if (item.is_dir) return "";
  return (
    "/repos/" +
    encodeURIComponent(item.repo_id) +
    "/files" +
    (item.fullpath || "")
      .split("/")
      .filter(Boolean)
      .map(function (segment) {
        return "/" + encodeURIComponent(segment);
      })
      .join("") +
    "?dl=1"
  );
}

function createResultItem(item) {
  var prototype = rowPrototype();
  if (!prototype) return null;
  var li = prototype.cloneNode(true);
  li.classList.remove("hidden");
  var hasThumb = !!item.thumbnail_url;
  slot(li, "ic-dir").classList.toggle("hidden", !item.is_dir || hasThumb);
  slot(li, "ic-file").classList.toggle("hidden", !!item.is_dir || hasThumb);
  slot(li, "kind").classList.toggle("hidden", !item.is_dir);

  var link = slot(li, "name");
  link.href =
    item.dir_url ||
    "/libraries/" + encodeURIComponent(item.repo_id) + "/files/";
  if (item.name_highlight) link.innerHTML = item.name_highlight;
  else link.textContent = item.name;

  var match = slot(li, "match");
  if (match) {
    var kinds = {
      filename: __t("search.match_filename"),
      content: __t("search.match_content"),
      tag: __t("search.match_tag"),
      approximate: __t("search.match_approximate"),
    };
    match.textContent = kinds[item.match_type] || "";
    match.dataset.match = item.match_type || "";
    match.classList.toggle("hidden", !item.match_type || !kinds[item.match_type]);
  }

  var thumb = slot(li, "thumb");
  if (thumb) {
    if (hasThumb) {
      thumb.src = item.thumbnail_url;
      thumb.classList.remove("hidden");
    } else {
      thumb.removeAttribute("src");
      thumb.classList.add("hidden");
    }
  }

  var repo = slot(li, "repo");
  repo.textContent = item.repo_name || "";
  repo.href = "/libraries/" + encodeURIComponent(item.repo_id) + "/files/";

  var path = slot(li, "path");
  path.textContent = item.fullpath || "";
  path.title = item.fullpath || "";
  var targetPath = item.is_dir
    ? item.fullpath || ""
    : (item.fullpath || "").replace(/\/[^/]*$/, "") || "/";
  path.href =
    "/libraries/" + encodeURIComponent(item.repo_id) + "/files" + targetPath;

  var hi = slot(li, "hi");
  var expand = slot(li, "hi-expand");
  if (item.content_highlight) {
    hi.innerHTML = item.content_highlight;
    hi.classList.remove("hidden");
    if (expand) expand.classList.remove("hidden");
  } else {
    hi.textContent = "";
    hi.classList.add("hidden");
    if (expand) expand.classList.add("hidden");
  }
  if (expand) {
    expand.onclick = function () {
      hi.classList.toggle("is-expanded");
      expand.textContent = hi.classList.contains("is-expanded")
        ? __t("search.show_less")
        : __t("search.show_more");
    };
  }

  slot(li, "size").textContent = item.is_dir
    ? ""
    : formatFileSize(item.size);

  // core/local-time.js observes added `[data-ts]` nodes.
  var date = slot(li, "date");
  date.textContent = "";
  date.title = "";
  date.dataset.ts = String(item.last_modified);

  var more = li.querySelector(".js-search-more");
  if (more) {
    more.dataset.path = item.fullpath || "";
    more.dataset.dirUrl = item.dir_url || "";
    more.dataset.downloadUrl = downloadUrl(item);
  }

  li.dataset.repoId = item.repo_id;
  li.dataset.path = item.fullpath || "";
  li.dataset.isDir = item.is_dir ? "true" : "false";
  return li;
}

function clearRows() {
  if (!resultsList) return;
  var rows = resultsList.querySelectorAll("li.nf-hitrow");
  for (var i = 0; i < rows.length; i++) rows[i].remove();
}

function showSkeleton() {
  if (!resultsList) return;
  if (resultsList.querySelectorAll("li.nf-hitrow").length > 0) return;
  resultsList.classList.remove("hidden");
  if (emptyState) emptyState.classList.add("hidden");
  for (var i = 0; i < 4; i++) {
    var li = document.createElement("li");
    li.className = "nf-hitrow nf-hitrow-skeleton";
    li.innerHTML =
      '<span class="nf-hitrow-ic"></span>' +
      '<div class="nf-hitrow-main">' +
      '<div class="nf-skeleton-bar" style="width:38%"></div>' +
      '<div class="nf-skeleton-bar" style="width:22%;margin-top:6px"></div>' +
      '<div class="nf-skeleton-bar" style="width:64%;margin-top:8px"></div>' +
      "</div>";
    resultsList.appendChild(li);
  }
}

function clearSkeleton() {
  if (!resultsList) return;
  var rows = resultsList.querySelectorAll("li.nf-hitrow-skeleton");
  for (var i = 0; i < rows.length; i++) rows[i].remove();
}

function renderResults(data, params, append) {
  if (!resultsList) return;
  clearSkeleton();
  if (!append) clearRows();

  var rows = data.results || [];
  for (var i = 0; i < rows.length; i++) {
    var row = createResultItem(rows[i]);
    if (row) resultsList.appendChild(row);
  }

  var hasRows = resultsList.querySelectorAll("li.nf-hitrow").length > 0;
  resultsList.classList.toggle("hidden", !hasRows);
  var approximateNote = document.getElementById("search-approximate-note");
  if (approximateNote) {
    approximateNote.classList.toggle(
      "hidden",
      !resultsList.querySelector('.nf-hitrow-match[data-match="approximate"]')
    );
  }
  if (emptyState) {
    emptyState.classList.toggle("hidden", hasRows);
    var title = emptyState.querySelector('[data-f="empty-title"]');
    if (title && !hasRows) {
      title.textContent = __t("search.no_results_for", { query: state.query });
    }
  }

  var total = typeof data.total === "number" ? data.total : 0;
  if (countLabel) {
    countLabel.textContent = __t("search.results_for", {
      query: state.query,
      total: String(total),
    });
  }
  if (cappedLabel) {
    var capped =
      typeof data.total_capped === "boolean"
        ? data.total_capped
        : total >= RESULT_BUDGET;
    cappedLabel.classList.toggle("hidden", !capped);
  }

  state.page = append ? state.page : 1;
  state.hasMore = !!data.has_more;
  resultsList.dataset.page = String(state.page);
  resultsList.dataset.hasMore = state.hasMore ? "true" : "false";
  resultsList.dataset.query = state.query;
  resultsList.dataset.searchFilenameOnly = params.has("search_filename_only")
    ? "true"
    : "false";
  updatePagingVisibility();

  // The URL carries the query and filters, not the transient page number: a
  // reload always starts from the first page, and back/forward restores filters.
  if (!append) pushSearchUrl(params);
}

function updatePagingVisibility() {
  if (sentinel) sentinel.hidden = !state.hasMore;
  if (moreButton) moreButton.classList.toggle("hidden", !state.hasMore || state.loading);
}

/* ── Fetching ────────────────────────────────────────────────────────── */

function apiParams(params, page) {
  var api = new URLSearchParams(params);
  // The page keeps the library scope as `search_repo_id` so the scope select can
  // stay on "all"; the JSON endpoint takes a library id through `search_repo`.
  var repoId = api.get("search_repo_id");
  if (repoId) {
    api.delete("search_repo_id");
    api.set("search_repo", repoId);
  }
  api.set("per_page", String(state.perPage));
  api.set("page", String(page));
  return api;
}

async function fetchPage(params, page) {
  var api = apiParams(params, page);
  state.request = new AbortController();
  var response = await fetch("/api2/search/?" + api.toString(), {
    signal: state.request.signal,
    credentials: "same-origin",
  });
  if (!response.ok) throw new Error("HTTP " + response.status);
  return response.json();
}

async function runSearch(params, page, append) {
  if (!resultsList) return;
  if (state.request) state.request.abort();
  state.loading = true;
  state.params = new URLSearchParams(params);
  setQueryError(false);
  setQueryBusy(true);
  if (!append) showSkeleton();
  updatePagingVisibility();

  var requestId = (state.requestId || 0) + 1;
  state.requestId = requestId;
  try {
    var data = await fetchPage(params, page);
    if (requestId !== state.requestId) return;
    state.query = input ? input.value.trim() : state.query;
    renderResults(data, params, append);
  } catch (e) {
    if (e && e.name === "AbortError") return;
    console.error("Search failed:", e);
    if (requestId === state.requestId) {
      clearSkeleton();
      setQueryError(true);
    }
  } finally {
    if (requestId === state.requestId) {
      state.loading = false;
      setQueryBusy(false);
      updatePagingVisibility();
    }
  }
}

function submitSearch() {
  if (!form || !input) return;
  var query = input.value.trim();
  if (!query) {
    window.location.href = "/search/";
    return;
  }
  rememberSearch(query);
  state.query = query;
  var params = paramsFromForm();
  runSearch(params, 1, false);
}

if (form) {
  form.addEventListener("submit", function (e) {
    hideSuggestions();
    if (!resultsList) return; // Empty search page: let the native GET render it.
    e.preventDefault();
    submitSearch();
  });

  var filterControls = form.querySelectorAll(
    'select[name], input[name="input_fexts"], input[name="search_filename_only"]'
  );
  for (var f = 0; f < filterControls.length; f++) {
    filterControls[f].addEventListener("change", function () {
      syncMoreFiltersCount();
      if (resultsList) submitSearch();
      else form.requestSubmit();
    });
  }

  var clearButton = form.querySelector(".js-search-clear");
  if (clearButton) {
    clearButton.addEventListener("click", function () {
      if (!input) return;
      input.value = "";
      input.focus();
      if (resultsList) submitSearch();
      else form.requestSubmit();
    });
  }

  var clearContext = form.querySelectorAll(".js-search-clear-context");
  for (var c = 0; c < clearContext.length; c++) {
    clearContext[c].addEventListener("click", function () {
      var repo = form.querySelector('[name="search_repo_id"]');
      var path = form.querySelector('[name="search_path"]');
      if (repo) repo.value = "";
      if (path) path.value = "";
      var chips = form.querySelectorAll(".nf-search-context .nf-fchip");
      for (var k = 0; k < chips.length; k++) chips[k].remove();
      var context = form.querySelector(".nf-search-context");
      if (context) context.remove();
      syncResetVisibility();
      if (resultsList) submitSearch();
      else form.requestSubmit();
    });
  }

  var resets = document.querySelectorAll(".js-search-reset-filters");
  for (var r = 0; r < resets.length; r++) {
    resets[r].addEventListener("click", function () {
      var selects = form.querySelectorAll("select[name]");
      for (var s = 0; s < selects.length; s++) {
        selects[s].value = defaultControlValue(selects[s]);
      }
      if (toggle) toggle.checked = false;
      var repo = form.querySelector('[name="search_repo_id"]');
      var path = form.querySelector('[name="search_path"]');
      if (repo) repo.value = "";
      if (path) path.value = "";
      var context = form.querySelector(".nf-search-context");
      if (context) context.remove();
      syncMoreFiltersCount();
      if (resultsList) submitSearch();
      else form.requestSubmit();
    });
  }

  var sortSelect = document.getElementById("search-sort");
  if (sortSelect) {
    sortSelect.addEventListener("change", function () {
      if (resultsList) submitSearch();
      else form.requestSubmit();
    });
  }

  if (moreFilters) {
    moreFilters.addEventListener("toggle", function () {
      if (moreFilters.open) syncMoreFiltersCount();
    });
  }

  document.addEventListener("keydown", function (e) {
    var tag = (e.target && e.target.tagName) || "";
    var isField = tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT";
    if (e.key === "/" && !isField && input) {
      e.preventDefault();
      input.focus();
      input.select();
    }
  });

  if (input) {
    input.addEventListener("keydown", function (e) {
      var open = suggestBox && !suggestBox.hidden && suggestions.length > 0;
      if (open && e.key === "ArrowDown") {
        e.preventDefault();
        suggestIndex = (suggestIndex + 1) % suggestions.length;
        var items = suggestBox.querySelectorAll(".nf-suggest-item");
        for (var i = 0; i < items.length; i++) {
          items[i].setAttribute("aria-selected", i === suggestIndex ? "true" : "false");
        }
        return;
      }
      if (open && e.key === "ArrowUp") {
        e.preventDefault();
        suggestIndex =
          suggestIndex <= 0 ? suggestions.length - 1 : suggestIndex - 1;
        var items = suggestBox.querySelectorAll(".nf-suggest-item");
        for (var i = 0; i < items.length; i++) {
          items[i].setAttribute("aria-selected", i === suggestIndex ? "true" : "false");
        }
        return;
      }
      if (open && e.key === "Enter" && suggestIndex >= 0) {
        e.preventDefault();
        selectSuggestion(suggestIndex);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        if (open) {
          hideSuggestions();
        } else if (input.value) {
          input.value = "";
          hideSuggestions();
        } else {
          input.blur();
        }
      } else if (e.key === "ArrowDown" && resultsList) {
        hideSuggestions();
        var first = resultsList.querySelector("li.nf-hitrow a[data-f=\"name\"]");
        if (first) {
          e.preventDefault();
          first.focus();
        }
      }
    });
  }

  // Arrow keys walk the result links; Escape returns to the search box. The list
  // is a plain sequence of links, so this only moves focus, never reorders.
  if (resultsList) {
    resultsList.addEventListener("keydown", function (e) {
      var link = e.target.closest("a[data-f=\"name\"]");
      if (!link) return;
      var links = Array.prototype.slice.call(
        resultsList.querySelectorAll("li.nf-hitrow a[data-f=\"name\"]")
      );
      var index = links.indexOf(link);
      if (e.key === "ArrowDown" && index >= 0 && index + 1 < links.length) {
        e.preventDefault();
        links[index + 1].focus();
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        if (index > 0) links[index - 1].focus();
        else if (input) input.focus();
      } else if (e.key === "Escape") {
        e.preventDefault();
        if (input) input.focus();
      }
    });
  }

  renderRecent();
  syncMoreFiltersCount();
  // The initial page is server-rendered, so the pagination state has to inherit
  // the same query/filters the form already carries.
  state.params = paramsFromForm();
  state.query = input ? input.value.trim() : "";
}

/* ── Infinite scroll ─────────────────────────────────────────────────── */

async function loadMore() {
  if (!resultsList || state.loading || !state.hasMore) return;
  if (loadError) loadError.classList.add("hidden");
  if (spinner) spinner.classList.remove("hidden");
  state.loading = true;
  updatePagingVisibility();
  try {
    var data = await fetchPage(state.params, state.page + 1);
    state.query = state.query || (input ? input.value.trim() : "");
    renderResults(data, state.params, true);
  } catch (e) {
    if (e && e.name === "AbortError") return;
    console.error("Failed to load more results:", e);
    // Keep `page` untouched, so the retry asks for the same page instead of
    // silently skipping it.
    if (loadError) loadError.classList.remove("hidden");
  } finally {
    state.loading = false;
    if (spinner) spinner.classList.add("hidden");
    updatePagingVisibility();
  }
}

if (retryLoad) retryLoad.addEventListener("click", loadMore);
if (moreButton) {
  moreButton.addEventListener("click", function () {
    loadMore();
  });
}

if (resultsList) {
  updatePagingVisibility();
  if (state.hasMore) {
    var observer = new IntersectionObserver(
      function (entries) {
        for (var i = 0; i < entries.length; i++) {
          if (entries[i].isIntersecting) loadMore();
        }
      },
      { rootMargin: "200px" }
    );
    observer.observe(sentinel);
  }
}

/* ── Retry the current filter query ──────────────────────────────────── */

if (queryRetry) {
  queryRetry.addEventListener("click", function () {
    if (input) submitSearch();
  });
}

/* ── Back/forward restores the filter state ───────────────────────────── */

window.addEventListener("popstate", function () {
  if (!resultsList) {
    window.location.reload();
    return;
  }
  var params = new URLSearchParams(window.location.search);
  formFromParams(params);
  var sortSelect = document.getElementById("search-sort");
  if (sortSelect) sortSelect.value = params.get("sort") || "relevance";
  if (input) input.value = params.get("q") || "";
  state.query = input ? input.value.trim() : "";
  if (!state.query) {
    window.location.href = "/search/";
    return;
  }
  syncMoreFiltersCount();
  setQueryError(false);
  runSearch(params, 1, false);
});

/* ── Result actions ───────────────────────────────────────────────────── */

registerRowMenu(function (button) {
  if (!button.classList.contains("js-search-more")) return null;
  var menu = document.createElement("div");
  menu.className = "nf-menu";
  menu.setAttribute("role", "menu");
  addMenuItem(menu, {
    label: __t("search.open_folder"),
    href: button.dataset.dirUrl || "/libraries/",
  });
  if (button.dataset.downloadUrl) {
    addMenuItem(menu, {
      label: __t("common.download"),
      href: button.dataset.downloadUrl,
    });
  }
  addMenuItem(menu, {
    label: __t("search.copy_path"),
    attrs: { "data-copy-path": button.dataset.path || "" },
  });
  return menu;
});

// A thumbnail URL is advertised for every image extension, but the object may
// not be decodable (a misnamed file, a worker failure). Fall back to the plain
// file icon instead of leaving the browser's broken-image glyph in the row.
document.addEventListener(
  "error",
  function (e) {
    var img = e.target.closest(".nf-hitrow-thumb");
    if (!img) return;
    img.classList.add("hidden");
    var row = img.closest(".nf-hitrow");
    if (!row) return;
    var slotName = row.dataset.isDir === "true" ? "ic-dir" : "ic-file";
    var icon = row.querySelector('[data-f="' + slotName + '"], [data-t="' + slotName + '"]');
    if (icon) icon.classList.remove("hidden");
  },
  true
);

document.addEventListener("click", async function (e) {
  var target = e.target.closest("[data-copy-path]");
  if (!target) return;
  var copied = await copyText(target.dataset.copyPath || "");
  if (copied) {
    Toast.success(__t("search.path_copied"));
  } else {
    Toast.error(__t("search.copy_failed"));
  }
});
