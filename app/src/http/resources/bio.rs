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

#[derive(Serialize, ToSchema)]
pub struct PublicBio {
    pub handle: String,
    pub title: String,
    pub bio: String,
    pub avatar_url: Option<String>,
    /// The buttons that are on, in order.
    pub links: Vec<PublicLink>,
}
