//! Complete, versioned snapshot of the library-scoped rows that a trash
//! restore needs, apart from the commit/FS-object content archive.
//!
//! The content archive alone cannot reconstruct a library: repository
//! attributes (including client-side encryption parameters), members, tags,
//! stars, metadata and face-scan state all disappear with the `repos` row.
//! This module captures them as JSON in the same delete transaction and inserts
//! them back inside the restore transaction. The generic row serialization
//! keeps the snapshot aligned with the current columns instead of maintaining
//! a hand-written struct per table.
//!
//! Share and upload links are intentionally not captured: old public URLs must
//! not become live again merely because a library was restored. Locks and file
//! trash are also omitted (locks must not survive deletion; `file_trash` has no
//! foreign key and already stays in place).

use std::collections::{BTreeMap, HashSet};

use base::error::AppError;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, Value};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

/// Version of the JSON snapshot layout. Bump only together with a migration
/// or an explicit backwards-compatibility branch in [`restore`].
pub const SNAPSHOT_VERSION: i32 = 1;

/// Library-scoped tables whose rows are restored with the repository.
///
/// Order matters: `file_tags` references `repo_tags`, so tags come first.
/// `repos` itself is inserted separately by [`restore`].
const SNAPSHOT_TABLES: &[&str] = &[
    "repo_tags",
    "file_tags",
    "repo_members",
    "starred_files",
    "metadata_config",
    "metadata_records",
    "face_tag_scans",
    "face_tag_exclusions",
];

/// A captured library: its `repos` row and every restore-scoped child row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoSnapshot {
    pub version: i32,
    pub repo: Json,
    pub tables: BTreeMap<String, Vec<Json>>,
}

impl RepoSnapshot {
    /// The archived repository row's `head_commit_id`, if any.
    pub fn head_commit_id(&self) -> Option<&str> {
        self.repo.get("head_commit_id").and_then(Json::as_str)
    }

    /// The archived repository row's `id`.
    pub fn repo_id(&self) -> Option<&str> {
        self.repo.get("id").and_then(Json::as_str)
    }
}

fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

async fn table_columns<C: ConnectionTrait>(conn: &C, table: &str) -> Result<Vec<String>, AppError> {
    let rows = conn
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            format!("PRAGMA table_info({})", quote_ident(table)),
        ))
        .await?;
    let mut columns = Vec::with_capacity(rows.len());
    for row in rows {
        columns.push(row.try_get::<String>("", "name")?);
    }
    Ok(columns)
}

/// Read every row of one library-scoped table as a JSON array.
async fn capture_table<C: ConnectionTrait>(
    conn: &C,
    table: &str,
    key_column: &str,
    repo_id: &str,
) -> Result<Vec<Json>, AppError> {
    let columns = table_columns(conn, table).await?;
    if columns.is_empty() {
        return Err(AppError::internal(format!(
            "snapshot table {table} does not exist"
        )));
    }
    let object_args = columns
        .iter()
        .map(|column| format!("{}, {}", quote_literal(column), quote_ident(column)))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT COALESCE(json_group_array(json_object({object_args})), '[]') \
         FROM {} WHERE {} = $1",
        quote_ident(table),
        quote_ident(key_column),
    );
    let row = conn
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            sql,
            vec![repo_id.to_owned().into()],
        ))
        .await?
        .ok_or_else(|| AppError::internal(format!("capturing snapshot table {table}")))?;
    let json: String = row.try_get_by_index(0)?;
    Ok(serde_json::from_str(&json)?)
}

/// Capture the current library state before its live rows are deleted.
pub async fn capture<C: ConnectionTrait>(
    conn: &C,
    repo_id: &str,
) -> Result<RepoSnapshot, AppError> {
    let repos = capture_table(conn, "repos", "id", repo_id).await?;
    let repo = repos
        .into_iter()
        .next()
        .ok_or_else(|| AppError::internal(format!("cannot snapshot missing library {repo_id}")))?;
    let mut tables = BTreeMap::new();
    for table in SNAPSHOT_TABLES {
        tables.insert(
            (*table).to_owned(),
            capture_table(conn, table, "repo_id", repo_id).await?,
        );
    }
    Ok(RepoSnapshot {
        version: SNAPSHOT_VERSION,
        repo,
        tables,
    })
}

/// Store a snapshot, replacing any previous one for the same library.
pub async fn save<C: ConnectionTrait>(
    conn: &C,
    repo_id: &str,
    snapshot: &RepoSnapshot,
    created_at: i64,
) -> Result<(), AppError> {
    let data = serde_json::to_string(snapshot)?;
    conn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Sqlite,
        "DELETE FROM deleted_repo_snapshots WHERE repo_id = $1",
        vec![repo_id.to_owned().into()],
    ))
    .await?;
    conn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Sqlite,
        "INSERT INTO deleted_repo_snapshots (repo_id, snapshot_version, data, created_at) \
         VALUES ($1, $2, $3, $4)",
        vec![
            repo_id.to_owned().into(),
            snapshot.version.into(),
            data.into(),
            created_at.into(),
        ],
    ))
    .await?;
    Ok(())
}

/// Capture and store in one call, for the delete transaction.
pub async fn capture_and_save<C: ConnectionTrait>(
    conn: &C,
    repo_id: &str,
    created_at: i64,
) -> Result<RepoSnapshot, AppError> {
    let snapshot = capture(conn, repo_id).await?;
    save(conn, repo_id, &snapshot, created_at).await?;
    Ok(snapshot)
}

/// Load a previously saved snapshot.
pub async fn load<C: ConnectionTrait>(
    conn: &C,
    repo_id: &str,
) -> Result<Option<RepoSnapshot>, AppError> {
    let row = conn
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "SELECT snapshot_version, data FROM deleted_repo_snapshots WHERE repo_id = $1",
            vec![repo_id.to_owned().into()],
        ))
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let version: i32 = row.try_get_by_index(0)?;
    let data: String = row.try_get_by_index(1)?;
    if version != SNAPSHOT_VERSION {
        return Err(AppError::Conflict(format!(
            "Library was deleted by an incompatible version (snapshot {version}, expected {SNAPSHOT_VERSION}); restore it from a backup."
        )));
    }
    let snapshot: RepoSnapshot = serde_json::from_str(&data)?;
    if snapshot.version != SNAPSHOT_VERSION {
        return Err(AppError::Conflict(format!(
            "Library snapshot version {} is not supported; restore it from a backup.",
            snapshot.version
        )));
    }
    Ok(Some(snapshot))
}

/// Delete a snapshot row; used by purge and after a successful restore.
pub async fn drop_snapshot<C: ConnectionTrait>(conn: &C, repo_id: &str) -> Result<u64, AppError> {
    let result = conn
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "DELETE FROM deleted_repo_snapshots WHERE repo_id = $1",
            vec![repo_id.to_owned().into()],
        ))
        .await?;
    Ok(result.rows_affected())
}

fn json_to_db_value(value: &Json) -> Value {
    match value {
        Json::Null => Value::String(None),
        Json::Bool(flag) => Value::Bool(Some(*flag)),
        Json::Number(number) => {
            if let Some(integer) = number.as_i64() {
                Value::BigInt(Some(integer))
            } else if let Some(unsigned) = number.as_u64() {
                Value::BigInt(Some(unsigned as i64))
            } else {
                Value::Double(number.as_f64())
            }
        }
        Json::String(text) => Value::String(Some(text.clone())),
        other => Value::String(Some(other.to_string())),
    }
}

async fn insert_row<C: ConnectionTrait>(
    conn: &C,
    table: &str,
    row: &Json,
    ignore_conflicts: bool,
    omit_id: bool,
) -> Result<(), AppError> {
    let object = row
        .as_object()
        .ok_or_else(|| AppError::internal(format!("snapshot row for {table} is not an object")))?;
    let mut columns = Vec::with_capacity(object.len());
    let mut values = Vec::with_capacity(object.len());
    for (column, value) in object {
        if omit_id && column == "id" {
            continue;
        }
        columns.push(quote_ident(column));
        values.push(json_to_db_value(value));
    }
    if columns.is_empty() {
        return Ok(());
    }
    let placeholders = (1..=values.len())
        .map(|index| format!("${index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let policy = if ignore_conflicts { " OR IGNORE" } else { "" };
    let sql = format!(
        "INSERT{policy} INTO {} ({}) VALUES ({placeholders})",
        quote_ident(table),
        columns.join(", "),
    );
    conn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Sqlite,
        sql,
        values,
    ))
    .await?;
    Ok(())
}

/// Insert the archived repository row and all restore-scoped child rows.
///
/// The content archive (`commits` / `fs_objects`) is copied by the caller after
/// the repository row exists, because those tables reference `repos`.
pub async fn restore<C: ConnectionTrait>(
    conn: &C,
    snapshot: &RepoSnapshot,
) -> Result<(), AppError> {
    if snapshot.version != SNAPSHOT_VERSION {
        return Err(AppError::Conflict(format!(
            "Library snapshot version {} is not supported.",
            snapshot.version
        )));
    }
    if snapshot.repo_id().is_none() {
        return Err(AppError::internal("library snapshot has no repository id"));
    }

    // Members and stars reference user rows that may have been deleted after
    // the library went to the trash. Restoring those rows would violate the
    // foreign key and abort the whole restore, so drop snapshot rows whose user
    // no longer exists.
    let existing_users: HashSet<i64> = conn
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "SELECT id FROM users",
        ))
        .await?
        .into_iter()
        .filter_map(|row| row.try_get_by_index::<i64>(0).ok())
        .collect();

    // A snapshot is only used to restore a trashed library. INSERT OR IGNORE
    // keeps the row idempotent if a previous restore already inserted the repo
    // row before the archive copy failed; the whole caller transaction still
    // rolls back on failure.
    insert_row(conn, "repos", &snapshot.repo, true, false).await?;

    for table in SNAPSHOT_TABLES {
        let Some(rows) = snapshot.tables.get(*table) else {
            continue;
        };
        for row in rows {
            if matches!(*table, "repo_members" | "starred_files")
                && row
                    .get("user_id")
                    .and_then(Json::as_i64)
                    .is_some_and(|user_id| !existing_users.contains(&user_id))
            {
                continue;
            }
            // Membership ids come from AUTOINCREMENT. Preserving an old id is
            // unnecessary and must never reintroduce a fixed id=0 row; the
            // (repo_id, user_id) unique index makes the insert idempotent.
            if *table == "repo_members" {
                insert_row(conn, table, row, true, true).await?;
            } else if *table == "metadata_config" {
                // A library deleted by an older build may carry duplicate
                // config rows; a unique constraint installed later must not turn
                // that into a failed restore.
                insert_row(conn, table, row, true, false).await?;
            } else {
                insert_row(conn, table, row, false, false).await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use migration::{Migrator, MigratorTrait};
    use sea_orm::{ConnectionTrait, Database, DatabaseBackend, Statement};

    #[tokio::test]
    async fn snapshot_round_trip_restores_attributes_members_and_metadata() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        Migrator::up(&db, None).await.unwrap();
        for sql in [
            "INSERT INTO users (id, email, password_hash, created_at) \
             VALUES (1, 'owner@example.com', 'x', 0), (2, 'reader@example.com', 'x', 0), \
             (3, 'gone@example.com', 'x', 0)",
            "INSERT INTO repos (id, name, description, owner_id, encrypted, enc_version, salt, \
             magic, random_key, pwd_hash, permission, created_at, updated_at, size, repo_version, \
             history_limit, history_ttl_days, visibility) \
             VALUES ('repo-1', 'library', 'keep', 1, 1, 2, 'salt', 'magic', 'key', 'hash', 'rw', \
             10, 11, 42, 1, 7, 14, 'shared')",
            "INSERT INTO repo_members (repo_id, user_id, permission, created_at) \
             VALUES ('repo-1', 1, 'rw', 10), ('repo-1', 2, 'r', 12), ('repo-1', 3, 'r', 12)",
            "INSERT INTO repo_tags (id, repo_id, name, color, created_at, source) \
             VALUES (5, 'repo-1', 'important', '#ff0000', 13, 'manual')",
            "INSERT INTO file_tags (id, repo_id, file_path, repo_tag_id, created_at) \
             VALUES (9, 'repo-1', '/doc.txt', 5, 14)",
            "INSERT INTO starred_files (id, repo_id, path, user_id, created_at, is_dir) \
             VALUES (3, 'repo-1', '/doc.txt', 1, 15, 0), \
                    (4, 'repo-1', '/doc.txt', 3, 16, 0)",
            "INSERT INTO metadata_config (id, repo_id, enabled, created_at, tags_enabled) \
             VALUES (1, 'repo-1', 1, 16, 1)",
            "INSERT INTO metadata_records (id, repo_id, file_path, record_key, record_value, \
             created_at, updated_at) VALUES (2, 'repo-1', '/doc.txt', 'invoice', '42', 17, 18)",
        ] {
            db.execute_raw(Statement::from_string(DatabaseBackend::Sqlite, sql))
                .await
                .unwrap();
        }

        let snapshot = capture_and_save(&db, "repo-1", 100).await.unwrap();
        assert_eq!(snapshot.head_commit_id(), None);
        assert_eq!(snapshot.repo["description"], "keep");
        assert_eq!(snapshot.tables["repo_members"].len(), 3);

        // Emulate the delete: capture first, then remove the live rows.
        for sql in [
            "DELETE FROM file_tags",
            "DELETE FROM repo_tags",
            "DELETE FROM repo_members",
            "DELETE FROM starred_files",
            "DELETE FROM metadata_records",
            "DELETE FROM metadata_config",
            "DELETE FROM repos",
        ] {
            db.execute_raw(Statement::from_string(DatabaseBackend::Sqlite, sql))
                .await
                .unwrap();
        }
        // A member and a starrer deleted after the library went to the trash:
        // their snapshot rows must be skipped rather than failing the restore.
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "DELETE FROM users WHERE id = 3",
        ))
        .await
        .unwrap();

        let loaded = load(&db, "repo-1").await.unwrap().unwrap();
        restore(&db, &loaded).await.unwrap();

        let repo = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT description, encrypted, enc_version, salt, magic, random_key, pwd_hash, \
                 history_limit, history_ttl_days, visibility FROM repos WHERE id = 'repo-1'",
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(repo.try_get_by_index::<String>(0).unwrap(), "keep");
        assert_eq!(repo.try_get_by_index::<i64>(1).unwrap(), 1);
        assert_eq!(repo.try_get_by_index::<i64>(2).unwrap(), 2);
        assert_eq!(repo.try_get_by_index::<String>(3).unwrap(), "salt");
        assert_eq!(repo.try_get_by_index::<String>(4).unwrap(), "magic");
        assert_eq!(repo.try_get_by_index::<String>(5).unwrap(), "key");
        assert_eq!(repo.try_get_by_index::<String>(6).unwrap(), "hash");
        assert_eq!(repo.try_get_by_index::<i64>(7).unwrap(), 7);
        assert_eq!(repo.try_get_by_index::<i64>(8).unwrap(), 14);
        assert_eq!(repo.try_get_by_index::<String>(9).unwrap(), "shared");

        let members = db
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT id, user_id, permission FROM repo_members WHERE repo_id = 'repo-1' \
                 ORDER BY user_id",
            ))
            .await
            .unwrap();
        assert_eq!(members.len(), 2);
        assert!(
            members
                .iter()
                .all(|row| row.try_get_by_index::<i64>(0).unwrap() > 0)
        );
        assert_eq!(members[1].try_get_by_index::<String>(2).unwrap(), "r");
        let stars = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT COUNT(*) FROM starred_files WHERE repo_id = 'repo-1'",
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stars.try_get_by_index::<i64>(0).unwrap(),
            1,
            "the deleted user's star must be skipped"
        );

        let tag = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT ft.file_path, rt.name FROM file_tags ft \
                 JOIN repo_tags rt ON rt.id = ft.repo_tag_id WHERE ft.repo_id = 'repo-1'",
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tag.try_get_by_index::<String>(0).unwrap(), "/doc.txt");
        assert_eq!(tag.try_get_by_index::<String>(1).unwrap(), "important");
        let record = db
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT record_value FROM metadata_records WHERE repo_id = 'repo-1'",
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.try_get_by_index::<String>(0).unwrap(), "42");
        assert_eq!(drop_snapshot(&db, "repo-1").await.unwrap(), 1);
        assert!(load(&db, "repo-1").await.unwrap().is_none());
    }
}
