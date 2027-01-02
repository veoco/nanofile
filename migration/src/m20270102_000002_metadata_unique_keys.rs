use sea_orm_migration::prelude::*;

/// Enforce the business keys of metadata configuration, metadata records and
/// thumbnail cache rows.
///
/// The tables only had auto-increment primary keys and non-unique lookup
/// indexes, so concurrent "select then insert" code produced duplicate rows.
/// Existing duplicates are collapsed to the newest row (highest id: an upsert
/// updates every duplicate before this migration, so the newest value is the
/// most recent write) before the unique indexes are created.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        // Keep the newest row for each business key.
        db.execute_unprepared(
            "DELETE FROM metadata_config
              WHERE id NOT IN (SELECT MAX(id) FROM metadata_config GROUP BY repo_id)",
        )
        .await?;
        db.execute_unprepared(
            "DELETE FROM metadata_records
              WHERE id NOT IN (
                  SELECT MAX(id) FROM metadata_records
                   GROUP BY repo_id, file_path, record_key
              )",
        )
        .await?;
        db.execute_unprepared(
            "DELETE FROM thumbnails
              WHERE id NOT IN (
                  SELECT MAX(id) FROM thumbnails GROUP BY repo_id, path, size
              )",
        )
        .await?;

        db.execute_unprepared(
            "CREATE UNIQUE INDEX uq_metadata_config_repo_id \
             ON metadata_config (repo_id)",
        )
        .await?;
        db.execute_unprepared(
            "CREATE UNIQUE INDEX uq_metadata_records_repo_path_key \
             ON metadata_records (repo_id, file_path, record_key)",
        )
        .await?;
        db.execute_unprepared(
            "CREATE UNIQUE INDEX uq_thumbnails_repo_path_size \
             ON thumbnails (repo_id, path, size)",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        db.execute_unprepared("DROP INDEX IF EXISTS uq_thumbnails_repo_path_size")
            .await?;
        db.execute_unprepared("DROP INDEX IF EXISTS uq_metadata_records_repo_path_key")
            .await?;
        db.execute_unprepared("DROP INDEX IF EXISTS uq_metadata_config_repo_id")
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement};
    use sea_orm_migration::MigratorTrait;

    async fn before_this_migration() -> (tempfile::TempDir, DatabaseConnection) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = crate::tests_support::connect(&crate::tests_support::file_uri(
            dir.path(),
            "test.db",
        ))
        .await;
        let steps = crate::migration_names()
            .iter()
            .position(|name| *name == "m20270102_000002_metadata_unique_keys")
            .expect("this migration is registered") as u32;
        crate::Migrator::up(&db, Some(steps))
            .await
            .expect("run prior migrations");
        (dir, db)
    }

    async fn count(db: &DatabaseConnection, sql: &str) -> i64 {
        db.query_one_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            sql,
        ))
        .await
        .expect("query count")
        .expect("row")
        .try_get::<i64>("", "c")
        .expect("count column")
    }

    /// Duplicate rows created by the old select-then-insert paths are collapsed
    /// to the newest row per business key; other repositories are untouched.
    #[tokio::test]
    async fn duplicates_are_collapsed_to_the_newest_row_before_unique_indexes() {
        let (_dir, db) = before_this_migration().await;
        db.execute_unprepared("PRAGMA foreign_keys = OFF")
            .await
            .expect("disable foreign keys");
        for sql in [
            "INSERT INTO metadata_config (repo_id, enabled, tags_enabled, created_at) \
             VALUES ('repo-1', 0, 1, 1)",
            "INSERT INTO metadata_config (repo_id, enabled, tags_enabled, created_at) \
             VALUES ('repo-1', 1, 0, 2)",
            "INSERT INTO metadata_config (repo_id, enabled, tags_enabled, created_at) \
             VALUES ('repo-2', 0, 1, 3)",
            "INSERT INTO metadata_records (repo_id, file_path, record_key, record_value, \
             created_at, updated_at) VALUES ('repo-1', '/a.txt', 'desc', 'old', 1, 1)",
            "INSERT INTO metadata_records (repo_id, file_path, record_key, record_value, \
             created_at, updated_at) VALUES ('repo-1', '/a.txt', 'desc', 'new', 2, 2)",
            "INSERT INTO metadata_records (repo_id, file_path, record_key, record_value, \
             created_at, updated_at) VALUES ('repo-1', '/b.txt', 'desc', 'b', 1, 1)",
            "INSERT INTO thumbnails (repo_id, path, size, format, fs_id, file_modified_at, created_at) \
             VALUES ('repo-1', '/pic.png', 48, 'png', '', 1, 1)",
            "INSERT INTO thumbnails (repo_id, path, size, format, fs_id, file_modified_at, created_at) \
             VALUES ('repo-1', '/pic.png', 48, 'jpeg', '', 2, 2)",
            "INSERT INTO thumbnails (repo_id, path, size, format, fs_id, file_modified_at, created_at) \
             VALUES ('repo-1', '/pic.png', 640, 'png', '', 1, 1)",
        ] {
            db.execute_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                sql,
            ))
            .await
            .expect("seed duplicate");
        }

        crate::Migrator::up(&db, None)
            .await
            .expect("apply this migration");

        assert_eq!(
            count(&db, "SELECT COUNT(*) AS c FROM metadata_config").await,
            2
        );
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) AS c FROM metadata_config \
                 WHERE repo_id = 'repo-1' AND enabled = 1 AND tags_enabled = 0"
            )
            .await,
            1,
            "the newest metadata_config row must be kept"
        );
        assert_eq!(
            count(&db, "SELECT COUNT(*) AS c FROM metadata_records").await,
            2
        );
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) AS c FROM metadata_records \
                 WHERE repo_id = 'repo-1' AND file_path = '/a.txt' \
                   AND record_key = 'desc' AND record_value = 'new'"
            )
            .await,
            1,
            "the newest metadata record value must be kept"
        );
        assert_eq!(
            count(&db, "SELECT COUNT(*) AS c FROM thumbnails").await,
            2
        );
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) AS c FROM thumbnails \
                 WHERE repo_id = 'repo-1' AND path = '/pic.png' AND size = 48 \
                   AND format = 'jpeg'"
            )
            .await,
            1,
            "the newest thumbnail row must be kept"
        );

        // The business keys are now enforced by the database.
        for sql in [
            "INSERT INTO metadata_config (repo_id, enabled, tags_enabled, created_at) \
             VALUES ('repo-1', 0, 0, 9)",
            "INSERT INTO metadata_records (repo_id, file_path, record_key, record_value, \
             created_at, updated_at) VALUES ('repo-1', '/a.txt', 'desc', 'dup', 9, 9)",
            "INSERT INTO thumbnails (repo_id, path, size, format, fs_id, file_modified_at, created_at) \
             VALUES ('repo-1', '/pic.png', 48, 'png', '', 9, 9)",
        ] {
            assert!(
                db.execute_raw(Statement::from_string(
                    DatabaseBackend::Sqlite,
                    sql,
                ))
                .await
                .is_err(),
                "duplicate business key must be rejected: {sql}"
            );
        }
    }
}
