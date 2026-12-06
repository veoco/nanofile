//! Keep the API reference honest.
//!
//! The OpenAPI document is authored in `docs/openapi/<locale>/*.md`, one section
//! per operation; `docs/scripts/openapi/generate.mjs` turns it into
//! `docs/public/openapi.json` (and the Chinese mirror). This test is the Rust
//! half of that contract:
//!
//! * every classified route has a source section, and no section invents an
//!   `/api/` route;
//! * the English and Chinese source trees describe the same endpoints;
//! * the pages that stay published under `docs/reference/api/` keep documenting
//!   the surfaces the OpenAPI document does not cover (the token transfer URLs);
//! * a published page has exactly one level-one heading, and every operation
//!   page it links to exists in the committed document.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use server::domain::capability::Capability;

/// `(method, normalized path)`.
type Route = (String, String);

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the server crate lives in the repository root")
        .to_path_buf()
}

fn read_pages(dir: &Path) -> BTreeMap<String, String> {
    let mut pages = BTreeMap::new();
    for entry in fs::read_dir(dir).expect("the directory exists") {
        let path = entry.expect("readable directory entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .expect("a UTF-8 page name")
            .to_string();
        let text = fs::read_to_string(&path).expect("readable UTF-8 page");
        pages.insert(name, text);
    }
    assert!(!pages.is_empty(), "no pages found in {}", dir.display());
    pages
}

/// `docs/openapi/<locale>`: the authored operation source.
fn sources(locale: &str) -> BTreeMap<String, String> {
    let locale = if locale == "zh" { "zh" } else { "en" };
    let dir = repo_root().join("docs").join("openapi").join(locale);
    read_pages(&dir)
}

/// `docs/reference/api`: the pages that stay published.
fn published(locale: &str) -> BTreeMap<String, String> {
    let dir = repo_root()
        .join("docs")
        .join(locale)
        .join("reference")
        .join("api");
    read_pages(&dir)
}

/// The committed OpenAPI document's operation ids.
fn operation_ids(document: &str) -> BTreeSet<String> {
    let document: Value = serde_json::from_str(document).expect("the document is valid JSON");
    let mut ids = BTreeSet::new();
    for item in document["paths"]
        .as_object()
        .expect("the document has a paths object")
        .values()
    {
        for operation in item.as_object().expect("a path item").values() {
            if let Some(id) = operation["operationId"].as_str() {
                ids.insert(id.to_string());
            }
        }
    }
    ids
}

/// `/a/{b}/` → `/a/{b}`; `{*path}` and `{path}` compare equal; the query and
/// trailing slash are not part of the route identity.
fn normalize_path(path: &str) -> String {
    let path = path.split('?').next().unwrap_or(path);
    let path = path.replace("{*", "{");
    let path = path.trim_end_matches('/');
    if path.is_empty() {
        "/".to_string()
    } else {
        path.to_string()
    }
}

/// Standalone marker lines: `` `GET /api2/repos/` ``.
fn markers(text: &str) -> BTreeSet<Route> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            let inner = line.strip_prefix('`')?.strip_suffix('`')?;
            let (method, path) = inner.split_once(' ')?;
            if !matches!(method, "GET" | "POST" | "PUT" | "DELETE" | "PATCH") {
                return None;
            }
            if !path.starts_with('/') {
                return None;
            }
            Some((method.to_string(), normalize_path(path)))
        })
        .collect()
}

/// Every `(/reference/api/operations/<id>)` link in a page, per locale prefix.
fn operation_links(text: &str, locale: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("](") {
        let after = &rest[start + 2..];
        let Some(end) = after.find(')') else { break };
        let target = &after[..end];
        rest = &after[end..];
        let target = if locale == "zh" {
            target.strip_prefix("/zh").unwrap_or("")
        } else {
            target
        };
        let Some(id) = target.strip_prefix("/reference/api/operations/") else {
            continue;
        };
        if !id.is_empty() && !id.contains('#') {
            out.push(id.to_string());
        }
    }
    out
}

#[test]
fn every_classified_route_is_documented() {
    let documented: BTreeSet<Route> = sources("en")
        .values()
        .flat_map(|text| markers(text))
        .collect();
    let mut missing: Vec<Route> = Vec::new();
    for (method, pattern) in server::domain::capability::route_inventory() {
        let route = (method.to_string(), normalize_path(pattern));
        if !documented.contains(&route) {
            missing.push(route);
        }
    }
    assert!(
        missing.is_empty(),
        "these classified routes have no section in docs/openapi/en: {missing:?}"
    );
}

#[test]
fn documented_api_routes_exist() {
    let routes: BTreeSet<Route> = server::domain::capability::route_inventory()
        .map(|(m, p)| (m.to_string(), normalize_path(p)))
        .collect();
    let mut invented: BTreeSet<Route> = BTreeSet::new();
    for (source_locale, published_locale) in [("en", ""), ("zh", "zh")] {
        let source = sources(source_locale);
        let published_pages = published(published_locale);
        // The comparison page names official operations that are not our routes.
        let pages: Vec<(&String, &String)> = source
            .iter()
            .chain(
                published_pages
                    .iter()
                    .filter(|(name, _)| *name != "compatibility"),
            )
            .collect();
        for (name, text) in pages {
            for route in markers(text) {
                // `/api/` (the Nanofile namespace) and `/api/v2.1/` both start
                // with `/api/`, so one check covers all three prefixes.
                let is_api = route.1.starts_with("/api2/")
                    || route.1.starts_with("/api/v2.1/")
                    || route.1.starts_with("/api/");
                if is_api && !routes.contains(&route) {
                    invented.insert(route.clone());
                    eprintln!("{source_locale}/{name}: {route:?}");
                }
            }
        }
    }
    assert!(
        invented.is_empty(),
        "these endpoints are documented but are not classified routes: {invented:?}"
    );
}

#[test]
fn english_and_chinese_sources_describe_the_same_endpoints() {
    let en = sources("en");
    let zh = sources("zh");
    let en_pages: BTreeSet<&str> = en.keys().map(String::as_str).collect();
    let zh_pages: BTreeSet<&str> = zh.keys().map(String::as_str).collect();
    assert_eq!(
        en_pages, zh_pages,
        "the English and Chinese operation source must contain the same pages"
    );
    for (name, en_text) in &en {
        let zh_text = zh.get(name).expect("parity was asserted above");
        assert_eq!(
            markers(en_text),
            markers(zh_text),
            "{name}.md: the English and Chinese sources must carry the same endpoint markers"
        );
    }
}

#[test]
fn transfer_endpoints_are_documented() {
    // These routes are served by the root fileserver surface rather than by the
    // classified `/api2/`/`/api/v2.1/` namespaces, so `route_inventory()` cannot
    // see them and the OpenAPI document does not carry them. They are the URLs
    // the API hands out, so a published page must keep documenting them.
    let expected: &[(&str, &str)] = &[
        ("GET", "/blks/{token}/{block_id}"),
        ("GET", "/files/{token}/{filename}"),
        ("GET", "/zip/{token}"),
        ("GET", "/avatar/render_primary/{email}/{size}/"),
        ("POST", "/upload-api/{token}"),
        ("POST", "/upload-aj/{token}"),
        ("POST", "/update-api/{token}"),
        ("POST", "/update-aj/{token}"),
        ("POST", "/upload-blks-api/{token}"),
        ("POST", "/upload-raw-blks-api/{token}"),
        ("POST", "/update-blks-api/{token}"),
    ];
    let documented: BTreeSet<Route> = published("")
        .values()
        .flat_map(|text| markers(text))
        .collect();
    let missing: Vec<Route> = expected
        .iter()
        .map(|(m, p)| (m.to_string(), normalize_path(p)))
        .filter(|route| !documented.contains(route))
        .collect();
    assert!(
        missing.is_empty(),
        "these transfer endpoints lost their documentation: {missing:?}"
    );
}

#[test]
fn every_published_page_links_to_existing_operations() {
    for locale in ["", "zh"] {
        let document = if locale == "zh" {
            opendocument_zh()
        } else {
            opendocument_en()
        };
        let ids = operation_ids(&document);
        let mut dangling: BTreeSet<String> = BTreeSet::new();
        for (name, text) in published(locale) {
            for id in operation_links(&text, locale) {
                if !ids.contains(&id) {
                    dangling.insert(format!("{locale}/{name}: {id}"));
                }
            }
        }
        assert!(
            dangling.is_empty(),
            "these operation links name no operation in the committed document: {dangling:?}"
        );
    }
}

fn opendocument_en() -> String {
    fs::read_to_string(repo_root().join("docs/public/openapi.json"))
        .expect("the committed English document exists")
}

fn opendocument_zh() -> String {
    fs::read_to_string(repo_root().join("docs/public/openapi.zh.json"))
        .expect("the committed Chinese document exists")
}

/// The page body: everything after a leading YAML frontmatter block.
fn page_body(text: &str) -> impl Iterator<Item = &str> {
    let lines: Vec<&str> = text.lines().collect();
    let body_start = if lines.first().is_some_and(|line| line.trim() == "---") {
        lines
            .iter()
            .skip(1)
            .position(|line| line.trim() == "---")
            .map(|end| end + 2)
            .unwrap_or(0)
    } else {
        0
    };
    lines.into_iter().skip(body_start)
}

#[test]
fn every_published_page_has_a_single_title() {
    // The page body stays body text: one level-one heading, at the top, per
    // published page. Lines in fenced code blocks are ignored so a `#` comment
    // cannot trip this, and a leading YAML frontmatter block is not body text.
    for locale in ["", "zh"] {
        for (name, text) in published(locale) {
            let body: Vec<&str> = page_body(&text).collect();
            let title = body
                .iter()
                .find(|line| !line.trim().is_empty())
                .unwrap_or_else(|| panic!("{locale}/{name}.md is empty"));
            assert!(
                title.starts_with("# "),
                "{locale}/{name}.md must open with its level-one heading"
            );
            let mut fenced = false;
            let mut extra = Vec::new();
            for line in &body {
                if line.trim_start().starts_with("```") {
                    fenced = !fenced;
                    continue;
                }
                if !fenced && *line != *title && line.starts_with("# ") {
                    extra.push(line.to_string());
                }
            }
            assert!(
                extra.is_empty(),
                "{locale}/{name}.md has level-one headings beyond its title: {extra:?}"
            );
        }
    }
}

/// The backticked capability ids inside the capability table.
fn documented_capabilities(text: &str, heading: &str) -> BTreeSet<String> {
    let start = text.find(heading).expect("capability heading");
    let rest = &text[start + heading.len()..];
    let end = rest.find("\n### ").unwrap_or(rest.len());
    let mut ids = BTreeSet::new();
    for (index, part) in rest[..end].split('`').enumerate() {
        if index % 2 == 0 {
            continue;
        }
        let id = part.trim();
        if id.contains('.')
            && !id.contains(' ')
            && id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '.' || c == '_')
        {
            ids.insert(id.to_string());
        }
    }
    ids
}

#[test]
fn both_capability_tables_match_the_catalog() {
    let expected: BTreeSet<String> = Capability::ALL
        .iter()
        .map(|capability| capability.id().to_string())
        .collect();
    for (locale, heading) in [
        ("en", "### Capabilities {#capabilities}"),
        ("zh", "### 能力 {#capabilities}"),
    ] {
        let path = repo_root().join(if locale == "zh" {
            "docs/zh/reference/api/authentication.md"
        } else {
            "docs/reference/api/authentication.md"
        });
        let text = fs::read_to_string(&path).expect("readable authentication page");
        assert_eq!(
            documented_capabilities(&text, heading),
            expected,
            "{locale} capability table drifted from the catalog"
        );
    }
}

/// Every English operation source names the code it documents in a `Source:`
/// line above the first `##` section. The generator ignores that line, so only
/// this test keeps the convention from rotting when handlers move; the Chinese
/// mirror must not repeat it, because the paths are identical in both locales.
#[test]
fn english_sources_name_the_code_they_document() {
    let english = sources("en");
    for (name, text) in &english {
        assert!(
            text.lines()
                .take_while(|line| !line.starts_with("## "))
                .any(|line| line.trim_start().starts_with("Source:")),
            "docs/openapi/en/{name}.md has no `Source:` line above its first section"
        );
    }
    let chinese = sources("zh");
    for (name, text) in &chinese {
        assert!(
            !text
                .lines()
                .take_while(|line| !line.starts_with("## "))
                .any(|line| line.trim_start().starts_with("Source:")),
            "docs/openapi/zh/{name}.md repeats the English `Source:` line"
        );
    }
}
