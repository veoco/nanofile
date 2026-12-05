//! The message an admin page shows for a failed action.
//!
//! Client-facing errors (`BadRequest`, `Conflict`) are shown verbatim; anything
//! else keeps its detail in the log and shows a translated generic message.

use crate::i18n::I18n;
use base::error::AppError;

pub fn action_error(t: &I18n, error: &AppError) -> String {
    match error {
        AppError::BadRequest(message) | AppError::Conflict(message) => message.clone(),
        _ => t.tr("admin.action_failed").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_facing_error_is_shown_verbatim() {
        let t = I18n::get(Some("en"));
        assert_eq!(
            action_error(t, &AppError::BadRequest("user already exists".into())),
            "user already exists"
        );
    }

    #[test]
    fn a_conflict_is_also_shown_verbatim() {
        let t = I18n::get(Some("en"));
        assert_eq!(
            action_error(t, &AppError::Conflict("user already exists".into())),
            "user already exists"
        );
    }

    #[test]
    fn an_internal_failure_shows_the_generic_message() {
        let t = I18n::get(Some("en"));
        let message = action_error(t, &AppError::Internal("connection reset by peer".into()));
        assert_eq!(message, "The action could not be completed.");
        // The detail belongs in the log, not on the page.
        assert!(!message.contains("connection reset"));
    }

    #[test]
    fn the_generic_message_follows_the_reader_language() {
        assert_eq!(
            action_error(I18n::get(Some("zh")), &AppError::Internal("boom".into())),
            "操作未能完成。"
        );
    }
}
