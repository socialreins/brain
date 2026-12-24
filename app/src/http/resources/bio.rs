//! What `bio` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct BioLink {
    pub id: Uuid,
    pub label: String,
    /// A public `https` link.
    pub url: String,
    /// A picture for the button (a public `https` link), or `null`.
    pub image_url: Option<String>,
    /// A button that is off stays in the editor and is not on the public page.
    pub enabled: bool,
    /// Visits through the page's redirect, all time. A count only: nothing about who.
    pub clicks: i64,
}

crate::database::from_query_result!(BioLink: id, label, url, image_url, enabled, clicks);

#[derive(Serialize, ToSchema)]
pub struct BioPage {
    pub social_set_id: Uuid,
    /// The page's address, `/l/<handle>`.
    pub handle: String,
    /// The brand name shown on top.
    pub title: String,
    pub bio: String,
    pub avatar_url: Option<String>,
    /// Off until the team turns it on: the public page is `404` while it is off.
    pub enabled: bool,
    /// Whether an admin of the server took the page down: it is `404` whatever `enabled` says.
    pub taken_down: bool,
    /// Whether the public page lists the set's latest published posts under the buttons.
    pub latest_posts: bool,
    /// In the order they show.
    pub links: Vec<BioLink>,
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct PublicLink {
    pub id: Uuid,
    pub label: String,
    /// Where the button goes. The page links to the redirect (`/public/bio/{handle}/go/{id}`)
    /// so the visit is counted, and shows this only as the destination's name.
    pub url: String,
    pub image_url: Option<String>,
}

crate::database::from_query_result!(PublicLink: id, label, url, image_url);

/// A published post on the public page.
#[derive(Serialize, ToSchema)]
pub struct PublicPost {
    /// The network it is on, such as `bluesky`.
    pub platform: String,
    /// The post on its network.
    pub url: String,
    /// The first line of its text, cut to 140 characters; empty for a post without text.
    pub text: String,
    /// Its first picture, or `null` (show it through `/v1/public/image`).
    pub image_url: Option<String>,
    pub published_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct PublicBio {
    pub handle: String,
    pub title: String,
    pub bio: String,
    pub avatar_url: Option<String>,
    /// The buttons that are on, in order.
    pub links: Vec<PublicLink>,
    /// The set's latest published posts, newest first, at most 6: empty unless the page's
    /// `latest_posts` is on. A post sent to several networks is listed once, and one its network
    /// does not show to everybody is left out.
    pub posts: Vec<PublicPost>,
}
