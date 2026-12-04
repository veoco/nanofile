//! Askama template filters. The module path `filters::` is what the Askama
//! derive resolves custom filters to, so these must live at crate root.

use std::fmt::Display;

/// Askama filter — render a user-chosen name with bidi controls made visible.
///
/// A stored name keeps its characters (sync and API compatibility); only the HTML
/// text it is rendered into is neutralised, so `invoice\u{202E}fdp.exe` shows as
/// `invoice\u{202E}fdp.exe` instead of `invoiceexe.pdf`.
#[askama::filter_fn]
pub fn display_name(value: &dyn Display, _: &dyn askama::Values) -> askama::Result<String> {
    Ok(base::sanitize::display_name(&value.to_string()))
}

/// Askama filter — percent-encode a repository path for an `href`, keeping the
/// `/` separators. Stored names may contain `#` or `%`, which would otherwise
/// make the link point at a different (or truncated) path.
#[askama::filter_fn]
pub fn repo_path(value: &dyn Display, _: &dyn askama::Values) -> askama::Result<String> {
    let encoded = crate::service::urls::encode_repo_path(&value.to_string());
    Ok(format!("/{encoded}"))
}

#[cfg(test)]
mod tests {
    /// The template filter neutralises bidi controls but keeps ordinary names.
    #[test]
    fn display_name_filter_shows_bidi_controls() {
        assert_eq!(
            base::sanitize::display_name("invoice\u{202E}fdp.exe"),
            "invoice\\u{202E}fdp.exe"
        );
        assert_eq!(base::sanitize::display_name("normal.txt"), "normal.txt");
    }
}
