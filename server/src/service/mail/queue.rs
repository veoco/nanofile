//! The outbox: queueing a rendered message and getting it delivered, with retries that survive a
//! restart. Delivery is **at-least-once** — a row is claimed by incrementing `attempts` in a
//! conditional `UPDATE`, so a process that dies mid-send leaves it pending and it is tried again;
//! duplicates are possible and harmless for a notification or a reset link.
//!
//! Every write an attempt makes after the claim is fenced by the attempt counter it claimed under
//! and by the lease that claim took. The lease is renewed while a delivery is in flight, so a long
//! SMTP exchange is not reaped underneath itself. If the process stalls past the lease and another
//! drain reclaims the row, the old attempt's result is dropped: it can neither overwrite `sent`
//! with `pending`/`failed` nor clear the body of a row that moved on. At-least-once allows a
//! duplicate delivery after such a stall; it never allows a delivered row to be rewritten as
//! undelivered.

use base::error::AppError;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use infra::crypto::token_encryption::TokenCipher;
use infra::entity::email_message;
use std::time::Duration;

use crate::repository::Repositories;
use crate::repository::email_message::NewEmailMessage;

use super::settings::EmailSettings;
use super::transport::MailTransport;

/// Messages attempted per drain, bounding how long one scheduler tick can run after a long outage.
pub const DRAIN_BATCH: u64 = 25;

/// The queue's schedule: backoff, claim lease and retention, shared with any other persistent queue.
pub const POLICY: crate::tasks::queue::QueuePolicy = crate::tasks::queue::QueuePolicy::DEFAULT;

/// Delay before the next attempt after `attempts` failed tries: 30s, 1m, 2m, 4m … capped at an hour,
/// so a down relay is not hammered and a transient failure stays invisible to the user.
pub fn backoff_secs(attempts: i32) -> i64 {
    POLICY.backoff_secs(attempts)
}

pub fn next_attempt_at(now: i64, attempts: i32) -> i64 {
    POLICY.next_attempt_at(now, attempts)
}

/// Encode a rendered message for storage: base64 before encryption, since a text column cannot carry
/// raw UTF-8 header bytes safely.
pub fn encode_body(raw: &[u8]) -> String {
    BASE64.encode(raw)
}

/// Inverse of [`encode_body`].
pub fn decode_body(encoded: &str) -> Option<Vec<u8>> {
    BASE64.decode(encoded).ok()
}

/// What one drain accomplished, for the scheduler's task metrics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrainReport {
    pub delivered: u64,
    pub retried: u64,
    pub failed: u64,
    pub pruned: u64,
}

impl DrainReport {
    /// A one-line summary for `/sysadmin/tasks/`.
    pub fn summary(&self) -> String {
        format!(
            "{} delivered, {} retrying, {} failed, {} pruned",
            self.delivered, self.retried, self.failed, self.pruned
        )
    }

    pub fn attempted(&self) -> u64 {
        self.delivered + self.retried + self.failed
    }
}

/// Queue a rendered message. Returns the row so the caller can attempt it.
pub async fn enqueue(
    repos: &Repositories,
    cipher: &TokenCipher,
    kind: &str,
    to: &str,
    user_id: Option<i32>,
    subject: &str,
    raw: &[u8],
    now: i64,
) -> Result<email_message::Model, AppError> {
    repos
        .email_message
        .insert(NewEmailMessage {
            kind: kind.to_string(),
            to_address: to.trim().to_string(),
            user_id,
            subject: subject.to_string(),
            body_enc: cipher.encrypt(&encode_body(raw)),
            created_at: now,
        })
        .await
}

/// Try to deliver one queued message.
///
/// `Ok(true)` means it was delivered; `Ok(false)` covers every other outcome — another attempt
/// claimed it, the body is unreadable, or SMTP refused — with the row already updated to say which.
/// Errors are database failures, which the caller should log rather than retry blindly.
///
/// The terminal write is conditional on the attempt still owning the row: if the lease expired and
/// another drain reclaimed it, the stale result is discarded and the row is left as the newer
/// attempt left it. While the SMTP exchange is in flight the lease is extended so a slow delivery
/// keeps ownership; a delivery that outlives its lease anyway loses the right to finalize.
pub async fn attempt(
    repos: &Repositories,
    cipher: &TokenCipher,
    settings: &EmailSettings,
    hello_name: &str,
    row: &email_message::Model,
    now: i64,
) -> Result<bool, AppError> {
    // Defensive gate in front of every caller: a paused, switched-off or incomplete
    // mail subsystem must not put a message on the wire. Without this a manual retry
    // or a future caller could bypass the readiness check the drainer applies.
    if !settings.ready() {
        return Ok(false);
    }
    // Claiming is what makes a crash mid-send safe, and the lease is what stops a second drain (or a
    // manual retry) from sending the same body twice: the attempt counter alone is not exclusive,
    // because a drain that reads the row after the first claim commits sees the incremented value
    // and its own swap succeeds.
    if !repos
        .email_message
        .claim(row.id, row.attempts, now, POLICY.lease_until(now))
        .await?
    {
        return Ok(false);
    }
    let attempt_no = row.attempts + 1;

    let raw = row
        .body_enc
        .as_deref()
        .and_then(|stored| cipher.decrypt(stored))
        .and_then(|encoded| decode_body(&encoded));
    let Some(raw) = raw else {
        // Give up immediately rather than retrying: no amount of waiting makes
        // an unreadable body readable (the usual cause is a rotated secret).
        let applied = repos
            .email_message
            .mark_attempt_failed(
                row.id,
                attempt_no,
                None,
                "the queued message body is missing or cannot be decrypted; \
                 this usually means the server secret_key changed",
            )
            .await?;
        if !applied {
            tracing::debug!(
                row_id = row.id,
                attempt = attempt_no,
                "dropped the result of a stale delivery attempt"
            );
        }
        return Ok(false);
    };

    let failure = match MailTransport::new(settings, hello_name) {
        Ok(transport) => {
            // Renew well before the lease runs out: three ticks fit in one lease, so a single
            // missed tick cannot make the row claimable by another drain.
            let renew_every = Duration::from_secs((POLICY.lease_secs / 3).max(1) as u64);
            let mut ticker =
                tokio::time::interval_at(tokio::time::Instant::now() + renew_every, renew_every);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut lease_until = POLICY.lease_until(now);
            let send = transport.send_raw(&settings.from_address, &row.to_address, raw);
            tokio::pin!(send);
            loop {
                tokio::select! {
                    result = &mut send => break result.err().map(|e| e.to_string()),
                    _ = ticker.tick() => {
                        lease_until = lease_until.saturating_add(POLICY.lease_secs);
                        if !repos.email_message.renew_lease(row.id, attempt_no, lease_until).await? {
                            // The lease was reaped or reclaimed: this attempt no longer owns the
                            // row, so abandon the exchange and let the fencing drop its result.
                            break Some(
                                "the delivery attempt lost its queue lease; another attempt owns the message"
                                    .to_string(),
                            );
                        }
                    }
                }
            }
        }
        Err(e) => Some(e.to_string()),
    };

    match failure {
        None => {
            let applied = repos
                .email_message
                .mark_sent(row.id, attempt_no, now)
                .await?;
            if !applied {
                tracing::warn!(
                    row_id = row.id,
                    attempt = attempt_no,
                    "discarded a delivery receipt from a stale attempt; the row moved on"
                );
                return Ok(false);
            }
            Ok(true)
        }
        Some(error) => {
            // The admin test message is an interactive probe: `send_test` reports the
            // first failure straight back to the page, so a test row gets exactly one
            // automatic attempt. Retrying it in the background would make the page say
            // "failed" while the row was still pending and could still deliver later.
            // Notifications keep the configured attempt budget; both kinds can be put
            // back in the queue by hand once they are failed.
            let max_attempts = if row.kind == super::MailKind::Test.id() {
                1
            } else {
                settings.max_attempts as i32
            };
            let next = (attempt_no < max_attempts).then(|| next_attempt_at(now, attempt_no));
            let applied = repos
                .email_message
                .mark_attempt_failed(row.id, attempt_no, next, &error)
                .await?;
            if !applied {
                tracing::warn!(
                    row_id = row.id,
                    attempt = attempt_no,
                    "discarded a failed-delivery report from a stale attempt; the row moved on"
                );
            }
            Ok(false)
        }
    }
}

pub async fn drain(
    repos: &Repositories,
    cipher: &TokenCipher,
    settings: &EmailSettings,
    hello_name: &str,
    now: i64,
) -> Result<DrainReport, AppError> {
    let mut report = DrainReport::default();
    // A lease whose holder died must not strand its row: clear it before the
    // due query so this drain can pick the message up.
    reap_leases(repos, now).await?;
    for row in repos.email_message.due_pending(now, DRAIN_BATCH).await? {
        let attempts_before = row.attempts;
        if attempt(repos, cipher, settings, hello_name, &row, now).await? {
            report.delivered += 1;
        } else {
            // Re-read the row rather than guessing: `attempt` may have been beaten to the claim by a
            // manual retry, in which case the outcome is neither a retry nor a terminal failure.
            match repos.email_message.find_by_id(row.id).await? {
                Some(after) if after.status == email_message::Status::Failed.id() => {
                    report.failed += 1;
                }
                Some(after) if after.attempts > attempts_before => {
                    report.retried += 1;
                }
                _ => {}
            }
        }
    }
    report.pruned = prune(repos, now).await?;
    Ok(report)
}

/// Clear leases whose holder disappeared, so their rows become claimable.
///
/// A row is left pending with its attempt counted when the process dies mid-send; clearing the lease is
/// all the next drain needs. Called before each drain, not on its own timer.
pub async fn reap_leases(repos: &Repositories, now: i64) -> Result<u64, AppError> {
    repos.email_message.reap_expired_leases(now).await
}

pub async fn prune(repos: &Repositories, now: i64) -> Result<u64, AppError> {
    repos
        .email_message
        .prune(
            POLICY.retention_cutoffs(now).0,
            POLICY.retention_cutoffs(now).1,
            POLICY.max_finished_rows,
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use infra::entity::email_message::Status;
    use migration::MigratorTrait;
    use sea_orm::Database;
    use std::sync::Arc;

    async fn repos() -> Arc<Repositories> {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        migration::Migrator::up(&db, None).await.unwrap();
        Arc::new(Repositories::new_for_tests(Arc::new(db)))
    }

    fn cipher() -> TokenCipher {
        TokenCipher::from_master_key(b"test-secret")
    }

    #[test]
    fn backoff_grows_then_caps() {
        assert_eq!(backoff_secs(1), 30);
        assert_eq!(backoff_secs(2), 60);
        assert_eq!(backoff_secs(3), 120);
        assert_eq!(backoff_secs(20), POLICY.max_backoff_secs as i64);
        // A nonsensical attempt number must not shift by a negative amount.
        assert_eq!(backoff_secs(0), 30);
        assert_eq!(backoff_secs(-5), 30);
        assert_eq!(backoff_secs(i32::MAX), POLICY.max_backoff_secs as i64);
        assert!(backoff_secs(8) > backoff_secs(7));
    }

    #[test]
    fn the_body_round_trips_through_base64_and_encryption() {
        let raw = "Subject: 测试\r\n\r\nbody with \u{1F600} and \r\n.\r\n".as_bytes();
        let stored = cipher().encrypt(&encode_body(raw));
        let decoded = decode_body(&cipher().decrypt(&stored).unwrap()).unwrap();
        assert_eq!(decoded, raw);
        assert!(decode_body("not base64 !!!").is_none());
    }

    #[tokio::test]
    async fn a_queued_row_is_due_immediately_and_unattempted() {
        let repos = repos().await;
        let row = enqueue(
            &repos,
            &cipher(),
            "new_login",
            "user@example.com",
            Some(7),
            "hello",
            b"raw",
            100,
        )
        .await
        .unwrap();

        assert_eq!(row.status, Status::Pending.id());
        assert_eq!(row.attempts, 0);
        assert_eq!(row.next_attempt_at, 100);
        assert_eq!(row.user_id, Some(7));
        assert!(!row.body_enc.as_deref().unwrap().contains("raw"));

        let due = repos.email_message.due_pending(100, 10).await.unwrap();
        assert_eq!(due.len(), 1);
        assert!(
            repos
                .email_message
                .due_pending(99, 10)
                .await
                .unwrap()
                .is_empty(),
            "a row is not due before its deadline"
        );
    }

    #[tokio::test]
    async fn claiming_increments_attempts_and_only_once() {
        let repos = repos().await;
        let row = enqueue(
            &repos,
            &cipher(),
            "test",
            "a@example.com",
            None,
            "s",
            b"raw",
            0,
        )
        .await
        .unwrap();

        assert!(
            repos
                .email_message
                .claim(row.id, 0, 0, POLICY.lease_until(0))
                .await
                .unwrap()
        );
        assert!(
            !repos
                .email_message
                .claim(row.id, 0, 0, POLICY.lease_until(0))
                .await
                .unwrap(),
            "a claimed row cannot be claimed again by a caller holding the old count"
        );
        let after = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.attempts, 1);
    }

    /// The bug the lease exists for: the attempt counter alone is not exclusive. A drain that
    /// re-reads the row after the first claim commits sees the incremented counter, so its own
    /// compare-and-swap succeeds and both send. The lease closes that window.
    #[tokio::test]
    async fn a_second_claim_with_the_fresh_attempt_count_is_still_refused() {
        let repos = repos().await;
        let row = enqueue(
            &repos,
            &cipher(),
            "new_login",
            "a@example.com",
            None,
            "s",
            b"raw",
            0,
        )
        .await
        .unwrap();

        assert!(
            repos
                .email_message
                .claim(row.id, 0, 0, POLICY.lease_until(0))
                .await
                .unwrap()
        );
        // A second worker that read `attempts = 1` after the first claim landed.
        let reread = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reread.attempts, 1);
        assert!(
            !repos
                .email_message
                .claim(row.id, reread.attempts, 0, POLICY.lease_until(0))
                .await
                .unwrap(),
            "the first claim's lease must keep a second drain out"
        );
    }

    /// A lease whose holder died must not strand the row.
    #[tokio::test]
    async fn an_expired_lease_is_reaped_and_the_row_becomes_claimable() {
        let repos = repos().await;
        let row = enqueue(
            &repos,
            &cipher(),
            "new_login",
            "a@example.com",
            None,
            "s",
            b"raw",
            0,
        )
        .await
        .unwrap();

        assert!(
            repos
                .email_message
                .claim(row.id, 0, 0, POLICY.lease_until(0))
                .await
                .unwrap()
        );
        assert_eq!(reap_leases(&repos, 0).await.unwrap(), 0, "still leased");

        let after_expiry = POLICY.lease_secs + 1;
        assert_eq!(reap_leases(&repos, after_expiry).await.unwrap(), 1);
        let reread = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            repos
                .email_message
                .claim(
                    row.id,
                    reread.attempts,
                    after_expiry,
                    POLICY.lease_until(after_expiry)
                )
                .await
                .unwrap(),
            "once the lease is reaped the row is claimable again"
        );
    }

    /// A lease still held keeps its row out of a competing drain even after the counter moved, and
    /// the same drain can extend it.
    #[tokio::test]
    async fn a_lease_can_be_renewed() {
        let repos = repos().await;
        let row = enqueue(
            &repos,
            &cipher(),
            "new_login",
            "a@example.com",
            None,
            "s",
            b"raw",
            0,
        )
        .await
        .unwrap();
        assert!(
            repos
                .email_message
                .claim(row.id, 0, 0, POLICY.lease_until(0))
                .await
                .unwrap()
        );

        let renewed = POLICY.lease_until(1_000);
        assert!(
            !repos
                .email_message
                .renew_lease(row.id, 0, renewed)
                .await
                .unwrap(),
            "an attempt that does not hold the lease cannot renew it"
        );
        assert!(
            repos
                .email_message
                .renew_lease(row.id, 1, renewed)
                .await
                .unwrap()
        );
        assert_eq!(
            repos
                .email_message
                .find_by_id(row.id)
                .await
                .unwrap()
                .unwrap()
                .lease_until,
            Some(renewed)
        );
        assert_eq!(
            reap_leases(&repos, 1_000).await.unwrap(),
            0,
            "the renewed lease still holds"
        );
    }

    #[tokio::test]
    async fn an_unreadable_body_fails_immediately_with_the_reason() {
        let repos = repos().await;
        let row = enqueue(
            &repos,
            &cipher(),
            "test",
            "a@example.com",
            None,
            "s",
            b"raw",
            0,
        )
        .await
        .unwrap();

        // The row decrypts with the same secret it was encrypted with; a
        // different secret is what an operator sees after rotating it.
        let mut settings = super::super::settings::EmailSettings::from_config(&Default::default());
        settings.enabled = true;
        settings.host = "127.0.0.1".to_string();
        settings.from_address = "nanofile@example.com".to_string();
        let delivered = attempt(
            &repos,
            &TokenCipher::from_master_key(b"another-secret"),
            &settings,
            "localhost",
            &row,
            0,
        )
        .await
        .unwrap();
        assert!(!delivered);

        let after = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, Status::Failed.id());
        assert_eq!(after.attempts, 1);
        assert!(
            after.last_error.as_deref().unwrap().contains("decrypt"),
            "the reason has to name the actual problem: {:?}",
            after.last_error
        );
    }

    /// The attempt gate: a paused or switched-off subsystem must not claim a row or open an
    /// SMTP connection, even when a caller reaches `attempt` directly. Once ready, the same row
    /// is claimed and attempted normally.
    #[tokio::test]
    async fn a_paused_or_disabled_attempt_does_not_claim_or_send() {
        let repos = repos().await;
        let row = enqueue(
            &repos,
            &cipher(),
            "test",
            "a@example.com",
            None,
            "s",
            b"raw",
            100,
        )
        .await
        .unwrap();

        let mut settings = super::super::settings::EmailSettings::from_config(&Default::default());
        settings.enabled = true;
        settings.host = "127.0.0.1".to_string();
        settings.port = 1;
        settings.from_address = "nanofile@example.com".to_string();
        settings.max_attempts = 1;
        settings.timeout_secs = 1;
        settings.tls = super::super::settings::TlsMode::None;

        for (label, paused, enabled) in [("paused", true, true), ("disabled", false, false)] {
            settings.paused = paused;
            settings.enabled = enabled;
            assert!(
                !attempt(&repos, &cipher(), &settings, "localhost", &row, 100)
                    .await
                    .unwrap(),
                "{label} mail must not deliver"
            );
            let after = repos
                .email_message
                .find_by_id(row.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(after.status, Status::Pending.id(), "{label}");
            assert_eq!(after.attempts, 0, "{label} must not claim the row");
            assert_eq!(after.lease_until, None, "{label}");
            assert!(after.body_enc.is_some(), "{label}");
            assert_eq!(after.last_error, None, "{label}");
        }

        // Ready again: the gate lets the attempt through, which claims and then fails
        // against the closed port.
        settings.paused = false;
        settings.enabled = true;
        assert!(
            !attempt(&repos, &cipher(), &settings, "localhost", &row, 100)
                .await
                .unwrap()
        );
        let after = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.attempts, 1, "a ready attempt claims the row");
        assert_eq!(after.status, Status::Failed.id());
    }

    #[tokio::test]
    async fn retention_prunes_by_age_and_by_size() {
        let repos = repos().await;
        let now = 1_700_000_000i64;
        let cipher = cipher();

        // An old delivered row and an old failed row, each past its own
        // retention window (30 days for delivered mail, 90 for failures).
        for (age, kind) in [
            (POLICY.sent_retention_secs + 10_000, "old_sent"),
            (POLICY.failed_retention_secs + 10_000, "old_failed"),
        ] {
            let row = enqueue(
                &repos,
                &cipher,
                kind,
                "a@example.com",
                None,
                "s",
                b"raw",
                now - age,
            )
            .await
            .unwrap();
            assert!(
                repos
                    .email_message
                    .claim(row.id, 0, now, POLICY.lease_until(now))
                    .await
                    .unwrap()
            );
            if kind == "old_sent" {
                assert!(repos.email_message.mark_sent(row.id, 1, now).await.unwrap());
            } else {
                assert!(
                    repos
                        .email_message
                        .mark_attempt_failed(row.id, 1, None, "gone")
                        .await
                        .unwrap()
                );
            }
        }
        let pending = enqueue(
            &repos,
            &cipher,
            "pending",
            "a@example.com",
            None,
            "s",
            b"raw",
            0,
        )
        .await
        .unwrap();

        let pruned = prune(&repos, now).await.unwrap();
        assert_eq!(pruned, 2, "both finished rows are past retention");
        assert!(
            repos
                .email_message
                .find_by_id(pending.id)
                .await
                .unwrap()
                .is_some(),
            "a pending row is never pruned by age"
        );
    }

    #[tokio::test]
    async fn a_drained_message_that_cannot_reach_a_server_is_retried_then_failed() {
        let repos = repos().await;
        let cipher = cipher();
        // Nothing listens on this port, so every attempt fails to connect.
        let mut settings = super::super::settings::EmailSettings::from_config(&Default::default());
        settings.enabled = true;
        settings.host = "127.0.0.1".to_string();
        settings.port = 1;
        settings.from_address = "nanofile@example.com".to_string();
        settings.timeout_secs = 1;
        settings.max_attempts = 2;
        settings.tls = super::super::settings::TlsMode::None;

        let row = enqueue(
            &repos,
            &cipher,
            "new_login",
            "a@example.com",
            None,
            "s",
            b"raw",
            100,
        )
        .await
        .unwrap();

        let report = drain(&repos, &cipher, &settings, "localhost", 100)
            .await
            .unwrap();
        assert_eq!(report.retried, 1);
        let after = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.attempts, 1);
        assert!(after.next_attempt_at > 100, "the retry is delayed");
        assert!(after.last_error.is_some());

        // The second attempt is the last one allowed.
        let report = drain(
            &repos,
            &cipher,
            &settings,
            "localhost",
            after.next_attempt_at,
        )
        .await
        .unwrap();
        assert_eq!(report.failed, 1);
        let after = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, Status::Failed.id());
        assert_eq!(after.attempts, 2);
    }

    /// AUD-OPS-04: the admin test message is a one-shot probe even when notifications
    /// are configured to retry. Its first failure is the terminal row the page reports,
    /// while a notification in the same drain still follows `max_attempts`.
    #[tokio::test]
    async fn a_test_message_is_one_shot_while_notifications_keep_their_retries() {
        let repos = repos().await;
        let cipher = cipher();
        let mut settings = super::super::settings::EmailSettings::from_config(&Default::default());
        settings.enabled = true;
        settings.host = "127.0.0.1".to_string();
        settings.port = 1;
        settings.from_address = "nanofile@example.com".to_string();
        settings.timeout_secs = 1;
        settings.max_attempts = 3;
        settings.tls = super::super::settings::TlsMode::None;

        let test_row = enqueue(
            &repos,
            &cipher,
            "test",
            "admin@example.com",
            None,
            "test",
            b"raw",
            100,
        )
        .await
        .unwrap();
        let notify_row = enqueue(
            &repos,
            &cipher,
            "new_login",
            "user@example.com",
            Some(1),
            "sign-in",
            b"raw",
            100,
        )
        .await
        .unwrap();

        let report = drain(&repos, &cipher, &settings, "localhost", 100)
            .await
            .unwrap();
        assert_eq!(
            report.failed, 1,
            "the test row is terminal after one failure"
        );
        assert_eq!(
            report.retried, 1,
            "the notification is scheduled for a retry"
        );

        let test_after = repos
            .email_message
            .find_by_id(test_row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(test_after.status, Status::Failed.id());
        assert_eq!(test_after.attempts, 1);
        assert_eq!(
            test_after.next_attempt_at, 0,
            "no automatic retry is pending"
        );
        assert!(test_after.last_error.is_some());
        assert!(
            test_after.body_enc.is_some(),
            "a manual retry can still send it"
        );

        let notify_after = repos
            .email_message
            .find_by_id(notify_row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(notify_after.status, Status::Pending.id());
        assert_eq!(notify_after.attempts, 1);
        assert!(notify_after.next_attempt_at > 100);

        // At the notification's retry time only the notification is attempted; the
        // failed test row is not resurrected by the drainer.
        let report = drain(
            &repos,
            &cipher,
            &settings,
            "localhost",
            notify_after.next_attempt_at,
        )
        .await
        .unwrap();
        assert_eq!(report.attempted(), 1);
        assert_eq!(report.retried, 1);
        let test_after = repos
            .email_message
            .find_by_id(test_row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            test_after.attempts, 1,
            "the failed test row was not retried"
        );

        // A manual retry is an explicit requeue and gets one new attempt; it is again
        // terminal after that single failure.
        assert!(repos.email_message.requeue(test_row.id, 140).await.unwrap());
        let report = drain(&repos, &cipher, &settings, "localhost", 140)
            .await
            .unwrap();
        assert_eq!(report.failed, 1);
        let test_after = repos
            .email_message
            .find_by_id(test_row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(test_after.status, Status::Failed.id());
        assert_eq!(test_after.attempts, 2);
    }

    #[tokio::test]
    async fn a_failed_row_can_be_requeued_by_hand() {
        let repos = repos().await;
        let row = enqueue(
            &repos,
            &cipher(),
            "test",
            "a@example.com",
            None,
            "s",
            b"raw",
            0,
        )
        .await
        .unwrap();
        repos
            .email_message
            .claim(row.id, 0, 0, POLICY.lease_until(0))
            .await
            .unwrap();
        repos
            .email_message
            .mark_attempt_failed(row.id, 1, None, "gave up")
            .await
            .unwrap();

        assert!(repos.email_message.requeue(row.id, 50).await.unwrap());
        let after = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, Status::Pending.id());
        assert_eq!(after.next_attempt_at, 50);
        assert!(after.last_error.is_none());
        // A row that is not failed cannot be requeued again.
        assert!(!repos.email_message.requeue(row.id, 60).await.unwrap());
    }

    /// The core fence: an attempt that lost its claim must not be able to rewrite the row.
    /// Attempt 1's lease expires and is reaped, attempt 2 claims and delivers, then attempt 1
    /// comes back with either a receipt or a failure. Neither may touch the delivered row.
    #[tokio::test]
    async fn a_stale_attempt_cannot_overwrite_a_delivered_row() {
        let repos = repos().await;
        let row = enqueue(
            &repos,
            &cipher(),
            "password_reset",
            "a@example.com",
            None,
            "s",
            b"raw",
            100,
        )
        .await
        .unwrap();

        // Attempt 1 claims, then its lease expires and is reaped.
        assert!(
            repos
                .email_message
                .claim(row.id, 0, 100, POLICY.lease_until(100))
                .await
                .unwrap()
        );
        assert_eq!(reap_leases(&repos, 500).await.unwrap(), 1);

        // Attempt 2 claims and delivers.
        assert!(
            repos
                .email_message
                .claim(row.id, 1, 500, POLICY.lease_until(500))
                .await
                .unwrap()
        );
        assert!(repos.email_message.mark_sent(row.id, 2, 501).await.unwrap());
        let delivered = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(delivered.status, Status::Sent.id());
        assert_eq!(delivered.sent_at, Some(501));
        assert!(delivered.body_enc.is_none(), "delivery clears the body");

        // Attempt 1 finally returns: neither its success nor its timeout may land.
        assert!(!repos.email_message.mark_sent(row.id, 1, 400).await.unwrap());
        assert!(
            !repos
                .email_message
                .mark_attempt_failed(row.id, 1, Some(430), "SMTP delivery timed out")
                .await
                .unwrap()
        );
        assert!(
            !repos
                .email_message
                .renew_lease(row.id, 1, 900)
                .await
                .unwrap()
        );

        let after = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, Status::Sent.id(), "sent must stay sent");
        assert_eq!(after.sent_at, Some(501));
        assert_eq!(after.attempts, 2);
        assert_eq!(after.lease_until, None);
        assert!(
            after.body_enc.is_none(),
            "stale failure must not restore the body"
        );
        assert_eq!(after.last_error, None);
    }

    /// The mirror image: attempt 2 fails terminally and attempt 1's late receipt must not
    /// turn the failed row into `sent` or clear its retained body.
    #[tokio::test]
    async fn a_stale_attempt_cannot_overwrite_a_failed_row() {
        let repos = repos().await;
        let row = enqueue(
            &repos,
            &cipher(),
            "test",
            "a@example.com",
            None,
            "s",
            b"raw",
            100,
        )
        .await
        .unwrap();

        repos
            .email_message
            .claim(row.id, 0, 100, POLICY.lease_until(100))
            .await
            .unwrap();
        reap_leases(&repos, 500).await.unwrap();
        repos
            .email_message
            .claim(row.id, 1, 500, POLICY.lease_until(500))
            .await
            .unwrap();
        assert!(
            repos
                .email_message
                .mark_attempt_failed(row.id, 2, None, "550 refused")
                .await
                .unwrap()
        );

        assert!(!repos.email_message.mark_sent(row.id, 1, 400).await.unwrap());
        let after = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, Status::Failed.id());
        assert_eq!(after.last_error.as_deref(), Some("550 refused"));
        assert!(
            after.body_enc.is_some(),
            "a failed row keeps its body for a manual retry"
        );
    }

    /// Once a lease is reaped, the attempt that held it has no write left until it claims again
    /// under a new attempt number. This closes the window in which a timed-out attempt could
    /// land while the row is waiting to be reclaimed.
    #[tokio::test]
    async fn a_reaped_attempt_cannot_finalize_the_row() {
        let repos = repos().await;
        let row = enqueue(
            &repos,
            &cipher(),
            "test",
            "a@example.com",
            None,
            "s",
            b"raw",
            100,
        )
        .await
        .unwrap();
        repos
            .email_message
            .claim(row.id, 0, 100, POLICY.lease_until(100))
            .await
            .unwrap();
        assert_eq!(reap_leases(&repos, 500).await.unwrap(), 1);

        assert!(!repos.email_message.mark_sent(row.id, 1, 400).await.unwrap());
        assert!(
            !repos
                .email_message
                .mark_attempt_failed(row.id, 1, Some(430), "timed out")
                .await
                .unwrap()
        );

        let after = repos
            .email_message
            .find_by_id(row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, Status::Pending.id());
        assert_eq!(after.attempts, 1);
        assert_eq!(after.lease_until, None);
        assert!(after.body_enc.is_some());
        assert_eq!(after.last_error, None);
        // The next claim (attempt 2) can now take over and finalize normally.
        assert!(
            repos
                .email_message
                .claim(row.id, 1, 500, POLICY.lease_until(500))
                .await
                .unwrap()
        );
        assert!(repos.email_message.mark_sent(row.id, 2, 501).await.unwrap());
    }
}
