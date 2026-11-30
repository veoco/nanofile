use sea_orm::ConnectionTrait;
use sea_orm_migration::prelude::*;

/// Drop the columns that this codebase only ever wrote and never read.
///
/// * `user_2fa.algorithm`, `.digits` and `.period` were fixed at setup time to
///   `SHA1`/6/30 and TOTP verification never consulted them; `.enabled_at`
///   recorded when 2FA was switched on and had no reader either.
/// * `avatars.avatar_file_name` and `.mime_type` described the uploaded original,
///   while the served bytes re-derive both from the file on disk.
/// * `users.invited_by` duplicated the inviter already recorded on the invitation
///   code row (`used_by`); nothing read the column.
///
/// The identifiers are frozen literals on purpose, like the other cleanup
/// migrations: this removes what an older release created, not what the current
/// entity definitions happen to name. `down` recreates the structures with
/// placeholder defaults where the original column was `NOT NULL` without one; it
/// cannot restore data, because none of these columns was ever read.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        for (table, column) in [
            ("user_2fa", "algorithm"),
            ("user_2fa", "digits"),
            ("user_2fa", "period"),
            ("user_2fa", "enabled_at"),
            ("avatars", "avatar_file_name"),
            ("avatars", "mime_type"),
            ("users", "invited_by"),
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
            "ALTER TABLE user_2fa ADD COLUMN algorithm char(6) NOT NULL DEFAULT 'SHA1'",
        )
        .await?;
        db.execute_unprepared("ALTER TABLE user_2fa ADD COLUMN digits smallint NOT NULL DEFAULT 6")
            .await?;
        db.execute_unprepared("ALTER TABLE user_2fa ADD COLUMN period smallint NOT NULL DEFAULT 30")
            .await?;
        db.execute_unprepared("ALTER TABLE user_2fa ADD COLUMN enabled_at bigint")
            .await?;
        db.execute_unprepared(
            "ALTER TABLE avatars ADD COLUMN avatar_file_name varchar(512) NOT NULL DEFAULT ''",
        )
        .await?;
        db.execute_unprepared(
            "ALTER TABLE avatars ADD COLUMN mime_type varchar(64) NOT NULL DEFAULT ''",
        )
        .await?;
        db.execute_unprepared("ALTER TABLE users ADD COLUMN invited_by integer")
            .await?;
        Ok(())
    }
}

async fn has_column<C>(db: &C, table: &str, column: &str) -> Result<bool, DbErr>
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

    const CLEANUP: &str = "m20261130_000002_drop_write_only_columns";

    #[tokio::test]
    async fn the_write_only_columns_are_gone_and_live_data_survives() {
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
        assert!(column_exists(&db, "user_2fa", "algorithm").await);
        assert!(column_exists(&db, "avatars", "mime_type").await);
        assert!(column_exists(&db, "users", "invited_by").await);

        execute(
            &db,
            "INSERT INTO users (email, password_hash, is_active, is_admin, created_at, \
             email_verified, invited_by) \
             VALUES ('kept@example.com', 'hash', 1, 0, 1, 1, NULL)",
        )
        .await;
        execute(
            &db,
            "INSERT INTO user_2fa (user_id, totp_secret, algorithm, digits, period, enabled, \
             enabled_at) VALUES (1, 'seed', 'SHA1', 6, 30, 1, 42)",
        )
        .await;
        execute(
            &db,
            "INSERT INTO avatars (email, avatar_file_name, mime_type, file_size, date_uploaded) \
             VALUES ('kept@example.com', 'original.png', 'image/png', 123, 7)",
        )
        .await;

        crate::Migrator::up(&db, None).await.expect("run the cleanup");

        for (table, column) in [
            ("user_2fa", "algorithm"),
            ("user_2fa", "digits"),
            ("user_2fa", "period"),
            ("user_2fa", "enabled_at"),
            ("avatars", "avatar_file_name"),
            ("avatars", "mime_type"),
            ("users", "invited_by"),
        ] {
            assert!(
                !column_exists(&db, table, column).await,
                "{table}.{column} must be gone"
            );
        }

        assert_eq!(
            string_of(&db, "SELECT email FROM users").await,
            "kept@example.com"
        );
        assert_eq!(
            i64_of(&db, "SELECT enabled FROM user_2fa", "enabled").await,
            1,
            "the surviving 2FA columns must keep their values"
        );
        assert_eq!(
            i64_of(&db, "SELECT file_size FROM avatars", "file_size").await,
            123,
            "the surviving avatar columns must keep their values"
        );
    }

    async fn execute(db: &sea_orm::DatabaseConnection, sql: &str) {
        db.execute_unprepared(sql).await.expect("seed row");
    }

    async fn string_of(db: &sea_orm::DatabaseConnection, sql: &str) -> String {
        db.query_one_raw(Statement::from_string(DbBackend::Sqlite, sql.to_string()))
            .await
            .expect("query")
            .expect("one row")
            .try_get("", "email")
            .expect("string column")
    }

    async fn i64_of(db: &sea_orm::DatabaseConnection, sql: &str, column: &str) -> i64 {
        db.query_one_raw(Statement::from_string(DbBackend::Sqlite, sql.to_string()))
            .await
            .expect("query")
            .expect("one row")
            .try_get("", column)
            .expect("integer column")
    }

    async fn column_exists(db: &sea_orm::DatabaseConnection, table: &str, column: &str) -> bool {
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
