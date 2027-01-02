pub use sea_orm_migration::prelude::*;

/// A connection helper for this crate's tests. Public because an integration test is
/// its own crate and cannot see `#[cfg(test)]`; hidden because it is not part of the
/// migrator API and the shipping server never touches it.
#[doc(hidden)]
pub mod tests_support;

/// Declare each migration once and register it, so adding one touches a single list.
macro_rules! migrations {
    ($($name:ident),* $(,)?) => {
        $(mod $name;)*

        /// Registered migration names in chain order, for tests that need to locate
        /// one step without hard-coding the chain length.
        #[cfg(test)]
        pub(crate) fn migration_names() -> Vec<&'static str> {
            vec![$(stringify!($name)),*]
        }

        pub struct Migrator;

        impl MigratorTrait for Migrator {
            fn migrations() -> Vec<Box<dyn MigrationTrait>> {
                vec![$(Box::new($name::Migration)),*]
            }
        }
    };
}

migrations!(
    m20260601_000001_create_users,
    m20260601_000002_create_api_tokens,
    m20260601_000003_create_repos,
    m20260601_000004_create_repo_members,
    m20260601_000005_create_commits,
    m20260601_000006_create_fs_objects,
    m20260601_000007_create_sync_tokens,
    m20260601_000008_create_dir_entries,
    m20260601_000009_create_user_2fa,
    m20260601_000010_create_user_2fa_backup_codes,
    m20260601_000011_create_share_links,
    m20260601_000012_create_upload_links,
    m20260603_000001_extend_schema,
    m20260604_000001_create_activities,
    m20260604_000002_create_wikis,
    m20260604_000003_create_sdoc_comments,
    m20260604_000004_create_metadata,
    m20260605_000001_create_client_login_tokens,
    m20260606_000001_store_json_in_fs_objects,
    m20260607_000001_create_s2fa_tokens,
    m20260607_000002_add_sync_token_peer_info,
    m20260607_000003_create_invitation_codes,
    m20260607_000004_add_invited_by_to_users,
    m20260607_000005_create_password_reset_tokens,
    m20260607_000006_add_is_admin_to_users,
    m20260607_000007_add_email_to_invitation_codes,
    m20260609_000001_create_file_lock_timestamps,
    m20260614_000001_add_is_dir_to_starred_files,
    m20260614_000002_add_old_path_to_activities,
    m20260619_000001_add_share_link_fields,
    m20260619_000003_add_detail_to_activities,
    m20260619_000004_create_avatars,
    m20260620_000001_create_file_trash,
    m20260620_000002_create_deleted_repos,
    m20260705_000001_add_storage_quota_to_users,
    m20260802_000001_create_webdav_keys,
    m20260806_000001_add_history_settings_to_repos,
    m20260806_000002_add_language_to_users,
    m20260806_000003_add_perf_indexes,
    m20260807_000001_stage_legacy_file_tags,
    m20260808_000001_create_repo_tags,
    m20260814_000001_add_repo_type,
    m20260814_000002_drop_wikis,
    m20260814_000003_create_wiki2_publish,
    m20260814_000004_add_sso_accessed_at,
    m20260814_000005_add_query_indexes,
    m20260814_000006_drop_sdoc_comments,
    m20260814_000007_add_more_query_indexes,
    m20260814_000008_add_remaining_indexes,
    m20260814_000009_drop_dir_entries,
    m20260816_000001_hash_tokens,
    m20260816_000002_add_api_token_pending,
    m20260823_000001_hash_short_lived_tokens,
    m20260829_000001_add_permission_to_webdav_keys,
    m20260830_000001_add_last_used_step_to_user_2fa,
    m20260901_000001_create_deleted_repo_archive,
    m20260902_000001_unique_webdav_key_hash,
    m20260910_000001_create_api_keys,
    m20260912_000001_migrate_webdav_keys_into_api_keys,
    m20260913_000001_add_source_and_user_agent_to_api_tokens,
    m20260915_000001_sync_token_per_device,
    m20260916_000001_add_pwd_hash_to_repos,
    m20260917_000001_add_merge_flags_to_commits,
    m20260918_000001_add_format_to_thumbnails,
    m20260918_000002_purge_legacy_thumbnail_sizes,
    m20260920_000001_drop_groups_and_contacts,
    m20260920_000002_purge_foreign_repo_members,
    m20260921_000001_create_email,
    m20260922_000001_create_settings,
    m20260923_000001_add_lease_to_email_messages,
    m20260924_000001_create_job_runs,
    m20260925_000001_purge_tick_run_history,
    m20260926_000001_drop_retired_settings_keys,
    m20260927_000002_retire_sandbox_grade_settings,
    m20261019_000001_add_email_verification,
    m20261019_000002_rename_registration_setting,
    m20261019_000003_split_share_link_switch,
    m20261019_000004_rename_default_quota_setting,
    m20261023_000001_backfill_repo_updated_at,
    m20261102_000001_create_face_tags,
    m20261113_000001_create_activity_items,
    m20261117_000001_create_pending_blocks,
    m20261123_000001_purge_nonretained_thumbnails,
    m20261124_000001_create_instance_meta,
    m20261127_000001_add_repo_visibility,
    m20261130_000001_drop_orphan_schema,
    m20261130_000002_drop_write_only_columns,
    m20261130_000003_strip_retired_capabilities,
    m20261204_000001_add_pending_since_to_user_2fa,
    m20270102_000001_create_deleted_repo_snapshots,
    m20270102_000002_backfill_legacy_file_tags,
    m20270103_000001_add_user_id_to_client_login_tokens,
    m20270103_000002_add_credential_epoch_to_users,
    m20270102_000001_add_thumbnail_fs_id,
    m20270102_000002_metadata_unique_keys,
);

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{EntityTrait, PaginatorTrait};
    use sea_orm_migration::MigratorTrait;
    use sea_orm_migration::seaql_migrations::Entity as SeaqlMigrations;

    /// Verify the whole chain applies cleanly to a fresh database, catching ordering,
    /// `self.manager` and index regressions that only show end-to-end.
    #[tokio::test]
    async fn migrates_fresh_database_from_scratch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db =
            crate::tests_support::connect(&crate::tests_support::file_uri(dir.path(), "test.db"))
                .await;

        Migrator::up(&db, None).await.expect("run all migrations");

        // Every migration must be recorded in the migrations table.
        let applied = SeaqlMigrations::find()
            .count(&db)
            .await
            .expect("count migrations");
        assert_eq!(
            applied as usize,
            Migrator::migrations().len(),
            "migration chain did not apply fully"
        );

        let _ = db.close().await;
    }

    /// The two commit indexes the hot read paths depend on must survive the chain:
    /// one migration adds them and a later one replaces the history index with a
    /// wider `(repo_id, ctime, id)` variant.
    #[tokio::test]
    async fn commit_query_indexes_exist_after_migrating() {
        use sea_orm::{ConnectionTrait, DbBackend, Statement};

        let dir = tempfile::tempdir().expect("tempdir");
        let db =
            crate::tests_support::connect(&crate::tests_support::file_uri(dir.path(), "test.db"))
                .await;
        Migrator::up(&db, None).await.expect("run all migrations");

        for index in ["idx_commits_commit_id", "idx_commits_repo_ctime_id"] {
            let row = db
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT name FROM sqlite_master WHERE type = 'index' AND name = ?",
                    [index.into()],
                ))
                .await
                .expect("query an index")
                .unwrap_or_else(|| panic!("missing index {index}"));
            assert_eq!(
                row.try_get::<String>("", "name").expect("name column"),
                index
            );
        }

        let _ = db.close().await;
    }
}
