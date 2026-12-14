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
