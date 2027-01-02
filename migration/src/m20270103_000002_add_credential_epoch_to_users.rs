use sea_orm_migration::prelude::*;

/// Monotonic per-account credential generation.
///
/// It is bumped whenever the account's credentials are revoked (password change
/// or reset, 2FA enablement, deactivation, account deletion, device wipe, ...).
/// Credentials that cannot be deleted with a row — notably the 3-day
/// notification JWT — embed the epoch they were issued under and are refused as
/// soon as it no longer matches.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE users ADD COLUMN credential_epoch BIGINT NOT NULL DEFAULT 0",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE users DROP COLUMN credential_epoch")
            .await?;
        Ok(())
    }
}
