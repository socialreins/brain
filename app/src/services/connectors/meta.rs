//! Meta (graph.facebook.com): Facebook Login for the Pages a user manages and the Instagram
//! professional accounts linked to them, and publishing to both with the Page's token. Page
//! tokens from a long-lived user token do not expire, so there is no refresh. Media goes by
//! public URL: Meta downloads it itself. Errors carry no URL, token or secret.
use std::time::Duration;

use reqwest::{Method, RequestBuilder, Url};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use super::{
    bluesky::{InboxError, PostError},
    threads::{dead_or_denied, id_of, reason, Item},
};
use crate::services::inbox::Button;
use crate::services::provider_apps::{Creds, Tick, Word};

const AUTH_URL: &str = "https://www.facebook.com";
const GRAPH_URL: &str = "https://graph.facebook.com";
const RUPLOAD_URL: &str = "https://rupload.facebook.com";
/// `META_GRAPH_VERSION` when unset.
pub const DEFAULT_VERSION: &str = "v26.0";
/// Publishing and take down, then what comment automations will need.
pub(crate) const SCOPES: &str = "pages_show_list,pages_read_engagement,pages_manage_posts,\
business_management,instagram_basic,instagram_content_publish,instagram_manage_contents,\
pages_manage_metadata,pages_messaging,pages_manage_engagement,pages_read_user_content,\
instagram_manage_comments,instagram_manage_messages,instagram_manage_engagement";
/// What a Page subscribes to. Instagram messages and comments, a reaction on a message
/// (`message_reactions`), a read receipt (`message_reads`) and a click on a button under a message
/// (`messaging_postbacks`) come through the same Page subscription; the app's own webhooks (Page
/// and Instagram, in Meta's dashboard) must have the fields on too. A Page subscribed with an
/// older list is subscribed again by the hourly read (`meta_inbox::resubscribe`).
pub const WEBHOOK_FIELDS: &str =
    "feed,messages,message_echoes,message_reactions,message_reads,messaging_postbacks";
const PAGE_FIELDS: &str =
    "id,name,access_token,picture,instagram_business_account{id,username,profile_picture_url}";
/// Pages read per call, and calls at most: 1000 Pages.
const PAGE_LIMIT: &str = "100";
const PAGE_CALLS: usize = 10;
/// Status checks of Instagram containers, now and then after 1, 2, ... `MAX_STEP` times
/// `poll_every` (5 to 30 seconds), until `WAIT_STEPS` times `poll_every` (6 minutes) have
/// passed since the first container was made, and at least `POLLS` checks. A carousel's items
/// and the carousel itself share that one bound, so a 7-image carousel that takes a few minutes
/// still goes out on its first attempt (it timed out twice under the old 50 second carousel
/// wait), and `media_publish` always runs inside `PUBLISH_TIMEOUT`.
const POLLS: u32 = 10;
const MAX_STEP: u32 = 6;
const WAIT_STEPS: u32 = 72;
/// Steps of `poll_every` each extra check for a large video adds (`extra_polls`; the target's
/// limit grows by 50 seconds each, `publish::patience`).
const EXTRA_STEPS: u32 = 9;
/// Steps of `poll_every` a Facebook Reel is waited for after its upload: 4 minutes, and 50 seconds
/// for each extra check of a large video.
const REEL_STEPS: u32 = 48;
const REEL_EXTRA_STEPS: u32 = 10;
/// Times a cover is sent to a Reel that Facebook says does not exist, with 1, 2, ... times
/// `poll_every` between them (30 seconds in all).
const COVER_TRIES: u32 = 4;
/// Longest one post may take: an Instagram video is processed for minutes.
pub const PUBLISH_TIMEOUT: Duration = Duration::from_secs(420);
/// Longest the permalink lookup after an Instagram publish may take.
const LINK_TIMEOUT: Duration = Duration::from_secs(5);
/// What each platform takes. Instagram publishes JPEG images only.
pub const FACEBOOK_TYPES: [&str; 5] = [
    "image/jpeg",
    "image/png",
    "image/gif",
    "video/mp4",
    "video/quicktime",
];
pub const INSTAGRAM_TYPES: [&str; 3] = ["image/jpeg", "video/mp4", "video/quicktime"];

/// An Instagram post's per-post settings. None, or no `trial_reel`, is a normal post.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InstagramOptions {
    /// Publish the Reel as a trial reel, shown first only to non-followers, with this
    /// `graduation_strategy`: `SS_PERFORMANCE` (Instagram shares it to followers if it performs
    /// well) or `MANUAL` (it stays a trial until shared to followers in the Instagram app; the
    /// API has no call for that).
    pub trial_reel: Option<String>,
}

tokio::task_local! {
    /// The trial reel graduation of the Instagram post published in this task
    /// (`publish::publish_claimed` sets it from the post's `instagram` settings).
    pub static TRIAL: Option<String>;
}

/// The Meta app (`META_APP_ID`, `META_APP_SECRET`) and the Graph API. No `Debug`: it holds the
/// secret.
#[derive(Clone)]
pub struct Meta {
    /// `(app id, app secret)`; connecting needs them, publishing with a stored token does not.
    app: Creds,
    /// `META_GRAPH_VERSION`, e.g. `v26.0`.
    version: String,
    /// Tests point these at a mock, and shorten `poll_every`.
    pub auth_url: String,
    pub graph_url: String,
    pub rupload_url: String,
    pub poll_every: Duration,
    /// `META_WEBHOOK_VERIFY_TOKEN`: the subscribe handshake of `GET /webhooks/meta`; the
    /// webhook is off without it.
    pub webhook_token: Option<String>,
    /// A verify token saved in the admin console: it replaces `webhook_token` while set.
    webhook_saved: Word,
    /// `META_HUMAN_AGENT`: the app holds Meta's Human Agent feature.
    pub human_agent: bool,
    /// The tick saved in the admin console: it replaces `human_agent` while set.
    human_saved: Tick,
    client: reqwest::Client,
}

/// The Facebook and Instagram publishers, both on the one Meta app.
#[derive(Clone)]
pub struct Facebook(pub Meta);
#[derive(Clone)]
pub struct Instagram(pub Meta);

/// A Page the user granted, with its token and linked Instagram account. Held only sealed, while
/// the user picks (`http/handlers/meta.rs`).
#[derive(Serialize, Deserialize, Clone)]
pub struct Page {
    pub id: String,
    pub name: String,
    pub access_token: String,
    pub picture_url: Option<String>,
    pub instagram: Option<IgAccount>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct IgAccount {
    pub id: String,
    pub username: Option<String>,
    pub picture_url: Option<String>,
}

/// A query or form: name and value pairs.
type Params<'a> = &'a [(&'a str, &'a str)];

/// A call that did not succeed: not reached, or Graph's status and error body.
enum Refused {
    Unreachable,
    /// Not reached, and the connection never opened: nothing was sent.
    NeverSent,
    Graph(reqwest::StatusCode, Value),
}

/// A call that did not succeed, as a publish words it: `Reconnect` when the token is refused,
/// else `Failed` with `step` and Meta's reason.
fn post_error(refused: Refused, step: &str) -> PostError {
    match refused {
        Refused::Unreachable => failed(format!("{step}: Meta could not be reached.")),
        Refused::NeverSent => failed(super::unsent(
            format!("{step}: Meta could not be reached."),
            true,
        )),
        Refused::Graph(_, body) if dead_or_denied(&body).is_some() => {
            dead_or_denied(&body).unwrap_or(PostError::Reconnect)
        }
        Refused::Graph(status, body) => {
            // A throttle refused the call outright.
            let throttled = super::graph_rate_limited(status, &body);
            failed(super::answered(
                format!("{step}: {}", reason(&body, status)),
                step,
                status,
                throttled,
            ))
        }
    }
}

/// Graph says an object asked for does not exist: a `404`, "some of the aliases you requested
/// do not exist" (803) or "object does not exist" (100 with subcode 33). A plain 100, such as a
/// field the object does not have, is not that.
fn missing(status: reqwest::StatusCode, body: &Value) -> bool {
    let code = body["error"]["code"].as_i64();
    status == reqwest::StatusCode::NOT_FOUND
        || code == Some(803)
        || (code == Some(100) && body["error"]["error_subcode"].as_i64() == Some(33))
}

/// Why `Meta::counts` gave nothing.
pub enum Uncounted {
    /// An object asked for is not there.
    Missing,
    /// Graph refused the request itself, such as a field one of the objects does not have:
    /// asking for each id alone tells which.
    Refused(String),
    /// The whole app is over its limit: no account can be asked for now.
    AppLimited(PostError),
    /// The token, a rate limit or Meta out of reach: asking again would not help.
    Failed(PostError),
}

/// Graph refuses the whole app, whoever's token is used: its call limit (4), or "application
/// limit reached" (341). The other limits (17, 32, 613, 80000 to 80014) are, or may be, those of
/// one user, Page or account.
fn app_limited(body: &Value) -> bool {
    matches!(body["error"]["code"].as_i64(), Some(4 | 341))
}

/// A `4xx` that is about what was asked, not about the token, a permission or a rate limit.
pub(super) fn about_the_request(status: reqwest::StatusCode, body: &Value) -> bool {
    status.is_client_error()
        && !super::graph_rate_limited(status, body)
        && dead_or_denied(body).is_none()
}

/// A reply or message that Meta did not take, as the inbox words it.
/// A like on Instagram that Meta refuses for a permission: the account was connected before
/// `instagram_manage_engagement` was asked for, so say how to grant it.
fn instagram_like_denied(e: InboxError) -> InboxError {
    match e {
        InboxError::MetaDenied(said) => InboxError::MetaDenied(format!(
            "Instagram likes need the instagram_manage_engagement permission: connect this account \
             again under Accounts and allow it. Meta said: {said}"
        )),
        other => other,
    }
}

/// `inbox_error` of a reply or message: one Meta answered with a server error, or that got no
/// answer after its connection opened, may have gone out.
fn sent_error(refused: Refused) -> InboxError {
    let doubt = match &refused {
        Refused::Unreachable => true,
        Refused::NeverSent => false,
        Refused::Graph(status, _) => status.is_server_error(),
    };
    match inbox_error(refused) {
        InboxError::Meta(why) if doubt => InboxError::Unsure(why),
        e => e,
    }
}

fn inbox_error(refused: Refused) -> InboxError {
    let Refused::Graph(status, body) = refused else {
        return InboxError::Meta("Meta could not be reached.".into());
    };
    let code = body["error"]["code"].as_i64();
    let sub = body["error"]["error_subcode"].as_i64();
    match (code, sub) {
        // The comment or message it answers is gone.
        _ if missing(status, &body) => InboxError::Invalid("not_found"),
        // Outside the 24 hour messaging window.
        (_, Some(2_018_278 | 2_534_022)) => InboxError::Invalid("outside_window"),
        _ if super::graph_rate_limited(status, &body) => InboxError::RateLimited,
        // "No matching user", "This person isn't available right now".
        (Some(551), _) | (_, Some(2_018_001)) => InboxError::Invalid("dm_unavailable"),
        // Only a bad token asks for a reconnect here: codes 10 and 200 to 299 are also how Meta
        // words messaging-policy refusals (a second private reply, a blocked recipient), which
        // a new login would not fix.
        (Some(190), _) => InboxError::MetaReconnect,
        // A permission or a messaging policy: say so, and what Meta said.
        (Some(10 | 200..=299), _) => InboxError::MetaDenied(reason(&body, status)),
        _ => InboxError::Meta(reason(&body, status)),
    }
}

/// A person's name, handle and picture as Meta shows them.
#[derive(Debug, PartialEq, Eq)]
pub struct Profile {
    pub name: Option<String>,
    pub handle: Option<String>,
    pub avatar: Option<String>,
}

/// Who a message goes to.
#[derive(Clone, Copy)]
pub enum To<'a> {
    /// The author of this comment: a private reply.
    Comment(&'a str),
    /// This person, who wrote to the Page within 24 hours.
    Person(&'a str),
}

/// What a moderator does to a comment from the inbox.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Moderate {
    Hide,
    Unhide,
    Delete,
    Like,
    Unlike,
}

impl Moderate {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "hide" => Self::Hide,
            "unhide" => Self::Unhide,
            "delete" => Self::Delete,
            "like" => Self::Like,
            "unlike" => Self::Unlike,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hide => "hide",
            Self::Unhide => "unhide",
            Self::Delete => "delete",
            Self::Like => "like",
            Self::Unlike => "unlike",
        }
    }

    /// The action that undoes this one (delete has none).
    pub fn flipped(self) -> Self {
        match self {
            Self::Hide => Self::Unhide,
            Self::Unhide => Self::Hide,
            Self::Delete => Self::Delete,
            Self::Like => Self::Unlike,
            Self::Unlike => Self::Like,
        }
    }
}

fn failed(msg: impl Into<String>) -> PostError {
    PostError::Failed(msg.into())
}

/// Graph ids are digits, a Page post's `<page>_<post>`; anything else never reaches a path.
fn graph_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit() || b == b'_')
}

/// A message id as Meta writes it (`m_` and URL-safe base64): letters, digits, `_`, `-`, `=`,
/// `.` and `:`, up to 400 of them.
fn message_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 400
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'=' | b'.' | b':'))
}

fn text(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

/// One Page of `me/accounts`; `None` without an id, name or token.
fn page(v: &Value) -> Option<Page> {
    let id = id_of(v).filter(|i| graph_id(i))?;
    let ig = &v["instagram_business_account"];
    let instagram = id_of(ig).filter(|i| graph_id(i)).map(|id| IgAccount {
        id,
        username: text(&ig["username"]),
        picture_url: text(&ig["profile_picture_url"]),
    });
    Some(Page {
        id,
        name: text(&v["name"])?,
        access_token: text(&v["access_token"])?,
        picture_url: text(&v["picture"]["data"]["url"]),
        instagram,
    })
}

/// The wait after the `made`th check of a Reel that is not ready, with `left` until brain gives
/// up; None ends it. With `poll_every` at 5 seconds it is 2 seconds, then half a second more each
/// time, up to 10, so a Reel that is ready soon goes out soon. The last check is at the end of
/// `left`, or later when `POLLS` checks were not made by then.
fn reel_wait(poll_every: Duration, made: u32, left: Duration) -> Option<Duration> {
    let wait = poll_every * (made + 3).min(20) / 10;
    if !left.is_zero() {
        return Some(wait.min(left));
    }
    (made < POLLS).then_some(wait)
}

impl Meta {
    pub fn new(app: Option<(String, String)>, version: &str) -> Result<Self, String> {
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let valid = version
            .strip_prefix('v')
            .and_then(|v| v.split_once('.'))
            .is_some_and(|(major, minor)| digits(major) && digits(minor));
        if !valid {
            return Err("META_GRAPH_VERSION: expected a version like v26.0".into());
        }
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(120))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("SocialReins")
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        Ok(Self {
            app: Creds::new(app),
            version: version.into(),
            auth_url: AUTH_URL.into(),
            graph_url: GRAPH_URL.into(),
            rupload_url: RUPLOAD_URL.into(),
            poll_every: Duration::from_secs(5),
            webhook_token: None,
            webhook_saved: Word::new(None),
            human_agent: false,
            human_saved: Tick::new(None),
            client,
        })
    }

    /// Whether `header` (`X-Hub-Signature-256`) signs `body` with the app secret. Never true
    /// without one.
    pub fn signed(&self, body: &[u8], header: &str) -> bool {
        self.app.get().is_some_and(|(_, secret)| {
            socialreins_core::webhook::verify_sha256(&secret, body, header)
        })
    }

    /// The saved verify token's cell, shared with `ProviderApps`.
    pub fn webhook_cell(&self) -> Word {
        self.webhook_saved.clone()
    }

    /// Whether the app holds Human Agent: the tick saved in the console, else `human_agent`.
    pub fn human_agent(&self) -> bool {
        self.human_saved.get().unwrap_or(self.human_agent)
    }

    /// The saved tick's cell, shared with `ProviderApps`.
    pub fn human_agent_cell(&self) -> Tick {
        self.human_saved.clone()
    }

    /// The verify token in force: the one saved in the console, else `webhook_token`.
    pub fn verify_token(&self) -> Option<String> {
        self.webhook_saved
            .get()
            .or_else(|| self.webhook_token.clone())
    }

    /// The credentials' cell, shared with `ProviderApps`, which swaps it when an admin saves them.
    pub fn app_cell(&self) -> Creds {
        self.app.clone()
    }

    /// Whether the app id and secret are set, so accounts can be connected.
    pub fn configured(&self) -> bool {
        self.app.get().is_some()
    }

    /// Where `GET /connections/meta/redirect` sends the browser; `None` when not configured.
    pub fn authorize_url(&self, redirect_uri: &str, state: &str) -> Option<String> {
        let (id, _) = self.app.get()?;
        let params = [
            ("client_id", id.as_str()),
            ("redirect_uri", redirect_uri),
            ("state", state),
            ("scope", SCOPES),
            ("response_type", "code"),
        ];
        let dialog = format!("{}/{}/dialog/oauth", self.auth_url, self.version);
        Url::parse_with_params(&dialog, params)
            .ok()
            .map(String::from)
    }

    /// Sends one request: the JSON answer, or why not. Never logs the URL or token.
    async fn raw(
        &self,
        mut req: RequestBuilder,
        token: Option<&str>,
        form: Option<&[(&str, &str)]>,
        step: &str,
    ) -> Result<Value, Refused> {
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        if let Some(f) = form {
            req = req.form(f);
        }
        let res = req.send().await.map_err(|e| {
            let sure = crate::services::connectors::never_sent(&e);
            tracing::warn!(error = %e.without_url(), step, "meta call failed");
            if sure {
                Refused::NeverSent
            } else {
                Refused::Unreachable
            }
        })?;
        let status = res.status();
        let body: Value = res.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        Err(Refused::Graph(status, body))
    }

    /// Sends one request: the JSON answer, `Reconnect` when the token is refused, else `Failed`
    /// with `step` and Meta's reason.
    async fn send(
        &self,
        req: RequestBuilder,
        token: Option<&str>,
        form: Option<&[(&str, &str)]>,
        step: &str,
    ) -> Result<Value, PostError> {
        self.raw(req, token, form, step)
            .await
            .map_err(|refused| post_error(refused, step))
    }

    /// `fields` of the object `id`, with the Page token: a Page post's reactions, comments and
    /// shares (`pages_read_engagement`) or an Instagram media's counts (`instagram_basic`). One
    /// object a call: Graph v26 dropped `/?ids=`. 20 seconds at most, as `history`: a Page that
    /// hangs holds one of the few places a round of `services::metrics` has.
    pub async fn counts(&self, token: &str, id: &str, fields: &str) -> Result<Value, Uncounted> {
        let url = format!("{}/{}/{id}", self.graph_url, self.version);
        let req = self.client.get(url).query(&[("fields", fields)]);
        let req = req.timeout(Duration::from_secs(20));
        self.raw(req, Some(token), None, "Metrics")
            .await
            .map_err(|refused| match refused {
                Refused::Graph(status, body) if missing(status, &body) => Uncounted::Missing,
                Refused::Graph(status, body) if app_limited(&body) => {
                    Uncounted::AppLimited(post_error(Refused::Graph(status, body), "Metrics"))
                }
                Refused::Graph(status, body) if about_the_request(status, &body) => {
                    Uncounted::Refused(format!("Metrics: {}", reason(&body, status)))
                }
                other => Uncounted::Failed(post_error(other, "Metrics")),
            })
            .and_then(|body| super::whole(body, "Metrics").map_err(Uncounted::Failed))
    }

    /// One Graph API call on `path` under the version.
    async fn call(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        (query, form): (Params<'_>, Option<Params<'_>>),
        step: &str,
    ) -> Result<Value, PostError> {
        let url = format!("{}/{}/{path}", self.graph_url, self.version);
        let req = self.client.request(method, url).query(query);
        self.send(req, token, form, step).await
    }

    async fn post(
        &self,
        path: &str,
        token: &str,
        form: &[(&str, &str)],
        step: &str,
    ) -> Result<Value, PostError> {
        self.call(Method::POST, path, Some(token), (&[], Some(form)), step)
            .await
    }

    async fn get(
        &self,
        path: &str,
        token: &str,
        query: &[(&str, &str)],
        step: &str,
    ) -> Result<Value, PostError> {
        self.call(Method::GET, path, Some(token), (query, None), step)
            .await
    }

    /// Swaps an authorization code for a short-lived user token, then that for a long-lived one.
    /// The secret goes in form bodies only.
    pub async fn exchange(&self, code: &str, redirect_uri: &str) -> Result<String, PostError> {
        let Some((id, secret)) = self.app.get() else {
            return Err(failed("Meta is not set up."));
        };
        let form = [
            ("client_id", id.as_str()),
            ("client_secret", secret.as_str()),
            ("redirect_uri", redirect_uri),
            ("code", code),
        ];
        let path = "oauth/access_token";
        let short = self
            .call(Method::POST, path, None, (&[], Some(&form)), "Code")
            .await?;
        let short = text(&short["access_token"]).ok_or_else(|| failed("Code: no token."))?;
        let form = [
            ("client_id", id.as_str()),
            ("client_secret", secret.as_str()),
            ("grant_type", "fb_exchange_token"),
            ("fb_exchange_token", short.as_str()),
        ];
        let long = self
            .call(Method::POST, path, None, (&[], Some(&form)), "Token")
            .await?;
        text(&long["access_token"]).ok_or_else(|| failed("Token: no token."))
    }

    /// The Pages the user granted, with their tokens and linked Instagram accounts, following
    /// the paging cursor up to 1000 Pages.
    pub async fn pages(&self, user_token: &str) -> Result<Vec<Page>, PostError> {
        let mut pages = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..PAGE_CALLS {
            let mut query = vec![("fields", PAGE_FIELDS), ("limit", PAGE_LIMIT)];
            if let Some(a) = &after {
                query.push(("after", a.as_str()));
            }
            let got = self.get("me/accounts", user_token, &query, "Pages").await?;
            let data = got["data"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            pages.extend(data.iter().filter_map(page));
            after = match (
                &got["paging"]["next"],
                text(&got["paging"]["cursors"]["after"]),
            ) {
                (Value::String(_), Some(a)) if !data.is_empty() => Some(a),
                _ => return Ok(pages),
            };
        }
        // shortcut: stops at 1000 Pages; raise PAGE_CALLS if a user ever manages more.
        Ok(pages)
    }

    /// Publishes on Page `page`: text to the feed, one image as a photo, several as unpublished
    /// photos attached to one feed post, one video as a Reel. Returns the post's id.
    pub async fn publish_facebook(
        &self,
        page: &str,
        token: &str,
        message: &str,
        media: &[Item<'_>],
    ) -> Result<String, PostError> {
        if !graph_id(page) {
            return Err(failed("This is not a Facebook Page id."));
        }
        let mut form: Vec<(&str, &str)> = Vec::new();
        let made =
            match media {
                [] => {
                    form.push(("message", message));
                    self.post(&format!("{page}/feed"), token, &form, "Post")
                        .await?
                }
                [one] if one.video => return self.reel(page, token, one.url, message).await,
                [one] => {
                    form.push(("url", one.url));
                    if !message.is_empty() {
                        form.push(("caption", message));
                    }
                    let made = self
                        .post(&format!("{page}/photos"), token, &form, "Photo")
                        .await?;
                    // A photo answers its photo id and the id of the post that shows it.
                    match text(&made["post_id"]) {
                        Some(post) => return Ok(post),
                        None => made,
                    }
                }
                many if many.iter().any(|m| m.video) => return Err(failed(
                    "Facebook cannot mix a video with other media: post the video on its own as \
                     a Reel.",
                )),
                many => {
                    let mut photos = Vec::new();
                    for m in many {
                        photos.push(self.unpublished_photo(page, token, m.url));
                    }
                    let attached = super::in_order(photos).await?;
                    let keys: Vec<String> = (0..attached.len())
                        .map(|i| format!("attached_media[{i}]"))
                        .collect();
                    let mut feed: Vec<(&str, &str)> = keys
                        .iter()
                        .map(String::as_str)
                        .zip(attached.iter().map(String::as_str))
                        .collect();
                    if !message.is_empty() {
                        feed.push(("message", message));
                    }
                    self.post(&format!("{page}/feed"), token, &feed, "Post")
                        .await?
                }
            };
        id_of(&made).ok_or_else(|| failed(super::in_doubt("Post: Meta sent no id.")))
    }

    /// Has Meta fetch one photo of an album without publishing it; returns it as the
    /// `attached_media` of the post to come.
    async fn unpublished_photo(
        &self,
        page: &str,
        token: &str,
        url: &str,
    ) -> Result<String, PostError> {
        let photo = [("url", url), ("published", "false")];
        let made = self
            .post(&format!("{page}/photos"), token, &photo, "Upload")
            .await
            .map_err(super::before_post)?;
        let id = id_of(&made).ok_or_else(|| failed("Photo: Meta sent no id."))?;
        Ok(serde_json::json!({ "media_fbid": id }).to_string())
    }

    /// A Reel: start an upload session, have Meta fetch the file, wait for it, then publish.
    /// Nothing is public before the finish call. Returns the video id, which is not the id
    /// comments name the post by; the inbox maps one to the other with `attached`.
    async fn reel(
        &self,
        page: &str,
        token: &str,
        url: &str,
        description: &str,
    ) -> Result<String, PostError> {
        let path = format!("{page}/video_reels");
        let started = self
            .post(&path, token, &[("upload_phase", "start")], "Reel")
            .await
            .map_err(super::before_post)?;
        let video = id_of(&serde_json::json!({ "id": started["video_id"].clone() }))
            .filter(|v| graph_id(v))
            .ok_or_else(|| failed("Reel: Meta sent no video id."))?;
        // rupload takes the token as `OAuth <token>` and the file's URL in a header.
        let upload = self
            .client
            .post(format!(
                "{}/video-upload/{}/{video}",
                self.rupload_url, self.version
            ))
            .header("authorization", format!("OAuth {token}"))
            .header("file_url", url);
        self.send(upload, None, None, "Upload")
            .await
            .map_err(super::before_post)?;
        // A large video gets more time (`extra_polls`).
        let steps = REEL_STEPS + REEL_EXTRA_STEPS * super::extra_polls();
        let until = tokio::time::Instant::now() + self.poll_every * steps;
        for i in 1.. {
            let got = self
                .get(&video, token, &[("fields", "status")], "Status")
                .await
                .map_err(super::before_post)?;
            let status = &got["status"];
            if let Some(code @ ("error" | "expired" | "upload_failed")) =
                status["video_status"].as_str()
            {
                return Err(failed(format!(
                    "Facebook could not take the video ({code})."
                )));
            }
            // Meta's docs spell it both ways.
            if matches!(
                status["uploading_phase"]["status"].as_str(),
                Some("complete" | "completed")
            ) {
                let mut form = vec![
                    ("upload_phase", "finish"),
                    ("video_id", video.as_str()),
                    ("video_state", "PUBLISHED"),
                ];
                if !description.is_empty() {
                    form.push(("description", description));
                }
                self.post(&path, token, &form, "Publish").await?;
                return Ok(video);
            }
            let left = until.saturating_duration_since(tokio::time::Instant::now());
            let Some(wait) = reel_wait(self.poll_every, i, left) else {
                break;
            };
            super::idle(wait).await;
        }
        Err(failed(
            "Facebook did not finish receiving the video in time.",
        ))
    }

    /// Sets the cover of video `video` (a Reel) as its preferred thumbnail:
    /// `POST /{video-id}/thumbnails` with the image as `source` and `is_preferred=true`, the
    /// call Meta's Reels guide points to for "a custom cover photo". The upload is a multipart
    /// body, written by hand to keep reqwest's multipart feature out. A Reel that was just
    /// published can answer "does not exist" for some seconds: only that answer is tried again,
    /// up to `COVER_TRIES` times in all, and setting the same cover twice is harmless.
    pub async fn set_thumbnail(
        &self,
        token: &str,
        video: &str,
        (bytes, content_type): (&[u8], &str),
    ) -> Result<(), PostError> {
        if !graph_id(video) {
            return Err(failed("This is not a Facebook video id."));
        }
        let edge = "srcover7d3f1b";
        let ext = if content_type == "image/png" {
            "png"
        } else {
            "jpg"
        };
        let mut body = format!(
            "--{edge}\r\nContent-Disposition: form-data; name=\"is_preferred\"\r\n\r\ntrue\r\n\
             --{edge}\r\nContent-Disposition: form-data; name=\"source\"; \
             filename=\"cover.{ext}\"\r\nContent-Type: {content_type}\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{edge}--\r\n").as_bytes());
        let url = format!("{}/{}/{video}/thumbnails", self.graph_url, self.version);
        let req = self
            .client
            .post(url)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={edge}"),
            )
            .body(body);
        let mut tries = 1;
        let done = loop {
            let Some(sent) = req.try_clone() else {
                return Err(failed("Cover: the image could not be sent."));
            };
            match self.raw(sent, Some(token), None, "Cover").await {
                Ok(done) => break done,
                Err(Refused::Graph(status, body))
                    if tries < COVER_TRIES && missing(status, &body) =>
                {
                    super::idle(self.poll_every * tries).await;
                    tries += 1;
                }
                Err(refused) => return Err(post_error(refused, "Cover")),
            }
        };
        if done["success"] == false {
            return Err(failed("Cover: Meta did not accept the image."));
        }
        Ok(())
    }

    /// Publishes on Instagram account `ig`: a container per item (a Reel for one video, with its
    /// `cover` image's URL when given, a carousel for several), polled until `FINISHED`, then published. Returns the media id and,
    /// when Meta tells it, its permalink.
    pub async fn publish_instagram(
        &self,
        ig: &str,
        token: &str,
        caption: &str,
        media: &[Item<'_>],
        cover: Option<&str>,
    ) -> Result<(String, Option<String>), PostError> {
        if !graph_id(ig) {
            return Err(failed("This is not an Instagram account id."));
        }
        let path = format!("{ig}/media");
        // `trial_params` is an object, sent as JSON in the form like Meta's other object fields.
        let trial = TRIAL
            .try_with(|t| t.clone())
            .ok()
            .flatten()
            .map(|g| serde_json::json!({ "graduation_strategy": g }).to_string());
        if trial.is_some() && !matches!(media, [one] if one.video) {
            return Err(failed(
                "A trial reel is a Reel: the post needs exactly one video. Turn Trial reel off or use one video.",
            ));
        }
        let mut top: Vec<(&str, &str)> = Vec::new();
        if !caption.is_empty() {
            top.push(("caption", caption));
        }
        // One bound for every wait of this post (`WAIT_STEPS`), well inside PUBLISH_TIMEOUT.
        let until = tokio::time::Instant::now()
            + self.poll_every * (WAIT_STEPS + EXTRA_STEPS * super::extra_polls());
        let container = match media {
            [] => return Err(failed("Instagram needs at least one image or video.")),
            [one] => {
                if one.video {
                    top.extend([("media_type", "REELS"), ("video_url", one.url)]);
                    // `cover_url`: a JPEG on a public server, used over any frame offset.
                    if let Some(cover) = cover {
                        top.push(("cover_url", cover));
                    }
                    if let Some(trial) = &trial {
                        top.push(("trial_params", trial));
                    }
                } else {
                    top.push(("image_url", one.url));
                }
                if trial.is_some() {
                    self.trial_container(&path, token, &top).await?
                } else {
                    self.container_alt(&path, token, &top, (1, one)).await?
                }
            }
            many => {
                let mut children = Vec::new();
                for (i, m) in many.iter().enumerate() {
                    let item = if m.video {
                        [("media_type", "VIDEO"), ("video_url", m.url)]
                    } else {
                        [("media_type", "IMAGE"), ("image_url", m.url)]
                    };
                    let mut form = item.to_vec();
                    form.push(("is_carousel_item", "true"));
                    children.push(self.container_alt(&path, token, &form, (i + 1, m)).await?);
                }
                self.finished(token, &children, until).await?;
                let children = children.join(",");
                top.extend([("media_type", "CAROUSEL"), ("children", children.as_str())]);
                self.container(&path, token, &top).await?
            }
        };
        self.finished(token, std::slice::from_ref(&container), until)
            .await?;
        let form = [("creation_id", container.as_str())];
        let made = match self
            .post(&format!("{ig}/media_publish"), token, &form, "Publish")
            .await
        {
            Ok(made) => made,
            // Meta sometimes refuses a fresh, FINISHED container with this message (the
            // container is gone, so nothing was published). Mark it unsent so the target's
            // one automatic retry makes a new container and publishes it.
            Err(PostError::Failed(msg)) if msg.contains("Media ID is not available") => {
                return Err(failed(super::unsent(super::without_doubt(&msg), true)));
            }
            Err(e) => return Err(e),
        };
        let id =
            id_of(&made).ok_or_else(|| failed(super::in_doubt("Publish: Meta sent no id.")))?;
        // Best effort: the post is up, so a failed lookup only leaves the link out. Bounded, so
        // a slow lookup cannot run past the publish timeout and lose the live post's id.
        let lookup = self.get(&id, token, &[("fields", "permalink")], "Link");
        let link = tokio::time::timeout(LINK_TIMEOUT, lookup)
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|v| text(&v["permalink"]))
            .filter(|l| l.starts_with("https://"));
        Ok((id, link))
    }

    /// `container` for image number `n` with its alt text (`alt_text`, images only, Reels and
    /// videos have none). A container is not a post, so one Meta refuses with the alt text is
    /// made again without it, and the target says so.
    async fn container_alt(
        &self,
        path: &str,
        token: &str,
        form: &[(&str, &str)],
        (n, m): (usize, &Item<'_>),
    ) -> Result<String, PostError> {
        if m.alt.is_empty() || m.video {
            return self.container(path, token, form).await;
        }
        let mut with = form.to_vec();
        with.push(("alt_text", m.alt));
        let url = format!("{}/{}/{path}", self.graph_url, self.version);
        let req = self.client.request(Method::POST, url);
        match self.raw(req, Some(token), Some(&with), "Create").await {
            Ok(made) => id_of(&made).ok_or_else(|| failed("Create: Meta sent no id.")),
            // Only a refusal about the request itself (a bad parameter) is taken to be about the
            // alt text; a rate limit, a timeout or a server error is not made again here.
            Err(Refused::Graph(status, body)) if about_the_request(status, &body) => {
                let why = failed(format!("Create: {}", reason(&body, status)));
                super::alt_note(n, &why);
                self.container(path, token, form).await
            }
            Err(refused) => Err(super::before_post(post_error(refused, "Create"))),
        }
    }

    /// `container` for a trial reel. Meta refuses a trial reel the account may not post with a
    /// permission code (10 or 200 to 299), which elsewhere means "reconnect": here the target
    /// says Meta's own words instead, so nobody reconnects an account that is fine.
    async fn trial_container(
        &self,
        path: &str,
        token: &str,
        form: &[(&str, &str)],
    ) -> Result<String, PostError> {
        let url = format!("{}/{}/{path}", self.graph_url, self.version);
        let req = self.client.request(Method::POST, url);
        match self.raw(req, Some(token), Some(form), "Create").await {
            Ok(made) => id_of(&made).ok_or_else(|| failed("Create: Meta sent no id.")),
            Err(Refused::Graph(status, body))
                if matches!(dead_or_denied(&body), Some(PostError::Denied)) =>
            {
                Err(failed(format!(
                    "Instagram did not take this as a trial reel (Meta: {}). Turn Trial reel off to post it as a normal Reel.",
                    reason(&body, status)
                )))
            }
            Err(refused) => Err(super::before_post(post_error(refused, "Create"))),
        }
    }

    async fn container(
        &self,
        path: &str,
        token: &str,
        form: &[(&str, &str)],
    ) -> Result<String, PostError> {
        let made = self
            .post(path, token, form, "Create")
            .await
            .map_err(super::before_post)?;
        id_of(&made).ok_or_else(|| failed("Create: Meta sent no id."))
    }

    /// Polls Instagram containers until all are `FINISHED`, waiting longer each time (up to
    /// `MAX_STEP` times `poll_every`), until `until` has passed and `POLLS` checks were made.
    async fn finished(
        &self,
        token: &str,
        containers: &[String],
        until: tokio::time::Instant,
    ) -> Result<(), PostError> {
        let mut left: Vec<&String> = containers.iter().collect();
        for i in 1.. {
            let mut still = Vec::new();
            for c in left {
                let fields = [("fields", "status_code,status")];
                let s = self
                    .get(c, token, &fields, "Status")
                    .await
                    .map_err(super::before_post)?;
                match s["status_code"].as_str() {
                    Some("FINISHED" | "PUBLISHED") => {}
                    Some(code @ ("ERROR" | "EXPIRED")) => {
                        let why = s["status"].as_str().unwrap_or(code);
                        let why: String = why.chars().take(200).collect();
                        return Err(failed(format!(
                            "Instagram could not process the media: {why}"
                        )));
                    }
                    _ => still.push(c),
                }
            }
            left = still;
            if left.is_empty() {
                return Ok(());
            }
            let wait = self.poll_every * i.min(MAX_STEP);
            if i >= POLLS && tokio::time::Instant::now() + wait > until {
                break;
            }
            super::idle(wait).await;
        }
        Err(failed(
            "Instagram did not finish processing the media in time.",
        ))
    }

    /// Subscribes Page `page` to the app's webhooks (`WEBHOOK_FIELDS`), so its comments and
    /// messages, and its linked Instagram account's, reach `POST /webhooks/meta`. Needs
    /// `pages_manage_metadata`.
    pub async fn subscribe_page(&self, page: &str, token: &str) -> Result<(), PostError> {
        if !graph_id(page) {
            return Err(failed("This is not a Facebook Page id."));
        }
        let form = [("subscribed_fields", WEBHOOK_FIELDS)];
        let path = format!("{page}/subscribed_apps");
        let done = self.post(&path, token, &form, "Webhook").await?;
        match done["success"] {
            Value::Bool(false) => Err(failed("Webhook: Meta did not subscribe the Page.")),
            _ => Ok(()),
        }
    }

    /// Takes the app's webhook subscription off Page `page`.
    pub async fn unsubscribe_page(&self, page: &str, token: &str) -> Result<(), PostError> {
        if !graph_id(page) {
            return Err(failed("This is not a Facebook Page id."));
        }
        let path = format!("{page}/subscribed_apps");
        self.call(Method::DELETE, &path, Some(token), (&[], None), "Webhook")
            .await
            .map(|_| ())
    }

    /// One call of the inbox: Meta's answer, or why it did not take it. Never retried.
    async fn inbox_call(
        &self,
        method: Method,
        path: &str,
        token: &str,
        form: Option<Params<'_>>,
    ) -> Result<Value, InboxError> {
        let url = format!("{}/{}/{path}", self.graph_url, self.version);
        let req = self.client.request(method, url);
        self.raw(req, Some(token), form, "Inbox")
            .await
            .map_err(inbox_error)
    }

    /// Sends a reply or a message, once: `inbox_call` as a POST, worded by `sent_error`.
    async fn inbox_send(
        &self,
        path: &str,
        token: &str,
        form: Params<'_>,
    ) -> Result<Value, InboxError> {
        let url = format!("{}/{}/{path}", self.graph_url, self.version);
        let req = self.client.request(Method::POST, url);
        self.raw(req, Some(token), Some(form), "Inbox")
            .await
            .map_err(sent_error)
    }

    /// A read of what the inbox may have missed (`meta_inbox::backfill`): Graph's answer for
    /// `path` (a Page's posts, comments or conversations, an Instagram media's comments), or why
    /// not, worded as for a send. One page; the caller follows `paging.cursors.after`.
    pub async fn history(
        &self,
        token: &str,
        path: &str,
        query: Params<'_>,
    ) -> Result<Value, InboxError> {
        if !path.split('/').next().is_some_and(graph_id) {
            return Err(InboxError::Invalid("not_repliable"));
        }
        let url = format!("{}/{}/{path}", self.graph_url, self.version);
        let req = self.client.get(url).query(query);
        let req = req.timeout(Duration::from_secs(20));
        let body = self.raw(req, Some(token), None, "Inbox").await;
        match body.map_err(inbox_error)? {
            Value::Null => Err(InboxError::Meta("Meta's answer could not be read.".into())),
            body => Ok(body),
        }
    }

    /// A public reply under `comment`: `{comment}/comments` on Facebook (`pages_manage_engagement`),
    /// `{comment}/replies` on Instagram (`instagram_manage_comments`). Returns the reply's id.
    /// `image` is the public URL of one picture for a Facebook reply (the edge's `attachment_url`);
    /// Instagram has no media on a reply, so one there is refused before anything is sent.
    pub async fn reply_to_comment(
        &self,
        instagram: bool,
        token: &str,
        comment: &str,
        (message, image): (&str, Option<&str>),
    ) -> Result<String, InboxError> {
        if !graph_id(comment) {
            return Err(InboxError::Invalid("not_repliable"));
        }
        if instagram && image.is_some() {
            return Err(InboxError::Invalid("images_not_supported"));
        }
        let edge = if instagram { "replies" } else { "comments" };
        let mut form = vec![("message", message)];
        if let Some(url) = image {
            form.push(("attachment_url", url));
        }
        let path = format!("{comment}/{edge}");
        let made = self.inbox_send(&path, token, &form).await?;
        id_of(&made).ok_or_else(|| InboxError::Unsure("Meta sent no id.".into()))
    }

    /// Moderates a comment with the Page token: hide or show it (`is_hidden` on Facebook, `hide`
    /// on Instagram), delete it, or like it (as the Page on Facebook, `{comment}/likes`; as the
    /// account on Instagram, `{ig-user}/likes` with `comment_id`, Meta's Like API of April 2026).
    /// Facebook needs `pages_manage_engagement`, Instagram `instagram_manage_comments` and, to
    /// like, `instagram_manage_engagement`. `instagram` is the Instagram account's id.
    pub async fn moderate(
        &self,
        instagram: Option<&str>,
        token: &str,
        comment: &str,
        action: Moderate,
    ) -> Result<(), InboxError> {
        if !graph_id(comment) {
            return Err(InboxError::Invalid("not_repliable"));
        }
        let shown = |hide: bool| if hide { "true" } else { "false" };
        let likes = format!("{comment}/likes");
        let done = match (action, instagram) {
            (Moderate::Hide | Moderate::Unhide, _) => {
                let name = if instagram.is_some() {
                    "hide"
                } else {
                    "is_hidden"
                };
                let form = [(name, shown(action == Moderate::Hide))];
                self.inbox_call(Method::POST, comment, token, Some(&form))
                    .await?
            }
            (Moderate::Delete, _) => {
                match self.inbox_call(Method::DELETE, comment, token, None).await {
                    // Already gone (deleted on the platform, or by a first try whose save failed).
                    Err(InboxError::Invalid("not_found")) => return Ok(()),
                    done => done?,
                }
            }
            (Moderate::Like, None) => {
                self.inbox_call(Method::POST, &likes, token, Some(&[]))
                    .await?
            }
            (Moderate::Unlike, None) => {
                self.inbox_call(Method::DELETE, &likes, token, None).await?
            }
            // Instagram likes as the account: the comment goes in `comment_id`. Liking what is
            // liked does nothing.
            (Moderate::Like, Some(account)) if graph_id(account) => {
                let form = [("comment_id", comment)];
                self.inbox_call(
                    Method::POST,
                    &format!("{account}/likes"),
                    token,
                    Some(&form),
                )
                .await
                .map_err(instagram_like_denied)?
            }
            (Moderate::Unlike, Some(account)) if graph_id(account) => {
                let path = format!("{account}/likes?comment_id={comment}");
                self.inbox_call(Method::DELETE, &path, token, None)
                    .await
                    .map_err(instagram_like_denied)?
            }
            (Moderate::Like | Moderate::Unlike, Some(_)) => {
                return Err(InboxError::Invalid("not_supported"))
            }
        };
        match done["success"] {
            Value::Bool(false) => Err(InboxError::Meta("Meta did not do it.".into())),
            _ => Ok(()),
        }
    }

    /// A message from Page `page` (`pages_messaging`, `instagram_manage_messages`): the private
    /// reply to a comment (once per comment, within 7 days), or a DM to a person who wrote
    /// within 24 hours. `buttons` with only payloads go as quick replies; if any button opens a
    /// URL the message becomes Messenger's button template or, on Instagram, a generic template.
    /// Returns the message id.
    pub async fn message(
        &self,
        page: &str,
        token: &str,
        to: To<'_>,
        body: &str,
        (buttons, human_agent): (&[Button], bool),
        instagram: bool,
    ) -> Result<String, InboxError> {
        let has_link = buttons.iter().any(|b| b.url.is_some());
        let message = if has_link {
            // Button template text is 640 characters; a generic template's title is 80.
            let max = if instagram { 80 } else { 640 };
            if body.chars().count() > max {
                return Err(InboxError::Invalid("too_long"));
            }
            let buttons = buttons
                .iter()
                .map(Self::template_button)
                .collect::<Vec<_>>();
            if instagram {
                serde_json::json!({"attachment": {"type": "template", "payload": {
                    "template_type": "generic",
                    "elements": [{"title": body, "buttons": buttons}]
                }}})
            } else {
                serde_json::json!({"attachment": {"type": "template", "payload": {
                    "template_type": "button", "text": body, "buttons": buttons
                }}})
            }
        } else {
            let mut message = serde_json::json!({ "text": body });
            if !buttons.is_empty() {
                let quick: Vec<Value> = buttons
                    .iter()
                    .filter_map(|b| {
                        b.payload.as_ref().map(|payload| {
                            serde_json::json!({"content_type": "text", "title": b.label, "payload": payload})
                        })
                    })
                    .collect();
                message["quick_replies"] = quick.into();
            }
            message
        };
        self.send_message(page, token, to, message, human_agent)
            .await
    }

    /// One button in a button or generic template: web_url for a link, postback for a payload.
    fn template_button(b: &Button) -> Value {
        match (&b.url, &b.payload) {
            (Some(url), _) => serde_json::json!({"type": "web_url", "url": url, "title": b.label}),
            (None, Some(payload)) => {
                serde_json::json!({"type": "postback", "title": b.label, "payload": payload})
            }
            (None, None) => {
                serde_json::json!({"type": "postback", "title": b.label, "payload": ""})
            }
        }
    }

    /// A picture as a message of its own, to a person: Messenger's image attachment from a public
    /// `url` (JPEG, PNG or GIF, 8 MB at most), through the linked Page for Instagram, which takes
    /// the same message without `is_reusable`. Same window and tag rules as `message`. Returns the
    /// message id.
    pub async fn image_message(
        &self,
        (page, instagram): (&str, bool),
        token: &str,
        person: &str,
        (url, human_agent): (&str, bool),
    ) -> Result<String, InboxError> {
        let mut payload = serde_json::json!({ "url": url });
        if !instagram {
            payload["is_reusable"] = false.into();
        }
        let message = serde_json::json!({"attachment": {"type": "image", "payload": payload}});
        self.send_message(page, token, To::Person(person), message, human_agent)
            .await
    }

    /// The Send API call both kinds of message share.
    async fn send_message(
        &self,
        page: &str,
        token: &str,
        to: To<'_>,
        message: Value,
        human_agent: bool,
    ) -> Result<String, InboxError> {
        let (To::Comment(id) | To::Person(id)) = to;
        if !graph_id(page) || !graph_id(id) {
            return Err(InboxError::Invalid("not_repliable"));
        }
        let recipient = match to {
            To::Comment(id) => serde_json::json!({ "comment_id": id }),
            To::Person(id) => serde_json::json!({ "id": id }),
        }
        .to_string();
        let message = message.to_string();
        let mut form = vec![
            ("recipient", recipient.as_str()),
            ("message", message.as_str()),
        ];
        if human_agent {
            // A person answering after the 24 hours (7 days at most): only with the feature.
            form.push(("messaging_type", "MESSAGE_TAG"));
            form.push(("tag", "HUMAN_AGENT"));
        } else if matches!(to, To::Person(_)) {
            form.push(("messaging_type", "RESPONSE"));
        }
        let path = format!("{page}/messages");
        let made = self.inbox_send(&path, token, &form).await?;
        text(&made["message_id"]).ok_or_else(|| InboxError::Unsure("Meta sent no id.".into()))
    }

    /// Marks the conversation with `person` seen: Messenger's `sender_action=mark_seen` on
    /// `{page}/messages` (`pages_messaging`, and `instagram_manage_messages` for an Instagram
    /// account's conversation, which goes through the linked Page like a message). It takes no
    /// message. Once, never retried.
    pub async fn mark_seen(&self, page: &str, token: &str, person: &str) -> Result<(), InboxError> {
        if !graph_id(page) || !graph_id(person) {
            return Err(InboxError::Invalid("not_repliable"));
        }
        let recipient = serde_json::json!({ "id": person }).to_string();
        let form = [
            ("recipient", recipient.as_str()),
            ("sender_action", "mark_seen"),
        ];
        let path = format!("{page}/messages");
        self.inbox_call(Method::POST, &path, token, Some(&form))
            .await
            .map(|_| ())
    }

    /// Reacts to a message of `person` with `emoji`, or takes the reaction back with `None`:
    /// the Send API's `sender_action` `react` (a new emoji replaces the old one) or `unreact`
    /// on `{page}/messages`, for Messenger and, through the linked Page, Instagram
    /// (`pages_messaging`, `instagram_manage_messages`). Once, never retried.
    pub async fn react(
        &self,
        page: &str,
        token: &str,
        (person, message): (&str, &str),
        emoji: Option<&str>,
    ) -> Result<(), InboxError> {
        if !graph_id(page) || !graph_id(person) || !message_id(message) {
            return Err(InboxError::Invalid("not_repliable"));
        }
        let recipient = serde_json::json!({ "id": person }).to_string();
        let mut payload = serde_json::json!({ "message_id": message });
        if let Some(emoji) = emoji {
            payload["reaction"] = emoji.into();
        }
        let payload = payload.to_string();
        let form = [
            ("recipient", recipient.as_str()),
            (
                "sender_action",
                if emoji.is_some() { "react" } else { "unreact" },
            ),
            ("payload", payload.as_str()),
        ];
        let path = format!("{page}/messages");
        self.inbox_call(Method::POST, &path, token, Some(&form))
            .await
            .map(|_| ())
    }

    /// The name, handle and picture of a person who messaged: a Messenger page-scoped id, or an
    /// Instagram-scoped id. `None` when Meta will not say.
    pub async fn profile(&self, instagram: bool, token: &str, id: &str) -> Option<Profile> {
        if !graph_id(id) {
            return None;
        }
        let fields = if instagram {
            "name,username,profile_pic"
        } else {
            "name,profile_pic"
        };
        let got = self
            .get(id, token, &[("fields", fields)], "Profile")
            .await
            .ok()?;
        Some(Profile {
            name: text(&got["name"]),
            handle: text(&got["username"]),
            avatar: text(&got["profile_pic"]),
        })
    }

    /// The public link of an Instagram media.
    pub async fn permalink(&self, token: &str, media: &str) -> Option<String> {
        if !graph_id(media) {
            return None;
        }
        let got = self
            .get(media, token, &[("fields", "permalink")], "Permalink")
            .await
            .ok()?;
        text(&got["permalink"])
    }

    /// The ids a Facebook post's attachments point at: for a video or Reel post, the video id
    /// its target keeps (`reel`). Empty on any error, which is logged.
    pub async fn attached(&self, token: &str, post: &str) -> Vec<String> {
        if !graph_id(post) {
            return Vec::new();
        }
        let fields = [("fields", "attachments{target{id}}")];
        match self.get(post, token, &fields, "Attachments").await {
            Ok(got) => got["attachments"]["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| text(&a["target"]["id"]))
                .collect(),
            Err(e) => {
                tracing::warn!(error = ?e, "post attachments lookup failed");
                Vec::new()
            }
        }
    }

    /// Comments `message` on a Facebook post, photo or Reel (`pages_manage_engagement`) or an
    /// Instagram media (`instagram_manage_comments`): `POST {id}/comments` with the Page token,
    /// so it comes from the Page or the Instagram account. Returns the comment's id. Once, never
    /// retried.
    pub async fn comment(&self, token: &str, id: &str, message: &str) -> Result<String, PostError> {
        if !graph_id(id) {
            return Err(failed("This is not a Meta post id."));
        }
        let made = self
            .post(
                &format!("{id}/comments"),
                token,
                &[("message", message)],
                "Comment",
            )
            .await?;
        id_of(&made).ok_or_else(|| failed("Comment: Meta sent no id."))
    }

    /// Deletes a Facebook post, photo or Reel, or an Instagram media, with the Page token.
    pub async fn delete(&self, token: &str, id: &str) -> Result<(), PostError> {
        if !graph_id(id) {
            return Err(failed("This is not a Meta post id."));
        }
        self.call(Method::DELETE, id, Some(token), (&[], None), "Delete")
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A mock Graph API whose carousel container stays `IN_PROGRESS` for `slow` checks.
    async fn slow_carousel(slow: usize) -> (Meta, std::sync::Arc<std::sync::Mutex<usize>>) {
        use axum::{extract::Path, routing::get, routing::post, Json, Router};
        let checks = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let seen = checks.clone();
        let made = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let router = Router::new()
            .route(
                "/v1.0/{ig}/media",
                post(move || {
                    let made = made.clone();
                    async move {
                        let n = made.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        Json(json!({"id": format!("{}", 100 + n)}))
                    }
                }),
            )
            .route(
                "/v1.0/{ig}/media_publish",
                post(|| async { Json(json!({"id": "9001"})) }),
            )
            .route(
                "/v1.0/{id}",
                get(move |Path(id): Path<String>| {
                    let seen = seen.clone();
                    async move {
                        // Items are 100 to 106; the carousel is 107.
                        if id == "107" {
                            let mut n = seen.lock().unwrap();
                            *n += 1;
                            if *n <= slow {
                                return Json(json!({"status_code": "IN_PROGRESS"}));
                            }
                        }
                        Json(json!({"status_code": "FINISHED",
                            "permalink": "https://www.instagram.com/p/X/"}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        crate::http::task::spawn(async move { axum::serve(listener, router).await });
        let mut m = Meta::new(None, "v1.0").unwrap();
        m.graph_url = base;
        m.poll_every = Duration::from_millis(20);
        (m, checks)
    }

    /// The pictures go up side by side and the first ones answer last; the album still names
    /// them in its own order, is published once, and not at all when one is refused.
    #[tokio::test]
    async fn an_album_keeps_its_order_and_a_refused_picture_stops_it() {
        use axum::{
            extract::{Form, Path},
            http::StatusCode,
            routing::post,
            Json, Router,
        };
        type Fields = std::collections::HashMap<String, String>;
        let posts = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Fields>::new()));
        let seen = posts.clone();
        let router = Router::new().route(
            "/v1.0/{node}/{edge}",
            post(
                move |Path(_): Path<(String, String)>, Form(form): Form<Fields>| {
                    let seen = seen.clone();
                    async move {
                        // Picture `n` of the album has the id `100 + n`; the post's own is 200.
                        let link = form.get("url").cloned();
                        let Some(link) = link else {
                            seen.lock().unwrap().push(form);
                            return (StatusCode::OK, Json(json!({"id": "200"})));
                        };
                        let name = link.rsplit('/').next().unwrap().to_owned();
                        let n: u64 = name.trim_end_matches(".jpg").parse().unwrap();
                        tokio::time::sleep(Duration::from_millis(100 - 10 * n)).await;
                        if link.contains("bad") {
                            let body =
                                json!({"error": {"code": 100, "message": format!("no {n}")}});
                            return (StatusCode::BAD_REQUEST, Json(body));
                        }
                        (StatusCode::OK, Json(json!({"id": (100 + n).to_string()})))
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        crate::http::task::spawn(async move { axum::serve(listener, router).await });
        let mut m = Meta::new(None, "v1.0").unwrap();
        m.graph_url = base;
        m.poll_every = Duration::from_millis(5);
        let item = |url| Item {
            url,
            video: false,
            alt: "",
        };
        let urls: Vec<String> = (1..=5).map(|i| format!("https://x.test/{i}.jpg")).collect();
        let good: Vec<Item<'_>> = urls.iter().map(|u| item(u.as_str())).collect();
        m.publish_facebook("1", "tok", "hi", &good).await.unwrap();
        {
            let posts = posts.lock().unwrap();
            assert_eq!(posts.len(), 1);
            for i in 0..5 {
                assert_eq!(
                    posts[0][&format!("attached_media[{i}]")],
                    format!("{{\"media_fbid\":\"{}\"}}", 101 + i)
                );
            }
        }
        let mut bad = good;
        bad[1] = item("https://x.test/bad/2.jpg");
        bad[2] = item("https://x.test/bad/3.jpg");
        let err = m.publish_facebook("1", "tok", "hi", &bad).await.err();
        assert!(
            matches!(&err, Some(PostError::Failed(e)) if e.contains("no 2")),
            "{err:?}"
        );
        assert_eq!(posts.lock().unwrap().len(), 1, "nothing more was made");
    }

    #[tokio::test]
    async fn media_id_not_available_at_publish_is_unsent_and_retryable() {
        use axum::{
            extract::Path,
            routing::{get, post},
            Json, Router,
        };
        let router = Router::new()
            .route(
                "/v1.0/{ig}/media",
                post(|| async { Json(json!({"id": "101"})) }),
            )
            .route(
                "/v1.0/{ig}/media_publish",
                post(|| async {
                    (
                        axum::http::StatusCode::BAD_REQUEST,
                        Json(json!({"error": {
                            "message": "Media ID is not available",
                            "type": "OAuthException",
                            "code": 100
                        }})),
                    )
                }),
            )
            .route(
                "/v1.0/{id}",
                get(|Path(_id): Path<String>| async { Json(json!({"status_code": "FINISHED"})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        crate::http::task::spawn(async move { axum::serve(listener, router).await });
        let mut m = Meta::new(None, "v1.0").unwrap();
        m.graph_url = base;
        m.poll_every = Duration::from_millis(20);
        let items = [Item {
            url: "https://x.test/a.jpg",
            video: false,
            alt: "",
        }];
        let err = m
            .publish_instagram("1", "tok", "hi", &items, None)
            .await
            .unwrap_err();
        let PostError::Failed(msg) = err else {
            panic!("expected Failed");
        };
        assert!(msg.contains("Media ID is not available"), "{msg}");
        assert!(msg.contains(crate::services::connectors::UNSENT), "{msg}");
        assert!(crate::services::publish::retry_safe(&msg), "{msg}");
    }

    #[tokio::test]
    async fn a_refused_trial_reel_says_metas_words_not_reconnect() {
        use axum::{http::StatusCode, routing::post, Json, Router};
        let router = Router::new().route(
            "/v1.0/{ig}/media",
            post(|| async {
                let body =
                    json!({"error": {"code": 10, "message": "Not eligible for trial reels"}});
                (StatusCode::BAD_REQUEST, Json(body))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        crate::http::task::spawn(async move { axum::serve(listener, router).await });
        let mut m = Meta::new(None, "v1.0").unwrap();
        m.graph_url = base;
        let items = [Item {
            url: "https://x.test/v.mp4",
            video: true,
            alt: "",
        }];
        let trial = Some("MANUAL".to_owned());
        let got = TRIAL
            .scope(trial, m.publish_instagram("1", "tok", "hi", &items, None))
            .await;
        match got {
            Err(PostError::Failed(e)) => {
                assert!(
                    e.starts_with("Instagram did not take this as a trial reel"),
                    "{e}"
                );
                assert!(e.contains("Not eligible for trial reels"), "{e}");
            }
            other => panic!("{:?}", other.err()),
        }
        // Without a trial the same refusal is a missing permission, as before.
        let got = m.publish_instagram("1", "tok", "hi", &items, None).await;
        assert!(matches!(got, Err(PostError::Denied)), "{:?}", got.err());
    }

    #[test]
    fn reel_checks_start_close_together_and_end_at_the_bound() {
        let every = Duration::from_secs(5);
        let mut left = every * REEL_STEPS;
        let mut waits = Vec::new();
        while let Some(wait) = reel_wait(every, waits.len() as u32 + 1, left) {
            left -= wait;
            waits.push(wait.as_secs_f64());
        }
        assert_eq!(waits[..4], [2.0, 2.5, 3.0, 3.5]);
        assert!(waits.iter().all(|w| *w <= 10.0), "{waits:?}");
        assert_eq!(waits.iter().sum::<f64>(), 240.0);
        // 32 checks at most: the first, and one after each wait.
        assert_eq!(waits.len(), 31);
        // A bound that has already passed still leaves the least number of checks.
        assert!(reel_wait(every, POLLS - 1, Duration::ZERO).is_some());
        assert!(reel_wait(every, POLLS, Duration::ZERO).is_none());
    }

    /// A Reel is finished (published) once and only when Meta has the file; one that never gets
    /// there is given up and never published.
    #[tokio::test]
    async fn a_slow_reel_is_published_once_and_a_stuck_one_never() {
        use axum::{extract::Form, routing::get, routing::post, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        for (slow, published) in [(6, 1), (usize::MAX, 0)] {
            let checks = std::sync::Arc::new(AtomicUsize::new(0));
            let finished = std::sync::Arc::new(AtomicUsize::new(0));
            let (seen, ends) = (checks.clone(), finished.clone());
            type Fields = std::collections::HashMap<String, String>;
            let router =
                Router::new()
                    .route(
                        "/v1.0/{page}/video_reels",
                        post(move |Form(form): Form<Fields>| {
                            if form["upload_phase"] == "finish" {
                                ends.fetch_add(1, Ordering::SeqCst);
                            }
                            async { Json(json!({"video_id": "55", "success": true})) }
                        }),
                    )
                    .route(
                        "/video-upload/v1.0/{id}",
                        post(|| async { Json(json!({"success": true})) }),
                    )
                    .route(
                        "/v1.0/{id}",
                        get(move || {
                            let done = seen.fetch_add(1, Ordering::SeqCst) >= slow;
                            let phase = if done { "complete" } else { "in_progress" };
                            async move {
                                Json(json!({"status": {"uploading_phase": {"status": phase}}}))
                            }
                        }),
                    );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            crate::http::task::spawn(async move { axum::serve(listener, router).await });
            let mut m = Meta::new(None, "v1.0").unwrap();
            m.graph_url = base.clone();
            m.rupload_url = base;
            m.poll_every = Duration::from_millis(5);
            let items = [Item {
                url: "https://x.test/v.mp4",
                video: true,
                alt: "",
            }];
            let got = m.publish_facebook("1", "tok", "hi", &items).await;
            assert_eq!(got.is_ok(), published == 1, "{:?}", got.err());
            assert_eq!(finished.load(Ordering::SeqCst), published);
            if published == 1 {
                assert_eq!(checks.load(Ordering::SeqCst), slow + 1);
            }
        }
    }

    #[tokio::test]
    async fn a_slow_seven_image_carousel_goes_out_on_its_first_attempt() {
        let urls: Vec<String> = (0..7).map(|i| format!("https://x.test/{i}.jpg")).collect();
        let items: Vec<Item<'_>> = urls
            .iter()
            .map(|u| Item {
                url: u,
                video: false,
                alt: "",
            })
            .collect();
        // 8 checks over about 3 minutes in real time: the old wait gave the carousel 5 (50 s).
        let (m, checks) = slow_carousel(8).await;
        let (id, _) = m
            .publish_instagram("1", "tok", "hi", &items, None)
            .await
            .unwrap();
        assert_eq!(id, "9001");
        assert_eq!(*checks.lock().unwrap(), 9);
        // Still bounded: one that never finishes gives up.
        let (m, _) = slow_carousel(usize::MAX).await;
        let err = m.publish_instagram("1", "tok", "hi", &items, None).await;
        assert!(
            matches!(&err, Err(PostError::Failed(e)) if e.contains("did not finish processing")),
            "{:?}",
            err.err()
        );
    }

    #[test]
    fn an_instagram_like_refused_for_a_permission_says_how_to_grant_it() {
        let said = instagram_like_denied(InboxError::MetaDenied("(#10) no".into()));
        let InboxError::MetaDenied(text) = said else {
            panic!("a permission refusal stays one")
        };
        assert!(text.contains("instagram_manage_engagement") && text.contains("(#10) no"));
        assert_eq!(
            instagram_like_denied(InboxError::RateLimited),
            InboxError::RateLimited
        );
    }

    #[test]
    fn refused_messages_are_worded_for_the_inbox() {
        let refused = |code: i64, sub: Option<i64>| {
            let body = json!({"error": {"message": "nope", "code": code, "error_subcode": sub}});
            inbox_error(Refused::Graph(reqwest::StatusCode::BAD_REQUEST, body))
        };
        assert_eq!(
            refused(10, Some(2_018_278)),
            InboxError::Invalid("outside_window")
        );
        assert_eq!(
            refused(10, Some(2_534_022)),
            InboxError::Invalid("outside_window")
        );
        assert_eq!(refused(613, None), InboxError::RateLimited);
        assert_eq!(refused(551, None), InboxError::Invalid("dm_unavailable"));
        assert_eq!(
            refused(100, Some(2_018_001)),
            InboxError::Invalid("dm_unavailable")
        );
        assert_eq!(refused(190, None), InboxError::MetaReconnect);
        // A comment that is gone, by Graph's "does not exist" (code 100, subcode 33).
        assert_eq!(refused(100, Some(33)), InboxError::Invalid("not_found"));
        for policy in [10, 200, 230, 299] {
            assert_eq!(
                refused(policy, None),
                InboxError::MetaDenied("nope".into()),
                "{policy}"
            );
        }
        assert_eq!(refused(100, None), InboxError::Meta("nope".into()));
        assert_eq!(
            inbox_error(Refused::Unreachable),
            InboxError::Meta("Meta could not be reached.".into())
        );
    }

    #[test]
    fn the_dialog_url_carries_the_version_scopes_and_state() {
        let m = Meta::new(Some(("app".into(), "secret".into())), "v26.0").unwrap();
        let url = m
            .authorize_url("https://api.example/connect/meta/callback", "st")
            .unwrap();
        let parsed = Url::parse(&url).unwrap();
        let q: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(parsed.host_str(), Some("www.facebook.com"));
        assert_eq!(parsed.path(), "/v26.0/dialog/oauth");
        assert_eq!(q["client_id"], "app");
        assert_eq!(q["state"], "st");
        assert!(q["scope"].starts_with("pages_show_list,pages_read_engagement,"));
        assert!(q["scope"].contains("instagram_manage_contents"));
        assert!(!url.contains("secret"));
        assert!(Meta::new(None, "v26.0")
            .unwrap()
            .authorize_url("https://x", "st")
            .is_none());
        for bad in ["26.0", "v26", "v26.x", "v/26.0", ""] {
            assert!(Meta::new(None, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn pages_keep_their_instagram_account_and_need_a_token() {
        let p = page(&json!({"id": "101", "name": "Cafe", "access_token": "pt",
            "picture": {"data": {"url": "https://scontent.example/p.jpg"}},
            "instagram_business_account": {"id": "1784", "username": "cafe"}}))
        .unwrap();
        assert_eq!(p.id, "101");
        assert_eq!(
            p.picture_url.as_deref(),
            Some("https://scontent.example/p.jpg")
        );
        let ig = p.instagram.unwrap();
        assert_eq!(
            (ig.id.as_str(), ig.username.as_deref()),
            ("1784", Some("cafe"))
        );
        assert!(page(&json!({"id": "101", "name": "Cafe"})).is_none());
        assert!(page(&json!({"id": "../x", "name": "C", "access_token": "t"})).is_none());
        let plain = page(&json!({"id": 7, "name": "C", "access_token": "t"})).unwrap();
        assert!(plain.instagram.is_none());
        assert!(graph_id("101_202") && !graph_id("") && !graph_id("1/2"));
    }
}
