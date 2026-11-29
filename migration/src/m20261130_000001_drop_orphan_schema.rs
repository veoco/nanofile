use sea_orm::ConnectionTrait;
use sea_orm_migration::prelude::*;

/// Drop the schema objects that no code reads or writes any more.
///
/// * `wiki2_publish` was created for a wiki publish feature that was removed
///   before the release that first shipped the table, so every database since
///   then carries an empty table nothing touches.
/// * `repos.type` was added for wiki repositories; the wiki feature is gone and
///   the column only ever received the constant `"repo"`, while `idx_repos_type`
///   indexes that constant.
/// * `users.is_staff`, `users.storage_total`, `users.storage_usage` and
///   `commits.encrypted` date back to the first release and no code has ever read
///   them.
///
/// The identifiers are frozen literals on purpose, like the other cleanup
/// migrations: this removes what an older release created, not what the current
/// entity definitions happen to name. `down` recreates the structures; it cannot
/// restore data, because none of these columns was ever written by this codebase.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();

        db.execute_unprepared("DROP TABLE IF EXISTS wiki2_publish")
            .await?;
        db.execute_unprepared("DROP INDEX IF EXISTS idx_repos_type")
            .await?;
        db.execute_unprepared("DROP INDEX IF EXISTS idx_repos_owner_type")
            .await?;

        for (table, column) in [
            ("repos", "type"),
            ("users", "is_staff"),
            ("users", "storage_total"),
            ("users", "storage_usage"),
            ("commits", "encrypted"),
        ] {
            if has_column(db, table, column).await? {
                db.execute_unprepared(&format!(
                    r#"ALTER TABLE "{table}" DROP COLUMN "{column}""#
                ))
                .await?;
            }
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();

        db.execute_unprepared(
            "ALTER TABLE repos ADD COLUMN type varchar(20) NOT NULL DEFAULT 'repo'",
        )
        .await?;
        db.execute_unprepared(
            "ALTER TABLE users ADD COLUMN is_staff boolean NOT NULL DEFAULT 0",
        )
        .await?;
        db.execute_unprepared(
            "ALTER TABLE users ADD COLUMN storage_total bigint NOT NULL DEFAULT 0",
        )
        .await?;
        db.execute_unprepared(
            "ALTER TABLE users ADD COLUMN storage_usage bigint NOT NULL DEFAULT 0",
        )
        .await?;
        db.execute_unprepared("ALTER TABLE commits ADD COLUMN encrypted varchar(16)")
            .await?;
        db.execute_unprepared("CREATE INDEX IF NOT EXISTS idx_repos_type ON repos (type)")
            .await?;
        db.execute_unprepared(
            "CREATE INDEX IF NOT EXISTS idx_repos_owner_type ON repos (owner_id, type)",
        )
        .await?;
        db.execute_unprepared(
            "CREATE TABLE IF NOT EXISTS wiki2_publish (\
                 repo_id varchar(36) NOT NULL PRIMARY KEY, \
                 publish_url varchar(40) NOT NULL UNIQUE, \
                 username varchar(255) NOT NULL, \
                 created_at bigint NOT NULL, \
                 visit_count integer NOT NULL DEFAULT 0, \
                 enable_server_render boolean NOT NULL DEFAULT 0, \
                 CONSTRAINT fk_wiki2_publish_repo_id FOREIGN KEY (repo_id) \
                     REFERENCES repos (id) ON DELETE CASCADE\
             )",
        )
        .await?;
        Ok(())
    }
}

async fn has_column<C>(
    db: &C,
    table: &str,
    column: &str,
) -> Result<bool, DbErr>
where
    C: ConnectionTrait,
{
    use sea_orm::{DbBackend, Statement};

    let rows = db
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            format!("SELECT name FROM pragma_table_info('{table}')"),
        ))
        .await?;
    Ok(rows.iter().any(|row| {
        row.try_get::<String>("", "name")
            .is_ok_and(|name| name == column)
    }))
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};
    use sea_orm_migration::MigratorTrait;

    const CLEANUP: &str = "m20261130_000001_drop_orphan_schema";

    #[tokio::test]
    async fn the_orphan_schema_objects_are_gone_after_the_cleanup() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = crate::tests_support::connect(&crate::tests_support::file_uri(
            dir.path(),
            "test.db",
        ))
        .await;

        // Stop before this migration so the old schema is present when it runs.
        let steps = crate::migration_names()
            .iter()
            .position(|name| *name == CLEANUP)
            .expect("the cleanup migration is registered") as u32;
        crate::Migrator::up(&db, Some(steps))
            .await
            .expect("run the migrations before the cleanup");
        assert!(table_exists(&db, "wiki2_publish").await);
        assert!(column_exists(&db, "repos", "type").await);

        crate::Migrator::up(&db, None).await.expect("run the cleanup");

        assert!(!table_exists(&db, "wiki2_publish").await);
        assert!(!index_exists(&db, "idx_repos_type").await);
        assert!(!index_exists(&db, "idx_repos_owner_type").await);
        for (table, column) in [
            ("repos", "type"),
            ("users", "is_staff"),
            ("users", "storage_total"),
            ("users", "storage_usage"),
            ("commits", "encrypted"),
        ] {
            assert!(
                !column_exists(&db, table, column).await,
                "{table}.{column} must be gone"
            );
        }
    }

    async fn count(db: &sea_orm::DatabaseConnection, sql: &str) -> i64 {
        db.query_one_raw(Statement::from_string(DbBackend::Sqlite, sql.to_string()))
            .await
            .expect("query")
            .expect("one row")
            .try_get("", "n")
            .expect("count column")
    }

    async fn table_exists(db: &sea_orm::DatabaseConnection, name: &str) -> bool {
        count(
            db,
            &format!(
                "SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'table' AND name = '{name}'"
            ),
        )
        .await
            > 0
    }

    async fn index_exists(db: &sea_orm::DatabaseConnection, name: &str) -> bool {
        count(
            db,
            &format!(
                "SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'index' AND name = '{name}'"
            ),
        )
        .await
            > 0
    }

    async fn column_exists(db: &sea_orm::DatabaseConnection, table: &str, column: &str) -> bool {
        use sea_orm::DbBackend;

        let rows = db
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                format!("SELECT name FROM pragma_table_info('{table}')"),
            ))
            .await
            .expect("pragma_table_info");
        rows.iter().any(|row| {
            row.try_get::<String>("", "name")
                .is_ok_and(|name| name == column)
        })
    }
}
