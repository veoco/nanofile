use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "thumbnails")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    #[sea_orm(not_null, length = 36)]
    pub repo_id: String,
    #[sea_orm(not_null)]
    pub path: String,
    /// The requested size; every row is inserted with an explicit value.
    #[sea_orm(not_null)]
    pub size: i32,
    /// Container the cached bytes are encoded in: `jpeg` or `png`.
    #[sea_orm(not_null, default_value = "png")]
    pub format: String,
    /// Content identity (`fs_id`) of the file the thumbnail was generated from.
    /// A cache hit requires this to match the current file, so a replacement
    /// with the same path and an equal/older mtime cannot serve the old image.
    #[sea_orm(not_null, default_value = "")]
    pub fs_id: String,
    #[sea_orm(not_null)]
    pub file_modified_at: i64,
    #[sea_orm(not_null)]
    pub created_at: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
