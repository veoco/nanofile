use sea_orm_migration::prelude::*;

/// Remember which file object a cached thumbnail was generated from.
///
/// The cache was keyed by `(repo, path, size)` with a freshness comparison on
/// the source mtime. A replacement upload whose mtime is equal to or older than
/// the cached one (same-second edits, client-supplied `last_modify`) therefore
/// served the previous image. The `fs_id` is the content identity: a hit now
/// requires the cached row to describe the file currently at the path. Existing
/// rows keep the empty default and are regenerated once on first request.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Thumbnails::Table)
                    .add_column(
                        ColumnDef::new(Thumbnails::FsId)
                            .string()
                            .not_null()
                            .default(""),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Thumbnails::Table)
                    .drop_column(Thumbnails::FsId)
                    .to_owned(),
            )
            .await
    }
}

#[derive(Iden)]
enum Thumbnails {
    Table,
    FsId,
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
            .position(|name| *name == "m20270102_000001_add_thumbnail_fs_id")
            .expect("this migration is registered") as u32;
        crate::Migrator::up(&db, Some(steps))
            .await
            .expect("run prior migrations");
        (dir, db)
    }

    #[tokio::test]
    async fn existing_rows_get_an_empty_fs_id_and_survive_upgrade() {
        let (_dir, db) = before_this_migration().await;
        db.execute_unprepared("PRAGMA foreign_keys = OFF")
            .await
            .expect("disable foreign keys");
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "INSERT INTO thumbnails (repo_id, path, size, format, file_modified_at, created_at) \
             VALUES ('repo-1', '/old.png', 48, 'png', 10, 10)",
        ))
        .await
        .expect("seed thumbnail");

        crate::Migrator::up(&db, None)
            .await
            .expect("apply this migration");

        let rows = db
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT fs_id FROM thumbnails",
            ))
            .await
            .expect("select fs_id");
        assert_eq!(rows.len(), 1, "the existing cache row must be kept");
        assert_eq!(
            rows[0]
                .try_get::<String>("", "fs_id")
                .expect("fs_id column"),
            "",
            "legacy rows cannot claim to match a current file object"
        );

        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "UPDATE thumbnails SET fs_id = 'abc' WHERE repo_id = 'repo-1'",
        ))
        .await
        .expect("set fs_id");
        let rows = db
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT fs_id FROM thumbnails",
            ))
            .await
            .expect("select fs_id");
        assert_eq!(rows[0].try_get::<String>("", "fs_id").unwrap(), "abc");
    }
}
