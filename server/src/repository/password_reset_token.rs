use async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use std::sync::Arc;

use base::error::AppError;
use infra::entity::password_reset_token;

#[async_trait]
pub trait PasswordResetTokenRepository: Send + Sync {
    async fn find_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<password_reset_token::Model>, AppError>;
    async fn find_by_user(
        &self,
        user_id: i32,
    ) -> Result<Vec<password_reset_token::Model>, AppError>;
    async fn delete_by_id(&self, id: i32) -> Result<(), AppError>;

    async fn create(
        &self,
        user_id: i32,
        token_hash: String,
        created_at: i64,
        expires_at: i64,
    ) -> Result<password_reset_token::Model, AppError>;
    /// Replace every outstanding reset link of `user_id` with the new one, in one
    /// transaction: two concurrent requests must not both leave a live link.
    async fn replace_for_user(
        &self,
        user_id: i32,
        token_hash: String,
        created_at: i64,
        expires_at: i64,
    ) -> Result<(), AppError>;
    /// Atomically claim a token, returning `true` only for the caller that won.
    ///
    /// The `used = false` predicate is what makes single-use real: a caller that validates first
    /// and marks used afterwards leaves a window in which two concurrent submissions of the same
    /// reset link both pass validation and both set a password (last writer wins).
    async fn mark_as_used(&self, id: i32) -> Result<bool, AppError>;
}

pub struct DbPasswordResetTokenRepository {
    db: Arc<DatabaseConnection>,
}

impl DbPasswordResetTokenRepository {
    pub fn new(db: Arc<DatabaseConnection>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl PasswordResetTokenRepository for DbPasswordResetTokenRepository {
    async fn find_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<password_reset_token::Model>, AppError> {
        Ok(password_reset_token::Entity::find()
            .filter(password_reset_token::Column::TokenHash.eq(token_hash))
            .one(self.db.as_ref())
            .await?)
    }

    async fn find_by_user(
        &self,
        user_id: i32,
    ) -> Result<Vec<password_reset_token::Model>, AppError> {
        Ok(password_reset_token::Entity::find()
            .filter(password_reset_token::Column::UserId.eq(user_id))
            .all(self.db.as_ref())
            .await?)
    }

    async fn delete_by_id(&self, id: i32) -> Result<(), AppError> {
        password_reset_token::Entity::delete_by_id(id)
            .exec(self.db.as_ref())
            .await?;
        Ok(())
    }

    async fn create(
        &self,
        user_id: i32,
        token_hash: String,
        created_at: i64,
        expires_at: i64,
    ) -> Result<password_reset_token::Model, AppError> {
        let model = password_reset_token::ActiveModel {
            id: sea_orm::NotSet,
            user_id: Set(user_id),
            token_hash: Set(token_hash),
            created_at: Set(created_at),
            expires_at: Set(expires_at),
            used: Set(false),
        };
        Ok(model.insert(self.db.as_ref()).await?)
    }

    async fn replace_for_user(
        &self,
        user_id: i32,
        token_hash: String,
        created_at: i64,
        expires_at: i64,
    ) -> Result<(), AppError> {
        use sea_orm::TransactionTrait;
        let txn = self.db.begin().await?;
        password_reset_token::Entity::delete_many()
            .filter(password_reset_token::Column::UserId.eq(user_id))
            .exec(&txn)
            .await?;
        password_reset_token::Entity::insert(password_reset_token::ActiveModel {
            id: sea_orm::NotSet,
            user_id: Set(user_id),
            token_hash: Set(token_hash),
            created_at: Set(created_at),
            expires_at: Set(expires_at),
            used: Set(false),
        })
        .exec(&txn)
        .await?;
        txn.commit().await?;
        Ok(())
    }

    async fn mark_as_used(&self, id: i32) -> Result<bool, AppError> {
        let result = password_reset_token::Entity::update_many()
            .filter(password_reset_token::Column::Id.eq(id))
            .filter(password_reset_token::Column::Used.eq(false))
            .set(password_reset_token::ActiveModel {
                used: Set(true),
                ..Default::default()
            })
            .exec(self.db.as_ref())
            .await?;
        // `false` means another request already claimed it (or it does not exist); either way this
        // caller must not proceed to set a password.
        Ok(result.rows_affected == 1)
    }
}
