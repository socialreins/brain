use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "testimonials")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub team_id: Uuid,
    /// The comment or mention it was copied from; `None` once the item is purged or removed.
    pub inbox_item_id: Option<Uuid>,
    /// The person behind the words, when they are a contact of the team.
    pub contact_id: Option<Uuid>,
    /// The words, kept as its own copy so a purged item never empties it.
    #[sea_orm(column_type = "Text")]
    pub text: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub author_name: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub author_handle: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub platform: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub source_url: Option<String>,
    /// `not_asked`, `granted` or `declined`: whether the person agreed to it being published again.
    #[sea_orm(column_type = "Text")]
    pub permission: String,
    /// On the team's public wall (`/wall/<team>`). Only ever true while `permission` is `granted`.
    pub published: bool,
    /// When it went on the wall; kept while it stays on.
    pub published_at: Option<DateTimeWithTimeZone>,
    #[sea_orm(column_type = "Text", nullable)]
    pub note: Option<String>,
    /// The member who added it; `None` for an API token or a removed user.
    pub created_by: Option<Uuid>,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
