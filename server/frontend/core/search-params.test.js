import { test } from "node:test";
import assert from "node:assert/strict";
import { apiSearchParams } from "./search-params.js";

var NOW = 1_800_000_000;

function build(values) {
  return new URLSearchParams(values);
}

test("a library id becomes search_repo and never leaks search_repo_id", () => {
  var api = apiSearchParams(build({ q: "alpha", search_repo_id: "repo-1" }), NOW);
  assert.equal(api.get("q"), "alpha");
  assert.equal(api.get("search_repo"), "repo-1");
  assert.equal(api.has("search_repo_id"), false);
});

test("a library scope keyword stays on search_repo", () => {
  var api = apiSearchParams(build({ q: "alpha", search_repo: "mine" }), NOW);
  assert.equal(api.get("search_repo"), "mine");
});

test("time presets become an epoch lower bound", () => {
  var cases = {
    day: 24 * 60 * 60,
    week: 7 * 24 * 60 * 60,
    month: 30 * 24 * 60 * 60,
    year: 365 * 24 * 60 * 60,
  };
  for (var name of Object.keys(cases)) {
    var api = apiSearchParams(build({ q: "alpha", time_range: name }), NOW);
    assert.equal(api.get("time_from"), String(NOW - cases[name]), name);
    assert.equal(api.has("time_range"), false, name);
  }
});

test("an unknown time preset is dropped rather than guessed", () => {
  for (var value of ["forever", "toString", "__proto__"]) {
    var api = apiSearchParams(build({ q: "alpha", time_range: value }), NOW);
    assert.equal(api.has("time_from"), false, value);
    assert.equal(api.has("time_range"), false, value);
  }
});

test("an unknown size preset is dropped rather than inherited from Object", () => {
  for (var value of ["huge", "constructor", "__proto__"]) {
    var api = apiSearchParams(build({ q: "alpha", size_range: value }), NOW);
    assert.equal(api.has("size_from"), false, value);
    assert.equal(api.has("size_to"), false, value);
  }
});

test("size presets become byte bounds", () => {
  var small = apiSearchParams(build({ q: "alpha", size_range: "small" }), NOW);
  assert.equal(small.get("size_to"), String(1024 * 1024));
  assert.equal(small.has("size_from"), false);

  var medium = apiSearchParams(build({ q: "alpha", size_range: "medium" }), NOW);
  assert.equal(medium.get("size_from"), String(1024 * 1024));
  assert.equal(medium.get("size_to"), String(10 * 1024 * 1024));

  var large = apiSearchParams(build({ q: "alpha", size_range: "large" }), NOW);
  assert.equal(large.get("size_from"), String(10 * 1024 * 1024));
  assert.equal(large.has("size_to"), false);
});

test("size, object type, extension, filename-only and sort are preserved", () => {
  var api = apiSearchParams(
    build({
      q: "alpha",
      search_path: "/docs",
      obj_type: "file",
      search_ftypes: "text",
      input_fexts: "md,pdf",
      search_filename_only: "true",
      sort: "modified",
      page: "3",
    }),
    NOW,
  );
  assert.equal(api.get("search_path"), "/docs");
  assert.equal(api.get("obj_type"), "file");
  assert.equal(api.get("search_ftypes"), "text");
  assert.equal(api.get("input_fexts"), "md,pdf");
  assert.equal(api.get("search_filename_only"), "true");
  assert.equal(api.get("sort"), "modified");
  assert.equal(api.has("page"), false);
});

test("the clock defaults to now only when a time preset needs it", () => {
  var before = Math.floor(Date.now() / 1000);
  var api = apiSearchParams(build({ q: "alpha", time_range: "day" }));
  var after = Math.floor(Date.now() / 1000);
  var from = Number(api.get("time_from"));
  assert.ok(from >= before - 24 * 60 * 60);
  assert.ok(from <= after - 24 * 60 * 60);
});
