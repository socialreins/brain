//! What `teams` accepts: the bodies and queries its handlers read.
use crate::http::handlers::teams::Sender;
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Deserialize, ToSchema)]
pub struct TeamName {
    /// 1 to 60 characters after trimming, no control characters.
    pub name: String,
    /// The team's slug from the start, with the rules of `PATCH /team/slug`. Absent, `null` or
    /// empty: none, and the team is at its code.
    pub slug: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct TeamChange {
    /// 1 to 60 characters after trimming, no control characters. Absent: unchanged.
    pub name: Option<String>,
    /// Whether posts may have a public page. Absent: unchanged.
    pub public_pages: Option<bool>,
    /// Whether public pages offer a newsletter sign-up. Absent: unchanged.
    pub newsletter: Option<bool>,
    /// Whether a member's scheduled posts need an owner's or admin's approval before they
    /// publish. Switching it off releases the posts still waiting. Absent: unchanged.
    pub require_approval: Option<bool>,
    /// Pauses (`true`) or resumes every automation of the team. Absent: unchanged.
    pub automations_paused: Option<bool>,
    /// Whether a like (or reaction) on a reply the team sent answers the comment it answers, as
    /// a reply written on the network does. An answer the comment already has stays. Absent:
    /// unchanged.
    pub likes_answer: Option<bool>,
    /// Whether the sidebar shows the number of waiting comments on its Comments entry. Absent:
    /// unchanged.
    pub nav_counts: Option<bool>,
    /// How often owners and admins are mailed the comments and mentions still waiting: `off`,
    /// `daily` or `weekly`. Anything else is `422 invalid_comment_digest`. Absent: unchanged.
    pub comment_digest: Option<String>,
    /// The team's UTM template, `on` and the defaults of `source`, `medium` and `campaign`
    /// (saved in lower case with dashes); `null` clears it. A value no tag can carry is `422
    /// invalid_utm` with the `field`. Absent: unchanged.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<crate::services::utm::Template>)]
    pub utm: Option<Option<crate::services::utm::Template>>,
    /// Whether new posts publish their links as short links with click counts (`short_links` of
    /// `POST /posts`). Posts already made keep the setting they were made with. Absent:
    /// unchanged.
    pub short_links: Option<bool>,
    /// Who the team's newsletters are from, with the postal address. `null` clears it. Absent:
    /// unchanged.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<Sender>)]
    pub newsletter_sender: Option<Option<Sender>>,
}

#[derive(Deserialize, ToSchema)]
pub struct SwitchTeam {
    pub team_id: Uuid,
}

#[derive(Deserialize, ToSchema)]
pub struct RoleChange {
    /// `owner`, `admin` or `member`. Only an owner grants or takes away `owner`.
    pub role: String,
}

#[derive(Deserialize, ToSchema)]
pub struct NewInvitation {
    pub email: String,
    /// `admin` or `member`.
    pub role: String,
    /// The Turnstile widget's token; required when `GET /auth/providers` gives a
    /// `turnstile_site_key`, else ignored.
    pub turnstile_token: Option<String>,
}

#[derive(Deserialize)]
pub struct NamedTeam {
    pub team: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct UtmPreviewInput {
    /// The text to show tagged, at most 20000 characters.
    pub text: String,
    /// The networks to show it for (up to 12).
    #[serde(default)]
    pub platforms: Vec<String>,
    /// A post's own template over the team's, as in `POST /posts`.
    pub utm: Option<crate::services::utm::Template>,
    /// A list of the team whose name is the campaign when no template names one.
    pub list_id: Option<Uuid>,
}

/// The team a destructive call is meant for, said in the body as well as by `X-Team`.
#[derive(Deserialize, ToSchema)]
pub struct TeamNamed {
    /// The code, slug (any case) or id of the team the call is meant for. Required.
    pub team: String,
}

/// A field that was sent, `null` included (an absent one stays `None` through `default`).
pub fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Deserialize::deserialize(d).map(Some)
}
