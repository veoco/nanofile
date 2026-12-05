//! Row loading shared by the user shares page and the admin shares page.
//!
//! Both pages read the same tables and need the same batched repository and user
//! lookups; one loader and one row shape keep their error handling from drifting
//! apart. The queries and the row shape live in the sharing service, so the pages
//! render a service view model and this module only re-exports it and hands the
//! request's sharing facade the config and the scope.

use std::sync::Arc;

use crate::AppState;
use base::error::AppError;

pub use crate::service::sharing::page::{LinkScope, ShareLinkRow, SharePageLinks, UploadLinkRow};

/// Load both link kinds and their repository/creator labels in batched queries.
pub async fn load_links(
    state: &Arc<AppState>,
    scope: LinkScope,
) -> Result<SharePageLinks, AppError> {
    let config = state.config();
    state
        .sharing_page_service()
        .load_links(&config, scope)
        .await
}
