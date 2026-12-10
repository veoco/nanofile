// search — search page behavior: recent searches, filter submission, infinite
// scroll with retry, and the per-result action menu.
import { formatFileSize } from "./format.js";
import { addMenuItem, registerRowMenu } from "./row-menu.js";
import { copyText } from "./clipboard.js";
import { Toast } from "./toast.js";
import { __t } from "./i18n.js";

var RECENT_KEY = "nf.search.recent";
var RECENT_MAX = 8;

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
  if (!box || !list) return;
  var items = readRecent();
  if (!items.length) {
    box.hidden = true;
    list.textContent = "";
    return;
  }
  box.hidden = false;
  list.textContent = "";
  var form = document.querySelector(".js-search-form");
  var input = form ? form.querySelector(".js-search-input") : null;
  items.forEach(function (query) {
    var button = document.createElement("button");
    button.type = "button";
    button.className = "nf-search-recent-item";
    button.textContent = query;
    button.title = query;
    button.addEventListener("click", function () {
      if (!form || !input) return;
      input.value = query;
      if (typeof form.requestSubmit === "function") {
        form.requestSubmit();
      } else {
        form.submit();
      }
    });
    list.appendChild(button);
  });
}

/* ── Search form ───────────────────────────────────────────────────────── */

var form = document.querySelector(".js-search-form");
if (form) {
  var input = form.querySelector(".js-search-input");
  var toggle = form.querySelector(".js-search-toggle");

  form.addEventListener("submit", function () {
    if (input) rememberSearch(input.value);
  });

  // Filter changes submit the form. Phase 2 intercepts this path with fetch;
  // the plain form submit is the no-JS fallback.
  var filterControls = form.querySelectorAll(
    'select[name], input[name="search_filename_only"]'
  );
  for (var i = 0; i < filterControls.length; i++) {
    filterControls[i].addEventListener("change", function () {
      if (typeof form.requestSubmit === "function") {
        form.requestSubmit();
      } else {
        form.submit();
      }
    });
  }

  var clearButton = form.querySelector(".js-search-clear");
  if (clearButton) {
    clearButton.addEventListener("click", function () {
      if (!input) return;
      input.value = "";
      input.focus();
      if (typeof form.requestSubmit === "function") {
        form.requestSubmit();
      } else {
        form.submit();
      }
    });
  }

  // Reset every filter but keep the keyword.
  function resetFilters() {
    var selects = form.querySelectorAll("select[name]");
    for (var j = 0; j < selects.length; j++) {
      selects[j].value = "all";
    }
    if (toggle) toggle.checked = false;
    if (typeof form.requestSubmit === "function") {
      form.requestSubmit();
    } else {
      form.submit();
    }
  }
  var resets = document.querySelectorAll(".js-search-reset-filters");
  for (var r = 0; r < resets.length; r++) {
    resets[r].addEventListener("click", resetFilters);
  }

  var recentClear = document.querySelector(".js-search-recent-clear");
  if (recentClear) {
    recentClear.addEventListener("click", function () {
      writeRecent([]);
      renderRecent();
    });
  }

  // `/` focuses the keyword field from anywhere on the page, unless the user is
  // already typing in a control.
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
      if (e.key === "Escape") {
        if (input.value) {
          input.value = "";
        } else {
          input.blur();
        }
      }
    });
  }

  renderRecent();
}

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

/* ── Infinite scroll ─────────────────────────────────────────────────── */

(function () {
  var list = document.getElementById("search-results");
  var sentinel = document.getElementById("scroll-sentinel");
  var spinner = document.getElementById("loading-spinner");
  var errorBox = document.getElementById("search-load-error");
  var retryButton = document.getElementById("search-retry");
  var moreButton = document.getElementById("search-load-more");

  if (!sentinel) return;
  if (!list) {
    // The page rendered an empty state (or no query): there is nothing to page.
    sentinel.hidden = true;
    if (sentinel.style) sentinel.style.display = "none";
    return;
  }

  var page = parseInt(list.dataset.page) || 1;
  var perPage = parseInt(list.dataset.perPage) || 20;
  var query = list.dataset.query;
  var filenameOnly = list.dataset.searchFilenameOnly === "true";
  var hasMore = list.dataset.hasMore === "true";
  var loading = false;
  var prototype = list.querySelector("li.nf-srow");
  var baseParams = new URLSearchParams(window.location.search);
  baseParams.delete("page");
  baseParams.delete("per_page");
  baseParams.delete("search_filename_only");

  if (!prototype) {
    sentinel.hidden = true;
    return;
  }
  if (!hasMore && sentinel.style) sentinel.style.display = "none";

  function slot(li, name) {
    return li.querySelector('[data-f="' + name + '"]');
  }

  function createResultItem(item) {
    var li = prototype.cloneNode(true);
    slot(li, "ic-dir").classList.toggle("hidden", !item.is_dir);
    slot(li, "ic-file").classList.toggle("hidden", !!item.is_dir);
    slot(li, "kind").classList.toggle("hidden", !item.is_dir);

    var link = slot(li, "name");
    link.href =
      item.dir_url ||
      "/libraries/" + encodeURIComponent(item.repo_id) + "/files/";
    link.textContent = item.name;

    var repo = slot(li, "repo");
    repo.textContent = item.repo_name || "";
    repo.href = "/libraries/" + encodeURIComponent(item.repo_id) + "/files/";

    var path = slot(li, "path");
    path.textContent = item.fullpath || "";
    path.title = item.fullpath || "";

    var hi = slot(li, "hi");
    if (item.content_highlight) {
      hi.innerHTML = item.content_highlight;
      hi.classList.remove("hidden");
    } else {
      hi.textContent = "";
      hi.classList.add("hidden");
    }

    slot(li, "size").textContent = item.is_dir
      ? ""
      : formatFileSize(item.size);

    // Left to core/local-time.js, which renders every `[data-ts]` the page
    // gains — so an appended row needs no date formatting of its own.
    var date = slot(li, "date");
    date.textContent = "";
    date.title = "";
    date.dataset.ts = String(item.last_modified);

    var more = li.querySelector(".js-search-more");
    if (more) {
      more.dataset.path = item.fullpath || "";
      more.dataset.dirUrl = item.dir_url || "";
      more.dataset.downloadUrl = item.is_dir
        ? ""
        : "/repos/" +
          encodeURIComponent(item.repo_id) +
          "/files" +
          (item.fullpath || "")
            .split("/")
            .filter(Boolean)
            .map(function (segment) {
              return "/" + encodeURIComponent(segment);
            })
            .join("") +
          "?dl=1";
    }

    li.dataset.repoId = item.repo_id;
    li.dataset.path = item.fullpath || "";
    return li;
  }

  function showLoading(active) {
    if (spinner) spinner.classList.toggle("hidden", !active);
    if (moreButton) moreButton.classList.toggle("hidden", active || !hasMore);
  }

  function showError(active) {
    if (errorBox) errorBox.classList.toggle("hidden", !active);
  }

  function finishIfDone() {
    if (!hasMore) {
      if (sentinel.style) sentinel.style.display = "none";
      if (moreButton) moreButton.classList.add("hidden");
    } else if (moreButton) {
      moreButton.classList.remove("hidden");
    }
  }

  async function loadMore() {
    if (!hasMore || loading) return;
    loading = true;
    showError(false);
    showLoading(true);

    // The page number is committed only once the request succeeded. Advancing it
    // before the request would silently skip a page after a network error.
    var next = page + 1;
    var params = new URLSearchParams(baseParams);
    params.set("q", query);
    params.set("page", String(next));
    params.set("per_page", String(perPage));
    params.set("search_filename_only", filenameOnly ? "true" : "false");

    try {
      var response = await fetch("/api2/search/?" + params.toString());
      if (!response.ok) throw new Error("HTTP " + response.status);
      var data = await response.json();
      for (var i = 0; i < data.results.length; i++) {
        list.appendChild(createResultItem(data.results[i]));
      }
      page = next;
      hasMore = !!data.has_more;
      finishIfDone();
    } catch (e) {
      console.error("Failed to load more results:", e);
      showError(true);
      // Keep `hasMore`/`page` untouched so the retry asks for the same page.
    } finally {
      loading = false;
      showLoading(false);
    }
  }

  if (retryButton) retryButton.addEventListener("click", loadMore);
  if (moreButton) moreButton.addEventListener("click", loadMore);

  if (!hasMore) {
    finishIfDone();
    return;
  }

  var observer = new IntersectionObserver(
    function (entries) {
      for (var i = 0; i < entries.length; i++) {
        if (entries[i].isIntersecting) loadMore();
      }
    },
    { rootMargin: "200px" }
  );
  observer.observe(sentinel);
})();
