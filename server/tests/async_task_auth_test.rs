//! Async task bodies must not keep authority their requester has lost.
//!
//! The handler checks the permission once, when the request is accepted. A task
//! runs later, after the permit and behind other queued work, so the body has to
//! check again: a membership revoked in that window must not turn a queued copy
//! into a write.

use crate::common::{TestFixture, create_test_user};
use server::tasks::run::JobState;
use server::tasks::spec::JobKey;

/// A copy submitted by a user with no write access fails instead of mutating the
/// library when it finally runs.
#[tokio::test]
async fn an_async_copy_without_write_access_fails_when_it_runs() {
    let f = TestFixture::new().await;
    let outsider = create_test_user(&f.server.db, "outsider@example.com", "password").await;

    let id = f
        .server
        .state
        .tasks
        .submit(
            JobKey::Copy,
            Some(outsider),
            serde_json::json!({
                "repo_id": f.repo_id,
                "src_dir": "/",
                "dst_dir": "/",
                "file_names": ["x.txt"],
                "email": "outsider@example.com",
            }),
            "Copy \"x.txt\"",
            Some(1),
        )
        .await
        .expect("the run is admitted");

    let mut terminal = None;
    for _ in 0..400 {
        let run = f.server.state.tasks.store().get(&id).expect("run exists");
        if run.state.is_terminal() {
            terminal = Some(run.state);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    match terminal.expect("the run reaches a terminal state") {
        JobState::Failed(message) => {
            assert!(
                message.contains("forbidden"),
                "the body must reject the run it may no longer perform: {message}"
            );
        }
        other => panic!("expected the run to fail on the missing permission, got {other:?}"),
    }
}
