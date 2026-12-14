//! What `short_links` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;

/// Where a short link goes.
#[derive(Serialize, ToSchema)]
pub struct Destination {
    /// The link the post was written with (with its UTM tags when the post has them): an
    /// `http://` or `https://` address to redirect the visitor to.
    pub url: String,
}

/// One short link of a post.
#[derive(Serialize, ToSchema)]
pub struct ShortLink {
    /// The 7 characters after `/l/`.
    pub code: String,
    /// The short link as it went out, `<site>/l/<code>`.
    pub short_url: String,
    /// Where it goes.
    pub url: String,
    /// Clicks, all days together; crawlers and link previews are not counted.
    pub clicks: i64,
    /// An admin switched the link off: it answers "gone" and counts nothing.
    pub disabled: bool,
    pub created_at: DateTime<FixedOffset>,
}

crate::database::from_query_result!(ShortLink: code, short_url, url, clicks, disabled, created_at);

#[derive(Serialize, ToSchema)]
pub struct ShortLinks {
    /// The post's short links, in the order they were made; empty for a post without any.
    pub links: Vec<ShortLink>,
}
