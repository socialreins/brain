//! What `lists` answers: the shapes its handlers serialise.
use crate::http::resources::posts::Post;
use crate::services::playlists::{InPlaylist, Playlist};
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct PostList {
    pub id: Uuid,
    /// The list's number, unique over every team: the address web pages use. Every `{id}` of a
    /// list route takes it as well as `id`.
    pub number: i64,
    /// `null` for a team-wide list.
    pub social_set_id: Option<Uuid>,
    pub name: String,
    /// The description of the list's playlists; may be empty.
    pub description: String,
    /// `public` (the default), `unlisted` or `private`: the privacy of the list's playlists.
    pub privacy: String,
    /// Unused, always `{}`: see `playlists` of the list.
    #[schema(value_type = Object)]
    pub remote_ids: serde_json::Value,
    pub created_at: DateTime<FixedOffset>,
    pub updated_at: DateTime<FixedOffset>,
}

/// A list with its posts in order.
#[derive(Serialize, ToSchema)]
pub struct ListDetail {
    #[serde(flatten)]
    pub list: PostList,
    pub items: Vec<Item>,
    /// The list's playlist on each account of its set (a team-wide list: of the team), made by
    /// itself as soon as a post of the list is scheduled there.
    pub playlists: Vec<Playlist>,
}

#[derive(Serialize, ToSchema)]
pub struct Item {
    pub post_id: Uuid,
    /// 1-based: the post is the Nth post of the list.
    pub position: i64,
    /// 1-based: "Part N" of the list. A list of posts for several networks holds one post per
    /// network and part, so this counts the post among those of its own network.
    pub part: i64,
    pub post: Post,
}

/// A list a post is in, as every post carries it.
#[derive(Serialize, ToSchema)]
pub struct ListRef {
    pub id: Uuid,
    /// The list's `number`.
    pub number: i64,
    pub name: String,
    pub position: i64,
    /// "Part N": the post's place among the list's posts of its own network, from 1.
    pub part: i64,
    /// Where the post stands in the list's playlists: one entry per account it is published on
    /// whose network has playlists.
    pub playlists: Vec<InPlaylist>,
}
