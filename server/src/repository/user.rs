use async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, ExprTrait, QueryFilter,
    QueryOrder, QuerySelect, Set, TransactionTrait,
};
use std::sync::Arc;

use base::error::AppError;
use infra::entity::user;

/// The complete set of account fields an administrator update may change.
///
/// The caller validates and hashes first; the repository applies every field in
/// one transaction so a failure cannot leave a partial update behind.
#[derive(Debug, Clone, Default)]
pub struct UserAccountUpdate {
    pub is_admin: bool,
    pub is_active: bool,
    pub storage_quota: Option<i64>,
    /// `None` leaves the display name untouched; `Some(None)` clears it.
    pub display_name: Option<Option<String>>,
    /// An already-validated password hash; `None` leaves the password untouched.
    pub password_hash: Option<String>,
}

#[async_trait]
pub trait UserRepository: Send + Sync {
    async fn find_by_id(&self, user_id: i32) -> Result<Option<user::Model>, AppError>;
    async fn find_by_ids(&self, user_ids: &[i32]) -> Result<Vec<user::Model>, AppError>;
    async fn find_by_email(&self, email: &str) -> Result<Option<user::Model>, AppError>;
    async fn find_by_emails(&self, emails: &[String]) -> Result<Vec<user::Model>, AppError>;
    async fn find_by_email_like(&self, pattern: &str) -> Result<Vec<user::Model>, AppError>;
    async fn exists_by_email(&self, email: &str) -> Result<bool, AppError>;
    async fn create(&self, email: String, password_hash: String) -> Result<user::Model, AppError>;
    async fn create_with_params(
        &self,
        email: String,
        password_hash: String,
        is_admin: bool,
        is_active: bool,
        storage_quota: Option<i64>,
    ) -> Result<user::Model, AppError>;
    async fn update_display_name(&self, user_id: i32, name: Option<String>)
    -> Result<(), AppError>;
    async fn update_language(&self, user_id: i32, language: Option<String>)
    -> Result<(), AppError>;
    async fn touch_last_login(&self, user_id: i32, now: i64) -> Result<(), AppError>;

    async fn find_all(&self) -> Result<Vec<user::Model>, AppError>;
    async fn update_is_admin(&self, user_id: i32, is_admin: bool) -> Result<(), AppError>;
    async fn update_is_active(&self, user_id: i32, is_active: bool) -> Result<(), AppError>;
    async fn mark_email_verified(&self, user_id: i32) -> Result<(), AppError>;
    async fn update_storage_quota(&self, user_id: i32, quota: Option<i64>) -> Result<(), AppError>;
    async fn delete_user(&self, user_id: i32) -> Result<(), AppError>;
    /// Remove accounts that never proved their address, older than `cutoff`.
    /// Open registration can otherwise let an unauthenticated caller grow the
    /// users table with rows that can never sign in.
    async fn delete_unverified_older_than(&self, cutoff: i64) -> Result<u64, AppError>;

    async fn update_password(&self, user_id: i32, password_hash: String) -> Result<(), AppError>;
    async fn create_self_registered(
        &self,
        email: String,
        password_hash: String,
        email_verified: bool,
    ) -> Result<user::Model, AppError>;
    /// Apply an administrator's account edit (flags, quota, display name and
    /// password hash) in a single transaction; `None` when the account is gone.
    async fn apply_account_update(
        &self,
        user_id: i32,
        update: UserAccountUpdate,
    ) -> Result<Option<user::Model>, AppError>;
    /// Increment the account's credential generation; `None` when the account is gone.
    /// Long-lived credentials that embed the epoch (notification JWTs) stop
    /// validating as soon as it changes.
    async fn bump_credential_epoch(&self, user_id: i32) -> Result<Option<i64>, AppError>;
}

pub struct DbUserRepository {
    db: Arc<DatabaseConnection>,
}

impl DbUserRepository {
    pub fn new(db: Arc<DatabaseConnection>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl UserRepository for DbUserRepository {
    async fn find_by_id(&self, user_id: i32) -> Result<Option<user::Model>, AppError> {
        Ok(user::Entity::find_by_id(user_id)
            .one(self.db.as_ref())
            .await?)
    }

    async fn find_by_ids(&self, user_ids: &[i32]) -> Result<Vec<user::Model>, AppError> {
        if user_ids.is_empty() {
            return Ok(Vec::new());
        }
        // SQLite has a ~999 bound on bound parameters; chunk the IN list.
        const IN_BATCH: usize = 500;
        let mut out = Vec::new();
        for chunk in user_ids.chunks(IN_BATCH) {
            let rows = user::Entity::find()
                .filter(user::Column::Id.is_in(chunk.iter().cloned()))
                .all(self.db.as_ref())
                .await?;
            out.extend(rows);
        }
        Ok(out)
    }

    async fn find_by_email(&self, email: &str) -> Result<Option<user::Model>, AppError> {
        Ok(user::Entity::find()
            .filter(user::Column::Email.eq(email))
            .one(self.db.as_ref())
            .await?)
    }

    async fn find_by_emails(&self, emails: &[String]) -> Result<Vec<user::Model>, AppError> {
        if emails.is_empty() {
            return Ok(Vec::new());
        }
        // SQLite has a ~999 bound on bound parameters; chunk the IN list.
        const IN_BATCH: usize = 500;
        let mut out = Vec::new();
        for chunk in emails.chunks(IN_BATCH) {
            let rows = user::Entity::find()
                .filter(user::Column::Email.is_in(chunk.iter().cloned()))
                .all(self.db.as_ref())
                .await?;
            out.extend(rows);
        }
        Ok(out)
    }

    async fn find_by_email_like(&self, pattern: &str) -> Result<Vec<user::Model>, AppError> {
        // `LIKE ... ESCAPE '\'` so `%`/`_` in the caller's pattern match literally instead of acting
        // as wildcards (sea-orm's `like` has no ESCAPE clause); the pattern is bound as a value.
        Ok(user::Entity::find()
            .filter(Expr::cust_with_values(
                "email LIKE ? ESCAPE '\\'",
                [pattern],
            ))
            .all(self.db.as_ref())
            .await?)
    }

    async fn exists_by_email(&self, email: &str) -> Result<bool, AppError> {
        // Project only the primary key: avoid pulling `password_hash` just to check existence.
        let row: Option<(i32,)> = user::Entity::find()
            .select_only()
            .column(user::Column::Id)
            .filter(user::Column::Email.eq(email))
            .into_tuple()
            .one(self.db.as_ref())
            .await?;
        Ok(row.is_some())
    }

    async fn create(&self, email: String, password_hash: String) -> Result<user::Model, AppError> {
        self.create_with_params(email, password_hash, false, true, None)
            .await
    }

    async fn create_with_params(
        &self,
        email: String,
        password_hash: String,
        is_admin: bool,
        is_active: bool,
        storage_quota: Option<i64>,
    ) -> Result<user::Model, AppError> {
        let now = chrono::Utc::now().timestamp();
        let model = user::ActiveModel {
            email: Set(email),
            password_hash: Set(password_hash),
            is_active: Set(is_active),
            is_admin: Set(is_admin),
            created_at: Set(now),
            email_verified: Set(true),
            storage_quota: Set(storage_quota),
            ..Default::default()
        };
        let result = model.insert(self.db.as_ref()).await?;
        Ok(result)
    }

    async fn update_display_name(
        &self,
        user_id: i32,
        name: Option<String>,
    ) -> Result<(), AppError> {
        user::Entity::update_many()
            .filter(user::Column::Id.eq(user_id))
            .set(user::ActiveModel {
                display_name: Set(name),
                ..Default::default()
            })
            .exec(self.db.as_ref())
            .await?;
        Ok(())
    }

    async fn update_language(
        &self,
        user_id: i32,
        language: Option<String>,
    ) -> Result<(), AppError> {
        user::Entity::update_many()
            .filter(user::Column::Id.eq(user_id))
            .set(user::ActiveModel {
                language: Set(language),
                ..Default::default()
            })
            .exec(self.db.as_ref())
            .await?;
        Ok(())
    }

    async fn touch_last_login(&self, user_id: i32, now: i64) -> Result<(), AppError> {
        user::Entity::update_many()
            .filter(user::Column::Id.eq(user_id))
            .set(user::ActiveModel {
                last_login_at: Set(Some(now)),
                ..Default::default()
            })
            .exec(self.db.as_ref())
            .await?;
        Ok(())
    }

    async fn find_all(&self) -> Result<Vec<user::Model>, AppError> {
        Ok(user::Entity::find()
            .order_by_asc(user::Column::Id)
            .all(self.db.as_ref())
            .await?)
    }

    async fn update_is_admin(&self, user_id: i32, is_admin: bool) -> Result<(), AppError> {
        user::Entity::update_many()
            .filter(user::Column::Id.eq(user_id))
            .set(user::ActiveModel {
                is_admin: Set(is_admin),
                ..Default::default()
            })
            .exec(self.db.as_ref())
            .await?;
        Ok(())
    }

    async fn update_is_active(&self, user_id: i32, is_active: bool) -> Result<(), AppError> {
        user::Entity::update_many()
            .filter(user::Column::Id.eq(user_id))
            .set(user::ActiveModel {
                is_active: Set(is_active),
                ..Default::default()
            })
            .exec(self.db.as_ref())
            .await?;
        Ok(())
    }

    async fn mark_email_verified(&self, user_id: i32) -> Result<(), AppError> {
        user::Entity::update_many()
            .filter(user::Column::Id.eq(user_id))
            .set(user::ActiveModel {
                email_verified: Set(true),
                ..Default::default()
            })
            .exec(self.db.as_ref())
            .await?;
        Ok(())
    }

    async fn delete_unverified_older_than(&self, cutoff: i64) -> Result<u64, AppError> {
        let result = user::Entity::delete_many()
            .filter(user::Column::EmailVerified.eq(false))
            .filter(user::Column::CreatedAt.lt(cutoff))
            .exec(self.db.as_ref())
            .await?;
        Ok(result.rows_affected)
    }

    async fn update_storage_quota(&self, user_id: i32, quota: Option<i64>) -> Result<(), AppError> {
        user::Entity::update_many()
            .filter(user::Column::Id.eq(user_id))
            .set(user::ActiveModel {
                storage_quota: Set(quota),
                ..Default::default()
            })
            .exec(self.db.as_ref())
            .await?;
        Ok(())
    }

    async fn delete_user(&self, user_id: i32) -> Result<(), AppError> {
        user::Entity::delete_by_id(user_id)
            .exec(self.db.as_ref())
            .await?;
        Ok(())
    }

    async fn update_password(&self, user_id: i32, password_hash: String) -> Result<(), AppError> {
        user::Entity::update_many()
            .filter(user::Column::Id.eq(user_id))
            .set(user::ActiveModel {
                password_hash: Set(password_hash),
                ..Default::default()
            })
            .exec(self.db.as_ref())
            .await?;
        Ok(())
    }

    async fn create_self_registered(
        &self,
        email: String,
        password_hash: String,
        email_verified: bool,
    ) -> Result<user::Model, AppError> {
        let now = chrono::Utc::now().timestamp();
        let model = user::ActiveModel {
            email: Set(email),
            password_hash: Set(password_hash),
            is_active: Set(true),
            is_admin: Set(false),
            created_at: Set(now),
            email_verified: Set(email_verified),
            ..Default::default()
        };
        let result = model.insert(self.db.as_ref()).await?;
        Ok(result)
    }

    async fn apply_account_update(
        &self,
        user_id: i32,
        update: UserAccountUpdate,
    ) -> Result<Option<user::Model>, AppError> {
        let db = self.db.as_ref();
        db.transaction(|txn| {
            Box::pin(async move {
                let Some(mut row) = user::Entity::find_by_id(user_id).one(txn).await? else {
                    return Ok::<Option<user::Model>, sea_orm::DbErr>(None);
                };
                let mut active: user::ActiveModel = row.clone().into();
                active.is_admin = Set(update.is_admin);
                active.is_active = Set(update.is_active);
                active.storage_quota = Set(update.storage_quota);
                if let Some(name) = &update.display_name {
                    active.display_name = Set(name.clone());
                }
                if let Some(hash) = &update.password_hash {
                    active.password_hash = Set(hash.clone());
                }
                row = active.update(txn).await?;
                Ok::<Option<user::Model>, sea_orm::DbErr>(Some(row))
            })
        })
        .await
        .map_err(|e: sea_orm::TransactionError<sea_orm::DbErr>| match e {
            sea_orm::TransactionError::Connection(e) => {
                AppError::internal(format!("account update transaction: {e}"))
            }
            sea_orm::TransactionError::Transaction(e) => AppError::from(e),
        })
    }

    async fn bump_credential_epoch(&self, user_id: i32) -> Result<Option<i64>, AppError> {
        // Atomic increment: concurrent revocations both bump by one and never
        // lose a generation.
        user::Entity::update_many()
            .filter(user::Column::Id.eq(user_id))
            .col_expr(
                user::Column::CredentialEpoch,
                Expr::col(user::Column::CredentialEpoch).add(1),
            )
            .exec(self.db.as_ref())
            .await?;
        Ok(user::Entity::find_by_id(user_id)
            .one(self.db.as_ref())
            .await?
            .map(|user| user.credential_epoch))
    }
}
