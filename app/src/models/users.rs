use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "users")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    /// Always lowercased.
    #[sea_orm(column_type = "Text", unique)]
    pub email: String,
    #[sea_orm(column_type = "Text")]
    pub name: String,
    #[sea_orm(column_type = "Text", nullable, unique)]
    pub username: Option<String>,
    pub current_team_id: Option<Uuid>,
    /// The Google account (`sub`) linked by Google sign-in.
    #[sea_orm(column_type = "Text", nullable, unique)]
    pub google_sub: Option<String>,
    /// When the person agreed to the Terms of Service and the Privacy Policy, and the version they
    /// agreed to (`auth::TERMS_VERSION`). Both null for an account made before the app asked.
    pub terms_accepted_at: Option<DateTimeWithTimeZone>,
    #[sea_orm(column_type = "Text", nullable)]
    pub terms_version: Option<String>,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
