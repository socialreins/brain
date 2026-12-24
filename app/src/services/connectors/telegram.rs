//! Telegram (a channel or a group, through a bot the team made itself): the Bot API calls that
//! check a bot token and a chat (`getMe`, `getChat`, `getChatMember`), send a post (`sendMessage`,
//! `sendPhoto`, `sendVideo`, `sendMediaGroup`) and delete one (`deleteMessage`). There is no
//! OAuth and no app of ours: the token of a bot that may post in the chat is the proof of
//! control. The inbox adds `setWebhook`,
//! `deleteWebhook`, a reply (`sendMessage` with `reply_parameters`) and a reaction
//! (`setMessageReaction`).
//!
//! The Bot API carries the token in the path of every call (`/bot<token>/<method>`), so nothing
//! here ever logs, returns or stores an address: request errors are logged `without_url`, and
//! Telegram's own words go through `clean`, which also drops the token should it ever be
//! echoed. File links (`/file/bot<token>/...`) carry it too, so no file is ever read from
//! Telegram and no chat photo is kept.
use std::time::Duration;

use reqwest::multipart;
use serde_json::{json, Value};

use super::bluesky::{InboxError, PostError};
use crate::services::media::Blob;

/// The Bot API. `TELEGRAM_API_URL` (`config.rs`) names another one, a local Bot API server.
pub const API_URL: &str = "https://api.telegram.org";
/// Longest one post (the upload and the calls) may take.
pub const PUBLISH_TIMEOUT: Duration = Duration::from_secs(300);
/// The longest one upload request may take, whatever its size (`publish::PUBLISH_LIMIT`).
const UPLOAD_MAX: Duration = Duration::from_secs(14 * 60);
/// What `sendPhoto` and `sendVideo` are given. Telegram's clients play MPEG4 videos and may
/// show another format as a document, so only MP4 goes out as a video.
pub const PHOTO_TYPES: [&str; 2] = ["image/jpeg", "image/png"];
pub const VIDEO_TYPES: [&str; 1] = ["video/mp4"];
/// The longest wait Telegram may ask for (`retry_after`) before the text that follows a media
/// post is sent once more in place; a longer one takes the media back instead.
const FOLLOW_WAIT_MAX: u64 = 30;
/// The permissions a bot that is not an administrator needs in a group.
const SENDS: [&str; 3] = ["can_send_messages", "can_send_photos", "can_send_videos"];

/// Why a connect attempt failed; `code` is the API error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Not the shape of a bot token, or Telegram does not know it.
    InvalidToken,
    /// Neither `@username` nor a numeric chat id.
    InvalidChat,
    /// Telegram knows no such chat, or the bot cannot see it.
    ChatNotFound,
    /// A private chat with a person: only channels and groups are posted to.
    ChatNotSupported,
    /// The bot is not in the chat, or may not post there.
    CannotPost,
    RateLimited,
    Unreachable,
    /// An answer this code cannot read.
    Failed,
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidToken => "invalid_token",
            Self::InvalidChat => "invalid_chat",
            Self::ChatNotFound => "chat_not_found",
            Self::ChatNotSupported => "chat_not_supported",
            Self::CannotPost => "bot_cannot_post",
            Self::RateLimited => "rate_limited",
            Self::Unreachable => "telegram_unreachable",
            Self::Failed => "telegram_failed",
        }
    }
}

/// The chat a user named: its numeric id, or its public `username` (no `@`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatRef {
    Id(i64),
    Username(String),
}

/// A bot token as @BotFather gives it (`<bot id>:<secret>`), trimmed. Only this shape ever
/// reaches the path of a call, so a token can never add a path segment or a query.
pub fn token(raw: &str) -> Option<&str> {
    let t = raw.trim();
    let (id, secret) = t.split_once(':')?;
    let id_ok = (1..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit());
    let secret_ok = (20..=128).contains(&secret.len())
        && secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    (id_ok && secret_ok).then_some(t)
}

/// The chat as typed: a numeric id (`-1001234567890`), or a public username as `@name`, `name`
/// or a `t.me/name` link.
pub fn chat(raw: &str) -> Option<ChatRef> {
    let c = raw.trim();
    let digits = c.strip_prefix('-').unwrap_or(c);
    if !digits.is_empty() && digits.len() <= 19 && digits.bytes().all(|b| b.is_ascii_digit()) {
        return c.parse().ok().filter(|id| *id != 0).map(ChatRef::Id);
    }
    let c = c
        .strip_prefix("https://")
        .or_else(|| c.strip_prefix("http://"))
        .unwrap_or(c);
    let c = c.strip_prefix("t.me/").unwrap_or(c);
    let name = c.strip_prefix('@').unwrap_or(c).trim_end_matches('/');
    username(name).map(|n| ChatRef::Username(n.to_owned()))
}

/// A Telegram username: 4 to 32 letters, digits and underscores, a letter first.
fn username(name: &str) -> Option<&str> {
    let ok = (4..=32).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    ok.then_some(name)
}

/// A chat a bot may post to.
#[derive(Debug, PartialEq, Eq)]
pub struct Connected {
    pub chat_id: i64,
    /// `channel`, `group` or `supergroup`.
    pub kind: String,
    pub title: String,
    /// The chat's public username, without `@`; none for a private chat.
    pub username: Option<String>,
    pub bot_id: i64,
    pub bot_username: Option<String>,
}

/// Whether the bot whose membership of a chat of `kind` is `member` may post there, `defaults`
/// being the chat's default member permissions. In a channel only an administrator with
/// `can_post_messages` posts (the right exists for channels only). In a group every
/// administrator may send, and so may a plain member unless the group's defaults, or the
/// bot's own restrictions, hold back text, photos or videos.
pub fn may_post(kind: &str, member: &Value, defaults: &Value) -> bool {
    let group = matches!(kind, "group" | "supergroup");
    match member["status"].as_str().unwrap_or_default() {
        "creator" => true,
        "administrator" if kind == "channel" => member["can_post_messages"].as_bool() == Some(true),
        "administrator" => group,
        "member" if group => SENDS.iter().all(|k| defaults[k].as_bool() != Some(false)),
        "restricted" if group => {
            member["is_member"].as_bool() == Some(true)
                && SENDS.iter().all(|k| member[k].as_bool() == Some(true))
        }
        _ => false,
    }
}

/// The message ids of a saved post: `remote_id` holds every message it made, comma separated
/// (one for a text or a single file, one per item of an album, and one more for a text that
/// followed the media).
pub fn message_ids(remote_id: &str) -> Option<Vec<i64>> {
    let ids: Option<Vec<i64>> = remote_id
        .split(',')
        .map(|p| p.parse().ok().filter(|id| *id > 0 && !p.starts_with('+')))
        .collect();
    ids.filter(|ids| (1..=11).contains(&ids.len()))
}

/// The public link to a post: its first message in a chat with a username. A private chat has
/// none.
pub fn post_url(handle: Option<&str>, remote_id: &str) -> Option<String> {
    let name = username(handle?.trim_start_matches('@'))?;
    let first = message_ids(remote_id)?.into_iter().next()?;
    Some(format!("https://t.me/{name}/{first}"))
}

/// How many characters Telegram counts in `text`: UTF-16 code units, as it counts everywhere
/// else, so an emoji is two (see `socialreins_core::post::telegram_length`).
fn length(text: &str) -> usize {
    socialreins_core::post::telegram_length(text)
}

/// One file of a post: a photo or a video, by its type.
pub struct File<'a> {
    pub bytes: &'a Blob,
    pub content_type: &'a str,
}

impl File<'_> {
    fn video(&self) -> bool {
        self.content_type.starts_with("video/")
    }
}

/// A call Telegram answered with `ok: false`.
#[derive(Debug)]
struct Refusal {
    /// Telegram's `error_code`, else the HTTP status.
    status: u16,
    /// Telegram's `description`, through `clean`.
    said: String,
    /// `parameters.retry_after`: the seconds to wait before the call may be made again.
    retry_after: Option<u64>,
    /// `parameters.migrate_to_chat_id` was given: the group became a supergroup.
    migrated: bool,
}

/// Why a call gave no result.
#[derive(Debug)]
enum CallError {
    /// No answer that can be read. `sure` when the connection never opened, so nothing was sent.
    NoAnswer {
        sure: bool,
    },
    Refused(Refusal),
}

/// The body of a call.
enum Payload {
    Json(Value),
    Form(multipart::Form),
}

fn failed(msg: impl Into<String>) -> PostError {
    PostError::Failed(msg.into())
}

/// Telegram's words for a refused call, safe to store and show: without `token` (never echoed
/// as far as is known, dropped all the same), without links, without the status prefix, cut
/// short.
fn clean(said: &str, token: &str) -> String {
    let said = said.replace(token, "");
    let said = ["Bad Request: ", "Forbidden: ", "Unauthorized: "]
        .iter()
        .find_map(|p| said.strip_prefix(p))
        .unwrap_or(&said);
    let words: Vec<&str> = said
        .split_whitespace()
        .filter(|w| !w.contains("://") && !w.contains("/bot"))
        .collect();
    words.join(" ").chars().take(200).collect()
}

/// Whether Telegram refused the call because the bot may not act in the chat.
fn no_rights(r: &Refusal) -> bool {
    let said = r.said.to_ascii_lowercase();
    [
        "not enough rights",
        "need administrator rights",
        "have no rights",
        "chat_write_forbidden",
        "chat_admin_required",
        "bot was kicked",
        "bot is not a member",
    ]
    .iter()
    .any(|p| said.contains(p))
}

/// What a refused publish or delete call means. A token Telegram no longer knows (`401`, or the
/// `404` it answers for one it never knew) and a bot that was removed from the chat or lost the
/// right to post (`403`, or a `400` that says so) are `Reconnect`. A flood limit says how long
/// Telegram asked to wait; the caller decides whether that certainly sent nothing. A group that
/// became a supergroup has a new id, so it is connected again. Anything else is `Failed` with
/// `step` and Telegram's reason.
fn refusal(r: &Refusal, step: &str) -> PostError {
    if matches!(r.status, 401 | 403 | 404) || no_rights(r) {
        return PostError::Reconnect;
    }
    if r.status == 429 {
        return failed(limited(r));
    }
    if r.migrated {
        return failed(
            "The group became a supergroup, which has a new chat id. Connect the chat again \
             under Connections.",
        );
    }
    if r.said.is_empty() {
        return failed(format!("{step}: Telegram refused it (HTTP {}).", r.status));
    }
    failed(format!(
        "{step}: Telegram said: {}.",
        r.said.trim_end_matches('.')
    ))
}

fn limited(r: &Refusal) -> String {
    match r.retry_after {
        Some(s) => format!(
            "Telegram is limiting this bot for now and asked to wait {s} seconds. Try again \
             after that."
        ),
        None => "Telegram is limiting this bot for now. Try again in a little while.".into(),
    }
}

/// What a send call that failed means for a publish: `step` says which. A flood limit and a
/// connection that never opened sent nothing (`UNSENT`); an answer that never came may have
/// posted.
fn send_error(e: CallError, step: &str) -> PostError {
    match e {
        CallError::NoAnswer { sure: true } => failed(super::unsent(
            format!("{step}: Telegram could not be reached."),
            true,
        )),
        CallError::NoAnswer { sure: false } => failed(format!(
            "{step}: Telegram did not answer; it may have posted, check the chat."
        )),
        CallError::Refused(r) if r.status == 429 => failed(super::unsent(limited(&r), true)),
        CallError::Refused(r) if r.status >= 500 => match refusal(&r, step) {
            PostError::Failed(msg) => failed(super::in_doubt(msg)),
            e => e,
        },
        CallError::Refused(r) => refusal(&r, step),
    }
}

/// Whether a failed send may have gone out: no answer after the request left, or a server error.
fn may_be_up(e: &CallError) -> bool {
    match e {
        CallError::NoAnswer { sure } => !sure,
        CallError::Refused(r) => r.status >= 500,
    }
}

/// What a refused webhook call means.
fn webhook_error(e: CallError) -> Error {
    match e {
        CallError::NoAnswer { .. } => Error::Unreachable,
        CallError::Refused(r) if matches!(r.status, 401 | 404) => Error::InvalidToken,
        CallError::Refused(r) if r.status == 429 => Error::RateLimited,
        CallError::Refused(_) => Error::Failed,
    }
}

/// What a failed reply or reaction means for the person. A removed or restricted bot, and a
/// token Telegram no longer knows, need the chat connected again; a person who blocked the bot
/// does not.
fn inbox_error(e: CallError) -> InboxError {
    match e {
        CallError::NoAnswer { sure: true } => {
            InboxError::Telegram("Telegram could not be reached. Nothing was sent.".into())
        }
        CallError::NoAnswer { sure: false } => InboxError::Telegram(
            "Telegram did not answer; it may have been sent, check the chat.".into(),
        ),
        CallError::Refused(r) => {
            let said = r.said.to_ascii_lowercase();
            if said.contains("blocked by the user") || said.contains("user is deactivated") {
                return InboxError::Telegram(
                    "This person blocked the bot or left Telegram, so nothing was sent.".into(),
                );
            }
            if said.contains("chat not found") || said.contains("have no rights to send") {
                return InboxError::Telegram(
                    "Telegram will not let the bot write there (it was removed, or lost its \
                     right to send). Nothing was sent."
                        .into(),
                );
            }
            if matches!(r.status, 401 | 403 | 404) || no_rights(&r) {
                return InboxError::TelegramReconnect;
            }
            if r.status == 429 {
                return InboxError::RateLimited;
            }
            if r.said.is_empty() {
                return InboxError::Telegram(format!("Telegram refused it (HTTP {}).", r.status));
            }
            InboxError::Telegram(format!("Telegram said: {}.", r.said.trim_end_matches('.')))
        }
    }
}

/// The message id of a sent message. Telegram answers `0` for a message it scheduled by itself
/// instead of sending (a video to a very large chat), which cannot be linked or deleted.
fn message_id(sent: &Value) -> Result<i64, PostError> {
    sent["message_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            failed("Telegram took the post but named no message: it may be live, check the chat.")
        })
}

/// The Bot API client. It holds no token: each call is given the account's own.
#[derive(Clone)]
pub struct Telegram {
    /// Tests point this at a mock.
    pub api_url: String,
    client: reqwest::Client,
}

impl Telegram {
    pub fn new(api_url: &str) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("SocialReins")
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        Ok(Self {
            api_url: api_url.trim_end_matches('/').to_owned(),
            client,
        })
    }

    /// One Bot API call: `result` when Telegram says `ok`. The address holds the token, so the
    /// request error is logged without it and nothing of the request is ever returned.
    async fn call(
        &self,
        token: &str,
        method: &'static str,
        payload: Payload,
        timeout: Option<Duration>,
    ) -> Result<Value, CallError> {
        let mut req = self
            .client
            .post(format!("{}/bot{token}/{method}", self.api_url));
        req = match payload {
            Payload::Json(body) => req.json(&body),
            Payload::Form(form) => req.multipart(form),
        };
        if let Some(limit) = timeout {
            req = req.timeout(limit);
        }
        let res = req.send().await.map_err(|e| {
            let sure = super::never_sent(&e);
            tracing::warn!(error = %e.without_url(), method, "telegram call failed");
            CallError::NoAnswer { sure }
        })?;
        let status = res.status();
        let body: Value = res.json().await.unwrap_or(Value::Null);
        if status.is_success() && body["ok"].as_bool() == Some(true) {
            return Ok(body["result"].clone());
        }
        if body["ok"].as_bool() != Some(false) {
            // Not the Bot API's answer (a proxy's error page, a cut-off body).
            tracing::warn!(
                method,
                status = status.as_u16(),
                "telegram answer unreadable"
            );
            return Err(CallError::NoAnswer { sure: false });
        }
        let code = body["error_code"]
            .as_u64()
            .and_then(|c| u16::try_from(c).ok())
            .unwrap_or(status.as_u16());
        let said = clean(body["description"].as_str().unwrap_or_default(), token);
        tracing::warn!(method, status = code, said, "telegram refused a call");
        Err(CallError::Refused(Refusal {
            status: code,
            said,
            retry_after: body["parameters"]["retry_after"].as_u64(),
            migrated: body["parameters"]["migrate_to_chat_id"].is_number(),
        }))
    }

    async fn ask(
        &self,
        token: &str,
        method: &'static str,
        body: Value,
    ) -> Result<Value, CallError> {
        self.call(token, method, Payload::Json(body), None).await
    }

    /// Checks a token and a chat for connecting: the token is a bot's (`getMe`), the chat is a
    /// channel or a group the bot can see (`getChat`), and the bot may post there
    /// (`getChatMember` for the bot itself, `may_post`). Nothing is sent to the chat.
    pub async fn connect(&self, token: &str, chat: &ChatRef) -> Result<Connected, Error> {
        // What a refusal means when nothing more specific applies.
        let other = |e: CallError| match e {
            CallError::NoAnswer { .. } => Error::Unreachable,
            CallError::Refused(r) if matches!(r.status, 401 | 404) => Error::InvalidToken,
            CallError::Refused(r) if r.status == 429 => Error::RateLimited,
            CallError::Refused(_) => Error::Failed,
        };
        let me = self.ask(token, "getMe", json!({})).await.map_err(other)?;
        let Some(bot_id) = me["id"].as_i64() else {
            return Err(Error::Failed);
        };
        let named = match chat {
            ChatRef::Id(id) => json!(id),
            ChatRef::Username(name) => json!(format!("@{name}")),
        };
        let found = self
            .ask(token, "getChat", json!({ "chat_id": named }))
            .await
            .map_err(|e| match e {
                CallError::Refused(r) if r.status == 400 => Error::ChatNotFound,
                // The bot was removed from the chat.
                CallError::Refused(r) if r.status == 403 => Error::CannotPost,
                e => other(e),
            })?;
        let (Some(chat_id), Some(kind)) = (found["id"].as_i64(), found["type"].as_str()) else {
            return Err(Error::Failed);
        };
        if !matches!(kind, "channel" | "group" | "supergroup") {
            return Err(Error::ChatNotSupported);
        }
        let ask = json!({ "chat_id": chat_id, "user_id": bot_id });
        let member = self
            .ask(token, "getChatMember", ask)
            .await
            .map_err(|e| match e {
                CallError::Refused(r) if matches!(r.status, 400 | 403) => Error::CannotPost,
                e => other(e),
            })?;
        if !may_post(kind, &member, &found["permissions"]) {
            return Err(Error::CannotPost);
        }
        let text = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let name = text(&found["username"]).filter(|n| username(n).is_some());
        let title = text(&found["title"])
            .or_else(|| name.as_ref().map(|n| format!("@{n}")))
            .unwrap_or_else(|| chat_id.to_string());
        Ok(Connected {
            chat_id,
            kind: kind.to_owned(),
            title: title.chars().take(255).collect(),
            username: name,
            bot_id,
            bot_username: text(&me["username"]),
        })
    }

    /// Sends a post to the chat and answers the id of every message it made, in order: the
    /// text; or one photo or video with the text as its caption; or an album of 2 to 10 with
    /// the caption on the first. A text over the caption limit goes out as its own message, a
    /// reply to the (first) media message. Plain text: no `parse_mode`, so nothing in a post is
    /// read as markup. Never retried by the caller after an answer: a repeat could post twice.
    pub async fn post(
        &self,
        token: &str,
        chat_id: i64,
        text: &str,
        files: &[File<'_>],
    ) -> Result<Vec<i64>, PostError> {
        use socialreins_core::post::{
            TELEGRAM_MAX_CAPTION, TELEGRAM_MAX_CHARS, TELEGRAM_MAX_MEDIA,
        };
        let has_text = !text.trim().is_empty();
        if length(text) > TELEGRAM_MAX_CHARS {
            return Err(failed(format!(
                "The text is {} characters; Telegram takes {TELEGRAM_MAX_CHARS}.",
                length(text)
            )));
        }
        if files.len() > TELEGRAM_MAX_MEDIA {
            return Err(failed(format!(
                "Telegram takes at most {TELEGRAM_MAX_MEDIA} photos or videos in one post."
            )));
        }
        if files.is_empty() {
            if !has_text {
                return Err(failed("The post has no text and no media."));
            }
            let sent = self
                .message(token, chat_id, text, None)
                .await
                .map_err(|e| send_error(e, "Post"))?;
            return Ok(vec![message_id(&sent)?]);
        }
        let fits = length(text) <= TELEGRAM_MAX_CAPTION;
        let caption = (has_text && fits).then_some(text);
        let mut ids = match files {
            [one] => vec![self.single(token, chat_id, one, caption).await?],
            many => self.album(token, chat_id, many, caption).await?,
        };
        if has_text && !fits {
            match self.follow(token, chat_id, text, ids[0]).await {
                // When the text is out but its id is not known, the media is not undone.
                Ok(sent) => ids.push(message_id(&sent)?),
                Err(e) => return Err(self.undo(token, chat_id, &ids, e).await),
            }
        }
        Ok(ids)
    }

    async fn message(
        &self,
        token: &str,
        chat_id: i64,
        text: &str,
        reply_to: Option<i64>,
    ) -> Result<Value, CallError> {
        let mut body = json!({ "chat_id": chat_id, "text": text });
        if let Some(id) = reply_to {
            body["reply_parameters"] = json!({ "message_id": id });
        }
        self.ask(token, "sendMessage", body).await
    }

    /// The text that follows a media post, as a reply to it. A flood limit sent nothing, so
    /// after a short wait Telegram asked for it is sent once more.
    async fn follow(
        &self,
        token: &str,
        chat_id: i64,
        text: &str,
        media: i64,
    ) -> Result<Value, CallError> {
        let first = self.message(token, chat_id, text, Some(media)).await;
        let wait = match &first {
            Err(CallError::Refused(r)) if r.status == 429 => {
                r.retry_after.filter(|s| *s <= FOLLOW_WAIT_MAX)
            }
            _ => None,
        };
        let Some(wait) = wait else {
            return first;
        };
        super::idle(Duration::from_secs(wait) + Duration::from_millis(500)).await;
        self.message(token, chat_id, text, Some(media)).await
    }

    /// Takes back the media messages `ids` after the text that follows them was not sent, so a
    /// post is never left up half: the failure to report. When Telegram may have taken the text
    /// (no answer), nothing is deleted: the media and perhaps the text are up.
    async fn undo(&self, token: &str, chat_id: i64, ids: &[i64], e: CallError) -> PostError {
        if may_be_up(&e) {
            return failed(
                "The media is up, but Telegram gave no clear answer for the text that follows it: \
                 the text may have posted, check the chat.",
            );
        }
        let mark = format!(" {}", super::UNSENT);
        let why = match send_error(e, "Text") {
            PostError::Failed(msg) => msg.replace(&mark, ""),
            PostError::Reconnect | PostError::Denied => {
                "Text: the bot may no longer post in the chat.".to_owned()
            }
        };
        let mut left = false;
        for id in ids.iter().rev() {
            left |= self.delete_message(token, chat_id, *id).await.is_err();
        }
        if left {
            failed(format!(
                "Telegram took the media but not the text that follows it, and the media could \
                 not be removed: it may be live without its text, check the chat. {why}"
            ))
        } else {
            failed(format!(
                "Telegram took the media but not the text that follows it, so the media was \
                 removed again and nothing is up. {why}"
            ))
        }
    }

    /// One file as a form part, streamed from the store as it is sent.
    async fn part(file: &File<'_>) -> Result<multipart::Part, PostError> {
        let name = match file.content_type {
            "image/png" => "photo.png",
            "image/jpeg" => "photo.jpg",
            _ => "video.mp4",
        };
        multipart::Part::stream_with_length(file.bytes.body().await?, file.bytes.len())
            .file_name(name)
            .mime_str(file.content_type)
            .map_err(|_| failed("The file type is not valid."))
    }

    /// How long an upload of `bytes` may take: the publish limit plus the time the bytes need
    /// at `media::MIN_SPEED`.
    fn upload_limit(bytes: u64) -> Duration {
        (PUBLISH_TIMEOUT + Duration::from_secs(bytes / crate::services::media::MIN_SPEED))
            .min(UPLOAD_MAX)
    }

    /// One photo (`sendPhoto`) or video (`sendVideo`) with its caption.
    async fn single(
        &self,
        token: &str,
        chat_id: i64,
        file: &File<'_>,
        caption: Option<&str>,
    ) -> Result<i64, PostError> {
        let (method, field) = if file.video() {
            ("sendVideo", "video")
        } else {
            ("sendPhoto", "photo")
        };
        let mut form = multipart::Form::new().text("chat_id", chat_id.to_string());
        if let Some(caption) = caption {
            form = form.text("caption", caption.to_owned());
        }
        let form = form.part(field, Self::part(file).await?);
        let limit = Self::upload_limit(file.bytes.len());
        let sent = self
            .call(token, method, Payload::Form(form), Some(limit))
            .await
            .map_err(|e| send_error(e, "Post"))?;
        message_id(&sent)
    }

    /// An album (`sendMediaGroup`) of 2 to 10 photos and videos, the caption on the first: one
    /// message per file.
    async fn album(
        &self,
        token: &str,
        chat_id: i64,
        files: &[File<'_>],
        caption: Option<&str>,
    ) -> Result<Vec<i64>, PostError> {
        let mut media = Vec::new();
        let mut form = multipart::Form::new().text("chat_id", chat_id.to_string());
        for (i, file) in files.iter().enumerate() {
            let kind = if file.video() { "video" } else { "photo" };
            let mut item = json!({ "type": kind, "media": format!("attach://file{i}") });
            if let Some(caption) = caption.filter(|_| i == 0) {
                item["caption"] = json!(caption);
            }
            media.push(item);
            form = form.part(format!("file{i}"), Self::part(file).await?);
        }
        let form = form.text("media", Value::Array(media).to_string());
        let limit = Self::upload_limit(files.iter().map(|f| f.bytes.len()).sum());
        let sent = self
            .call(token, "sendMediaGroup", Payload::Form(form), Some(limit))
            .await
            .map_err(|e| send_error(e, "Post"))?;
        // One message per file. Should Telegram name fewer, those are what can be deleted.
        let ids: Vec<i64> = sent
            .as_array()
            .into_iter()
            .flatten()
            .map(message_id)
            .collect::<Result<_, _>>()?;
        if ids.is_empty() {
            return Err(message_id(&Value::Null).unwrap_err());
        }
        Ok(ids)
    }

    /// Deletes one message. One already gone counts as deleted.
    async fn delete_message(&self, token: &str, chat_id: i64, id: i64) -> Result<(), PostError> {
        let body = json!({ "chat_id": chat_id, "message_id": id });
        let r = match self.ask(token, "deleteMessage", body).await {
            Ok(_) => return Ok(()),
            Err(CallError::NoAnswer { .. }) => {
                return Err(failed("Delete: Telegram could not be reached."))
            }
            Err(CallError::Refused(r)) => r,
        };
        let said = r.said.to_ascii_lowercase();
        if r.status == 400 && said.contains("message to delete not found") {
            return Ok(());
        }
        if said.contains("can't be deleted") {
            return Err(failed(format!(
                "Telegram did not delete it: {}. A bot can delete a message only for 48 hours \
                 after it was sent.",
                r.said.trim_end_matches('.')
            )));
        }
        Err(refusal(&r, "Delete"))
    }

    /// Points the bot's webhook at `url`: Telegram sends `allowed` update kinds there with
    /// `secret` in `X-Telegram-Bot-Api-Secret-Token`. A bot has one webhook, so this replaces
    /// any other. `Error::InvalidToken` for a token Telegram does not know.
    pub async fn set_webhook(
        &self,
        token: &str,
        url: &str,
        secret: &str,
        allowed: &[&str],
    ) -> Result<(), Error> {
        let body = json!({
            "url": url,
            "secret_token": secret,
            "allowed_updates": allowed,
            "drop_pending_updates": false,
            "max_connections": 20,
        });
        self.ask(token, "setWebhook", body)
            .await
            .map(|_| ())
            .map_err(webhook_error)
    }

    /// Takes the webhook away, so Telegram sends nothing more. Updates not yet fetched stay
    /// with Telegram (`drop_pending_updates` false).
    pub async fn delete_webhook(&self, token: &str) -> Result<(), Error> {
        self.ask(
            token,
            "deleteWebhook",
            json!({ "drop_pending_updates": false }),
        )
        .await
        .map(|_| ())
        .map_err(webhook_error)
    }

    /// The discussion group linked to a channel (`getChat`'s `linked_chat_id`), none for a chat
    /// that has none and when Telegram cannot be asked.
    pub async fn linked_chat(&self, token: &str, chat_id: i64) -> Option<i64> {
        let found = self
            .ask(token, "getChat", json!({ "chat_id": chat_id }))
            .await
            .ok()?;
        found["linked_chat_id"].as_i64().filter(|id| *id != 0)
    }

    /// Sends plain text to `chat_id`, as a reply to message `reply_to` when given (sent as a
    /// plain message if that message is gone). The id of the message made. Never retried by
    /// the caller after an answer: a repeat could answer twice.
    pub async fn send_message(
        &self,
        token: &str,
        chat_id: i64,
        text: &str,
        reply_to: Option<i64>,
    ) -> Result<i64, InboxError> {
        let mut body = json!({ "chat_id": chat_id, "text": text });
        if let Some(id) = reply_to {
            body["reply_parameters"] =
                json!({ "message_id": id, "allow_sending_without_reply": true });
        }
        let sent = self.ask(token, "sendMessage", body).await.map_err(|e| {
            if may_be_up(&e) {
                InboxError::Unsure("Telegram gave no clear answer.".into())
            } else {
                inbox_error(e)
            }
        })?;
        sent["message_id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or_else(|| InboxError::Unsure("Telegram took the message but named none.".into()))
    }

    /// Sets the bot's one reaction on a message, or takes it back with `None`
    /// (`setMessageReaction`). The bot must be allowed to react in the chat.
    pub async fn set_reaction(
        &self,
        token: &str,
        chat_id: i64,
        message_id: i64,
        emoji: Option<&str>,
    ) -> Result<(), InboxError> {
        let reaction: Vec<Value> = emoji
            .map(|e| json!({ "type": "emoji", "emoji": e }))
            .into_iter()
            .collect();
        let body = json!({ "chat_id": chat_id, "message_id": message_id, "reaction": reaction });
        self.ask(token, "setMessageReaction", body)
            .await
            .map(|_| ())
            .map_err(inbox_error)
    }

    /// Deletes every message of a saved post (`message_ids`), the newest first. Telegram's
    /// refusal (a message older than 48 hours, a right the bot lost) is the error, never
    /// swallowed; a repeat after a partial delete finds the rest gone and goes on.
    pub async fn delete_post(
        &self,
        token: &str,
        chat_id: i64,
        remote_id: &str,
    ) -> Result<(), PostError> {
        let Some(ids) = message_ids(remote_id) else {
            return Err(failed("This is not a Telegram message id."));
        };
        for id in ids.into_iter().rev() {
            self.delete_message(token, chat_id, id).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn denied(status: u16, said: &str) -> CallError {
        CallError::Refused(Refusal {
            status,
            said: said.into(),
            retry_after: None,
            migrated: false,
        })
    }

    #[test]
    fn a_refused_reply_says_who_must_do_what() {
        let code = |e: CallError| inbox_error(e).code();
        // A person who blocked the bot is theirs; a bot that lost the chat must be connected again.
        assert_eq!(
            code(denied(403, "bot was blocked by the user")),
            "telegram_failed"
        );
        assert_eq!(
            code(denied(403, "bot was kicked from the supergroup chat")),
            "telegram_reconnect_required"
        );
        assert_eq!(code(denied(401, "")), "telegram_reconnect_required");
        assert_eq!(code(denied(429, "Too Many Requests")), "rate_limited");
        assert_eq!(code(denied(400, "REACTION_INVALID")), "telegram_failed");
        assert_eq!(code(CallError::NoAnswer { sure: false }), "telegram_failed");
        assert!(inbox_error(denied(403, "bot was blocked by the user"))
            .message()
            .contains("blocked the bot"));
    }

    #[test]
    fn a_webhook_refusal_is_a_bad_token_a_limit_or_a_failure() {
        assert_eq!(
            webhook_error(denied(401, "Unauthorized")),
            Error::InvalidToken
        );
        assert_eq!(webhook_error(denied(429, "")), Error::RateLimited);
        assert_eq!(
            webhook_error(denied(400, "bad webhook: HTTPS url must be provided")),
            Error::Failed
        );
        assert_eq!(
            webhook_error(CallError::NoAnswer { sure: true }),
            Error::Unreachable
        );
    }

    const TOKEN: &str = "123456:ABC-DEF1234ghIkl-zyx57W2v1u123ew11";

    #[test]
    fn a_token_is_only_ever_a_bot_id_and_a_plain_secret() {
        assert_eq!(token(&format!("  {TOKEN}\n")), Some(TOKEN));
        for bad in [
            "",
            "123456",
            ":ABC-DEF1234ghIkl-zyx57W2v1u123ew11",
            "abc:ABC-DEF1234ghIkl-zyx57W2v1u123ew11",
            "123456:short",
            "123456:ABC-DEF1234ghIkl-zyx57W2v1u123ew11/getMe",
            "123456:ABC-DEF1234ghIkl-zyx57W2v1u123ew11?x=1",
            "123456:ABC-DEF1234ghIkl-zyx57W2v1u123ew1 1",
            "123456:../../ABC-DEF1234ghIkl-zyx57W2v1u",
            "123456:ABC-DEF1234ghIkl-zyx57W2v1u123ew11#a",
            "123456:ABC%2FDEF1234ghIkl-zyx57W2v1u123ew11",
        ] {
            assert_eq!(token(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_chat_is_a_numeric_id_or_a_username() {
        assert_eq!(chat(" -1001234567890 "), Some(ChatRef::Id(-1001234567890)));
        assert_eq!(chat("42"), Some(ChatRef::Id(42)));
        let named = Some(ChatRef::Username("my_channel".into()));
        assert_eq!(chat("@my_channel"), named);
        assert_eq!(chat("my_channel"), named);
        assert_eq!(chat("https://t.me/my_channel"), named);
        assert_eq!(chat("t.me/my_channel/"), named);
        for bad in [
            "",
            "0",
            "-",
            "@",
            "@abc",
            "@1channel",
            "@my channel",
            "@my-channel",
            "my_channel/12",
            "https://t.me/+AbCdEf",
            "https://evil.example/my_channel",
            "99999999999999999999",
            "@a_name_that_is_much_longer_than_32_characters",
        ] {
            assert_eq!(chat(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_a_bot_that_may_post_passes() {
        let none = Value::Null;
        // A channel: only an administrator with the right to post (channels only).
        let admin = |post: bool| json!({"status": "administrator", "can_post_messages": post});
        assert!(may_post("channel", &admin(true), &none));
        assert!(!may_post("channel", &admin(false), &none));
        assert!(!may_post(
            "channel",
            &json!({"status": "administrator"}),
            &none
        ));
        assert!(!may_post("channel", &json!({"status": "member"}), &none));
        assert!(!may_post("channel", &json!({"status": "left"}), &none));
        assert!(!may_post("channel", &json!({"status": "kicked"}), &none));
        // A group: an administrator has no such field and may always send.
        for kind in ["group", "supergroup"] {
            assert!(may_post(kind, &json!({"status": "administrator"}), &none));
            assert!(may_post(kind, &json!({"status": "member"}), &none));
            let open = json!({"can_send_messages": true, "can_send_photos": true});
            assert!(may_post(kind, &json!({"status": "member"}), &open));
            let closed = json!({"can_send_messages": false});
            assert!(!may_post(kind, &json!({"status": "member"}), &closed));
            let no_photos = json!({"can_send_messages": true, "can_send_photos": false});
            assert!(!may_post(kind, &json!({"status": "member"}), &no_photos));
            assert!(may_post(kind, &json!({"status": "administrator"}), &closed));
            assert!(!may_post(kind, &json!({"status": "left"}), &none));
            assert!(!may_post(kind, &json!({"status": "kicked"}), &none));
        }
        let held = |member: bool, send: bool| {
            json!({"status": "restricted", "is_member": member, "can_send_messages": send,
                "can_send_photos": true, "can_send_videos": true})
        };
        assert!(may_post("supergroup", &held(true, true), &none));
        assert!(!may_post("supergroup", &held(true, false), &none));
        assert!(!may_post("supergroup", &held(false, true), &none));
        // A private chat with a person is never posted to.
        assert!(!may_post("private", &json!({"status": "member"}), &none));
        assert!(!may_post(
            "private",
            &json!({"status": "administrator"}),
            &none
        ));
    }

    #[test]
    fn a_saved_post_names_every_message_and_links_the_first() {
        assert_eq!(message_ids("7"), Some(vec![7]));
        assert_eq!(message_ids("7,8,9"), Some(vec![7, 8, 9]));
        for bad in [
            "",
            "7,",
            "a",
            "0",
            "-3",
            "+3",
            "7,,8",
            "7 8",
            "1,2,3,4,5,6,7,8,9,10,11,12",
        ] {
            assert_eq!(message_ids(bad), None, "{bad}");
        }
        assert_eq!(
            post_url(Some("@my_channel"), "7,8").as_deref(),
            Some("https://t.me/my_channel/7")
        );
        assert_eq!(post_url(None, "7"), None);
        assert_eq!(post_url(Some("@my_channel"), "x"), None);
        assert_eq!(post_url(Some("@bad/name"), "7"), None);
    }

    #[test]
    fn telegrams_words_never_carry_the_token_or_a_link() {
        let said = format!(
            "Bad Request: wrong file at https://api.telegram.org/file/bot{TOKEN}/photos/a.jpg \
             for {TOKEN}"
        );
        let cleaned = clean(&said, TOKEN);
        assert_eq!(cleaned, "wrong file at for");
        assert!(!cleaned.contains("ABC-DEF"));
        assert_eq!(
            clean("Forbidden: bot was kicked from the channel chat", TOKEN),
            "bot was kicked from the channel chat"
        );
        assert_eq!(clean(&"x".repeat(500), TOKEN).len(), 200);
    }

    /// What the log would print, kept for a test to read.
    #[derive(Clone, Default)]
    struct Kept(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Kept {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_call_that_never_connects_logs_no_address_and_no_token() {
        // A port nothing listens on: the request error is the one that names the address.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let kept = Kept::default();
        let out = kept.clone();
        let log = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_writer(move || out.clone())
            .finish();
        let guard = tracing::subscriber::set_default(log);
        let telegram = Telegram::new(&format!("http://127.0.0.1:{port}")).unwrap();
        let e = telegram.ask(TOKEN, "getMe", json!({})).await.unwrap_err();
        drop(guard);
        assert!(matches!(e, CallError::NoAnswer { sure: true }), "{e:?}");
        let said = String::from_utf8(kept.0.lock().unwrap().clone()).unwrap();
        assert!(said.contains("telegram call failed"), "{said}");
        for secret in [TOKEN, "ABC-DEF", "/bot", &port.to_string()] {
            assert!(!said.contains(secret), "{secret} in {said}");
        }
    }

    fn refused(status: u16, said: &str, retry_after: Option<u64>) -> Refusal {
        Refusal {
            status,
            said: said.into(),
            retry_after,
            migrated: false,
        }
    }

    #[test]
    fn a_dead_token_or_a_removed_bot_is_a_reconnect_and_a_flood_limit_sent_nothing() {
        for (status, said) in [
            (401, "Unauthorized"),
            (404, "Not Found"),
            (403, "bot was kicked from the channel chat"),
            (403, "bot is not a member of the supergroup chat"),
            (400, "not enough rights to send text messages to the chat"),
            (400, "need administrator rights in the channel chat"),
            (400, "CHAT_WRITE_FORBIDDEN"),
        ] {
            assert_eq!(
                refusal(&refused(status, said, None), "Post"),
                PostError::Reconnect,
                "{said}"
            );
        }
        let e = send_error(
            CallError::Refused(refused(429, "Too Many Requests: retry after 17", Some(17))),
            "Post",
        );
        let PostError::Failed(msg) = e else {
            panic!("a failure");
        };
        assert!(msg.contains("wait 17 seconds"), "{msg}");
        assert!(msg.ends_with(crate::services::connectors::UNSENT), "{msg}");
        let e = send_error(
            CallError::Refused(refused(400, "chat not found", None)),
            "Post",
        );
        assert_eq!(e, failed("Post: Telegram said: chat not found."));
        // No answer after the request went out may have posted; one never sent did not.
        let PostError::Failed(msg) = send_error(CallError::NoAnswer { sure: false }, "Post") else {
            panic!("a failure");
        };
        assert!(msg.contains("may have posted"), "{msg}");
        assert!(!msg.contains(crate::services::connectors::UNSENT));
        let PostError::Failed(msg) = send_error(CallError::NoAnswer { sure: true }, "Post") else {
            panic!("a failure");
        };
        assert!(msg.ends_with(crate::services::connectors::UNSENT), "{msg}");
        let mut moved = refused(400, "group chat was upgraded to a supergroup chat", None);
        moved.migrated = true;
        let PostError::Failed(msg) = refusal(&moved, "Post") else {
            panic!("a failure");
        };
        assert!(msg.contains("supergroup"), "{msg}");
    }
}
