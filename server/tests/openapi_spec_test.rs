//! Pins the committed OpenAPI documents to the route table.
//!
//! `docs/public/openapi.json` and `openapi.zh.json` are generated from the
//! authored operation source in `docs/openapi/<locale>/` by
//! `docs/scripts/openapi/generate.mjs`. This test is the other half of that
//! contract: the operation set in the documents must equal
//! `capability::route_inventory()` (which `capability_coverage_test` already
//! pins to the router), the security requirements must match `required_access`,
//! and the English and Chinese documents must describe the same operations.
//!
//! Regenerate with `npm run --prefix docs openapi` after a route or source
//! section change.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use server::domain::capability::{RouteAccess, required_access};

const EN: &str = include_str!("../../docs/public/openapi.json");
const ZH: &str = include_str!("../../docs/public/openapi.zh.json");

/// `(method, path)` identity: literal segments lowercased, parameters wildcarded.
fn shape(method: &str, path: &str) -> String {
    let segments: Vec<String> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(|segment| {
            if segment.starts_with('{') && segment.ends_with('}') {
                "*".to_string()
            } else {
                segment.to_ascii_lowercase()
            }
        })
        .collect();
    format!("{} /{}", method.to_ascii_uppercase(), segments.join("/"))
}

/// Every operation in a document, keyed by its normalized identity.
fn operations(document: &Value) -> BTreeMap<String, &Value> {
    let mut out = BTreeMap::new();
    let paths = document["paths"]
        .as_object()
        .expect("the document has a paths object");
    for (path, item) in paths {
        for method in ["get", "post", "put", "delete", "patch"] {
            if let Some(operation) = item.get(method) {
                out.insert(shape(method, path), operation);
            }
        }
    }
    out
}

fn parsed(source: &str) -> Value {
    serde_json::from_str(source).expect("the committed document is valid JSON")
}

/// A concrete path for `required_access`: parameters become `x`.
fn concrete(path: &str) -> String {
    path.split('/')
        .map(|segment| {
            if segment.starts_with('{') && segment.ends_with('}') {
                "x"
            } else {
                segment
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn parameter_names(operation: &Value, location: &str) -> BTreeSet<String> {
    operation["parameters"]
        .as_array()
        .map(|parameters| {
            parameters
                .iter()
                .filter(|parameter| parameter["in"] == location)
                .filter_map(|parameter| parameter["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn template_parameters(path: &str) -> BTreeSet<String> {
    path.split('/')
        .filter(|segment| segment.starts_with('{') && segment.ends_with('}'))
        .map(|segment| segment[1..segment.len() - 1].to_string())
        .collect()
}

fn security_schemes(operation: &Value) -> BTreeSet<String> {
    operation["security"]
        .as_array()
        .map(|requirements| {
            requirements
                .iter()
                .flat_map(|requirement| requirement.as_object().into_iter().flatten())
                .map(|(name, _)| name.clone())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn the_documents_match_the_route_inventory() {
    let inventory: BTreeSet<String> = server::domain::capability::route_inventory()
        .map(|(method, path)| shape(method, path))
        .collect();
    for (label, source) in [("openapi.json", EN), ("openapi.zh.json", ZH)] {
        let document = parsed(source);
        let operations = operations(&document);
        let documented: BTreeSet<String> = operations.keys().cloned().collect();
        let missing: Vec<&String> = inventory.difference(&documented).collect();
        let extra: Vec<&String> = documented.difference(&inventory).collect();
        assert!(
            missing.is_empty(),
            "{label}: operations missing from the document: {missing:#?}"
        );
        assert!(
            extra.is_empty(),
            "{label}: documented operations that the route table does not classify: {extra:#?}"
        );
    }
}

#[test]
fn the_english_and_chinese_documents_describe_the_same_operations() {
    let en = parsed(EN);
    let zh = parsed(ZH);
    let en: BTreeSet<String> = operations(&en).keys().cloned().collect();
    let zh: BTreeSet<String> = operations(&zh).keys().cloned().collect();
    assert_eq!(
        en, zh,
        "the English and Chinese documents must describe the same operations"
    );
}

#[test]
fn every_operation_carries_the_fields_the_page_renders() {
    for (label, source) in [("openapi.json", EN), ("openapi.zh.json", ZH)] {
        let document = parsed(source);
        assert!(
            document["openapi"]
                .as_str()
                .is_some_and(|version| version.starts_with("3.1")),
            "{label}: must be an OpenAPI 3.1 document"
        );
        assert!(
            document["info"]["title"]
                .as_str()
                .is_some_and(|title| !title.is_empty()),
            "{label}: info.title is missing"
        );
        assert_eq!(
            document["info"]["version"].as_str(),
            Some(env!("CARGO_PKG_VERSION")),
            "{label}: info.version must match server/Cargo.toml"
        );
        assert!(
            document["servers"]
                .as_array()
                .is_some_and(|servers| !servers.is_empty()),
            "{label}: the playground needs at least one server entry"
        );

        let declared_tags: BTreeSet<String> = document["tags"]
            .as_array()
            .expect("tags array")
            .iter()
            .filter_map(|tag| tag["name"].as_str().map(str::to_string))
            .collect();
        let mut operation_ids = BTreeSet::new();

        for (path, item) in document["paths"].as_object().expect("paths").iter() {
            for method in ["get", "post", "put", "delete", "patch"] {
                let Some(operation) = item.get(method) else {
                    continue;
                };
                let where_ = format!("{label}: {}", shape(method, path));

                let summary = operation["summary"].as_str().unwrap_or_default();
                assert!(!summary.is_empty(), "{where_}: summary is missing");
                assert!(
                    operation["description"]
                        .as_str()
                        .is_some_and(|description| !description.is_empty()),
                    "{where_}: description is missing"
                );

                let operation_id = operation["operationId"].as_str().unwrap_or_default();
                assert!(!operation_id.is_empty(), "{where_}: operationId is missing");
                assert!(
                    operation_ids.insert(operation_id.to_string()),
                    "{where_}: duplicate operationId {operation_id}"
                );

                let tags = operation["tags"].as_array().expect("operation tags");
                assert!(!tags.is_empty(), "{where_}: tags are missing");
                for tag in tags {
                    let tag = tag.as_str().expect("tag string");
                    assert!(
                        declared_tags.contains(tag),
                        "{where_}: undeclared tag {tag}"
                    );
                }

                assert_eq!(
                    template_parameters(path),
                    parameter_names(operation, "path"),
                    "{where_}: path parameters do not match the template"
                );

                let responses = operation["responses"]
                    .as_object()
                    .expect("operation responses");
                assert!(
                    responses.keys().any(|code| {
                        code.len() == 3 && (code.starts_with('2') || code.starts_with('3'))
                    }),
                    "{where_}: no success response"
                );

                assert!(
                    operation["x-nanofile-try-it"].is_boolean(),
                    "{where_}: x-nanofile-try-it must be a boolean"
                );
            }
        }
    }
}

#[test]
fn the_security_requirements_match_the_route_table() {
    for (label, source) in [("openapi.json", EN), ("openapi.zh.json", ZH)] {
        let document = parsed(source);
        for (path, item) in document["paths"].as_object().expect("paths").iter() {
            for method in ["get", "post", "put", "delete", "patch"] {
                let Some(operation) = item.get(method) else {
                    continue;
                };
                let where_ = format!("{label}: {}", shape(method, path));
                let access = required_access(&method.to_ascii_uppercase(), &concrete(path))
                    .unwrap_or_else(|| {
                        panic!("{where_}: the route table does not classify this path")
                    });
                let schemes = security_schemes(operation);
                let declared = operation["x-nanofile-access"].as_str().unwrap_or_default();
                match access {
                    RouteAccess::Public => {
                        assert!(
                            schemes.is_empty(),
                            "{where_}: public route has security schemes"
                        );
                        assert_eq!(declared, "public", "{where_}: x-nanofile-access");
                    }
                    RouteAccess::SessionOnly => {
                        assert_eq!(
                            schemes,
                            BTreeSet::from(["sessionCookie".to_string()]),
                            "{where_}"
                        );
                        assert_eq!(declared, "session-only", "{where_}: x-nanofile-access");
                    }
                    RouteAccess::AnyAuthenticated | RouteAccess::Capability(_) => {
                        assert_eq!(
                            schemes,
                            BTreeSet::from(["bearerAuth".to_string()]),
                            "{where_}"
                        );
                        assert_eq!(declared, "capability", "{where_}: x-nanofile-access");
                    }
                }
            }
        }
    }
}
