use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "user_2fa")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub user_id: i32,
    #[sea_orm(not_null)]
    pub totp_secret: String,
    #[sea_orm(not_null, default_value = false)]
    pub enabled: bool,
    /// Highest TOTP time step already accepted. Verification allows ±1 step (~90 s of
    /// skew), so without this an observed code stays usable; rejecting
    /// `step <= last_used_step` makes each code single-use while keeping the tolerance.
    pub last_used_step: Option<i64>,
    /// When an unverified setup started; an abandoned setup expires and its seed
    /// is deleted rather than left readable on the account.
    pub pending_since: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::user::Entity",
        from = "Column::UserId",
        to = "super::user::Column::Id"
    )]
    User,
}

impl Related<super::user::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::User.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
