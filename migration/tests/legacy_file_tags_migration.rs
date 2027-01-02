//! A database coming from 0.1.8 keeps its flat file tags when upgraded through
//! the 0.1.9 tag redesign.
//!
//! The staging migration runs immediately before the redesign drops the old
//! table; the backfill runs after all schema additions. This test stops the
//! chain before staging, seeds the old `(repo_id, file_path, tag_name)` rows,
//! then lets the rest of the chain apply.

use migration::{Migrator, MigratorTrait};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};

/// The migration that copies the legacy rows out of the old table.
const STAGE: &str = "m20260807_000001_stage_legacy_file_tags";
const REPO: &str = "11111111-2222-3333-4444-555555555555";
const DELETED_REPO: &str = "22222222-3333-4444-5555-666666666666";
/// Migrations appended after 0.1.29, in registration order.
const NEW_TAIL: [&str; 6] = [
    "m20270102_000001_create_deleted_repo_snapshots",
    "m20270102_000002_backfill_legacy_file_tags",
    "m20270103_000001_add_user_id_to_client_login_tokens",
    "m20270103_000002_add_credential_epoch_to_users",
    "m20270102_000001_add_thumbnail_fs_id",
    "m20270102_000002_metadata_unique_keys",
];

fn steps_before(name: &str) -> u32 {
    Migrator::migrations()
        .iter()
        .position(|migration| migration.name() == name)
        .expect("the named migration must exist") as u32
}

async fn count(db: &DatabaseConnection, sql: &str) -> i64 {
    db.query_one_raw(Statement::from_string(DbBackend::Sqlite, sql.to_string()))
        .await
        .expect("query")
        .expect("one row")
        .try_get("", "n")
        .expect("count column")
}

#[tokio::test]
async fn legacy_flat_tags_survive_the_tag_redesign() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = migration::tests_support::connect(&migration::tests_support::file_uri(
        dir.path(),
        "legacy-tags.db",
    ))
    .await;

    // Stop right before the staging migration, while the old file_tags table
    // still has its (repo_id, file_path, tag_name) shape.
    Migrator::up(&db, Some(steps_before(STAGE)))
        .await
        .expect("migrate to the pre-staging schema");
    assert!(
        count(
            &db,
            "SELECT COUNT(*) AS n FROM pragma_table_info('file_tags') WHERE name = 'tag_name'"
        )
        .await
            > 0,
        "the legacy schema must still be present before staging"
    );

    db.execute_unprepared(
        "INSERT INTO users (id, email, password_hash, created_at) \
         VALUES (1, 'owner@example.com', 'x', 1)",
    )
    .await
    .expect("seed user");
    for (repo, name) in [(REPO, "library"), (DELETED_REPO, "gone")] {
        db.execute_unprepared(&format!(
            "INSERT INTO repos (id, name, owner_id, created_at, updated_at) \
             VALUES ('{repo}', '{name}', 1, 1, 1)"
        ))
        .await
        .expect("seed repo");
    }
    db.execute_unprepared(&format!(
        "INSERT INTO file_tags (repo_id, file_path, tag_name, created_at) VALUES \
         ('{REPO}', '/a.txt', 'old-important', 100), \
         ('{REPO}', '/b.txt', 'old-important', 101), \
         ('{REPO}', '/a.txt', 'old-review', 102)"
    ))
    .await
    .expect("seed legacy tags");

    // The deleted-repository row simulates a tag whose repository disappears
    // after the staging copy but before the backfill runs.
    db.execute_unprepared(&format!(
        "INSERT INTO file_tags (repo_id, file_path, tag_name, created_at) \
         VALUES ('{DELETED_REPO}', '/gone.txt', 'orphan', 103)"
    ))
    .await
    .expect("seed orphan legacy tag");

    // Apply the staging migration, then remove the repository while the old
    // cascading table is still in place. The staging row survives without a
    // foreign key and must be ignored by the backfill.
    Migrator::up(&db, Some(steps_before(STAGE) + 1))
        .await
        .expect("stage legacy tags");
    db.execute_unprepared(&format!("DELETE FROM repos WHERE id = '{DELETED_REPO}'"))
        .await
        .expect("remove repository after staging");

    Migrator::up(&db, None).await.expect("finish the upgrade");

    assert_eq!(
        count(
            &db,
            &format!(
                "SELECT COUNT(*) AS n FROM repo_tags WHERE repo_id = '{REPO}' \
                 AND source = 'manual' AND label_key IS NULL"
            )
        )
        .await,
        2,
        "each distinct legacy tag name becomes one repo tag definition"
    );
    assert_eq!(
        count(
            &db,
            &format!(
                "SELECT COUNT(*) AS n FROM file_tags ft JOIN repo_tags rt ON rt.id = ft.repo_tag_id \
                 WHERE ft.repo_id = '{REPO}' AND rt.name = 'old-important' \
                 AND ft.file_path IN ('/a.txt', '/b.txt')"
            )
        )
        .await,
        2,
        "both files keep the shared tag"
    );
    assert_eq!(
        count(
            &db,
            &format!(
                "SELECT COUNT(*) AS n FROM file_tags ft JOIN repo_tags rt ON rt.id = ft.repo_tag_id \
                 WHERE ft.repo_id = '{REPO}' AND rt.name = 'old-review' AND ft.file_path = '/a.txt' \
                 AND ft.created_at = 102"
            )
        )
        .await,
        1,
        "association time and path are preserved"
    );
    assert_eq!(
        count(
            &db,
            &format!(
                "SELECT COUNT(*) AS n FROM repo_tags rt JOIN file_tags ft ON ft.repo_tag_id = rt.id \
                 WHERE rt.repo_id = '{REPO}' AND rt.name = 'old-important' \
                 AND rt.color = '#e6e6e6'"
            )
        )
        .await,
        2,
        "legacy tags get the default color"
    );
    assert_eq!(
        count(
            &db,
            &format!("SELECT COUNT(*) AS n FROM repo_tags WHERE repo_id = '{DELETED_REPO}'")
        )
        .await,
        0,
        "orphaned legacy tags are not resurrected"
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'table' \
             AND name = 'legacy_file_tag_staging'"
        )
        .await,
        0,
        "the staging table is removed after the backfill"
    );
}

/// A database created by a release that already ran the tag redesign must
/// upgrade cleanly even though the staging migration was inserted before that
/// already-applied redesign. The staging step has to become a no-op and the
/// backfill must leave the existing tag definitions and associations alone.
#[tokio::test]
async fn current_database_upgrade_keeps_modern_tags_when_the_bridge_runs_late() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = migration::tests_support::connect(&migration::tests_support::file_uri(
        dir.path(),
        "current-tags.db",
    ))
    .await;

    // Build the complete schema, then roll back the six migrations appended at
    // the end and remove the late bridge from the ledger. The redesign and all
    // older migrations stay applied, which is exactly the state of a 0.1.29
    // database opening a release that carries the tag backfill.
    Migrator::up(&db, None)
        .await
        .expect("install the current schema");
    Migrator::down(&db, Some(NEW_TAIL.len() as u32))
        .await
        .expect("roll back migrations added after 0.1.29");

    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) AS n FROM seaql_migrations \
             WHERE version = 'm20260808_000001_create_repo_tags'"
        )
        .await,
        1,
        "the tag redesign must already be applied"
    );
    for name in NEW_TAIL {
        assert_eq!(
            count(
                &db,
                &format!("SELECT COUNT(*) AS n FROM seaql_migrations WHERE version = '{name}'")
            )
            .await,
            0,
            "{name} must be pending again"
        );
    }

    db.execute_unprepared("DROP TABLE IF EXISTS legacy_file_tag_staging")
        .await
        .expect("remove the freshly installed staging table");
    db.execute_unprepared(&format!(
        "DELETE FROM seaql_migrations WHERE version = '{STAGE}'"
    ))
    .await
    .expect("mark the late staging migration pending");

    db.execute_unprepared(
        "INSERT INTO users (id, email, password_hash, created_at) \
         VALUES (1, 'owner@example.com', 'x', 1)",
    )
    .await
    .expect("seed user");
    db.execute_unprepared(&format!(
        "INSERT INTO repos (id, name, owner_id, created_at, updated_at) \
         VALUES ('{REPO}', 'modern', 1, 1, 1)"
    ))
    .await
    .expect("seed repo");
    db.execute_unprepared(&format!(
        "INSERT INTO repo_tags (repo_id, name, color, created_at) \
         VALUES ('{REPO}', 'modern-tag', '#123456', 200)"
    ))
    .await
    .expect("seed modern tag definition");
    db.execute_unprepared(&format!(
        "INSERT INTO file_tags (repo_id, file_path, repo_tag_id, created_at) \
         SELECT '{REPO}', '/modern.txt', id, 201 FROM repo_tags \
         WHERE repo_id = '{REPO}' AND name = 'modern-tag'"
    ))
    .await
    .expect("seed modern tag association");

    Migrator::up(&db, None)
        .await
        .expect("upgrade a current database");

    assert_eq!(
        count(
            &db,
            &format!(
                "SELECT COUNT(*) AS n FROM repo_tags \
                 WHERE repo_id = '{REPO}' AND name = 'modern-tag' AND color = '#123456'"
            )
        )
        .await,
        1,
        "the existing tag definition must be preserved once"
    );
    assert_eq!(
        count(
            &db,
            &format!(
                "SELECT COUNT(*) AS n FROM file_tags ft \
                 JOIN repo_tags rt ON rt.id = ft.repo_tag_id \
                 WHERE ft.repo_id = '{REPO}' AND ft.file_path = '/modern.txt' \
                   AND rt.name = 'modern-tag' AND ft.created_at = 201"
            )
        )
        .await,
        1,
        "the existing association must be preserved once"
    );
    assert_eq!(
        count(&db, "SELECT COUNT(*) AS n FROM file_tags").await,
        1,
        "the late bridge must not add legacy rows to a modern database"
    );
    for name in NEW_TAIL {
        assert_eq!(
            count(
                &db,
                &format!("SELECT COUNT(*) AS n FROM seaql_migrations WHERE version = '{name}'")
            )
            .await,
            1,
            "{name} must be applied after the upgrade"
        );
    }
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'table' \
             AND name = 'legacy_file_tag_staging'"
        )
        .await,
        0,
        "the bridge staging table must be removed"
    );
}
