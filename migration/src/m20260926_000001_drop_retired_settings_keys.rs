use sea_orm_migration::prelude::*;

/// Drop settings rows whose key no longer exists in the catalog.
///
/// `index.sandbox` was the four-value policy that once decided whether a document could
/// be parsed; it is replaced by the `sandbox.enabled` switch and by what the host
/// measures. Nothing reads it, so the row is invisible to the page and every resolution
/// path — but an operator cannot see, change or delete it, and a row that looks like
/// configuration while doing nothing is worse than no row.
///
/// The key is a **frozen literal on purpose**, like the thumbnail sizes in
/// `m20260918_000002`. The catalog carried it only in the development window
/// before `settings` shipped (v0.1.16); no released database can hold the row,
/// so this is a no-op for every released database and stays in the chain for its
/// integrity. There is no `down`: the policy token has no equivalent in the new
/// model.
#[derive(DeriveMigrationName)]
pub struct Migration;

/// Every settings key this release retires.
const RETIRED_KEYS: &[&str] = &["index.sandbox"];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for key in RETIRED_KEYS {
            manager
                .get_connection()
                .execute_unprepared(&format!("DELETE FROM settings WHERE key = '{key}'"))
                .await?;
        }
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement};
    use sea_orm_migration::MigratorTrait;

    /// A database migrated up to — but not including — this migration.
    async fn before_this_migration() -> (tempfile::TempDir, DatabaseConnection) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = crate::tests_support::connect(&crate::tests_support::file_uri(
            dir.path(),
            "test.db",
        ))
        .await;
        let steps = crate::migration_names()
            .iter()
            .position(|name| *name == "m20260926_000001_drop_retired_settings_keys")
            .expect("this migration is registered") as u32;
        crate::Migrator::up(&db, Some(steps))
            .await
            .expect("run prior migrations");
        (dir, db)
    }

    async fn keys(db: &DatabaseConnection) -> Vec<String> {
        let rows = db
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT key FROM settings ORDER BY key",
            ))
            .await
            .expect("select keys");
        rows.into_iter()
            .map(|row| row.try_get::<String>("", "key").expect("key"))
            .collect()
    }

    async fn insert(db: &DatabaseConnection, key: &str, value: &str) {
        db.execute_unprepared(&format!(
            "INSERT INTO settings (key, value, updated_at) VALUES ('{key}', '{value}', 0)"
        ))
        .await
        .expect("insert a pre-migration setting");
    }

    /// The retired key goes; every live key stays, whatever it is.
    #[tokio::test]
    async fn drops_only_the_retired_keys() {
        let (_dir, db) = before_this_migration().await;

        insert(&db, "index.sandbox", "strict").await;
        insert(&db, "sandbox.enabled", "true").await;
        insert(&db, "index.enabled", "true").await;

        crate::Migrator::up(&db, None)
            .await
            .expect("apply this migration");

        assert_eq!(
            keys(&db).await,
            vec!["index.enabled".to_string(), "sandbox.enabled".to_string()]
        );

        let _ = db.close().await;
    }
}
