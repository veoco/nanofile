// search — search page behavior: recent searches, the filter rail/sheet,
// grouped result rendering, infinite scroll with retry, and the row action menu.
import { formatFileSize } from "./format.js";
import { addMenuItem, registerRowMenu } from "./row-menu.js";
import { copyText } from "./clipboard.js";
import { Toast } from "./toast.js";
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
  if (!form) return "";
  var checked = form.querySelector('input[name="' + name + '"]:checked');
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
var resultsRoot = document.getElementById("search-results");
var resultsRegion = document.querySelector(".js-search-region");
var emptyState = document.getElementById("search-empty");
var queryError = document.getElementById("search-query-error");
var queryRetry = document.getElementById("search-query-retry");
var sortSelect = document.getElementById("search-sort");
var countLabel = document.querySelector(".js-search-count");
var cappedLabel = document.querySelector(".js-search-capped");
var approximateNote = document.getElementById("search-approximate-note");
var sentinel = document.getElementById("scroll-sentinel");
var spinner = document.getElementById("loading-spinner");
var loadError = document.getElementById("search-load-error");
var retryLoad = document.getElementById("search-retry");
var moreButton = document.getElementById("search-load-more");
var rowTemplate = document.getElementById("search-row-template");
var filterPanel = document.getElementById("search-filters");
var filterToggle = document.querySelector(".js-filter-toggle");
var filterBackdrop = document.getElementById("search-filter-backdrop");
var filterClose = document.querySelector(".js-search-filter-close");
var applyFilters = document.querySelector(".js-search-apply-filters");
var filterSnapshot = null;

var state = {
  page: resultsRoot ? parseInt(resultsRoot.dataset.page, 10) || 1 : 1,
  perPage: resultsRoot
    ? parseInt(resultsRoot.dataset.perPage, 10) || DEFAULT_PER_PAGE
    : DEFAULT_PER_PAGE,
  query: input ? input.value.trim() : "",
  hasMore: resultsRoot ? resultsRoot.dataset.hasMore === "true" : false,
  grouped: resultsRoot ? resultsRoot.dataset.grouped === "true" : false,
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
    var text = String(value).trim();
    // Empty values are the server defaults; leaving them out keeps URLs short.
    if (text === "" || text === "all") return;
    params.append(key, text);
  });
  if (sortSelect && sortSelect.value && sortSelect.value !== "relevance") {
    params.set("sort", sortSelect.value);
  }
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
        var empty = form.querySelector(
          'input[type="radio"][name="' + field.name + '"][value=""]'
        );
        if (empty) groupValue = "";
      }
      var radios = form.querySelectorAll(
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

function syncResetVisibility() {
  var active = filterActive();
  var resets = document.querySelectorAll(".js-search-reset-filters");
  for (var i = 0; i < resets.length; i++) resets[i].classList.toggle("hidden", !active);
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
  var query = params.toString();
  var url = query ? "/search/?" + query : "/search/";
  history.pushState({ search: true }, "", url);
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
    link.href = item.open_url || item.dir_url || "#";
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

function groupSection(repoId, repoName) {
  var section = document.createElement("section");
  section.className = "nf-sgroup";
  section.dataset.repoId = repoId;
  if (repoName) {
    var head = document.createElement("div");
    head.className = "nf-sgroup-head";
    head.innerHTML =
      '<svg class="nf-sgroup-ic" viewBox="0 0 24 24" fill="currentColor"><path d="M2.5 6.5A1.5 1.5 0 0 1 4 5h5l2 2h9a1.5 1.5 0 0 1 1.5 1.5v9A1.5 1.5 0 0 1 20 19H4a1.5 1.5 0 0 1-1.5-1.5v-11Z"/></svg>' +
      '<span class="nf-sgroup-name"></span>' +
      '<span class="nf-sgroup-count" data-facet-group=""></span>';
    head.querySelector(".nf-sgroup-name").textContent = repoName;
    head.querySelector("[data-facet-group]").dataset.facetGroup = repoId;
    section.appendChild(head);
  }
  var list = document.createElement("ul");
  list.className = "nf-sgroup-list";
  section.appendChild(list);
  return section;
}

function flatSection() {
  var section = document.createElement("section");
  section.className = "nf-sgroup";
  section.dataset.flat = "true";
  var list = document.createElement("ul");
  list.className = "nf-sgroup-list";
  section.appendChild(list);
  return section;
}

function resultUnit(count) {
  return count === 1 ? __t("search.result_singular") : __t("search.results_unit");
}

function sectionFor(repoId, facets) {
  var section = resultsRoot.querySelector(
    '.nf-sgroup[data-repo-id="' + repoId.replace(/"/g, '\\"') + '"]'
  );
  if (section) return section;
  var repoName = "";
  if (facets && facets.libraries) {
    for (var i = 0; i < facets.libraries.length; i++) {
      if (facets.libraries[i].repo_id === repoId) {
        repoName = facets.libraries[i].name;
        break;
      }
    }
  }
  section = groupSection(repoId, repoName);
  resultsRoot.appendChild(section);
  return section;
}

function reorderGroups(facets) {
  if (!facets || !facets.libraries) return;
  var order = {};
  facets.libraries.forEach(function (library, index) {
    order[library.repo_id] = index;
  });
  var sections = Array.prototype.slice.call(
    resultsRoot.querySelectorAll(".nf-sgroup[data-repo-id]")
  );
  sections
    .sort(function (a, b) {
      var ai = order[a.dataset.repoId];
      var bi = order[b.dataset.repoId];
      return (ai === undefined ? 9999 : ai) - (bi === undefined ? 9999 : bi);
    })
    .forEach(function (section) {
      resultsRoot.appendChild(section);
    });
}

function updateGroupCounts(facets) {
  if (!facets || !facets.libraries) return;
  facets.libraries.forEach(function (library) {
    var count = resultsRoot.querySelector(
      '[data-facet-group="' + library.repo_id.replace(/"/g, '\\"') + '"]'
    );
    if (count) count.textContent = library.count + " " + resultUnit(library.count);
  });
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

function updateSummary(data) {
  state.facets = data.facets || null;
  if (countLabel) {
    countLabel.textContent = data.total + " " + resultUnit(data.total);
    countLabel.dataset.total = String(data.total);
  }
  if (cappedLabel) cappedLabel.classList.toggle("hidden", !data.total_capped);
  if (approximateNote) {
    var approximate = (data.results || []).some(function (item) {
      return item.match_type === "approximate";
    });
    if (!data.__append) state.approximate = approximate;
    else if (approximate) state.approximate = true;
    approximateNote.classList.toggle("hidden", !state.approximate);
  }
  updateFacetCounts(data.facets, data.total);
}

function hasRows() {
  return !!(resultsRoot && resultsRoot.querySelector("li.nf-srh"));
}

function renderResults(data, append) {
  if (!resultsRoot) return;
  var rows = data.results || [];
  var modified = sortSelect && sortSelect.value === "modified";
  var grouped =
    !modified && data.facets && data.facets.libraries && data.facets.libraries.length > 1;

  if (!append) {
    resultsRoot.textContent = "";
    state.grouped = grouped;
    if (grouped) {
      var byRepo = {};
      (data.facets.libraries || []).forEach(function (library) {
        byRepo[library.repo_id] = [];
      });
      rows.forEach(function (item) {
        if (!byRepo[item.repo_id]) byRepo[item.repo_id] = [];
        byRepo[item.repo_id].push(item);
      });
      (data.facets.libraries || []).forEach(function (library) {
        if (!byRepo[library.repo_id].length) return;
        var section = groupSection(library.repo_id, library.name);
        var list = section.querySelector(".nf-sgroup-list");
        byRepo[library.repo_id].forEach(function (item) {
          var row = createResultItem(item);
          if (row) list.appendChild(row);
        });
        resultsRoot.appendChild(section);
      });
    } else {
      var flat = flatSection();
      var flatList = flat.querySelector(".nf-sgroup-list");
      rows.forEach(function (item) {
        var row = createResultItem(item);
        if (row) flatList.appendChild(row);
      });
      resultsRoot.appendChild(flat);
    }
  } else if (state.grouped) {
    rows.forEach(function (item) {
      var section = sectionFor(item.repo_id, data.facets);
      var list = section.querySelector(".nf-sgroup-list");
      var row = createResultItem(item);
      if (row) list.appendChild(row);
    });
    reorderGroups(data.facets);
  } else {
    var flatSectionNode = resultsRoot.querySelector('.nf-sgroup[data-flat="true"]');
    if (!flatSectionNode) {
      flatSectionNode = flatSection();
      resultsRoot.appendChild(flatSectionNode);
    }
    var targetList = flatSectionNode.querySelector(".nf-sgroup-list");
    rows.forEach(function (item) {
      var row = createResultItem(item);
      if (row) targetList.appendChild(row);
    });
  }

  updateGroupCounts(data.facets);
  data.__append = !!append;
  updateSummary(data);
  resultsRoot.dataset.total = String(data.total);
  resultsRoot.dataset.hasMore = data.has_more ? "true" : "false";
  resultsRoot.dataset.grouped = state.grouped ? "true" : "false";
  state.hasMore = !!data.has_more;
  state.page = append ? state.page + 1 : 1;
  resultsRoot.dataset.page = String(state.page);
  if (emptyState) {
    emptyState.classList.toggle("hidden", hasRows());
    var title = emptyState.querySelector("[data-f='empty-title']");
    if (title) {
      title.textContent = __t("search.no_results_for", { query: state.query });
    }
  }
  resultsRoot.classList.toggle("hidden", !hasRows());
  updatePagingVisibility();
}

async function fetchPage(params, page) {
  var request = new URLSearchParams(params);
  request.set("page", String(page));
  request.set("per_page", String(state.perPage));
  var response = await fetch("/api2/search/?" + request.toString(), {
    credentials: "same-origin",
    headers: { accept: "application/json" },
  });
  if (!response.ok) throw new Error("HTTP " + response.status);
  return response.json();
}

async function runSearch(params, page, append) {
  if (!resultsRoot) return;
  if (state.request) state.request.abort();
  var request = new AbortController();
  state.request = request;
  if (!append) state.generation += 1;
  var generation = state.generation;
  state.loading = true;
  setQueryError(false);
  setQueryBusy(true);
  if (!append) {
    state.params = new URLSearchParams(params);
    state.query = input ? input.value.trim() : state.query;
    if (loadError) loadError.classList.add("hidden");
    if (spinner) spinner.classList.add("hidden");
  }
  try {
    var response = await fetch(
      "/api2/search/?" +
        (function () {
          var request = new URLSearchParams(params);
          request.set("page", String(page));
          request.set("per_page", String(state.perPage));
          return request.toString();
        })(),
      { credentials: "same-origin", signal: request.signal, headers: { accept: "application/json" } }
    );
    if (!response.ok) throw new Error("HTTP " + response.status);
    var data = await response.json();
    if (generation !== state.generation) return;
    if (!input || input.value.trim() !== state.query) return;
    renderResults(data, append && page > 1);
    if (append) rememberSearch(state.query);
  } catch (e) {
    if (e && e.name === "AbortError") return;
    console.error("Search failed:", e);
    if (!append && generation === state.generation) setQueryError(true);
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
  pushSearchUrl(params);
  runSearch(params, 1, false);
}

async function loadMore() {
  if (!resultsRoot || state.loading || !state.hasMore) return;
  if (loadError) loadError.classList.add("hidden");
  if (spinner) spinner.classList.remove("hidden");
  state.loading = true;
  var generation = state.generation;
  updatePagingVisibility();
  try {
    var data = await fetchPage(state.params, state.page + 1);
    if (generation !== state.generation) return;
    renderResults(data, true);
  } catch (e) {
    if (generation !== state.generation) return;
    console.error("Failed to load more results:", e);
    if (loadError) loadError.classList.remove("hidden");
  } finally {
    if (generation === state.generation) {
      state.loading = false;
      if (spinner) spinner.classList.add("hidden");
      updatePagingVisibility();
    }
  }
}

function updatePagingVisibility() {
  if (!moreButton || !sentinel) return;
  moreButton.classList.toggle("hidden", !state.hasMore);
  sentinel.hidden = !state.hasMore && !state.loading;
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
      var radios = form.querySelectorAll(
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
    var fields = form.querySelectorAll('[name="' + saved.name + '"]');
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
      var radios = form.querySelectorAll(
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
    var allScope = form.querySelector(
      'input[type="radio"][name="search_repo"][value=""]'
    );
    if (allScope) allScope.checked = true;
  }
  if (field.name === "search_repo") {
    var allLibrary = form.querySelector(
      'input[type="radio"][name="search_repo_id"][value=""]'
    );
    if (allLibrary) allLibrary.checked = true;
  }
  // A folder context belongs to one library. Changing the library/scope
  // discards it; otherwise the hidden path would silently scope the new
  // search to a directory that may not exist there.
  if (field.name === "search_repo" || field.name === "search_repo_id") {
    var path = form.querySelector('input[name="search_path"]');
    if (path) path.value = "";
    var context = document.querySelector(".nf-search-context");
    if (context) context.classList.add("hidden");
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

if (sortSelect) {
  sortSelect.addEventListener("change", function () {
    submitSearch();
  });
}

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
    var allLibrary = form && form.querySelector(
      'input[type="radio"][name="search_repo_id"][value=""]'
    );
    if (allLibrary) allLibrary.checked = true;
    var path = form && form.querySelector('input[name="search_path"]');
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
  updatePagingVisibility();
  state.params = paramsFromForm();
  state.query = input ? input.value.trim() : "";
  if (state.hasMore && sentinel) {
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

if (queryRetry) {
  queryRetry.addEventListener("click", function () {
    runSearch(state.params, 1, false);
  });
}
if (retryLoad) retryLoad.addEventListener("click", loadMore);
if (moreButton) {
  moreButton.addEventListener("click", loadMore);
}

window.addEventListener("popstate", function () {
  if (!resultsRoot) {
    window.location.reload();
    return;
  }
  var params = new URLSearchParams(window.location.search);
  formFromParams(params);
  if (input) input.value = params.get("q") || "";
  state.query = input ? input.value.trim() : "";
  if (!state.query) {
    window.location.assign("/search/");
    return;
  }
  syncResetVisibility();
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

document.addEventListener("click", async function (e) {
  var target = e.target.closest("[data-copy-path]");
  if (!target) return;
  var copied = await copyText(target.dataset.copyPath || "");
  if (copied) Toast.success(__t("search.path_copied"));
  else Toast.error(__t("search.copy_failed"));
});

renderRecent();
syncResetVisibility();
