use async_trait::async_trait;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set, Statement, TransactionTrait,
};
use std::sync::Arc;

use base::error::AppError;
use infra::entity::file_tag;
use infra::entity::repo_tag;

#[derive(Clone, Debug)]
pub struct TagOnPath {
    pub file_path: String,
    pub tag_id: i32,
    pub tag_name: String,
    pub tag_color: String,
    pub tag_source: String,
    pub tag_label_key: Option<String>,
}

#[async_trait]
pub trait FileTagRepository: Send + Sync {
    async fn find_by_repo_id(&self, repo_id: &str) -> Result<Vec<file_tag::Model>, AppError>;
    async fn find_by_repo_and_path(
        &self,
        repo_id: &str,
        file_path: &str,
    ) -> Result<Vec<file_tag::Model>, AppError>;
    /// Files carrying a tag, in stable id order; `start`/`limit` push pagination down to SQL.
    async fn find_by_repo_and_tag_id(
        &self,
        repo_id: &str,
        tag_id: i32,
        start: Option<usize>,
        limit: Option<usize>,
    ) -> Result<Vec<file_tag::Model>, AppError>;
    async fn delete_by_id(&self, id: i32) -> Result<(), AppError>;
    async fn set_for_path(
        &self,
        repo_id: &str,
        file_path: &str,
        tag_ids: &[i32],
    ) -> Result<(), AppError>;
    async fn set_for_paths(
        &self,
        repo_id: &str,
        entries: &[(String, Vec<i32>)],
    ) -> Result<(), AppError>;
    /// Remove all tag rows for a path and everything below it (delete cleanup).
    async fn delete_by_path_prefix(&self, repo_id: &str, path: &str) -> Result<(), AppError>;
    /// After a rename/move, update tag rows whose path starts with the old path.
    async fn update_paths_for_rename(
        &self,
        old_path: &str,
        new_path: &str,
        repo_id: &str,
    ) -> Result<(), AppError>;
    async fn find_tag_details_by_paths(
        &self,
        repo_id: &str,
        paths: &[String],
    ) -> Result<Vec<TagOnPath>, AppError>;
}

pub struct DbFileTagRepository {
    db: Arc<DatabaseConnection>,
}

impl DbFileTagRepository {
    pub fn new(db: Arc<DatabaseConnection>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl FileTagRepository for DbFileTagRepository {
    async fn find_by_repo_id(&self, repo_id: &str) -> Result<Vec<file_tag::Model>, AppError> {
        Ok(file_tag::Entity::find()
            .filter(file_tag::Column::RepoId.eq(repo_id))
            .all(self.db.as_ref())
            .await?)
    }

    async fn find_by_repo_and_path(
        &self,
        repo_id: &str,
        file_path: &str,
    ) -> Result<Vec<file_tag::Model>, AppError> {
        Ok(file_tag::Entity::find()
            .filter(file_tag::Column::RepoId.eq(repo_id))
            .filter(file_tag::Column::FilePath.eq(file_path))
            .all(self.db.as_ref())
            .await?)
    }

    async fn find_by_repo_and_tag_id(
        &self,
        repo_id: &str,
        tag_id: i32,
        start: Option<usize>,
        limit: Option<usize>,
    ) -> Result<Vec<file_tag::Model>, AppError> {
        let mut q = file_tag::Entity::find()
            .filter(file_tag::Column::RepoId.eq(repo_id))
            .filter(file_tag::Column::RepoTagId.eq(tag_id))
            .order_by_asc(file_tag::Column::Id);
        if let Some(offset) = start {
            q = q.offset(offset as u64);
        }
        if let Some(l) = limit {
            q = q.limit(l as u64);
        }
        Ok(q.all(self.db.as_ref()).await?)
    }

    async fn delete_by_id(&self, id: i32) -> Result<(), AppError> {
        file_tag::Entity::delete_many()
            .filter(file_tag::Column::Id.eq(id))
            .exec(self.db.as_ref())
            .await?;
        Ok(())
    }

    async fn set_for_path(
        &self,
        repo_id: &str,
        file_path: &str,
        tag_ids: &[i32],
    ) -> Result<(), AppError> {
        // One transaction: a replace that deletes the old rows and then fails to
        // write the new ones must not leave the file untagged.
        let txn = self.db.begin().await?;
        file_tag::Entity::delete_many()
            .filter(file_tag::Column::RepoId.eq(repo_id))
            .filter(file_tag::Column::FilePath.eq(file_path))
            .exec(&txn)
            .await?;

        // Dedupe ids: duplicates would otherwise create duplicate rows (file_tags has no unique
        // constraint).
        let unique: std::collections::HashSet<i32> = tag_ids.iter().copied().collect();
        if unique.is_empty() {
            txn.commit().await?;
            return Ok(());
        }

        let now = chrono::Utc::now().timestamp();
        let models: Vec<file_tag::ActiveModel> = unique
            .into_iter()
            .map(|tag_id| file_tag::ActiveModel {
                id: sea_orm::NotSet,
                repo_id: Set(repo_id.to_string()),
                file_path: Set(file_path.to_string()),
                repo_tag_id: Set(tag_id),
                created_at: Set(now),
            })
            .collect();
        file_tag::Entity::insert_many(models).exec(&txn).await?;
        txn.commit().await?;
        Ok(())
    }

    async fn set_for_paths(
        &self,
        repo_id: &str,
        entries: &[(String, Vec<i32>)],
    ) -> Result<(), AppError> {
        if entries.is_empty() {
            return Ok(());
        }
        // One transaction for the whole batch replace: a failure midway must not
        // leave some paths untagged and others with both old and new rows.
        let txn = self.db.begin().await?;

        // Delete existing rows for all paths in one batched DELETE, chunked under SQLite's
        // variable limit.
        const IN_BATCH: usize = 500;
        let paths: Vec<&str> = entries.iter().map(|(p, _)| p.as_str()).collect();
        for chunk in paths.chunks(IN_BATCH) {
            file_tag::Entity::delete_many()
                .filter(file_tag::Column::RepoId.eq(repo_id))
                .filter(file_tag::Column::FilePath.is_in(chunk.to_vec()))
                .exec(&txn)
                .await?;
        }

        let mut seen: std::collections::HashSet<(String, i32)> = std::collections::HashSet::new();
        let now = chrono::Utc::now().timestamp();
        let mut models: Vec<file_tag::ActiveModel> = Vec::new();
        for (file_path, tag_ids) in entries {
            for tag_id in tag_ids {
                if seen.insert((file_path.clone(), *tag_id)) {
                    models.push(file_tag::ActiveModel {
                        id: sea_orm::NotSet,
                        repo_id: Set(repo_id.to_string()),
                        file_path: Set(file_path.clone()),
                        repo_tag_id: Set(*tag_id),
                        created_at: Set(now),
                    });
                }
            }
        }
        if !models.is_empty() {
            file_tag::Entity::insert_many(models).exec(&txn).await?;
        }
        txn.commit().await?;
        Ok(())
    }

    async fn delete_by_path_prefix(&self, repo_id: &str, path: &str) -> Result<(), AppError> {
        let base = crate::repository::path_prefix::normalize_path(path)?;
        let predicate = crate::repository::path_prefix::scope_predicate("file_path", &base, "$2");
        let sql = format!("DELETE FROM file_tags WHERE repo_id = $1 AND {predicate}");
        self.db
            .as_ref()
            .execute_raw(Statement::from_sql_and_values(
                self.db.as_ref().get_database_backend(),
                sql,
                [repo_id.into(), base.into()],
            ))
            .await?;
        Ok(())
    }

    async fn update_paths_for_rename(
        &self,
        old_path: &str,
        new_path: &str,
        repo_id: &str,
    ) -> Result<(), AppError> {
        let (old_path, new_path) =
            crate::repository::path_prefix::normalize_rename_paths(old_path, new_path)?;
        let predicate =
            crate::repository::path_prefix::scope_predicate("file_path", &old_path, "$2");
        let expression = crate::repository::path_prefix::rename_expression("file_path", "$1", "$2");
        let sql = format!(
            "UPDATE file_tags SET file_path = {expression} \
             WHERE repo_id = $3 AND {predicate}"
        );
        self.db
            .as_ref()
            .execute_raw(Statement::from_sql_and_values(
                self.db.as_ref().get_database_backend(),
                sql,
                [new_path.into(), old_path.into(), repo_id.into()],
            ))
            .await?;
        Ok(())
    }

    async fn find_tag_details_by_paths(
        &self,
        repo_id: &str,
        paths: &[String],
    ) -> Result<Vec<TagOnPath>, AppError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        // Chunk the IN list to stay under SQLite's ~999 variable limit.
        const IN_BATCH: usize = 500;
        let mut out = Vec::new();
        for chunk in paths.chunks(IN_BATCH) {
            let rows = file_tag::Entity::find()
                .filter(file_tag::Column::RepoId.eq(repo_id))
                .filter(file_tag::Column::FilePath.is_in(chunk))
                .find_also_related(repo_tag::Entity)
                .all(self.db.as_ref())
                .await?;

            for (ft, tag) in rows {
                if let Some(tag) = tag {
                    out.push(TagOnPath {
                        file_path: ft.file_path,
                        tag_id: tag.id,
                        tag_name: tag.name,
                        tag_color: tag.color,
                        tag_source: tag.source,
                        tag_label_key: tag.label_key,
                    });
                }
            }
        }
        Ok(out)
    }
}
