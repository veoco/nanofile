//! Parsing shared by the JSON search endpoint and the Web UI page.
//!
//! One definition of "what the type/category/time/size filters mean" keeps the
//! two surfaces from drifting: the API takes explicit epoch/byte bounds, the page
//! takes named presets and translates them here.

use base::error::AppError;

/// `obj_type` filter; empty means files and folders.
pub fn parse_obj_type(
    raw: Option<&str>,
) -> Result<Option<crate::indexer::FilterObjType>, AppError> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    match raw.to_ascii_lowercase().as_str() {
        "file" => Ok(Some(crate::indexer::FilterObjType::File)),
        "dir" | "folder" => Ok(Some(crate::indexer::FilterObjType::Dir)),
        _ => Err(AppError::BadRequest("obj_type invalid.".into())),
    }
}

pub fn parse_optional_i64(raw: Option<&str>, name: &str) -> Result<Option<i64>, AppError> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        None => Ok(None),
        Some(value) => value
            .parse()
            .map(Some)
            .map_err(|_| AppError::BadRequest(format!("{name} invalid."))),
    }
}

pub fn parse_optional_u64(raw: Option<&str>, name: &str) -> Result<Option<u64>, AppError> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        None => Ok(None),
        Some(value) => value
            .parse()
            .map(Some)
            .map_err(|_| AppError::BadRequest(format!("{name} invalid."))),
    }
}

/// Extension groups shared by the filter presets and the search facets, so
/// "what counts as a text file" has one answer.
pub const TEXT_SUFFIXES: &[&str] = &[
    "txt", "md", "markdown", "log", "csv", "tsv", "json", "xml", "html", "htm", "yaml", "yml",
    "toml", "ini", "conf", "sh", "py", "rs", "js", "ts", "css", "c", "h", "cpp", "java", "go",
    "rb", "php", "sql",
];
pub const IMAGE_SUFFIXES: &[&str] = &[
    "bmp", "gif", "ico", "jpg", "jpeg", "png", "webp", "tiff", "tif", "heic", "heif", "avif",
];
pub const VIDEO_SUFFIXES: &[&str] = &["mp4", "mov", "avi", "mkv", "webm", "wmv", "flv", "3gp"];
pub const AUDIO_SUFFIXES: &[&str] = &["mp3", "flac", "wav", "ogg", "m4a", "aac", "wma", "opus"];
pub const DOCUMENT_SUFFIXES: &[&str] = &[
    "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf",
];
pub const PDF_SUFFIXES: &[&str] = &["pdf"];

/// Classify a file name for the file-type facets.
/// Directories are handled by the caller, which already knows `is_dir`.
pub fn file_kind(name: &str) -> &'static str {
    let suffix = name
        .rsplit_once('.')
        .map(|(_, suffix)| suffix.to_ascii_lowercase())
        .unwrap_or_default();
    if IMAGE_SUFFIXES.contains(&suffix.as_str()) {
        "image"
    } else if VIDEO_SUFFIXES.contains(&suffix.as_str()) {
        "video"
    } else if AUDIO_SUFFIXES.contains(&suffix.as_str()) {
        "audio"
    } else if PDF_SUFFIXES.contains(&suffix.as_str()) {
        "pdf"
    } else if DOCUMENT_SUFFIXES.contains(&suffix.as_str()) {
        "document"
    } else if TEXT_SUFFIXES.contains(&suffix.as_str()) {
        "text"
    } else {
        "other"
    }
}

/// Resolve the seahub file-type/extension filters into a lower-case suffix list.
///
/// `None` means no filter; `Some(empty)` means the caller asked for a custom list
/// that contains no usable extension, which must match no file.
pub fn parse_suffixes(
    search_ftypes: Option<&str>,
    ftype: Option<&str>,
    input_fexts: Option<&str>,
) -> Result<Option<Vec<String>>, AppError> {
    let mut custom = parse_extensions(input_fexts.unwrap_or_default());
    custom.extend(parse_extensions(ftype.unwrap_or_default()));
    if !custom.is_empty() {
        custom.sort();
        custom.dedup();
        return Ok(Some(custom));
    }
    let category = search_ftypes
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let suffixes = match category.as_str() {
        "" | "all" => None,
        "custom" => Some(Vec::new()),
        "text" => Some(
            TEXT_SUFFIXES
                .iter()
                .map(|suffix| suffix.to_string())
                .collect(),
        ),
        "image" => Some(
            IMAGE_SUFFIXES
                .iter()
                .map(|suffix| suffix.to_string())
                .collect(),
        ),
        "video" => Some(
            VIDEO_SUFFIXES
                .iter()
                .map(|suffix| suffix.to_string())
                .collect(),
        ),
        "audio" => Some(
            AUDIO_SUFFIXES
                .iter()
                .map(|suffix| suffix.to_string())
                .collect(),
        ),
        "document" => Some(
            DOCUMENT_SUFFIXES
                .iter()
                .map(|suffix| suffix.to_string())
                .collect(),
        ),
        "pdf" => Some(
            PDF_SUFFIXES
                .iter()
                .map(|suffix| suffix.to_string())
                .collect(),
        ),
        _ => return Err(AppError::BadRequest("search_ftypes invalid.".into())),
    };
    Ok(suffixes)
}

pub fn parse_extensions(raw: &str) -> Vec<String> {
    raw.split([',', ' '])
        .filter_map(|part| {
            let part = part.trim().trim_start_matches('.').to_ascii_lowercase();
            (!part.is_empty()).then_some(part)
        })
        .collect()
}

/// Result ordering: relevance (default) or newest first.
pub fn parse_sort(raw: Option<&str>) -> Result<crate::service::fs::search::SearchSort, AppError> {
    let raw = raw.unwrap_or_default().trim().to_ascii_lowercase();
    match raw.as_str() {
        "" | "relevance" => Ok(crate::service::fs::search::SearchSort::Relevance),
        "modified" => Ok(crate::service::fs::search::SearchSort::Modified),
        _ => Err(AppError::BadRequest("sort invalid.".into())),
    }
}

/// Translate a named time preset into a lower bound (Unix seconds).
pub fn time_range_to_from(raw: Option<&str>, now: i64) -> Result<Option<i64>, AppError> {
    let raw = raw.unwrap_or_default().trim().to_ascii_lowercase();
    let seconds = match raw.as_str() {
        "" | "any" => return Ok(None),
        "day" => 24 * 60 * 60,
        "week" => 7 * 24 * 60 * 60,
        "month" => 30 * 24 * 60 * 60,
        "year" => 365 * 24 * 60 * 60,
        _ => return Err(AppError::BadRequest("time_range invalid.".into())),
    };
    Ok(Some(now.saturating_sub(seconds)))
}

/// Translate a named size preset into inclusive byte bounds.
pub fn size_range_to_bounds(raw: Option<&str>) -> Result<(Option<u64>, Option<u64>), AppError> {
    let raw = raw.unwrap_or_default().trim().to_ascii_lowercase();
    let (from, to) = match raw.as_str() {
        "" | "any" => (None, None),
        "small" => (None, Some(1024 * 1024)),
        "medium" => (Some(1024 * 1024), Some(10 * 1024 * 1024)),
        "large" => (Some(10 * 1024 * 1024), None),
        _ => return Err(AppError::BadRequest("size_range invalid.".into())),
    };
    Ok((from, to))
}
