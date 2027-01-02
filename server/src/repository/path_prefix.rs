//! Exact path-boundary predicates for path-keyed tables.
//!
//! Tags and stars are keyed by repository path. A range such as
//! `path >= P AND path < P || '/\u{10FFFF}'` treats `/report.pdf` as a child of
//! `/report` (`.` sorts before `/`), so deleting or renaming `/report` silently
//! touched its same-prefix siblings. Every prefix operation must instead match
//! the path itself or a path below `P/`, with the boundary computed by SQLite's
//! character `length` and `substr` so Unicode names work unchanged.

use base::error::AppError;

/// Normalize a base path before it is used in a prefix predicate.
///
/// `//a//b/` and `a/b` address the same stored path, so they are canonicalized
/// once here. An empty path is rejected rather than normalized to the library
/// root, which would make a delete clear every row in the repository.
pub(crate) fn normalize_path(path: &str) -> Result<String, AppError> {
    if path.trim().is_empty() {
        return Err(AppError::BadRequest("path must not be empty".into()));
    }
    base::sanitize::safe_normalize_path(path)
        .map_err(|e| AppError::BadRequest(format!("invalid path: {e}")))
}

/// Normalize the two sides of a path rewrite. The library root cannot be
/// renamed, and a no-op rewrite is rejected instead of touching every row.
pub(crate) fn normalize_rename_paths(
    old_path: &str,
    new_path: &str,
) -> Result<(String, String), AppError> {
    let old = normalize_path(old_path)?;
    let new = normalize_path(new_path)?;
    if old == "/" || new == "/" {
        return Err(AppError::BadRequest(
            "cannot rename the library root".into(),
        ));
    }
    if old == new {
        return Err(AppError::BadRequest(
            "rename source and destination are equal".into(),
        ));
    }
    Ok((old, new))
}

/// SQL predicate matching `column = base` or a descendant below `base + '/'`.
///
/// `placeholder` is the SQL parameter carrying the normalized base (for
/// example `$2`). The root matches every absolute stored path. No `LIKE` is
/// used, so `%` and `_` in a file name need no escaping.
pub(crate) fn scope_predicate(column: &str, base: &str, placeholder: &str) -> String {
    if base == "/" {
        // The root is its own row and the ancestor of every other stored path;
        // all stored paths are absolute.
        format!("({column} = '/' OR substr({column}, 1, 1) = '/')")
    } else {
        format!(
            "({column} = {placeholder} OR substr({column}, 1, length({placeholder}) + 1) = {placeholder} || '/')"
        )
    }
}

/// SQL expression that rewrites a matched path from `old` to `new`.
///
/// The caller has already rejected a root rename, so `length(old) + 1` always
/// lands on the suffix after the old base (with its separating `/`).
pub(crate) fn rename_expression(
    column: &str,
    new_placeholder: &str,
    old_placeholder: &str,
) -> String {
    format!("{new_placeholder} || substr({column}, length({old_placeholder}) + 1)")
}

#[cfg(test)]
mod tests {
    use super::{normalize_path, normalize_rename_paths, rename_expression, scope_predicate};
    use sea_orm::{ConnectionTrait, Database, DatabaseBackend, Statement};

    async fn collect_matching(paths: &[&str], base: &str) -> Vec<String> {
        let db = Database::connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "CREATE TABLE t (p TEXT NOT NULL)",
        ))
        .await
        .expect("create table");
        for path in paths {
            db.execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                "INSERT INTO t (p) VALUES ($1)",
                [(*path).into()],
            ))
            .await
            .expect("insert path");
        }
        let predicate = scope_predicate("p", base, "$1");
        let sql = format!("SELECT p FROM t WHERE {predicate} ORDER BY p");
        let rows = db
            .query_all_raw(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                sql,
                [base.into()],
            ))
            .await
            .expect("query rows");
        rows.iter()
            .map(|row| row.try_get::<String>("", "p").expect("path column"))
            .collect()
    }

    #[tokio::test]
    async fn siblings_with_the_same_prefix_are_not_descendants() {
        let paths = [
            "/report",
            "/report.pdf",
            "/report2",
            "/report-extra",
            "/report.txt/x",
            "/report/sub.txt",
            "/report/sub/deep.txt",
            "/report/子.txt",
            "/report ",
        ];
        assert_eq!(
            collect_matching(&paths, "/report").await,
            vec![
                "/report",
                "/report/sub.txt",
                "/report/sub/deep.txt",
                "/report/子.txt",
            ],
            "only the path itself and true descendants match"
        );
    }

    #[tokio::test]
    async fn root_matches_every_stored_path_exactly_once() {
        let paths = ["/", "/a", "/a/b", "/a.pdf", "/资料/报告.txt"];
        assert_eq!(
            collect_matching(&paths, "/").await,
            vec!["/", "/a", "/a.pdf", "/a/b", "/资料/报告.txt"]
        );
    }

    #[tokio::test]
    async fn unicode_and_dotted_bases_split_at_the_slash() {
        let paths = [
            "/资料",
            "/资料/报告.txt",
            "/资料.pdf",
            "/资料2",
            "/a.b",
            "/a.b/c",
            "/a.bc",
            "/a.b.pdf",
        ];
        assert_eq!(
            collect_matching(&paths, "/资料").await,
            vec!["/资料", "/资料/报告.txt"]
        );
        assert_eq!(
            collect_matching(&paths, "/a.b").await,
            vec!["/a.b", "/a.b/c"]
        );
    }

    #[tokio::test]
    async fn rename_moves_descendants_and_leaves_siblings_alone() {
        let db = Database::connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "CREATE TABLE t (p TEXT NOT NULL)",
        ))
        .await
        .expect("create table");
        for path in [
            "/资料",
            "/资料/报告.txt",
            "/资料.pdf",
            "/report",
            "/report.pdf",
            "/report/sub/x.txt",
        ] {
            db.execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                "INSERT INTO t (p) VALUES ($1)",
                [path.into()],
            ))
            .await
            .expect("insert path");
        }

        let predicate = scope_predicate("p", "/资料", "$2");
        let expression = rename_expression("p", "$1", "$2");
        db.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            format!("UPDATE t SET p = {expression} WHERE {predicate}"),
            ["/档案".into(), "/资料".into()],
        ))
        .await
        .expect("rewrite unicode prefix");

        let predicate = scope_predicate("p", "/report", "$2");
        let expression = rename_expression("p", "$1", "$2");
        db.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            format!("UPDATE t SET p = {expression} WHERE {predicate}"),
            ["/omega".into(), "/report".into()],
        ))
        .await
        .expect("rewrite ascii prefix");

        let rows = db
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "SELECT p FROM t ORDER BY p",
            ))
            .await
            .expect("query rows");
        let got: Vec<String> = rows
            .iter()
            .map(|row| row.try_get::<String>("", "p").expect("path column"))
            .collect();
        assert_eq!(
            got,
            vec![
                "/omega",
                "/omega/sub/x.txt",
                "/report.pdf",
                "/档案",
                "/档案/报告.txt",
                "/资料.pdf",
            ]
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
        );
    }

    #[test]
    fn base_paths_are_normalized_and_invalid_ones_rejected() {
        assert_eq!(normalize_path("/report/").unwrap(), "/report");
        assert_eq!(normalize_path("//report//").unwrap(), "/report");
        assert_eq!(normalize_path("report").unwrap(), "/report");
        assert_eq!(normalize_path("/").unwrap(), "/");
        assert!(normalize_path("").is_err());
        assert!(normalize_path("   ").is_err());
        assert!(normalize_path("/../escape").is_err());
        assert!(normalize_rename_paths("/", "/x").is_err());
        assert!(normalize_rename_paths("/x", "/").is_err());
        assert!(normalize_rename_paths("/x", "/x").is_err());
        assert!(normalize_rename_paths("", "/x").is_err());
        assert_eq!(
            normalize_rename_paths("/alpha/", "/omega").unwrap(),
            ("/alpha".to_string(), "/omega".to_string())
        );
    }
}
