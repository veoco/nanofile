//! The sysadmin email page: the outbox read model and the row actions.
//!
//! The page used to read `email_messages` through the repository handle directly.
//! The queries and the derivations the page renders (`can_retry`, the next retry
//! time) live here now, so `ui` builds the page shell and renders a view DTO
//! while handing this module the request's repository aggregate.

use base::error::AppError;
use infra::entity::email_message::{self, Status};

use crate::repository::Repositories;

/// Rows per page.
const PAGE_SIZE: u64 = 25;

/// How many outbox rows there are per delivery state.
pub struct EmailStatusCounts {
    pub pending: u64,
    pub sent: u64,
    pub failed: u64,
}

/// One outbox row as the page lists it.
pub struct EmailMessageRow {
    pub id: i32,
    /// Stored `kind` id; the page translates it for display.
    pub kind: String,
    /// Stored status id, which may be one this build does not recognise.
    pub status: String,
    pub to_address: String,
    pub subject: String,
    pub attempts: i32,
    /// Unix seconds — the page renders them in the reader's own timezone, like
    /// every other timestamp in the Web UI.
    pub created_at_ts: i64,
    /// Set only for a pending row that has already failed once: the next scheduled try.
    pub next_attempt_at_ts: Option<i64>,
    pub sent_at_ts: Option<i64>,
    pub last_error: Option<String>,
    /// Only a failed row can be put back in the queue.
    pub can_retry: bool,
}

/// One page of the outbox, newest first, plus the totals the summary shows.
pub struct EmailOutboxPage {
    pub messages: Vec<EmailMessageRow>,
    /// Whether a page after this one exists.
    pub has_next: bool,
    pub counts: EmailStatusCounts,
}

/// Load one page of the outbox and the totals.
///
/// `status_filter` is the raw query value: empty means every status, and a value
/// this build does not know is ignored rather than shown as a state the server
/// does not actually have. The totals are always for the whole outbox, not for
/// the filtered page, which is what the summary has always reported.
pub async fn outbox_page(
    repos: &Repositories,
    status_filter: Option<&str>,
    page: u64,
) -> Result<EmailOutboxPage, AppError> {
    let status = status_filter
        .filter(|value| !value.is_empty())
        .and_then(Status::from_id);

    // One extra row tells us whether a next page exists without a second count.
    let mut messages = repos
        .email_message
        .list_recent_page(status, PAGE_SIZE + 1, page * PAGE_SIZE)
        .await?;
    let has_next = messages.len() as u64 > PAGE_SIZE;
    messages.truncate(PAGE_SIZE as usize);

    let counts = repos.email_message.count_by_status().await?;
    let count_of = |status: Status| counts.get(status.id()).copied().unwrap_or(0);

    Ok(EmailOutboxPage {
        messages: messages.into_iter().map(message_row).collect(),
        has_next,
        counts: EmailStatusCounts {
            pending: count_of(Status::Pending),
            sent: count_of(Status::Sent),
            failed: count_of(Status::Failed),
        },
    })
}

fn message_row(row: email_message::Model) -> EmailMessageRow {
    EmailMessageRow {
        id: row.id,
        kind: row.kind,
        status: row.status.clone(),
        to_address: row.to_address,
        subject: row.subject,
        attempts: row.attempts,
        created_at_ts: row.created_at,
        next_attempt_at_ts: (row.status == Status::Pending.id()
            && row.next_attempt_at > 0
            && row.attempts > 0)
            .then_some(row.next_attempt_at),
        sent_at_ts: row.sent_at,
        last_error: row.last_error,
        can_retry: row.status == Status::Failed.id(),
    }
}

/// Drop one outbox row; `false` when it was already gone.
pub async fn delete_message(repos: &Repositories, id: i32) -> Result<bool, AppError> {
    repos.email_message.delete_by_id(id).await
}

/// Drop every finished row, returning how many were removed.
pub async fn clear_finished(repos: &Repositories) -> Result<u64, AppError> {
    repos.email_message.delete_finished().await
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use infra::entity::email_message::Status;
    use migration::MigratorTrait;
    use sea_orm::Database;

    use super::*;
    use crate::repository::email_message::NewEmailMessage;

    async fn test_repos() -> Arc<Repositories> {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        migration::Migrator::up(&db, None).await.unwrap();
        Arc::new(Repositories::new_for_tests(Arc::new(db)))
    }

    async fn insert(repos: &Repositories, subject: &str) -> i32 {
        repos
            .email_message
            .insert(NewEmailMessage {
                kind: "test".to_string(),
                to_address: "admin@example.com".to_string(),
                user_id: None,
                subject: subject.to_string(),
                body_enc: "body".to_string(),
                created_at: chrono::Utc::now().timestamp(),
            })
            .await
            .unwrap()
            .id
    }

    #[tokio::test]
    async fn the_page_carries_the_rows_the_filter_and_the_totals() {
        let repos = test_repos().await;
        let pending = insert(&repos, "pending").await;
        let sent = insert(&repos, "sent").await;
        let failed = insert(&repos, "failed").await;

        let now = chrono::Utc::now().timestamp();
        // A terminal write is fenced by the attempt that claimed the row.
        repos
            .email_message
            .claim(sent, 0, now, now + 300)
            .await
            .unwrap();
        repos.email_message.mark_sent(sent, 1, now).await.unwrap();
        repos
            .email_message
            .claim(failed, 0, now, now + 300)
            .await
            .unwrap();
        repos
            .email_message
            .mark_attempt_failed(failed, 1, None, "smtp refused")
            .await
            .unwrap();

        let page = outbox_page(&repos, None, 0).await.unwrap();
        assert_eq!(page.messages.len(), 3);
        assert!(!page.has_next);
        assert_eq!(page.counts.pending, 1);
        assert_eq!(page.counts.sent, 1);
        assert_eq!(page.counts.failed, 1);
        // Newest first, like every outbox list.
        assert_eq!(page.messages[0].id, failed);
        assert!(page.messages[0].can_retry);
        assert_eq!(page.messages[0].last_error.as_deref(), Some("smtp refused"));
        assert_eq!(page.messages[1].id, sent);
        assert!(!page.messages[1].can_retry);
        assert_eq!(page.messages[1].sent_at_ts, Some(now));
        assert_eq!(page.messages[2].id, pending);
        assert_eq!(page.messages[2].next_attempt_at_ts, None);
    }

    /// The summary counts the whole outbox; the filter only narrows the list.
    #[tokio::test]
    async fn a_status_filter_narrows_the_rows_but_not_the_totals() {
        let repos = test_repos().await;
        let now = chrono::Utc::now().timestamp();
        let sent = insert(&repos, "sent").await;
        insert(&repos, "pending").await;
        assert!(
            repos
                .email_message
                .claim(sent, 0, now, now + 300)
                .await
                .unwrap()
        );
        repos.email_message.mark_sent(sent, 1, now).await.unwrap();

        let failed_only = outbox_page(&repos, Some("failed"), 0).await.unwrap();
        assert!(failed_only.messages.is_empty());
        assert_eq!(failed_only.counts.pending, 1);
        assert_eq!(failed_only.counts.sent, 1);

        // An empty or unknown value means "everything", not an error.
        for filter in [Some(""), Some("queued")] {
            let all = outbox_page(&repos, filter, 0).await.unwrap();
            assert_eq!(all.messages.len(), 2);
        }

        let sent_only = outbox_page(&repos, Some("sent"), 0).await.unwrap();
        assert_eq!(sent_only.messages.len(), 1);
        assert_eq!(sent_only.messages[0].id, sent);
    }

    #[tokio::test]
    async fn a_pending_row_shows_its_retry_time_only_after_an_attempt() {
        let repos = test_repos().await;
        let id = insert(&repos, "retry").await;
        let now = chrono::Utc::now().timestamp();

        // Claiming counts the attempt; the failed attempt schedules the retry.
        assert!(
            repos
                .email_message
                .claim(id, 0, now, now + 60)
                .await
                .unwrap()
        );
        repos
            .email_message
            .mark_attempt_failed(id, 1, Some(now + 30), "temporary failure")
            .await
            .unwrap();

        let page = outbox_page(&repos, None, 0).await.unwrap();
        let row = &page.messages[0];
        assert_eq!(row.status, Status::Pending.id());
        assert_eq!(row.attempts, 1);
        assert_eq!(row.next_attempt_at_ts, Some(now + 30));
        assert!(!row.can_retry, "a pending row is not manually retryable");
    }

    #[tokio::test]
    async fn the_page_size_is_honoured_and_announces_the_next_page() {
        let repos = test_repos().await;
        for n in 0..=PAGE_SIZE {
            insert(&repos, &format!("row {n}")).await;
        }

        let first = outbox_page(&repos, None, 0).await.unwrap();
        assert_eq!(first.messages.len(), PAGE_SIZE as usize);
        assert!(first.has_next);

        let second = outbox_page(&repos, None, 1).await.unwrap();
        assert_eq!(second.messages.len(), 1);
        assert!(!second.has_next);
    }

    #[tokio::test]
    async fn the_row_actions_report_what_they_removed() {
        let repos = test_repos().await;
        let now = chrono::Utc::now().timestamp();
        let pending = insert(&repos, "pending").await;
        let sent = insert(&repos, "sent").await;
        let failed = insert(&repos, "failed").await;
        assert!(
            repos
                .email_message
                .claim(sent, 0, now, now + 300)
                .await
                .unwrap()
        );
        repos.email_message.mark_sent(sent, 1, now).await.unwrap();
        assert!(
            repos
                .email_message
                .claim(failed, 0, now, now + 300)
                .await
                .unwrap()
        );
        repos
            .email_message
            .mark_attempt_failed(failed, 1, None, "refused")
            .await
            .unwrap();

        assert!(delete_message(&repos, pending).await.unwrap());
        assert!(
            !delete_message(&repos, pending).await.unwrap(),
            "a second delete finds nothing"
        );

        assert_eq!(clear_finished(&repos).await.unwrap(), 2);
        let page = outbox_page(&repos, None, 0).await.unwrap();
        assert!(page.messages.is_empty());
    }
}
