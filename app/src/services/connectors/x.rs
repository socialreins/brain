//! X (an account): OAuth 2.0 with PKCE as a confidential client, token refresh, the profile,
//! posting with API v2 (`POST /2/tweets`, replies for thread parts), media through the v2 chunked
//! upload (initialize, append, finalize, status) and take down. A post is text with up to four
//! images, or one GIF, or one video. Access tokens last two hours and refresh tokens are single
//! use, so renewing is done under a row lock (`http::handlers::x`). Errors carry no URL, token or
//! secret.
use std::time::Duration;

use chrono::DateTime;
use reqwest::{header::HeaderMap, Method, RequestBuilder, StatusCode, Url};
use serde::Deserialize;
use serde_json::{json, Value};

use super::bluesky::PostError;
use crate::services::media::Blob;
use crate::services::provider_apps::{Creds, Tick};

pub mod inbox;

const AUTH_URL: &str = "https://x.com/i/oauth2/authorize";
const API_URL: &str = "https://api.x.com";
/// `media` is what the v2 media upload endpoints need. X replaced the deprecated `media.write`
/// alias with `media`; existing tokens granted `media.write` still work and `has_all_scopes`
/// accepts either.
pub(crate) const SCOPES: &str = "tweet.read tweet.write users.read offline.access media";
/// Asked for too when connecting for the inbox (`?inbox=1`): read and send DMs, like, and hide
/// replies. The plain connect leaves them out, so a new X account can publish even when not every
/// permission is granted. Publishing needs none of them, so a person who unticks them still
/// connects, and an account connected without them keeps working; its inbox shows "reconnect"
/// for what needs them (`Granted`).
pub const INBOX_SCOPES: &str = "dm.read dm.write like.write tweet.moderate.write";
/// Used when X leaves `expires_in` out.
const DEFAULT_EXPIRES_IN: i64 = 7200;
/// Media status checks, each after the wait X asks for (at most `MAX_WAIT_SECS`).
const POLLS: u32 = 20;
const MAX_WAIT_SECS: u64 = 15;
/// Longest one post (uploads, video processing and the tweet) may take.
pub const PUBLISH_TIMEOUT: Duration = Duration::from_secs(420);
/// Bytes per append call, sent one after another. X takes up to 8 MB a segment; the whole request
/// stays under that. `4_000_000` brings back the smaller parts, with twice the calls and waits.
const CHUNK: usize = 7_900_000;
/// Bytes read from the store at a time.
const READ: usize = 4_000_000;
pub const IMAGE_TYPES: [&str; 3] = ["image/jpeg", "image/png", "image/webp"];
pub const GIF_TYPE: &str = "image/gif";
pub const VIDEO_TYPES: [&str; 2] = ["video/mp4", "video/quicktime"];
const MAX_IMAGE_BYTES: usize = socialreins_core::post::X_MAX_IMAGE_BYTES as usize;
const MAX_GIF_BYTES: usize = 15_000_000;
const MAX_VIDEO_BYTES: usize = 512_000_000;
/// Images a tweet may hold.
pub const MAX_IMAGES: usize = 4;

const CREDITS: &str = "X says this app is out of API credits (X bills API use by credits). Add \
                       credits in the X developer console, then publish again.";
const USAGE_CAPPED: &str = "X's usage cap for this app is reached. Raise the cap in the X \
                            developer console, or wait for it to reset.";

/// X posts all accounts together may have read for their stats in a UTC month, unless
/// `X_STATS_MONTHLY_READS` says otherwise: X bills $0.005 for each, so $5.
pub const DEFAULT_STATS_READS: i64 = 1000;

/// The X app (`X_CLIENT_ID`, `X_CLIENT_SECRET`). No `Debug`: it holds the secret.
#[derive(Clone)]
pub struct X {
    /// `(client id, client secret)`; connecting and renewing need them, calls with a live access
    /// token do not.
    app: Creds,
    /// Tests point these at a mock, and shorten `poll_every`.
    pub auth_url: String,
    pub api_url: String,
    pub poll_every: Duration,
    /// `X_POST_STATS=true`: read the numbers of published posts, which X bills. Off by default.
    pub post_stats: bool,
    /// The tick saved in the admin console: it replaces `post_stats` while set.
    stats_saved: Tick,
    /// `X_STATS_MONTHLY_READS`.
    pub stats_reads: i64,
    client: reqwest::Client,
}

pub struct Token {
    pub access_token: String,
    pub expires_in: i64,
    /// Sent by the code swap, and by a refresh unless X keeps the current one.
    pub refresh_token: Option<String>,
    /// The scopes X granted, space-separated. The user can untick some.
    pub scope: Option<String>,
}

impl Token {
    /// Whether every scope this connector asks for was granted. A token that names none counts
    /// as missing them, so the connect fails rather than breaking at the first publish.
    /// `media` and the deprecated `media.write` alias both count for media upload.
    pub fn has_all_scopes(&self) -> bool {
        let granted: Vec<&str> = self
            .scope
            .as_deref()
            .unwrap_or_default()
            .split([' ', ','])
            .collect();
        ["tweet.read", "tweet.write", "users.read", "offline.access"]
            .iter()
            .all(|s| granted.contains(s))
            && (granted.contains(&"media") || granted.contains(&"media.write"))
    }
}

#[derive(Debug, Deserialize)]
pub struct Profile {
    pub id: String,
    pub username: String,
    pub name: Option<String>,
    pub profile_image_url: Option<String>,
    /// `None`, `Basic`, `Premium` or `PremiumPlus`.
    pub subscription_type: Option<String>,
}

impl Profile {
    /// The account may post long text (25,000 weighted characters): any paid X plan.
    pub fn long_posts(&self) -> bool {
        matches!(
            self.subscription_type.as_deref(),
            Some("Basic" | "Premium" | "PremiumPlus")
        )
    }
}

/// The longest the token endpoint may take.
const TOKEN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    expires_in: Option<i64>,
    refresh_token: Option<String>,
    scope: Option<String>,
}

/// One file to post: its bytes (a video's are read from the store a chunk at a time) and type.
pub struct File<'a> {
    pub bytes: &'a Blob,
    pub content_type: &'a str,
    /// The image's alt text; empty for none.
    pub alt: &'a str,
}

fn failed(msg: impl Into<String>) -> PostError {
    PostError::Failed(msg.into())
}

/// X's own words for a refused call, without links, cut short.
fn reason(body: &Value, status: StatusCode) -> String {
    let msg = body["detail"]
        .as_str()
        .or(body["errors"][0]["message"].as_str())
        .or(body["error_description"].as_str())
        .or(body["title"].as_str())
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

/// Whether X says the app has no credits left: 402, or an error whose type, title or detail
/// speaks of credits (e.g. `CreditsDepleted`).
fn out_of_credits(status: StatusCode, body: &Value) -> bool {
    let said = ["type", "title", "detail"]
        .iter()
        .filter_map(|k| body[*k].as_str())
        .any(|s| s.to_ascii_lowercase().contains("credit"));
    status == StatusCode::PAYMENT_REQUIRED || said
}

/// What a refused API call says to the user: out of credits, the usage cap, the rate limit with
/// when it resets (X sends `x-rate-limit-reset` as Unix seconds), or X's reason.
fn describe(status: StatusCode, headers: &HeaderMap, body: &Value) -> String {
    if out_of_credits(status, body) {
        return CREDITS.into();
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        if body["type"]
            .as_str()
            .is_some_and(|t| t.ends_with("usage-capped"))
        {
            return USAGE_CAPPED.into();
        }
        let reset = headers
            .get("x-rate-limit-reset")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<i64>().ok())
            .and_then(|s| DateTime::from_timestamp(s, 0));
        let msg = match reset {
            Some(at) => format!(
                "X rate limit reached; it resets at {} UTC.",
                at.format("%Y-%m-%d %H:%M")
            ),
            None => "X rate limit reached.".into(),
        };
        return super::unsent(msg, true);
    }
    reason(body, status)
}

/// What a refused call means. On the token endpoint a 400 is a refused code or refresh token
/// (`Reconnect`) and a 401 is the app's own client secret (a plain failure); on the API a 401 is
/// a dead or revoked token (`Reconnect`). Anything else is `Failed` with `step` and X's reason.
fn refusal(
    status: StatusCode,
    headers: &HeaderMap,
    body: &Value,
    step: &str,
    token_endpoint: bool,
) -> PostError {
    let dead = if token_endpoint {
        status == StatusCode::BAD_REQUEST
    } else {
        status == StatusCode::UNAUTHORIZED
    };
    if dead {
        return PostError::Reconnect;
    }
    failed(super::answered(
        format!("{step}: {}", describe(status, headers, body)),
        step,
        status,
        false,
    ))
}

/// A numeric id (tweet or media) as one path segment. Only plain ids pass.
fn plain_id(id: &str) -> Option<&str> {
    (!id.is_empty() && id.len() <= 40 && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

/// The public link to a post. A handle that is not a plain X username is left out: `/i/status`
/// works without one.
pub fn status_url(handle: Option<&str>, id: &str) -> String {
    let user = handle
        .filter(|h| !h.is_empty() && h.len() <= 15)
        .filter(|h| h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .unwrap_or("i");
    format!("https://x.com/{user}/status/{id}")
}

/// What goes before and after the file's bytes in the `multipart/form-data` body of an append call.
fn framing(boundary: &str, index: usize) -> (String, String) {
    let head = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"segment_index\"\r\n\r\n{index}\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"media\"; filename=\"chunk\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n"
    );
    (head, format!("\r\n--{boundary}--\r\n"))
}

/// The append call's body for the bytes `range` of `file` as segment `index`, and its content
/// type. Read `READ` bytes at a time into the body itself, so little more than the part is held.
async fn segment(
    file: &Blob,
    index: usize,
    range: std::ops::Range<u64>,
) -> Result<(String, Vec<u8>), PostError> {
    let boundary = format!("srx{}", uuid::Uuid::now_v7().simple());
    let (head, tail) = framing(&boundary, index);
    let len = (range.end - range.start) as usize;
    let mut body = Vec::with_capacity(head.len() + len + tail.len());
    body.extend_from_slice(head.as_bytes());
    for at in range.clone().step_by(READ) {
        let end = (at + READ as u64).min(range.end);
        body.extend_from_slice(&file.range(at..end).await?);
    }
    body.extend_from_slice(tail.as_bytes());
    Ok((format!("multipart/form-data; boundary={boundary}"), body))
}

impl X {
    pub fn new(app: Option<(String, String)>) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(120))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("SocialReins")
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        Ok(Self {
            app: Creds::new(app),
            auth_url: AUTH_URL.into(),
            api_url: API_URL.into(),
            poll_every: Duration::from_secs(1),
            post_stats: false,
            stats_saved: Tick::new(None),
            stats_reads: DEFAULT_STATS_READS,
            client,
        })
    }

    /// The credentials' cell, shared with `ProviderApps`, which swaps it when an admin saves them.
    pub fn app_cell(&self) -> Creds {
        self.app.clone()
    }

    /// Whether post stats are read: the tick saved in the console, else `X_POST_STATS`.
    pub fn post_stats(&self) -> bool {
        self.stats_saved.get().unwrap_or(self.post_stats)
    }

    /// The saved tick's cell, shared with `ProviderApps`.
    pub fn post_stats_cell(&self) -> Tick {
        self.stats_saved.clone()
    }

    /// Whether the client id and secret are set, so accounts can be connected.
    pub fn configured(&self) -> bool {
        self.app.get().is_some()
    }

    /// Where `GET /connections/x/redirect` sends the browser; `None` when not configured.
    /// `challenge` is the S256 challenge of the verifier the caller keeps.
    pub fn authorize_url(
        &self,
        redirect_uri: &str,
        state: &str,
        challenge: &str,
        inbox: bool,
    ) -> Option<String> {
        let (id, _) = self.app.get()?;
        let params = [
            ("response_type", "code"),
            ("client_id", id.as_str()),
            ("redirect_uri", redirect_uri),
            (
                "scope",
                &*if inbox {
                    format!("{SCOPES} {INBOX_SCOPES}")
                } else {
                    SCOPES.to_owned()
                },
            ),
            ("state", state),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
        ];
        Url::parse_with_params(&self.auth_url, params)
            .ok()
            .map(String::from)
    }

    /// Sends a call and returns X's answer whatever its status; only a failure to reach X is an
    /// error.
    async fn call(
        &self,
        req: RequestBuilder,
        step: &str,
    ) -> Result<(StatusCode, HeaderMap, Value), PostError> {
        let res = req.send().await.map_err(|e| {
            let sure = crate::services::connectors::never_sent(&e);
            tracing::warn!(error = %e.without_url(), step, "x call failed");
            let msg = format!("{step}: X could not be reached.");
            failed(super::unsent(msg, sure))
        })?;
        let status = res.status();
        let headers = res.headers().clone();
        let body: Value = res.json().await.unwrap_or(Value::Null);
        Ok((status, headers, body))
    }

    /// `call`, with a refusal turned into its error (see `refusal`).
    async fn send(
        &self,
        req: RequestBuilder,
        step: &str,
        token_endpoint: bool,
    ) -> Result<Value, PostError> {
        let (status, headers, body) = self.call(req, step).await?;
        if status.is_success() {
            return Ok(body);
        }
        Err(refusal(status, &headers, &body, step, token_endpoint))
    }

    fn api(&self, method: Method, path: &str, token: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.api_url))
            .bearer_auth(token)
    }

    async fn token(&self, form: &[(&str, &str)], step: &str) -> Result<Token, PostError> {
        let Some((id, secret)) = self.app.get() else {
            return Err(failed("X is not set up."));
        };
        let req = self
            .client
            .post(format!("{}/2/oauth2/token", self.api_url))
            .basic_auth(id, Some(secret))
            .form(form)
            // The token call holds the account's row lock (`http::handlers::x::renew`): not the
            // client's 120 seconds.
            .timeout(TOKEN_TIMEOUT);
        let body = self.send(req, step, true).await?;
        let t: TokenAnswer = serde_json::from_value(body)
            .map_err(|_| failed(format!("{step}: X sent no token.")))?;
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

    /// Swaps an authorization code (and the PKCE `verifier` of its attempt) for a token.
    pub async fn exchange(
        &self,
        code: &str,
        redirect_uri: &str,
        verifier: &str,
    ) -> Result<Token, PostError> {
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
        ];
        self.token(&form, "Code").await
    }

    /// Spends a refresh token. It is single use: the caller must save the new one it gets (and
    /// keep the old when none comes) before anything else can spend the old.
    pub async fn refresh(&self, refresh_token: &str) -> Result<Token, PostError> {
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ];
        self.token(&form, "Refresh").await
    }

    /// The signed-in account.
    pub async fn me(&self, access_token: &str) -> Result<Profile, PostError> {
        let req = self.api(Method::GET, "/2/users/me", access_token).query(&[(
            "user.fields",
            "profile_image_url,username,name,subscription_type",
        )]);
        let body = self.send(req, "Profile", false).await?;
        let me: Profile = serde_json::from_value(body["data"].clone())
            .map_err(|_| failed("Profile: X did not say who signed in."))?;
        if plain_id(&me.id).is_none() || me.username.is_empty() {
            return Err(failed("Profile: X did not say who signed in."));
        }
        Ok(me)
    }

    /// Posts a tweet: text and up to four images, or one GIF, or one video, as a reply to
    /// `reply_to` when given. Returns the tweet's id. Nothing is retried.
    pub async fn publish_post(
        &self,
        token: &str,
        text: &str,
        media: &[File<'_>],
        reply_to: Option<&str>,
    ) -> Result<String, PostError> {
        let gifs = media.iter().filter(|m| m.content_type == GIF_TYPE).count();
        let videos = media
            .iter()
            .filter(|m| VIDEO_TYPES.contains(&m.content_type))
            .count();
        if media.len() > MAX_IMAGES || ((gifs > 0 || videos > 0) && media.len() > 1) {
            return Err(failed(
                "X takes up to 4 images, or one GIF, or one video, but not a mix.",
            ));
        }
        let mut ids = Vec::new();
        for (i, m) in media.iter().enumerate() {
            let id = self.upload(token, m).await.map_err(super::before_post)?;
            // The tweet is not made yet, and a refusal only costs the description.
            if !m.alt.is_empty() && !VIDEO_TYPES.contains(&m.content_type) {
                if let Err(e) = self.describe(token, &id, m.alt).await {
                    super::alt_note(i + 1, &e);
                }
            }
            ids.push(id);
        }
        let mut body = json!({});
        if !text.is_empty() {
            body["text"] = json!(text);
        }
        if !ids.is_empty() {
            body["media"] = json!({"media_ids": ids});
        }
        if let Some(parent) = reply_to {
            body["reply"] = json!({"in_reply_to_tweet_id": parent});
        }
        let req = self.api(Method::POST, "/2/tweets", token).json(&body);
        let answer = self.send(req, "Publish", false).await?;
        answer["data"]["id"]
            .as_str()
            .and_then(plain_id)
            .map(str::to_owned)
            .ok_or_else(|| failed(super::in_doubt("Publish: X sent no post id.")))
    }

    /// Sets the alt text of an uploaded image (`POST /2/media/metadata`, up to 1000 characters).
    async fn describe(&self, token: &str, id: &str, alt: &str) -> Result<(), PostError> {
        let body = json!({"id": id, "metadata": {"alt_text": {"text": alt}}});
        let req = self
            .api(Method::POST, "/2/media/metadata", token)
            .json(&body);
        self.send(req, "Alt text", false).await.map(|_| ())
    }

    /// Uploads one file in chunks and waits until X has processed it. Returns the media id.
    async fn upload(&self, token: &str, file: &File<'_>) -> Result<String, PostError> {
        let (category, max) = match file.content_type {
            t if IMAGE_TYPES.contains(&t) => ("tweet_image", MAX_IMAGE_BYTES),
            GIF_TYPE => ("tweet_gif", MAX_GIF_BYTES),
            t if VIDEO_TYPES.contains(&t) => ("tweet_video", MAX_VIDEO_BYTES),
            _ => {
                return Err(failed(
                    "Upload: X takes JPEG, PNG, WebP and GIF images and MP4 or MOV videos.",
                ))
            }
        };
        let len = file.bytes.len();
        if len > max as u64 {
            let mb = max / 1_000_000;
            return Err(failed(format!(
                "Upload: the file is over {mb} MB, X's limit."
            )));
        }
        let init = json!({
            "media_type": file.content_type,
            "total_bytes": len,
            "media_category": category,
        });
        let req = self
            .api(Method::POST, "/2/media/upload/initialize", token)
            .json(&init);
        let answer = self.send(req, "Upload", false).await?;
        let Some(id) = answer["data"]["id"].as_str().and_then(plain_id) else {
            return Err(failed("Upload: X sent no media id."));
        };
        // One part is held at a time.
        for (i, at) in (0..len).step_by(CHUNK).enumerate() {
            let end = (at + CHUNK as u64).min(len);
            let (content_type, body) = segment(file.bytes, i, at..end).await?;
            let req = self
                .api(Method::POST, &format!("/2/media/upload/{id}/append"), token)
                .header("Content-Type", content_type)
                .body(body);
            self.send(req, "Upload", false).await?;
        }
        let req = self.api(
            Method::POST,
            &format!("/2/media/upload/{id}/finalize"),
            token,
        );
        let answer = self.send(req, "Upload", false).await?;
        // A video is the tweet's only file and is read from the store, so its wait needs no
        // publish place (`connectors::idle`). A GIF or an image is held in memory for each
        // target, and the places bound how many are.
        let video = category == "tweet_video";
        self.processed(id, token, &answer["data"]["processing_info"], video)
            .await?;
        Ok(id.to_owned())
    }

    /// Waits until X has processed the media; no `processing_info` means it is ready. The wait
    /// for a `video` holds no publish place.
    async fn processed(
        &self,
        id: &str,
        token: &str,
        first: &Value,
        video: bool,
    ) -> Result<(), PostError> {
        let mut info = first.clone();
        // X names each wait itself (at most `MAX_WAIT_SECS`), so a large video gets three more
        // checks for each one another platform gets.
        for _ in 0..POLLS + 3 * super::extra_polls() {
            match info["state"].as_str() {
                None | Some("succeeded") => return Ok(()),
                Some("failed") => {
                    let why = info["error"]["message"].as_str().unwrap_or("failed");
                    let why: String = why.chars().take(200).collect();
                    return Err(failed(format!("X could not process the media: {why}")));
                }
                _ => {}
            }
            let asked = info["check_after_secs"].as_u64().unwrap_or(1);
            let wait = Duration::from_secs(asked.min(MAX_WAIT_SECS)).max(self.poll_every);
            let wait = wait.min(Duration::from_secs(MAX_WAIT_SECS));
            if video {
                super::idle(wait).await;
            } else {
                tokio::time::sleep(wait).await;
            }
            let req = self
                .api(Method::GET, "/2/media/upload", token)
                .query(&[("command", "STATUS"), ("media_id", id)]);
            let answer = self.send(req, "Status", false).await?;
            info = answer["data"]["processing_info"].clone();
        }
        Err(failed("X did not finish processing the media in time."))
    }

    /// The `public_metrics` of the posts `ids` (at most 100), by id. One X does not show is left
    /// out. X bills each post it returns, so only `metrics` calls this, within its limits.
    pub async fn statistics(
        &self,
        token: &str,
        ids: &[&str],
    ) -> Result<Vec<(String, Value)>, PostError> {
        let ids: Vec<&str> = ids.iter().filter_map(|id| plain_id(id)).collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let req = self.api(Method::GET, "/2/tweets", token).query(&[
            ("ids", ids.join(",").as_str()),
            ("tweet.fields", "public_metrics"),
        ]);
        let body = super::whole(self.send(req, "Statistics", false).await?, "Statistics")?;
        Ok(body["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| Some((p["id"].as_str()?.to_owned(), p["public_metrics"].clone())))
            .collect())
    }

    /// Reposts the tweet `id` as the user `user` (`tweet.write`). Never a quote: that left the
    /// self-serve API, and a post with a link is billed far higher.
    pub async fn repost(&self, token: &str, user: &str, id: &str) -> Result<(), PostError> {
        let (Some(user), Some(id)) = (plain_id(user), plain_id(id)) else {
            return Err(failed("This is not an X post id."));
        };
        let req = self
            .api(Method::POST, &format!("/2/users/{user}/retweets"), token)
            .json(&json!({ "tweet_id": id }));
        let body = self.send(req, "Post", false).await?;
        if body["data"]["retweeted"].as_bool() == Some(true) {
            Ok(())
        } else {
            Err(failed(super::in_doubt(
                "Post: X did not confirm the repost.",
            )))
        }
    }

    /// Undoes the user's repost of the tweet `id`; the tweet is not touched.
    pub async fn unrepost(&self, token: &str, user: &str, id: &str) -> Result<(), PostError> {
        let (Some(user), Some(id)) = (plain_id(user), plain_id(id)) else {
            return Err(failed("This is not an X post id."));
        };
        let path = format!("/2/users/{user}/retweets/{id}");
        let req = self.api(Method::DELETE, &path, token);
        let (status, headers, body) = self.call(req, "Delete").await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(());
        }
        if !status.is_success() {
            return Err(refusal(status, &headers, &body, "Delete", false));
        }
        if body["data"]["retweeted"].as_bool() == Some(false) {
            Ok(())
        } else {
            Err(failed("Delete: X did not undo the repost."))
        }
    }

    /// Takes a tweet down (`tweet.write`). A tweet already gone counts as down.
    pub async fn delete_post(&self, token: &str, id: &str) -> Result<(), PostError> {
        let Some(id) = plain_id(id) else {
            return Err(failed("This is not an X post id."));
        };
        let req = self.api(Method::DELETE, &format!("/2/tweets/{id}"), token);
        let (status, headers, body) = self.call(req, "Delete").await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(());
        }
        if !status.is_success() {
            return Err(refusal(status, &headers, &body, "Delete", false));
        }
        if body["data"]["deleted"].as_bool() == Some(true) {
            Ok(())
        } else {
            Err(failed("Delete: X did not delete the post."))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(reset: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(r) = reset {
            h.insert("x-rate-limit-reset", r.parse().unwrap());
        }
        h
    }

    #[test]
    fn the_authorize_url_carries_pkce_the_scopes_and_state() {
        let x = X::new(Some(("app".into(), "secret".into()))).unwrap();
        let url = x
            .authorize_url(
                "https://api.example/connect/x/callback",
                "st",
                "chal",
                false,
            )
            .unwrap();
        let parsed = Url::parse(&url).unwrap();
        let q: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(parsed.host_str(), Some("x.com"));
        assert_eq!(parsed.path(), "/i/oauth2/authorize");
        assert_eq!(q["client_id"], "app");
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["state"], "st");
        assert_eq!(q["code_challenge"], "chal");
        assert_eq!(q["code_challenge_method"], "S256");
        // Publishing alone asks for the new `media` scope, not the deprecated `media.write` alias.
        assert_eq!(
            q["scope"],
            "tweet.read tweet.write users.read offline.access media"
        );
        let with = x
            .authorize_url("https://api.example/connect/x/callback", "st", "chal", true)
            .unwrap();
        let with: std::collections::HashMap<_, _> = Url::parse(&with)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        assert_eq!(
            with["scope"],
            "tweet.read tweet.write users.read offline.access media dm.read dm.write \
             like.write tweet.moderate.write"
        );
        assert!(!url.contains("secret"));
        assert!(X::new(None)
            .unwrap()
            .authorize_url("https://x", "st", "c", false)
            .is_none());
    }

    #[test]
    fn every_scope_must_be_granted() {
        let t = |scope: Option<&str>| Token {
            access_token: String::new(),
            expires_in: 1,
            refresh_token: None,
            scope: scope.map(str::to_owned),
        };
        assert!(t(Some(SCOPES)).has_all_scopes());
        // X replaced media.write with media; tokens granted the old alias still count.
        assert!(t(Some(
            "media offline.access users.read tweet.write tweet.read"
        ))
        .has_all_scopes());
        assert!(t(Some(
            "media.write offline.access users.read tweet.write tweet.read"
        ))
        .has_all_scopes());
        assert!(!t(Some("tweet.read tweet.write users.read offline.access")).has_all_scopes());
        assert!(!t(Some("tweet.read tweet.write users.read media")).has_all_scopes());
        assert!(!t(Some(
            "tweet.read tweet.write users.read offline.access like.write"
        ))
        .has_all_scopes());
        assert!(!t(None).has_all_scopes());
    }

    #[test]
    fn ids_and_links_are_plain() {
        assert_eq!(plain_id("1846987139428636"), Some("1846987139428636"));
        assert_eq!(plain_id(""), None);
        assert_eq!(plain_id("12/../x"), None);
        assert_eq!(plain_id("12a"), None);
        assert_eq!(
            status_url(Some("ann_lee"), "123"),
            "https://x.com/ann_lee/status/123"
        );
        assert_eq!(status_url(None, "123"), "https://x.com/i/status/123");
        assert_eq!(status_url(Some("a/b"), "1"), "https://x.com/i/status/1");
    }

    /// A large file goes up in few parts, one after another, each a request X takes (8 MB). A part
    /// X refuses, or never answers, ends the upload: no other part, no finalize and no post.
    #[tokio::test]
    async fn a_video_goes_up_in_few_parts_in_order_and_a_failed_one_ends_it() {
        use axum::{extract::Path, http::StatusCode, routing, Json, Router};
        use std::sync::{Arc, Mutex};

        type Seen = Arc<Mutex<Vec<(String, bytes::Bytes)>>>;
        let (parts, ends) = (Seen::default(), Arc::new(Mutex::new(Vec::new())));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (seen, done, posted) = (parts.clone(), ends.clone(), ends.clone());
        let id = || Json(json!({"data": {"id": "7"}}));
        let app = Router::new()
            .route(
                "/2/media/upload/initialize",
                routing::post(move || async move { id() }),
            )
            .route(
                "/2/media/upload/{id}/append",
                routing::post(
                    move |h: HeaderMap, Path(_): Path<String>, body: bytes::Bytes| async move {
                        let kind = h["content-type"].to_str().unwrap().to_owned();
                        let nth = {
                            let mut seen = seen.lock().unwrap();
                            seen.push((kind, body));
                            seen.len()
                        };
                        // The first upload is taken, the second is refused at its second part,
                        // the third gets no answer (the clock then jumps to the call's limit).
                        match nth {
                            5 => StatusCode::BAD_GATEWAY,
                            6 => {
                                tokio::time::pause();
                                std::future::pending().await
                            }
                            _ => StatusCode::NO_CONTENT,
                        }
                    },
                )
                .layer(axum::extract::DefaultBodyLimit::max(8_000_000)),
            )
            .route(
                "/2/media/upload/{id}/finalize",
                routing::post(move |Path(_): Path<String>| async move {
                    done.lock().unwrap().push("finalize");
                    id()
                }),
            )
            .route(
                "/2/tweets",
                routing::post(move || async move {
                    posted.lock().unwrap().push("post");
                    id()
                }),
            );
        crate::http::task::spawn(async move { axum::serve(listener, app).await });
        let mut x = X::new(None).unwrap();
        x.api_url = base;

        let file: Vec<u8> = (0..16_000_001u32).map(|i| (i / 251) as u8).collect();
        let bytes = Blob::Held(file.clone().into());
        let post = async || {
            let video = File {
                bytes: &bytes,
                content_type: "video/mp4",
                alt: "",
            };
            x.publish_post("tok", "Hi", &[video], None).await
        };
        assert_eq!(post().await.ok().as_deref(), Some("7"));
        assert_eq!(*ends.lock().unwrap(), ["finalize", "post"]);
        {
            let seen = parts.lock().unwrap();
            assert_eq!(seen.len(), 3, "16 MB must take three parts");
            let mut sent = Vec::new();
            for (i, (kind, body)) in seen.iter().enumerate() {
                let boundary = kind.split("boundary=").nth(1).unwrap();
                let (head, tail) = framing(boundary, i);
                assert!(body.starts_with(head.as_bytes()), "part {i}");
                assert!(body.ends_with(tail.as_bytes()), "part {i}");
                sent.extend_from_slice(&body[head.len()..body.len() - tail.len()]);
            }
            assert!(sent == file, "the bytes changed on the way");
        }
        for tried in [5, 6] {
            let Err(PostError::Failed(why)) = post().await else {
                panic!("a failed part must fail the post");
            };
            assert!(why.ends_with(super::super::UNSENT), "{why}");
            assert_eq!(parts.lock().unwrap().len(), tried, "a part after a failed");
            assert_eq!(*ends.lock().unwrap(), ["finalize", "post"]);
        }
    }

    #[test]
    fn refusals_say_what_to_do() {
        let none = Value::Null;
        // The API: a 401 is a dead token; the token endpoint: a 400 is a refused grant.
        let api = |s: u16, b: &Value| {
            refusal(
                StatusCode::from_u16(s).unwrap(),
                &headers(None),
                b,
                "Publish",
                false,
            )
        };
        let tok = |s: u16, b: &Value| {
            refusal(
                StatusCode::from_u16(s).unwrap(),
                &headers(None),
                b,
                "Refresh",
                true,
            )
        };
        assert_eq!(api(401, &none), PostError::Reconnect);
        assert_eq!(tok(400, &none), PostError::Reconnect);
        assert!(matches!(tok(401, &none), PostError::Failed(_)));
        assert!(matches!(api(400, &none), PostError::Failed(_)));

        // Credits: 402, or any status whose error speaks of credits.
        for b in [
            none.clone(),
            json!({"title": "CreditsDepleted", "detail": "No credits."}),
        ] {
            assert_eq!(
                api(402, &b),
                PostError::Failed(format!("Publish: {CREDITS}"))
            );
        }
        let credits = json!({"type": "https://api.x.com/2/problems/credits", "detail": "x"});
        assert_eq!(
            api(403, &credits),
            PostError::Failed(format!("Publish: {CREDITS}"))
        );

        // A plain 403 keeps X's reason, links cut.
        let dup = json!({"detail": "You are not allowed to create a Tweet with duplicate content. https://x.example/?access_token=a"});
        assert_eq!(
            api(403, &dup),
            PostError::Failed(
                "Publish: You are not allowed to create a Tweet with duplicate content.".into()
            )
        );
    }

    #[test]
    fn a_rate_limit_names_when_it_resets() {
        let busy = json!({"title": "Too Many Requests"});
        // 2026-11-04 12:30:00 UTC.
        let said = describe(
            StatusCode::TOO_MANY_REQUESTS,
            &headers(Some("1793795400")),
            &busy,
        );
        assert_eq!(
            said,
            "X rate limit reached; it resets at 2026-11-04 12:30 UTC. Nothing was posted."
        );
        assert_eq!(
            describe(StatusCode::TOO_MANY_REQUESTS, &headers(None), &busy),
            "X rate limit reached. Nothing was posted."
        );
        let capped = json!({"type": "https://api.x.com/2/problems/usage-capped"});
        assert_eq!(
            describe(StatusCode::TOO_MANY_REQUESTS, &headers(Some("1")), &capped),
            USAGE_CAPPED
        );
    }

    #[tokio::test]
    async fn a_body_part_is_framed_with_its_boundary() {
        let file = Blob::Held(bytes::Bytes::from_static(b"ab\x00\x01data"));
        let (content_type, body) = segment(&file, 2, 2..8).await.unwrap();
        let boundary = content_type.split("boundary=").nth(1).unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.starts_with(&format!("--{boundary}\r\n")));
        assert!(text.contains("name=\"segment_index\"\r\n\r\n2\r\n"));
        assert!(text.contains("name=\"media\"; filename=\"chunk\""));
        assert!(text.ends_with(&format!("\r\n\r\n\x00\x01data\r\n--{boundary}--\r\n")));
    }
}
