use sea_orm::{ConnectionTrait, DbBackend, Statement};
use sea_orm_migration::prelude::*;

/// Preserve the pre-0.1.9 flat `file_tags` rows before
/// `m20260808_000001_create_repo_tags` drops that table.
///
/// The later redesign replaces `(repo_id, file_path, tag_name)` with a
/// repository-scoped tag definition plus an association row. The old table is
/// dropped by a migration that has already shipped, so a direct upgrade from
/// 0.1.0–0.1.8 needs to copy the rows somewhere the redesign cannot destroy.
/// This migration runs immediately before the drop; a matching backfill
/// migration runs after all schema changes and turns the staging rows into the
/// new tag model.
///
/// Databases that never had the old schema (fresh installs and databases
/// already on 0.1.9+) simply get an empty staging table.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        db.execute_unprepared(
            "CREATE TABLE IF NOT EXISTS legacy_file_tag_staging (\
             id INTEGER NOT NULL PRIMARY KEY, \
             repo_id char(36) NOT NULL, \
             file_path text NOT NULL, \
             tag_name varchar(64) NOT NULL, \
             created_at big_integer NOT NULL)",
        )
        .await?;

        let columns = db
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                "PRAGMA table_info(file_tags)",
            ))
            .await?;
        let is_legacy_schema = columns.iter().any(|column| {
            column
                .try_get::<String>("", "name")
                .is_ok_and(|name| name == "tag_name")
        });
        if is_legacy_schema {
            // `INSERT OR IGNORE` makes a retried migration (one that copied
            // rows but did not get marked applied) idempotent.
            db.execute_unprepared(
                "INSERT OR IGNORE INTO legacy_file_tag_staging \
                 (id, repo_id, file_path, tag_name, created_at) \
                 SELECT id, repo_id, file_path, tag_name, created_at FROM file_tags",
            )
            .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE IF EXISTS legacy_file_tag_staging")
            .await?;
        Ok(())
    }
}
