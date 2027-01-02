use async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, ExprTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};
use std::collections::HashMap;
use std::sync::Arc;

use base::error::AppError;
use infra::entity::email_message::{self, Status};

#[derive(Clone, Debug)]
pub struct NewEmailMessage {
    pub kind: String,
    pub to_address: String,
    pub user_id: Option<i32>,
    pub subject: String,
    /// Ciphertext of the rendered body, never the plaintext.
    pub body_enc: String,
    pub created_at: i64,
}

#[async_trait]
pub trait EmailMessageRepository: Send + Sync {
    async fn insert(&self, message: NewEmailMessage) -> Result<email_message::Model, AppError>;
    async fn find_by_id(&self, id: i32) -> Result<Option<email_message::Model>, AppError>;
    async fn list_recent(
        &self,
        limit: u64,
        status: Option<Status>,
    ) -> Result<Vec<email_message::Model>, AppError>;
    async fn list_recent_page(
        &self,
        status: Option<Status>,
        limit: u64,
        offset: u64,
    ) -> Result<Vec<email_message::Model>, AppError>;
    async fn count_by_status(&self) -> Result<HashMap<String, u64>, AppError>;
    async fn due_pending(
        &self,
        now: i64,
        limit: u64,
    ) -> Result<Vec<email_message::Model>, AppError>;

    /// Take ownership of an attempt by incrementing `attempts` and holding a lease until
    /// `lease_until`.
    ///
    /// `expected_attempts` makes this a compare-and-swap, but that alone is not exclusive:
    /// `due_pending` re-reads `attempts`, so a second drain querying after the first claim commits
    /// sees the incremented value and its swap also succeeds. Requiring the lease to be absent or
    /// expired closes that window; the counter is bumped by the claim rather than after the send, so
    /// a process that dies mid-delivery still counts the attempt.
    ///
    /// `false` means the row moved on, so the caller must not send.
    async fn claim(
        &self,
        id: i32,
        expected_attempts: i32,
        now: i64,
        lease_until: i64,
    ) -> Result<bool, AppError>;

    /// Extend a held lease, so a slow delivery is not reaped and re-sent mid-flight.
    ///
    /// Fenced like the terminal writes: only the attempt currently holding the row may renew it.
    /// `false` means the attempt no longer owns the row (it was reaped, reclaimed or finished), so
    /// the caller must stop treating the lease as its own.
    async fn renew_lease(
        &self,
        id: i32,
        expected_attempts: i32,
        lease_until: i64,
    ) -> Result<bool, AppError>;

    /// Clear leases that expired without the attempt completing, returning how many rows became
    /// claimable again. An expired lease means the holder died mid-send; the row is still pending
    /// with its attempt counted, so clearing the lease is all the next drain needs.
    async fn reap_expired_leases(&self, now: i64) -> Result<u64, AppError>;
    /// Delivered: record the time and clear the ciphertext, which must not survive in the database.
    ///
    /// Fenced by `expected_attempts`: the write only lands while the row is still pending under
    /// that attempt and its lease is still held. `false` means the attempt is stale — another
    /// attempt reclaimed the row, the lease was reaped, or it already reached a terminal state —
    /// and the caller must leave the row alone.
    async fn mark_sent(
        &self,
        id: i32,
        expected_attempts: i32,
        sent_at: i64,
    ) -> Result<bool, AppError>;
    /// This attempt failed: `Some(next)` keeps the row pending for a retry, `None` marks it failed.
    ///
    /// Fenced exactly like [`Self::mark_sent`]: a stale attempt cannot reschedule, fail or clear
    /// the body of a row that moved on without it.
    async fn mark_attempt_failed(
        &self,
        id: i32,
        expected_attempts: i32,
        next_attempt_at: Option<i64>,
        error: &str,
    ) -> Result<bool, AppError>;
    async fn requeue(&self, id: i32, now: i64) -> Result<bool, AppError>;

    async fn delete_by_id(&self, id: i32) -> Result<bool, AppError>;
    async fn delete_finished(&self) -> Result<u64, AppError>;
    /// Retention: drop sent rows older than `sent_before`, failed rows older
    /// than `failed_before`, and the oldest finished rows beyond `max_finished`.
    async fn prune(
        &self,
        sent_before: i64,
        failed_before: i64,
        max_finished: u64,
    ) -> Result<u64, AppError>;
}

pub struct DbEmailMessageRepository {
    db: Arc<DatabaseConnection>,
}

impl DbEmailMessageRepository {
    pub fn new(db: Arc<DatabaseConnection>) -> Self {
        Self { db }
    }

    fn finished_filter() -> sea_orm::sea_query::SimpleExpr {
        email_message::Column::Status.is_in([Status::Sent.id(), Status::Failed.id()])
    }

    /// Filters shared by every write an in-flight attempt makes: the row is still the pending
    /// message that attempt claimed, its attempt counter has not moved, and it still holds a
    /// lease. The attempt counter is the fencing token — every claim increments it — and the
    /// non-null lease keeps a reaped row from being finalized by the attempt that lost it.
    fn held_attempt(
        id: i32,
        expected_attempts: i32,
    ) -> sea_orm::query::UpdateMany<email_message::Entity> {
        email_message::Entity::update_many()
            .filter(email_message::Column::Id.eq(id))
            .filter(email_message::Column::Status.eq(Status::Pending.id()))
            .filter(email_message::Column::Attempts.eq(expected_attempts))
            .filter(email_message::Column::LeaseUntil.is_not_null())
    }
}

#[async_trait]
impl EmailMessageRepository for DbEmailMessageRepository {
    async fn insert(&self, message: NewEmailMessage) -> Result<email_message::Model, AppError> {
        let model = email_message::ActiveModel {
            id: sea_orm::NotSet,
            kind: Set(message.kind),
            to_address: Set(message.to_address),
            user_id: Set(message.user_id),
            subject: Set(message.subject),
            body_enc: Set(Some(message.body_enc)),
            status: Set(Status::Pending.id().to_string()),
            attempts: Set(0),
            // Due immediately: the caller attempts delivery right after queueing, and a restart
            // has to find it retryable too.
            next_attempt_at: Set(message.created_at),
            lease_until: Set(None),
            last_error: Set(None),
            created_at: Set(message.created_at),
            sent_at: Set(None),
        };
        Ok(model.insert(self.db.as_ref()).await?)
    }

    async fn find_by_id(&self, id: i32) -> Result<Option<email_message::Model>, AppError> {
        Ok(email_message::Entity::find_by_id(id)
            .one(self.db.as_ref())
            .await?)
    }

    async fn list_recent(
        &self,
        limit: u64,
        status: Option<Status>,
    ) -> Result<Vec<email_message::Model>, AppError> {
        let mut query = email_message::Entity::find();
        if let Some(status) = status {
            query = query.filter(email_message::Column::Status.eq(status.id()));
        }
        Ok(query
            .order_by_desc(email_message::Column::Id)
            .limit(limit)
            .all(self.db.as_ref())
            .await?)
    }

    async fn list_recent_page(
        &self,
        status: Option<Status>,
        limit: u64,
        offset: u64,
    ) -> Result<Vec<email_message::Model>, AppError> {
        let mut query = email_message::Entity::find();
        if let Some(status) = status {
            query = query.filter(email_message::Column::Status.eq(status.id()));
        }
        Ok(query
            .order_by_desc(email_message::Column::Id)
            .limit(limit)
            .offset(offset)
            .all(self.db.as_ref())
            .await?)
    }

    async fn count_by_status(&self) -> Result<HashMap<String, u64>, AppError> {
        // Three counts instead of a GROUP BY: the status set is closed and small, and this keeps
        // the result independent of how the database reports aggregate rows.
        let mut counts = HashMap::new();
        for status in [Status::Pending, Status::Sent, Status::Failed] {
            let count = email_message::Entity::find()
                .filter(email_message::Column::Status.eq(status.id()))
                .count(self.db.as_ref())
                .await?;
            counts.insert(status.id().to_string(), count);
        }
        Ok(counts)
    }

    async fn due_pending(
        &self,
        now: i64,
        limit: u64,
    ) -> Result<Vec<email_message::Model>, AppError> {
        Ok(email_message::Entity::find()
            .filter(email_message::Column::Status.eq(Status::Pending.id()))
            .filter(email_message::Column::NextAttemptAt.lte(now))
            .order_by_asc(email_message::Column::NextAttemptAt)
            .order_by_asc(email_message::Column::Id)
            .limit(limit)
            .all(self.db.as_ref())
            .await?)
    }

    async fn claim(
        &self,
        id: i32,
        expected_attempts: i32,
        now: i64,
        lease_until: i64,
    ) -> Result<bool, AppError> {
        let result = email_message::Entity::update_many()
            .filter(email_message::Column::Id.eq(id))
            .filter(email_message::Column::Status.eq(Status::Pending.id()))
            .filter(email_message::Column::Attempts.eq(expected_attempts))
            .filter(email_message::Column::NextAttemptAt.lte(now))
            .filter(
                email_message::Column::LeaseUntil
                    .is_null()
                    .or(email_message::Column::LeaseUntil.lte(now)),
            )
            .col_expr(
                email_message::Column::Attempts,
                sea_orm::sea_query::Expr::col(email_message::Column::Attempts).add(1),
            )
            .col_expr(
                email_message::Column::LeaseUntil,
                sea_orm::sea_query::Expr::value(lease_until),
            )
            .exec(self.db.as_ref())
            .await?;
        Ok(result.rows_affected == 1)
    }

    async fn renew_lease(
        &self,
        id: i32,
        expected_attempts: i32,
        lease_until: i64,
    ) -> Result<bool, AppError> {
        let result = Self::held_attempt(id, expected_attempts)
            .set(email_message::ActiveModel {
                lease_until: Set(Some(lease_until)),
                ..Default::default()
            })
            .exec(self.db.as_ref())
            .await?;
        Ok(result.rows_affected == 1)
    }

    async fn reap_expired_leases(&self, now: i64) -> Result<u64, AppError> {
        let result = email_message::Entity::update_many()
            .filter(email_message::Column::Status.eq(Status::Pending.id()))
            .filter(email_message::Column::LeaseUntil.is_not_null())
            .filter(email_message::Column::LeaseUntil.lte(now))
            .col_expr(
                email_message::Column::LeaseUntil,
                sea_orm::sea_query::Expr::value(Option::<i64>::None),
            )
            .exec(self.db.as_ref())
            .await?;
        Ok(result.rows_affected)
    }

    async fn mark_sent(
        &self,
        id: i32,
        expected_attempts: i32,
        sent_at: i64,
    ) -> Result<bool, AppError> {
        let result = Self::held_attempt(id, expected_attempts)
            .set(email_message::ActiveModel {
                status: Set(Status::Sent.id().to_string()),
                sent_at: Set(Some(sent_at)),
                last_error: Set(None),
                // The attempt is over, so the covering lease must go; leaving it set would keep
                // the retry deadline from being honoured.
                lease_until: Set(None),
                // The rendered body (for a password reset it contains the one-time link) must not
                // outlive delivery.
                body_enc: Set(None),
                ..Default::default()
            })
            .exec(self.db.as_ref())
            .await?;
        Ok(result.rows_affected == 1)
    }

    async fn mark_attempt_failed(
        &self,
        id: i32,
        expected_attempts: i32,
        next_attempt_at: Option<i64>,
        error: &str,
    ) -> Result<bool, AppError> {
        let (status, next) = match next_attempt_at {
            Some(next) => (Status::Pending, next),
            // Kept as `failed` rather than deleted: the admin page shows the reason, and the
            // encrypted body stays until retention prunes it so a manual retry can still deliver.
            None => (Status::Failed, 0),
        };
        let result = Self::held_attempt(id, expected_attempts)
            .set(email_message::ActiveModel {
                status: Set(status.id().to_string()),
                next_attempt_at: Set(next),
                last_error: Set(Some(error.to_string())),
                // Released on every outcome: the lease covers the in-flight window only, and
                // holding it would delay the retry the backoff just scheduled.
                lease_until: Set(None),
                ..Default::default()
            })
            .exec(self.db.as_ref())
            .await?;
        Ok(result.rows_affected == 1)
    }

    async fn requeue(&self, id: i32, now: i64) -> Result<bool, AppError> {
        // An explicit operation from the terminal `failed` state: the row becomes pending again
        // with no lease, so the next claim starts a fresh attempt under a new fencing token.
        let result = email_message::Entity::update_many()
            .filter(email_message::Column::Id.eq(id))
            .filter(email_message::Column::Status.eq(Status::Failed.id()))
            .set(email_message::ActiveModel {
                status: Set(Status::Pending.id().to_string()),
                next_attempt_at: Set(now),
                last_error: Set(None),
                lease_until: Set(None),
                ..Default::default()
            })
            .exec(self.db.as_ref())
            .await?;
        Ok(result.rows_affected == 1)
    }

    async fn delete_by_id(&self, id: i32) -> Result<bool, AppError> {
        let result = email_message::Entity::delete_many()
            .filter(email_message::Column::Id.eq(id))
            .exec(self.db.as_ref())
            .await?;
        Ok(result.rows_affected == 1)
    }

    async fn delete_finished(&self) -> Result<u64, AppError> {
        let result = email_message::Entity::delete_many()
            .filter(Self::finished_filter())
            .exec(self.db.as_ref())
            .await?;
        Ok(result.rows_affected)
    }

    async fn prune(
        &self,
        sent_before: i64,
        failed_before: i64,
        max_finished: u64,
    ) -> Result<u64, AppError> {
        let mut deleted: u64 = 0;

        for (status, cutoff) in [(Status::Sent, sent_before), (Status::Failed, failed_before)] {
            deleted += email_message::Entity::delete_many()
                .filter(email_message::Column::Status.eq(status.id()))
                .filter(email_message::Column::CreatedAt.lt(cutoff))
                .exec(self.db.as_ref())
                .await?
                .rows_affected;
        }

        // Cap the table as a whole, oldest first, so a mail loop cannot grow it
        // without bound. The boundary row is found in the database rather than by
        // reading the table into memory: the bound exists for the pathological case,
        // and a table that has outgrown it can hold more rows than SQLite accepts in
        // one `IN (...)` list.
        let boundary = email_message::Entity::find()
            .filter(Self::finished_filter())
            .order_by_desc(email_message::Column::Id)
            .offset(max_finished)
            .limit(1)
            .one(self.db.as_ref())
            .await?;
        if let Some(boundary) = boundary {
            deleted += email_message::Entity::delete_many()
                .filter(Self::finished_filter())
                .filter(email_message::Column::Id.lte(boundary.id))
                .exec(self.db.as_ref())
                .await?
                .rows_affected;
        }

        Ok(deleted)
    }
}
