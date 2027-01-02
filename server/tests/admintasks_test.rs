//! The two admin task pages, end to end.
//!
//! These drive the real router rather than the view models: what a page renders
//! from a live task system — which jobs exist, which of them this server did not
//! register, and what the journal holds — is not something a unit test can
//! stand in for.

use crate::common;

use common::TestServer;
use common::web::{csrf_of, page, page_content, ui_login};
use infra::settings::Section;
use server::i18n::I18n;
use server::repository::job_run::NewJobRun;
use server::settings::SettingsForm;
use server::tasks::spec::{JobKey, SkipReason};

const RUNS: &str = "/sysadmin/tasks/";
const REGISTRY: &str = "/sysadmin/tasks/registered/";

/// Sign in through the Web UI form and keep the session cookies. Redirects are
/// not followed, so a page that turns a request away reports its own status.
/// Everything the page renders, without the translation dictionary and the
/// bundle script that follow it. The dictionary ships every key with its
/// translation, so a raw key there is normal; a raw key in the body is not.
fn row_of<'h>(html: &'h str, marker: &str, next: &str) -> &'h str {
    let at = html
        .find(marker)
        .unwrap_or_else(|| panic!("no {marker} in the page"));
    let start = html[..at].rfind('<').unwrap_or(at);
    let after = at + marker.len();
    let end = html[after..]
        .find(next)
        .map(|i| after + i)
        .unwrap_or(html.len());
    &html[start..end]
}

/// The locale key naming a job, derived here the same way the page derives it:
/// an independent copy of the rule is what catches the rule changing.
fn job_name_key(slug: &str) -> String {
    format!("admin.job_{}", slug.replace('-', "_"))
}

async fn admin_server() -> (TestServer, reqwest::Client) {
    signed_in_admin(TestServer::start().await).await
}

/// Create the admin account on an already-built server and sign it in.
async fn signed_in_admin(server: TestServer) -> (TestServer, reqwest::Client) {
    common::create_test_admin(&server.db, "root@example.com", "password123").await;
    let admin = ui_login(&server, "root@example.com", "password123").await;
    (server, admin)
}

/// Both pages render for an administrator, each names the other, and neither
/// prints a locale key: a missing string falls back to its own identifier, which
/// is a defect only a reader would notice.
#[tokio::test]
async fn both_task_pages_render_for_an_admin() {
    let (server, admin) = admin_server().await;

    for path in [RUNS, REGISTRY] {
        let (status, html) = page(&server, &admin, path).await;
        assert_eq!(status, 200, "{path}");
        assert!(html.contains("class=\"page-title\""), "{path} has no title");
        assert!(
            !page_content(&html).contains("admin."),
            "{path} rendered a raw locale key"
        );
        assert_eq!(
            html.matches("class=\"nf-tab\"").count(),
            2,
            "{path} is not one of two task pages"
        );
        assert_eq!(
            html.matches("aria-current=\"page\"").count(),
            1,
            "{path} does not say which page it is"
        );
        // The account menu is the only route into this area and it lands on the
        // run list, so a page that stopped naming its sibling would strand it.
        let sibling = if path == RUNS { REGISTRY } else { RUNS };
        assert!(
            html.contains(&format!("href=\"{sibling}\"")),
            "{path} does not link to {sibling}"
        );
    }
}

/// The load measurements explain a run that is waiting, so they come first:
/// below the tab bar, and above both lists.
#[tokio::test]
async fn the_load_panel_sits_above_the_run_list() {
    let (server, admin) = admin_server().await;
    let (_, html) = page(&server, &admin, RUNS).await;
    let body = page_content(&html);

    let at = |needle: &str| {
        body.find(needle)
            .unwrap_or_else(|| panic!("the run page has no {needle}"))
    };
    assert!(
        at("data-panel=\"load\"") < at("data-panel=\"active\"")
            && at("data-panel=\"active\"") < at("data-panel=\"recent\""),
        "the run page's blocks are out of order"
    );
    assert!(
        at("Server load") < at("Recent runs"),
        "the load panel is not above the run list"
    );
}

#[tokio::test]
async fn a_non_admin_is_sent_away_from_both_pages() {
    let server = TestServer::start().await;
    common::create_test_user(&server.db, "user@example.com", "password123").await;
    let user = ui_login(&server, "user@example.com", "password123").await;

    for path in [RUNS, REGISTRY] {
        let (status, _) = page(&server, &user, path).await;
        // `Redirect::to` answers with 303 See Other.
        assert_eq!(status, 303, "{path} was served to a non-admin");
    }
}

/// Every job this server registered has a row, and the row is named in the
/// reader's language rather than by the slug the page is keyed on.
#[tokio::test]
async fn the_registry_names_every_registered_job() {
    let (server, admin) = admin_server().await;
    let (_, html) = page(&server, &admin, REGISTRY).await;
    let body = page_content(&html);
    let t = I18n::get(None);

    let mut registered = 0;
    for key in JobKey::ALL {
        if server.state.tasks.job(*key).is_none() {
            continue;
        }
        registered += 1;
        let slug = key.as_str();
        assert!(
            body.contains(&format!("data-task=\"{slug}\"")),
            "{slug} has no row"
        );
        let key = job_name_key(slug);
        assert!(
            body.contains(t.tr(&key)),
            "{slug} is not named in the reader's language"
        );
    }
    assert!(registered > 0, "a server with no jobs registers nothing");

    let services = server.state.tasks.services();
    for key in &services {
        assert!(
            body.contains(&format!("data-task=\"{}\"", key.as_str())),
            "{key:?} has no row"
        );
    }
}

/// A declared job this server did not register is named with the switch that
/// would bring it back, rather than left out of the page.
#[tokio::test]
async fn the_registry_names_the_jobs_it_did_not_register() {
    let (server, admin) = admin_server().await;
    let skipped = server.state.tasks.skipped();
    assert!(
        !skipped.is_empty(),
        "the default configuration does not run every declared job, so there is \
         something to report"
    );

    // A service the generation did not start is reported like a missing job,
    // not silently dropped from the page.
    if !server
        .state
        .tasks
        .services()
        .contains(&server::tasks::spec::ServiceKey::EventListener)
    {
        assert!(
            skipped.iter().any(|task| task.slug == "event-listener"),
            "the missing event listener is not reported"
        );
    }

    let (_, html) = page(&server, &admin, REGISTRY).await;
    let body = page_content(&html);
    for task in &skipped {
        let marker = format!("data-task-skipped=\"{}\"", task.slug);
        assert!(
            body.contains(&marker),
            "{task:?} is not reported as missing"
        );
        let row = row_of(body, &marker, "data-task-skipped=\"");
        assert!(
            !row.contains("admin."),
            "{task:?} reports its reason by locale key"
        );
    }
    assert!(body.contains("Not registered on this server"));
}

/// A switch saved for the next generation is not the same as a switch that is
/// off: the row and the page say a restart is pending.
#[tokio::test]
async fn a_saved_switch_waiting_for_a_restart_is_marked_on_its_job() {
    let (server, admin) = admin_server().await;
    let form = SettingsForm {
        values: [("index.enabled".to_string(), "true".to_string())]
            .into_iter()
            .collect(),
        secrets: Default::default(),
    };
    server
        .state
        .settings
        .save(Section::Maintenance, &form, None)
        .await
        .expect("saving the index switch");
    assert!(
        server
            .state
            .settings
            .pending_restart()
            .contains("index.enabled")
    );
    assert!(
        server
            .state
            .text_indexer()
            .err()
            .expect("the running server still has no indexer")
            .to_string()
            .contains("after the server restarts")
    );

    let (_, html) = page(&server, &admin, REGISTRY).await;
    let body = page_content(&html);
    let t = I18n::get(None);
    assert!(body.contains(t.tr("admin.tasks_pending_restart")));
    let row = row_of(
        body,
        r#"data-task-skipped="index-commit""#,
        r#"data-task-skipped=""#,
    );
    assert!(row.contains(t.tr("setting.pending_restart")), "{row}");
}

/// An index that is enabled but cannot be opened must not read as "off".
#[tokio::test]
async fn an_index_that_cannot_open_is_not_reported_as_switched_off() {
    let (server, admin) = signed_in_admin(TestServer::start_with_broken_index().await).await;
    assert!(server.state.indexer.is_none());
    assert!(server.state.tasks.skipped().iter().any(|task| {
        task.slug == JobKey::IndexCommit.as_str() && task.reason == SkipReason::IndexUnavailable
    }));

    let (_, html) = page(&server, &admin, REGISTRY).await;
    let body = page_content(&html);
    let t = I18n::get(None);
    let row = row_of(
        body,
        r#"data-task-skipped="index-commit""#,
        r#"data-task-skipped=""#,
    );
    assert!(row.contains(t.tr("admin.skip_index_unavailable")), "{row}");
    assert!(!row.contains(t.tr("admin.skip_index_off")), "{row}");
    assert!(
        server
            .state
            .text_indexer()
            .err()
            .expect("broken index has no writer")
            .to_string()
            .contains("could not be opened")
    );
}

/// Turning the backfill off is not turning full-text search off.
#[tokio::test]
async fn index_backfill_off_is_not_the_master_switch() {
    let (server, admin) = signed_in_admin(TestServer::start_with_index_no_backfill().await).await;
    assert!(server.state.tasks.job(JobKey::IndexCommit).is_some());
    assert!(server.state.tasks.skipped().iter().any(|task| {
        task.slug == JobKey::IndexBackfill.as_str() && task.reason == SkipReason::IndexBackfillOff
    }));

    let (_, html) = page(&server, &admin, REGISTRY).await;
    let body = page_content(&html);
    let t = I18n::get(None);
    assert!(body.contains(&format!(r#"data-task="{}""#, JobKey::IndexCommit.as_str())));
    let row = row_of(
        body,
        r#"data-task-skipped="index-backfill""#,
        r#"data-task-skipped=""#,
    );
    assert!(row.contains(t.tr("admin.skip_index_backfill_off")), "{row}");
    assert!(!row.contains(t.tr("admin.skip_index_off")), "{row}");
}

/// Turning the face-tag backfill off is not turning the master switch off.
#[tokio::test]
async fn a_face_tag_backfill_switch_is_not_the_master_switch() {
    let (server, admin) = signed_in_admin(TestServer::start_with_face_tags().await).await;
    assert!(server.state.tasks.job(JobKey::FaceTagScan).is_some());
    assert!(server.state.tasks.skipped().iter().any(|task| {
        task.slug == JobKey::FaceTagBackfill.as_str()
            && task.reason == SkipReason::FaceTagsBackfillOff
    }));

    let (_, html) = page(&server, &admin, REGISTRY).await;
    let body = page_content(&html);
    let t = I18n::get(None);
    let row = row_of(
        body,
        r#"data-task-skipped="face-tag-backfill""#,
        r#"data-task-skipped=""#,
    );
    assert!(
        row.contains(t.tr("admin.skip_face_tags_backfill_off")),
        "{row}"
    );
    assert!(!row.contains(t.tr("admin.skip_face_tags_off")), "{row}");
}

async fn seed_run(
    server: &TestServer,
    id: &str,
    key: JobKey,
    phase: &str,
    error: Option<&str>,
    finished_at: i64,
) {
    let journal = server.repos.job_run.clone();
    journal
        .enqueue(
            NewJobRun {
                id: id.to_string(),
                kind: key.as_str().to_string(),
                owner: None,
                summary: String::new(),
                params: None,
                created_at: finished_at - 5,
            },
            finished_at + 300,
        )
        .await
        .unwrap();
    journal
        .mark_running(id, 1, finished_at - 5, finished_at + 300)
        .await
        .unwrap();
    journal
        .finish(id, 1, phase, error, None, None, finished_at)
        .await
        .unwrap();
}

/// A journalled run is named, labelled with its verdict in the reader's
/// language, and never printed as the slug and wire phase the database holds.
#[tokio::test]
async fn a_journal_row_is_named_and_state_labelled() {
    let (server, admin) = admin_server().await;

    let journal = server.repos.job_run.clone();
    let now = chrono::Utc::now().timestamp();
    journal
        .enqueue(
            NewJobRun {
                id: "journalled-run".to_string(),
                kind: JobKey::GarbageCollection.as_str().to_string(),
                owner: None,
                summary: "nothing to remove".to_string(),
                params: None,
                created_at: now,
            },
            now + 300,
        )
        .await
        .unwrap();
    journal
        .finish(
            "journalled-run",
            1,
            "succeeded",
            None,
            Some(4),
            None,
            now + 1,
        )
        .await
        .unwrap();

    // A second, older run, so the row below has a real end. Without it the
    // slice would run to the end of the page and these assertions would pass
    // on markup that is not this row — which is exactly what an end marker
    // naming a class the page does not carry (`class="nf-list"`) did.
    journal
        .enqueue(
            NewJobRun {
                id: "journalled-other".to_string(),
                kind: JobKey::ExpiredDataCleanup.as_str().to_string(),
                owner: None,
                summary: "no links to clean".to_string(),
                params: None,
                created_at: now - 600,
            },
            now + 300,
        )
        .await
        .unwrap();
    journal
        .finish(
            "journalled-other",
            1,
            "succeeded",
            None,
            None,
            None,
            now - 599,
        )
        .await
        .unwrap();

    let (_, html) = page(&server, &admin, RUNS).await;
    let row = row_of(
        page_content(&html),
        "data-run=\"journalled-run\"",
        "data-run=\"",
    );

    assert!(
        !row.contains("journalled-other"),
        "the row slice ran past its end: {row}"
    );
    assert!(row.contains("Garbage collection"), "{row}");
    assert!(
        row.contains("badge-green") && row.contains(">Succeeded</span>"),
        "the verdict is not labelled: {row}"
    );
    assert!(
        !row.contains("succeeded"),
        "the wire phase reached the page: {row}"
    );
    assert!(!row.contains(">gc<"), "the slug reached the page: {row}");
    assert!(row.contains("The server"), "{row}");
    assert!(row.contains("journalled-run"), "{row}");
    assert!(row.contains("nothing to remove"), "{row}");
}

/// A list that is filtered by job, by verdict, or by both, and keeps the choice
/// the reader did not make.
#[tokio::test]
async fn the_run_list_can_be_narrowed_by_job_and_by_verdict() {
    let (server, admin) = admin_server().await;
    let journal = server.repos.job_run.clone();
    let now = chrono::Utc::now().timestamp();

    for (id, kind, phase) in [
        ("gc-ok", JobKey::GarbageCollection, "succeeded"),
        ("gc-bad", JobKey::GarbageCollection, "failed"),
        ("reindex-ok", JobKey::Reindex, "succeeded"),
    ] {
        journal
            .record_finished(server::repository::job_run::FinishedJobRun {
                id: id.to_string(),
                kind: kind.as_str().to_string(),
                owner: None,
                phase: phase.to_string(),
                summary: "did work".to_string(),
                error: None,
                processed: None,
                attempt: 1,
                created_at: now,
                started_at: Some(now),
                finished_at: now,
            })
            .await
            .unwrap();
        // Distinct seconds, so the newest-first order is not a tie.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    let body_of = |html: &str| page_content(html).to_string();

    let (_, html) = page(&server, &admin, RUNS).await;
    let body = body_of(&html);
    assert_eq!(body.matches("data-run=\"").count(), 3, "all three rows");

    let (_, html) = page(&server, &admin, "/sysadmin/tasks/?kind=gc").await;
    let body = body_of(&html);
    assert!(body.contains("data-run=\"gc-ok\""), "{body}");
    assert!(body.contains("data-run=\"gc-bad\""), "{body}");
    assert!(!body.contains("data-run=\"reindex-ok\""), "{body}");
    assert!(
        body.contains("href=\"/sysadmin/tasks/?kind=gc&#38;outcome=failed\""),
        "the verdict filter kept the job: {body}"
    );

    let (_, html) = page(&server, &admin, "/sysadmin/tasks/?outcome=failed").await;
    let body = body_of(&html);
    assert!(body.contains("data-run=\"gc-bad\""), "{body}");
    assert!(!body.contains("data-run=\"gc-ok\""), "{body}");
    assert!(!body.contains("data-run=\"reindex-ok\""), "{body}");

    let (_, html) = page(
        &server,
        &admin,
        "/sysadmin/tasks/?kind=reindex&outcome=failed",
    )
    .await;
    let body = body_of(&html);
    assert!(
        body.contains("No recorded run matches this filter"),
        "an empty filtered list says why: {body}"
    );
    assert!(
        !body.contains("No finished run has been recorded yet"),
        "and does not claim nothing ever happened: {body}"
    );

    // A stale bookmark asks for something that is not there, so the page shows
    // everything rather than an empty list.
    let (_, html) = page(&server, &admin, "/sysadmin/tasks/?kind=Not A Job").await;
    let body = body_of(&html);
    assert_eq!(body.matches("data-run=\"").count(), 3);
}

/// The run columns are fixed-width and right-aligned, which is what lets the
/// times be compared down the list rather than read one row at a time. The
/// classes are the whole mechanism, and only a page test sees them.
#[tokio::test]
async fn a_run_row_pins_its_time_columns() {
    let (server, admin) = admin_server().await;
    seed_run(
        &server,
        "pinned-run",
        JobKey::GarbageCollection,
        "succeeded",
        None,
        chrono::Utc::now().timestamp(),
    )
    .await;

    let (_, html) = page(&server, &admin, RUNS).await;
    let body = page_content(&html);
    for expected in [
        "class=\"w-[112px] text-right\" data-fact=\"finished\"",
        "class=\"w-[64px] text-right\" data-fact=\"duration\"",
        "data-fact=\"owner\"",
    ] {
        assert!(body.contains(expected), "the run list has no {expected}");
    }
}

/// A failure is what the list is scanned for, so the job's own error is on the
/// row rather than only behind the disclosure.
#[tokio::test]
async fn a_failed_run_shows_its_error_on_the_row() {
    let (server, admin) = admin_server().await;
    seed_run(
        &server,
        "failed-run",
        JobKey::GarbageCollection,
        "failed",
        Some("database is locked"),
        chrono::Utc::now().timestamp(),
    )
    .await;

    let (_, html) = page(&server, &admin, RUNS).await;
    // Up to this row's own duration column: the disclosure follows it, and the
    // error has to be readable without opening that.
    let row = row_of(
        page_content(&html),
        "data-run=\"failed-run\"",
        "data-fact=\"duration\"",
    );
    assert!(row.contains("nf-prow-hi text-err-text"), "{row}");
    assert!(row.contains("database is locked"), "{row}");
}

/// A run whose start was never recorded has no duration to report, which is not
/// a duration of zero: the column says so with a dash and keeps its width, so
/// the rows above it stay aligned.
#[tokio::test]
async fn a_run_without_a_start_says_its_duration_is_unknown() {
    let (server, admin) = admin_server().await;
    let journal = server.repos.job_run.clone();
    let now = chrono::Utc::now().timestamp();
    journal
        .enqueue(
            NewJobRun {
                id: "unstarted-run".to_string(),
                kind: JobKey::GarbageCollection.as_str().to_string(),
                owner: None,
                summary: String::new(),
                params: None,
                created_at: now - 5,
            },
            now + 300,
        )
        .await
        .unwrap();
    journal
        .finish("unstarted-run", 1, "cancelled", None, None, None, now)
        .await
        .unwrap();

    let (_, html) = page(&server, &admin, RUNS).await;
    let row = row_of(
        page_content(&html),
        "data-run=\"unstarted-run\"",
        "nf-xrow-more",
    );
    assert!(
        row.contains("class=\"w-[64px] text-right text-ink-3\" data-fact=\"duration\""),
        "{row}"
    );
    assert!(row.contains("&mdash;"), "{row}");
}

/// The registry columns are fixed-width and right-aligned, so the jobs' last
/// runs and durations can be compared down the list rather than read one row at
/// a time. The classes are the whole mechanism, and only a page test sees them.
#[tokio::test]
async fn a_registry_row_pins_its_columns() {
    let (server, admin) = admin_server().await;
    let (_, html) = page(&server, &admin, REGISTRY).await;
    let body = page_content(&html);

    for expected in ["data-fact=\"last_run\"", "data-fact=\"duration\""] {
        assert!(body.contains(expected), "the registry has no {expected}");
    }
    // Both branches of each column keep the width, or the rows above and below
    // a dash would stop lining up.
    for width in ["w-[112px] text-right", "w-[64px] text-right"] {
        assert!(body.contains(width), "the registry has no {width} column");
    }
}

/// A job that has never run reports no counters at all: zero and "no such
/// number" must not look the same, in the row or in its disclosure.
#[tokio::test]
async fn a_job_that_has_never_run_reports_no_counters_on_the_page() {
    let (server, admin) = admin_server().await;
    let (_, html) = page(&server, &admin, REGISTRY).await;
    let body = page_content(&html);

    // An on-demand job only runs when a client asks, so a fresh server has one
    // that has never run. The slice ends at the next row, so it covers this
    // row's own disclosure and nothing after it.
    let row = row_of(body, ">Has not run yet<", "data-task=\"");
    assert!(
        !row.contains("data-counter"),
        "a job that has never run reported counters: {row}"
    );
}

/// A restart empties the process-lifetime counters but not the journal, so the
/// registry reads the last verdict back rather than claiming the job never ran.
#[tokio::test]
async fn the_registry_reads_the_last_verdict_back_after_a_restart() {
    let (server, admin) = admin_server().await;
    let now = chrono::Utc::now().timestamp();
    server
        .repos
        .job_run
        .record_finished(server::repository::job_run::FinishedJobRun {
            id: "before-the-restart".to_string(),
            kind: JobKey::ExpiredDataCleanup.as_str().to_string(),
            owner: None,
            phase: "succeeded".to_string(),
            summary: "Removed 3 expired tokens".to_string(),
            error: None,
            processed: Some(3),
            attempt: 1,
            created_at: now - 5,
            started_at: Some(now - 5),
            finished_at: now,
        })
        .await
        .unwrap();

    server.state.tasks.seed_stats_from_journal().await;

    let (_, html) = page(&server, &admin, REGISTRY).await;
    let body = page_content(&html);
    // A job this configuration runs, so the row is a task rather than a
    // "not registered" entry: the default test server switches GC off.
    let row = row_of(body, "data-task=\"expired-data-cleanup\"", "data-task=\"");
    assert!(
        !row.contains("Has not run yet"),
        "the journal says it ran: {row}"
    );
    assert!(
        row.contains("data-ts="),
        "the last run has a stamp the browser renders: {row}"
    );
    assert!(
        row.contains("Removed 3 expired tokens"),
        "and the job's own report: {row}"
    );
    assert!(
        !row.contains("data-counter"),
        "the lifetime counters belong to the running process and start empty after a restart: {row}"
    );
    assert!(
        !row.contains("ms</span>"),
        "the last duration is a process-lifetime value, so it is blank after a restart: {row}"
    );
    // The counters heading names their scope so the empty section and the
    // restored last run cannot be misread as a persistent total.
    assert_eq!(
        server::i18n::I18n::get(Some("en")).tr("admin.detail_counters"),
        "Totals (since this process started)"
    );
}

/// Triggering a job answers the browser with the page its button lives on,
/// carrying the confirmation.
#[tokio::test]
async fn triggering_redirects_back_to_the_registry() {
    let (server, admin) = admin_server().await;
    let (_, html) = page(&server, &admin, REGISTRY).await;
    let csrf = csrf_of(&html);

    let resp = admin
        .post(format!(
            "{}/sysadmin/tasks/expired-data-cleanup/trigger/",
            server.base_url
        ))
        .form(&[("csrf_token", &csrf)])
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 302);
    assert_eq!(
        resp.headers()["location"],
        "/sysadmin/tasks/registered/?action=triggered"
    );

    let (status, html) = page(
        &server,
        &admin,
        "/sysadmin/tasks/registered/?action=triggered",
    )
    .await;
    assert_eq!(status, 200);
    assert!(html.contains("nf-banner is-ok"), "no confirmation banner");
    assert!(html.contains("Task triggered"));
}

/// A browser form gets a page back whatever happens: a slug no job answers to,
/// and a job that cannot be run by hand, both report on the registry rather
/// than answering with the API's JSON error body.
#[tokio::test]
async fn a_refused_trigger_reports_on_the_registry() {
    let (server, admin) = admin_server().await;
    let (_, html) = page(&server, &admin, REGISTRY).await;
    let csrf = csrf_of(&html);

    for (slug, expected) in [
        ("no-such-task", "No task named"),
        ("copy", "cannot be triggered by hand"),
    ] {
        let resp = admin
            .post(format!(
                "{}/sysadmin/tasks/{slug}/trigger/",
                server.base_url
            ))
            .form(&[("csrf_token", &csrf)])
            .send()
            .await
            .unwrap();

        assert_eq!(resp.status(), 200, "{slug}");
        assert!(
            resp.headers()["content-type"]
                .to_str()
                .unwrap()
                .contains("text/html"),
            "{slug} answered with something other than a page"
        );
        let body = resp.text().await.unwrap();
        assert!(body.contains("nf-banner is-err"), "{slug} has no banner");
        assert!(body.contains(expected), "{slug} did not say why: {body}");
        assert!(
            !body.contains("error_msg"),
            "{slug} answered with the API's error body"
        );
    }
}

/// The run list offers a cancel for a job that declared a checkpoint, and the
/// task system answers whether the request could be made.
#[tokio::test]
async fn a_cancellable_run_offers_cancel_and_reports_the_request() {
    let (server, admin) = admin_server().await;
    let run = server::tasks::run::JobRun::queued(
        JobKey::Reindex,
        server::tasks::Origin::Request,
        server::tasks::Visibility::Admin,
        None,
        serde_json::json!({"repo_id": "r1"}),
        "cancel me",
        None,
        chrono::Utc::now().timestamp(),
    );
    let id = run.id.as_str().to_string();
    server
        .state
        .tasks
        .store()
        .insert(run)
        .expect("the test run fits the store");

    let (_, html) = page(&server, &admin, RUNS).await;
    assert!(html.contains(&format!("data-run=\"{id}\"")), "no run row");
    assert!(
        html.contains(&format!("/sysadmin/tasks/runs/{id}/cancel/")),
        "the row offers no cancel"
    );
    let csrf = csrf_of(&html);

    let resp = admin
        .post(format!(
            "{}/sysadmin/tasks/runs/{id}/cancel/",
            server.base_url
        ))
        .form(&[("csrf_token", &csrf)])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302);
    assert_eq!(
        resp.headers()["location"],
        "/sysadmin/tasks/?action=cancel_requested"
    );

    let (status, html) = page(&server, &admin, "/sysadmin/tasks/?action=cancel_requested").await;
    assert_eq!(status, 200);
    assert!(html.contains("Cancellation requested"), "{html}");
}

/// A job that cannot be interrupted reports why instead of pretending.
#[tokio::test]
async fn a_run_that_cannot_be_cancelled_says_so() {
    let (server, admin) = admin_server().await;
    let run = server::tasks::run::JobRun::queued(
        JobKey::Copy,
        server::tasks::Origin::Request,
        server::tasks::Visibility::Admin,
        None,
        serde_json::json!({"repo_id": "r1"}),
        "not cancellable",
        None,
        chrono::Utc::now().timestamp(),
    );
    let id = run.id.as_str().to_string();
    server.state.tasks.store().insert(run).unwrap();

    let (_, html) = page(&server, &admin, RUNS).await;
    assert!(
        !html.contains(&format!("/sysadmin/tasks/runs/{id}/cancel/")),
        "a job without a checkpoint must not offer a cancel"
    );
    // The runs page embeds a CSRF token only when it renders a form; the
    // registry page always has one.
    let (_, registry) = page(&server, &admin, REGISTRY).await;
    let csrf = csrf_of(&registry);

    let resp = admin
        .post(format!(
            "{}/sysadmin/tasks/runs/{id}/cancel/",
            server.base_url
        ))
        .form(&[("csrf_token", &csrf)])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 302);
    assert_eq!(
        resp.headers()["location"],
        "/sysadmin/tasks/?action=cancel_failed"
    );
    let (_, html) = page(&server, &admin, "/sysadmin/tasks/?action=cancel_failed").await;
    assert!(html.contains("cannot be cancelled"), "{html}");
}
