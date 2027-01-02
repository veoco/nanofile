use crate::common;

use common::TestFixture;
use sea_orm::{ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait, QueryFilter, Statement};

#[tokio::test]
async fn test_thumbnail_not_found() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "test.txt", b"hello")
        .await;
    assert!(resp.status().is_success());

    let resp = f
        .client
        .get(
            &format!("/api2/repos/{}/thumbnail/?p=/test.txt&size=48", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn test_thumbnail_unauthorized() {
    let server = common::TestServer::start().await;
    let client = server.client();
    let resp = client
        .get("/api2/repos/some-repo/thumbnail/?p=/f.txt&size=48", None)
        .await;
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn test_thumbnail_directory_returns_400() {
    let f = TestFixture::new().await;

    let resp = f.client.create_dir(&f.api_token, &f.repo_id, "/pics").await;
    assert!(resp.status().is_success());

    let resp = f
        .client
        .get(
            &format!("/api2/repos/{}/thumbnail/?p=/pics&size=48", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 400);
}

/// Security: absurd thumbnail sizes must be rejected up-front, not passed to
/// the image decoder (which would allocate size×size×bytes and OOM the process).
#[tokio::test]
async fn test_thumbnail_oversized_size_rejected() {
    let f = TestFixture::new().await;

    let resp = f
        .client
        .get(
            &format!(
                "/api2/repos/{}/thumbnail/?p=/test.txt&size=100000",
                f.repo_id
            ),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 400);
}

/// The requested size is snapped to the retained set after the oversize check: a
/// caller cannot create one cache entry (and one decode or worker child) per
/// integer, and only the sizes the UI requests are ever materialised. Zero gets the
/// smallest entry rather than a zero-pixel image.
#[tokio::test]
async fn test_thumbnail_size_is_snapped_to_the_retained_set() {
    let f = TestFixture::new().await;

    // Large enough that both retained sizes are visible in the reply's dimensions.
    let png = png_bytes(&image::DynamicImage::ImageRgb8(
        image::RgbImage::from_pixel(800, 800, image::Rgb([20, 40, 60])),
    ));
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "big.png", &png)
        .await;
    assert!(resp.status().is_success());

    // Requested → the retained size that is generated and served.
    for (requested, retained) in [(0, 48), (100, 640), (1024, 640)] {
        let resp = f
            .client
            .get(
                &format!(
                    "/api2/repos/{}/thumbnail/?p=/big.png&size={requested}",
                    f.repo_id
                ),
                Some(&f.api_token),
            )
            .await;
        assert_eq!(resp.status(), 200, "size={requested}");
        let data = resp.bytes().await.expect("bytes");
        let decoded = image::load_from_memory(&data).expect("the reply is an image");
        assert_eq!(
            (decoded.width(), decoded.height()),
            (retained, retained),
            "size={requested} must be served as the {retained} entry"
        );
    }

    // The cache holds the retained sizes and no row for the requested numbers.
    let db = &*f.server.db;
    let mut sizes: Vec<i32> = infra::entity::thumbnail::Entity::find()
        .filter(infra::entity::thumbnail::Column::RepoId.eq(&f.repo_id))
        .filter(infra::entity::thumbnail::Column::Path.eq("/big.png"))
        .all(db)
        .await
        .expect("thumbnail rows")
        .into_iter()
        .map(|row| row.size)
        .collect();
    sizes.sort_unstable();
    assert_eq!(sizes, vec![48, 640], "only retained sizes may be cached");
}

/// TIFF (the newly added in-process image format) thumbnails are served as
/// JPEG: the pixels are opaque, and JPEG costs ~7x fewer bytes than PNG for
/// photographic content.
#[tokio::test]
async fn test_tiff_thumbnail_generated() {
    let f = TestFixture::new().await;

    let mut img = image::RgbaImage::new(32, 32);
    for p in img.pixels_mut() {
        *p = image::Rgba([1u8, 2, 3, 255]);
    }
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Tiff)
        .expect("TIFF encode failed");

    let resp = f
        .client
        .upload_file(
            &f.api_token,
            &f.repo_id,
            "/",
            "photo.tiff",
            &buf.into_inner(),
        )
        .await;
    assert!(resp.status().is_success());

    let resp = f
        .client
        .get(
            &format!("/api2/repos/{}/thumbnail/?p=/photo.tiff&size=48", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok());
    assert_eq!(ct, Some("image/jpeg"));
    // The bytes really are a JPEG (SOI marker), not a PNG with a JPEG label.
    let body = resp.bytes().await.unwrap();
    assert_eq!(&body[..2], &[0xFF, 0xD8], "served body is not a JPEG");
}

/// Encode an image as PNG bytes for upload.
fn png_bytes(img: &image::DynamicImage) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png)
        .expect("PNG encode failed");
    buf.into_inner()
}

/// The container follows the pixels, and the choice is part of the cache
/// entry: an opaque image is served as JPEG with a `.jpg` cache file, while an
/// image that actually uses transparency stays PNG. Both repeat requests are
/// served from the cache with the same validator, so the format must have been
/// persisted rather than re-derived by decoding again.
#[tokio::test]
async fn test_thumbnail_container_follows_pixels_and_is_cached() {
    let f = TestFixture::new().await;

    // Opaque pixels in an RGB PNG → JPEG. Fully transparent RGBA → PNG.
    let opaque = png_bytes(&image::DynamicImage::ImageRgb8(
        image::RgbImage::from_pixel(32, 32, image::Rgb([10, 120, 200])),
    ));
    let transparent = png_bytes(&image::DynamicImage::ImageRgba8(image::RgbaImage::new(
        32, 32,
    )));

    let cache_dir = f
        .server
        .block_dir
        .parent()
        .expect("block dir has a parent")
        .join("thumbnails")
        .join(infra::crypto::fs_id::sha1_hex(f.repo_id.as_bytes()));

    let read_names = || -> Vec<String> {
        std::fs::read_dir(&cache_dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    };

    for (name, bytes, want_mime, want_db, want_ext, other_ext) in [
        ("opaque.png", &opaque, "image/jpeg", "jpeg", "jpg", "png"),
        ("alpha.png", &transparent, "image/png", "png", "png", "jpg"),
    ] {
        let before = read_names();
        let resp = f
            .client
            .upload_file(&f.api_token, &f.repo_id, "/", name, bytes)
            .await;
        assert!(resp.status().is_success());

        let url = format!("/api2/repos/{}/thumbnail/?p=/{name}&size=48", f.repo_id);
        let etag = {
            let resp = f.client.get(&url, Some(&f.api_token)).await;
            assert_eq!(resp.status(), 200, "{name}");
            assert_eq!(
                resp.headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok()),
                Some(want_mime),
                "{name}"
            );
            let etag = resp
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .unwrap()
                .to_string();
            let body = resp.bytes().await.unwrap();
            let magic: &[u8] = if want_mime == "image/jpeg" {
                &[0xFF, 0xD8]
            } else {
                b"\x89PNG"
            };
            assert_eq!(&body[..magic.len()], magic, "{name} body magic");
            etag
        };

        // Second request: served from the cache (the format came from the row,
        // not from re-decoding), same validator, same type.
        let resp = f.client.get(&url, Some(&f.api_token)).await;
        assert_eq!(resp.status(), 200, "{name} second request");
        assert_eq!(
            resp.headers().get("etag").and_then(|v| v.to_str().ok()),
            Some(etag.as_str()),
            "{name} second request must reuse the cached thumbnail"
        );
        assert_eq!(
            resp.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some(want_mime),
            "{name} second request"
        );

        let record = f
            .server
            .repos
            .thumbnail
            .find_by_repo_path_size(&f.repo_id, &format!("/{name}"), 48)
            .await
            .unwrap()
            .expect("thumbnail cache row");
        assert_eq!(record.format, want_db, "{name} stored format");

        let names: Vec<String> = read_names();
        // Exactly one cache entry appeared, and it is named for the container
        // that was actually written — a stale entry in the other container
        // would show up here as a second file sharing this file's hash.
        let added: Vec<&String> = names.iter().filter(|n| !before.contains(n)).collect();
        assert_eq!(
            added.len(),
            1,
            "{name}: expected exactly one new cache file, got {added:?}"
        );
        assert!(
            added[0].ends_with(&format!("_48.{want_ext}")),
            "{name}: expected a _48.{want_ext} cache file, got {}",
            added[0]
        );
        let hash_prefix = added[0]
            .rsplit_once('_')
            .expect("cache file name contains the size separator")
            .0;
        let same_file: Vec<&String> = names
            .iter()
            .filter(|n| n.starts_with(hash_prefix))
            .collect();
        assert_eq!(
            same_file.len(),
            1,
            "{name}: a stale _48.{other_ext} entry was left behind: {same_file:?}"
        );
    }
}

/// Thumbnails carry a strong ETag (SHA-1 of the encoded bytes); a matching
/// `If-None-Match` returns 304, and editing the file changes the validator.
#[tokio::test]
async fn test_thumbnail_etag_conditional_request() {
    let f = TestFixture::new().await;

    fn make_tiff(pixel: [u8; 3]) -> Vec<u8> {
        let mut img = image::RgbaImage::new(32, 32);
        for p in img.pixels_mut() {
            *p = image::Rgba([pixel[0], pixel[1], pixel[2], 255]);
        }
        let mut buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Tiff)
            .expect("TIFF encode failed");
        buf.into_inner()
    }

    let resp = f
        .client
        .upload_file(
            &f.api_token,
            &f.repo_id,
            "/",
            "photo.tiff",
            &make_tiff([1, 2, 3]),
        )
        .await;
    assert!(resp.status().is_success());

    let url = format!(
        "{}/api2/repos/{}/thumbnail/?p=/photo.tiff&size=48",
        f.server.base_url, f.repo_id
    );
    let client = reqwest::Client::new();

    let resp = client
        .get(&url)
        .bearer_auth(&f.api_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();
    assert!(!resp.bytes().await.unwrap().is_empty());

    // Matching validator → 304 without a body.
    let resp = client
        .get(&url)
        .bearer_auth(&f.api_token)
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 304);

    // Editing the file (replace upload) changes the thumbnail → new ETag. The
    // 1.1s pause ensures a new source mtime so the staleness check regenerates
    // (mtime is second-resolution).
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let resp = f
        .client
        .upload_file(
            &f.api_token,
            &f.repo_id,
            "/",
            "photo.tiff",
            &make_tiff([9, 9, 9]),
        )
        .await;
    assert!(resp.status().is_success());
    let resp = client
        .get(&url)
        .bearer_auth(&f.api_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let new_etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();
    assert_ne!(etag, new_etag, "edited file must change the thumbnail ETag");
}

/// The thumbnail cache is keyed by path. Moving/renaming a file drops the old
/// row and disk entry so the new path regenerates from the committed file, and
/// `batch_move` does the same for every moved entry.
#[tokio::test]
async fn test_move_and_batch_move_invalidate_thumbnail_cache() {
    let f = TestFixture::new().await;
    let png = png_bytes(&image::DynamicImage::ImageRgb8(
        image::RgbImage::from_pixel(32, 32, image::Rgb([20, 90, 160])),
    ));
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "pic.png", &png)
        .await;
    assert!(resp.status().is_success());

    let cache_dir = f
        .server
        .block_dir
        .parent()
        .expect("block dir has a parent")
        .join("thumbnails")
        .join(infra::crypto::fs_id::sha1_hex(f.repo_id.as_bytes()));
    let read_names = || -> Vec<String> {
        std::fs::read_dir(&cache_dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    };
    let thumb_url = |path: &str| format!("/api2/repos/{}/thumbnail/?p={}&size=48", f.repo_id, path);

    let resp = f
        .client
        .get(&thumb_url("/pic.png"), Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    let old_names = read_names();
    assert_eq!(old_names.len(), 1, "one cache file for /pic.png");
    assert!(
        f.server
            .repos
            .thumbnail
            .find_by_repo_path_size(&f.repo_id, "/pic.png", 48)
            .await
            .unwrap()
            .is_some()
    );

    // Single-file move to /dest.
    let resp = f.client.create_dir(&f.api_token, &f.repo_id, "/dest").await;
    assert_eq!(resp.status(), 201);
    let resp = f
        .client
        .move_file(&f.api_token, &f.repo_id, "/pic.png", &f.repo_id, "/dest")
        .await;
    assert_eq!(resp.status(), 200, "single move failed");
    assert!(
        f.server
            .repos
            .thumbnail
            .find_by_repo_path_size(&f.repo_id, "/pic.png", 48)
            .await
            .unwrap()
            .is_none(),
        "the old path's thumbnail row must be removed on move"
    );
    assert!(
        read_names().is_empty(),
        "the old path's cache file must be removed on move: {:?}",
        read_names()
    );

    let resp = f
        .client
        .get(&thumb_url("/dest/pic.png"), Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200, "thumbnail at the new path");
    assert_eq!(read_names().len(), 1, "new path generates its own cache");
    assert!(
        f.server
            .repos
            .thumbnail
            .find_by_repo_path_size(&f.repo_id, "/dest/pic.png", 48)
            .await
            .unwrap()
            .is_some()
    );

    // batch_move to /dest/moved.
    let resp = f
        .client
        .create_dir(&f.api_token, &f.repo_id, "/dest/moved")
        .await;
    assert_eq!(resp.status(), 201);
    let resp = f
        .client
        .batch_move(
            &f.api_token,
            &f.repo_id,
            "/dest",
            &["pic.png"],
            &f.repo_id,
            "/dest/moved",
        )
        .await;
    assert_eq!(resp.status(), 200, "batch move failed");
    assert!(
        f.server
            .repos
            .thumbnail
            .find_by_repo_path_size(&f.repo_id, "/dest/pic.png", 48)
            .await
            .unwrap()
            .is_none(),
        "batch_move must remove the old path's thumbnail row"
    );
    assert!(
        read_names().is_empty(),
        "batch_move must remove the old path's cache file: {:?}",
        read_names()
    );
    let resp = f
        .client
        .get(&thumb_url("/dest/moved/pic.png"), Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200, "thumbnail at the batch-moved path");
    assert_eq!(read_names().len(), 1);
}

/// Replacing a file at the same path with the same mtime must not serve the
/// previous thumbnail: the cache hit is keyed by the file's content identity,
/// not by `mtime >= cached_mtime`.
#[tokio::test]
async fn test_replaced_file_with_stale_cached_mtime_regenerates_thumbnail() {
    let f = TestFixture::new().await;
    let red = png_bytes(&image::DynamicImage::ImageRgb8(
        image::RgbImage::from_pixel(32, 32, image::Rgb([220, 20, 20])),
    ));
    let blue = png_bytes(&image::DynamicImage::ImageRgb8(
        image::RgbImage::from_pixel(32, 32, image::Rgb([20, 20, 220])),
    ));

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "same.png", &red)
        .await;
    assert!(resp.status().is_success(), "first upload failed");
    let url = format!("/api2/repos/{}/thumbnail/?p=/same.png&size=48", f.repo_id);
    let first = f.client.get(&url, Some(&f.api_token)).await;
    assert_eq!(first.status(), 200);
    let first_etag = first
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();
    let row = f
        .server
        .repos
        .thumbnail
        .find_by_repo_path_size(&f.repo_id, "/same.png", 48)
        .await
        .unwrap()
        .expect("thumbnail row");
    // Make the cached row look newer than any replacement upload, exactly like
    // a same-second edit or a client-backfilled older mtime does.
    let stale_mtime = row.file_modified_at + 3600;
    f.server
        .db
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "UPDATE thumbnails SET file_modified_at = $1 \
             WHERE repo_id = $2 AND path = '/same.png' AND size = 48",
            [stale_mtime.into(), f.repo_id.clone().into()],
        ))
        .await
        .expect("age the cached thumbnail row");

    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "same.png", &blue)
        .await;
    assert!(resp.status().is_success(), "replace upload failed");
    let second = f.client.get(&url, Some(&f.api_token)).await;
    assert_eq!(second.status(), 200);
    let second_etag = second
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_string();
    let row_after = f
        .server
        .repos
        .thumbnail
        .find_by_repo_path_size(&f.repo_id, "/same.png", 48)
        .await
        .unwrap()
        .expect("thumbnail row after replace");
    assert_ne!(
        second_etag, first_etag,
        "a replacement must regenerate the thumbnail even when the cached mtime is newer"
    );
    assert!(
        row_after.file_modified_at < stale_mtime,
        "the cache row must be refreshed from the replacement, not left at the stale timestamp"
    );
}

/// Deleting files/directories removes their thumbnail rows and disk cache files
/// (leaving same-prefix siblings alone), and deleting a library removes its
/// whole disk cache directory.
#[tokio::test]
async fn test_delete_and_repo_delete_clean_thumbnail_cache() {
    let f = TestFixture::new().await;
    let png = png_bytes(&image::DynamicImage::ImageRgb8(
        image::RgbImage::from_pixel(32, 32, image::Rgb([90, 140, 30])),
    ));
    for dir in ["/pics", "/pics2"] {
        assert_eq!(
            f.client
                .create_dir(&f.api_token, &f.repo_id, dir)
                .await
                .status(),
            201
        );
    }
    for (dir, name) in [("/pics", "a.png"), ("/pics", "b.png"), ("/pics2", "a.png")] {
        let resp = f
            .client
            .upload_file(&f.api_token, &f.repo_id, dir, name, &png)
            .await;
        assert_eq!(resp.status(), 200);
    }

    let cache_dir = f
        .server
        .block_dir
        .parent()
        .expect("block dir has a parent")
        .join("thumbnails")
        .join(infra::crypto::fs_id::sha1_hex(f.repo_id.as_bytes()));
    let read_names = || -> Vec<String> {
        std::fs::read_dir(&cache_dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    };
    let thumb_url = |path: &str| format!("/api2/repos/{}/thumbnail/?p={}&size=48", f.repo_id, path);

    for path in ["/pics/a.png", "/pics/b.png", "/pics2/a.png"] {
        let resp = f.client.get(&thumb_url(path), Some(&f.api_token)).await;
        assert_eq!(resp.status(), 200, "thumbnail {path}");
    }
    assert_eq!(read_names().len(), 3, "three cache files");

    // Deleting the directory clears its two rows/files and keeps the sibling.
    let resp = f
        .client
        .delete(
            &format!("/api2/repos/{}/dir/?p=/pics", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    for path in ["/pics/a.png", "/pics/b.png"] {
        assert!(
            f.server
                .repos
                .thumbnail
                .find_by_repo_path_size(&f.repo_id, path, 48)
                .await
                .unwrap()
                .is_none(),
            "deleted directory must drop thumbnail row for {path}"
        );
    }
    assert!(
        f.server
            .repos
            .thumbnail
            .find_by_repo_path_size(&f.repo_id, "/pics2/a.png", 48)
            .await
            .unwrap()
            .is_some(),
        "same-prefix sibling thumbnail row must survive"
    );
    assert_eq!(read_names().len(), 1, "only the sibling cache file remains");

    // Deleting the file removes its row and cache file too.
    let resp = f
        .client
        .delete(
            &format!("/api2/repos/{}/file/?p=/pics2/a.png", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200);
    assert!(
        read_names().is_empty(),
        "deleted file's cache file must be removed: {:?}",
        read_names()
    );

    // Deleting the library removes the whole repository cache directory.
    let resp = f
        .client
        .upload_file(&f.api_token, &f.repo_id, "/", "keep.png", &png)
        .await;
    assert_eq!(resp.status(), 200);
    let resp = f
        .client
        .get(&thumb_url("/keep.png"), Some(&f.api_token))
        .await;
    assert_eq!(resp.status(), 200);
    assert!(cache_dir.exists());
    let resp = f.client.delete_repo(&f.api_token, &f.repo_id).await;
    assert_eq!(resp.status(), 200, "delete repo failed");
    assert!(
        !cache_dir.exists(),
        "deleting a library must remove its thumbnail cache directory"
    );
    // Purging the library from the trash is also clean (and must not fail).
    let resp = f
        .client
        .delete(
            &format!("/api/v2.1/deleted-repos/{}/", f.repo_id),
            Some(&f.api_token),
        )
        .await;
    assert_eq!(resp.status(), 200, "purge deleted repo failed");
    assert!(!cache_dir.exists());
}
