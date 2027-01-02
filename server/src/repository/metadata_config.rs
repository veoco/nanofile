use async_trait::async_trait;
use sea_orm::{
    ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set, sea_query::OnConflict,
};
use std::sync::Arc;

use base::error::AppError;
use infra::entity::metadata_config;

#[async_trait]
pub trait MetadataConfigRepository: Send + Sync {
    async fn find_by_repo_id(
        &self,
        repo_id: &str,
    ) -> Result<Option<metadata_config::Model>, AppError>;
    async fn upsert(&self, repo_id: &str, enabled: bool) -> Result<(), AppError>;
    /// Enable/disable the file-tag feature, creating the config row if needed.
    async fn set_tags_enabled(&self, repo_id: &str, enabled: bool) -> Result<(), AppError>;
}

pub struct DbMetadataConfigRepository {
    db: Arc<DatabaseConnection>,
}

impl DbMetadataConfigRepository {
    pub fn new(db: Arc<DatabaseConnection>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl MetadataConfigRepository for DbMetadataConfigRepository {
    async fn find_by_repo_id(
        &self,
        repo_id: &str,
    ) -> Result<Option<metadata_config::Model>, AppError> {
        Ok(metadata_config::Entity::find()
            .filter(metadata_config::Column::RepoId.eq(repo_id))
            .one(self.db.as_ref())
            .await?)
    }

    async fn upsert(&self, repo_id: &str, enabled: bool) -> Result<(), AppError> {
        let db = self.db.as_ref();
        let now = chrono::Utc::now().timestamp();
        // One atomic statement keyed by the unique repo_id. A select-then-insert
        // let two concurrent first-time requests each insert a row.
        metadata_config::Entity::insert(metadata_config::ActiveModel {
            id: sea_orm::NotSet,
            repo_id: Set(repo_id.to_string()),
            enabled: Set(Some(enabled)),
            tags_enabled: Set(Some(true)),
            created_at: Set(now),
        })
        .on_conflict(
            OnConflict::column(metadata_config::Column::RepoId)
                .update_column(metadata_config::Column::Enabled)
                .to_owned(),
        )
        .exec(db)
        .await?;
        Ok(())
    }

    async fn set_tags_enabled(&self, repo_id: &str, enabled: bool) -> Result<(), AppError> {
        let db = self.db.as_ref();
        let now = chrono::Utc::now().timestamp();
        // Same atomic upsert; on conflict only the tag flag changes, leaving
        // `enabled` as the other writer left it.
        metadata_config::Entity::insert(metadata_config::ActiveModel {
            id: sea_orm::NotSet,
            repo_id: Set(repo_id.to_string()),
            enabled: Set(Some(true)),
            tags_enabled: Set(Some(enabled)),
            created_at: Set(now),
        })
        .on_conflict(
            OnConflict::column(metadata_config::Column::RepoId)
                .update_column(metadata_config::Column::TagsEnabled)
                .to_owned(),
        )
        .exec(db)
        .await?;
        Ok(())
    }
}
