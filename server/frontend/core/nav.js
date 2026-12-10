import { storageGet, storageSet } from "./utils.js";
// nav — global chrome interactions: mobile panel, user menu, dark mode,
// quick search, keyboard shortcuts, and the star toggle. Loaded once for all
// pages (side effects only).
import { __t } from "./i18n.js";
import { mutate } from "./api.js";
import { formatFileSize } from "./format.js";

const menuToggle = document.querySelector(".js-mobile-menu-toggle");
const leftPanel = document.querySelector(".js-left-panel");

function toggleMobilePanel() {
  if (!leftPanel) return;
  if (leftPanel.classList.contains("hidden")) {
    leftPanel.classList.remove("hidden");
    leftPanel.classList.add("flex");
    leftPanel.style.width = "var(--left-panel-width, 240px)";
  } else {
    leftPanel.classList.add("hidden");
    leftPanel.classList.remove("flex");
    leftPanel.style.width = "0";
  }
}

if (menuToggle) {
  menuToggle.addEventListener("click", function (e) {
    e.stopPropagation();
    toggleMobilePanel();
  });
}

const userMenu = document.querySelector(".js-user-menu");
const userButton = document.querySelector(".js-user-menu-button");
if (userMenu && userButton) {
  userButton.addEventListener("click", function (e) {
    e.stopPropagation();
    let dropdown = userMenu.querySelector(".js-user-menu-dropdown");
    if (dropdown) { dropdown.remove(); return; }
    dropdown = document.createElement("div");
    dropdown.className =
      "js-user-menu-dropdown absolute right-0 z-dialog mt-2 w-44 origin-top-right rounded-box border border-line bg-panel py-1 focus:outline-none";

    var isAdmin = userMenu.getAttribute("data-is-admin") === "true";
    var menuItem = "block px-4 h-8 leading-8 text-[13px] text-ink hover:bg-raised";
    if (isAdmin) {
      // System management first: the settings pages hold every runtime-editable setting, including
      // the email configuration the email page no longer owns.
      var settingsLink = document.createElement("a");
      settingsLink.href = "/sysadmin/settings/";
      settingsLink.className = menuItem;
      settingsLink.textContent = __t('ui.system_settings');
      dropdown.appendChild(settingsLink);

      var adminLink = document.createElement("a");
      adminLink.href = "/sysadmin/users/";
      adminLink.className = menuItem;
      adminLink.textContent = __t('ui.user_management');
      dropdown.appendChild(adminLink);

      var shareLink = document.createElement("a");
      shareLink.href = "/sysadmin/shares/";
      shareLink.className = menuItem;
      shareLink.textContent = __t('ui.share_management');
      dropdown.appendChild(shareLink);

      // Task management is two pages behind one entry, the way system management is ten: this lands
      // on the run list, and its tab bar leads to the registered tasks.
      var taskLink = document.createElement("a");
      taskLink.href = "/sysadmin/tasks/";
      taskLink.className = menuItem;
      taskLink.textContent = __t('ui.task_management');
      dropdown.appendChild(taskLink);

      var emailLink = document.createElement("a");
      emailLink.href = "/sysadmin/email/";
      emailLink.className = menuItem;
      emailLink.textContent = __t('ui.email_management');
      dropdown.appendChild(emailLink);
    }

    var signOut = document.createElement("a");
    signOut.href = "/accounts/logout/";
    signOut.className = menuItem;
    signOut.textContent = __t('ui.sign_out');
    dropdown.appendChild(signOut);

    userMenu.appendChild(dropdown);

    document.addEventListener(
      "click",
      function closeMenu(ev) {
        if (!userMenu.contains(ev.target)) {
          dropdown.remove();
          document.removeEventListener("click", closeMenu);
        }
      },
      { once: true }
    );
  });
}

const darkToggle = document.querySelector(".js-dark-toggle");
if (darkToggle) {
  darkToggle.addEventListener("click", function () {
    document.documentElement.classList.toggle("dark");
    localStorage.setItem(
      "darkMode",
      document.documentElement.classList.contains("dark")
    );
  });
  if (storageGet("darkMode") === "true") {
    document.documentElement.classList.add("dark");
  }
}

// A quick search started inside a library keeps its context: the result page is
// scoped to that library and the folder the user was looking at. That is the
// entry point for the search page's library/path filter chips.
function searchContextParams() {
  var match = window.location.pathname.match(/^\/libraries\/([^/]+)\/files(\/.*)?$/);
  if (!match) return null;
  var params = new URLSearchParams();
  params.set("search_repo_id", match[1]);
  var path = match[2] || "";
  try {
    path = decodeURIComponent(path);
  } catch (e) {
    // Keep the encoded form: the server will reject a malformed path rather than
    // treating it as a repository-absolute filter.
  }
  if (path && path !== "/") params.set("search_path", path);
  return params;
}

var searchInput = document.querySelector(".js-quick-search");
// The search page hides the global box; `/` should still focus the page's own
// command row there.
var pageSearchInput = document.querySelector(".js-search-input");
if (searchInput) {
  searchInput.addEventListener("keydown", function (e) {
    if (e.key === "Enter") {
      var q = searchInput.value.trim();
      if (!q) return;
      var params = new URLSearchParams({ q: q });
      var context = searchContextParams();
      if (context) {
        context.forEach(function (value, key) {
          params.set(key, value);
        });
      }
      window.location.href = "/search/?" + params.toString();
    }
  });
}

var searchFocused = false;
document.addEventListener("keydown", function (e) {
  var tag = (e.target && e.target.tagName) || "";
  var isInput = tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT";

  if (e.key === "/" && !isInput) {
    e.preventDefault();
    var target = searchInput || pageSearchInput;
    if (target) { target.focus(); target.select(); }
    return;
  }

  if (!isInput) {
    if (e.key === "g" && !searchFocused) {
      searchFocused = true;
      var navTimer = setTimeout(function () { searchFocused = false; }, 1000);
      document.addEventListener(
        "keydown",
        function navHandler(ev) {
          if (ev.key === "l") { clearTimeout(navTimer); searchFocused = false; window.location.href = "/libraries/"; }
          else if (ev.key === "s") { clearTimeout(navTimer); searchFocused = false; window.location.href = "/starred/"; }
          else if (ev.key === "t") { clearTimeout(navTimer); searchFocused = false; window.location.href = "/trash/"; }
          else if (ev.key === "a") { clearTimeout(navTimer); searchFocused = false; window.location.href = "/activities/"; }
          else if (ev.key === "p") { clearTimeout(navTimer); searchFocused = false; window.location.href = "/settings/profile/"; }
          else if (ev.key === "Escape") { clearTimeout(navTimer); searchFocused = false; }
          document.removeEventListener("keydown", navHandler);
        },
        { once: true }
      );
    }
  }
});

// The row is the source of truth for `data-starred` (right-panel.js reads it), so mirror the
// new state onto the owning row; otherwise starring then selecting shows a stale drawer.
function setStarState(btn, starred) {
  btn.dataset.starred = starred ? "true" : "false";
  btn.classList.toggle("on", starred);
  var svg = btn.querySelector("svg");
  if (svg) svg.setAttribute("fill", starred ? "currentColor" : "none");
  btn.title = starred ? __t('ui.unstar') : __t('ui.star');
  var row = btn.closest(".js-entry-row");
  if (row) {
    row.dataset.starred = starred ? "true" : "false";
    // Grid/gallery tiles keep their action chips visible while starred, so the state is readable
    // without hovering every tile.
    row.classList.toggle("starred", starred);
  }
}

document.addEventListener("click", async function (e) {
  const btn = e.target.closest("[data-toggle-star]");
  if (!btn) return;

  const repoId = btn.dataset.repoId;
  const path = btn.dataset.path;
  const currentlyStarred = btn.dataset.starred === "true";
  btn.disabled = true;

  try {
    if (currentlyStarred) {
      const url =
        "/api/v2.1/starred-items/?repo_id=" +
        encodeURIComponent(repoId) +
        "&path=" +
        encodeURIComponent(path);
      const res = await mutate(url, { method: "DELETE" });
      if (res && res.ok) setStarState(btn, false);
    } else {
      const res = await mutate("/api/v2.1/starred-items/", {
        body: { repo_id: repoId, path: path },
      });
      if (res && res.ok) setStarState(btn, true);
    }
  } catch (ignored) {
  } finally {
    btn.disabled = false;
  }
});

// GET /api2/account/info/ reports `usage` and `total` in bytes (`total` is -1/0 when unlimited),
// so the meter needs no server-side plumbing. The row is server-rendered and holds its space; this
// only fills the text and the bar width.
(function () {
  var textEl = document.getElementById("nf-storage-text");
  var barEl = document.getElementById("nf-storage-bar");
  if (!textEl || !barEl) return;
  fetch("/api2/account/info/", { headers: { Accept: "application/json" } })
    .then(function (r) { return r.ok ? r.json() : null; })
    .then(function (info) {
      if (!info || typeof info.usage !== "number") return;
      var total = typeof info.total === "number" ? info.total : -1;
      if (total > 0) {
        textEl.textContent =
          formatFileSize(info.usage) + " / " + formatFileSize(total);
        var pct = Math.max(0, Math.min(100, Math.round((info.usage / total) * 100)));
        barEl.style.width = pct + "%";
      } else {
        // Unlimited quota — usage only, no bar to fill.
        textEl.textContent = formatFileSize(info.usage);
      }
    })
    .catch(function () { /* leave the row blank rather than resizing it */ });
})();
