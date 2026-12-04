// utils — small shared browser helpers.

// HTML-escape for text content. Escapes `& < >` only, so it is safe to
// interpolate into text nodes / innerHTML text positions — NOT attributes.
export function escapeHtml(str) {
  var div = document.createElement("div");
  div.appendChild(document.createTextNode(neutraliseBidi(str)));
  return div.innerHTML;
}

// HTML-escape for attribute values. Also escapes single/double quotes, so it
// is safe to interpolate into double-quoted HTML attributes.
// localStorage can throw (blocked site data in some enterprise/privacy
// configurations). A throw from a module top level aborts the whole bundle, so
// every read/write goes through these wrappers instead.
export function storageGet(key) {
  try {
    return globalThis.localStorage.getItem(key);
  } catch (e) {
    return null;
  }
}

export function storageSet(key, value) {
  try {
    globalThis.localStorage.setItem(key, value);
  } catch (e) {
    // Storage is a preference, not a feature: losing it must not break the page.
  }
}

export function escapeAttr(str) {
  return neutraliseBidi(str)
    .replace(/&/g, "&amp;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

// Unicode bidirectional controls (embeddings, overrides, isolates) can make
// `invoice\u202Efdp.exe` display as `invoiceexe.pdf`. They have no place in a
// rendered name, so show their code point instead of letting them take effect.
// Keep this list aligned with `base/src/sanitize.rs` (BIDI_CONTROL_CHARS).
var BIDI_CONTROLS = /[\u202A-\u202E\u2066-\u2069]/g;

export function neutraliseBidi(str) {
  return String(str == null ? "" : str).replace(BIDI_CONTROLS, function (ch) {
    return "\\u{" + ch.charCodeAt(0).toString(16).toUpperCase().padStart(4, "0") + "}";
  });
}

export function getCookie(name) {
  var match = document.cookie.match("(^|;)\\s*" + name + "\\s*=\\s*([^;]+)");
  return match ? match.pop() : "";
}

// Encode a "/"-separated file path so each segment is URI-encoded while
// slashes are preserved. Used for /repos/{id}/files/{path} URLs.
export function encodeFilePath(path) {
  return String(path).split("/").map(encodeURIComponent).join("/");
}

// Extract the parent directory from a full file path: "/a/b/c" → "/a/b",
// "/a" → "/", "a" → "/".
export function parentDirOf(path) {
  var s = String(path);
  var slash = s.lastIndexOf("/");
  return slash <= 0 ? "/" : s.slice(0, slash);
}

// Strip surrounding double quotes from a value: "foo" → foo.
export function unquote(v) {
  return String(v).replace(/^"|"$/g, "");
}

// Validate a CSS color before interpolating it into a style attribute so a
// user-supplied tag color cannot inject CSS. Only hex is accepted.
export function safeColor(color, fallback) {
  var c = String(color || "");
  if (/^#[0-9a-fA-F]{3,8}$/.test(c)) return c;
  // Neutral mid grey: legible as a dot and as a 20%-alpha pill tint in either
  // theme, unlike the light grey it used to fall back to.
  return fallback || "#8f8f8f";
}
