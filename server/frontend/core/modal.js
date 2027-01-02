// modal — shared behaviour for every dialog in the app, both the `modal.html`
// macro (role="dialog") and the confirm dialog (role="alertdialog").
//
// The macro emits `data-backdrop-close="<name>"` on the overlay and
// `data-modal-card` on the inner card; clicking the backdrop (but not the card)
// closes the overlay. Modules register a cleanup function with
// registerModalClose() when hiding needs more than `classList.add("hidden")`.
//
// Accessibility contract, applied to any element with role="dialog" or
// role="alertdialog" when it becomes visible:
//   * focus moves into the dialog (first focusable control, or the card);
//   * Tab/Shift+Tab stay inside it;
//   * everything outside the dialog is `inert`, so pointer, keyboard and
//     assistive technology cannot reach the page behind it;
//   * Escape closes the dialog through its own close path (registered backdrop
//     handler, a close/cancel control, or plain hide);
//   * on close the background is restored and focus returns to the opener.
//
// Opening a dialog is still just removing `hidden` (or clearing display:none) in
// the page code; a MutationObserver notices the visibility change, so no page
// needs a second API call. The Escape/Tab listener is attached when the first
// dialog opens, which also lets a page's own Escape handler on a later-loaded
// bundle run first; if it already closed the dialog we leave it alone.

var backdropHandlers = {};

/** Register a named backdrop-close handler (called instead of the default hide). */
export function registerModalClose(name, fn) {
  backdropHandlers[name] = fn;
}

var FOCUSABLE = [
  "a[href]",
  "button:not([disabled])",
  "input:not([disabled]):not([type='hidden'])",
  "select:not([disabled])",
  "textarea:not([disabled])",
  "[tabindex]:not([tabindex='-1'])",
].join(",");

// Controls that close their dialog. The first match is clicked for Escape, which
// runs the page's own cleanup code the same way a user click would.
var CLOSE_CONTROLS = [
  ".js-rename-cancel",
  ".js-history-close",
  ".js-qp-close",
  ".js-edit-cancel",
  ".js-ul-edit-cancel",
  ".js-share-cancel",
  ".js-ul-cancel",
  ".js-confirm-cancel",
  "[data-action^='close-']",
  "[data-modal-close]",
].join(",");

// Stack of open dialogs: { dialog, opener, inerted: [{ el, hadInert }] }.
var activeDialogs = [];
var listening = false;

function isDialog(el) {
  if (!el || el.nodeType !== 1) return false;
  var role = el.getAttribute("role");
  return role === "dialog" || role === "alertdialog";
}

function isVisible(el) {
  if (!el || !el.isConnected) return false;
  if (el.classList.contains("hidden")) return false;
  if (el.hasAttribute("hidden")) return false;
  if (el.style && el.style.display === "none") return false;
  return true;
}

function focusablesWithin(dialog) {
  return Array.prototype.slice
    .call(dialog.querySelectorAll(FOCUSABLE))
    .filter(function (el) {
      if (el.disabled) return false;
      if (el.closest(".hidden, [hidden], [inert]")) return false;
      if (el.getAttribute("aria-hidden") === "true") return false;
      return true;
    });
}

function focusFirst(dialog) {
  var target = dialog.querySelector("[autofocus]");
  if (!target || target.disabled || target.closest(".hidden")) {
    target = focusablesWithin(dialog)[0];
  }
  if (!target) {
    target = dialog.querySelector("[data-modal-card]") || dialog;
    if (!target.hasAttribute("tabindex")) {
      target.setAttribute("tabindex", "-1");
      target.dataset.nfModalTabindex = "added";
    }
  }
  try {
    target.focus({ preventScroll: true });
  } catch (_) {
    target.focus();
  }
}

// Make every sibling branch around the dialog `inert`, walking up to <body>.
// Each changed element is recorded with its prior state so closing one dialog
// never clears an `inert` that another still-open dialog (or the page) owns.
function setBackgroundInert(dialog) {
  var changed = [];
  var child = dialog;
  while (child && child !== document.body && child.parentElement) {
    var parent = child.parentElement;
    Array.prototype.forEach.call(parent.children, function (sibling) {
      if (sibling === child) return;
      if (sibling.tagName === "SCRIPT" || sibling.tagName === "STYLE") return;
      var hadInert = sibling.hasAttribute("inert");
      if (!hadInert) sibling.setAttribute("inert", "");
      changed.push({ el: sibling, hadInert: hadInert });
    });
    child = parent;
  }
  return changed;
}

function activate(dialog) {
  if (activeDialogs.some(function (state) { return state.dialog === dialog; })) return;
  var opener = document.activeElement;
  var inerted = setBackgroundInert(dialog);
  activeDialogs.push({ dialog: dialog, opener: opener, inerted: inerted });
  focusFirst(dialog);
  ensureKeyListener();
}

function deactivate(dialog) {
  var index = -1;
  for (var i = 0; i < activeDialogs.length; i++) {
    if (activeDialogs[i].dialog === dialog) { index = i; break; }
  }
  if (index === -1) return;
  var state = activeDialogs.splice(index, 1)[0];
  state.inerted.forEach(function (entry) {
    if (!entry.hadInert) entry.el.removeAttribute("inert");
  });
  if (state.dialog.dataset) delete state.dialog.dataset.nfModalActive;

  // Return focus to the opener unless it is gone or now inert; otherwise fall
  // back to whatever dialog is still open underneath.
  var target = state.opener;
  if (
    target &&
    target.isConnected &&
    typeof target.focus === "function" &&
    !(target.closest && target.closest("[inert]"))
  ) {
    try {
      target.focus({ preventScroll: true });
      return;
    } catch (_) {
      // Fall through to the remaining dialog.
    }
  }
  var top = activeDialogs[activeDialogs.length - 1];
  if (top) focusFirst(top.dialog);
}

function syncDialogs() {
  // Close dialogs that are hidden or gone.
  activeDialogs.slice().forEach(function (state) {
    if (!isVisible(state.dialog)) deactivate(state.dialog);
  });
  // Activate every dialog that is now visible, in document order (the last one
  // in an open-in-one-task batch ends up with focus).
  Array.prototype.forEach.call(
    document.querySelectorAll("[role='dialog'], [role='alertdialog']"),
    function (dialog) {
      if (isVisible(dialog)) activate(dialog);
    }
  );
}

function closeDialog(dialog) {
  var name = dialog.getAttribute("data-backdrop-close");
  if (name && backdropHandlers[name]) {
    backdropHandlers[name]();
    return;
  }
  var closer = dialog.querySelector(CLOSE_CONTROLS);
  if (closer) {
    closer.click();
    return;
  }
  dialog.classList.add("hidden");
  try {
    dialog.dispatchEvent(new CustomEvent("nanofile:modal-closed", { bubbles: true }));
  } catch (_) {
    // Older engines without CustomEvent still get the plain hide above.
  }
}

function topDialog() {
  // The topmost dialog is the last one activated that is still visible.
  for (var i = activeDialogs.length - 1; i >= 0; i--) {
    if (isVisible(activeDialogs[i].dialog)) return activeDialogs[i].dialog;
  }
  return null;
}

function trapTab(event, dialog) {
  var nodes = focusablesWithin(dialog);
  if (nodes.length === 0) {
    event.preventDefault();
    focusFirst(dialog);
    return;
  }
  var first = nodes[0];
  var last = nodes[nodes.length - 1];
  var active = document.activeElement;
  if (!dialog.contains(active)) {
    event.preventDefault();
    (event.shiftKey ? last : first).focus();
    return;
  }
  if (event.shiftKey && active === first) {
    event.preventDefault();
    last.focus();
  } else if (!event.shiftKey && active === last) {
    event.preventDefault();
    first.focus();
  }
}

function onKeydown(event) {
  if (event.key === "Escape") {
    var dialog = topDialog();
    if (!dialog) return;
    // A page-level Escape handler registered before this listener (or an input
    // handler that consumed the key) has already done its work.
    if (event.defaultPrevented) return;
    if (!isVisible(dialog)) return;
    event.preventDefault();
    closeDialog(dialog);
    return;
  }
  if (event.key === "Tab") {
    var top = topDialog();
    if (top) trapTab(event, top);
  }
}

function ensureKeyListener() {
  if (listening) return;
  listening = true;
  document.addEventListener("keydown", onKeydown);
}

var observer = null;

function start() {
  if (observer) return;
  observer = new MutationObserver(function (mutations) {
    // Only visibility toggles on a dialog itself matter; a file list refreshing
    // behind a dialog must not re-run the scan.
    var relevant = mutations.some(function (mutation) {
      return (
        mutation.type === "attributes" &&
        isDialog(mutation.target) &&
        (mutation.attributeName === "class" ||
          mutation.attributeName === "style" ||
          mutation.attributeName === "hidden")
      );
    });
    if (relevant) syncDialogs();
  });
  observer.observe(document.body, {
    subtree: true,
    attributes: true,
    attributeFilter: ["class", "style", "hidden"],
  });
  // A dialog rendered visible on the server (none today) is still picked up.
  syncDialogs();
}

if (typeof document !== "undefined") {
  document.addEventListener("click", function (e) {
    var overlay = e.target.closest("[data-backdrop-close]");
    if (!overlay || e.target !== overlay) return;
    var name = overlay.dataset.backdropClose;
    var fn = backdropHandlers[name];
    if (fn) fn();
    else overlay.classList.add("hidden");
  });

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", start, { once: true });
  } else {
    start();
  }
}
