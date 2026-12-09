use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "posts")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    /// The number web pages use (`/t/<team>/posts/48213`): one counter over every team, set by the
    /// column's identity, so an insert leaves it `NotSet`.
    pub number: i64,
    pub team_id: Uuid,
    pub social_set_id: Uuid,
    /// `bluesky` today; the CHECK also allows the platforms still to come.
    #[sea_orm(column_type = "Text")]
    pub platform: String,
    #[sea_orm(column_type = "Text")]
    pub body: String,
    /// A JSON list of public `https://` URLs.
    #[sea_orm(column_type = "JsonBinary")]
    pub media: Json,
    /// Alt texts parallel to `media`; null for none.
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub media_alt: Option<Json>,
    /// `draft`, `scheduled`, `queued`, `published`, `failed` or `deleted`.
    #[sea_orm(column_type = "Text")]
    pub status: String,
    pub scheduled_at: Option<DateTimeWithTimeZone>,
    pub published_at: Option<DateTimeWithTimeZone>,
    #[sea_orm(column_type = "Text", nullable)]
    pub error: Option<String>,
    /// The post holds a hit of its team's daily publish cap.
    pub quota_reserved: bool,
    pub created_by: Option<Uuid>,
    /// Shared by the posts of one `POST /v1/post-groups` call; `None` for a single post.
    pub group_id: Option<Uuid>,
    /// Follow-up parts of a thread, `[{body, media}]`, each a reply to the one before.
    #[sea_orm(column_type = "JsonBinary")]
    pub thread: Json,
    /// Text the account comments on the published post (Facebook, Instagram, LinkedIn, YouTube).
    #[sea_orm(column_type = "Text", nullable)]
    pub first_comment: Option<String>,
    /// Cover image URL for a post's one video (Instagram, Facebook, YouTube).
    #[sea_orm(column_type = "Text", nullable)]
    pub cover: Option<String>,
    /// TikTok settings (`connectors::tiktok::Options`); null for none.
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub tiktok: Option<Json>,
    /// YouTube settings (`connectors::youtube::Options`); null for none (private).
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub youtube: Option<Json>,
    /// Pinterest settings (`connectors::pinterest::Options`); null for none.
    pub pinterest: Option<Json>,
    /// Instagram settings (`connectors::meta::InstagramOptions`); null for none (a normal post).
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub instagram: Option<Json>,
    /// The post's own UTM template (`utm::Template`) over its team's; null for none.
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub utm: Option<Json>,
    /// Whether the post's links go out as short links (`short_links.rs`), settled when the post
    /// is saved; null (a post made before the setting, or by an older brain) is off.
    pub short_links: Option<bool>,
    /// The targets were created (one per account of the platform in the set); a retry never
    /// adds more.
    pub fanned_out: bool,
    /// `pending`, `approved` or `rejected`; null when no approval was asked. The publish tick
    /// reads it only while `teams.require_approval` is on.
    #[sea_orm(column_type = "Text", nullable)]
    pub approval: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub approval_note: Option<String>,
    /// Who approved or rejected it; null for an API token.
    pub approval_by: Option<Uuid>,
    pub approval_at: Option<DateTimeWithTimeZone>,
    /// The repeat rule (`repeat::Repeat`); null for none. Only a `scheduled` post has one.
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub repeat: Option<Json>,
    /// The social accounts it goes to, a JSON list of ids of its platform in its set; null for
    /// every one of them.
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub account_ids: Option<Json>,
    /// A live process holds one of its team's publishing places until this time (decision 0009):
    /// set on claim, renewed every 30 s, null once nothing runs the post.
    pub lease_until: Option<DateTimeWithTimeZone>,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
