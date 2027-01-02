//! LinkedIn (a member's own profile): the OAuth code swap, the OpenID profile, publishing with
//! the Posts, Images, Videos and Documents APIs, and take down. A post is text, one or several
//! images, one video, or one PDF shown as a document; media is uploaded as bytes first. Tokens last about 60 days; only partner apps get
//! a refresh token. Errors carry no URL, token or secret.
use std::time::Duration;

use reqwest::{header::HeaderMap, Method, RequestBuilder, Url};
use serde::Deserialize;
use serde_json::{json, Value};
use unicode_segmentation::UnicodeSegmentation;

use super::bluesky::PostError;
use crate::services::{
    media::Blob,
    provider_apps::{Creds, Tick},
};

const AUTH_URL: &str = "https://www.linkedin.com/oauth/v2/authorization";
const OAUTH_URL: &str = "https://www.linkedin.com/oauth/v2/accessToken";
const API_URL: &str = "https://api.linkedin.com";
/// The Marketing API version every `/rest` call pins. A version lives about a year: bump this
/// before it sunsets.
pub const API_VERSION: &str = "202610";
pub(crate) const SCOPES: &str = "openid profile email w_member_social";
/// What connecting Company Pages asks for, of the Pages app: list the Pages the member administers
/// and read their numbers (`rw_organization_admin`), post and comment as a Page
/// (`w_organization_social`), read and answer comments on its posts (the two feed scopes). Not
/// `SCOPES`: LinkedIn gives the Community Management API only to an app with no other product, so
/// that app has no `openid` to ask for.
pub(crate) const PAGE_SCOPES: &str = "rw_organization_admin r_organization_social_feed w_organization_social_feed w_organization_social";
/// The scope behind the numbers of a member's own posts. The Community Management API has it, so
/// no profile holds it: profiles connect through the other app.
pub(crate) const MEMBER_STATS_SCOPE: &str = "r_member_postAnalytics";
/// Used when LinkedIn leaves `expires_in` out.
const DEFAULT_EXPIRES_IN: i64 = 60 * 24 * 3600;
/// Video and document status checks: now, then after 1, 2, ... `POLLS - 1` times `poll_every`.
const POLLS: u32 = 10;
/// Most administered Pages one connect adds, so a member with many Pages cannot hold a connect
/// open forever.
const PAGES_MAX: usize = 100;
/// Longest one post (uploads, video processing and the publish) may take.
pub const PUBLISH_TIMEOUT: Duration = Duration::from_secs(420);
/// Images a post may hold, and what LinkedIn takes.
pub const MAX_IMAGES: usize = 20;
pub const IMAGE_TYPES: [&str; 3] = ["image/jpeg", "image/png", "image/gif"];
pub const VIDEO_TYPE: &str = "video/mp4";
pub const PDF_TYPE: &str = "application/pdf";
/// Title of a document post whose body has no text to take one from.
const DOCUMENT_TITLE: &str = "Document";
/// Longest document title brain sends, in graphemes so an emoji is never cut apart.
const TITLE_CHARS: usize = 100;

/// The two apps LinkedIn makes an install have: it approves the Community Management API only for an
/// app with no other product. A token belongs to the app it was made with, and so does its renewal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum App {
    /// Profiles: Sign In with LinkedIn and Share on LinkedIn (`SCOPES`).
    Profile,
    /// Company Pages: the Community Management API (`PAGE_SCOPES`).
    Pages,
}

/// LinkedIn's apps: for profiles (`LINKEDIN_CLIENT_ID`, `LINKEDIN_CLIENT_SECRET`) and for Company
/// Pages (`LINKEDIN_PAGES_CLIENT_ID`, `LINKEDIN_PAGES_CLIENT_SECRET`). No `Debug`: it holds the
/// secrets.
#[derive(Clone)]
pub struct LinkedIn {
    /// `(client id, client secret)`; connecting needs them, publishing with a stored token does not.
    app: Creds,
    /// The same of the app for Company Pages.
    pages_app: Creds,
    /// Tests point these at a mock, and shorten `poll_every`.
    pub auth_url: String,
    pub oauth_url: String,
    pub api_url: String,
    pub poll_every: Duration,
    /// `LINKEDIN_COMMUNITY_API=true`: set only once LinkedIn approved the Community Management API
    /// for the Pages app. Off, no Page is connected, no LinkedIn comment is read and none is answered (`linkedin_inbox`).
    pub community_api: bool,
    /// The tick saved in the admin console: it replaces `community_api` while set.
    community_saved: Tick,
    client: reqwest::Client,
}

pub struct Token {
    pub access_token: String,
    pub expires_in: i64,
    /// Only partner apps get one.
    pub refresh_token: Option<String>,
    /// The scopes LinkedIn says it granted, space separated.
    pub scope: Option<String>,
}

#[derive(Deserialize)]
pub struct Profile {
    pub sub: String,
    pub name: Option<String>,
    pub picture: Option<String>,
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    expires_in: Option<i64>,
    refresh_token: Option<String>,
    scope: Option<String>,
}

/// One file to post: its bytes (a video's are read from the store a part at a time) and type.
pub struct File<'a> {
    pub bytes: &'a crate::services::media::Blob,
    pub content_type: &'a str,
    /// The image's alt text; empty for none.
    pub alt: &'a str,
}

/// `body` of a post without the `altText` of its images.
fn strip_alt(body: &mut Value) {
    let Some(content) = body.get_mut("content") else {
        return;
    };
    if let Some(media) = content.get_mut("media").and_then(Value::as_object_mut) {
        media.remove("altText");
    }
    let images = content.pointer_mut("/multiImage/images");
    for image in images.and_then(Value::as_array_mut).into_iter().flatten() {
        if let Some(image) = image.as_object_mut() {
            image.remove("altText");
        }
    }
}

fn failed(msg: impl Into<String>) -> PostError {
    PostError::Failed(msg.into())
}

/// LinkedIn's own words for a refused call, without links, cut short.
fn reason(body: &Value, status: reqwest::StatusCode) -> String {
    let msg = body["message"]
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

/// A document post's title: the body's first non-empty line cut to `TITLE_CHARS`, else
/// `DOCUMENT_TITLE`.
pub fn document_title(body: &str) -> String {
    let line = body.lines().map(str::trim).find(|l| !l.is_empty());
    match line {
        Some(l) => l.graphemes(true).take(TITLE_CHARS).collect(),
        None => DOCUMENT_TITLE.to_owned(),
    }
}

/// `urn:li:share:123` as one path segment. Only plain URNs pass.
fn encoded(urn: &str) -> Option<String> {
    let plain = urn.starts_with("urn:li:")
        && urn.len() <= 200
        && urn
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-'));
    plain.then(|| urn.replace(':', "%3A"))
}

/// A post's kind (`share` or `ugcPost`) and its URN as one query value: the two kinds LinkedIn
/// keeps numbers for.
fn statistics_id(urn: &str) -> Option<(&'static str, String)> {
    let kind = ["share", "ugcPost"]
        .into_iter()
        .find(|k| urn.starts_with(&format!("urn:li:{k}:")))?;
    Some((kind, encoded(urn)?))
}

/// Longest comment or reply LinkedIn takes, in characters. LinkedIn's Comments API page (read
/// 2026-11-26) states no limit; 1250 is the long-standing one and the one `first_comment` uses.
pub const COMMENT_MAX: usize = 1250;

/// A URN as one path segment: everything but unreserved characters is percent-encoded, so a
/// comment URN's parentheses and comma survive (`urn:li:comment:(urn:li:activity:1,2)`).
fn urn_segment(urn: &str) -> Option<String> {
    let ok = urn.starts_with("urn:li:")
        && urn.len() <= 300
        && urn.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'(' | b')' | b',')
        });
    ok.then(|| {
        urn.bytes()
            .map(|b| match b {
                b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' | b'-' | b'_' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect()
    })
}

/// A Company Page the member administers, from Organization Access Control and Organization
/// Lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// `urn:li:organization:{id}`.
    pub urn: String,
    /// The id in that URN.
    pub id: String,
    pub name: Option<String>,
    pub vanity: Option<String>,
}

impl Page {
    /// The name to show: the Page's own, else its vanity name, else the URN.
    pub fn label(&self) -> String {
        self.name
            .clone()
            .or_else(|| self.vanity.clone())
            .unwrap_or_else(|| self.urn.clone())
    }
}

/// The actor a LinkedIn account posts as: its Page when it is one, else its member profile.
pub fn actor(external_id: &str, meta: &Value) -> String {
    match crate::services::linkedin_inbox::organization(meta) {
        Some(org) => org.to_owned(),
        None => format!("urn:li:person:{external_id}"),
    }
}

/// `urn:li:organization:123` as `123`.
fn organization_id(urn: &str) -> Option<&str> {
    urn.strip_prefix("urn:li:organization:")
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

/// A comment as LinkedIn's Comments API lists it (`GET /rest/socialActions/{post}/comments`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    /// `urn:li:comment:(urn:li:activity:...,...)`.
    pub urn: String,
    /// `urn:li:person:...` or `urn:li:organization:...`.
    pub actor: String,
    pub text: String,
    /// Milliseconds since the epoch.
    pub at_ms: i64,
    /// The comment this one answers, when it is a reply.
    pub parent: Option<String>,
    /// How many replies LinkedIn says it has (`commentsSummary`, left out when there are none).
    pub replies: i64,
}

fn comment_of(v: &Value) -> Option<Comment> {
    let urn = v["commentUrn"]
        .as_str()
        .filter(|u| u.starts_with("urn:li:comment:"))?;
    Some(Comment {
        urn: urn.to_owned(),
        actor: v["actor"]
            .as_str()
            .filter(|a| a.starts_with("urn:li:"))?
            .to_owned(),
        text: v["message"]["text"].as_str().unwrap_or_default().to_owned(),
        at_ms: v["created"]["time"].as_i64()?,
        parent: v["parentComment"].as_str().map(str::to_owned),
        replies: v["commentsSummary"]["aggregatedTotalComments"]
            .as_i64()
            .unwrap_or_default(),
    })
}

/// The URN of a comment LinkedIn just made under `parent`: the `commentUrn` of the body, or the
/// bare id of the `x-restli-id` header put on the parent's thread. The comments list names a
/// comment by its URN, so a bare id would show the same reply twice.
fn new_comment_urn(parent: &str, header: Option<&str>, body: &Value) -> Option<String> {
    if let Some(urn) = body["commentUrn"].as_str().filter(|u| !u.is_empty()) {
        return Some(urn.to_owned());
    }
    let id = header.or(body["id"].as_str()).filter(|v| !v.is_empty())?;
    let thread = parent
        .strip_prefix("urn:li:comment:(")
        .and_then(|r| r.split_once(','))
        .map(|(thread, _)| thread);
    Some(match thread {
        Some(t) if id.bytes().all(|b| b.is_ascii_digit()) => format!("urn:li:comment:({t},{id})"),
        _ => id.to_owned(),
    })
}

/// The public link to a post.
/// A public post in the feed with no content yet.
fn post_body(author: &str, text: &str) -> Value {
    json!({
        "author": author,
        "commentary": commentary(text),
        "visibility": "PUBLIC",
        "distribution": {
            "feedDistribution": "MAIN_FEED",
            "targetEntities": [],
            "thirdPartyDistributionChannels": [],
        },
        "lifecycleState": "PUBLISHED",
        "isReshareDisabledByAuthor": false,
    })
}

/// The new post's URN, from `x-restli-id`.
fn post_id(headers: &HeaderMap) -> Result<String, PostError> {
    headers
        .get("x-restli-id")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| failed(super::in_doubt("Publish: LinkedIn sent no post id.")))
}

pub fn post_url(urn: &str) -> String {
    format!("https://www.linkedin.com/feed/update/{urn}")
}

/// Escapes what LinkedIn's "little" text format reserves, so the body posts as written. A `#`
/// that starts a word is left alone, so hashtags still link.
pub fn commentary(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let reserved = match c {
            '\\' | '|' | '{' | '}' | '@' | '[' | ']' | '(' | ')' | '<' | '>' | '*' | '_' | '~' => {
                true
            }
            '#' => !chars
                .peek()
                .is_some_and(|n| n.is_alphanumeric() || *n == '_'),
            _ => false,
        };
        if reserved {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

impl LinkedIn {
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
            pages_app: Creds::new(None),
            auth_url: AUTH_URL.into(),
            oauth_url: OAUTH_URL.into(),
            api_url: API_URL.into(),
            poll_every: Duration::from_secs(5),
            community_api: false,
            community_saved: Tick::new(None),
            client,
        })
    }

    /// The credentials' cell, shared with `ProviderApps`, which swaps it when an admin saves them.
    pub fn app_cell(&self) -> Creds {
        self.app.clone()
    }

    /// `app_cell` of the Pages app.
    pub fn pages_app_cell(&self) -> Creds {
        self.pages_app.clone()
    }

    /// Whether the Pages app holds the Community Management API: the tick saved in the console, else
    /// `community_api` (`LINKEDIN_COMMUNITY_API`).
    pub fn community_api(&self) -> bool {
        self.community_saved.get().unwrap_or(self.community_api)
    }

    /// The saved tick's cell, shared with `ProviderApps`.
    pub fn community_api_cell(&self) -> Tick {
        self.community_saved.clone()
    }

    fn creds(&self, app: App) -> Option<(String, String)> {
        match app {
            App::Profile => self.app.get(),
            App::Pages => self.pages_app.get(),
        }
    }

    /// Whether accounts of `app` can be connected: its client id and secret are set and, for
    /// Pages, LinkedIn approved it (before that it refuses the Page scopes).
    pub fn configured(&self, app: App) -> bool {
        self.creds(app).is_some() && (app == App::Profile || self.community_api())
    }

    /// Where the connect of `app` sends the browser; `None` when it is not set up.
    pub fn authorize_url(&self, app: App, redirect_uri: &str, state: &str) -> Option<String> {
        let (id, _) = self.creds(app)?;
        let scopes = match app {
            App::Profile => SCOPES,
            App::Pages => PAGE_SCOPES,
        };
        let params = [
            ("response_type", "code"),
            ("client_id", id.as_str()),
            ("redirect_uri", redirect_uri),
            ("state", state),
            ("scope", scopes),
        ];
        Url::parse_with_params(&self.auth_url, params)
            .ok()
            .map(String::from)
    }

    /// Sends a call: its headers and JSON body. A refused token is `Reconnect`, a refused permission `Denied`,
    /// anything else not 2xx is `Failed` with `step` and LinkedIn's reason.
    async fn send(&self, req: RequestBuilder, step: &str) -> Result<(HeaderMap, Value), PostError> {
        self.send_status(req, step).await.map_err(|(e, _)| e)
    }

    /// `send`, with the status of a refusal LinkedIn answered.
    async fn send_status(
        &self,
        req: RequestBuilder,
        step: &str,
    ) -> Result<(HeaderMap, Value), (PostError, Option<u16>)> {
        let res = req.send().await.map_err(|e| {
            let sure = crate::services::connectors::never_sent(&e);
            tracing::warn!(error = %e.without_url(), step, "linkedin call failed");
            let msg = format!("{step}: LinkedIn could not be reached.");
            (failed(super::unsent(msg, sure)), None)
        })?;
        let status = res.status();
        let headers = res.headers().clone();
        let body: Value = res.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Ok((headers, body));
        }
        // A 401 is a dead token; a 403 is a missing permission, which leaves the account alone.
        match status.as_u16() {
            401 => return Err((PostError::Reconnect, Some(401))),
            403 => return Err((PostError::Denied, Some(403))),
            _ => {}
        }
        let msg = format!("{step}: {}", reason(&body, status));
        let msg = super::answered(msg, step, status, status.as_u16() == 429);
        Err((failed(msg), Some(status.as_u16())))
    }

    /// A `/rest` call, pinned to `API_VERSION`.
    fn rest(&self, method: Method, path: &str, token: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}/rest/{path}", self.api_url))
            .bearer_auth(token)
            .header("LinkedIn-Version", API_VERSION)
            .header("X-Restli-Protocol-Version", "2.0.0")
    }

    async fn token(&self, app: App, form: &[(&str, &str)], step: &str) -> Result<Token, PostError> {
        let Some((id, secret)) = self.creds(app) else {
            return Err(failed("LinkedIn is not set up."));
        };
        let mut form = form.to_vec();
        form.extend([
            ("client_id", id.as_str()),
            ("client_secret", secret.as_str()),
        ]);
        let req = self.client.post(&self.oauth_url).form(&form);
        let (_, body) = self.send(req, step).await?;
        let t: TokenAnswer = serde_json::from_value(body)
            .map_err(|_| failed(format!("{step}: LinkedIn sent no token.")))?;
        Ok(Token {
            access_token: t.access_token,
            expires_in: t
                .expires_in
                .filter(|s| *s > 0)
                .unwrap_or(DEFAULT_EXPIRES_IN),
            refresh_token: t.refresh_token.filter(|r| !r.is_empty()),
            scope: t.scope.filter(|s| !s.is_empty()),
        })
    }

    /// Swaps an authorization code for a token.
    pub async fn exchange(
        &self,
        app: App,
        code: &str,
        redirect_uri: &str,
    ) -> Result<Token, PostError> {
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
        ];
        self.token(app, &form, "Code").await
    }

    pub async fn refresh(&self, app: App, refresh_token: &str) -> Result<Token, PostError> {
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ];
        self.token(app, &form, "Refresh").await
    }

    /// The signed-in member's OpenID profile.
    pub async fn me(&self, access_token: &str) -> Result<Profile, PostError> {
        let req = self
            .client
            .get(format!("{}/v2/userinfo", self.api_url))
            .bearer_auth(access_token);
        let (_, body) = self.send(req, "Profile").await?;
        let me: Profile = serde_json::from_value(body)
            .map_err(|_| failed("Profile: LinkedIn did not say who signed in."))?;
        if me.sub.is_empty() {
            return Err(failed("Profile: LinkedIn did not say who signed in."));
        }
        Ok(me)
    }

    /// The Company Pages the signed-in member administers (`GET /rest/organizationAcls?q=
    /// roleAssignee&role=ADMINISTRATOR&state=APPROVED`), then each Page's name and vanity name
    /// (`GET /rest/organizations/{id}`). Needs `rw_organization_admin`; only after LinkedIn
    /// approves the Community Management API. All pages are read (up to `PAGES_MAX`); a Page
    /// whose details are refused still comes back with its URN.
    pub async fn administered_pages(&self, token: &str) -> Result<Vec<Page>, PostError> {
        let mut urns: Vec<String> = Vec::new();
        let mut start = 0;
        loop {
            let req = self.rest(Method::GET, "organizationAcls", token).query(&[
                ("q", "roleAssignee"),
                ("role", "ADMINISTRATOR"),
                ("state", "APPROVED"),
                ("count", "100"),
                ("start", &start.to_string()),
            ]);
            let (_, body) = self.send(req, "Pages").await?;
            for el in body["elements"].as_array().into_iter().flatten() {
                if el["role"].as_str().is_some_and(|r| r != "ADMINISTRATOR")
                    || el["state"].as_str().is_some_and(|s| s != "APPROVED")
                {
                    continue;
                }
                let urn = el["organization"]
                    .as_str()
                    .or(el["organizationTarget"].as_str())
                    .filter(|u| organization_id(u).is_some());
                if let Some(urn) = urn.filter(|u| !urns.iter().any(|o| o == *u)) {
                    urns.push(urn.to_owned());
                }
            }
            let count = body["elements"].as_array().map_or(0, Vec::len);
            let total = body["paging"]["total"].as_u64();
            start += count as u64;
            let more = count > 0
                && urns.len() < PAGES_MAX
                && (total.is_some_and(|t| start < t)
                    || (total.is_none()
                        && body["paging"]["links"]
                            .as_array()
                            .is_some_and(|l| l.iter().any(|e| e["rel"] == "next"))));
            if !more {
                break;
            }
        }
        let mut pages = Vec::new();
        for urn in urns.into_iter().take(PAGES_MAX) {
            let id = organization_id(&urn).unwrap_or_default().to_owned();
            match self.organization(token, &id).await {
                Ok(page) => pages.push(page),
                Err(PostError::Reconnect) => return Err(PostError::Reconnect),
                Err(e) => {
                    tracing::warn!(urn = %urn, "linkedin page lookup failed");
                    if matches!(e, PostError::Denied) {
                        continue;
                    }
                    pages.push(Page {
                        urn,
                        id,
                        name: None,
                        vanity: None,
                    });
                }
            }
        }
        Ok(pages)
    }

    /// One Page's public details (`GET /rest/organizations/{id}`).
    pub async fn organization(&self, token: &str, id: &str) -> Result<Page, PostError> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(failed("Page: this is not a LinkedIn Page id."));
        }
        let path = format!("organizations/{id}");
        let (_, body) = self
            .send(self.rest(Method::GET, &path, token), "Page")
            .await?;
        let name = body["localizedName"]
            .as_str()
            .filter(|n| !n.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| {
                body["name"]["localized"]
                    .as_object()
                    .and_then(|m| m.values().find_map(Value::as_str))
                    .filter(|n| !n.trim().is_empty())
                    .map(str::to_owned)
            });
        let vanity = body["vanityName"]
            .as_str()
            .filter(|v| !v.trim().is_empty())
            .map(str::to_owned);
        Ok(Page {
            urn: format!("urn:li:organization:{id}"),
            id: id.to_owned(),
            name,
            vanity,
        })
    }

    /// Posts as `author` (a `urn:li:person:...` or `urn:li:organization:...`): text, one or
    /// several images, one video, or one PDF as a document titled by `document_title(text)`.
    /// Returns the post's URN.
    pub async fn publish_post(
        &self,
        author: &str,
        token: &str,
        text: &str,
        media: &[File<'_>],
    ) -> Result<String, PostError> {
        let author = author.to_owned();
        let pdfs = media.iter().filter(|m| m.content_type == PDF_TYPE).count();
        if pdfs > 0 && media.len() > 1 {
            return Err(failed(
                "A LinkedIn document post takes exactly one PDF and nothing else.",
            ));
        }
        let videos = media
            .iter()
            .filter(|m| m.content_type == VIDEO_TYPE)
            .count();
        if videos > 0 && media.len() > 1 {
            return Err(failed(
                "LinkedIn takes one video, or images, but not both or several videos.",
            ));
        }
        let content = if pdfs == 1 {
            let id = self
                .upload_document(&author, token, media[0].bytes)
                .await
                .map_err(super::before_post)?;
            Some(json!({"media": {"id": id, "title": document_title(text)}}))
        } else if videos == 1 {
            let id = self
                .upload_video(&author, token, media[0].bytes)
                .await
                .map_err(super::before_post)?;
            Some(json!({"media": {"id": id}}))
        } else if media.is_empty() {
            None
        } else {
            let mut uploads = Vec::new();
            for m in media {
                let author = &author;
                uploads.push(async move {
                    let id = self.upload_image(author, token, m).await;
                    id.map_err(super::before_post)
                });
            }
            let ids = super::in_order(uploads).await?;
            let alt = |i: usize| media[i].alt;
            if let [one] = ids.as_slice() {
                let mut item = json!({"id": one});
                if !alt(0).is_empty() {
                    item["altText"] = json!(alt(0));
                }
                Some(json!({"media": item}))
            } else {
                let images: Vec<Value> = ids
                    .iter()
                    .enumerate()
                    .map(|(i, id)| match alt(i) {
                        "" => json!({"id": id}),
                        text => json!({"id": id, "altText": text}),
                    })
                    .collect();
                Some(json!({"multiImage": {"images": images}}))
            }
        };
        let mut body = post_body(&author, text);
        if let Some(c) = content {
            body["content"] = c;
        }
        // The images whose `altText` is in the body: not a PDF's or a video's, which have none.
        let sent_alt: Vec<usize> = (0..media.len())
            .filter(|&i| IMAGE_TYPES.contains(&media[i].content_type) && !media[i].alt.is_empty())
            .collect();
        let req = self.rest(Method::POST, "posts", token).json(&body);
        let (headers, _) = match self.send_status(req, "Publish").await {
            // A 400 or 422 is a refusal of the request: nothing was posted, so the post is made
            // again without the alt texts, which may be what LinkedIn objected to.
            Err((PostError::Failed(why), Some(400 | 422))) if !sent_alt.is_empty() => {
                for i in sent_alt {
                    super::alt_note(i + 1, &PostError::Failed(why.clone()));
                }
                strip_alt(&mut body);
                let req = self.rest(Method::POST, "posts", token).json(&body);
                self.send(req, "Publish").await?
            }
            Err((e, _)) => return Err(e),
            Ok(done) => done,
        };
        post_id(&headers)
    }

    /// Reshares `parent` (a post URN) as `author` with `text` over it, which may be empty
    /// (`w_member_social`, or a Page's `w_organization_social`). A clear refusal (the original
    /// gone or not to be reshared) posts the text alone; with no text nothing is posted.
    /// Returns the post's URN and whether it is a reshare.
    pub async fn reshare(
        &self,
        author: &str,
        token: &str,
        text: &str,
        parent: &str,
    ) -> Result<(String, bool), PostError> {
        let mut body = post_body(author, text);
        body["reshareContext"] = json!({ "parent": parent });
        let req = self.rest(Method::POST, "posts", token).json(&body);
        match self.send_status(req, "Publish").await {
            Ok((headers, _)) => Ok((post_id(&headers)?, true)),
            Err((PostError::Failed(_), Some(400 | 404 | 422))) if !text.is_empty() => {
                let id = self.publish_post(author, token, text, &[]).await?;
                Ok((id, false))
            }
            Err((e, _)) => Err(e),
        }
    }

    /// `initializeUpload` of `kind` (`images` or `videos`): the `value` object.
    async fn initialize(
        &self,
        kind: &str,
        token: &str,
        request: Value,
    ) -> Result<Value, PostError> {
        let path = format!("{kind}?action=initializeUpload");
        let req = self.rest(Method::POST, &path, token).json(&request);
        let (_, body) = self.send(req, "Upload").await?;
        Ok(body["value"].clone())
    }

    /// Whether an upload URL LinkedIn handed out is LinkedIn's own: https on `linkedin.com` or a
    /// subdomain, or exactly the API's origin (scheme, host and port; a mock in tests). The URL is
    /// parsed, so lookalikes (`api.linkedin.com.evil.net`) and userinfo tricks
    /// (`https://api.linkedin.com@evil.net`) fail.
    fn upload_allowed(&self, url: &str) -> bool {
        let Ok(u) = Url::parse(url) else {
            return false;
        };
        if !u.username().is_empty() || u.password().is_some() {
            return false;
        }
        let host = u.host_str().unwrap_or_default();
        let linkedin =
            u.scheme() == "https" && (host == "linkedin.com" || host.ends_with(".linkedin.com"));
        let api = Url::parse(&self.api_url).is_ok_and(|a| a.origin() == u.origin());
        linkedin || api
    }

    /// PUTs `bytes`, a stored file streamed as it is read, to a URL LinkedIn handed out (see
    /// `upload_allowed`); returns the answer's `ETag`. The token goes along only to such a URL.
    async fn put(
        &self,
        url: &str,
        token: Option<&str>,
        bytes: &Blob,
        content_type: &str,
    ) -> Result<String, PostError> {
        if !self.upload_allowed(url) {
            return Err(failed("Upload: LinkedIn sent an unexpected upload URL."));
        }
        // Every upload comes before the post: a file the store cannot open posted nothing.
        let body = bytes.body().await.map_err(|e| match e {
            PostError::Failed(msg) => failed(super::unsent(msg, true)),
            other => other,
        })?;
        let mut req = self
            .client
            .put(url)
            .header("Content-Type", content_type)
            .header("Content-Length", bytes.len())
            .body(body);
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let (headers, _) = self.send(req, "Upload").await?;
        Ok(headers
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim_matches('"').to_owned())
            .unwrap_or_default())
    }

    async fn upload_image(
        &self,
        owner: &str,
        token: &str,
        file: &File<'_>,
    ) -> Result<String, PostError> {
        let request = json!({"initializeUploadRequest": {"owner": owner}});
        let value = self.initialize("images", token, request).await?;
        let (Some(url), Some(image)) = (value["uploadUrl"].as_str(), value["image"].as_str())
        else {
            return Err(failed("Upload: LinkedIn sent no image upload URL."));
        };
        self.put(url, Some(token), file.bytes, file.content_type)
            .await?;
        Ok(image.to_owned())
    }

    /// Uploads a video in the parts LinkedIn asks for, each read from the store by its range,
    /// finalizes it and waits until LinkedIn has processed it. One part after another: LinkedIn's
    /// docs ask for its links to be used "in the same order", and it names the size of each.
    async fn upload_video(
        &self,
        owner: &str,
        token: &str,
        bytes: &Blob,
    ) -> Result<String, PostError> {
        let request = json!({"initializeUploadRequest": {
            "owner": owner, "fileSizeBytes": bytes.len(),
            "uploadCaptions": false, "uploadThumbnail": false}});
        let value = self.initialize("videos", token, request).await?;
        let (Some(video), Some(parts)) = (
            value["video"].as_str(),
            value["uploadInstructions"].as_array(),
        ) else {
            return Err(failed("Upload: LinkedIn sent no video upload URL."));
        };
        let mut etags = Vec::new();
        for part in parts {
            let first = part["firstByte"].as_u64().unwrap_or(0);
            let last = part["lastByte"].as_u64().unwrap_or(0);
            let end = last.saturating_add(1).min(bytes.len());
            let Some(url) = part["uploadUrl"].as_str().filter(|_| first < end) else {
                return Err(failed("Upload: LinkedIn sent a bad video upload plan."));
            };
            let chunk = bytes.range(first..end).await?;
            // The docs upload video parts without the token.
            etags.push(
                self.put(url, None, &Blob::Held(chunk), "application/octet-stream")
                    .await?,
            );
        }
        let finalize = json!({"finalizeUploadRequest": {
            "video": video,
            "uploadToken": value["uploadToken"].as_str().unwrap_or_default(),
            "uploadedPartIds": etags}});
        let req = self
            .rest(Method::POST, "videos?action=finalizeUpload", token)
            .json(&finalize);
        self.send(req, "Upload").await?;
        self.asset_ready("videos", video, token).await?;
        Ok(video.to_owned())
    }

    /// Uploads a PDF as one document (`POST /rest/documents?action=initializeUpload`, then the
    /// bytes to its upload URL) and waits until LinkedIn has processed it. A file LinkedIn
    /// refuses (over 300 pages, say) fails here with LinkedIn's reason.
    async fn upload_document(
        &self,
        owner: &str,
        token: &str,
        bytes: &Blob,
    ) -> Result<String, PostError> {
        let request = json!({"initializeUploadRequest": {"owner": owner}});
        let value = self.initialize("documents", token, request).await?;
        let (Some(url), Some(document)) = (value["uploadUrl"].as_str(), value["document"].as_str())
        else {
            return Err(failed("Upload: LinkedIn sent no document upload URL."));
        };
        self.put(url, Some(token), bytes, PDF_TYPE).await?;
        self.asset_ready("documents", document, token).await?;
        Ok(document.to_owned())
    }

    /// Polls a `videos` or `documents` asset until it is AVAILABLE.
    async fn asset_ready(&self, kind: &str, urn: &str, token: &str) -> Result<(), PostError> {
        let what = kind.trim_end_matches('s');
        let path = format!(
            "{kind}/{}",
            encoded(urn).ok_or_else(|| failed(format!("Upload: bad {what} id.")))?
        );
        // A large video gets more checks (`extra_polls`), each after the longest wait.
        let polls = POLLS + super::extra_polls();
        for i in 1..=polls {
            let req = self.rest(Method::GET, &path, token);
            let (_, body) = self.send(req, "Status").await?;
            match body["status"].as_str() {
                Some("AVAILABLE") => return Ok(()),
                Some("PROCESSING_FAILED") => {
                    let why = body["processingFailureReason"].as_str().unwrap_or("failed");
                    let why: String = why.chars().take(200).collect();
                    return Err(failed(format!(
                        "LinkedIn could not process the {what}: {why}"
                    )));
                }
                _ => {}
            }
            if i < polls {
                super::idle(self.poll_every * i.min(POLLS)).await;
            }
        }
        Err(failed(format!(
            "LinkedIn did not finish processing the {what} in time."
        )))
    }

    /// Comments `text` on the post `urn` as `actor` (`urn:li:person:...` or
    /// `urn:li:organization:...`): `POST /rest/socialActions/{urn}/comments`, plain text with no
    /// escaping. Returns the comment's id. A refusal names the permission this call needs: a
    /// member's `w_member_social_feed`, or a Page's `w_organization_social`. Once, never retried.
    pub async fn comment_post(
        &self,
        actor: &str,
        token: &str,
        urn: &str,
        text: &str,
    ) -> Result<String, PostError> {
        let Some(path) = encoded(urn).map(|e| format!("socialActions/{e}/comments")) else {
            return Err(failed("This is not a LinkedIn post id."));
        };
        let body = json!({
            "actor": actor,
            "object": urn,
            "message": {"text": text},
        });
        let scope = if actor.starts_with("urn:li:organization:") {
            "w_organization_social"
        } else {
            "w_member_social_feed"
        };
        let req = self.rest(Method::POST, &path, token).json(&body);
        let (headers, body) = match self.send(req, "Comment").await {
            Ok(done) => done,
            Err(PostError::Reconnect | PostError::Denied) => {
                return Err(failed(format!(
                    "Comment: LinkedIn refused it. The app may lack the {scope} permission, or \
                     the token expired; reconnect the account if it did."
                )))
            }
            Err(e) => return Err(e),
        };
        headers
            .get("x-restli-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .or_else(|| body["id"].as_str().map(str::to_owned))
            .filter(|v| !v.is_empty())
            .ok_or_else(|| failed("Comment: LinkedIn sent no comment id."))
    }

    /// One read for the inbox: in `INBOX_READ_LIMIT`, and never half an answer.
    async fn inbox_read(&self, path: &str, token: &str, step: &str) -> Result<Value, PostError> {
        let req = self.rest(Method::GET, path, token);
        let (_, body) = self
            .send(req.timeout(super::INBOX_READ_LIMIT), step)
            .await?;
        super::whole(body, step)
    }

    /// The comments on a post, or the replies to a comment (`GET /rest/socialActions/{post or
    /// comment}/comments`), as LinkedIn lists them; one page, never retried. A post's list holds
    /// its own comments, and `replies` says which have more under them. For a Page's post this needs
    /// `r_organization_social_feed` and an administrator's token; a member's own post cannot be
    /// read by an app at all (`r_member_social_feed` is closed). An entry that is not a comment
    /// is left out.
    pub async fn comments(&self, token: &str, post: &str) -> Result<Vec<Comment>, PostError> {
        let Some(path) = urn_segment(post).map(|e| format!("socialActions/{e}/comments")) else {
            return Err(failed("This is not a LinkedIn post id."));
        };
        let body = self.inbox_read(&path, token, "Comments").await?;
        Ok(body["elements"]
            .as_array()
            .map(|a| a.iter().filter_map(comment_of).collect())
            .unwrap_or_default())
    }

    /// A post's own text (`GET /rest/posts/{urn}`), for the caption the inbox shows above the
    /// comments under it. Needs `r_organization_social_feed` for a Page's post. Once, never
    /// retried; a post whose text cannot be read keeps no caption rather than a guess.
    pub async fn post(&self, token: &str, urn: &str) -> Result<String, PostError> {
        let Some(path) = encoded(urn).map(|e| format!("posts/{e}")) else {
            return Err(failed("This is not a LinkedIn post id."));
        };
        let body = self.inbox_read(&path, token, "Lookup").await?;
        Ok(body["commentary"].as_str().unwrap_or_default().to_owned())
    }

    /// One number of the member's own post `urn` for its lifetime (`memberCreatorPostAnalytics`,
    /// `r_member_postAnalytics`): `kind` is `IMPRESSION`, `REACTION`, `COMMENT` or `RESHARE`, one
    /// a call. `None` when LinkedIn gives none.
    pub async fn member_statistic(
        &self,
        token: &str,
        urn: &str,
        kind: &str,
    ) -> Result<Option<i64>, PostError> {
        let Some((field, id)) = statistics_id(urn) else {
            return Err(failed("This is not a LinkedIn post id."));
        };
        let field = if field == "ugcPost" { "ugc" } else { field };
        // Rest.li reads the parentheses and colons of the entity itself, so the query is written
        // out, not built.
        let path = format!(
            "memberCreatorPostAnalytics?q=entity&entity=({field}:{id})&queryType={kind}&aggregation=TOTAL"
        );
        let (_, body) = self
            .send(self.rest(Method::GET, &path, token), "Statistics")
            .await?;
        Ok(super::whole(body, "Statistics")?["elements"][0]["count"].as_i64())
    }

    /// The lifetime numbers of the posts `urns` of the Page `organization`, by URN
    /// (`organizationalEntityShareStatistics`, `rw_organization_admin`): `likeCount`,
    /// `commentCount`, `shareCount` and `impressionCount`. A post LinkedIn has no numbers for is
    /// left out.
    pub async fn page_statistics(
        &self,
        token: &str,
        organization: &str,
        urns: &[&str],
    ) -> Result<Vec<(String, Value)>, PostError> {
        let Some(page) = organization_id(organization).and_then(|_| encoded(organization)) else {
            return Err(failed("This is not a LinkedIn Page."));
        };
        let mut found = Vec::new();
        for (kind, list) in [("share", "shares"), ("ugcPost", "ugcPosts")] {
            let ids: Vec<String> = urns
                .iter()
                .filter_map(|u| statistics_id(u))
                .filter(|(k, _)| *k == kind)
                .map(|(_, id)| id)
                .collect();
            if ids.is_empty() {
                continue;
            }
            let path = format!(
                "organizationalEntityShareStatistics?q=organizationalEntity&organizationalEntity={page}&{list}=List({})",
                ids.join(",")
            );
            let (_, body) = self
                .send(self.rest(Method::GET, &path, token), "Statistics")
                .await?;
            let all = body["elements"].as_array().into_iter().flatten();
            found.extend(all.filter_map(|e| {
                Some((
                    e[kind].as_str()?.to_owned(),
                    e["totalShareStatistics"].clone(),
                ))
            }));
        }
        Ok(found)
    }

    /// Answers `parent` (a comment URN) on `post` as `actor` (`urn:li:organization:...`): `POST
    /// /rest/socialActions/{parent}/comments` with `parentComment`, which needs
    /// `w_organization_social_feed`. The new comment's URN. Once, never retried.
    pub async fn reply(
        &self,
        token: &str,
        (actor, post, parent): (&str, &str, &str),
        text: &str,
    ) -> Result<String, PostError> {
        let (Some(path), true) = (
            urn_segment(parent).map(|e| format!("socialActions/{e}/comments")),
            encoded(post).is_some() && actor.starts_with("urn:li:organization:"),
        ) else {
            return Err(failed("This is not a LinkedIn comment id."));
        };
        let body = json!({
            "actor": actor,
            "object": post,
            "parentComment": parent,
            "message": {"text": text},
        });
        let req = self.rest(Method::POST, &path, token).json(&body);
        let (headers, body) = self.send(req, "Reply").await?;
        let header = headers.get("x-restli-id").and_then(|v| v.to_str().ok());
        new_comment_urn(parent, header, &body)
            .ok_or_else(|| failed(super::in_doubt("Reply: LinkedIn sent no comment id.")))
    }

    /// Likes `comment` as `actor` (`POST /rest/reactions?actor=...`, `w_organization_social_feed`).
    /// LinkedIn answers 201; a like already there is not an error worth retrying, and nothing is.
    pub async fn like_comment(
        &self,
        token: &str,
        actor: &str,
        comment: &str,
    ) -> Result<(), PostError> {
        let (Some(who), true) = (urn_segment(actor), urn_segment(comment).is_some()) else {
            return Err(failed("This is not a LinkedIn comment id."));
        };
        let body = json!({"root": comment, "reactionType": "LIKE"});
        let req = self
            .rest(Method::POST, &format!("reactions?actor={who}"), token)
            .json(&body);
        self.send(req, "Like").await.map(|_| ())
    }

    /// Takes `actor`'s like of `comment` back (`DELETE /rest/reactions/(actor:..,entity:..)`,
    /// `w_organization_social_feed`). LinkedIn answers 204. Once, never retried.
    pub async fn unlike_comment(
        &self,
        token: &str,
        actor: &str,
        comment: &str,
    ) -> Result<(), PostError> {
        let (Some(who), Some(what)) = (urn_segment(actor), urn_segment(comment)) else {
            return Err(failed("This is not a LinkedIn comment id."));
        };
        let path = format!("reactions/(actor:{who},entity:{what})");
        let req = self.rest(Method::DELETE, &path, token);
        self.send(req, "Unlike").await.map(|_| ())
    }

    /// Takes a post down (`w_member_social`). LinkedIn answers 204 also for one already gone.
    pub async fn delete_post(&self, token: &str, urn: &str) -> Result<(), PostError> {
        let Some(path) = encoded(urn).map(|e| format!("posts/{e}")) else {
            return Err(failed("This is not a LinkedIn post id."));
        };
        let req = self
            .rest(Method::DELETE, &path, token)
            .header("X-RestLi-Method", "DELETE");
        self.send(req, "Delete").await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{extract::Path, http::HeaderMap, routing, Json, Router};
    use object_store::ObjectStoreExt;
    use serde_json::{json, Value};

    /// A PDF left in the store goes up as it is read: the same request as when it was held whole.
    /// One that is gone from the store posts nothing and says so, so the target is tried again.
    #[tokio::test]
    async fn a_stored_pdf_goes_up_with_its_length_and_a_missing_one_posts_nothing() {
        type Seen = Arc<Mutex<Vec<(HeaderMap, bytes::Bytes)>>>;
        let (puts, posts) = (Seen::default(), Arc::new(Mutex::new(0)));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let plan =
            json!({"value": {"uploadUrl": format!("{base}/up"), "document": "urn:li:document:1"}});
        let (seen, made) = (puts.clone(), posts.clone());
        let app = Router::new()
            .route("/rest/documents", routing::post(|| async { Json(plan) }))
            .route(
                "/rest/documents/{urn}",
                routing::get(|_: Path<String>| async { Json(json!({"status": "AVAILABLE"})) }),
            )
            .route(
                "/up",
                routing::put(move |h: HeaderMap, body: bytes::Bytes| async move {
                    seen.lock().unwrap().push((h, body));
                }),
            )
            .route(
                "/rest/posts",
                routing::post(move |_: Json<Value>| async move {
                    *made.lock().unwrap() += 1;
                    [("x-restli-id", "urn:li:share:1")]
                }),
            );
        crate::http::task::spawn(async move { axum::serve(listener, app).await });
        let mut linkedin = super::LinkedIn::new(None).unwrap();
        linkedin.api_url = base;

        // Larger than one read of the store.
        let file: Vec<u8> = (0..300_000u32).map(|i| i as u8).collect();
        let store = Arc::new(object_store::memory::InMemory::new());
        let path = object_store::path::Path::from("doc");
        store.put(&path, file.clone().into()).await.unwrap();
        let stored = |key: &str| crate::services::media::Blob::Stored {
            store: store.clone(),
            key: key.into(),
            size: file.len() as u64,
        };
        let post = async |key: &str| {
            let bytes = stored(key);
            let pdf = super::File {
                bytes: &bytes,
                content_type: super::PDF_TYPE,
                alt: "",
            };
            linkedin
                .publish_post("urn:li:person:a", "tok", "Hi", &[pdf])
                .await
        };
        assert_eq!(post("doc").await.ok().as_deref(), Some("urn:li:share:1"));
        {
            let seen = puts.lock().unwrap();
            let [(headers, body)] = &seen[..] else {
                panic!("{} uploads", seen.len());
            };
            assert!(body[..] == file[..], "the bytes changed on the way");
            assert_eq!(headers["content-length"], "300000");
            assert_eq!(headers.get("transfer-encoding"), None);
            assert_eq!(headers["content-type"], "application/pdf");
            assert_eq!(headers["authorization"], "Bearer tok");
        }
        let Err(super::PostError::Failed(why)) = post("gone").await else {
            panic!("a missing file must fail the post");
        };
        assert!(why.ends_with(crate::services::connectors::UNSENT), "{why}");
        assert_eq!(*posts.lock().unwrap(), 1);
    }

    #[test]
    fn a_page_actor_is_its_organization_and_a_profile_actor_is_the_person() {
        let org = "urn:li:organization:99";
        assert_eq!(
            super::actor(org, &serde_json::json!({"organization": org})),
            org
        );
        assert_eq!(
            super::actor("abc123", &serde_json::json!({})),
            "urn:li:person:abc123"
        );
        assert_eq!(super::organization_id(org), Some("99"));
        assert_eq!(super::organization_id("urn:li:organization:"), None);
        assert_eq!(super::organization_id("urn:li:organization:abc"), None);
        assert_eq!(super::organization_id("urn:li:person:99"), None);
    }

    #[test]
    fn a_new_reply_is_named_as_the_comments_list_names_it() {
        let parent = "urn:li:comment:(urn:li:activity:6666,1)";
        let whole = "urn:li:comment:(urn:li:activity:6666,2)";
        let none = serde_json::Value::Null;
        let body = serde_json::json!({"id": "2", "commentUrn": whole});
        let bare = serde_json::json!({"id": "2"});
        let urn = |h, b| super::new_comment_urn(parent, h, b);
        assert_eq!(urn(Some("2"), &body).as_deref(), Some(whole));
        assert_eq!(urn(Some("2"), &none).as_deref(), Some(whole));
        assert_eq!(urn(None, &bare).as_deref(), Some(whole));
        assert_eq!(urn(Some(whole), &none).as_deref(), Some(whole));
        assert_eq!(urn(Some(""), &none), None);
        assert_eq!(urn(None, &none), None);
    }

    #[test]
    fn a_comment_urn_is_one_encoded_path_segment() {
        let urn = "urn:li:comment:(urn:li:activity:6666,120381273128)";
        assert_eq!(
            urn_segment(urn).as_deref(),
            Some("urn%3Ali%3Acomment%3A%28urn%3Ali%3Aactivity%3A6666%2C120381273128%29")
        );
        for bad in [
            "",
            "urn:li:share:1/../x",
            "https://x",
            "urn:li:share:1?a=b",
            "urn:li:share:1 2",
        ] {
            assert!(urn_segment(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_comment_is_read_from_the_comments_api_shape() {
        let v = json!({"commentUrn": "urn:li:comment:(urn:li:activity:1,2)",
            "actor": "urn:li:person:abc", "created": {"time": 1_700_000_000_000_i64},
            "message": {"text": "great post"},
            "parentComment": "urn:li:comment:(urn:li:activity:1,1)"});
        let c = comment_of(&v).unwrap();
        assert_eq!(c.actor, "urn:li:person:abc");
        assert_eq!(c.text, "great post");
        assert_eq!(
            c.parent.as_deref(),
            Some("urn:li:comment:(urn:li:activity:1,1)")
        );
        // No comment URN, no actor or no time: not a comment.
        for k in ["commentUrn", "actor", "created"] {
            let mut v = v.clone();
            v.as_object_mut().unwrap().remove(k);
            assert!(comment_of(&v).is_none(), "{k}");
        }
    }

    use super::*;

    #[test]
    fn the_authorize_url_carries_the_scopes_and_state() {
        let l = LinkedIn::new(Some(("app".into(), "secret".into()))).unwrap();
        let url = l
            .authorize_url(
                App::Profile,
                "https://api.example/connect/linkedin/callback",
                "st",
            )
            .unwrap();
        let parsed = Url::parse(&url).unwrap();
        let q: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(parsed.host_str(), Some("www.linkedin.com"));
        assert_eq!(q["client_id"], "app");
        assert_eq!(q["scope"], "openid profile email w_member_social");
        assert_eq!(q["state"], "st");
        assert_eq!(q["response_type"], "code");
        assert!(!url.contains("secret"));
        assert!(LinkedIn::new(None)
            .unwrap()
            .authorize_url(App::Profile, "https://x", "st")
            .is_none());
    }

    #[test]
    fn pages_have_an_app_of_their_own_that_waits_for_the_approval() {
        let mut l = LinkedIn::new(Some(("app".into(), "secret".into()))).unwrap();
        l.community_api = true;
        // The approval says nothing about the app for profiles, which cannot hold it.
        assert!(!l.configured(App::Pages));
        assert!(l.authorize_url(App::Pages, "https://x", "st").is_none());
        l.pages_app_cell()
            .set(Some(("pages".into(), "secret2".into())));
        assert!(l.configured(App::Pages));
        let url = l.authorize_url(App::Pages, "https://x", "st").unwrap();
        let q: std::collections::HashMap<_, _> = Url::parse(&url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        assert_eq!(q["client_id"], "pages");
        assert_eq!(q["scope"], PAGE_SCOPES);
        assert!(!q["scope"].contains("openid"));
        l.community_api = false;
        assert!(!l.configured(App::Pages) && l.configured(App::Profile));
    }

    #[test]
    fn commentary_escapes_reserved_characters_but_keeps_hashtags() {
        assert_eq!(
            commentary("a (b) *c* #tag # x_y @z"),
            r"a \(b\) \*c\* #tag \# x\_y \@z"
        );
        assert_eq!(commentary("end #"), r"end \#");
        assert_eq!(commentary(r"a\b|c"), r"a\\b\|c");
        assert_eq!(commentary("plain, text."), "plain, text.");
    }

    #[test]
    fn only_linkedins_own_upload_urls_are_accepted() {
        let l = LinkedIn::new(None).unwrap();
        for ok in [
            "https://www.linkedin.com/dms-uploads/C5/uploadedVideo?sau=x",
            "https://api.linkedin.com/up/1",
            "https://linkedin.com/up",
        ] {
            assert!(l.upload_allowed(ok), "{ok}");
        }
        for bad in [
            "https://api.linkedin.com.evil.net/x",
            "https://api.linkedin.com@evil.net/x",
            "https://user:pw@www.linkedin.com/x",
            "https://evil.net/api.linkedin.com",
            "https://notlinkedin.com/x",
            "http://www.linkedin.com/x",
            "http://api.linkedin.com/x",
            "//evil.net/x",
            "not a url",
        ] {
            assert!(!l.upload_allowed(bad), "{bad}");
        }
    }

    #[test]
    fn a_document_is_titled_by_the_first_line_of_the_body() {
        assert_eq!(document_title("Q3 report\nmore text"), "Q3 report");
        assert_eq!(document_title("\n  \n  Hello  \nx"), "Hello");
        assert_eq!(document_title(""), "Document");
        assert_eq!(document_title("   \n "), "Document");
        assert_eq!(document_title(&"a".repeat(150)).chars().count(), 100);
        // 99 letters, then a family emoji (one grapheme of seven chars): kept whole or not at all.
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
        let title = document_title(&format!("{}{family}{family}", "a".repeat(99)));
        assert_eq!(title, format!("{}{family}", "a".repeat(99)));
    }

    #[test]
    fn urns_are_encoded_only_when_plain() {
        assert_eq!(
            encoded("urn:li:share:123").as_deref(),
            Some("urn%3Ali%3Ashare%3A123")
        );
        assert_eq!(encoded("123"), None);
        assert_eq!(encoded("urn:li:share:1/../x"), None);
        assert_eq!(
            post_url("urn:li:share:1"),
            "https://www.linkedin.com/feed/update/urn:li:share:1"
        );
    }

    #[test]
    fn refusals_name_the_reason_without_links() {
        let body = json!({"message": "Bad https://api.linkedin.com/x?access_token=abc thing"});
        assert_eq!(reason(&body, reqwest::StatusCode::BAD_REQUEST), "Bad thing");
        assert_eq!(
            reason(&Value::Null, reqwest::StatusCode::BAD_GATEWAY),
            "HTTP 502"
        );
    }

    #[test]
    fn alt_texts_are_stripped_from_one_image_or_several() {
        let mut one = json!({"content": {"media": {"id": "i", "altText": "a"}}});
        strip_alt(&mut one);
        assert_eq!(one, json!({"content": {"media": {"id": "i"}}}));
        let mut many = json!({"content": {"multiImage": {"images": [
            {"id": "1", "altText": "a"}, {"id": "2"}]}}});
        strip_alt(&mut many);
        assert_eq!(
            many,
            json!({"content": {"multiImage": {"images": [{"id": "1"}, {"id": "2"}]}}})
        );
        let mut none = json!({"commentary": "x"});
        strip_alt(&mut none);
        assert_eq!(none, json!({"commentary": "x"}));
    }
}
