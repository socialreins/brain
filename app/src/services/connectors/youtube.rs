//! YouTube (a channel): the OAuth code swap and token refresh on the Google client, the channel
//! lookup, a resumable upload through the Data API v3, and take down. A post is one video. An
//! access token lasts an hour; the refresh token Google hands out on connect (`access_type=
//! offline`) renews it. Errors carry no URL, token or secret.
use std::time::Duration;

use reqwest::{header::HeaderMap, Method, RequestBuilder, StatusCode, Url};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use utoipa::ToSchema;

mod comments;
mod playlists;
pub use comments::{Comment, Thread, Threads, Video};
pub use playlists::{playlist_url, PlaylistError};

use super::{
    bluesky::PostError,
    google::{AUTH_URL, TOKEN_URL},
};
use crate::services::provider_apps::Creds;

const API_URL: &str = "https://www.googleapis.com";
/// Upload, read the channel, and delete a video (which needs `youtube.force-ssl`).
pub(crate) const SCOPES: &str = "https://www.googleapis.com/auth/youtube.upload \
                      https://www.googleapis.com/auth/youtube.readonly \
                      https://www.googleapis.com/auth/youtube.force-ssl";
/// Used when Google leaves `expires_in` out.
const DEFAULT_EXPIRES_IN: i64 = 3600;
/// Longest one post (session, upload of the bytes) may take.
pub const PUBLISH_TIMEOUT: Duration = Duration::from_secs(480);
/// Bytes of a video sent per call: a multiple of 256 KiB, as resumable uploads need. One chunk is
/// held at a time, however large the video.
pub const CHUNK: u64 = 8 * 1024 * 1024;
/// Longest one chunk may take, longer than the other calls' timeout.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(120);
/// Times in a row an upload may fail to move on (no answer, a server error, a chunk YouTube did
/// not take) before it is given up.
const RESUMES: u32 = 4;
/// The wait before asking how far a failed upload got, times the tries so far.
const RESUME_WAIT: Duration = Duration::from_secs(2);
/// Wait before a first comment on a video just uploaded.
const COMMENT_WAIT: Duration = Duration::from_secs(10);
pub const VIDEO_TYPES: [&str; 2] = ["video/mp4", "video/quicktime"];
/// The visibility of an upload without a choice.
pub const DEFAULT_PRIVACY: &str = "private";

/// Of the 10,000 units a day, what the inbox may use unless `YOUTUBE_INBOX_UNITS` says otherwise.
pub const DEFAULT_INBOX_UNITS: i64 = 4000;

const QUOTA: &str =
    "YouTube's daily quota for this app is used up. Try again after midnight Pacific time.";

/// The quota message as a person reads it; `is_quota` tells a refusal for it.
pub const QUOTA_MESSAGE: &str = QUOTA;

pub fn is_quota(message: &str) -> bool {
    message == QUOTA
}

/// A YouTube post's per-post settings. None, or no `privacy`, uploads as private.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Options {
    /// `private` (the default), `unlisted` or `public`: the video's `privacyStatus`.
    pub privacy: Option<String>,
}

impl Options {
    /// The `privacyStatus` to upload with.
    pub fn privacy(&self) -> &str {
        self.privacy.as_deref().unwrap_or(DEFAULT_PRIVACY)
    }
}

/// The Google client (`GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET`), the same one as Google
/// sign-in, under its own redirect URI. No `Debug`: it holds the secret.
#[derive(Clone)]
pub struct YouTube {
    /// `(client id, client secret)`; connecting and refreshing need them, calls with a live
    /// access token do not.
    app: Creds,
    /// Tests point these at a mock.
    pub auth_url: String,
    pub token_url: String,
    /// Serves both `/youtube/v3` and `/upload/youtube/v3`.
    pub api_url: String,
    /// How long a first comment waits after the upload, since YouTube may refuse one on a video
    /// it is still processing. Tests set it to zero.
    pub comment_wait: Duration,
    /// `CHUNK` and `RESUME_WAIT`; tests shorten them.
    pub chunk: u64,
    pub resume_wait: Duration,
    /// Units a day all channels together may spend on the inbox (`YOUTUBE_INBOX_UNITS`), so
    /// reading comments never uses the Google project's quota up before uploads do.
    pub inbox_units: i64,
    client: reqwest::Client,
}

pub struct Token {
    pub access_token: String,
    pub expires_in: i64,
    /// Only the code swap returns one; a refresh keeps the old.
    pub refresh_token: Option<String>,
    /// The scopes Google granted, space-separated. With granular consent the user can untick some.
    pub scope: Option<String>,
}

impl Token {
    /// Whether every scope this connector asks for was granted. A token that names none counts
    /// as missing them, so the connect fails rather than breaking at the first publish.
    pub fn has_all_scopes(&self) -> bool {
        let granted: Vec<&str> = self
            .scope
            .as_deref()
            .unwrap_or_default()
            .split(' ')
            .collect();
        SCOPES.split(' ').all(|s| granted.contains(&s))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Channel {
    pub id: String,
    pub title: Option<String>,
    /// The `@handle`, without the `@`.
    pub handle: Option<String>,
    pub thumbnail: Option<String>,
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    expires_in: Option<i64>,
    refresh_token: Option<String>,
    scope: Option<String>,
}

/// A cover image to set: its bytes (shared, not copied, when sent) and type.
pub struct File<'a> {
    pub bytes: bytes::Bytes,
    pub content_type: &'a str,
}

/// The note on a video YouTube kept private though the post asked for more (`upload`).
pub const KEPT_PRIVATE: &str =
    "YouTube kept the video private. Change its visibility in YouTube Studio.";

/// An upload YouTube answered without a video id: it may have posted, so a retry leaves it alone
/// (`publish::outcome_unknown`).
pub const NO_VIDEO_ID: &str =
    "Upload: YouTube sent no video id. It may have posted, check the channel.";
/// An upload whose last bytes went out but that YouTube never confirmed, the same way.
pub const UNCONFIRMED: &str =
    "Upload: YouTube did not confirm the upload. It may have posted, check the channel.";

tokio::task_local! {
    /// The refresh token of the account the upload in this task is for (`publish::send` sets
    /// it), so `upload` can renew a token YouTube stops taking midway.
    pub static REFRESH: Option<String>;
}

fn failed(msg: impl Into<String>) -> PostError {
    PostError::Failed(msg.into())
}

/// Google's own words for a refused call, without links, cut short. Data API errors nest the
/// message in `error`; token endpoint errors put it in `error_description`.
fn reason(body: &Value, status: StatusCode) -> String {
    let msg = body["error"]["message"]
        .as_str()
        .or(body["error_description"].as_str())
        .unwrap_or_default();
    let words: Vec<&str> = msg
        .split_whitespace()
        .filter(|w| !w.contains("://") && !w.contains("access_token"))
        .collect();
    let msg: String = words.join(" ").chars().take(200).collect();
    if msg.is_empty() {
        format!("HTTP {}", status.as_u16())
    } else {
        msg
    }
}

/// The first machine-readable reason of a Data API error, e.g. `quotaExceeded`.
fn code(body: &Value) -> &str {
    body["error"]["errors"][0]["reason"]
        .as_str()
        .unwrap_or_default()
}

/// What a refused call means: a dead token is `Reconnect`, a missing permission `Denied`, an
/// exhausted quota says so, anything else is `Failed` with `step` and Google's reason.
fn refusal(status: StatusCode, body: &Value, step: &str) -> PostError {
    match (status.as_u16(), code(body)) {
        (401, _) | (403, "authError") => PostError::Reconnect,
        (403, "insufficientPermissions") => PostError::Denied,
        // A revoked or expired refresh token, or a code that was already used.
        (400, _) if body["error"] == "invalid_grant" => PostError::Reconnect,
        (_, "quotaExceeded" | "dailyLimitExceeded") => failed(QUOTA),
        (_, "uploadLimitExceeded") => {
            failed("This channel reached YouTube's limit on uploads for now. Try again later.")
        }
        _ => failed(super::answered(
            format!("{step}: {}", reason(body, status)),
            step,
            status,
            false,
        )),
    }
}

/// The bytes a resumable session holds, from the `Range: bytes=0-N` of its `308`: `N + 1`, and
/// none when the header is missing.
fn held(headers: &HeaderMap) -> u64 {
    headers
        .get("range")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit('-').next())
        .and_then(|n| n.trim().parse::<u64>().ok())
        .map_or(0, |n| n.saturating_add(1))
}

/// A video id is 11 URL-safe characters; anything else never reaches a URL.
pub fn video_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// The public link to a video.
pub fn watch_url(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

impl YouTube {
    pub fn new(app: Option<(String, String)>) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("SocialReins")
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        Ok(Self {
            app: Creds::new(app),
            auth_url: AUTH_URL.into(),
            token_url: TOKEN_URL.into(),
            api_url: API_URL.into(),
            comment_wait: COMMENT_WAIT,
            chunk: CHUNK,
            resume_wait: RESUME_WAIT,
            inbox_units: DEFAULT_INBOX_UNITS,
            client,
        })
    }

    /// The credentials' cell, shared with `ProviderApps`, which swaps it when an admin saves them.
    pub fn app_cell(&self) -> Creds {
        self.app.clone()
    }

    /// Whether the client id and secret are set, so channels can be connected.
    pub fn configured(&self) -> bool {
        self.app.get().is_some()
    }

    /// Where `GET /connections/youtube/redirect` sends the browser; `None` when not configured.
    /// `prompt=consent` makes Google return a refresh token every time; `select_account` shows the
    /// account chooser, which also lists Brand Account channels (without it Google picks the
    /// signed-in account's own channel), and
    /// `include_granted_scopes=false` keeps the sign-in scopes out of this grant.
    pub fn authorize_url(&self, redirect_uri: &str, state: &str) -> Option<String> {
        self.authorize_url_for(SCOPES, redirect_uri, state)
    }

    /// `authorize_url` for another grant of the same Google client (Drive for media asks for
    /// `drive.file` only), under its own redirect URI and state.
    pub fn authorize_url_for(
        &self,
        scope: &str,
        redirect_uri: &str,
        state: &str,
    ) -> Option<String> {
        let (id, _) = self.app.get()?;
        let params = [
            ("response_type", "code"),
            ("client_id", id.as_str()),
            ("redirect_uri", redirect_uri),
            ("state", state),
            ("scope", scope),
            ("access_type", "offline"),
            ("prompt", "select_account consent"),
            ("include_granted_scopes", "false"),
        ];
        Url::parse_with_params(&self.auth_url, params)
            .ok()
            .map(String::from)
    }

    /// Sends a call and gives its status, headers and JSON body. Only a call that never got an
    /// answer is an error.
    async fn raw(
        &self,
        req: RequestBuilder,
        step: &str,
    ) -> Result<(StatusCode, HeaderMap, Value), PostError> {
        let res = req.send().await.map_err(|e| {
            let sure = crate::services::connectors::never_sent(&e);
            tracing::warn!(error = %e.without_url(), step, "youtube call failed");
            let msg = format!("{step}: YouTube could not be reached.");
            failed(super::unsent(msg, sure))
        })?;
        let status = res.status();
        let headers = res.headers().clone();
        let body: Value = res.json().await.unwrap_or(Value::Null);
        Ok((status, headers, body))
    }

    /// `raw`, with anything not 2xx turned into its `refusal`.
    async fn send(&self, req: RequestBuilder, step: &str) -> Result<(HeaderMap, Value), PostError> {
        let (status, headers, body) = self.raw(req, step).await?;
        if status.is_success() {
            Ok((headers, body))
        } else {
            Err(refusal(status, &body, step))
        }
    }

    /// `send` for a call that only reads: half an answer is a failed read, never "none".
    async fn read(&self, req: RequestBuilder, step: &str) -> Result<Value, PostError> {
        super::whole(self.send(req, step).await?.1, step)
    }

    async fn token(&self, form: &[(&str, &str)], step: &str) -> Result<Token, PostError> {
        let Some((id, secret)) = self.app.get() else {
            return Err(failed("YouTube is not set up."));
        };
        let mut form = form.to_vec();
        form.extend([
            ("client_id", id.as_str()),
            ("client_secret", secret.as_str()),
        ]);
        let req = self.client.post(&self.token_url).form(&form);
        let (_, body) = self.send(req, step).await?;
        let t: TokenAnswer = serde_json::from_value(body)
            .map_err(|_| failed(format!("{step}: Google sent no token.")))?;
        Ok(Token {
            access_token: t.access_token,
            expires_in: t
                .expires_in
                .filter(|s| *s > 0)
                .unwrap_or(DEFAULT_EXPIRES_IN),
            refresh_token: t.refresh_token.filter(|r| !r.is_empty()),
            scope: t.scope,
        })
    }

    /// Swaps an authorization code for a token.
    pub async fn exchange(&self, code: &str, redirect_uri: &str) -> Result<Token, PostError> {
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
        ];
        self.token(&form, "Code").await
    }

    /// A new access token from the refresh token. A refused one is `Reconnect`.
    pub async fn refresh(&self, refresh_token: &str) -> Result<Token, PostError> {
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ];
        self.token(&form, "Refresh").await
    }

    /// Gives back what the user granted: Google ends `token` (the refresh token, or an access
    /// token) and every token of the same grant. One that is already dead counts as given back.
    /// The endpoint sits beside the token endpoint.
    pub async fn revoke(&self, token: &str) -> Result<(), PostError> {
        let url = self.token_url.trim_end_matches("/token");
        let req = self
            .client
            .post(format!("{url}/revoke"))
            .form(&[("token", token)]);
        let (status, _, body) = self.raw(req, "Revoke").await?;
        if status.is_success() || body["error"] == "invalid_token" {
            Ok(())
        } else {
            Err(refusal(status, &body, "Revoke"))
        }
    }

    /// The channel the consent picked, or `None` when the Google account has none.
    pub async fn channel(&self, access_token: &str) -> Result<Option<Channel>, PostError> {
        let url = format!(
            "{}/youtube/v3/channels?part=snippet&mine=true",
            self.api_url
        );
        let req = self.client.get(url).bearer_auth(access_token);
        let body = self.read(req, "Channel").await?;
        let Some(item) = body["items"].get(0) else {
            return Ok(None);
        };
        let Some(id) = item["id"].as_str().filter(|i| !i.is_empty()) else {
            return Err(failed("Channel: YouTube did not say which channel."));
        };
        let snippet = &item["snippet"];
        let text = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let thumbs = &snippet["thumbnails"];
        Ok(Some(Channel {
            id: id.to_owned(),
            title: text(&snippet["title"]),
            handle: text(&snippet["customUrl"])
                .map(|h| h.trim_start_matches('@').to_owned())
                .filter(|h| !h.is_empty()),
            thumbnail: text(&thumbs["medium"]["url"]).or_else(|| text(&thumbs["default"]["url"])),
        }))
    }

    /// Whether an upload session URL Google handed out is Google's own: https on `googleapis.com`
    /// or a subdomain, or exactly the API's origin (scheme, host and port; a mock in tests). The
    /// URL is parsed, so lookalikes (`www.googleapis.com.evil.net`) and userinfo tricks
    /// (`https://www.googleapis.com@evil.net`) fail.
    fn upload_allowed(&self, url: &str) -> bool {
        let Ok(u) = Url::parse(url) else {
            return false;
        };
        if !u.username().is_empty() || u.password().is_some() {
            return false;
        }
        let host = u.host_str().unwrap_or_default();
        let google = u.scheme() == "https"
            && u.port_or_known_default() == Some(443)
            && (host == "googleapis.com" || host.ends_with(".googleapis.com"));
        let api = Url::parse(&self.api_url).is_ok_and(|a| a.origin() == u.origin());
        google || api
    }

    /// Uploads `video` titled `title`, with `privacy` as its `privacyStatus`, and returns its id.
    /// A resumable session (`uploadType=resumable`), then the bytes a `chunk` at a time, each
    /// read from the store by its range and sent with its `Content-Range`. YouTube answers `308`
    /// with the bytes it holds until the last chunk, which answers the video. A chunk that got no
    /// answer or a server error is not sent again blindly: the session is asked how far it got
    /// (`Content-Range: bytes */total`) and the upload goes on from there, or ends with the video
    /// if YouTube had it all, so nothing posts twice. After `RESUMES` tries in a row without
    /// progress it is given up, as `UNCONFIRMED` if the last bytes had gone out. A long upload
    /// can outlive its token: on the first `401` of a chunk the token is renewed (`REFRESH`) and
    /// the upload goes on from where the session says it is; only a refused renewal, or a second
    /// `401`, is `Reconnect`. The token goes along only to a session URL that passed
    /// `upload_allowed`.
    pub async fn upload(
        &self,
        token: &str,
        (title, description): (&str, &str),
        (video, content_type): (&crate::services::media::Blob, &str),
        privacy: &str,
    ) -> Result<String, PostError> {
        let total = video.len();
        let meta = json!({
            "snippet": {"title": title, "description": description},
            "status": {"privacyStatus": privacy, "selfDeclaredMadeForKids": false},
        });
        let start = format!(
            "{}/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status",
            self.api_url
        );
        let req = self
            .client
            .request(Method::POST, start)
            .bearer_auth(token)
            .header("X-Upload-Content-Length", total)
            .header("X-Upload-Content-Type", content_type)
            .json(&meta);
        // This only opens the upload: there is no video until its bytes are in.
        let opened = self.send(req, "Upload").await;
        let (headers, _) = opened.map_err(super::before_post)?;
        let session = headers
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| failed("Upload: YouTube sent no upload URL."))?;
        if !self.upload_allowed(session) {
            return Err(failed("Upload: YouTube sent an unexpected upload URL."));
        }
        let put = |token: &str| {
            self.client
                .put(session)
                .bearer_auth(token)
                .timeout(CHUNK_TIMEOUT)
        };
        let ask = |token: &str| {
            let ask = put(token).header("Content-Range", format!("bytes */{total}"));
            self.raw(ask.body(Vec::new()), "Upload")
        };
        // `at`: the bytes YouTube holds. `stalls`: tries in a row that did not add to them.
        let (mut at, mut stalls, mut sent_last) = (0u64, 0u32, false);
        let (mut token, mut renewed) = (token.to_owned(), false);
        // Bytes are in the session from here: no failure may count as having sent nothing (a
        // token renewal or status check can follow the last chunk).
        let uploaded: Result<String, PostError> = async {
            loop {
                let end = (at + self.chunk.max(1)).min(total);
                let bytes = video.range(at..end).await?;
                sent_last |= end == total;
                let range = format!("bytes {at}-{}/{total}", end.saturating_sub(1));
                let req = put(&token)
                    .header("Content-Type", content_type)
                    .header("Content-Range", range)
                    .body(bytes);
                let mut answer = self.raw(req, "Upload").await;
                // Until YouTube says how far the upload is: the chunk's own answer, else a status
                // query after each failure.
                let held = loop {
                    match answer {
                        Ok((status, _, body)) if status.is_success() => {
                            let kept = body["status"]["privacyStatus"].as_str();
                            if kept == Some("private") && privacy != "private" {
                                super::kept_private(KEPT_PRIVATE);
                            }
                            return body["id"]
                                .as_str()
                                .filter(|id| video_id(id))
                                .map(str::to_owned)
                                .ok_or_else(|| failed(NO_VIDEO_ID));
                        }
                        Ok((status, headers, _)) if status.as_u16() == 308 => break held(&headers),
                        Ok((status, _, _)) if status.as_u16() == 401 && !renewed => {
                            renewed = true;
                            let refresh = REFRESH.try_with(Clone::clone).ok().flatten();
                            let refresh = refresh.ok_or(PostError::Reconnect)?;
                            token = self.refresh(&refresh).await?.access_token;
                            answer = ask(&token).await;
                            continue;
                        }
                        Ok((status, _, body)) if !status.is_server_error() => {
                            return Err(refusal(status, &body, "Upload"));
                        }
                        _ => {}
                    }
                    stalls += 1;
                    if stalls > RESUMES {
                        return Err(match sent_last {
                            true => failed(UNCONFIRMED),
                            false => failed("Upload: YouTube stopped taking the video. Try again."),
                        });
                    }
                    tokio::time::sleep(self.resume_wait * stalls).await;
                    answer = ask(&token).await;
                };
                if held > at && held <= total {
                    stalls = 0;
                } else {
                    // No progress (or an answer that makes no sense): counted, so it cannot loop.
                    stalls += 1;
                    if stalls > RESUMES {
                        return Err(failed(
                            "Upload: YouTube stopped taking the video. Try again.",
                        ));
                    }
                }
                at = held.min(total);
            }
        }
        .await;
        uploaded.map_err(super::maybe_sent)
    }

    /// Comments `text` on video `id` of `channel` as the channel (`commentThreads.insert`, scope
    /// `youtube.force-ssl`, 50 quota units). Returns the comment thread's id. A video just
    /// uploaded can still be refused (`processingFailure`): that is the caller's failed comment.
    /// Once, never retried.
    pub async fn comment(
        &self,
        token: &str,
        channel: &str,
        id: &str,
        text: &str,
    ) -> Result<String, PostError> {
        if !video_id(id) {
            return Err(failed("This is not a YouTube video id."));
        }
        let url = format!("{}/youtube/v3/commentThreads?part=snippet", self.api_url);
        let body = json!({"snippet": {
            "channelId": channel, "videoId": id,
            "topLevelComment": {"snippet": {"textOriginal": text}}}});
        let req = self.client.post(url).bearer_auth(token).json(&body);
        let (_, body) = self.send(req, "Comment").await?;
        body["id"]
            .as_str()
            .filter(|i| !i.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| failed("Comment: YouTube sent no comment id."))
    }

    /// Sets video `id`'s custom thumbnail (`thumbnails.set`, 50 quota units, any scope the
    /// connection holds): `file` is a JPEG or PNG. YouTube allows it only for verified channels
    /// (403 `forbidden`), which is worded as such. Once, never retried.
    pub async fn set_thumbnail(
        &self,
        token: &str,
        id: &str,
        file: &File<'_>,
    ) -> Result<(), PostError> {
        if !video_id(id) {
            return Err(failed("This is not a YouTube video id."));
        }
        let url = Url::parse_with_params(
            &format!("{}/upload/youtube/v3/thumbnails/set", self.api_url),
            [("videoId", id), ("uploadType", "media")],
        )
        .map_err(|_| failed("This is not a YouTube video id."))?;
        let req = self
            .client
            .post(url)
            .bearer_auth(token)
            .header("content-type", file.content_type)
            .body(file.bytes.clone());
        let (status, _, body) = self.raw(req, "Cover").await?;
        match (status.as_u16(), code(&body)) {
            (200..=299, _) => Ok(()),
            (403, "forbidden") => Err(failed(
                "Cover: YouTube refused the custom thumbnail. Only verified channels can set \
                 one: verify the channel in YouTube Studio.",
            )),
            _ => Err(refusal(status, &body, "Cover")),
        }
    }

    /// The videos `ids` (at most 50) with their `statistics`, in one `videos.list` call (one
    /// quota unit, `youtube.readonly`). A video that is gone is left out.
    pub async fn statistics(&self, token: &str, ids: &[&str]) -> Result<Vec<Value>, PostError> {
        let params = [("part", "statistics"), ("id", &ids.join(","))];
        let url = Url::parse_with_params(&format!("{}/youtube/v3/videos", self.api_url), params)
            .map_err(|_| failed("These are not YouTube video ids."))?;
        let req = self.client.get(url).bearer_auth(token);
        let body = self.read(req, "Statistics").await?;
        Ok(body["items"].as_array().cloned().unwrap_or_default())
    }

    /// Takes a video down. A video already gone counts as down.
    pub async fn delete_video(&self, token: &str, id: &str) -> Result<(), PostError> {
        if !video_id(id) {
            return Err(failed("This is not a YouTube video id."));
        }
        let url =
            Url::parse_with_params(&format!("{}/youtube/v3/videos", self.api_url), [("id", id)])
                .map_err(|_| failed("This is not a YouTube video id."))?;
        let req = self.client.delete(url).bearer_auth(token);
        let (status, _, body) = self.raw(req, "Delete").await?;
        if status.is_success() || code(&body) == "videoNotFound" {
            Ok(())
        } else {
            Err(refusal(status, &body, "Delete"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_authorize_url_asks_for_offline_access_and_the_youtube_scopes() {
        let y = YouTube::new(Some(("app".into(), "secret".into()))).unwrap();
        let url = y
            .authorize_url("https://api.example/connect/youtube/callback", "st")
            .unwrap();
        let parsed = Url::parse(&url).unwrap();
        let q: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(parsed.host_str(), Some("accounts.google.com"));
        assert_eq!(q["client_id"], "app");
        assert_eq!(q["state"], "st");
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["access_type"], "offline");
        assert_eq!(q["prompt"], "select_account consent");
        assert_eq!(q["include_granted_scopes"], "false");
        let scopes: Vec<&str> = q["scope"].split(' ').collect();
        assert_eq!(
            scopes,
            [
                "https://www.googleapis.com/auth/youtube.upload",
                "https://www.googleapis.com/auth/youtube.readonly",
                "https://www.googleapis.com/auth/youtube.force-ssl",
            ]
        );
        assert!(!url.contains("secret"));
        assert!(YouTube::new(None)
            .unwrap()
            .authorize_url("https://x", "st")
            .is_none());
    }

    #[test]
    fn only_googles_own_session_urls_are_accepted() {
        let y = YouTube::new(None).unwrap();
        for ok in [
            "https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&upload_id=x",
            "https://upload.googleapis.com/x",
            "https://googleapis.com/x",
        ] {
            assert!(y.upload_allowed(ok), "{ok}");
        }
        for bad in [
            "https://www.googleapis.com.evil.net/x",
            "https://www.googleapis.com@evil.net/x",
            "https://user:pw@www.googleapis.com/x",
            "https://www.googleapis.com:8443/x",
            "https://evil.net/www.googleapis.com",
            "https://notgoogleapis.com/x",
            "http://www.googleapis.com/x",
            "//evil.net/x",
            "not a url",
        ] {
            assert!(!y.upload_allowed(bad), "{bad}");
        }
    }

    /// A resumable session as YouTube runs one: the bytes it holds, every chunk it was sent
    /// (first byte, length), how often it was asked how far it is, and which chunk call (from 1)
    /// it fails with a `503`: `keep` bytes of that chunk are stored first, as when a connection
    /// drops midway (all of them: the upload finished and only the answer was lost).
    #[derive(Default)]
    struct Session {
        got: Vec<u8>,
        chunks: Vec<(u64, usize)>,
        asked: u32,
        fail: Option<(usize, usize)>,
        always_fail: bool,
        /// The token `t` ends after this many chunk calls: every later call with it is a `401`.
        expires_after: Option<usize>,
        /// Tokens the token endpoint handed out.
        renewals: u32,
        /// The token endpoint refuses the refresh token.
        revoked: bool,
    }

    async fn session(mock: std::sync::Arc<std::sync::Mutex<Session>>) -> String {
        use axum::{
            body::Bytes,
            http::{HeaderMap, StatusCode},
            response::IntoResponse,
            routing::post,
            Json, Router,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let location = format!("{base}/upload/youtube/v3/videos?upload_id=s1");
        let start = move || async move { ([("location", location)], "") };
        let chunks = mock.clone();
        let put = move |h: HeaderMap, body: Bytes| async move {
            let mut m = chunks.lock().unwrap();
            let range = h["content-range"].to_str().unwrap().to_owned();
            let (span, total) = range.trim_start_matches("bytes ").split_once('/').unwrap();
            let total: usize = total.parse().unwrap();
            let old = h["authorization"] == "Bearer t";
            if old && m.expires_after.is_some_and(|n| m.chunks.len() >= n) {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            if span == "*" {
                assert!(body.is_empty());
                m.asked += 1;
                if m.always_fail {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
            } else {
                let first: u64 = span.split('-').next().unwrap().parse().unwrap();
                m.chunks.push((first, body.len()));
                if first as usize != m.got.len() {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                let fail = m.fail.filter(|(call, _)| *call == m.chunks.len());
                let keep = fail.map_or(body.len(), |(_, keep)| keep.min(body.len()));
                m.got.extend_from_slice(&body[..keep]);
                if fail.is_some() || m.always_fail {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
            }
            if m.got.len() == total {
                return Json(json!({"id": "vid_0123456"})).into_response();
            }
            let held = match m.got.len() {
                0 => String::new(),
                n => format!("bytes=0-{}", n - 1),
            };
            let mut res = StatusCode::PERMANENT_REDIRECT.into_response();
            if !held.is_empty() {
                res.headers_mut().insert("range", held.parse().unwrap());
            }
            res
        };
        let tokens = mock.clone();
        let token = move || async move {
            let mut m = tokens.lock().unwrap();
            if m.revoked {
                let refused = Json(json!({"error": "invalid_grant"}));
                return (StatusCode::BAD_REQUEST, refused).into_response();
            }
            m.renewals += 1;
            Json(json!({"access_token": "t2", "expires_in": 3599})).into_response()
        };
        let app = Router::new()
            .route("/token", post(token))
            .route("/upload/youtube/v3/videos", post(start).put(put));
        crate::http::task::spawn(async move { axum::serve(listener, app).await });
        base
    }

    /// A stored video of `len` bytes, a YouTube on a new mock session, and the session.
    async fn stored_video(
        len: usize,
    ) -> (
        Vec<u8>,
        crate::services::media::Blob,
        YouTube,
        std::sync::Arc<std::sync::Mutex<Session>>,
    ) {
        use object_store::ObjectStoreExt;
        let bytes: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let store = std::sync::Arc::new(object_store::memory::InMemory::new());
        let path = object_store::path::Path::from("posts/p/v");
        store.put(&path, bytes.clone().into()).await.unwrap();
        let video = crate::services::media::Blob::Stored {
            store,
            key: "posts/p/v".into(),
            size: len as u64,
        };
        let mock = std::sync::Arc::new(std::sync::Mutex::new(Session::default()));
        let mut y = YouTube::new(Some(("id".into(), "secret".into()))).unwrap();
        y.api_url = session(mock.clone()).await;
        y.token_url = format!("{}/token", y.api_url);
        y.chunk = 256 * 1024;
        y.resume_wait = Duration::ZERO;
        (bytes, video, y, mock)
    }

    const KIB_256: usize = 256 * 1024;

    #[tokio::test]
    async fn a_video_uploads_in_chunks_and_resumes_after_a_failed_one() {
        // Five whole chunks and a short last one.
        let (bytes, video, y, mock) = stored_video(5 * KIB_256 + 1000).await;
        // The second chunk fails after YouTube stored 100,000 bytes of it.
        mock.lock().unwrap().fail = Some((2, 100_000));
        let id = y
            .upload("t", ("Title", ""), (&video, "video/mp4"), "private")
            .await
            .unwrap();
        assert_eq!(id, "vid_0123456");
        let m = mock.lock().unwrap();
        assert!(m.got == bytes, "YouTube holds the video, byte for byte");
        assert_eq!(m.asked, 1, "asked once how far the upload got");
        // The upload went on from the byte after the last one stored, not from the chunk's start.
        let resumed = (KIB_256 + 100_000) as u64;
        assert_eq!(m.chunks[1], (KIB_256 as u64, KIB_256));
        assert_eq!(m.chunks[2], (resumed, KIB_256));
        assert_eq!(m.chunks.len(), 6);
        // Never more than a chunk in one call, each a multiple of 256 KiB but the last.
        let (last, rest) = m.chunks.split_last().unwrap();
        assert!(rest.iter().all(|(_, len)| *len == KIB_256), "{rest:?}");
        assert!(last.1 <= KIB_256);
    }

    #[tokio::test]
    async fn a_token_that_ends_mid_upload_is_renewed_and_the_upload_goes_on() {
        let (bytes, video, y, mock) = stored_video(4 * KIB_256).await;
        // The token ends after two chunks; the third is refused with it.
        mock.lock().unwrap().expires_after = Some(2);
        let upload = y.upload("t", ("Title", ""), (&video, "video/mp4"), "private");
        let id = REFRESH.scope(Some("r".into()), upload).await.unwrap();
        assert_eq!(id, "vid_0123456");
        {
            let m = mock.lock().unwrap();
            assert!(m.got == bytes, "YouTube holds the video, byte for byte");
            assert_eq!(
                (m.renewals, m.asked),
                (1, 1),
                "renewed once, then asked how far"
            );
            // The refused chunk was sent again from the session's offset, nothing twice.
            assert_eq!(m.chunks.len(), 4);
        }

        // A refresh token Google refuses, or none at hand, is a reconnect.
        let (_, video, y, mock) = stored_video(4 * KIB_256).await;
        mock.lock().unwrap().expires_after = Some(2);
        mock.lock().unwrap().revoked = true;
        let upload = y.upload("t", ("Title", ""), (&video, "video/mp4"), "private");
        let err = REFRESH.scope(Some("r".into()), upload).await.unwrap_err();
        assert!(matches!(err, PostError::Reconnect));
        let upload = y.upload("t", ("Title", ""), (&video, "video/mp4"), "private");
        assert!(matches!(upload.await.unwrap_err(), PostError::Reconnect));
    }

    #[tokio::test]
    async fn an_upload_whose_last_answer_was_lost_is_not_sent_again() {
        let (bytes, video, y, mock) = stored_video(2 * KIB_256 + 7).await;
        // YouTube stored the whole last chunk, and the answer never came.
        mock.lock().unwrap().fail = Some((3, usize::MAX));
        let id = y
            .upload("t", ("Title", ""), (&video, "video/quicktime"), "public")
            .await
            .unwrap();
        assert_eq!(id, "vid_0123456", "the status query answered the video");
        let m = mock.lock().unwrap();
        assert!(m.got == bytes);
        assert_eq!((m.chunks.len(), m.asked), (3, 1));
    }

    #[tokio::test]
    async fn an_upload_youtube_stops_taking_is_given_up() {
        let (_, video, y, mock) = stored_video(3 * KIB_256).await;
        mock.lock().unwrap().always_fail = true;
        let err = y
            .upload("t", ("Title", ""), (&video, "video/mp4"), "private")
            .await
            .unwrap_err();
        // The last bytes never went out, so nothing can have posted.
        let PostError::Failed(msg) = err else {
            panic!("not a failure")
        };
        assert_eq!(msg, "Upload: YouTube stopped taking the video. Try again.");
        assert_eq!(mock.lock().unwrap().asked, RESUMES);

        // A one-chunk video: its last bytes did go out, so it may have posted.
        let (_, video, y, mock) = stored_video(1000).await;
        mock.lock().unwrap().always_fail = true;
        let err = y
            .upload("t", ("Title", ""), (&video, "video/mp4"), "private")
            .await
            .unwrap_err();
        assert!(matches!(err, PostError::Failed(m) if m == UNCONFIRMED));
    }

    #[test]
    fn refusals_say_what_to_do() {
        let err = |status: u16, body: Value| {
            refusal(StatusCode::from_u16(status).unwrap(), &body, "Upload")
        };
        let nested = |reason: &str| {
            json!({"error": {"code": 403, "message": "No.",
            "errors": [{"reason": reason}]}})
        };
        assert!(matches!(err(401, Value::Null), PostError::Reconnect));
        assert!(matches!(
            err(403, nested("insufficientPermissions")),
            PostError::Denied
        ));
        assert!(matches!(
            err(403, nested("authError")),
            PostError::Reconnect
        ));
        assert!(matches!(
            err(
                400,
                json!({"error": "invalid_grant", "error_description": "Bad."})
            ),
            PostError::Reconnect
        ));
        match err(403, nested("quotaExceeded")) {
            PostError::Failed(m) => assert!(m.contains("daily quota"), "{m}"),
            PostError::Reconnect | PostError::Denied => panic!("quota is not a reconnect"),
        }
        match err(
            400,
            json!({"error": {"message": "Bad https://x.example/?access_token=a title"}}),
        ) {
            PostError::Failed(m) => assert_eq!(m, "Upload: Bad title"),
            PostError::Reconnect | PostError::Denied => panic!(),
        }
        match err(502, Value::Null) {
            PostError::Failed(m) => assert_eq!(m, "Upload: HTTP 502. Nothing was posted."),
            PostError::Reconnect | PostError::Denied => panic!(),
        }
    }

    #[test]
    fn a_token_needs_every_scope_asked_for() {
        let token = |scope: Option<&str>| Token {
            access_token: "t".into(),
            expires_in: 3600,
            refresh_token: None,
            scope: scope.map(str::to_owned),
        };
        assert!(token(Some(SCOPES)).has_all_scopes());
        // Order and extra scopes do not matter.
        let shuffled = "openid https://www.googleapis.com/auth/youtube.force-ssl \
                        https://www.googleapis.com/auth/youtube.upload \
                        https://www.googleapis.com/auth/youtube.readonly";
        assert!(token(Some(shuffled)).has_all_scopes());
        for missing in SCOPES.split(' ') {
            let rest: Vec<&str> = SCOPES.split(' ').filter(|s| *s != missing).collect();
            assert!(!token(Some(&rest.join(" "))).has_all_scopes(), "{missing}");
        }
        assert!(!token(Some("")).has_all_scopes());
        assert!(!token(None).has_all_scopes());
    }

    #[test]
    fn video_ids_are_plain() {
        assert!(video_id("dQw4w9WgXcQ"));
        assert!(!video_id(""));
        assert!(!video_id("a/b"));
        assert!(!video_id("a&id=b"));
        assert_eq!(watch_url("abc"), "https://www.youtube.com/watch?v=abc");
    }
}
