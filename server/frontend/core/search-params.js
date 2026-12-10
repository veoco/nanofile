// search-params — translate the search page's filter names into the query
// names `/api2/search/` understands.
//
// The page URL carries user-facing presets (`search_repo_id`, `time_range`,
// `size_range`) because those survive as readable, shareable links. The JSON
// endpoint takes the lower-level names (`search_repo`, `time_from`, `size_to`)
// that the desktop client and the Seafile API use. In-place filter refreshes
// therefore have to translate between the two: sending the page names directly
// silently ignored the library, time and size filters.
//
// The server applies the same presets in `service::fs::search_filters`, so these
// numbers must stay in step with it.

export var TIME_RANGE_SECONDS = {
  day: 24 * 60 * 60,
  week: 7 * 24 * 60 * 60,
  month: 30 * 24 * 60 * 60,
  year: 365 * 24 * 60 * 60,
};

/** Inclusive byte bounds, matching `size_range_to_bounds` on the server. */
export var SIZE_RANGE_BOUNDS = {
  small: [null, 1024 * 1024],
  medium: [1024 * 1024, 10 * 1024 * 1024],
  large: [10 * 1024 * 1024, null],
};

/**
 * Build the `/api2/search/` query for a page-level filter set.
 *
 * Returns a new `URLSearchParams`; the page's own URL parameters are left
 * untouched. `nowSeconds` is injectable so the time presets can be tested
 * without freezing the clock.
 */
export function apiSearchParams(params, nowSeconds) {
  var api = new URLSearchParams(params);
  api.delete("page");

  // A concrete library is sent as `search_repo` (the API has no
  // `search_repo_id`); the library scope keywords use the same field.
  var repoId = api.get("search_repo_id");
  api.delete("search_repo_id");
  if (repoId) api.set("search_repo", repoId);

  var timeRange = api.get("time_range") || "";
  api.delete("time_range");
  var seconds = Object.prototype.hasOwnProperty.call(TIME_RANGE_SECONDS, timeRange)
    ? TIME_RANGE_SECONDS[timeRange]
    : 0;
  if (seconds) {
    var now = nowSeconds == null ? Math.floor(Date.now() / 1000) : nowSeconds;
    api.set("time_from", String(now - seconds));
  }

  var sizeRange = api.get("size_range") || "";
  api.delete("size_range");
  var bounds = Object.prototype.hasOwnProperty.call(SIZE_RANGE_BOUNDS, sizeRange)
    ? SIZE_RANGE_BOUNDS[sizeRange]
    : null;
  if (bounds) {
    if (bounds[0] !== null) api.set("size_from", String(bounds[0]));
    if (bounds[1] !== null) api.set("size_to", String(bounds[1]));
  }

  return api;
}
