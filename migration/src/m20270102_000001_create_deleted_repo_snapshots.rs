use sea_orm_migration::prelude::*;

/// A JSON snapshot of the library-scoped rows that a trash restore must bring
/// back: repository attributes (including client-side encryption parameters),
/// members, tags, stars and metadata/face-scan state. The content archive has
/// its own tables; this row is written in the same delete transaction.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(DeletedRepoSnapshots::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(DeletedRepoSnapshots::RepoId)
                            .char_len(36)
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(DeletedRepoSnapshots::SnapshotVersion)
                            .integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(DeletedRepoSnapshots::Data)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(DeletedRepoSnapshots::CreatedAt)
                            .big_integer()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(
                Table::drop()
                    .table(DeletedRepoSnapshots::Table)
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}

#[derive(DeriveIden)]
enum DeletedRepoSnapshots {
    Table,
    RepoId,
    SnapshotVersion,
    Data,
    CreatedAt,
}
