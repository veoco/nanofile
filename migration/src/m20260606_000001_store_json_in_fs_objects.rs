use sea_orm_migration::prelude::*;

/// Historical placeholder: convert zlib-compressed FS objects to JSON.
///
/// Only databases created by development builds before the first release could hold
/// compressed rows; every released version wrote JSON from the start. This migration
/// is also recorded as applied in every released database, so its body never ran on a
/// real installation. It stays in the chain — removing an applied migration breaks the
/// chain — but is a documented no-op now, which also lets the crate drop `flate2`.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
