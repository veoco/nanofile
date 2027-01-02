use sea_orm_migration::prelude::*;

/// Tie each one-time client-login handoff token to the account that minted it.
///
/// Until now the row carried only the email (`username`), so account-level
/// revocation could not address it by user id and an old token could be matched
/// against a later account created with the same address. The tokens live for
/// 30 seconds, so rows that cannot be linked during the upgrade are expired
/// leftovers and are removed rather than kept ambiguously.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        db.execute_unprepared(
            "ALTER TABLE client_login_tokens ADD COLUMN user_id INTEGER \
             REFERENCES users(id) ON DELETE CASCADE",
        )
        .await?;
        db.execute_unprepared(
            "UPDATE client_login_tokens SET user_id = \
             (SELECT id FROM users WHERE users.email = client_login_tokens.username)",
        )
        .await?;
        db.execute_unprepared("DELETE FROM client_login_tokens WHERE user_id IS NULL")
            .await?;
        db.execute_unprepared(
            "CREATE INDEX IF NOT EXISTS idx_client_login_tokens_user_id \
             ON client_login_tokens (user_id)",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        db.execute_unprepared("DROP INDEX IF EXISTS idx_client_login_tokens_user_id")
            .await?;
        db.execute_unprepared("ALTER TABLE client_login_tokens DROP COLUMN user_id")
            .await?;
        Ok(())
    }
}
