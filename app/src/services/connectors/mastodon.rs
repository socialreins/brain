//! Mastodon (an account on any server): the server check
//! (`/api/v2/instance`), registering SocialReins as an app on a server, the OAuth code swap with
//! PKCE, the account, posting a status with up to 4 images or one video, reading one back for its
//! counts, or deleting one.
//!
//! A server is named by the user, so every call goes through `PublicOnly`: a name that resolves to
//! a private, loopback or reserved address is refused, and the connection goes to exactly the
//! checked addresses (no DNS rebinding), with redirects off. Answers are read up to 1 MB. Tokens
//! do not expire. Errors carry no URL, token or secret.
use std::{sync::Arc, time::Duration};

use reqwest::{multipart, RequestBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use socialreins_core::post;
use utoipa::ToSchema;

use super::bluesky::{PostError, PublicOnly};
use crate::services::media::Blob;

/// Asked for when the app is registered and at every connect: posting, uploading media, reading
/// the account (`profile`, Mastodon 4.3 and later), the statuses it posted, and its notifications
/// for the inbox. A server's app is registered again when this changes (`mastodon_apps.scopes`),
/// and an account keeps what it was connected with until it is connected again.
pub const SCOPES: &str = "profile write:statuses write:media read:statuses read:notifications";
/// What a rate limited call says.
pub const RATE_LIMITED: &str =
    "The Mastodon server is limiting this account or SocialReins for now. Try again in a little while.";
/// Notifications asked for in one page.
pub const PAGE: usize = 40;

/// Which page of notifications to read: the newest, what is just older than one, or what is
/// immediately newer than one.
pub enum Page<'a> {
    Newest,
    Before(&'a str),
    After(&'a str),
}
/// The name and site the server shows on its consent page.
const CLIENT_NAME: &str = "SocialReins";
const WEBSITE: &str = "https://socialreins.com";
/// Longest one status (uploads, processing, the status itself) may take.
pub const PUBLISH_TIMEOUT: Duration = Duration::from_secs(300);
/// How long to wait for the server to process an uploaded video before giving up.
const POLL_FOR: Duration = Duration::from_secs(180);
/// The longest one upload request may take, whatever its size (`publish::PUBLISH_LIMIT`).
const UPLOAD_MAX: Duration = Duration::from_secs(14 * 60);
/// The most bytes of an answer read: enough for any instance description or status.
const MAX_BODY: usize = 1024 * 1024;
/// The longest server name (a DNS name).
const MAX_HOST: usize = 253;
/// The media types a status takes (`post::check_media_facts` says the same at save).
pub const MEDIA_TYPES: [&str; 6] = [
    "image/jpeg",
    "image/png",
    "image/webp",
    "image/gif",
    "video/mp4",
    "video/quicktime",
];

/// A server's own limits for a status, from its `/api/v2/instance` configuration. Kept on the
/// account as `meta.limits`; a server that leaves one out has Mastodon's default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Limits {
    /// Characters a status may have (a link counts 23).
    pub max_characters: u64,
    /// Media a status may carry.
    pub max_media_attachments: u64,
    /// Bytes of one image.
    pub image_size_limit: u64,
    /// Bytes of one video.
    pub video_size_limit: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_characters: post::MASTODON_MAX_CHARS as u64,
            max_media_attachments: post::MASTODON_MAX_MEDIA as u64,
            image_size_limit: post::MASTODON_MAX_IMAGE_BYTES,
            video_size_limit: post::MASTODON_MAX_VIDEO_BYTES,
        }
    }
}

impl Limits {
    /// The limits in an instance answer, Mastodon's default for any missing or zero.
    fn of(instance: &Value) -> Self {
        let c = &instance["configuration"];
        let n = |v: &Value, d: u64| v.as_u64().filter(|n| *n > 0).unwrap_or(d);
        let d = Self::default();
        Self {
            max_characters: n(&c["statuses"]["max_characters"], d.max_characters),
            max_media_attachments: n(
                &c["statuses"]["max_media_attachments"],
                d.max_media_attachments,
            ),
            image_size_limit: n(
                &c["media_attachments"]["image_size_limit"],
                d.image_size_limit,
            ),
            video_size_limit: n(
                &c["media_attachments"]["video_size_limit"],
                d.video_size_limit,
            ),
        }
    }

    /// The limits kept on an account, Mastodon's default when there are none.
    pub fn from_meta(meta: &Value) -> Self {
        serde_json::from_value(meta["limits"].clone()).unwrap_or_default()
    }
}

/// Why a server cannot be connected.
#[derive(Debug, PartialEq, Eq)]
pub enum CheckError {
    /// The name has no public address.
    NotPublic,
    /// No answer, or one that was not a success.
    Unreachable,
    /// It answered, but not as Mastodon does.
    NotMastodon,
}

impl CheckError {
    /// The `connect_error` the web app is sent back with.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotPublic => "invalid_host",
            Self::Unreachable => "mastodon_unreachable",
            Self::NotMastodon => "not_mastodon",
        }
    }
}

/// The account that consented.
#[derive(Debug, PartialEq, Eq)]
pub struct Profile {
    pub id: String,
    pub username: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
}

/// The server name the user typed, normalised: lower case, its IDNA (punycode) form, no scheme,
/// path, query, port or userinfo, no trailing dot. `https://Mastodon.Social/@ann` and
/// `@ann@mastodon.social` both give `mastodon.social`. `None` for anything that is not a public
/// DNS name: an address literal, `localhost`, a name without a dot, a port or credentials.
pub fn host(raw: &str) -> Option<String> {
    let mut h = raw.trim();
    // A handle: `@user@host`.
    if let Some(rest) = h.strip_prefix('@') {
        h = rest.split_once('@')?.1;
    }
    for scheme in ["https://", "http://"] {
        if h.get(..scheme.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(scheme))
        {
            h = &h[scheme.len()..];
            break;
        }
    }
    let h = h.split(['/', '?', '#']).next().unwrap_or_default();
    // A port, an IPv6 literal, userinfo or anything else a name cannot hold.
    let odd = |c: char| c.is_whitespace() || c.is_control() || ":@[]\\%".contains(c);
    if h.is_empty() || h.contains(odd) {
        return None;
    }
    let url = Url::parse(&format!("https://{h}/")).ok()?;
    // `None` for an address literal.
    let name = url.domain()?.trim_end_matches('.').to_ascii_lowercase();
    let labels_ok = name
        .split('.')
        .all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-'));
    let public = crate::services::webhooks::public_url(&url, false);
    (name.contains('.') && name.len() <= MAX_HOST && labels_ok && public).then_some(name)
}

/// Whether `id` is a Mastodon id (status or media): digits, at most 32 of them.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_digit())
}

fn failed(msg: impl Into<String>) -> PostError {
    PostError::Failed(msg.into())
}

/// The server's own words for a refused call (`error`, then `error_description`), without
/// links, cut short.
fn reason(body: &Value, status: StatusCode) -> String {
    let msg = body["error_description"]
        .as_str()
        .or_else(|| body["error"].as_str())
        .unwrap_or_default();
    let words: Vec<&str> = msg
        .split_whitespace()
        .filter(|w| !w.contains("://"))
        .collect();
    let msg: String = words.join(" ").chars().take(200).collect();
    if msg.is_empty() {
        format!("HTTP {}", status.as_u16())
    } else {
        msg
    }
}

/// What a refused call means: a dead token is `Reconnect`, a missing scope `Denied`, a rate
/// limit says so (nothing was posted), a refused status says the server's reason, anything else
/// is `Failed` with `step` and the server's reason.
fn refusal(status: StatusCode, body: &Value, step: &str) -> PostError {
    let msg = reason(body, status);
    match status.as_u16() {
        401 => PostError::Reconnect,
        403 if msg.to_ascii_lowercase().contains("scope") => PostError::Denied,
        422 => failed(format!("{step}: the Mastodon server refused it: {msg}")),
        429 => failed(super::unsent(RATE_LIMITED.into(), true)),
        _ => failed(super::answered(
            format!("{step}: {msg}"),
            step,
            status,
            false,
        )),
    }
}

/// The body of an answer as JSON, read up to `MAX_BODY`; `Null` when it is not JSON or too large.
async fn json_body(mut res: reqwest::Response) -> Value {
    if res.content_length().is_some_and(|n| n > MAX_BODY as u64) {
        return Value::Null;
    }
    let mut buf = Vec::new();
    loop {
        match res.chunk().await {
            Ok(Some(chunk)) if buf.len() + chunk.len() <= MAX_BODY => {
                buf.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            _ => return Value::Null,
        }
    }
    serde_json::from_slice(&buf).unwrap_or(Value::Null)
}

/// The Mastodon client. No app credentials of its own: each server's are in `mastodon_apps`.
#[derive(Clone)]
pub struct Mastodon {
    client: reqwest::Client,
    /// Tests only, never read from the environment: the origin (`http://127.0.0.1:4010`) every
    /// server is reached at, so one mock answers for any host.
    pub test_origin: Option<String>,
    /// How often an uploaded file is asked about, and for how long; tests shorten them.
    pub poll_every: Duration,
    pub poll_for: Duration,
}

impl Mastodon {
    pub fn new() -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(Arc::new(PublicOnly))
            .user_agent("SocialReins")
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        Ok(Self {
            client,
            test_origin: None,
            poll_every: Duration::from_secs(2),
            poll_for: POLL_FOR,
        })
    }

    /// Where the API of `host` is: `https://<host>`.
    fn base(&self, host: &str) -> String {
        self.test_origin
            .clone()
            .unwrap_or_else(|| format!("https://{host}"))
    }

    fn url(&self, host: &str, path: &str) -> String {
        format!("{}{path}", self.base(host))
    }

    /// Sends a call and gives its status and JSON body. Only a call that never got an answer is
    /// an error.
    async fn raw(&self, req: RequestBuilder, step: &str) -> Result<(StatusCode, Value), PostError> {
        let res = req.send().await.map_err(|e| {
            let sure = super::never_sent(&e);
            tracing::warn!(error = %e.without_url(), step, "mastodon call failed");
            let msg = format!("{step}: the Mastodon server could not be reached.");
            failed(super::unsent(msg, sure))
        })?;
        let status = res.status();
        Ok((status, json_body(res).await))
    }

    /// `raw`, with anything not 2xx turned into its `refusal`; the body of the answer.
    async fn send(&self, req: RequestBuilder, step: &str) -> Result<Value, PostError> {
        let (status, body) = self.raw(req, step).await?;
        if status.is_success() {
            return Ok(body);
        }
        tracing::warn!(
            step,
            status = status.as_u16(),
            "mastodon server refused a call"
        );
        Err(refusal(status, &body, step))
    }

    /// Checks that `host` (already normalised by [`host`]) is a Mastodon server on a public
    /// address, and reads its limits.
    pub async fn instance(&self, host: &str) -> Result<Limits, CheckError> {
        let res = self
            .client
            .get(self.url(host, "/api/v2/instance"))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| {
                if crate::services::media::blocked(&e) {
                    CheckError::NotPublic
                } else {
                    tracing::info!(error = %e.without_url(), "mastodon server unreachable");
                    CheckError::Unreachable
                }
            })?;
        if !res.status().is_success() {
            return Err(if res.status() == StatusCode::NOT_FOUND {
                CheckError::NotMastodon
            } else {
                CheckError::Unreachable
            });
        }
        let body = json_body(res).await;
        let mastodon_like = body["domain"].as_str().is_some_and(|d| !d.is_empty())
            && body["configuration"]["statuses"].is_object();
        if !mastodon_like {
            return Err(CheckError::NotMastodon);
        }
        Ok(Limits::of(&body))
    }

    /// Registers SocialReins as an app on `host`: its client id and secret.
    pub async fn register(
        &self,
        host: &str,
        redirect_uri: &str,
    ) -> Result<(String, String), PostError> {
        let req = self.client.post(self.url(host, "/api/v1/apps")).form(&[
            ("client_name", CLIENT_NAME),
            ("redirect_uris", redirect_uri),
            ("scopes", SCOPES),
            ("website", WEBSITE),
        ]);
        let app = self.send(req, "App").await?;
        match (app["client_id"].as_str(), app["client_secret"].as_str()) {
            (Some(id), Some(secret)) if !id.is_empty() && !secret.is_empty() => {
                Ok((id.to_owned(), secret.to_owned()))
            }
            _ => Err(failed("App: the server sent no client id.")),
        }
    }

    /// Where the browser is sent to consent, on `host`.
    pub fn authorize_url(
        &self,
        host: &str,
        client_id: &str,
        redirect_uri: &str,
        state: &str,
        challenge: &str,
    ) -> Option<String> {
        let params = [
            ("client_id", client_id),
            ("redirect_uri", redirect_uri),
            ("response_type", "code"),
            ("scope", SCOPES),
            ("state", state),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
        ];
        Url::parse_with_params(&self.url(host, "/oauth/authorize"), params)
            .ok()
            .map(String::from)
    }

    /// Swaps an authorization code (and the PKCE verifier) for an access token. A server that
    /// no longer knows the app (`invalid_client`) is `Reconnect`, so the caller registers again.
    pub async fn exchange(
        &self,
        host: &str,
        (client_id, client_secret): (&str, &str),
        (code, verifier): (&str, &str),
        redirect_uri: &str,
    ) -> Result<String, PostError> {
        let req = self.client.post(self.url(host, "/oauth/token")).form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
            ("scope", SCOPES),
        ]);
        let (status, body) = self.raw(req, "Code").await?;
        if body["error"].as_str() == Some("invalid_client") {
            return Err(PostError::Reconnect);
        }
        if !status.is_success() {
            return Err(failed(format!("Code: {}", reason(&body, status))));
        }
        // A server that says which scopes it granted must have granted posting and media.
        if let Some(granted) = body["scope"].as_str() {
            let granted: Vec<&str> = granted.split([' ', ',']).collect();
            if !["write:statuses", "write:media"]
                .iter()
                .all(|s| granted.contains(s) || granted.contains(&"write"))
            {
                return Err(PostError::Denied);
            }
        }
        body["access_token"]
            .as_str()
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| failed("Code: the server sent no token."))
    }

    /// The account the token belongs to.
    pub async fn verify(&self, host: &str, token: &str) -> Result<Profile, PostError> {
        let req = self
            .client
            .get(self.url(host, "/api/v1/accounts/verify_credentials"))
            .bearer_auth(token);
        let me = self.send(req, "Profile").await?;
        let text = |k: &str| me[k].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let (Some(id), Some(username)) = (text("id"), text("username")) else {
            return Err(failed("Profile: the server did not say which account."));
        };
        Ok(Profile {
            id,
            display_name: text("display_name").or_else(|| Some(username.clone())),
            username,
            avatar_url: text("avatar").filter(|a| a.starts_with("https://")),
        })
    }

    /// Uploads one file with its alt text: its media id, and whether the server is still
    /// processing it.
    async fn upload(
        &self,
        host: &str,
        token: &str,
        (blob, content_type, alt): (&Blob, &str, &str),
    ) -> Result<(String, bool), PostError> {
        let file = multipart::Part::stream_with_length(blob.body().await?, blob.len())
            .file_name(if content_type.starts_with("video/") {
                "video"
            } else {
                "image"
            })
            .mime_str(content_type)
            .map_err(|_| failed("Media: the file type is not valid."))?;
        let mut form = multipart::Form::new().part("file", file);
        if !alt.trim().is_empty() {
            form = form.text("description", alt.trim().to_owned());
        }
        let limit = (PUBLISH_TIMEOUT
            + Duration::from_secs(blob.len() / crate::services::media::MIN_SPEED))
        .min(UPLOAD_MAX);
        let req = self
            .client
            .post(self.url(host, "/api/v2/media"))
            .bearer_auth(token)
            .timeout(limit)
            .multipart(form);
        let (status, body) = self.raw(req, "Media").await.map_err(super::before_post)?;
        if !status.is_success() {
            tracing::warn!(
                status = status.as_u16(),
                "mastodon server refused an upload"
            );
            return Err(match refusal(status, &body, "Media") {
                // Nothing is public until the status exists.
                PostError::Failed(msg) if !msg.ends_with(super::UNSENT) => {
                    failed(super::unsent(msg, true))
                }
                other => other,
            });
        }
        let Some(id) = body["id"].as_str().filter(|i| valid_id(i)) else {
            return Err(failed("Media: the server sent no media id."));
        };
        let pending = status == StatusCode::ACCEPTED || body["url"].is_null();
        Ok((id.to_owned(), pending))
    }

    /// Asks about an uploaded file until the server has processed it: `206` (or no `url`) while
    /// it works on it.
    async fn processed(&self, host: &str, token: &str, id: &str) -> Result<(), PostError> {
        let started = tokio::time::Instant::now();
        loop {
            let req = self
                .client
                .get(self.url(host, &format!("/api/v1/media/{id}")))
                .bearer_auth(token);
            // A failed check (a limit, a 5xx) is asked again until the time is up; a dead token is not.
            match self.raw(req, "Media").await {
                Ok((StatusCode::OK, body)) if !body["url"].is_null() => return Ok(()),
                Ok((StatusCode::UNAUTHORIZED, _)) => return Err(PostError::Reconnect),
                Ok((StatusCode::UNPROCESSABLE_ENTITY, body)) => {
                    let msg = reason(&body, StatusCode::UNPROCESSABLE_ENTITY);
                    let msg = format!("Media: the Mastodon server could not process it: {msg}");
                    return Err(failed(super::unsent(msg, true)));
                }
                _ => {}
            }
            if started.elapsed() >= self.poll_for + Duration::from_secs(50) * super::extra_polls() {
                let msg =
                    "Media: the Mastodon server is still processing the file. Try again later.";
                return Err(failed(super::unsent(msg.into(), true)));
            }
            super::idle(self.poll_every).await;
        }
    }

    /// Posts a public status with `media` (file, type, alt text), uploaded first and waited for
    /// until processed. `key` is the `Idempotency-Key`: the server makes one status for one key,
    /// so a repeat of the same call cannot post twice. The status id and its link.
    pub async fn post(
        &self,
        host: &str,
        token: &str,
        text: &str,
        media: &[(&Blob, &str, &str)],
        key: &str,
        quote: Option<&str>,
    ) -> Result<(String, Option<String>, bool), PostError> {
        // Every upload first, then the waits: no upload is sent after a wait (`connectors::idle`).
        let mut ids = Vec::with_capacity(media.len());
        for file in media {
            ids.push(self.upload(host, token, *file).await?);
        }
        for (id, pending) in &ids {
            if *pending {
                self.processed(host, token, id).await?;
            }
        }
        let mut body = json!({
            "status": text,
            "media_ids": ids.iter().map(|(id, _)| id).collect::<Vec<_>>(),
            "visibility": "public",
        });
        let request = |body: &Value| {
            self.client
                .post(self.url(host, "/api/v1/statuses"))
                .bearer_auth(token)
                .header("Idempotency-Key", key)
                .json(body)
        };
        let quote = quote.filter(|id| valid_id(id));
        let mut quoted = quote.is_some();
        if let Some(id) = quote {
            body["quoted_status_id"] = id.into();
        }
        let (mut status, mut made) = self.raw(request(&body), "Post").await?;
        // Refused outright (nothing was made) and the quoted status is gone: without the quote.
        // Any other answer may mean the status is up, and is never followed by a second send.
        let refused = status.is_client_error() && !matches!(status.as_u16(), 401 | 429);
        if let Some(id) = quote.filter(|_| refused) {
            if matches!(self.read_status(host, token, id).await, Ok(None)) {
                if let Some(body) = body.as_object_mut() {
                    body.remove("quoted_status_id");
                }
                quoted = false;
                (status, made) = self.raw(request(&body), "Post").await?;
            }
        }
        if !status.is_success() {
            return Err(refusal(status, &made, "Post"));
        }
        let Some(id) = made["id"].as_str().filter(|i| valid_id(i)) else {
            return Err(failed(super::in_doubt(
                "Post: the server sent no status id.",
            )));
        };
        let url = made["url"]
            .as_str()
            .or_else(|| made["uri"].as_str())
            .filter(|u| u.starts_with("https://") || self.test_origin.is_some())
            .map(str::to_owned);
        Ok((id.to_owned(), url, quoted))
    }

    /// Whether the server can quote: Mastodon 4.5 (`api_versions.mastodon` 7) and later.
    pub async fn quotes(&self, host: &str) -> Result<bool, PostError> {
        let req = self
            .client
            .get(self.url(host, "/api/v2/instance"))
            .timeout(Duration::from_secs(10));
        // A read before the post: nothing was posted when it fails.
        let (status, body) = self.raw(req, "Status").await.map_err(super::before_post)?;
        if !status.is_success() {
            return Err(refusal(status, &body, "Status"));
        }
        Ok(body["api_versions"]["mastodon"].as_u64().unwrap_or(0) >= 7)
    }

    /// Boosts status `id`; the boost's own id.
    pub async fn reblog(&self, host: &str, token: &str, id: &str) -> Result<String, PostError> {
        if !valid_id(id) {
            return Err(failed("This is not a Mastodon status id."));
        }
        let req = self
            .client
            .post(self.url(host, &format!("/api/v1/statuses/{id}/reblog")))
            .bearer_auth(token);
        let made = self.send(req, "Post").await?;
        match made["id"].as_str().filter(|i| valid_id(i)) {
            Some(id) => Ok(id.to_owned()),
            None => Err(failed(super::in_doubt(
                "Post: the server sent no status id.",
            ))),
        }
    }

    /// Undoes the boost of status `id` (the original's id). One already gone counts as undone.
    pub async fn unreblog(&self, host: &str, token: &str, id: &str) -> Result<(), PostError> {
        if !valid_id(id) {
            return Err(failed("This is not a Mastodon status id."));
        }
        let req = self
            .client
            .post(self.url(host, &format!("/api/v1/statuses/{id}/unreblog")))
            .bearer_auth(token);
        let (status, body) = self.raw(req, "Delete").await?;
        if status.is_success() || status == StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(refusal(status, &body, "Delete"))
        }
    }

    /// Status `id` as the server has it now (its counts), `None` when it is gone. One status a
    /// call: asking for several at once needs Mastodon 4.3.
    pub async fn read_status(
        &self,
        host: &str,
        token: &str,
        id: &str,
    ) -> Result<Option<Value>, PostError> {
        if !valid_id(id) {
            return Err(failed("This is not a Mastodon status id."));
        }
        let req = self
            .client
            .get(self.url(host, &format!("/api/v1/statuses/{id}")))
            .bearer_auth(token)
            .timeout(Duration::from_secs(15));
        // A read posts nothing, so its failures do not say that nothing was posted.
        let (status, body) = self.raw(req, "Stats").await.map_err(super::maybe_sent)?;
        if status.is_success() && body.is_object() {
            Ok(Some(body))
        } else if status == StatusCode::NOT_FOUND {
            Ok(None)
        } else {
            Err(super::maybe_sent(refusal(status, &body, "Stats")))
        }
    }

    /// A list the account may read, newest first.
    async fn list(
        &self,
        host: &str,
        token: &str,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Vec<Value>, PostError> {
        let req = self
            .client
            .get(self.url(host, path))
            .query(query)
            .bearer_auth(token)
            .timeout(Duration::from_secs(15));
        match self.send(req, "Inbox").await.map_err(super::maybe_sent)? {
            Value::Array(all) => Ok(all),
            _ => Err(failed("Inbox: the server's answer could not be read.")),
        }
    }

    /// One page of the account's mentions (replies to it are among them), newest first. With
    /// those its server filtered (`filtered`), where a stranger's private mention lands; a server
    /// before 4.3 filters none and ignores the ask.
    pub async fn notifications(
        &self,
        host: &str,
        token: &str,
        page: Page<'_>,
    ) -> Result<Vec<Value>, PostError> {
        let limit = PAGE.to_string();
        let mut query = vec![
            ("types[]", "mention"),
            ("include_filtered", "true"),
            ("limit", limit.as_str()),
        ];
        match page {
            Page::Newest => {}
            Page::Before(id) => query.push(("max_id", id)),
            Page::After(id) => query.push(("min_id", id)),
        }
        self.list(host, token, "/api/v1/notifications", &query)
            .await
    }

    /// The newest statuses of account `id`, without its boosts.
    pub async fn statuses(
        &self,
        host: &str,
        token: &str,
        id: &str,
    ) -> Result<Vec<Value>, PostError> {
        if !valid_id(id) {
            return Err(failed("This is not a Mastodon account id."));
        }
        let query = [("exclude_reblogs", "true"), ("limit", "40")];
        self.list(
            host,
            token,
            &format!("/api/v1/accounts/{id}/statuses"),
            &query,
        )
        .await
    }

    /// The statuses above status `id`, the first of the thread first; `None` when it is gone.
    pub async fn ancestors(
        &self,
        host: &str,
        token: &str,
        id: &str,
    ) -> Result<Option<Vec<Value>>, PostError> {
        if !valid_id(id) {
            return Err(failed("This is not a Mastodon status id."));
        }
        let req = self
            .client
            .get(self.url(host, &format!("/api/v1/statuses/{id}/context")))
            .bearer_auth(token)
            .timeout(Duration::from_secs(15));
        let (status, body) = self.raw(req, "Thread").await.map_err(super::maybe_sent)?;
        match &body["ancestors"] {
            Value::Array(all) if status.is_success() => Ok(Some(all.clone())),
            _ if status == StatusCode::NOT_FOUND => Ok(None),
            _ if status.is_success() => {
                Err(failed("Thread: the server's answer could not be read."))
            }
            _ => Err(super::maybe_sent(refusal(status, &body, "Thread"))),
        }
    }

    /// Posts `text` under status `to`, as visible as `visibility` says; the reply's id. `key` is
    /// the `Idempotency-Key`, as for `post`. A refusal (4xx) says that nothing was posted.
    pub async fn reply(
        &self,
        host: &str,
        token: &str,
        (to, visibility): (&str, &str),
        text: &str,
        key: &str,
    ) -> Result<String, PostError> {
        if !valid_id(to) {
            return Err(failed("This is not a Mastodon status id."));
        }
        let req = self
            .client
            .post(self.url(host, "/api/v1/statuses"))
            .bearer_auth(token)
            .header("Idempotency-Key", key)
            .json(&json!({"status": text, "in_reply_to_id": to, "visibility": visibility}));
        let (status, made) = self.raw(req, "Reply").await?;
        if !status.is_success() {
            return Err(match refusal(status, &made, "Reply") {
                PostError::Failed(msg) if !msg.ends_with(super::UNSENT) => {
                    failed(super::unsent(msg, status.is_client_error()))
                }
                other => other,
            });
        }
        made["id"]
            .as_str()
            .filter(|i| valid_id(i))
            .map(str::to_owned)
            .ok_or_else(|| failed("Reply: the server sent no status id."))
    }

    /// Deletes a status. One already gone counts as down.
    pub async fn delete(&self, host: &str, token: &str, id: &str) -> Result<(), PostError> {
        if !valid_id(id) {
            return Err(failed("This is not a Mastodon status id."));
        }
        let req = self
            .client
            .delete(self.url(host, &format!("/api/v1/statuses/{id}")))
            .bearer_auth(token);
        let (status, body) = self.raw(req, "Delete").await?;
        if status.is_success() || status == StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(refusal(status, &body, "Delete"))
        }
    }
}

/// The link to status `id` of the account `@user@host`, for a status whose answer had none.
pub fn status_url(server: &str, handle: &str, id: &str) -> Option<String> {
    let user = handle.trim_start_matches('@').split('@').next()?;
    let user_ok = !user.is_empty() && user.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    (valid_id(id) && user_ok && host(server).as_deref() == Some(server))
        .then(|| format!("https://{server}/@{user}/{id}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_normalised() {
        for (raw, want) in [
            ("mastodon.social", "mastodon.social"),
            ("  Mastodon.Social ", "mastodon.social"),
            ("https://mastodon.social/", "mastodon.social"),
            ("HTTPS://mastodon.social/@ann/123?x=1#y", "mastodon.social"),
            ("http://fosstodon.org", "fosstodon.org"),
            ("@ann@hachyderm.io", "hachyderm.io"),
            ("mastodon.social.", "mastodon.social"),
            ("bücher.example", "xn--bcher-kva.example"),
            ("social.example.co.uk", "social.example.co.uk"),
        ] {
            assert_eq!(host(raw).as_deref(), Some(want), "{raw}");
        }
    }

    #[test]
    fn hosts_that_are_not_public_names_are_refused() {
        for raw in [
            "",
            "   ",
            "localhost",
            "app.localhost",
            "mastodon",
            "127.0.0.1",
            "10.0.0.8",
            "0x7f.0.0.1",
            "[::1]",
            "::1",
            "mastodon.social:8443",
            "https://mastodon.social:443/",
            "user:pass@mastodon.social",
            "https://ann@mastodon.social/",
            "ann@mastodon.social",
            "@ann",
            "-bad.example",
            "bad-.example",
            "a..example",
            "has space.example",
            "tab\t.example",
            "a%2e.example",
            "ftp://mastodon.social",
            "https://",
            "mastodon.social\\@evil.example",
        ] {
            assert_eq!(host(raw), None, "{raw}");
        }
        let long = format!("{}.example", "a".repeat(64));
        assert_eq!(host(&long), None);
    }

    #[test]
    fn limits_come_from_the_instance_or_mastodons_defaults() {
        let instance = json!({"domain": "a.example", "configuration": {
            "statuses": {"max_characters": 1000, "max_media_attachments": 8},
            "media_attachments": {"image_size_limit": 10_485_760, "video_size_limit": 0}}});
        let l = Limits::of(&instance);
        assert_eq!(l.max_characters, 1000);
        assert_eq!(l.max_media_attachments, 8);
        assert_eq!(l.image_size_limit, 10_485_760);
        assert_eq!(l.video_size_limit, post::MASTODON_MAX_VIDEO_BYTES);
        assert_eq!(Limits::of(&Value::Null), Limits::default());
        let meta = json!({"limits": serde_json::to_value(l).unwrap()});
        assert_eq!(Limits::from_meta(&meta), l);
        assert_eq!(Limits::from_meta(&json!({})), Limits::default());
    }

    #[test]
    fn refusals_say_what_to_do() {
        let r = |s: u16, body: Value| refusal(StatusCode::from_u16(s).unwrap(), &body, "Post");
        assert!(matches!(
            r(401, json!({"error": "The access token is invalid"})),
            PostError::Reconnect
        ));
        assert!(matches!(
            r(
                403,
                json!({"error": "This action is outside the authorized scopes"})
            ),
            PostError::Denied
        ));
        let PostError::Failed(msg) = r(
            422,
            json!({"error": "Validation failed: Text character limit of 500 exceeded"}),
        ) else {
            panic!("a failure");
        };
        assert_eq!(
            msg,
            "Post: the Mastodon server refused it: Validation failed: Text character limit of 500 exceeded"
        );
        let PostError::Failed(msg) = r(429, json!({"error": "Too many requests"})) else {
            panic!("a failure");
        };
        assert!(msg.ends_with(super::super::UNSENT), "{msg}");
        let PostError::Failed(msg) = r(500, Value::Null) else {
            panic!("a failure");
        };
        assert_eq!(msg, super::super::in_doubt("Post: HTTP 500"));
        let PostError::Failed(msg) = r(403, json!({"error": "See https://x.example now"})) else {
            panic!("a failure");
        };
        assert_eq!(msg, "Post: See now");
    }

    #[test]
    fn status_links_are_made_only_from_good_parts() {
        assert_eq!(
            status_url("mastodon.social", "@ann@mastodon.social", "1123").as_deref(),
            Some("https://mastodon.social/@ann/1123")
        );
        assert_eq!(status_url("mastodon.social", "@ann@x", "11/2"), None);
        assert_eq!(status_url("localhost", "@ann@x", "1"), None);
        assert_eq!(status_url("mastodon.social", "", "1"), None);
    }

    #[test]
    fn the_authorize_url_asks_for_the_posting_scopes_with_pkce() {
        let m = Mastodon::new().unwrap();
        let url = m
            .authorize_url(
                "mastodon.social",
                "cid",
                "https://api.example/connect/mastodon/callback/mastodon.social",
                "st",
                "ch",
            )
            .unwrap();
        let parsed = Url::parse(&url).unwrap();
        assert_eq!(parsed.host_str(), Some("mastodon.social"));
        assert_eq!(parsed.path(), "/oauth/authorize");
        let q: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(q["client_id"], "cid");
        assert_eq!(q["scope"], SCOPES);
        assert_eq!(q["code_challenge"], "ch");
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["state"], "st");
    }
}
