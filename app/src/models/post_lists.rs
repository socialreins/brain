use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "post_lists")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    /// The number web addresses use: one counter over every team, set by the column's identity, so an
    /// insert leaves it `NotSet`.
    pub number: i64,
    pub team_id: Uuid,
    /// `null` for a team-wide list.
    pub social_set_id: Option<Uuid>,
    #[sea_orm(column_type = "Text")]
    pub name: String,
    /// Unused: a list's playlists live in `list_playlists` (`crate::services::playlists`).
    #[sea_orm(column_type = "JsonBinary")]
    pub remote_ids: Json,
    /// The description of the list's playlists; may be empty.
    #[sea_orm(column_type = "Text")]
    pub description: String,
    /// `public`, `unlisted` or `private`: the privacy of the list's playlists.
    #[sea_orm(column_type = "Text")]
    pub privacy: String,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
    pub deleted_at: Option<DateTimeWithTimeZone>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
