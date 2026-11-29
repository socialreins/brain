use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "tasks")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub team_id: Uuid,
    /// 1 to 200 characters, trimmed.
    #[sea_orm(column_type = "Text")]
    pub title: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub notes: Option<String>,
    /// `open` or `done`.
    #[sea_orm(column_type = "Text")]
    pub status: String,
    /// A member of the team; `None` once they leave the team or their account is deleted.
    pub assignee_id: Option<Uuid>,
    pub due_at: Option<DateTimeWithTimeZone>,
    /// The comment or message it came from; `None` once that item is gone.
    pub inbox_item_id: Option<Uuid>,
    /// The post it came from; `None` once that post is gone.
    pub post_id: Option<Uuid>,
    /// The member who made it; `None` for an API token or a removed user.
    pub created_by: Option<Uuid>,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
    /// When it was completed; cleared when it is opened again.
    pub completed_at: Option<DateTimeWithTimeZone>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
