use sea_orm_migration::prelude::*;

/// Record when an unverified TOTP setup was started, so an abandoned one expires
/// instead of leaving a readable seed on the account until it is enabled.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(User2fa::Table)
                    .add_column(ColumnDef::new(User2fa::PendingSince).big_integer().null())
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(User2fa::Table)
                    .drop_column(User2fa::PendingSince)
                    .to_owned(),
            )
            .await
    }
}

#[derive(Iden)]
enum User2fa {
    #[iden = "user_2fa"]
    Table,
    PendingSince,
}
