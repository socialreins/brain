//! What `bio` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Deserialize, IntoParams)]
pub struct SetQuery {
    /// The set whose page it is; absent: the team's default set.
    pub social_set_id: Option<Uuid>,
}

#[derive(Deserialize, ToSchema)]
pub struct BioLinkInput {
    /// A button already on the page keeps its count when its `id` is sent back; any other id,
    /// or none, makes a new one.
    pub id: Option<Uuid>,
    /// 1 to 80 characters on one line.
    pub label: String,
    /// A public `https` link of at most 2048 bytes: not `http`, not an address, not `localhost`.
    pub url: String,
    pub image_url: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct BioInput {
    /// A live set of the team; absent: its default set.
    pub social_set_id: Option<Uuid>,
    /// The address, 3 to 32 of `a-z`, `0-9` and `-`, saved in lower case. A reserved or blocked
    /// word is `422 invalid_handle` (`reason`: `reserved`, `length`, `characters`, `blocked`);
    /// one another page has is `409 handle_taken`.
    pub handle: String,
    /// The brand name, 1 to 80 characters on one line.
    pub title: String,
    /// A line or two about the brand, up to 300 characters.
    #[serde(default)]
    pub bio: String,
    /// A public `https` picture.
    pub avatar_url: Option<String>,
    /// `true` puts the page on the web.
    #[serde(default)]
    pub enabled: bool,
    /// At most 30, in the order they show. The whole list is replaced: a button left out is
    /// deleted with its count.
    #[serde(default)]
    pub links: Vec<BioLinkInput>,
}

fn yes() -> bool {
    true
}
