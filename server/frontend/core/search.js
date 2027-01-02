// search — search page behavior: recent searches, the filter rail/sheet,
// flat result rendering, numbered page navigation, and the sort choice.
import { formatFileSize } from "./format.js";
import { apiSearchParams } from "./search-params.js";
import { __t } from "./i18n.js";

var RECENT_KEY = "nf.search.recent";
var RECENT_MAX = 8;
var DEFAULT_PER_PAGE = 20;
var FILTER_NAMES = [
  "search_repo",
  "search_repo_id",
  "obj_type",
  "search_ftypes",
  "time_range",
  "size_range",
  "input_fexts",
  "search_filename_only",
  "search_path",
];

function filterControls() {
  if (!form) return [];
  return Array.prototype.slice.call(form.elements).filter(function (el) {
    return el.name && FILTER_NAMES.indexOf(el.name) !== -1;
  });
}

function radioValue(name) {
  if (!filterRoot) return "";
  var checked = filterRoot.querySelector('input[name="' + name + '"]:checked');
  return checked ? checked.value : "";
}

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
    // Private mode / storage disabled: recent searches are a convenience.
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
  if (!box || !list) return;
  var items = readRecent();
  if (!items.length) {
    box.hidden = true;
    list.textContent = "";
    return;
  }
  box.hidden = false;
  list.textContent = "";
  items.forEach(function (query) {
    var button = document.createElement("button");
    button.type = "button";
    button.className = "nf-search-recent-item";
    button.textContent = query;
    button.title = query;
    button.addEventListener("click", function () {
      if (!input) return;
      input.value = query;
      rememberSearch(query);
      hideSuggestions();
      submitSearch();
    });
    list.appendChild(button);
  });
}

/* ── Page state ──────────────────────────────────────────────────────── */

var form = document.querySelector(".js-search-form");
var input = form ? form.querySelector(".js-search-input") : null;
// The filter rail lives outside <form> and reaches it through the HTML `form`
// attribute. `form.querySelector` only walks form descendants, so it cannot
// find those controls; the page root can. Querying the form itself for a radio
// group silently returned nothing and left mutually exclusive controls on.
var filterRoot = document.querySelector(".nf-search-page") || form;
var resultsRoot = document.getElementById("search-results");
var resultsRegion = document.querySelector(".js-search-region");
var emptyState = document.getElementById("search-empty");
var queryError = document.getElementById("search-query-error");
var queryRetry = document.getElementById("search-query-retry");
var countLabel = document.querySelector(".js-search-count");
var cappedLabel = document.querySelector(".js-search-capped");
var sortControl = document.querySelector(".nf-search-sort");
var approximateNote = document.getElementById("search-approximate-note");
var pager = document.getElementById("search-pager");
var rowTemplate = document.getElementById("search-row-template");
var filterPanel = document.getElementById("search-filters");
var filterToggle = document.querySelector(".js-filter-toggle");
var filterBackdrop = document.getElementById("search-filter-backdrop");
var filterClose = document.querySelector(".js-search-filter-close");
var applyFilters = document.querySelector(".js-search-apply-filters");
var filterSnapshot = null;
var scrollRoot = document.querySelector("main");
var SCROLL_KEY_PREFIX = "nf.search.scroll:";
var scrollTimer = null;
var scrollTracking = false;
var scrollMemory = null;
var scrollFrozen = false;

var state = {
  perPage: resultsRoot
    ? parseInt(resultsRoot.dataset.perPage, 10) || DEFAULT_PER_PAGE
    : DEFAULT_PER_PAGE,
  // The server renders the active sort onto the results list; the segmented
  // control updates this in place, so the next filter refresh keeps the order.
  sort: (resultsRoot && resultsRoot.dataset.sort) || "relevance",
  query: input ? input.value.trim() : "",
  loading: false,
  request: null,
  params: new URLSearchParams(),
  facets: null,
  approximate: false,
  generation: 0,
};

function paramsFromForm() {
  var params = new URLSearchParams();
  if (!form) return params;
  var data = new FormData(form);
  data.forEach(function (value, key) {
    // Sort is state, not a form field: keeping it here stops the default
    // relevance order from leaking into every URL.
    if (key === "sort") return;
    var text = String(value).trim();
    // Empty values are the server defaults; leaving them out keeps URLs short.
    if (text === "" || text === "all") return;
    params.append(key, text);
  });
  if (state.sort && state.sort !== "relevance") params.set("sort", state.sort);
  return params;
}

function formFromParams(params) {
  if (!form) return;
  var seenRadios = {};
  var controls = Array.prototype.slice.call(form.elements);
  for (var i = 0; i < controls.length; i++) {
    var field = controls[i];
    if (!field.name) continue;
    if (field.type === "hidden") {
      field.value = params.get(field.name) || "";
      continue;
    }
    if (field.type === "checkbox") {
      field.checked = params.get(field.name) === "true";
      continue;
    }
    if (field.type === "radio") {
      if (seenRadios[field.name]) continue;
      var groupValue = params.get(field.name);
      if (groupValue === null) {
        // The first option is the default in every filter group.
        var empty = filterRoot.querySelector(
          'input[type="radio"][name="' + field.name + '"][value=""]'
        );
        if (empty) groupValue = "";
      }
      var radios = filterRoot.querySelectorAll(
        'input[type="radio"][name="' + field.name + '"]'
      );
      for (var j = 0; j < radios.length; j++) {
        radios[j].checked = radios[j].value === groupValue;
      }
      seenRadios[field.name] = true;
      continue;
    }
    if (field.tagName === "SELECT") {
      field.value = params.get(field.name) || "relevance";
      continue;
    }
    field.value = params.get(field.name) || "";
  }
  state.sort = params.get("sort") === "modified" ? "modified" : "relevance";
  renderSort(params);
  syncResetVisibility();
}

function filterActive() {
  if (!form) return false;
  var active = false;
  filterControls().forEach(function (field) {
    if (field.type === "radio" && field.checked && field.value) active = true;
    if (field.type === "checkbox" && field.checked) active = true;
    if (field.type === "text" && String(field.value || "").trim()) active = true;
    if (field.type === "hidden" && field.name === "search_path" && field.value) {
      active = true;
    }
  });
  return active;
}

function toggleEmptyVariant(name, show) {
  var nodes = document.querySelectorAll('[data-f="' + name + '"]');
  for (var i = 0; i < nodes.length; i++) nodes[i].classList.toggle("hidden", !show);
}

function syncEmptyState() {
  var filtered = filterActive();
  toggleEmptyVariant("empty-hint-plain", !filtered);
  toggleEmptyVariant("empty-hint-filtered", filtered);
  toggleEmptyVariant("empty-actions-plain", !filtered);
  toggleEmptyVariant("empty-actions-filtered", filtered);
}

function syncResetVisibility() {
  var active = filterActive();
  var resets = document.querySelectorAll(".js-search-reset-filters");
  for (var i = 0; i < resets.length; i++) resets[i].classList.toggle("hidden", !active);
  syncEmptyState();
}

function setQueryError(active) {
  if (queryError) queryError.classList.toggle("hidden", !active);
}

function setQueryBusy(active) {
  if (!resultsRegion) return;
  resultsRegion.setAttribute("aria-busy", active ? "true" : "false");
  resultsRegion.classList.toggle("is-busy", active);
}

function pushSearchUrl(params) {
  var next = new URLSearchParams(params);
  next.delete("page");
  var query = next.toString();
  var url = query ? "/search/?" + query : "/search/";
  history.pushState({ search: true }, "", url);
  historyPath = window.location.pathname + window.location.search;
}

/* Scroll positions are keyed by the full URL (page included), so returning
   from a file preview can rebuild the same list and scroll back to the row the
   reader left. */
function scrollKey() {
  return SCROLL_KEY_PREFIX + window.location.pathname + window.location.search;
}

function rememberScrollPosition() {
  if (!scrollRoot || !scrollTracking) return;
  scrollMemory = scrollRoot.scrollTop;
  try {
    window.sessionStorage.setItem(scrollKey(), String(scrollMemory));
  } catch (e) {
    // Private mode: the page position is a convenience, not a requirement.
  }
}

function scheduleScrollStore() {
  if (!scrollTracking || scrollFrozen || scrollTimer) return;
  scrollTimer = window.setTimeout(function () {
    scrollTimer = null;
    rememberScrollPosition();
  }, 120);
}

function restoreScrollPosition() {
  if (!scrollRoot) return;
  var saved = scrollMemory;
  if (saved === null) {
    try {
      var raw = window.sessionStorage.getItem(scrollKey());
      if (raw !== null) saved = parseInt(raw, 10) || 0;
    } catch (e) {
      // Storage unavailable: fall back to the browser's own restoration.
    }
  }
  if (saved === null) return;
  scrollRoot.scrollTop = saved;
  scrollMemory = scrollRoot.scrollTop;
  try {
    window.sessionStorage.setItem(scrollKey(), String(scrollMemory));
  } catch (e) {
    // Private mode: storage is optional.
  }
}

var backScrollTarget = null;

function captureBackScrollTarget() {
  try {
    var raw = window.sessionStorage.getItem(scrollKey());
    if (raw !== null) backScrollTarget = parseInt(raw, 10) || 0;
  } catch (e) {
    // Storage unavailable: rely on the browser.
  }
}

function applyBackScroll() {
  if (backScrollTarget === null || !scrollRoot) return;
  // Wait for the result rows and stylesheet to give the pane its real height;
  // setting scrollTop before that clamps the value to zero.
  if (scrollRoot.scrollHeight <= scrollRoot.clientHeight) return;
  scrollRoot.scrollTop = backScrollTarget;
  if (Math.abs(scrollRoot.scrollTop - backScrollTarget) > 1) return;
  scrollMemory = scrollRoot.scrollTop;
  try {
    window.sessionStorage.setItem(scrollKey(), String(scrollMemory));
  } catch (e) {
    // Private mode: storage is optional.
  }
  scrollTracking = true;
  scrollFrozen = false;
  backScrollTarget = null;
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
  if (resultsRoot) submitSearch();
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
    var tail = document.createElement("span");
    tail.className = "nf-suggest-repo";
    tail.textContent =
      item.kind === "folder" ? __t("ft.folder") : item.repo_name || "";
    button.appendChild(tail);
    button.addEventListener("mousedown", function (event) {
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
  var repo = radioValue("search_repo_id");
  if (repo) params.set("repo_id", repo);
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

/* ── Result rows ─────────────────────────────────────────────────────── */

function rowPrototype() {
  if (rowTemplate && rowTemplate.content) {
    var fromTemplate = rowTemplate.content.querySelector("li.nf-srh");
    if (fromTemplate) return fromTemplate.cloneNode(true);
  }
  return null;
}

function slot(root, name) {
  return (
    root.querySelector('[data-f="' + name + '"]') ||
    root.querySelector('[data-t="' + name + '"]')
  );
}

function fillCrumbs(root, breadcrumbs) {
  var crumbs = slot(root, "crumbs");
  if (!crumbs) return;
  crumbs.setAttribute("aria-label", __t("search.breadcrumb_label"));
  crumbs.textContent = "";
  (breadcrumbs || []).forEach(function (crumb, index) {
    if (index > 0) {
      var sep = document.createElement("span");
      sep.className = "nf-srh-sep";
      sep.setAttribute("aria-hidden", "true");
      sep.textContent = "›";
      crumbs.appendChild(sep);
    }
    var link = document.createElement("a");
    link.href = crumb.url || "#";
    link.textContent = crumb.name || "";
    crumbs.appendChild(link);
  });
}

function createResultItem(item) {
  var prototype = rowPrototype();
  if (!prototype) return null;
  var li = prototype.cloneNode(true);
  li.classList.remove("hidden");

  var hasThumb = !!item.thumbnail_url;
  var dirIcon = slot(li, "ic-dir");
  var fileIcon = slot(li, "ic-file");
  if (dirIcon) dirIcon.classList.toggle("hidden", !item.is_dir);
  if (fileIcon) fileIcon.classList.toggle("hidden", item.is_dir);

  var link = slot(li, "name");
  if (link) {
    link.href = item.open_url || "#";
    link.title = item.name || "";
    if (item.name_highlight) link.innerHTML = item.name_highlight;
    else link.textContent = item.name || "";
  }

  var thumbnail = slot(li, "thumb");
  if (thumbnail) {
    if (hasThumb) {
      thumbnail.src = item.thumbnail_url;
      thumbnail.classList.remove("hidden");
    } else {
      thumbnail.removeAttribute("src");
      thumbnail.classList.add("hidden");
    }
  }

  var hi = slot(li, "hi");
  if (hi) {
    if (item.content_highlight) {
      hi.innerHTML = item.content_highlight;
      hi.classList.remove("hidden");
    } else {
      hi.textContent = "";
      hi.classList.add("hidden");
    }
  }

  fillCrumbs(li, item.breadcrumbs);

  var size = slot(li, "size");
  var dot = slot(li, "size-dot");
  if (size) {
    if (item.is_dir) {
      size.textContent = "";
      size.classList.add("hidden");
    } else {
      size.textContent = formatFileSize(item.size);
      size.classList.remove("hidden");
    }
  }
  if (dot) dot.classList.toggle("hidden", !!item.is_dir);

  var date = slot(li, "date");
  if (date) {
    date.textContent = "";
    date.title = "";
    date.dataset.ts = String(item.last_modified);
    date.dataset.tsMode = "daytime";
  }

  li.dataset.repoId = item.repo_id;
  li.dataset.path = item.fullpath || "";
  li.dataset.isDir = item.is_dir ? "true" : "false";
  return li;
}

function resultUnit(count) {
  return count === 1 ? __t("search.result_singular") : __t("search.results_unit");
}

function updateFacetCounts(facets, total) {
  if (!facets) return;
  var totalNode = document.querySelector("[data-facet-total]");
  if (totalNode) totalNode.textContent = String(total);
  (facets.libraries || []).forEach(function (library) {
    var node = document.querySelector(
      '[data-facet-repo="' + library.repo_id.replace(/"/g, '\\"') + '"]'
    );
    if (node) node.textContent = String(library.count);
  });
  (facets.file_types || []).forEach(function (type) {
    var node = document.querySelector('[data-facet-type="' + type.kind + '"]');
    if (node) node.textContent = String(type.count);
  });
}

function hasRows() {
  return !!(resultsRoot && resultsRoot.querySelector("li.nf-srh"));
}

function pageHref(params, page) {
  var next = new URLSearchParams(params);
  next.delete("page");
  if (page > 1) next.set("page", String(page));
  var query = next.toString();
  return query ? "/search/?" + query : "/search/";
}

function sortHref(params, sort) {
  var next = new URLSearchParams(params);
  next.delete("page");
  next.delete("sort");
  if (sort && sort !== "relevance") next.set("sort", sort);
  var query = next.toString();
  return query ? "/search/?" + query : "/search/";
}

/* The sort control is ordinary links so a no-JS page can still switch order.
   Once JS runs, the same links are kept in step with in-page filter changes:
   their hrefs carry the current filters and their selected state follows
   `state.sort`, which is what the next filter refresh sends as well. */
function renderSort(params) {
  var active = state.sort === "modified" ? "modified" : "relevance";
  document.querySelectorAll(".js-search-sort-opt").forEach(function (link) {
    var value = link.dataset.sortValue === "modified" ? "modified" : "relevance";
    var on = value === active;
    link.classList.toggle("is-on", on);
    if (on) link.setAttribute("aria-current", "true");
    else link.removeAttribute("aria-current");
    link.href = sortHref(params, value);
  });
}

function makePagerPage(label, href, current, disabled) {
  var node;
  if (disabled) {
    node = document.createElement("span");
    node.className = "nf-search-pager-page disabled";
    node.setAttribute("aria-disabled", "true");
  } else {
    node = document.createElement("a");
    node.className = "nf-search-pager-page";
    node.href = href;
    if (current) {
      node.classList.add("on");
      node.setAttribute("aria-current", "page");
    }
  }
  node.textContent = label;
  return node;
}

function renderPager(total, params) {
  var totalPages = total > 0 ? Math.ceil(total / state.perPage) : 0;
  if (!pager) return;
  if (totalPages <= 1) {
    pager.classList.add("hidden");
    return;
  }
  pager.classList.remove("hidden");
  pager.textContent = "";
  var info = document.createElement("span");
  info.className = "nf-search-pager-info";
  info.textContent = __t("search.page_info", {
    from: "1",
    to: String(Math.min(state.perPage, total)),
    total: String(total),
  });
  pager.appendChild(info);
  var pages = document.createElement("div");
  pages.className = "nf-search-pager-pages";
  pages.appendChild(
    makePagerPage(__t("search.prev_page"), pageHref(params, 0), false, true)
  );
  for (var page = 1; page <= totalPages; page++) {
    pages.appendChild(
      makePagerPage(String(page), pageHref(params, page), page === 1, false)
    );
  }
  pages.appendChild(
    makePagerPage(
      __t("search.next_page"),
      pageHref(params, 2),
      false,
      totalPages < 2
    )
  );
  pager.appendChild(pages);
}

function updateSummary(data) {
  state.facets = data.facets || null;
  if (countLabel) {
    countLabel.textContent = data.total + " " + resultUnit(data.total);
    countLabel.dataset.total = String(data.total);
  }
  if (cappedLabel) cappedLabel.classList.toggle("hidden", !data.total_capped);
  // Sorting zero or one result is meaningless; keep the header quiet until
  // there is an order to choose.
  if (sortControl) sortControl.classList.toggle("hidden", data.total < 2);
  if (approximateNote) {
    state.approximate = (data.results || []).some(function (item) {
      return item.match_type === "approximate";
    });
    approximateNote.classList.toggle("hidden", !state.approximate);
  }
  updateFacetCounts(data.facets, data.total);
  renderPager(data.total, state.params);
}

function renderResults(data) {
  if (!resultsRoot) return;
  var rows = data.results || [];
  resultsRoot.textContent = "";
  rows.forEach(function (item) {
    var row = createResultItem(item);
    if (row) resultsRoot.appendChild(row);
  });
  updateSummary(data);
  resultsRoot.dataset.total = String(data.total);
  resultsRoot.dataset.page = "1";
  if (emptyState) {
    emptyState.classList.toggle("hidden", hasRows());
    var title = emptyState.querySelector("[data-f='empty-title']");
    if (title) {
      title.textContent = __t("search.no_results_for", { query: state.query });
    }
    syncEmptyState();
  }
  resultsRoot.classList.toggle("hidden", !hasRows());
}

async function runSearch(params) {
  if (!resultsRoot) return;
  if (state.request) state.request.abort();
  var request = new AbortController();
  state.request = request;
  state.generation += 1;
  var generation = state.generation;
  state.loading = true;
  setQueryError(false);
  setQueryBusy(true);
  state.params = new URLSearchParams(params);
  state.params.delete("page");
  state.query = input ? input.value.trim() : state.query;
  renderSort(state.params);
  // The page keeps readable preset names in its URL; the JSON endpoint expects
  // the lower-level names (`search_repo`, `time_from`, `size_to`). Translate
  // rather than leaking page-only parameters the endpoint would ignore.
  var api = apiSearchParams(state.params);
  api.set("page", "1");
  api.set("per_page", String(state.perPage));
  try {
    var response = await fetch("/api2/search/?" + api.toString(), {
      credentials: "same-origin",
      signal: request.signal,
      headers: { accept: "application/json" },
    });
    if (!response.ok) throw new Error("HTTP " + response.status);
    var data = await response.json();
    if (generation !== state.generation) return;
    if (!input || input.value.trim() !== state.query) return;
    renderResults(data);
  } catch (e) {
    if (e && e.name === "AbortError") return;
    console.error("Search failed:", e);
    if (generation === state.generation) setQueryError(true);
  } finally {
    if (generation === state.generation) {
      state.loading = false;
      setQueryBusy(false);
    }
  }
}

function submitSearch() {
  if (!form) return;
  var params = paramsFromForm();
  if (!params.get("q")) {
    window.location.assign("/search/");
    return;
  }
  rememberSearch(params.get("q"));
  hideSuggestions();
  if (scrollRoot) scrollRoot.scrollTop = 0;
  pushSearchUrl(params);
  runSearch(params);
}

/* ── Filter panel ────────────────────────────────────────────────────── */

function isMobileFilters() {
  return window.matchMedia("(max-width: 1279px)").matches;
}

function snapshotFilters() {
  return filterControls().map(function (field) {
    return { name: field.name, value: field.value, checked: !!field.checked, type: field.type };
  });
}

function restoreFilters(snapshot) {
  if (!form || !snapshot) return;
  var seenRadios = {};
  snapshot.forEach(function (saved) {
    if (saved.type === "radio") {
      if (seenRadios[saved.name]) return;
      var radios = filterRoot.querySelectorAll(
        'input[type="radio"][name="' + saved.name + '"]'
      );
      var matched = false;
      for (var i = 0; i < radios.length; i++) {
        radios[i].checked = radios[i].value === saved.value;
        if (radios[i].checked) matched = true;
      }
      if (!matched && radios.length) radios[0].checked = true;
      seenRadios[saved.name] = true;
      return;
    }
    var fields = filterRoot.querySelectorAll('[name="' + saved.name + '"]');
    for (var j = 0; j < fields.length; j++) {
      if (fields[j].type === "checkbox") fields[j].checked = saved.checked;
      else fields[j].value = saved.value;
    }
  });
  syncResetVisibility();
}

function focusableFilters() {
  if (!filterPanel) return [];
  return Array.prototype.slice.call(
    filterPanel.querySelectorAll(
      'button:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])'
    )
  ).filter(function (node) {
    return node.offsetParent !== null;
  });
}

function openFilterPanel() {
  if (!filterPanel || !filterToggle || filterPanel.classList.contains("is-open")) return;
  filterSnapshot = snapshotFilters();
  if (filterBackdrop) filterBackdrop.hidden = false;
  filterPanel.classList.add("is-open");
  filterToggle.setAttribute("aria-expanded", "true");
  var focusable = focusableFilters();
  if (focusable.length) focusable[0].focus();
}

function closeFilterPanel(restore) {
  if (!filterPanel || !filterPanel.classList.contains("is-open")) return;
  filterPanel.classList.remove("is-open");
  if (filterBackdrop) filterBackdrop.hidden = true;
  if (filterToggle) {
    filterToggle.setAttribute("aria-expanded", "false");
    filterToggle.focus();
  }
  if (restore !== false) restoreFilters(filterSnapshot);
  filterSnapshot = null;
}

function resetFilters() {
  if (!form) return;
  var seen = {};
  filterControls().forEach(function (field) {
    if (field.type === "radio") {
      if (seen[field.name]) return;
      var radios = filterRoot.querySelectorAll(
        'input[type="radio"][name="' + field.name + '"]'
      );
      var empty = null;
      for (var i = 0; i < radios.length; i++) {
        if (radios[i].value === "") empty = radios[i];
      }
      if (empty) empty.checked = true;
      seen[field.name] = true;
      return;
    }
    if (field.type === "checkbox") field.checked = false;
    else field.value = "";
  });
  var context = document.querySelector(".nf-search-context");
  if (context) context.classList.add("hidden");
  syncResetVisibility();
  if (!isMobileFilters() || !filterPanel || !filterPanel.classList.contains("is-open")) {
    submitSearch();
  }
}

function onFilterChange(event) {
  var field = event.target;
  if (!field || !field.name) return;
  if (field.name === "search_repo_id" && field.value) {
    var allScope = filterRoot.querySelector(
      'input[type="radio"][name="search_repo"][value=""]'
    );
    if (allScope) allScope.checked = true;
  }
  if (field.name === "search_repo") {
    var allLibrary = filterRoot.querySelector(
      'input[type="radio"][name="search_repo_id"][value=""]'
    );
    if (allLibrary) allLibrary.checked = true;
  }
  // A folder context belongs to one library. Changing the library/scope
  // discards it; otherwise the hidden path would silently scope the new
  // search to a directory that may not exist there.
  if (field.name === "search_repo" || field.name === "search_repo_id") {
    var path = filterRoot.querySelector('input[name="search_path"]');
    if (path) path.value = "";
    var context = document.querySelector(".nf-search-context");
    if (context) context.classList.add("hidden");
  }
  // The server gives a custom extension list precedence over a file-type
  // category, so leaving both set would make the selected type look ignored.
  // Each control clears the other, and the visible state matches the result.
  if (field.name === "search_ftypes" && field.value) {
    var extensions = filterRoot.querySelector('input[name="input_fexts"]');
    if (extensions) extensions.value = "";
  }
  if (field.name === "input_fexts" && String(field.value || "").trim()) {
    var anyType = filterRoot.querySelector(
      'input[type="radio"][name="search_ftypes"][value=""]'
    );
    if (anyType) anyType.checked = true;
  }
  syncResetVisibility();
  if (isMobileFilters() && filterPanel && filterPanel.classList.contains("is-open")) {
    return;
  }
  submitSearch();
}

/* ── Wiring ───────────────────────────────────────────────────────────── */

if (input && suggestBox) {
  input.addEventListener("input", scheduleSuggestions);
  input.addEventListener("focus", function () {
    if (input.value.trim()) scheduleSuggestions();
  });
  document.addEventListener("click", function (event) {
    if (!event.target.closest(".nf-search-row")) hideSuggestions();
  });
}

if (input) {
  input.addEventListener("keydown", function (e) {
    var open = suggestBox && !suggestBox.hidden;
    if (open && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
      e.preventDefault();
      var count = suggestions.length;
      if (!count) return;
      if (e.key === "ArrowDown") suggestIndex = (suggestIndex + 1) % count;
      else suggestIndex = suggestIndex <= 0 ? count - 1 : suggestIndex - 1;
      var items = suggestBox.querySelectorAll(".nf-suggest-item");
      for (var i = 0; i < items.length; i++) {
        items[i].setAttribute("aria-selected", i === suggestIndex ? "true" : "false");
      }
      if (items[suggestIndex]) items[suggestIndex].scrollIntoView({ block: "nearest" });
      return;
    }
    if (open && e.key === "Enter" && suggestIndex >= 0) {
      e.preventDefault();
      selectSuggestion(suggestIndex);
      return;
    }
    if (e.key === "Escape") {
      e.preventDefault();
      if (open) hideSuggestions();
      else if (input.value) {
        input.value = "";
        hideSuggestions();
      } else {
        input.blur();
      }
    }
  });
}

var clearButton = document.querySelector(".js-search-clear");
if (clearButton) {
  clearButton.addEventListener("click", function () {
    if (!input) return;
    input.value = "";
    input.focus();
    hideSuggestions();
    window.location.assign("/search/");
  });
}

document.querySelectorAll(".js-search-focus").forEach(function (button) {
  button.addEventListener("click", function () {
    if (!input) return;
    input.focus();
    input.select();
  });
});

document.querySelectorAll(".js-search-clear-all").forEach(function (button) {
  button.addEventListener("click", function () {
    window.location.assign("/search/");
  });
});

if (form) {
  form.addEventListener("submit", function (event) {
    if (!resultsRoot) return; // Let an empty search page submit natively.
    event.preventDefault();
    submitSearch();
  });
  var controls = Array.prototype.slice.call(form.elements);
  controls.forEach(function (field) {
    if (!field.name) return;
    if (field.name === "q" || field.name === "sort") return;
    if (field.type === "radio" || field.type === "checkbox" || field.type === "text") {
      field.addEventListener("change", onFilterChange);
    }
  });
}

document.querySelectorAll(".js-search-sort-opt").forEach(function (link) {
  link.addEventListener("click", function (event) {
    // Without JS this link reaches the server-rendered URL; here it refreshes
    // the same result list in place, on page 1, keeping every active filter.
    // Modified clicks keep the browser's new-tab/new-window behaviour.
    if (!resultsRoot) return;
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    var value = link.dataset.sortValue === "modified" ? "modified" : "relevance";
    if (state.sort === value) return;
    state.sort = value;
    submitSearch();
  });
});

document.querySelectorAll(".js-search-reset-filters").forEach(function (button) {
  button.addEventListener("click", resetFilters);
});

if (filterToggle) {
  filterToggle.addEventListener("click", function () {
    if (!filterPanel) return;
    if (filterPanel.classList.contains("is-open")) closeFilterPanel(true);
    else openFilterPanel();
  });
}
if (filterClose) filterClose.addEventListener("click", function () { closeFilterPanel(true); });
if (filterBackdrop) {
  filterBackdrop.addEventListener("click", function () { closeFilterPanel(true); });
}
if (applyFilters) {
  applyFilters.addEventListener("click", function () {
    closeFilterPanel(false);
    submitSearch();
  });
}

if (filterPanel) {
  filterPanel.addEventListener("keydown", function (event) {
    if (event.key === "Escape") {
      event.preventDefault();
      closeFilterPanel(true);
      return;
    }
    if (event.key !== "Tab" || !filterPanel.classList.contains("is-open")) return;
    var focusable = focusableFilters();
    if (!focusable.length) return;
    var first = focusable[0];
    var last = focusable[focusable.length - 1];
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  });
}

document.querySelectorAll(".js-search-clear-context").forEach(function (button) {
  button.addEventListener("click", function () {
    var allLibrary = filterRoot.querySelector(
      'input[type="radio"][name="search_repo_id"][value=""]'
    );
    if (allLibrary) allLibrary.checked = true;
    var path = filterRoot.querySelector('input[name="search_path"]');
    if (path) path.value = "";
    var context = document.querySelector(".nf-search-context");
    if (context) context.classList.add("hidden");
    syncResetVisibility();
    submitSearch();
  });
});

document.querySelectorAll(".js-search-recent-clear").forEach(function (button) {
  button.addEventListener("click", function () {
    writeRecent([]);
    renderRecent();
  });
});

if (resultsRoot) {
  state.params = paramsFromForm();
  state.params.delete("page");
  state.query = input ? input.value.trim() : "";
  state.approximate =
    !!approximateNote && !approximateNote.classList.contains("hidden");
  renderSort(state.params);
}

if (queryRetry) {
  queryRetry.addEventListener("click", function () {
    runSearch(state.params);
  });
}

if (resultsRoot && scrollRoot) {
  // The document is rendered for a specific ?page=N, so Back rebuilds the same
  // page. Keep the inner scroll offset as a deterministic fallback for browsers
  // that do not restore a scroll container across a full reload.
  history.scrollRestoration = "manual";
  scrollRoot.addEventListener("scroll", scheduleScrollStore, { passive: true });
  // The browser resets the scroll container before `pagehide`, so persisting
  // there would save zero. A capture-phase link click still sees the real
  // offset; scroll events keep the value fresh for keyboard navigation too.
  document.addEventListener(
    "click",
    function (event) {
      if (event.target && event.target.closest && event.target.closest("a[href]")) {
        rememberScrollPosition();
        // The browser may reset the pane before unloading and fire a scroll
        // event; freeze the saved value until the navigation completes.
        scrollFrozen = true;
        window.setTimeout(function () {
          scrollFrozen = false;
        }, 1000);
      }
    },
    true
  );
  window.addEventListener("pageshow", function (event) {
    if (!event.persisted || scrollMemory === null) return;
    restoreScrollPosition();
    scrollTracking = true;
    scrollFrozen = false;
  });
  var navEntry =
    window.performance &&
    window.performance.getEntriesByType &&
    window.performance.getEntriesByType("navigation")[0];
  if (navEntry && navEntry.type === "back_forward") {
    captureBackScrollTarget();
    if (backScrollTarget === null) {
      scrollTracking = true;
    } else {
      // Restore before enabling tracking so the initial top-of-page scroll event
      // cannot overwrite the saved offset with 0. Retry until the pane has its
      // final height; a single animation frame is not enough after a reload.
      window.requestAnimationFrame(applyBackScroll);
      window.addEventListener("load", applyBackScroll);
      window.addEventListener("pageshow", applyBackScroll);
      window.setTimeout(applyBackScroll, 100);
      window.setTimeout(applyBackScroll, 400);
      window.setTimeout(function () {
        if (backScrollTarget !== null) {
          scrollTracking = true;
          backScrollTarget = null;
        }
      }, 1200);
    }
  } else {
    scrollTracking = true;
  }
}

var historyPath = window.location.pathname + window.location.search;
window.addEventListener("popstate", function () {
  // Skip links and other in-page anchors add a history entry that only changes
  // the fragment. The search state and page content are unchanged, so handle
  // nothing: reloading here (or re-running the query) would throw away the
  // focus the fragment navigation just placed on the target.
  if (window.location.pathname + window.location.search === historyPath) return;
  historyPath = window.location.pathname + window.location.search;
  if (!resultsRoot) {
    window.location.reload();
    return;
  }
  var params = new URLSearchParams(window.location.search);
  var page = parseInt(params.get("page") || "1", 10) || 1;
  if (page > 1) {
    // A full document owns that page; let the server render it.
    window.location.reload();
    return;
  }
  formFromParams(params);
  if (input) input.value = params.get("q") || "";
  state.query = input ? input.value.trim() : "";
  if (!state.query) {
    window.location.assign("/search/");
    return;
  }
  syncResetVisibility();
  setQueryError(false);
  runSearch(params).then(function () {
    window.requestAnimationFrame(restoreScrollPosition);
  });
});

/* ── Result thumbnails ────────────────────────────────────────────────── */

document.addEventListener(
  "error",
  function (e) {
    if (!e.target || !e.target.closest) return;
    var img = e.target.closest(".nf-srh-thumb");
    if (!img) return;
    img.classList.add("hidden");
    img.removeAttribute("src");
  },
  true
);

renderRecent();
syncResetVisibility();
