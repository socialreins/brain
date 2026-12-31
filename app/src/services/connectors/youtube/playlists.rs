//! YouTube playlists for post lists (`crate::services::playlists`): make one, change its title, description
//! and privacy, and put a video in it at a position. Everything works with `youtube.force-ssl`,
//! which every connected channel holds already. A write costs 50 quota units, a read 1. No call
//! is retried here, and none deletes anything.
use chrono::{DateTime, Utc};
use reqwest::Url;
use serde_json::{json, Value};

use super::{code, failed, refusal, video_id, YouTube};
use crate::services::connectors::{bluesky::PostError, whole};

#[derive(Debug)]
pub enum PlaylistError {
    /// The playlist is no longer on the channel.
    Gone,
    /// The video is no longer on YouTube.
    VideoGone,
    Other(PostError),
}

impl From<PostError> for PlaylistError {
    fn from(e: PostError) -> Self {
        Self::Other(e)
    }
}

/// The public link to a playlist.
pub fn playlist_url(id: &str) -> String {
    format!("https://www.youtube.com/playlist?list={id}")
}

fn body_of(id: Option<&str>, title: &str, description: &str, privacy: &str) -> Value {
    let mut b = json!({"snippet": {"title": title, "description": description},
        "status": {"privacyStatus": privacy}});
    if let Some(id) = id {
        b["id"] = json!(id);
    }
    b
}

impl YouTube {
    fn playlists_url(&self, what: &str, params: &[(&str, &str)]) -> Result<Url, PostError> {
        Url::parse_with_params(&format!("{}/youtube/v3/{what}", self.api_url), params)
            .map_err(|_| failed("Playlist: not a YouTube id."))
    }

    /// Makes a playlist on the token's channel (`playlists.insert`) and returns its id.
    pub async fn create_playlist(
        &self,
        token: &str,
        title: &str,
        description: &str,
        privacy: &str,
    ) -> Result<String, PostError> {
        let url = self.playlists_url("playlists", &[("part", "snippet,status")])?;
        let body = body_of(None, title, description, privacy);
        let req = self.client.post(url).bearer_auth(token).json(&body);
        let (_, body) = self.send(req, "Playlist").await?;
        body["id"]
            .as_str()
            .filter(|i| !i.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| failed("Playlist: YouTube sent no playlist id."))
    }

    /// Sets a playlist's title, description and privacy (`playlists.update`; a description left
    /// out would be deleted, so all three are always sent).
    pub async fn update_playlist(
        &self,
        token: &str,
        id: &str,
        title: &str,
        description: &str,
        privacy: &str,
    ) -> Result<(), PlaylistError> {
        let url = self.playlists_url("playlists", &[("part", "snippet,status")])?;
        let body = body_of(Some(id), title, description, privacy);
        let req = self.client.put(url).bearer_auth(token).json(&body);
        let (status, _, body) = self.raw(req, "Playlist").await?;
        match code(&body) {
            _ if status.is_success() => Ok(()),
            "playlistNotFound" => Err(PlaylistError::Gone),
            _ => Err(refusal(status, &body, "Playlist").into()),
        }
    }

    /// The channel's playlist titled `title` made at or after `since`, among its 50 newest
    /// (`playlists.list`): how a create whose answer was lost is found again.
    pub async fn find_playlist(
        &self,
        token: &str,
        title: &str,
        since: DateTime<Utc>,
    ) -> Result<Option<String>, PostError> {
        let params = [("part", "snippet"), ("mine", "true"), ("maxResults", "50")];
        let url = self.playlists_url("playlists", &params)?;
        let body = self
            .read(self.client.get(url).bearer_auth(token), "Playlist")
            .await?;
        let found = body["items"].as_array().into_iter().flatten().find(|p| {
            let made = p["snippet"]["publishedAt"]
                .as_str()
                .and_then(|t| DateTime::parse_from_rfc3339(t).ok());
            p["snippet"]["title"] == title && made.is_some_and(|m| m >= since)
        });
        Ok(found.and_then(|p| p["id"].as_str()).map(str::to_owned))
    }

    /// Whether the channel still has playlist `id` (`playlists.list` by id).
    pub async fn playlist_exists(&self, token: &str, id: &str) -> Result<bool, PostError> {
        let url = self.playlists_url("playlists", &[("part", "id"), ("id", id)])?;
        let body = self
            .read(self.client.get(url).bearer_auth(token), "Playlist")
            .await?;
        Ok(body["items"].as_array().is_some_and(|i| !i.is_empty()))
    }

    /// The playlist item holding `video` in `playlist`, when it is there (`playlistItems.list`).
    pub async fn playlist_item(
        &self,
        token: &str,
        playlist: &str,
        video: &str,
    ) -> Result<Option<String>, PlaylistError> {
        let params = [("part", "id"), ("playlistId", playlist), ("videoId", video)];
        let url = self.playlists_url("playlistItems", &params)?;
        let req = self.client.get(url).bearer_auth(token);
        let (status, _, mut body) = self.raw(req, "Playlist").await?;
        if status.is_success() {
            body = whole(body, "Playlist")?;
        }
        match code(&body) {
            _ if status.is_success() => Ok(body["items"][0]["id"].as_str().map(str::to_owned)),
            "playlistNotFound" => Err(PlaylistError::Gone),
            "videoNotFound" => Err(PlaylistError::VideoGone),
            _ => Err(refusal(status, &body, "Playlist").into()),
        }
    }

    /// Puts `video` in `playlist` at 0-based `position`, or at the end (`playlistItems.insert`),
    /// and returns the item's id. A playlist that does not take positions (it is not sorted by
    /// hand, or is shorter than `position`) gets the video at the end.
    pub async fn add_to_playlist(
        &self,
        token: &str,
        playlist: &str,
        video: &str,
        position: Option<u32>,
    ) -> Result<String, PlaylistError> {
        if !video_id(video) {
            return Err(PlaylistError::VideoGone);
        }
        let url = self.playlists_url("playlistItems", &[("part", "snippet")])?;
        let mut body = json!({"snippet": {"playlistId": playlist,
            "resourceId": {"kind": "youtube#video", "videoId": video}}});
        if let Some(p) = position {
            body["snippet"]["position"] = json!(p);
        }
        let req = self.client.post(url).bearer_auth(token).json(&body);
        let (status, _, answer) = self.raw(req, "Playlist").await?;
        match (code(&answer), position) {
            _ if status.is_success() => answer["id"]
                .as_str()
                .filter(|i| !i.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| failed("Playlist: YouTube sent no item id.").into()),
            ("playlistNotFound", _) => Err(PlaylistError::Gone),
            ("videoNotFound", _) => Err(PlaylistError::VideoGone),
            // A refusal of the position sent nothing, so the same video goes to the end.
            ("manualSortRequired" | "invalidPlaylistItemPosition", Some(_)) => {
                Box::pin(self.add_to_playlist(token, playlist, video, None)).await
            }
            _ => Err(refusal(status, &answer, "Playlist").into()),
        }
    }
}
