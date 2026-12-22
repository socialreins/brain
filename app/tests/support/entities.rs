//! SeaORM entities of tables the application reads and writes through Laravel models, kept for the
//! tests that set up or look at a row directly (the application no longer has them).
#![allow(dead_code)]

pub mod teams {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "teams")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: Uuid,
        #[sea_orm(column_type = "Text")]
        pub name: String,
        /// The team's address in the web app (`/t/<code>/...`): 6 lowercase characters, permanent.
        #[sea_orm(column_type = "Text", unique)]
        pub code: String,
        /// An address the team chose, usable wherever the code is. Lowercase, unique, may change.
        #[sea_orm(column_type = "Text", nullable)]
        pub slug: Option<String>,
        /// Posts of this team may have a public page (`post_pages`).
        pub public_pages: bool,
        /// Public pages offer a newsletter sign-up (`subscribers`).
        pub newsletter: bool,
        /// Who the team's newsletters are from; set together with the address or not at all.
        #[sea_orm(column_type = "Text", nullable)]
        pub newsletter_sender_name: Option<String>,
        /// The sender's postal address, which the law wants in every newsletter.
        #[sea_orm(column_type = "Text", nullable)]
        pub newsletter_sender_address: Option<String>,
        /// The sender's logo above every newsletter: a public `https` image link, optional.
        #[sea_orm(column_type = "Text", nullable)]
        pub newsletter_sender_logo: Option<String>,
        /// A member's scheduled posts wait for an owner or admin to approve them (`posts.approval`).
        pub require_approval: bool,
        /// "Pause all automations": none of the team's automations send while it is on.
        pub automations_paused: bool,
        /// A like (or reaction) a person leaves on a reply we sent answers its comment
        /// (`inbox::liked_reply_answers`). Off by default.
        pub likes_answer: bool,
        /// The sidebar shows the number of waiting comments on its Comments entry. On by default;
        /// owners and admins switch it off (`PATCH /v1/team`).
        pub nav_counts: bool,
        /// How often owners and admins are mailed the comments and mentions still waiting:
        /// `off`, `daily` or `weekly` (the default). See `inbox_mail::digest`.
        pub comment_digest: String,
        /// The team's UTM template (`utm::Template`); null for none, which is off.
        #[sea_orm(column_type = "JsonBinary", nullable)]
        pub utm: Option<Json>,
        /// New posts of the team publish their links as short links with click counts
        /// (`short_links.rs`). Off by default; a post carries its own setting.
        pub short_links: bool,
        /// An admin took the team's public wall down (`/wall/<team>`): it answers `404` until an
        /// admin brings it back. The team cannot clear it.
        pub wall_hidden: bool,
        /// When the take-down started; `null` while the wall is up.
        pub wall_hidden_at: Option<DateTimeWithTimeZone>,
        /// When an admin switched all of the team's short links off; `null` while they work.
        pub short_links_off_at: Option<DateTimeWithTimeZone>,
        pub created_at: DateTimeWithTimeZone,
        pub updated_at: DateTimeWithTimeZone,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod team_user {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "team_user")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub team_id: Uuid,
        #[sea_orm(primary_key, auto_increment = false)]
        pub user_id: Uuid,
        /// `owner`, `admin` or `member` (see `socialreins_core::team::Role`).
        #[sea_orm(column_type = "Text")]
        pub role: String,
        pub created_at: DateTimeWithTimeZone,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod team_invitations {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "team_invitations")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: Uuid,
        pub team_id: Uuid,
        /// Always lowercased; only the user with this email can accept.
        #[sea_orm(column_type = "Text")]
        pub email: String,
        /// `admin` or `member`.
        #[sea_orm(column_type = "Text")]
        pub role: String,
        /// SHA-256 hex of the token in the emailed link.
        #[sea_orm(column_type = "Text", unique)]
        pub token_hash: String,
        pub invited_by: Option<Uuid>,
        pub expires_at: DateTimeWithTimeZone,
        pub created_at: DateTimeWithTimeZone,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod social_sets {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "social_sets")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: Uuid,
        pub team_id: Uuid,
        #[sea_orm(column_type = "Text")]
        pub name: String,
        /// The team's one pinned default set, which holds every connected account.
        pub is_default: bool,
        pub created_at: DateTimeWithTimeZone,
        pub updated_at: DateTimeWithTimeZone,
        pub deleted_at: Option<DateTimeWithTimeZone>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod inbox_items {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "inbox_items")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: Uuid,
        /// The number web addresses use: one counter over every team, set by the column's identity, so an
        /// insert leaves it `NotSet`.
        pub number: i64,
        pub team_id: Uuid,
        pub social_account_id: Uuid,
        #[sea_orm(column_type = "Text")]
        pub platform: String,
        /// `comment`, `mention`, `dm` or `follow` (a Bluesky follow, stored `done`).
        #[sea_orm(column_type = "Text")]
        pub kind: String,
        /// The platform's id: a Bluesky post `at://` URI, or a chat message id.
        #[sea_orm(column_type = "Text")]
        pub remote_id: String,
        #[sea_orm(column_type = "Text", nullable)]
        pub remote_cid: Option<String>,
        /// The post this one answers.
        #[sea_orm(column_type = "Text", nullable)]
        pub parent_remote_id: Option<String>,
        /// The thread's first post (the item itself when it starts one), for a reply's `root`.
        #[sea_orm(column_type = "Text", nullable)]
        pub root_remote_id: Option<String>,
        #[sea_orm(column_type = "Text", nullable)]
        pub root_remote_cid: Option<String>,
        /// The DM conversation.
        #[sea_orm(column_type = "Text", nullable)]
        pub convo_id: Option<String>,
        /// Our post the thread hangs off, when it was published through SocialReins.
        pub post_id: Option<Uuid>,
        #[sea_orm(column_type = "Text")]
        pub author_id: String,
        #[sea_orm(column_type = "Text", nullable)]
        pub author_handle: Option<String>,
        #[sea_orm(column_type = "Text", nullable)]
        pub author_name: Option<String>,
        #[sea_orm(column_type = "Text", nullable)]
        pub author_avatar: Option<String>,
        #[sea_orm(column_type = "Text")]
        pub text: String,
        pub received_at: DateTimeWithTimeZone,
        /// `open` or `done`.
        #[sea_orm(column_type = "Text")]
        pub state: String,
        pub replied_at: Option<DateTimeWithTimeZone>,
        /// Where the item lives, when the platform gave a link (Meta); Bluesky's is built from
        /// `remote_id`.
        #[sea_orm(column_type = "Text", nullable)]
        pub permalink: Option<String>,
        /// A `dm` that replies to one of the account's stories (Instagram).
        pub story_reply: bool,
        #[sea_orm(column_type = "Text", nullable)]
        pub story_id: Option<String>,
        #[sea_orm(column_type = "Text", nullable)]
        pub story_url: Option<String>,
        /// A `dm` that is a click on a quick reply button (Meta): the button's payload.
        #[sea_orm(column_type = "Text", nullable)]
        pub button_payload: Option<String>,
        /// The author's contact (`contacts`), set when the item is stored.
        pub contact_id: Option<Uuid>,
        /// The member the item is assigned to.
        pub assigned_to: Option<Uuid>,
        /// When automations last ran over the item to the end; `None` until then (the sweep retries).
        pub automated_at: Option<DateTimeWithTimeZone>,
        /// What the item carries besides text: `inbox::Attachment`s, https links only.
        #[sea_orm(column_type = "JsonBinary")]
        pub attachments: Json,
        /// What was done to a Meta comment from the inbox: `hidden`, `liked`, `deleted`.
        #[sea_orm(column_type = "JsonBinary")]
        pub moderation: Json,
        /// An AI reply held for a member to review (`ai_draft_reply`); cleared when a reply goes out.
        #[sea_orm(column_type = "Text", nullable)]
        pub ai_draft: Option<String>,
        /// A Meta DM: when the person last read the conversation, from their `read` event; it only
        /// moves forward. `None` when Meta never said, so a page without the subscription shows
        /// nothing.
        pub read_by_them_at: Option<DateTimeWithTimeZone>,
        pub created_at: DateTimeWithTimeZone,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod social_accounts {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "social_accounts")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: Uuid,
        pub team_id: Uuid,
        /// `bluesky`, later `facebook`, `instagram`, `threads`, `linkedin`, `x`, ...
        #[sea_orm(column_type = "Text")]
        pub provider: String,
        /// The platform's id for the account, e.g. a Bluesky DID.
        #[sea_orm(column_type = "Text")]
        pub external_id: String,
        #[sea_orm(column_type = "Text", nullable)]
        pub handle: Option<String>,
        #[sea_orm(column_type = "Text", nullable)]
        pub display_name: Option<String>,
        #[sea_orm(column_type = "Text", nullable)]
        pub avatar_url: Option<String>,
        /// Sealed by `socialreins_core::crypto::Cipher`. Never log it or send it to a client.
        pub access_token: Vec<u8>,
        pub token_expires_at: Option<DateTimeWithTimeZone>,
        #[sea_orm(column_type = "JsonBinary")]
        pub meta: Json,
        /// The app password may read and send DMs (Bluesky: "Allow access to your direct messages").
        pub dm_access: bool,
        /// The composer ticks the account for a new post (`PUT /connections/{id}/default`).
        pub post_by_default: bool,
        /// Ingest cursors: the newest notification and DM already read.
        pub notifications_seen_at: Option<DateTimeWithTimeZone>,
        pub messages_seen_at: Option<DateTimeWithTimeZone>,
        /// The platform refused the stored password at ingest; ingest pauses for an hour.
        pub inbox_error_at: Option<DateTimeWithTimeZone>,
        pub created_by: Option<Uuid>,
        pub created_at: DateTimeWithTimeZone,
        pub updated_at: DateTimeWithTimeZone,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// The stored account `id`, as the model the application passes around.
pub async fn account(
    db: &app::database::DatabaseConnection,
    id: uuid::Uuid,
) -> app::models::SocialAccount {
    use app::database::ConnectionTrait;
    let row = db
        .query_one_raw(app::database::Statement::from_sql_and_values(
            app::database::DbBackend::Postgres,
            "SELECT * FROM social_accounts WHERE id = $1",
            [id.into()],
        ))
        .await
        .unwrap()
        .unwrap();
    app::models::SocialAccount::from_result(&row).unwrap()
}

/// The team's first account of `provider`, as the model the application passes around.
pub async fn account_of(
    db: &app::database::DatabaseConnection,
    team: uuid::Uuid,
    provider: &str,
) -> app::models::SocialAccount {
    use app::database::ConnectionTrait;
    let row = db
        .query_one_raw(app::database::Statement::from_sql_and_values(
            app::database::DbBackend::Postgres,
            "SELECT * FROM social_accounts WHERE team_id = $1 AND provider = $2 \
             ORDER BY created_at, id LIMIT 1",
            [team.into(), provider.to_owned().into()],
        ))
        .await
        .unwrap()
        .unwrap();
    app::models::SocialAccount::from_result(&row).unwrap()
}

/// The team's account of `provider` with the platform's id `external`, as the application's model.
pub async fn account_ext(
    db: &app::database::DatabaseConnection,
    team: uuid::Uuid,
    (provider, external): (&str, &str),
) -> app::models::SocialAccount {
    use app::database::ConnectionTrait;
    let row = db
        .query_one_raw(app::database::Statement::from_sql_and_values(
            app::database::DbBackend::Postgres,
            "SELECT * FROM social_accounts WHERE team_id = $1 AND provider = $2 \
             AND external_id = $3",
            [
                team.into(),
                provider.to_owned().into(),
                external.to_owned().into(),
            ],
        ))
        .await
        .unwrap()
        .unwrap();
    app::models::SocialAccount::from_result(&row).unwrap()
}

pub mod posts {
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
        /// A live process holds one of its team's publishing places until this time:
        /// set on claim, renewed every 30 s, null once nothing runs the post.
        pub lease_until: Option<DateTimeWithTimeZone>,
        pub created_at: DateTimeWithTimeZone,
        pub updated_at: DateTimeWithTimeZone,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod post_targets {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "post_targets")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: Uuid,
        pub post_id: Uuid,
        /// `null` once the account was disconnected.
        pub social_account_id: Option<Uuid>,
        /// `pending`, `publishing`, `published`, `failed` or `deleted`.
        #[sea_orm(column_type = "Text")]
        pub status: String,
        /// The platform's id for the published post, e.g. a Bluesky `at://` URI.
        #[sea_orm(column_type = "Text", nullable)]
        pub remote_id: Option<String>,
        #[sea_orm(column_type = "Text", nullable)]
        pub remote_url: Option<String>,
        #[sea_orm(column_type = "Text", nullable)]
        pub error: Option<String>,
        pub published_at: Option<DateTimeWithTimeZone>,
        /// Bluesky's content hash of the root post, which a reply names with its URI.
        #[sea_orm(column_type = "Text", nullable)]
        pub remote_cid: Option<String>,
        /// The thread parts published so far, in order: `[{remote_id, cid, remote_url,
        /// published_at}]`.
        #[sea_orm(column_type = "JsonBinary")]
        pub parts: Json,
        /// The first comment: `None` not tried, `posting`, `posted` or `failed`.
        #[sea_orm(column_type = "Text", nullable)]
        pub comment_status: Option<String>,
        #[sea_orm(column_type = "Text", nullable)]
        pub comment_id: Option<String>,
        #[sea_orm(column_type = "Text", nullable)]
        pub comment_error: Option<String>,
        /// Why the cover image could not be set on the published video (a warning).
        #[sea_orm(column_type = "Text", nullable)]
        pub cover_error: Option<String>,
        /// Why a network did not get the images' alt text (a warning; the post went out without it).
        #[sea_orm(column_type = "Text", nullable)]
        pub alt_error: Option<String>,
        /// The network kept the published post more private than the post asked, and how.
        #[sea_orm(column_type = "Text", nullable)]
        pub visibility_note: Option<String>,
        /// A target waiting for its one automatic retry is not claimed before this.
        pub retry_at: Option<DateTimeWithTimeZone>,
        /// The target was sent again once automatically, after an error that sent nothing.
        pub retried: bool,
        pub created_at: DateTimeWithTimeZone,
        pub updated_at: DateTimeWithTimeZone,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod social_account_social_set {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "social_account_social_set")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub social_account_id: Uuid,
        #[sea_orm(primary_key, auto_increment = false)]
        pub social_set_id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// A connection for the fixtures that read and write rows through the test-only entities above
/// (SeaORM is a dev-dependency for these alone). The application's own connection is the one
/// each test hands to the code it tests.
pub async fn fx() -> sea_orm::DatabaseConnection {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must point at a test Postgres");
    sea_orm::Database::connect(url)
        .await
        .expect("fixtures pool")
}

/// A connection for creating and dropping databases, which runs on the application's own layer.
pub async fn admin(url: impl AsRef<str>) -> app::database::DatabaseConnection {
    app::database::connect(app::database::Settings {
        url: url.as_ref(),
        max_connections: 2,
        statement_timeout: 0,
        idle_in_transaction_timeout: 0,
    })
    .await
    .expect("admin connection")
}
