use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A team (workspace): what members, sets, accounts and posts belong to (`http::handlers::teams`).
#[model(table = "teams")]
pub struct Team {
    pub id: Uuid,
    pub name: String,
    /// The team's address in the web app (`/t/<code>/...`): 6 lowercase characters, permanent.
    pub code: String,
    /// An address the team chose, usable wherever the code is. Lowercase, unique, may change.
    pub slug: Option<String>,
    /// Posts of this team may have a public page (`post_pages`).
    #[default]
    pub public_pages: bool,
    /// Public pages offer a newsletter sign-up (`subscribers`).
    #[default]
    pub newsletter: bool,
    /// Who the team's newsletters are from; set together with the address or not at all.
    pub newsletter_sender_name: Option<String>,
    /// The sender's postal address, which the law wants in every newsletter.
    pub newsletter_sender_address: Option<String>,
    /// The sender's logo above every newsletter: a public `https` image link, optional.
    pub newsletter_sender_logo: Option<String>,
    /// A member's scheduled posts wait for an owner or admin to approve them (`posts.approval`).
    #[default]
    pub require_approval: bool,
    /// "Pause all automations": none of the team's automations send while it is on.
    #[default]
    pub automations_paused: bool,
    /// A like (or reaction) a person leaves on a reply we sent answers its comment
    /// (`inbox::liked_reply_answers`). Off by default.
    #[default]
    pub likes_answer: bool,
    /// The sidebar shows the number of waiting comments on its Comments entry. On by default;
    /// owners and admins switch it off (`PATCH /v1/team`).
    #[default]
    pub nav_counts: bool,
    /// How often owners and admins are mailed the comments and mentions still waiting:
    /// `off`, `daily` or `weekly` (the default). See `inbox_mail::digest`.
    #[default]
    pub comment_digest: String,
    /// The team's UTM template (`utm::Template`); null for none, which is off.
    pub utm: Option<serde_json::Value>,
    /// New posts of the team publish their links as short links with click counts
    /// (`short_links.rs`). Off by default; a post carries its own setting.
    #[default]
    pub short_links: bool,
    /// An admin took the team's public wall down (`/wall/<team>`): it answers `404` until an
    /// admin brings it back. The team cannot clear it.
    #[default]
    pub wall_hidden: bool,
    /// When the take-down started; `null` while the wall is up.
    pub wall_hidden_at: Option<Timestamp>,
    /// When an admin switched all of the team's short links off; `null` while they work.
    /// The team cannot clear it.
    pub short_links_off_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
