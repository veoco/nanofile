//! Keep path-keyed attachments in step with file and directory moves/deletes.
//!
//! Stars, file tags, face-tag scans/exclusions and metadata records are keyed by
//! repository path. Every path change must move or clear all of them together,
//! using the exact boundary from [`crate::repository::path_prefix`] so a sibling
//! such as `/report.pdf` is never caught by an operation on `/report`.
//! Thumbnails are path-keyed cache entries: a move drops the old cache (its disk
//! name hashes the path) and any stale entry at the destination, so the next
//! request regenerates from the committed file.

use std::path::{Path, PathBuf};

use sea_orm::{
    ConnectionTrait, DatabaseBackend, DatabaseConnection, DatabaseTransaction, Statement,
    TransactionTrait, Value,
};

use crate::repository::path_prefix::{
    normalize_path, normalize_rename_paths, rename_expression, scope_predicate,
};

/// Tables whose rows follow a moved path. The thumbnail table is handled
/// separately because its disk cache must be invalidated too.
const PATH_TABLES: [(&str, &str); 5] = [
    ("starred_files", "path"),
    ("file_tags", "file_path"),
    ("face_tag_scans", "file_path"),
    ("face_tag_exclusions", "file_path"),
    ("metadata_records", "file_path"),
];

/// Move all path-keyed attachments from `old` to `new` for each pair.
///
/// The updates run in one transaction. Any stale attachment already at the
/// destination is removed first (it belongs to a replaced target or an older
/// deleted path, never to the incoming entry). Thumbnails at the old path are
/// dropped instead of moved because their on-disk names are derived from the
/// path. Best effort: the tree change is already committed, so a failure is
/// logged for the reconciliation pass rather than failing the request.
pub(crate) async fn move_paths(
    db: &DatabaseConnection,
    repo_id: &str,
    moves: &[(String, String)],
    thumbnail_dir: Option<&Path>,
) {
    let mut normalized: Vec<(String, String)> = Vec::new();
    for (old, new) in moves {
        match normalize_rename_paths(old, new) {
            Ok((old, new)) if old != new => normalized.push((old, new)),
            Ok(_) => {}
            Err(e) => tracing::warn!("Invalid path rename ({old} -> {new}): {e}"),
        }
    }
    if normalized.is_empty() {
        return;
    }

    let mut disk_files: Vec<PathBuf> = Vec::new();
    let tx = match db.begin().await {
        Ok(tx) => tx,
        Err(e) => {
            tracing::warn!("Failed to start path-attachment transaction: {e}");
            return;
        }
    };
    for (old, new) in &normalized {
        if let Err(e) = move_one(&tx, repo_id, old, new, thumbnail_dir, &mut disk_files).await {
            tracing::warn!("Failed to move path attachments {old} -> {new}: {e}");
            let _ = tx.rollback().await;
            return;
        }
    }
    if let Err(e) = tx.commit().await {
        tracing::warn!("Failed to commit path-attachment move: {e}");
        return;
    }
    remove_disk_files(disk_files).await;
}

/// Remove all path-keyed attachments at `paths` and below.
pub(crate) async fn delete_paths(
    db: &DatabaseConnection,
    repo_id: &str,
    paths: &[String],
    thumbnail_dir: Option<&Path>,
) {
    let mut normalized: Vec<String> = Vec::new();
    for path in paths {
        match normalize_path(path) {
            Ok(path) => normalized.push(path),
            Err(e) => tracing::warn!("Invalid path for attachment cleanup ({path}): {e}"),
        }
    }
    if normalized.is_empty() {
        return;
    }

    let mut disk_files: Vec<PathBuf> = Vec::new();
    let tx = match db.begin().await {
        Ok(tx) => tx,
        Err(e) => {
            tracing::warn!("Failed to start attachment-cleanup transaction: {e}");
            return;
        }
    };
    for path in &normalized {
        if let Err(e) = delete_scope(&tx, repo_id, path, thumbnail_dir, &mut disk_files).await {
            tracing::warn!("Failed to clear path attachments for {path}: {e}");
            let _ = tx.rollback().await;
            return;
        }
    }
    if let Err(e) = tx.commit().await {
        tracing::warn!("Failed to commit path-attachment cleanup: {e}");
        return;
    }
    remove_disk_files(disk_files).await;
}

async fn move_one(
    tx: &DatabaseTransaction,
    repo_id: &str,
    old: &str,
    new: &str,
    thumbnail_dir: Option<&Path>,
    disk_files: &mut Vec<PathBuf>,
) -> Result<(), sea_orm::DbErr> {
    // A target at `new` is being replaced (or was a stale leftover): its
    // attachments belong to that old resource, not the incoming one.
    delete_scope(tx, repo_id, new, thumbnail_dir, disk_files).await?;
    // Old thumbnails are invalidated rather than moved; their cache file name
    // is derived from the old path.
    delete_thumbnail_scope(tx, repo_id, old, thumbnail_dir, disk_files).await?;

    for (table, column) in PATH_TABLES {
        let predicate = scope_predicate(column, old, "$1");
        let expression = rename_expression(column, "$2", "$1");
        let sql = format!(
            "UPDATE {table} SET {column} = {expression} \
             WHERE repo_id = $3 AND {predicate}"
        );
        tx.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            sql,
            [
                Value::from(old.to_string()),
                Value::from(new.to_string()),
                Value::from(repo_id.to_string()),
            ],
        ))
        .await?;
    }
    Ok(())
}

async fn delete_scope(
    tx: &DatabaseTransaction,
    repo_id: &str,
    base: &str,
    thumbnail_dir: Option<&Path>,
    disk_files: &mut Vec<PathBuf>,
) -> Result<(), sea_orm::DbErr> {
    for (table, column) in PATH_TABLES {
        let predicate = scope_predicate(column, base, "$2");
        let sql = format!("DELETE FROM {table} WHERE repo_id = $1 AND {predicate}");
        tx.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            sql,
            [
                Value::from(repo_id.to_string()),
                Value::from(base.to_string()),
            ],
        ))
        .await?;
    }
    delete_thumbnail_scope(tx, repo_id, base, thumbnail_dir, disk_files).await
}

async fn delete_thumbnail_scope(
    tx: &DatabaseTransaction,
    repo_id: &str,
    base: &str,
    thumbnail_dir: Option<&Path>,
    disk_files: &mut Vec<PathBuf>,
) -> Result<(), sea_orm::DbErr> {
    let predicate = scope_predicate("path", base, "$2");
    if let Some(dir) = thumbnail_dir {
        let sql =
            format!("SELECT path, size, format FROM thumbnails WHERE repo_id = $1 AND {predicate}");
        let rows = tx
            .query_all_raw(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                sql,
                [
                    Value::from(repo_id.to_string()),
                    Value::from(base.to_string()),
                ],
            ))
            .await?;
        for row in rows {
            let path: String = row.try_get("", "path")?;
            let size: i32 = row.try_get("", "size")?;
            let format: String = row.try_get("", "format")?;
            let ext = crate::thumbnail_util::ThumbFormat::from_db(&format).ext();
            disk_files.push(crate::service::fs::thumbnail::cache_file_path(
                dir,
                repo_id,
                &path,
                size as u32,
                ext,
            ));
        }
    }
    let sql = format!("DELETE FROM thumbnails WHERE repo_id = $1 AND {predicate}");
    tx.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Sqlite,
        sql,
        [
            Value::from(repo_id.to_string()),
            Value::from(base.to_string()),
        ],
    ))
    .await?;
    Ok(())
}

async fn remove_disk_files(files: Vec<PathBuf>) {
    for path in files {
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(
                    "Failed to remove thumbnail cache file {}: {e}",
                    path.display()
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{delete_paths, move_paths};
    use migration::MigratorTrait;
    use sea_orm::{ConnectionTrait, Database, DatabaseBackend, DatabaseConnection, Statement};

    async fn test_db() -> DatabaseConnection {
        let db = Database::connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        migration::Migrator::up(&db, None).await.expect("migrate");
        db.execute_unprepared("PRAGMA foreign_keys = OFF")
            .await
            .expect("disable foreign keys");
        db
    }

    async fn seed(db: &DatabaseConnection, path: &str) {
        let statements = [
            format!(
                "INSERT INTO starred_files (repo_id, path, user_id, is_dir, created_at) \
                 VALUES ('repo-1', '{path}', 1, 0, 1)"
            ),
            format!(
                "INSERT INTO file_tags (repo_id, file_path, repo_tag_id, created_at) \
                 VALUES ('repo-1', '{path}', 1, 1)"
            ),
            format!(
                "INSERT INTO face_tag_scans (repo_id, file_path, fs_id, model_version, status, \
                 face_count, attempted_at) VALUES ('repo-1', '{path}', 'f', 1, 'indexed', 1, 1)"
            ),
            format!(
                "INSERT INTO face_tag_exclusions (repo_id, file_path, label_key, created_at) \
                 VALUES ('repo-1', '{path}', 'person_any', 1)"
            ),
            format!(
                "INSERT INTO metadata_records (repo_id, file_path, record_key, record_value, \
                 created_at, updated_at) VALUES ('repo-1', '{path}', 'description', 'meta:{path}', 1, 1)"
            ),
        ];
        for sql in statements {
            db.execute_unprepared(&sql).await.expect("seed attachment");
        }
    }

    async fn paths(db: &DatabaseConnection, table: &str, column: &str) -> Vec<String> {
        let rows = db
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                format!("SELECT {column} AS p FROM {table} WHERE repo_id = 'repo-1' ORDER BY p"),
            ))
            .await
            .expect("query paths");
        rows.iter()
            .map(|row| row.try_get::<String>("", "p").expect("path"))
            .collect()
    }

    /// Moving a directory rewrites every path-keyed table for the directory and
    /// its descendants, clears a stale destination and leaves siblings alone.
    #[tokio::test]
    async fn move_paths_updates_all_attachments_and_invalidates_thumbnails() {
        let db = test_db().await;
        for path in ["/a", "/a/b", "/ab", "/a2", "/a.pdf"] {
            seed(&db, path).await;
        }
        // Stale attachments at the destination must be replaced, not merged.
        seed(&db, "/z").await;

        let tmp = tempfile::tempdir().expect("tempdir");
        let thumbnails = [("/a/pic.png", 1), ("/ab/pic.png", 2), ("/a/b/deep.png", 3)];
        for (path, modified) in thumbnails {
            db.execute_unprepared(&format!(
                "INSERT INTO thumbnails (repo_id, path, size, format, file_modified_at, created_at) \
                 VALUES ('repo-1', '{path}', 48, 'png', {modified}, 1)"
            ))
            .await
            .expect("seed thumbnail");
            let disk = crate::service::fs::thumbnail::cache_file_path(
                tmp.path(),
                "repo-1",
                path,
                48,
                "png",
            );
            std::fs::create_dir_all(disk.parent().unwrap()).unwrap();
            std::fs::write(&disk, b"thumb").unwrap();
        }
        let old_disk = crate::service::fs::thumbnail::cache_file_path(
            tmp.path(),
            "repo-1",
            "/a/pic.png",
            48,
            "png",
        );
        let deep_disk = crate::service::fs::thumbnail::cache_file_path(
            tmp.path(),
            "repo-1",
            "/a/b/deep.png",
            48,
            "png",
        );
        let sibling_disk = crate::service::fs::thumbnail::cache_file_path(
            tmp.path(),
            "repo-1",
            "/ab/pic.png",
            48,
            "png",
        );

        move_paths(
            &db,
            "repo-1",
            &[("/a".to_string(), "/z".to_string())],
            Some(tmp.path()),
        )
        .await;

        let expected = vec!["/a.pdf", "/a2", "/ab", "/z", "/z/b"];
        assert_eq!(paths(&db, "starred_files", "path").await, expected);
        assert_eq!(paths(&db, "file_tags", "file_path").await, expected);
        assert_eq!(paths(&db, "face_tag_scans", "file_path").await, expected);
        assert_eq!(
            paths(&db, "face_tag_exclusions", "file_path").await,
            expected
        );
        assert_eq!(paths(&db, "metadata_records", "file_path").await, expected);

        // The incoming /a record replaced the stale /z record.
        let value = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT record_value FROM metadata_records \
                 WHERE repo_id = 'repo-1' AND file_path = '/z' AND record_key = 'description'",
            ))
            .await
            .expect("query value")
            .expect("row")
            .try_get::<Option<String>>("", "record_value")
            .expect("value");
        assert_eq!(value.as_deref(), Some("meta:/a"));

        // Old thumbnail rows are dropped (the cache name is path-keyed); the
        // sibling's row and disk file survive.
        assert_eq!(paths(&db, "thumbnails", "path").await, vec!["/ab/pic.png"]);
        assert!(!old_disk.exists(), "old path cache must be removed");
        assert!(!deep_disk.exists(), "descendant cache must be removed");
        assert!(sibling_disk.exists(), "sibling cache must survive");

        // Deleting the moved directory clears the moved attachments and leaves
        // the same-prefix siblings alone.
        delete_paths(&db, "repo-1", &["/z".to_string()], Some(tmp.path())).await;
        let remaining = vec!["/a.pdf", "/a2", "/ab"];
        assert_eq!(paths(&db, "starred_files", "path").await, remaining);
        assert_eq!(paths(&db, "file_tags", "file_path").await, remaining);
        assert_eq!(paths(&db, "face_tag_scans", "file_path").await, remaining);
        assert_eq!(
            paths(&db, "face_tag_exclusions", "file_path").await,
            remaining
        );
        assert_eq!(paths(&db, "metadata_records", "file_path").await, remaining);
        assert_eq!(paths(&db, "thumbnails", "path").await, vec!["/ab/pic.png"]);
        assert!(sibling_disk.exists(), "sibling cache must still survive");
    }
}
