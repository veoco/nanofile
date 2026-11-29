//! Named starting points offered by the management UI.

use super::Capability;

/// A named starting point offered by the management UI.
pub struct Preset {
    pub id: &'static str,
    pub capabilities: &'static [Capability],
}

/// Presets are convenience only: they expand to ordinary capability sets and the
/// user can edit any of them before saving.
///
/// A preset stays within its own surface. `webdav_*` is the sharpest case: the
/// `/dav/...` guard consults only `webdav.*` plus the library binding, so adding
/// `file.*` or `library.read` would hand a WebDAV key the REST API of the bound
/// libraries, including `file.delete`.
pub const PRESETS: &[Preset] = &[
    Preset {
        id: "sync_client_rw",
        capabilities: &[
            Capability::LibraryRead,
            Capability::FileRead,
            Capability::FileWrite,
            Capability::FileDelete,
            Capability::TrashRead,
            Capability::TrashWrite,
            Capability::HistoryRead,
            Capability::MetadataRead,
            Capability::TagRead,
            Capability::StarRead,
            Capability::StarWrite,
            Capability::ActivityRead,
            Capability::SearchRead,
            Capability::SyncRead,
            Capability::SyncWrite,
            Capability::SyncToken,
            Capability::NotificationRead,
        ],
    },
    Preset {
        id: "sync_client_ro",
        capabilities: &[
            Capability::LibraryRead,
            Capability::FileRead,
            Capability::TrashRead,
            Capability::HistoryRead,
            Capability::MetadataRead,
            Capability::TagRead,
            Capability::StarRead,
            Capability::ActivityRead,
            Capability::SearchRead,
            Capability::SyncRead,
            Capability::NotificationRead,
        ],
    },
    Preset {
        id: "webdav_rw",
        capabilities: &[Capability::WebdavRead, Capability::WebdavWrite],
    },
    Preset {
        id: "webdav_ro",
        capabilities: &[Capability::WebdavRead],
    },
    Preset {
        id: "ci_upload",
        capabilities: &[
            Capability::LibraryRead,
            Capability::FileRead,
            Capability::FileWrite,
            Capability::UploadLinkRead,
            Capability::UploadLinkWrite,
        ],
    },
    Preset {
        id: "readonly_all",
        capabilities: &[
            Capability::AccountRead,
            Capability::DeviceRead,
            Capability::LibraryRead,
            Capability::FileRead,
            Capability::TrashRead,
            Capability::HistoryRead,
            Capability::ShareLinkRead,
            Capability::UploadLinkRead,
            Capability::MetadataRead,
            Capability::TagRead,
            Capability::StarRead,
            Capability::ActivityRead,
            Capability::SearchRead,
            Capability::SyncRead,
            Capability::NotificationRead,
            Capability::WebdavRead,
        ],
    },
    Preset {
        id: "full",
        capabilities: &[
            Capability::AccountRead,
            Capability::AccountWrite,
            Capability::DeviceRead,
            Capability::DeviceWrite,
            Capability::LibraryRead,
            Capability::LibraryCreate,
            Capability::LibraryUpdate,
            Capability::LibraryDelete,
            Capability::LibraryPassword,
            Capability::FileRead,
            Capability::FileWrite,
            Capability::FileDelete,
            Capability::TrashRead,
            Capability::TrashWrite,
            Capability::HistoryRead,
            Capability::ShareLinkRead,
            Capability::ShareLinkWrite,
            Capability::UploadLinkRead,
            Capability::UploadLinkWrite,
            Capability::MetadataRead,
            Capability::MetadataWrite,
            Capability::TagRead,
            Capability::TagWrite,
            Capability::StarRead,
            Capability::StarWrite,
            Capability::ActivityRead,
            Capability::SearchRead,
            Capability::SearchReindex,
            Capability::SearchWrite,
            Capability::SyncRead,
            Capability::SyncWrite,
            Capability::SyncToken,
            Capability::NotificationRead,
            Capability::WebdavRead,
            Capability::WebdavWrite,
        ],
    },
];
