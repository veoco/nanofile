use async_trait::async_trait;
use sea_orm::{ConnectionTrait, DatabaseConnection, EntityTrait, ModelTrait, Set};
use std::sync::Arc;

use base::error::AppError;
use infra::crypto::token_hash::sha256_hex;
use infra::entity::client_login_token;

pub struct CreateClientLoginTokenParams {
    pub token: String,
    pub user_id: i32,
    pub username: String,
    pub created_at: i64,
}

#[async_trait]
pub trait ClientLoginTokenRepository: Send + Sync {
    async fn insert(&self, model: client_login_token::ActiveModel) -> Result<(), AppError>;
    async fn find_by_token(
        &self,
        token: &str,
    ) -> Result<Option<client_login_token::Model>, AppError>;
    async fn delete(&self, model: client_login_token::Model) -> Result<(), AppError>;
    /// Atomically consume a token: `false` means another request already used it.
    async fn delete_by_token(&self, token: &str) -> Result<bool, AppError>;
    /// Drop every handoff token belonging to an account.
    async fn delete_by_user(&self, user_id: i32) -> Result<u64, AppError>;

    async fn create_client_login_token(
        &self,
        params: CreateClientLoginTokenParams,
    ) -> Result<client_login_token::Model, AppError>;
}

pub struct DbClientLoginTokenRepository {
    db: Arc<DatabaseConnection>,
}

impl DbClientLoginTokenRepository {
    pub fn new(db: Arc<DatabaseConnection>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl ClientLoginTokenRepository for DbClientLoginTokenRepository {
    async fn insert(&self, model: client_login_token::ActiveModel) -> Result<(), AppError> {
        client_login_token::Entity::insert(model)
            .exec(self.db.as_ref())
            .await?;
        Ok(())
    }

    async fn find_by_token(
        &self,
        token: &str,
    ) -> Result<Option<client_login_token::Model>, AppError> {
        use sea_orm::ColumnTrait;
        use sea_orm::QueryFilter;

        Ok(client_login_token::Entity::find()
            .filter(client_login_token::Column::Token.eq(sha256_hex(token)))
            .one(self.db.as_ref())
            .await?)
    }

    async fn delete(&self, model: client_login_token::Model) -> Result<(), AppError> {
        model.delete(self.db.as_ref()).await?;
        Ok(())
    }

    async fn delete_by_token(&self, token: &str) -> Result<bool, AppError> {
        use sea_orm::{ColumnTrait, QueryFilter};
        let result = client_login_token::Entity::delete_many()
            .filter(client_login_token::Column::Token.eq(sha256_hex(token)))
            .exec(self.db.as_ref())
            .await?;
        Ok(result.rows_affected == 1)
    }

    async fn create_client_login_token(
        &self,
        params: CreateClientLoginTokenParams,
    ) -> Result<client_login_token::Model, AppError> {
        let token = params.token.clone();
        client_login_token::Entity::insert(client_login_token::ActiveModel {
            token: Set(sha256_hex(&params.token)),
            username: Set(params.username),
            user_id: Set(Some(params.user_id)),
            created_at: Set(params.created_at),
        })
        .exec(self.db.as_ref())
        .await?;
        // `find_by_token` hashes its input, so the plaintext `token` matches the
        // stored hash. The returned model's `.token` field is the hash; callers
        // must keep the plaintext around to hand to the client.
        self.find_by_token(&token)
            .await?
            .ok_or_else(|| AppError::Internal("failed to find created client login token".into()))
    }

    async fn delete_by_user(&self, user_id: i32) -> Result<u64, AppError> {
        // The username fallback covers rows written before `user_id` existed (or
        // with it unset): revoking by account must not leave an old handoff token
        // behind just because its row predates the migration.
        let result = self
            .db
            .execute_raw(sea_orm::Statement::from_sql_and_values(
                sea_orm::DbBackend::Sqlite,
                "DELETE FROM client_login_tokens WHERE user_id = ? OR username = \
                 (SELECT email FROM users WHERE id = ?)",
                [user_id.into(), user_id.into()],
            ))
            .await?;
        Ok(result.rows_affected())
    }
}
