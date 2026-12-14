//! What `pages` answers: the shapes its handlers serialise.
use crate::http::requests::posts::ThreadPart;
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct Page {
    pub enabled: bool,
    pub details: String,
    /// The page's public address (`GET /public/pages/{code}`): 10 characters, made on the first
    /// save and never changed. `null` before it.
    pub code: Option<String>,
    /// Whether the public route serves the page now: it is enabled, the team has public pages
    /// on and a post of it is published.
    pub live: bool,
}

#[derive(Serialize, ToSchema)]
pub struct PageLink {
    pub platform: String,
    pub url: String,
}

#[derive(Serialize, ToSchema)]
pub struct PublicPage {
    /// The team's name.
    pub team: String,
    pub body: String,
    pub media: Vec<String>,
    /// Each picture's alt text, in the same order as `media`; an empty string for one the author
    /// did not describe. A thread part carries the same field inside `thread`.
    pub media_alt: Vec<String>,
    pub thread: Vec<ThreadPart>,
    pub details: String,
    /// Whether the page offers a newsletter sign-up (`POST /public/pages/{code}/subscribe`).
    pub newsletter: bool,
    pub published_at: DateTime<FixedOffset>,
    /// Where the post is live: one per published target of the page's published posts.
    pub links: Vec<PageLink>,
}
