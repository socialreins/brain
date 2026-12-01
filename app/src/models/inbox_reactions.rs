use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "inbox_reactions")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub team_id: Uuid,
    pub inbox_item_id: Uuid,
    #[sea_orm(column_type = "Text")]
    pub platform: String,
    /// The platform's id of the person who reacted, one row each per message.
    #[sea_orm(column_type = "Text")]
    pub author_id: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub author_name: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub author_handle: Option<String>,
    /// Meta's word for the reaction (`love`, `like`); empty when it sent none.
    #[sea_orm(column_type = "Text")]
    pub reaction: String,
    /// The character Meta sent, when it sent one.
    #[sea_orm(column_type = "Text")]
    pub emoji: String,
    pub reacted_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
