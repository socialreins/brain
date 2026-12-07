use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "inbox_replies")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub inbox_item_id: Uuid,
    /// `public` (a reply in the thread) or `dm`.
    #[sea_orm(column_type = "Text")]
    pub kind: String,
    #[sea_orm(column_type = "Text")]
    pub text: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub remote_id: Option<String>,
    pub sent_by: Option<Uuid>,
    pub automation_id: Option<Uuid>,
    pub created_at: DateTimeWithTimeZone,
    /// Written by the account on the network itself, outside SocialReins.
    pub elsewhere: bool,
    /// Where it came from, decided when it was sent (decision 0037): `manual`, `ai` (a
    /// suggestion sent unchanged), `ai_edited` or `automation`. `None` for a reply sent before
    /// this was kept, one written on the network, a broadcast, and a person's reply while the
    /// team's learning is off.
    #[sea_orm(column_type = "Text", nullable)]
    pub origin: Option<String>,
    /// For `ai` and `ai_edited`: the kept set of suggestions (`ai_reply_suggestion_sets`) and
    /// the position in it of the one this reply came from. Not a foreign key: a reply's row
    /// must never fail to be written over a set that went meanwhile.
    pub suggestion_set_id: Option<Uuid>,
    pub suggestion_index: Option<i16>,
    /// For `ai` (0.0) and `ai_edited`: how much of the suggestion changed, 0.0 to 1.0
    /// (`socialreins_core::edit::ratio`).
    #[sea_orm(column_type = "Float", nullable)]
    pub edit_ratio: Option<f32>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
