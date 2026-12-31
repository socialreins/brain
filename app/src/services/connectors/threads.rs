//! Threads (graph.threads.com): the OAuth code swap for a 60-day token, its refresh, the
//! profile, and publishing. A post is a container (`TEXT`, `IMAGE`, `VIDEO`, or `CAROUSEL` of
//! containers), polled until Threads has fetched its media, then published. Media goes by public
//! URL: Threads downloads it itself. Errors carry no URL, token or secret.
use std::time::Duration;

use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::Value;

use super::bluesky::{InboxError, PostError};
use crate::services::provider_apps::{Creds, Word};

const AUTH_URL: &str = "https://threads.com/oauth/authorize";
const GRAPH_URL: &str = "https://graph.threads.com";
const VERSION: &str = "v1.0";
/// `threads_read_replies` (read replies to our posts and our own replies) and
/// `threads_manage_mentions` (read posts that tag us) feed the inbox; `threads_manage_replies`
/// writes a reply and hides or shows one; `threads_manage_insights` reads a post's counts for
/// Analytics. The last four are not yet in the Meta App Review: until they are, only the app's
/// testers can grant them.
pub(crate) const SCOPES: &str =
    "threads_basic,threads_content_publish,threads_manage_replies,threads_delete,\
threads_read_replies,threads_manage_mentions,threads_manage_insights";
/// What a reply, a mention or a post in the context above one carries.
const POST_FIELDS: &str = "id,text,username,permalink,timestamp,media_type,media_url,\
thumbnail_url,gif_url,is_reply,is_reply_owned_by_me,replied_to,root_post,has_replies,\
profile_picture_url";
/// A long-lived token lasts 60 days; used when Threads leaves `expires_in` out.
const DEFAULT_EXPIRES_IN: i64 = 60 * 24 * 3600;
/// Container status checks: now, then after 1, 2, ... `POLLS - 1` times `poll_every`.
const POLLS: u32 = 7;
/// Longest one post (container, polls, the wait and the publish) may take.
pub const PUBLISH_TIMEOUT: Duration = Duration::from_secs(360);
/// Image and video types Threads takes.
pub const MEDIA_TYPES: [&str; 4] = ["image/jpeg", "image/png", "video/mp4", "video/quicktime"];

/// The Threads app (`THREADS_APP_ID`, `THREADS_APP_SECRET`) and the Graph API. No `Debug`: it
/// holds the secret.
#[derive(Clone)]
pub struct Threads {
    /// `(app id, app secret)`; connecting needs them, publishing with a stored token does not.
    app: Creds,
    /// Tests point these at a mock.
    pub auth_url: String,
    pub graph_url: String,
    /// Between a finished container and its publish: a finished text container still failed
    /// when published sooner than about 30 seconds. Tests shorten it, and `poll_every`.
    pub publish_wait: Duration,
    pub poll_every: Duration,
    /// `THREADS_WEBHOOK_VERIFY_TOKEN`: turns on `GET /webhooks/threads`, the handshake when the
    /// webhook is registered in the Threads app.
    pub webhook_token: Option<String>,
    /// A verify token saved in the admin console: it replaces `webhook_token` while set.
    webhook_saved: Word,
    client: reqwest::Client,
}

/// A long-lived token and its lifetime in seconds.
pub struct Token {
    pub access_token: String,
    pub expires_in: i64,
}

#[derive(Deserialize)]
pub struct Profile {
    pub id: String,
    pub username: Option<String>,
    pub name: Option<String>,
    pub threads_profile_picture_url: Option<String>,
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    expires_in: Option<i64>,
}

/// One image or video by public URL.
pub struct Item<'a> {
    pub url: &'a str,
    pub video: bool,
    /// An image's alt text; empty for none, and ignored for a video.
    pub alt: &'a str,
}

fn failed(msg: impl Into<String>) -> PostError {
    PostError::Failed(msg.into())
}

/// The Graph API's own words for a refused call (Threads and Meta), without links (they may carry
/// a token), cut short.
pub(super) fn reason(body: &Value, status: reqwest::StatusCode) -> String {
    let msg = body["error"]["message"]
        .as_str()
        .or(body["error_message"].as_str())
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

/// The token is expired, revoked or missing a permission: only a new sign-in helps.
/// Code 190: the token itself is expired or revoked.
pub(super) fn token_dead(body: &Value) -> bool {
    body["error"]["code"].as_i64() == Some(190)
}

/// Codes 10 and 200 to 299: a permission is missing, which says nothing about the token.
fn denied(body: &Value) -> bool {
    body["error"]["code"]
        .as_i64()
        .is_some_and(|c| c == 10 || (200..300).contains(&c))
}

/// What connecting a profile says when Threads will not let it use apps at all.
pub const NOT_ELIGIBLE: &str = "Threads lets only public profiles of people 18 or older use apps.";

/// Threads' "this profile isn't eligible to use the Threads API": from 2027-03-22 it answers this
/// for a private profile or one of a person under 18, and revokes the tokens such a profile gave.
/// Meta announced the sentence by mail and documents no code for it (read 2026-12-23), so the
/// words are what tells it, whatever the code. Both parts are asked for: other refusals say
/// "eligible" about a post.
fn not_eligible(body: &Value) -> bool {
    let msg = body["error"]["message"]
        .as_str()
        .or(body["error_message"].as_str())
        .unwrap_or_default()
        .to_lowercase();
    msg.contains("eligible") && msg.contains("threads api")
}

/// What a Graph refusal means for the account: `Reconnect` for a dead token, `Denied` for a
/// missing permission, else nothing.
pub(super) fn dead_or_denied(body: &Value) -> Option<PostError> {
    if token_dead(body) {
        Some(PostError::Reconnect)
    } else {
        denied(body).then_some(PostError::Denied)
    }
}

impl Threads {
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
            graph_url: GRAPH_URL.into(),
            publish_wait: Duration::from_secs(30),
            poll_every: Duration::from_secs(5),
            webhook_token: None,
            webhook_saved: Word::new(None),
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

    /// Where `GET /connections/threads/redirect` sends the browser; `None` when not configured.
    pub fn authorize_url(&self, redirect_uri: &str, state: &str) -> Option<String> {
        let (id, _) = self.app.get()?;
        let params = [
            ("client_id", id.as_str()),
            ("redirect_uri", redirect_uri),
            ("scope", SCOPES),
            ("response_type", "code"),
            ("state", state),
        ];
        Url::parse_with_params(&self.auth_url, params)
            .ok()
            .map(String::from)
    }

    /// One Graph call: the JSON answer, `Reconnect` when the token is refused, else `Failed`
    /// with `step` and Threads' reason.
    async fn call(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        query: &[(&str, &str)],
        form: Option<&[(&str, &str)]>,
        step: &str,
    ) -> Result<Value, PostError> {
        self.call_status(method, path, token, query, form, step)
            .await
            .map_err(|(e, _)| e)
    }

    /// `call`, saying with a failure whether it is a refusal about the request itself (a bad
    /// parameter: a `4xx` that is no token, permission or rate limit problem).
    async fn call_status(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        query: &[(&str, &str)],
        form: Option<&[(&str, &str)]>,
        step: &str,
    ) -> Result<Value, (PostError, bool)> {
        let mut req = self
            .client
            .request(method, format!("{}/{path}", self.graph_url))
            .query(query);
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        if let Some(f) = form {
            req = req.form(f);
        }
        let res = req.send().await.map_err(|e| {
            let sure = crate::services::connectors::never_sent(&e);
            tracing::warn!(error = %e.without_url(), step, "threads call failed");
            let msg = format!("{step}: Threads could not be reached.");
            (failed(super::unsent(msg, sure)), false)
        })?;
        let status = res.status();
        let body: Value = res.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        // While connecting, say why; later it is a token that no longer works, and connecting
        // again tells the person the reason.
        if not_eligible(&body) {
            let connecting = matches!(step, "Code" | "Token" | "Profile");
            let e = if connecting {
                failed(NOT_ELIGIBLE)
            } else {
                PostError::Reconnect
            };
            return Err((e, false));
        }
        if let Some(refusal) = dead_or_denied(&body) {
            return Err((refusal, false));
        }
        // A rate limit refused the call, so nothing was posted.
        if super::graph_rate_limited(status, &body) {
            let msg = format!("{step}: {RATE_LIMITED}");
            return Err((failed(super::unsent(msg, true)), false));
        }
        let msg = format!("{step}: {}", reason(&body, status));
        let about = super::meta::about_the_request(status, &body);
        Err((failed(super::answered(msg, step, status, false)), about))
    }

    /// Swaps an authorization code for a short-lived token, then that for a 60-day one.
    pub async fn exchange(&self, code: &str, redirect_uri: &str) -> Result<Token, PostError> {
        let Some((id, secret)) = self.app.get() else {
            return Err(failed("Threads is not set up."));
        };
        let form = [
            ("client_id", id.as_str()),
            ("client_secret", secret.as_str()),
            ("grant_type", "authorization_code"),
            ("redirect_uri", redirect_uri),
            ("code", code),
        ];
        let short = self
            .call(
                Method::POST,
                "oauth/access_token",
                None,
                &[],
                Some(&form),
                "Code",
            )
            .await?;
        let short = short["access_token"]
            .as_str()
            .ok_or_else(|| failed("Code: Threads sent no token."))?;
        // Threads takes these only as a GET query; `call` keeps the URL out of every error.
        let query = [
            ("grant_type", "th_exchange_token"),
            ("client_secret", secret.as_str()),
            ("access_token", short),
        ];
        let long = self
            .call(Method::GET, "access_token", None, &query, None, "Token")
            .await?;
        token(long)
    }

    /// Extends a long-lived token (at least a day old, not yet expired) by another 60 days.
    pub async fn refresh(&self, access_token: &str) -> Result<Token, PostError> {
        let query = [
            ("grant_type", "th_refresh_token"),
            ("access_token", access_token),
        ];
        let answer = self
            .call(
                Method::GET,
                "refresh_access_token",
                None,
                &query,
                None,
                "Refresh",
            )
            .await?;
        token(answer)
    }

    pub async fn me(&self, access_token: &str) -> Result<Profile, PostError> {
        let fields = [("fields", "id,username,name,threads_profile_picture_url")];
        let me = self
            .call(
                Method::GET,
                &format!("{VERSION}/me"),
                Some(access_token),
                &fields,
                None,
                "Profile",
            )
            .await?;
        serde_json::from_value(me).map_err(|_| failed("Profile: Threads sent no id."))
    }

    /// Publishes as `user`, as a reply to `reply_to` when given; returns the post's id and,
    /// when Threads tells it, its permalink.
    pub async fn publish_post(
        &self,
        user: &str,
        token: &str,
        text: &str,
        media: &[Item<'_>],
        reply_to: Option<&str>,
    ) -> Result<(String, Option<String>), PostError> {
        let (id, link, _) = self
            .publish_quoting(user, token, text, media, reply_to, None)
            .await?;
        Ok((id, link))
    }

    /// `publish_post` quoting the post `quote`; also whether it did. A quoted post that is gone
    /// makes the container fail: it is made again without the quote (a container is not a post).
    pub async fn publish_quoting(
        &self,
        user: &str,
        token: &str,
        text: &str,
        media: &[Item<'_>],
        reply_to: Option<&str>,
        quote: Option<&str>,
    ) -> Result<(String, Option<String>, bool), PostError> {
        let mut top: Vec<(&str, String)> = Vec::new();
        if !text.is_empty() {
            top.push(("text", text.to_owned()));
        }
        if let Some(r) = reply_to {
            top.push(("reply_to_id", r.to_owned()));
        }
        let mut quoted = quote.is_some();
        if let Some(q) = quote {
            top.push(("quote_post_id", q.to_owned()));
        }
        let container = match self.top_container(user, token, &top, media).await {
            Ok(container) => container,
            Err(e) => match quote {
                Some(q) if self.gone(token, q).await => {
                    quoted = false;
                    top.retain(|(k, _)| *k != "quote_post_id");
                    self.top_container(user, token, &top, media).await?
                }
                _ => return Err(e),
            },
        };
        self.finished(token, std::slice::from_ref(&container))
            .await?;
        super::idle(self.publish_wait).await;
        let form = [("creation_id", container.as_str())];
        let made = self
            .call(
                Method::POST,
                &format!("{VERSION}/{user}/threads_publish"),
                Some(token),
                &[],
                Some(&form),
                "Publish",
            )
            .await?;
        let id =
            id_of(&made).ok_or_else(|| failed(super::in_doubt("Publish: Threads sent no id.")))?;
        let link = self.permalink(token, &id).await;
        Ok((id, link, quoted))
    }

    /// Best effort: the post is up, so a failed lookup only leaves the link out.
    async fn permalink(&self, token: &str, id: &str) -> Option<String> {
        let fields = [("fields", "permalink")];
        let link = self
            .call(
                Method::GET,
                &format!("{VERSION}/{id}"),
                Some(token),
                &fields,
                None,
                "Link",
            )
            .await;
        link.ok().and_then(|v| {
            v["permalink"]
                .as_str()
                .filter(|l| l.starts_with("https://"))
                .map(str::to_owned)
        })
    }

    /// The container of the post itself: its text and media, one item or a carousel.
    async fn top_container(
        &self,
        user: &str,
        token: &str,
        top: &[(&str, String)],
        media: &[Item<'_>],
    ) -> Result<String, PostError> {
        let mut top = top.to_vec();
        match media {
            [] => {
                top.push(("media_type", "TEXT".into()));
                self.container(user, token, &top).await
            }
            [one] => {
                top.extend(item(one));
                self.container_alt(user, token, &top, (1, one)).await
            }
            many => {
                let mut children = Vec::new();
                for (i, m) in many.iter().enumerate() {
                    let mut p = item(m);
                    p.push(("is_carousel_item", "true".into()));
                    children.push(self.container_alt(user, token, &p, (i + 1, m)).await?);
                }
                self.finished(token, &children).await?;
                top.push(("media_type", "CAROUSEL".into()));
                top.push(("children", children.join(",")));
                self.container(user, token, &top).await
            }
        }
    }

    /// Whether Threads says there is no such post (a refusal about the request itself, never a
    /// call that got no clear answer).
    async fn gone(&self, token: &str, id: &str) -> bool {
        let fields = [("fields", "id")];
        let path = format!("{VERSION}/{id}");
        let read = self
            .call_status(Method::GET, &path, Some(token), &fields, None, "Status")
            .await;
        matches!(read, Err((_, true)))
    }

    /// Reposts the post `id`; the repost's own id.
    pub async fn repost(&self, token: &str, id: &str) -> Result<String, PostError> {
        let path = format!("{VERSION}/{id}/repost");
        let made = self
            .call(Method::POST, &path, Some(token), &[], None, "Publish")
            .await?;
        id_of(&made).ok_or_else(|| failed(super::in_doubt("Publish: Threads sent no id.")))
    }

    /// `container` for image number `n` with its alt text (`alt_text`). A container is not a
    /// post, so one Threads refuses with the alt text is made again without it, and the target
    /// says so.
    async fn container_alt(
        &self,
        user: &str,
        token: &str,
        params: &[(&str, String)],
        (n, m): (usize, &Item<'_>),
    ) -> Result<String, PostError> {
        if m.alt.is_empty() || m.video {
            return self.container(user, token, params).await;
        }
        let mut with = params.to_vec();
        with.push(("alt_text", m.alt.to_owned()));
        let form: Vec<(&str, &str)> = with.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let path = format!("{VERSION}/{user}/threads");
        let made = self
            .call_status(Method::POST, &path, Some(token), &[], Some(&form), "Create")
            .await;
        match made {
            Ok(made) => id_of(&made).ok_or_else(|| failed("Create: Threads sent no id.")),
            // Only a refusal about the request itself (a bad parameter) is taken to be about the
            // alt text; a rate limit, a timeout or a server error is not made again here.
            Err((e, true)) => {
                super::alt_note(n, &e);
                self.container(user, token, params).await
            }
            Err((e, false)) => Err(super::before_post(e)),
        }
    }

    async fn container(
        &self,
        user: &str,
        token: &str,
        params: &[(&str, String)],
    ) -> Result<String, PostError> {
        let form: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let made = self
            .call(
                Method::POST,
                &format!("{VERSION}/{user}/threads"),
                Some(token),
                &[],
                Some(&form),
                "Create",
            )
            .await
            .map_err(super::before_post)?;
        id_of(&made).ok_or_else(|| failed("Create: Threads sent no id."))
    }

    /// Polls containers until all are `FINISHED`, within one shared bound, longer for a large
    /// video (`extra_polls`).
    async fn finished(&self, token: &str, containers: &[String]) -> Result<(), PostError> {
        let mut left: Vec<&String> = containers.iter().collect();
        let polls = POLLS + super::extra_polls();
        for i in 1..=polls {
            let mut still = Vec::new();
            for c in left {
                let fields = [("fields", "status,error_message")];
                let s = self
                    .call(
                        Method::GET,
                        &format!("{VERSION}/{c}"),
                        Some(token),
                        &fields,
                        None,
                        "Status",
                    )
                    .await
                    .map_err(super::before_post)?;
                match s["status"].as_str() {
                    Some("FINISHED") => {}
                    Some(code @ ("ERROR" | "EXPIRED")) => {
                        let why = s["error_message"].as_str().unwrap_or(code);
                        let why: String = why.chars().take(200).collect();
                        return Err(failed(format!(
                            "Threads could not process the media: {why}"
                        )));
                    }
                    _ => still.push(c),
                }
            }
            left = still;
            if left.is_empty() {
                return Ok(());
            }
            if i < polls {
                super::idle(self.poll_every * i.min(POLLS)).await;
            }
        }
        Err(failed(
            "Threads did not finish processing the media in time.",
        ))
    }

    /// Needs `threads_delete`; Threads allows 100 deletes a day per profile.
    pub async fn delete_post(&self, token: &str, id: &str) -> Result<(), PostError> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(failed("This is not a Threads post id."));
        }
        self.call(
            Method::DELETE,
            &format!("{VERSION}/{id}"),
            Some(token),
            &[],
            None,
            "Delete",
        )
        .await
        .map(|_| ())
    }
}

/// What a refused publish says of a rate limit; `threads_inbox::send` turns it into `RateLimited`.
pub const RATE_LIMITED: &str = "Threads is rate limiting this account.";

impl Threads {
    /// One call for the inbox: the JSON answer, or what the refusal means to a person
    /// (`ThreadsReconnect` for a dead token, `ThreadsDenied` for a missing permission,
    /// `RateLimited`, else `Threads` with the reason). Nothing is retried.
    async fn inbox_call(
        &self,
        method: Method,
        path: &str,
        token: &str,
        query: &[(&str, &str)],
        form: Option<&[(&str, &str)]>,
    ) -> Result<Value, InboxError> {
        let mut req = self
            .client
            .request(method, format!("{}/{VERSION}/{path}", self.graph_url))
            .query(query)
            .bearer_auth(token);
        let reads = form.is_none();
        // A write keeps the client's longer limit: one cut short may have gone out.
        match form {
            Some(f) => req = req.form(f),
            None => req = req.timeout(super::INBOX_READ_LIMIT),
        }
        let res = req.send().await.map_err(|e| {
            tracing::warn!(error = %e.without_url(), "threads inbox call failed");
            InboxError::Threads("Threads could not be reached.".into())
        })?;
        let status = res.status();
        let body: Value = res.json().await.unwrap_or(Value::Null);
        if reads && super::unread(status, &body) {
            return Err(InboxError::Threads(
                "Threads' answer could not be read.".into(),
            ));
        }
        if status.is_success() {
            return Ok(body);
        }
        if super::graph_rate_limited(status, &body) {
            return Err(InboxError::RateLimited);
        }
        if not_eligible(&body) {
            return Err(InboxError::ThreadsReconnect);
        }
        Err(match dead_or_denied(&body) {
            Some(PostError::Reconnect) => InboxError::ThreadsReconnect,
            Some(_) => InboxError::ThreadsDenied,
            None if status.as_u16() == 401 => InboxError::ThreadsReconnect,
            None => InboxError::Threads(reason(&body, status)),
        })
    }

    /// The account's own posts since `since` (a date), newest first, one page; `has_replies`
    /// says which have replies to read. Needs `threads_basic`.
    pub async fn my_posts(
        &self,
        user: &str,
        token: &str,
        since: &str,
        after: Option<&str>,
    ) -> Result<Value, InboxError> {
        let mut q = vec![
            ("fields", "id,timestamp,has_replies"),
            ("since", since),
            ("limit", "50"),
        ];
        q.extend(after.map(|a| ("after", a)));
        self.inbox_call(Method::GET, &format!("{user}/threads"), token, &q, None)
            .await
    }

    /// The account's own posts between two unix times, newest first, one page of 50, with their
    /// text and link (`unknown_outcome`). Needs `threads_basic`.
    pub async fn posts_between(
        &self,
        user: &str,
        token: &str,
        (since, until): (i64, i64),
    ) -> Result<Value, InboxError> {
        let (since, until) = (since.to_string(), until.to_string());
        let q = [
            ("fields", "id,text,permalink,timestamp"),
            ("since", since.as_str()),
            ("until", until.as_str()),
            ("limit", "50"),
        ];
        self.inbox_call(Method::GET, &format!("{user}/threads"), token, &q, None)
            .await
    }

    /// The account's own replies between two unix times, as `posts_between` gives its posts, each
    /// with the post it answers (`replied_to`). Needs `threads_read_replies`.
    pub async fn replies_between(
        &self,
        user: &str,
        token: &str,
        (since, until): (i64, i64),
    ) -> Result<Value, InboxError> {
        let (since, until) = (since.to_string(), until.to_string());
        let q = [
            ("fields", "id,text,permalink,timestamp,replied_to"),
            ("since", since.as_str()),
            ("until", until.as_str()),
            ("limit", "50"),
        ];
        self.inbox_call(Method::GET, &format!("{user}/replies"), token, &q, None)
            .await
    }

    /// Every reply under the post `media`, at any depth, newest first, one page. Needs
    /// `threads_read_replies`.
    pub async fn conversation(
        &self,
        token: &str,
        media: &str,
        after: Option<&str>,
    ) -> Result<Value, InboxError> {
        let mut q = vec![("fields", POST_FIELDS), ("limit", "50")];
        q.extend(after.map(|a| ("after", a)));
        let path = format!("{media}/conversation");
        self.inbox_call(Method::GET, &path, token, &q, None).await
    }

    /// One reply of the account's, just to learn whether `threads_read_replies` was granted.
    pub async fn probe_replies(&self, user: &str, token: &str) -> Result<(), InboxError> {
        let q = [("fields", "id"), ("limit", "1")];
        let path = format!("{user}/replies");
        self.inbox_call(Method::GET, &path, token, &q, None)
            .await
            .map(|_| ())
    }

    /// Public posts that tag the account, since `since` (Unix seconds), one page. Needs
    /// `threads_manage_mentions`; without advanced access only a tester's mentions come.
    pub async fn mentions(
        &self,
        user: &str,
        token: &str,
        since: i64,
        after: Option<&str>,
    ) -> Result<Value, InboxError> {
        let since = since.to_string();
        let mut q = vec![("fields", POST_FIELDS), ("since", &since), ("limit", "50")];
        q.extend(after.map(|a| ("after", a)));
        let path = format!("{user}/mentions");
        self.inbox_call(Method::GET, &path, token, &q, None).await
    }

    /// The lifetime counts of post `id`: views, likes, replies, reposts, quotes and shares.
    /// Needs `threads_manage_insights`.
    pub async fn insights(&self, token: &str, id: &str) -> Result<Value, PostError> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(failed("This is not a Threads post id."));
        }
        let q = [("metric", "views,likes,replies,reposts,quotes,shares")];
        self.call(
            Method::GET,
            &format!("{VERSION}/{id}/insights"),
            Some(token),
            &q,
            None,
            "Insights",
        )
        .await
        .and_then(|body| super::whole(body, "Insights"))
    }

    /// One post or reply, as the account sees it.
    pub async fn post(&self, token: &str, id: &str) -> Result<Value, InboxError> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(InboxError::Invalid("not_repliable"));
        }
        let q = [("fields", POST_FIELDS)];
        self.inbox_call(Method::GET, id, token, &q, None).await
    }

    /// Who may reply to a post (`reply_audience`: `EVERYONE`, `ACCOUNTS_YOU_FOLLOW`,
    /// `MENTIONED_ONLY`, `PARENT_POST_AUTHOR_ONLY`, `FOLLOWERS_ONLY`), when Threads says; `None`
    /// when it does not or the call failed (Threads gives it for top-level posts only).
    pub async fn reply_audience(&self, token: &str, id: &str) -> Option<String> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let q = [("fields", "reply_audience")];
        let v = self
            .inbox_call(Method::GET, id, token, &q, None)
            .await
            .ok()?;
        v["reply_audience"].as_str().map(str::to_owned)
    }

    /// Hides (`true`) or shows again a reply directly under one of the account's posts. Needs
    /// `threads_manage_replies`; a reply deeper in the thread is refused.
    pub async fn manage_reply(&self, token: &str, id: &str, hide: bool) -> Result<(), InboxError> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(InboxError::Invalid("not_repliable"));
        }
        let form = [("hide", if hide { "true" } else { "false" })];
        let path = format!("{id}/manage_reply");
        self.inbox_call(Method::POST, &path, token, &[], Some(&form))
            .await
            .map(|_| ())
    }
}

fn item(m: &Item<'_>) -> Vec<(&'static str, String)> {
    if m.video {
        vec![("media_type", "VIDEO".into()), ("video_url", m.url.into())]
    } else {
        vec![("media_type", "IMAGE".into()), ("image_url", m.url.into())]
    }
}

/// Graph ids come as strings; a number is taken too.
pub(super) fn id_of(v: &Value) -> Option<String> {
    match &v["id"] {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn token(v: Value) -> Result<Token, PostError> {
    let t: TokenAnswer =
        serde_json::from_value(v).map_err(|_| failed("Token: Threads sent no token."))?;
    Ok(Token {
        access_token: t.access_token,
        expires_in: t
            .expires_in
            .filter(|s| *s > 0)
            .unwrap_or(DEFAULT_EXPIRES_IN),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_authorize_url_carries_the_scopes_and_state() {
        let t = Threads::new(Some(("app".into(), "secret".into()))).unwrap();
        let url = t
            .authorize_url("https://api.example/connect/threads/callback", "st")
            .unwrap();
        let parsed = Url::parse(&url).unwrap();
        let q: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(parsed.host_str(), Some("threads.com"));
        assert_eq!(q["client_id"], "app");
        assert_eq!(
            q["scope"],
            "threads_basic,threads_content_publish,threads_manage_replies,threads_delete,\
             threads_read_replies,threads_manage_mentions,threads_manage_insights"
        );
        assert_eq!(q["state"], "st");
        assert_eq!(q["response_type"], "code");
        assert!(!url.contains("secret"));
        assert!(Threads::new(None)
            .unwrap()
            .authorize_url("https://x", "st")
            .is_none());
    }

    #[test]
    fn refusals_name_the_reason_without_links() {
        let body = json!({"error": {"message": "Bad https://graph.threads.com/x?access_token=abc thing",
            "code": 100}});
        let r = reason(&body, reqwest::StatusCode::BAD_REQUEST);
        assert_eq!(r, "Bad thing");
        assert_eq!(dead_or_denied(&body), None);
        assert_eq!(
            reason(&Value::Null, reqwest::StatusCode::BAD_GATEWAY),
            "HTTP 502"
        );
        // Only 190 says the token is dead; a missing permission must not mark the account.
        let code = |c: i64| dead_or_denied(&json!({"error": {"code": c}}));
        assert_eq!(code(190), Some(PostError::Reconnect));
        for c in [10, 200, 299] {
            assert_eq!(code(c), Some(PostError::Denied), "{c}");
        }
        assert_eq!(code(300), None);
    }

    #[test]
    fn a_profile_threads_shuts_out_is_told_from_other_refusals() {
        let says = |m: &str| not_eligible(&json!({"error": {"message": m, "code": 10}}));
        assert!(says("This profile isn't eligible to use the Threads API."));
        assert!(says("The profile is not eligible to use the threads api"));
        assert!(says("Ineligible profile for the Threads API"));
        // The sign-in calls word an error at the top level.
        assert!(not_eligible(
            &json!({"error_message": "Profile not eligible to use the Threads API", "code": 400})
        ));
        assert!(!says("This post is not eligible for a link attachment"));
        assert!(!says("The Threads API is down"));
        assert!(!not_eligible(&Value::Null));
    }

    #[test]
    fn rate_limits_are_told_from_other_refusals() {
        let err = |c: i64| json!({"error": {"code": c}});
        use crate::services::connectors::graph_rate_limited;
        let bad = reqwest::StatusCode::BAD_REQUEST;
        for c in [4, 17, 32, 613, 80_000, 80_001, 80_014] {
            assert!(graph_rate_limited(bad, &err(c)), "{c}");
        }
        assert!(graph_rate_limited(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            &Value::Null
        ));
        for c in [10, 100, 190, 200, 80_015] {
            assert!(!graph_rate_limited(bad, &err(c)), "{c}");
        }
    }

    #[test]
    fn tokens_default_to_60_days() {
        let t = token(json!({"access_token": "a"})).unwrap();
        assert_eq!(t.expires_in, DEFAULT_EXPIRES_IN);
        let t = token(json!({"access_token": "a", "expires_in": 100})).unwrap();
        assert_eq!(t.expires_in, 100);
        assert!(token(json!({})).is_err());
        assert_eq!(id_of(&json!({"id": 17})).as_deref(), Some("17"));
        assert_eq!(id_of(&json!({"id": ""})), None);
    }
}
