//! Seafile `/api2/search/` compatibility: Pro filters, enrichment and the
//! reference server's error statuses.

use axum::http::StatusCode;
use serde_json::Value;

use crate::common::{self, TestFixture};

async fn search(f: &TestFixture, params: &str) -> (StatusCode, Value) {
    search_as(f, &f.api_token, params).await
}

async fn search_as(f: &TestFixture, token: &str, params: &str) -> (StatusCode, Value) {
    let resp = f
        .client
        .get(&format!("/api2/search/?{params}"), Some(token))
        .await;
    let status = resp.status();
    let body = resp.json().await.unwrap_or(Value::Null);
    (status, body)
}

async fn fixture_with_files() -> TestFixture {
    let f = TestFixture::new().await;
    let token = &f.api_token;
    assert_eq!(
        f.client
            .create_dir(token, &f.repo_id, "/docs")
            .await
            .status(),
        201
    );
    for (path, name, body) in [
        ("/", "alpha.txt", b"alpha content".as_slice()),
        ("/", "photo.png", b"\x89PNG\r\n\x1a\n".as_slice()),
        ("/docs", "alpha-note.md", b"note content".as_slice()),
    ] {
        assert_eq!(
            f.client
                .upload_file(token, &f.repo_id, path, name, body)
                .await
                .status(),
            200,
            "upload {path}/{name}"
        );
    }
    f
}

#[tokio::test]
async fn test_search_enrichment_and_permission() {
    let f = fixture_with_files().await;
    let (status, body) = search(&f, "q=alpha.txt&per_page=10&with_permission=true").await;
    assert_eq!(status, 200, "{body}");
    let hit = &body["results"][0];
    assert_eq!(hit["name"], "alpha.txt");
    assert_eq!(hit["repo_type"], "mine");
    assert_eq!(hit["repo_owner_email"], "test@example.com");
    assert_eq!(hit["repo_owner_contact_email"], "test@example.com");
    assert!(!hit["repo_owner_name"].as_str().unwrap().is_empty());
    assert_eq!(hit["permission"], "rw");
    assert_eq!(hit["thumbnail_url"], "");

    // Without the flag the permission field is absent, not null.
    let (status, body) = search(&f, "q=alpha.txt").await;
    assert_eq!(status, 200);
    assert!(body["results"][0].get("permission").is_none());

    // A still image advertises the thumbnail endpoint.
    let (status, body) = search(&f, "q=photo").await;
    assert_eq!(status, 200, "{body}");
    let url = body["results"][0]["thumbnail_url"].as_str().unwrap();
    assert!(
        url.contains("/thumbnail/") && url.contains("photo.png"),
        "unexpected thumbnail url: {url}"
    );
}

#[tokio::test]
async fn test_search_links_facets_and_thumbnail_size() {
    let f = fixture_with_files().await;

    let (status, body) = search(&f, "q=alpha&per_page=10").await;
    assert_eq!(status, 200, "{body}");
    let hits = body["results"].as_array().unwrap();
    let root = hits
        .iter()
        .find(|hit| hit["name"] == "alpha.txt")
        .expect("alpha.txt should be a hit");
    assert_eq!(
        root["open_url"],
        format!("/libraries/{}/files/alpha.txt", f.repo_id)
    );
    let crumbs = root["breadcrumbs"].as_array().unwrap();
    assert_eq!(crumbs.len(), 1, "a root file sits directly in the library");
    assert_eq!(crumbs[0]["name"], "test-repo");
    assert_eq!(crumbs[0]["url"], format!("/libraries/{}/files/", f.repo_id));

    // Facets count the full hit set, not only the returned page, and use the
    // filter rail's stable file-type order.
    assert_eq!(body["facets"]["libraries"].as_array().unwrap().len(), 1);
    assert_eq!(body["facets"]["libraries"][0]["repo_id"], f.repo_id);
    assert_eq!(body["facets"]["libraries"][0]["count"], 2);
    let text = body["facets"]["file_types"]
        .as_array()
        .unwrap()
        .iter()
        .find(|facet| facet["kind"] == "text")
        .unwrap();
    assert_eq!(text["count"], 2);
    assert_eq!(body["facets"]["file_types"].as_array().unwrap().len(), 6);

    // A nested file's breadcrumbs walk from the library root to its parent.
    let (status, body) = search(&f, "q=alpha-note").await;
    assert_eq!(status, 200, "{body}");
    let nested = &body["results"][0];
    assert_eq!(
        nested["open_url"],
        format!("/libraries/{}/files/docs/alpha-note.md", f.repo_id)
    );
    let crumbs = nested["breadcrumbs"].as_array().unwrap();
    assert_eq!(crumbs.len(), 2);
    assert_eq!(crumbs[1]["name"], "docs");
    assert_eq!(
        crumbs[1]["url"],
        format!("/libraries/{}/files/docs", f.repo_id)
    );

    // Search thumbnails ask for the large cache, not the 48px sidebar size.
    let (status, body) = search(&f, "q=photo").await;
    assert_eq!(status, 200, "{body}");
    let url = body["results"][0]["thumbnail_url"].as_str().unwrap();
    assert!(
        url.contains("/thumbnail/") && url.contains("size=640"),
        "unexpected thumbnail url: {url}"
    );
}

#[tokio::test]
async fn test_search_result_shape_and_sort() {
    let f = fixture_with_files().await;

    let (status, body) = search(&f, "q=alpha.txt").await;
    assert_eq!(status, 200, "{body}");
    let hit = &body["results"][0];
    assert_eq!(hit["match_type"], "filename");
    assert!(
        hit["name_highlight"]
            .as_str()
            .unwrap()
            .contains("<mark>alpha.txt</mark>"),
        "the name match should be highlighted: {hit}"
    );
    assert_eq!(body["total_capped"], false);

    // Newest-first ordering is applied across the full hit set.
    let (status, body) = search(&f, "q=alpha&sort=modified&per_page=10").await;
    assert_eq!(status, 200, "{body}");
    let mtimes: Vec<i64> = body["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|hit| hit["mtime"].as_i64())
        .collect();
    assert!(
        mtimes.windows(2).all(|pair| pair[0] >= pair[1]),
        "modified sort is out of order: {mtimes:?}"
    );

    let (status, _) = search(&f, "q=alpha&sort=bogus").await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn test_search_obj_type_and_path_filters() {
    let f = fixture_with_files().await;

    let (status, body) = search(&f, "q=docs&obj_type=dir").await;
    assert_eq!(status, 200, "{body}");
    let hits = body["results"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["is_dir"], true);

    let (status, body) = search(&f, "q=docs&obj_type=file").await;
    assert_eq!(status, 200);
    assert!(body["results"].as_array().unwrap().is_empty());

    let (status, plain) = search(&f, &format!("q=alpha&search_repo={}", f.repo_id)).await;
    assert_eq!(status, 200, "repo={} plain={plain}", f.repo_id);
    assert_eq!(
        plain["results"].as_array().unwrap().len(),
        2,
        "plain={plain}"
    );
    let (status, body) = search(
        &f,
        &format!("q=alpha&search_repo={}&search_path=/docs", f.repo_id),
    )
    .await;
    assert_eq!(status, 200, "repo={} plain={plain} path={body}", f.repo_id);
    let hits = body["results"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{body}");
    assert_eq!(hits[0]["fullpath"], "/docs/alpha-note.md");

    // search_path needs a single library.
    let (status, _) = search(&f, "q=alpha&search_repo=all&search_path=/docs").await;
    assert_eq!(status, 400);
    let (status, _) = search(
        &f,
        &format!("q=alpha&search_repo={}&search_path=/missing", f.repo_id),
    )
    .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn test_search_file_type_filters() {
    let f = fixture_with_files().await;

    let (status, body) = search(&f, "q=alpha&search_ftypes=text").await;
    assert_eq!(status, 200, "{body}");
    let names: Vec<&str> = body["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|hit| hit["name"].as_str())
        .collect();
    assert!(names.contains(&"alpha.txt"), "{names:?}");
    assert!(names.contains(&"alpha-note.md"), "{names:?}");

    let (status, body) = search(&f, "q=photo&search_ftypes=image").await;
    assert_eq!(status, 200);
    assert_eq!(body["results"].as_array().unwrap().len(), 1);

    let (status, body) = search(&f, "q=alpha&input_fexts=md").await;
    assert_eq!(status, 200);
    let names: Vec<&str> = body["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|hit| hit["name"].as_str())
        .collect();
    assert_eq!(names, vec!["alpha-note.md"]);

    let (status, _) = search(&f, "q=alpha&search_ftypes=bogus").await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn test_search_time_and_size_filters() {
    let f = fixture_with_files().await;

    // Every file is smaller than this, so no file (and no zero-size folder)
    // matches.
    let (status, body) = search(&f, "q=alpha.txt&size_from=999999999").await;
    assert_eq!(status, 200);
    assert!(body["results"].as_array().unwrap().is_empty());

    // Future timestamps match nothing.
    let (status, body) = search(&f, "q=alpha.txt&time_from=9999999999").await;
    assert_eq!(status, 200);
    assert!(body["results"].as_array().unwrap().is_empty());

    let (status, _) = search(&f, "q=alpha.txt&time_from=not-a-number").await;
    assert_eq!(status, 400);
    let (status, _) = search(&f, "q=alpha.txt&size_to=-1").await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn test_search_shared_scope_excludes_owned_libraries() {
    let f = fixture_with_files().await;

    // The owner also has a repo_members row from provisioning; "shared with me"
    // must not include the libraries they own.
    let (status, body) = search(&f, "q=alpha&search_repo=shared").await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body["results"].as_array().unwrap().is_empty(),
        "the owner's own libraries are not shared with them: {body}"
    );
    assert!(
        body["facets"]["libraries"].as_array().unwrap().is_empty(),
        "the library facet must be empty for shared-with-me: {body}"
    );

    // The same scope still finds a library actually granted to another user.
    let member_id =
        common::create_test_user(&f.server.db, "search-member@example.com", "password2").await;
    common::add_repo_member(&f.server.db, &f.repo_id, member_id, "r").await;
    let login = f
        .client
        .login("search-member@example.com", "password2")
        .await;
    assert_eq!(login.status(), 200);
    let token = login.json::<Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, body) = search_as(&f, &token, "q=alpha&search_repo=shared").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["results"].as_array().unwrap().len(), 2);

    let (status, body) = search_as(&f, &token, "q=alpha&search_repo=mine").await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body["results"].as_array().unwrap().is_empty(),
        "a member owns none of the fixture libraries: {body}"
    );
}

#[tokio::test]
async fn test_search_scope_and_error_statuses() {
    let f = fixture_with_files().await;

    let (status, body) = search(&f, "q=alpha&search_repo=mine").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["results"].as_array().unwrap().len(), 2);

    // No group shares exist; the accepted scope is empty, not an error.
    let (status, body) = search(&f, "q=alpha&search_repo=group").await;
    assert_eq!(status, 200);
    assert!(body["results"].as_array().unwrap().is_empty());

    // A missing library is 404, and a bad enum is 400.
    let (status, _) = search(&f, "q=alpha&search_repo=no-such-library").await;
    assert_eq!(status, 404);
    let (status, _) = search(&f, "q=alpha&obj_type=symlink").await;
    assert_eq!(status, 400);

    // Empty q is a valid empty response.
    let (status, body) = search(&f, "q=").await;
    assert_eq!(status, 200);
    assert_eq!(body["total"], 0);
    assert!(body["results"].as_array().unwrap().is_empty());
    assert_eq!(body["has_more"], false);
}

/// An empty `q` only skips the index query. Filter parsing and the library/path
/// checks run first, so invalid parameters answer exactly as they do with a
/// non-empty query instead of being hidden behind a 200 empty result.
#[tokio::test]
async fn test_empty_query_still_validates_filters_and_scope() {
    let f = fixture_with_files().await;

    for (params, expected) in [
        ("q=&obj_type=symlink", 400),
        ("q=&sort=bogus", 400),
        ("q=&search_ftypes=bogus", 400),
        ("q=&time_from=not-a-number", 400),
        ("q=&size_to=-1", 400),
        ("q=%20%20", 200),
        ("q=&obj_type=file&sort=modified", 200),
    ] {
        let (status, body) = search(&f, params).await;
        assert_eq!(status.as_u16(), expected, "{params}: {body}");
    }

    // The valid empty-query response keeps its empty shape.
    let (status, body) = search(&f, "q=&obj_type=file&sort=modified").await;
    assert_eq!(status, 200);
    assert_eq!(body["total"], 0);
    assert!(body["results"].as_array().unwrap().is_empty());
    assert_eq!(body["has_more"], false);
    assert_eq!(body["total_capped"], false);

    // Library and search_path validation apply to an empty q as well.
    let (status, _) = search(&f, "q=&search_repo=no-such-library").await;
    assert_eq!(status.as_u16(), 404);
    let (status, _) = search(&f, "q=&search_path=/docs").await;
    assert_eq!(status.as_u16(), 400, "search_path still needs one library");
    let (status, _) = search(
        &f,
        &format!("q=&search_repo={}&search_path=/missing", f.repo_id),
    )
    .await;
    assert_eq!(status.as_u16(), 404);
    let (status, body) = search(
        &f,
        &format!("q=&search_repo={}&search_path=/docs", f.repo_id),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert_eq!(body["total"], 0);
}

/// An empty q must spend the per-user search budget like any other search; it
/// used to short-circuit before the limiter and was effectively unmetered.
#[tokio::test]
async fn test_empty_query_is_rate_limited() {
    let server = common::TestServer::start_with_auth_config(|auth| {
        auth.search_max_per_minute = 2;
    })
    .await;
    let client = server.client();
    let user_id = common::create_test_user(&server.db, "searcher@example.com", "password123").await;
    assert!(user_id > 0);
    let login = client.login("searcher@example.com", "password123").await;
    assert_eq!(login.status(), 200);
    let token = login.json::<Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    for attempt in 0..2 {
        let resp = client.get("/api2/search/?q=", Some(&token)).await;
        assert_eq!(
            resp.status(),
            200,
            "empty-q search {attempt} should be within the budget"
        );
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["total"], 0);
    }
    let resp = client.get("/api2/search/?q=", Some(&token)).await;
    assert_eq!(
        resp.status(),
        429,
        "empty q must consume the search budget, not bypass the limiter"
    );

    // Invalid filters are still validated first (400, not 429).
    let resp = client
        .get("/api2/search/?q=&obj_type=symlink", Some(&token))
        .await;
    assert_eq!(resp.status(), 400);
}
