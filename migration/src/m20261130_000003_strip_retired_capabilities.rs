use sea_orm::{ConnectionTrait, DbBackend, Statement};
use sea_orm_migration::prelude::*;

/// Strip the one retired capability id that a released key can still carry.
///
/// `history.write` was grantable from v0.1.15 until revision restore became
/// `operation=revert` on the file endpoint, so keys minted in that window may name
/// it. The runtime used to tolerate the id while parsing a stored list; rewriting
/// the rows once lets the parser be strict again. Every other id and the key
/// itself survive unchanged, and a key whose only id was `history.write` ends up
/// with an empty list (it never granted anything in the current build either).
///
/// The identifier is a frozen literal on purpose, like the other cleanup
/// migrations. `down` cannot know which keys originally carried it, so it does
/// nothing rather than invent data.
#[derive(DeriveMigrationName)]
pub struct Migration;

/// The retired capability id; frozen so a later catalog edit cannot change what
/// this migration rewrites.
const RETIRED_CAPABILITY: &str = "history.write";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let rows = db
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT id, capabilities FROM api_keys".to_string(),
            ))
            .await?;

        for row in &rows {
            let id: i32 = row
                .try_get("", "id")
                .map_err(|e| DbErr::Custom(e.to_string()))?;
            let capabilities: String = row
                .try_get("", "capabilities")
                .map_err(|e| DbErr::Custom(e.to_string()))?;

            let ids: Vec<&str> = capabilities.split(',').map(str::trim).collect();
            if !ids.contains(&RETIRED_CAPABILITY) {
                continue;
            }
            let kept: Vec<&str> = ids
                .into_iter()
                .filter(|id| !id.is_empty() && *id != RETIRED_CAPABILITY)
                .collect();
            db.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE api_keys SET capabilities = ? WHERE id = ?",
                [kept.join(",").into(), id.into()],
            ))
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
    use sea_orm::{ConnectionTrait, DbBackend, Statement};
    use sea_orm_migration::MigratorTrait;

    const CLEANUP: &str = "m20261130_000003_strip_retired_capabilities";

    #[tokio::test]
    async fn the_retired_capability_is_stripped_and_everything_else_survives() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = crate::tests_support::connect(&crate::tests_support::file_uri(
            dir.path(),
            "test.db",
        ))
        .await;

        let steps = crate::migration_names()
            .iter()
            .position(|name| *name == CLEANUP)
            .expect("the cleanup migration is registered") as u32;
        crate::Migrator::up(&db, Some(steps))
            .await
            .expect("run the migrations before the cleanup");

        execute(
            &db,
            "INSERT INTO users (id, email, password_hash, is_active, is_admin, created_at, \
             email_verified) VALUES (1, 'key@example.com', 'hash', 1, 0, 1, 1)",
        )
        .await;
        for (id, capabilities) in [
            (1, "history.write,file.read"),
            (2, "file.read"),
            (3, "history.write"),
            (4, "file.read, history.write"),
        ] {
            execute(
                &db,
                &format!(
                    "INSERT INTO api_keys (id, user_id, name, key_hash, key_prefix, \
                     capabilities, all_repos, created_at) VALUES ({id}, 1, 'k{id}', 'h{id}', \
                     'nk', '{capabilities}', 1, 1)"
                ),
            )
            .await;
        }

        crate::Migrator::up(&db, None).await.expect("run the cleanup");

        assert_eq!(capabilities_of(&db, 1).await, "file.read");
        assert_eq!(capabilities_of(&db, 2).await, "file.read");
        assert_eq!(capabilities_of(&db, 3).await, "");
        assert_eq!(capabilities_of(&db, 4).await, "file.read");
    }

    async fn execute(db: &sea_orm::DatabaseConnection, sql: &str) {
        db.execute_unprepared(sql).await.expect("seed row");
    }

    async fn capabilities_of(db: &sea_orm::DatabaseConnection, id: i32) -> String {
        db.query_one_raw(Statement::from_string(
            DbBackend::Sqlite,
            format!("SELECT capabilities FROM api_keys WHERE id = {id}"),
        ))
        .await
        .expect("query")
        .expect("one row")
        .try_get("", "capabilities")
        .expect("capabilities column")
    }
}
