use sea_orm::{ConnectionTrait, DbBackend, Statement};
use sea_orm_migration::prelude::*;

/// Turn the flat tags staged before the 0.1.9 tag redesign into the current
/// `repo_tags` + `file_tags` model.
///
/// Runs after every schema change so both the tag-definition table and its
/// `source`/`label_key` columns exist. Every legacy `(repo_id, tag_name)` pair
/// becomes one manual tag definition; each legacy file association points at
/// that definition. Orphaned rows (a repository deleted before the upgrade) are
/// ignored rather than recreated. The staging table is dropped after the copy,
/// so a second run is a no-op.
#[derive(DeriveMigrationName)]
pub struct Migration;

async fn table_exists(db: &impl ConnectionTrait, table: &str) -> Result<bool, DbErr> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = $1",
            vec![table.to_owned().into()],
        ))
        .await?;
    Ok(row
        .map(|row| row.try_get_by_index::<i64>(0).unwrap_or(0) > 0)
        .unwrap_or(false))
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        if !table_exists(db, "legacy_file_tag_staging").await? {
            return Ok(());
        }

        // The unique (repo_id, name) index on repo_tags makes the definition
        // insert idempotent. The earliest legacy use supplies created_at, and
        // the schema default supplies source='manual' and a NULL label_key.
        db.execute_unprepared(
            "INSERT OR IGNORE INTO repo_tags (repo_id, name, color, created_at) \
             SELECT s.repo_id, s.tag_name, '#e6e6e6', MIN(s.created_at) \
             FROM legacy_file_tag_staging s \
             JOIN repos r ON r.id = s.repo_id \
             GROUP BY s.repo_id, s.tag_name",
        )
        .await?;

        // No unique index guards file_tags associations, so guard the backfill
        // explicitly; this also keeps a retried migration from duplicating rows.
        db.execute_unprepared(
            "INSERT INTO file_tags (repo_id, file_path, repo_tag_id, created_at) \
             SELECT s.repo_id, s.file_path, rt.id, s.created_at \
             FROM legacy_file_tag_staging s \
             JOIN repos r ON r.id = s.repo_id \
             JOIN repo_tags rt ON rt.repo_id = s.repo_id AND rt.name = s.tag_name \
             WHERE NOT EXISTS ( \
                 SELECT 1 FROM file_tags ft \
                 WHERE ft.repo_id = s.repo_id AND ft.file_path = s.file_path \
                   AND ft.repo_tag_id = rt.id \
             )",
        )
        .await?;

        db.execute_unprepared("DROP TABLE legacy_file_tag_staging")
            .await?;
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        // The backfill is lossy in reverse (the old flat schema has no place for
        // tag definitions/colors); downgrading is not supported beyond the
        // schema down migrations.
        Ok(())
    }
}
