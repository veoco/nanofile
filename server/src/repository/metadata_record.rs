use async_trait::async_trait;
use sea_orm::{
    ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set, sea_query::OnConflict,
};
use std::sync::Arc;

use base::error::AppError;
use infra::entity::metadata_record;

#[async_trait]
pub trait MetadataRecordRepository: Send + Sync {
    async fn find_by_repo_id(&self, repo_id: &str)
    -> Result<Vec<metadata_record::Model>, AppError>;
    async fn find_by_repo_and_path(
        &self,
        repo_id: &str,
        file_path: &str,
    ) -> Result<Vec<metadata_record::Model>, AppError>;
    async fn upsert(
        &self,
        repo_id: &str,
        file_path: &str,
        key: &str,
        value: Option<&str>,
    ) -> Result<(), AppError>;
    /// Store multiple (key, value) pairs for a file path.
    async fn upsert_many(
        &self,
        repo_id: &str,
        file_path: &str,
        fields: &[(String, Option<String>)],
    ) -> Result<(), AppError>;
}

pub struct DbMetadataRecordRepository {
    db: Arc<DatabaseConnection>,
}

impl DbMetadataRecordRepository {
    pub fn new(db: Arc<DatabaseConnection>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl MetadataRecordRepository for DbMetadataRecordRepository {
    async fn find_by_repo_id(
        &self,
        repo_id: &str,
    ) -> Result<Vec<metadata_record::Model>, AppError> {
        Ok(metadata_record::Entity::find()
            .filter(metadata_record::Column::RepoId.eq(repo_id))
            .all(self.db.as_ref())
            .await?)
    }

    async fn find_by_repo_and_path(
        &self,
        repo_id: &str,
        file_path: &str,
    ) -> Result<Vec<metadata_record::Model>, AppError> {
        Ok(metadata_record::Entity::find()
            .filter(metadata_record::Column::RepoId.eq(repo_id))
            .filter(metadata_record::Column::FilePath.eq(file_path))
            .all(self.db.as_ref())
            .await?)
    }

    async fn upsert(
        &self,
        repo_id: &str,
        file_path: &str,
        key: &str,
        value: Option<&str>,
    ) -> Result<(), AppError> {
        let db = self.db.as_ref();
        let now = chrono::Utc::now().timestamp();
        // A single upsert keyed by (repo, path, record_key): deleting and then
        // inserting left a window with no row and could duplicate under
        // concurrency while the business key was unenforced.
        metadata_record::Entity::insert(metadata_record::ActiveModel {
            id: sea_orm::NotSet,
            repo_id: Set(repo_id.to_string()),
            file_path: Set(file_path.to_string()),
            record_key: Set(key.to_string()),
            record_value: Set(value.map(str::to_string)),
            created_at: Set(now),
            updated_at: Set(now),
        })
        .on_conflict(
            OnConflict::columns([
                metadata_record::Column::RepoId,
                metadata_record::Column::FilePath,
                metadata_record::Column::RecordKey,
            ])
            .update_columns([
                metadata_record::Column::RecordValue,
                metadata_record::Column::UpdatedAt,
            ])
            .to_owned(),
        )
        .exec(db)
        .await?;
        Ok(())
    }

    async fn upsert_many(
        &self,
        repo_id: &str,
        file_path: &str,
        fields: &[(String, Option<String>)],
    ) -> Result<(), AppError> {
        if fields.is_empty() {
            return Ok(());
        }
        let db = self.db.as_ref();
        let now = chrono::Utc::now().timestamp();

        // Duplicate keys in one request would make SQLite reject the upsert
        // ("cannot affect row a second time"); the last value wins, matching
        // applying the fields in order.
        let mut unique: std::collections::BTreeMap<&str, Option<&str>> =
            std::collections::BTreeMap::new();
        for (key, value) in fields {
            unique.insert(key.as_str(), value.as_deref());
        }
        let models: Vec<metadata_record::ActiveModel> = unique
            .into_iter()
            .map(|(key, value)| metadata_record::ActiveModel {
                id: sea_orm::NotSet,
                repo_id: Set(repo_id.to_string()),
                file_path: Set(file_path.to_string()),
                record_key: Set(key.to_string()),
                record_value: Set(value.map(str::to_string)),
                created_at: Set(now),
                updated_at: Set(now),
            })
            .collect();

        // One atomic multi-row upsert: every field is inserted or updated in a
        // single statement, so a failure cannot leave a half-updated record.
        metadata_record::Entity::insert_many(models)
            .on_conflict(
                OnConflict::columns([
                    metadata_record::Column::RepoId,
                    metadata_record::Column::FilePath,
                    metadata_record::Column::RecordKey,
                ])
                .update_columns([
                    metadata_record::Column::RecordValue,
                    metadata_record::Column::UpdatedAt,
                ])
                .to_owned(),
            )
            .exec(db)
            .await?;
        Ok(())
    }
}
