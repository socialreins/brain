//! Facebook and Instagram in the inbox. `POST /webhooks/meta` (`http/handlers/meta_webhook.rs`)
//! hands each signed delivery to `ingest`, which stores comments (Page `feed`, Instagram
//! `comments`) and direct messages (`messaging`) of every connected account, across all teams,
//! into `inbox_items` with the same unique key as Bluesky, so a repeated delivery adds nothing.
//! `follow_up` then fills in what the webhook leaves out (a sender's name, an Instagram link)
//! and runs automations on new items. An Instagram reply to a story (`message.reply_to.story`)
//! is a `dm` with `story_reply` set: it runs `story_reply` automations, not `dm_received` ones.
//! A click on a quick reply button (`message.quick_reply.payload`) is a `dm` with
//! `button_payload` set: it runs `button_clicked` automations, not `dm_received` ones either. So
//! is a click on a button of a message that also holds a link (`postback`).
//! Replies and DMs go out through `send`, once, never retried.
//!
//! The webhook is the only live source, so a delivery Meta never made (an outage of ours, or an
//! account connected a week after its comments) would stay missing. `tick` therefore reads each
//! account's last 7 days again, on connect and then hourly (`backfill`): the Page's recent
//! posts and their comments, or the Instagram account's recent media and their comments, and the
//! Page's conversations. Items go in with the webhook's unique key, so nothing is stored twice.
//! A backfilled item younger than a day is left for the automation sweep (its comment-to-DM
//! still works, within Meta's windows); an older one is marked automated. The first read of an
//! account marks every item automated, so connecting an account (or deploying this) never
//! answers a week of old comments.
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
    time::{Duration as Wait, Instant},
};

use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use serde_json::Value;
use tokio::sync::{Notify, Semaphore};
use uuid::Uuid;

use crate::{
    models::{InboxItem, SocialAccount},
    state::AppState,
};

use crate::services::automations;

use crate::services::connectors::{
    bluesky::{Author, InboxError},
    meta::{Moderate, To, WEBHOOK_FIELDS},
};

use crate::services::inbox::{self, Attachment, Button, Fresh, Via};

use crate::services::looked_up::LookedUp;

use crate::services::pictures;

use crate::services::rate_limit;

/// A private reply to a comment works within 7 days of it.
pub(crate) const PRIVATE_REPLY_DAYS: i64 = 7;
/// A message to a person works within 24 hours of their last message.
pub(crate) const MESSAGE_HOURS: i64 = 24;
/// Longest quick reply payload kept; ours are at most 64.
const MAX_PAYLOAD_CHARS: usize = 200;
/// A person's reply, with Meta's Human Agent feature, may go out this long after their last message.
pub(crate) const HUMAN_AGENT_DAYS: i64 = 7;
/// An account is read again this long after its last read. A tick claims `BACKFILL_CHUNK`
/// accounts at a time, oldest read first, reads `BACKFILL_SLOTS` at once and claims the next chunk
/// until nothing is due or `TICK_BUDGET` is spent, so a thousand accounts fit in the hour (it was
/// 4 a minute, one after another: 240 an hour at best).
const BACKFILL_EVERY_MINUTES: i64 = 60;
const BACKFILL_CHUNK: i64 = 12;
const BACKFILL_SLOTS: usize = 4;
/// No new chunk is claimed after this; the next tick carries on.
const TICK_BUDGET: Wait = Wait::from_secs(45);
/// Backfills running at once across the process (about 110 Graph calls each, one Page each).
static SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(BACKFILL_SLOTS));
/// Longest one account's read takes; what it reached is kept and the rest waits for the next
/// hour (shortcut: no resume cursor, since a read is capped at about 110 calls).
const BACKFILL_BUDGET: Wait = Wait::from_secs(30);
/// Items asked for in a call, and the most pages one list is followed for.
const PAGE_SIZE: &str = "25";
const POST_PAGES: usize = 2;
const COMMENT_PAGES: usize = 2;
const CONVERSATION_PAGES: usize = 4;
/// Replies Graph sends with a comment, and the ones read after that when a comment has more.
/// A reply to one of our replies can sit past the page Graph sent inline (`replies` paginates
/// on its own), so the next pages are read, bounded per comment and per pass.
const COMMENT_REPLIES: &str = "25";
const REPLY_PAGES: usize = 2;
const REPLY_COMMENTS: usize = 10;
/// Older posts that still hold an unanswered comment from the last `inbox::ANSWERED_DAYS` days
/// are read again, `OPEN_POSTS` a round, resumed after the account's saved cursor, for the replies
/// the account wrote there.
const OPEN_POSTS: i64 = 8;
/// Messages read of each conversation (the newest).
const CONVERSATION_MESSAGES: &str = "10";
/// A backfilled item older than this is stored but never answered by an automation.
const AUTOMATE_WITHIN_HOURS: i64 = 24;

fn sid(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn at(secs: Option<i64>, millis: Option<i64>) -> DateTime<FixedOffset> {
    let from_ms = millis.and_then(DateTime::from_timestamp_millis);
    from_ms
        .or_else(|| secs.and_then(|s| DateTime::from_timestamp(s, 0)))
        .unwrap_or_else(Utc::now)
        .fixed_offset()
}

/// What a Facebook comment carries besides text: a `photo` or `video` link, or an `attachment`
/// (a sticker or GIF comes as one, with `media.image.src`).
fn comment_attachments(v: &Value) -> Vec<Attachment> {
    let a = &v["attachment"];
    let attached = a.is_object().then(|| {
        let kind = match a["type"].as_str().unwrap_or_default() {
            "sticker" => "sticker",
            t if t.starts_with("animated_image") => "gif",
            t if t.starts_with("video") => "video",
            "photo" => "image",
            _ => "link",
        };
        let src = a["media"]["image"]["src"].as_str();
        match kind {
            "link" => Attachment::new(kind, a["url"].as_str(), src),
            _ => Attachment::new(kind, src.or(a["url"].as_str()), src),
        }
    });
    [
        Attachment::new("image", v["photo"].as_str(), None),
        Attachment::new("video", v["video"].as_str(), None),
    ]
    .into_iter()
    .chain(attached)
    .flatten()
    .collect()
}

/// The files a message carries: a webhook lists them as an array, a Graph conversation under
/// `attachments.data`, and a shared post, reel or product a listed message carries under
/// `shares.data`.
fn message_files(msg: &Value) -> Vec<&Value> {
    let attached = msg["attachments"]
        .as_array()
        .or_else(|| msg["attachments"]["data"].as_array())
        .into_iter()
        .flatten();
    let shares = msg["shares"]["data"].as_array().into_iter().flatten();
    attached.chain(shares).collect()
}

/// The picture of a webhook product template: `product.elements`, an array in the webhook and
/// `{data: [...]}` in a listed message.
fn template_picture(p: &Value) -> Option<&str> {
    let elements = &p["product"]["elements"];
    elements[0]["image_url"]
        .as_str()
        .or_else(|| elements["data"][0]["image_url"].as_str())
}

/// One file of a message: a webhook's `{type, payload{url, sticker_id}}` (Messenger sends a
/// sticker as `sticker`, and until 30 August 2026 also as an `image` with a `sticker_id`) or a
/// listed one's `{mime_type, image_data, video_data, file_url}`, which names no type. A shared
/// post is a `post` or `ig_post` attachment, or a listed `share`.
fn message_attachment(f: &Value) -> Option<Attachment> {
    let p = &f["payload"];
    let (kind, url, preview) = if p.is_object() {
        let kind = match f["type"].as_str()? {
            "image" if !p["sticker_id"].is_null() => "sticker",
            "image" => "image",
            "sticker" => "sticker",
            "animated_image" => "gif",
            "video" | "reel" | "ig_reel" => "video",
            "audio" => "audio",
            "file" => "file",
            "story_mention" => "story_mention",
            "post" | "ig_post" | "share" | "fallback" | "template" => "link",
            _ => return None,
        };
        let picture = template_picture(p);
        (kind, p["url"].as_str().or(picture), picture)
    } else {
        let (image, video) = (&f["image_data"], &f["video_data"]);
        let animated = image["animated_gif_url"].as_str();
        let kind = if !video.is_null() {
            "video"
        } else if !image.is_null() {
            if image["render_as_sticker"] == true {
                "sticker"
            } else if animated.is_some() {
                "gif"
            } else {
                "image"
            }
        } else {
            match f["mime_type"].as_str() {
                Some(m) if m.starts_with("image/") => "image",
                Some(m) if m.starts_with("video/") => "video",
                Some(m) if m.starts_with("audio/") => "audio",
                _ if !f["file_url"].is_null() => "file",
                _ if !f["generic_template"].is_null() => "link",
                _ => return None,
            }
        };
        let preview = image["preview_url"]
            .as_str()
            .or_else(|| image["animated_gif_preview_url"].as_str())
            .or_else(|| video["preview_url"].as_str());
        // A listed file can come with only its preview: the reader still shows that.
        let url = if kind == "gif" {
            animated.or_else(|| image["url"].as_str())
        } else {
            image["url"].as_str()
        }
        .or_else(|| video["url"].as_str())
        .or_else(|| f["file_url"].as_str())
        .or_else(|| f["url"].as_str())
        .or_else(|| f["generic_template"]["media_url"].as_str())
        .or(preview);
        (kind, url, preview)
    };
    Attachment::new(kind, url, preview)
}

/// A share a listed message carries: a post or a reel someone forwarded, which the message's
/// `attachments` do not hold.
fn share_attachment(s: &Value) -> Option<Attachment> {
    let kind = match s["type"].as_str().unwrap_or_default() {
        "reel" | "ig_reel" => "video",
        _ => "link",
    };
    Attachment::new(kind, s["url"].as_str(), None)
}

/// A message's attachments (Messenger and Instagram), webhook or listed, at most
/// `inbox::MAX_ATTACHMENTS`.
fn message_attachments(msg: &Value) -> Vec<Attachment> {
    message_files(msg)
        .into_iter()
        .filter_map(|f| message_attachment(f).or_else(|| share_attachment(f)))
        .take(inbox::MAX_ATTACHMENTS)
        .collect()
}

/// The body of an item: its own text, else nothing when the reader can name a file it has,
/// else `[attachment]` when files came that nothing can show, else `None` (no text and no file:
/// no message at all).
fn body_of(text: Option<&str>, (files, shown): (usize, usize)) -> Option<String> {
    match text.filter(|t| !t.is_empty()) {
        Some(text) => Some(text.to_owned()),
        None if shown > 0 => Some(String::new()),
        None if files > 0 => Some(inbox::ATTACHMENT_ONLY.to_owned()),
        None => None,
    }
}

/// The body of a message (its `text`), webhook or listed.
fn message_body(msg: &Value, text: Option<&str>) -> Option<String> {
    let shown = message_attachments(msg).len();
    body_of(text, (message_files(msg).len(), shown))
}

/// Whether a Facebook comment names a file at all, whether or not it can be shown.
fn comment_files(v: &Value) -> usize {
    usize::from(v["attachment"].is_object())
        + usize::from(!v["photo"].is_null())
        + usize::from(!v["video"].is_null())
}

/// A comment's body: its words, else nothing when the reader can name its photo or video, else
/// `[attachment]` for one nothing can show. A comment with neither keeps its empty body.
fn comment_body(v: &Value, attachments: &[Attachment]) -> String {
    body_of(v["message"].as_str(), (comment_files(v), attachments.len())).unwrap_or_default()
}

/// A new Facebook comment (`item=comment`, `verb=add`) on a Page post, or a reply to one.
fn facebook_comment(v: &Value, entry_time: Option<i64>) -> Option<Fresh> {
    if v["item"] != "comment" || v["verb"] != "add" {
        return None;
    }
    let (id, post) = (sid(&v["comment_id"])?, sid(&v["post_id"])?);
    let from = &v["from"];
    let parent = sid(&v["parent_id"]).unwrap_or_else(|| post.clone());
    let attachments = comment_attachments(v);
    let text = comment_body(v, &attachments);
    if text.is_empty() {
        // Facebook sent neither words nor a file (a sticker or an emoji may come this way): the
        // field names are logged, never their values, to learn what such a comment carries.
        let keys: Vec<&String> = v
            .as_object()
            .map(|o| o.keys().collect())
            .unwrap_or_default();
        tracing::info!(?keys, "facebook comment with no text and no file");
    }
    Some(Fresh {
        kind: "comment",
        remote_id: id,
        remote_cid: None,
        parent: Some(parent),
        root: (Some(post.clone()), None),
        convo_id: None,
        story: None,
        button_payload: None,
        author: Author {
            did: sid(&from["id"])?,
            display_name: sid(&from["name"]),
            ..Author::default()
        },
        text,
        at: at(v["created_time"].as_i64().or(entry_time), None),
        permalink: Some(format!("https://www.facebook.com/{post}")),
        attachments,
    })
}

/// A new Instagram comment, or a reply to one. Its link is looked up later (`follow_up`).
fn instagram_comment(v: &Value, entry_time: Option<i64>) -> Option<Fresh> {
    let (id, media) = (sid(&v["id"])?, sid(&v["media"]["id"])?);
    let from = &v["from"];
    let parent = sid(&v["parent_id"]).unwrap_or_else(|| media.clone());
    Some(Fresh {
        kind: "comment",
        remote_id: id,
        remote_cid: None,
        parent: Some(parent),
        root: (Some(media), None),
        convo_id: None,
        story: None,
        button_payload: None,
        author: Author {
            did: sid(&from["id"])?,
            handle: sid(&from["username"]),
            ..Author::default()
        },
        text: v["text"].as_str().unwrap_or_default().to_owned(),
        at: at(entry_time, None),
        permalink: None,
        attachments: Vec::new(),
    })
}

/// The payload a clicked button was sent with, cut to what we store; `None` when it had none.
fn payload(click: &Value) -> Option<String> {
    let p = click["payload"].as_str().filter(|p| !p.is_empty())?;
    Some(p.chars().take(MAX_PAYLOAD_CHARS).collect())
}

/// A click on a button under a message (`postback`: how Meta sends buttons that come with a link,
/// and a Page's own menu), as a DM that says the button's title. The button stays, so one person
/// may click it again: the time is part of the id, and a repeated delivery carries the same one.
fn postback(m: &Value, entry_time: Option<i64>) -> Option<Fresh> {
    let click = &m["postback"];
    if !click.is_object() {
        return None;
    }
    let sender = sid(&m["sender"]["id"])?;
    let button_payload = payload(click);
    let text = sid(&click["title"]).or_else(|| button_payload.clone())?;
    let at = at(entry_time, m["timestamp"].as_i64());
    let of = sid(&click["mid"]).unwrap_or_else(|| format!("postback:{sender}"));
    Some(Fresh {
        story: None,
        button_payload,
        kind: "dm",
        remote_id: format!("{of}:{}", at.timestamp_millis()),
        remote_cid: None,
        parent: None,
        root: (None, None),
        convo_id: Some(sender.clone()),
        author: Author {
            did: sender,
            ..Author::default()
        },
        text,
        at,
        permalink: None,
        attachments: Vec::new(),
    })
}

/// A message someone sent the Page or the Instagram account. Echoes (what the account itself
/// sent), deletions, and events that are not messages (reads, deliveries, reactions) give `None`.
fn message(m: &Value, entry_time: Option<i64>) -> Option<Fresh> {
    let msg = &m["message"];
    if !msg.is_object() || msg["is_echo"] == true || msg["is_deleted"] == true {
        return None;
    }
    let (mid, sender) = (sid(&msg["mid"])?, sid(&m["sender"]["id"])?);
    let attachments = message_attachments(msg);
    // A file we cannot show (no https link, an unknown type) still says something came, and so
    // does a message of a kind Meta does not pass on (`is_unsupported`, with nothing else in it).
    let text = message_body(msg, msg["text"].as_str())
        .or_else(|| (msg["is_unsupported"] == true).then(|| inbox::ATTACHMENT_ONLY.to_owned()))?;
    let story = &msg["reply_to"]["story"];
    let story = story
        .is_object()
        .then(|| (sid(&story["id"]), sid(&story["url"])));
    // A click on a quick reply: the payload the button was sent with, cut to what we store.
    let button_payload = payload(&msg["quick_reply"]);
    Some(Fresh {
        story,
        button_payload,
        kind: "dm",
        remote_id: mid,
        remote_cid: None,
        parent: None,
        root: (None, None),
        convo_id: Some(sender.clone()),
        author: Author {
            did: sender,
            ..Author::default()
        },
        text,
        at: at(entry_time, m["timestamp"].as_i64()),
        permalink: None,
        attachments,
    })
}

/// What one webhook `entry` says, as inbox items, oldest first as delivered. Anything the
/// account itself wrote (its id is the entry's) is left out.
pub fn events(object: &str, entry: &Value) -> Vec<Fresh> {
    let time = entry["time"].as_i64();
    let mut out = Vec::new();
    for change in entry["changes"].as_array().into_iter().flatten() {
        let v = &change["value"];
        out.extend(match (object, change["field"].as_str()) {
            ("page", Some("feed")) => facebook_comment(v, time),
            ("instagram", Some("comments")) => instagram_comment(v, time),
            // The dashboard's test event comes this way; live ones come as `messaging`.
            ("instagram", Some("messages")) => message(v, time),
            (_, Some("messaging_postbacks")) => postback(v, time),
            _ => None,
        });
    }
    for m in entry["messaging"].as_array().into_iter().flatten() {
        out.extend(message(m, time));
        out.extend(postback(m, time));
    }
    let me = sid(&entry["id"]).unwrap_or_default();
    out.retain(|f| f.author.did != me);
    out
}

/// One message the account itself sent (an echo), as a DM from the account to `convo_id`, the
/// person it went to. Anything else (a message from a person, a deletion, one without text or a
/// file) gives `None`.
fn echo(m: &Value, entry_time: Option<i64>) -> Option<Fresh> {
    let msg = &m["message"];
    if !msg.is_object() || msg["is_echo"] != true || msg["is_deleted"] == true {
        return None;
    }
    let (mid, me, to) = (
        sid(&msg["mid"])?,
        sid(&m["sender"]["id"])?,
        sid(&m["recipient"]["id"])?,
    );
    let text = message_body(msg, msg["text"].as_str())?;
    Some(Fresh {
        kind: "dm",
        remote_id: mid,
        remote_cid: None,
        parent: None,
        root: (None, None),
        convo_id: Some(to),
        story: None,
        button_payload: None,
        author: Author {
            did: me,
            ..Author::default()
        },
        text,
        at: at(entry_time, m["timestamp"].as_i64()),
        permalink: None,
        attachments: Vec::new(),
    })
}

/// The messages the account itself sent that one webhook `entry` holds: Messenger's
/// `message_echoes` and Instagram's `messages` echoes, in `messaging` or as a change. They are
/// kept as replies written on the network (`inbox::sent_elsewhere`), never as items.
pub fn echoes(entry: &Value) -> Vec<Fresh> {
    let time = entry["time"].as_i64();
    let mut out = Vec::new();
    for change in entry["changes"].as_array().into_iter().flatten() {
        if matches!(
            change["field"].as_str(),
            Some("message_echoes" | "messages")
        ) {
            out.extend(echo(&change["value"], time));
        }
    }
    for m in entry["messaging"].as_array().into_iter().flatten() {
        out.extend(echo(m, time));
    }
    let me = sid(&entry["id"]).unwrap_or_default();
    out.retain(|f| f.author.did == me);
    out
}

/// A reaction someone put on a message already stored. Meta sends `emoji` (the character) and
/// `reaction` (its own word for it, `love`, `like`); a removal (`unreact`) carries neither.
#[derive(Clone, Debug)]
pub struct Reacted {
    /// The message reacted to: its `mid`, the id the message was stored with.
    pub mid: String,
    /// The platform's id of the person who reacted.
    pub author_id: String,
    /// Meta's word for the reaction; `None` on a removal.
    pub reaction: Option<String>,
    /// The character; `None` on a removal, and sometimes on an add.
    pub emoji: Option<String>,
    pub at: DateTime<FixedOffset>,
}

impl Reacted {
    /// A removal names no reaction at all.
    fn removed(&self) -> bool {
        self.reaction.is_none() && self.emoji.is_none()
    }
}

/// One reaction event, from a `messaging` entry (both objects) or a `message_reactions` change
/// of a Page. Anything without a `reaction` object is not one.
fn reaction(container: &Value, entry_time: Option<i64>) -> Option<Reacted> {
    let r = &container["reaction"];
    if !r.is_object() {
        return None;
    }
    let word = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    Some(Reacted {
        mid: sid(&r["mid"]).or_else(|| sid(&r["message_id"]))?,
        author_id: sid(&container["sender"]["id"])?,
        reaction: word(&r["reaction"]),
        emoji: word(&r["emoji"]),
        at: at(entry_time, container["timestamp"].as_i64()),
    })
}

/// The reactions one delivery holds: `message_reactions` changes (the Page field) and `messaging`
/// events that carry a `reaction` object instead of a message (Instagram, and Messenger's live
/// shape). A reaction never makes an item of its own; it is recorded on the message or reply
/// already stored. The account's own reactions are left out, as Meta sends none of them.
pub fn reactions(entry: &Value) -> Vec<Reacted> {
    let time = entry["time"].as_i64();
    let mut out = Vec::new();
    for change in entry["changes"].as_array().into_iter().flatten() {
        if change["field"].as_str() == Some("message_reactions") {
            out.extend(reaction(&change["value"], time));
        }
    }
    for m in entry["messaging"].as_array().into_iter().flatten() {
        out.extend(reaction(m, time));
    }
    let me = sid(&entry["id"]).unwrap_or_default();
    out.retain(|r| r.author_id != me);
    out
}

/// A person read their side of a DM conversation up to a point (`message_reads`). Messenger
/// sends the point as a `watermark` in milliseconds; Instagram names the last message read.
#[derive(Clone, Debug)]
pub struct Read {
    /// The platform's id of the person who read.
    pub author_id: String,
    /// The watermark, when Meta sent one.
    pub at: Option<DateTime<FixedOffset>>,
    /// The last message read, when Meta named it instead.
    pub mid: Option<String>,
    /// When the event itself was made.
    pub sent: Option<DateTime<FixedOffset>>,
}

/// One read event, from a `messaging` entry (both objects) or a `message_reads` change of a Page.
/// Anything without a `read` object is not one.
fn read(container: &Value) -> Option<Read> {
    let r = &container["read"];
    if !r.is_object() {
        return None;
    }
    let watermark = r["watermark"]
        .as_i64()
        .or_else(|| r["watermark"].as_str().and_then(|s| s.parse().ok()))
        .and_then(DateTime::from_timestamp_millis)
        .map(|t| t.fixed_offset());
    let mid = sid(&r["mid"]).or_else(|| sid(&r["message_id"]));
    if watermark.is_none() && mid.is_none() {
        return None;
    }
    Some(Read {
        author_id: sid(&container["sender"]["id"])?,
        at: watermark,
        mid,
        sent: container["timestamp"]
            .as_i64()
            .and_then(DateTime::from_timestamp_millis)
            .map(|t| t.fixed_offset()),
    })
}

/// The read events one delivery holds: `message_reads` changes and `messaging` entries that carry
/// a `read` object. A read never makes an item of its own; it only says when the person last saw
/// a conversation the inbox already holds. The account's own reads are left out, as Meta sends
/// none of them.
pub fn reads(entry: &Value) -> Vec<Read> {
    let mut out = Vec::new();
    for change in entry["changes"].as_array().into_iter().flatten() {
        if change["field"].as_str() == Some("message_reads") {
            out.extend(read(&change["value"]));
        }
    }
    for m in entry["messaging"].as_array().into_iter().flatten() {
        out.extend(read(m));
    }
    let me = sid(&entry["id"]).unwrap_or_default();
    out.retain(|r| r.author_id != me);
    out
}

/// What `ingest` stored, for `follow_up`.
pub type Stored = Vec<(SocialAccount, InboxItem)>;

/// Stores what a signed delivery holds for every connected account it names, in any team whose
/// token still works, and
/// pushes the accounts and new items to `fresh` for `follow_up`. Unknown accounts, items already
/// stored and the account's own comments are left out. On an error `fresh` still holds what was
/// stored before it: a redelivery finds those items already there, so their follow-up (and
/// automations) must run now.
pub async fn ingest(app: &AppState, payload: &Value, fresh: &mut Stored) -> Result<(), DbErr> {
    let object = payload["object"].as_str().unwrap_or_default();
    let provider = match object {
        "page" => "facebook",
        "instagram" => "instagram",
        _ => return Ok(()),
    };
    for entry in payload["entry"].as_array().into_iter().flatten() {
        let Some(id) = sid(&entry["id"]) else {
            continue;
        };
        let found = events(object, entry);
        let reacted = reactions(entry);
        let read = reads(entry);
        let sent = echoes(entry);
        if found.is_empty() && reacted.is_empty() && read.is_empty() && sent.is_empty() {
            continue;
        }
        let accounts = SocialAccount::query()
            .filter(SocialAccount::provider.eq(provider))
            .filter(SocialAccount::external_id.eq(id))
            .get()
            .await
            .map_err(crate::models::db_err)?;
        for account in accounts {
            // Meta refused this team's token (`flag_reconnect`): its person may have lost the
            // Page, whose messages keep coming because another team connected it. They are not
            // for this one. Connected again, it reads what it missed of the last 7 days
            // (`backfill`).
            if account.meta["reconnect"].as_bool() == Some(true) {
                continue;
            }
            for event in &found {
                if is_ours(app, &account, event).await? {
                    // A reply the Page wrote on Facebook or Instagram: it answers its parent.
                    inbox::answered_elsewhere(&app.db, account.id, event).await?;
                    continue;
                }
                if let Some(item) =
                    inbox::store(&app.db, &account, event.clone(), app.billing.on()).await?
                {
                    fresh.push((account.clone(), item));
                }
            }
            // What the account wrote in a conversation itself answers what it is under, so it
            // comes after the messages of the same delivery.
            for e in &sent {
                inbox::sent_elsewhere(&app.db, account.id, e).await?;
            }
            // After the items of the same delivery, so a reaction to a message it also carries
            // finds that message, and so does a read that names it.
            for r in &reacted {
                record_reaction(app, &account, r).await?;
            }
            for r in &read {
                record_read(app, &account, r).await?;
            }
        }
    }
    Ok(())
}

/// Records `r` on what it names for `account`, a message of theirs or a reply of ours, one row per
/// person and message: a new emoji replaces that person's last one, and a removal deletes it. A
/// message the inbox does not hold is left alone (no item is made for a reaction), and an event
/// older than what is stored changes nothing. The person's name and handle come from their contact,
/// else from the newest item they sent this account, so a reader can say who reacted.
pub(crate) async fn record_reaction(
    app: &AppState,
    account: &SocialAccount,
    r: &Reacted,
) -> Result<(), DbErr> {
    // The network's id names either: a message holds it, or a reply, never both.
    for (column, target, held) in [
        ("inbox_item_id", "i", "inbox_items i"),
        (
            "inbox_reply_id",
            "y",
            "inbox_replies y JOIN inbox_items i ON i.id = y.inbox_item_id",
        ),
    ] {
        if r.removed() {
            let stmt = sql(
                &format!(
                    "DELETE FROM inbox_reactions got WHERE got.{column} IN \
                     (SELECT {target}.id FROM {held} \
                      WHERE i.social_account_id = $1 AND {target}.remote_id = $3) \
                     AND got.author_id = $2 AND got.reacted_at <= $4"
                ),
                vec![
                    account.id.into(),
                    r.author_id.clone().into(),
                    r.mid.clone().into(),
                    r.at.into(),
                ],
            );
            app.db.execute_raw(stmt).await?;
            continue;
        }
        let stmt = sql(
            &format!(
                "INSERT INTO inbox_reactions AS got (id, team_id, {column}, platform, author_id, \
                 author_name, author_handle, reaction, emoji, reacted_at) \
                 SELECT $1, i.team_id, {target}.id, i.platform, $2, \
                 COALESCE(c.display_name, p.author_name), COALESCE(c.handle, p.author_handle), \
                 $3, $4, $5 FROM {held} \
                 LEFT JOIN contacts c ON c.team_id = i.team_id AND c.platform = i.platform \
                   AND c.external_id = $2 \
                 LEFT JOIN LATERAL (SELECT a.author_name, a.author_handle FROM inbox_items a \
                   WHERE a.social_account_id = i.social_account_id AND a.author_id = $2 \
                   ORDER BY a.received_at DESC LIMIT 1) p ON true \
                 WHERE i.social_account_id = $6 AND {target}.remote_id = $7 LIMIT 1 \
                 ON CONFLICT ({column}, author_id) DO UPDATE SET reaction = EXCLUDED.reaction, \
                 emoji = EXCLUDED.emoji, reacted_at = EXCLUDED.reacted_at, \
                 author_name = COALESCE(EXCLUDED.author_name, got.author_name), \
                 author_handle = COALESCE(EXCLUDED.author_handle, got.author_handle) \
                 WHERE got.reacted_at <= EXCLUDED.reacted_at"
            ),
            vec![
                Uuid::now_v7().into(),
                r.author_id.clone().into(),
                r.reaction.clone().unwrap_or_default().into(),
                r.emoji.clone().unwrap_or_default().into(),
                r.at.into(),
                account.id.into(),
                r.mid.clone().into(),
            ],
        );
        app.db.execute_raw(stmt).await?;
    }
    Ok(())
}

/// Records that the person read their DM conversation with `account` up to `r`'s point, on every
/// DM item of that conversation, so the item read can say whether our last reply was seen. It
/// only moves forward (a late delivery changes nothing), and a conversation the inbox does not
/// hold is left alone: a read never makes an item.
async fn record_read(app: &AppState, account: &SocialAccount, r: &Read) -> Result<(), DbErr> {
    let at = match (r.at, r.mid.as_deref()) {
        (Some(at), _) => at,
        (None, Some(mid)) => {
            // Instagram names the last message read instead of a time: one of theirs, or (most
            // often) the reply of ours they just opened. One the inbox does not hold still says
            // they read the conversation, when the event was made.
            let stmt = sql(
                "SELECT received_at AS at FROM inbox_items WHERE social_account_id = $1 \
                 AND kind = 'dm' AND author_id = $2 AND remote_id = $3 \
                 UNION ALL SELECT r.created_at FROM inbox_replies r \
                 JOIN inbox_items i ON i.id = r.inbox_item_id WHERE i.social_account_id = $1 \
                 AND i.kind = 'dm' AND i.author_id = $2 AND r.remote_id = $3 LIMIT 1",
                vec![account.id.into(), r.author_id.clone().into(), mid.into()],
            );
            let named = match app.db.query_one_raw(stmt).await? {
                Some(row) => Some(row.try_get::<DateTime<FixedOffset>>("", "at")?),
                None => r.sent,
            };
            match named {
                Some(at) => at,
                None => return Ok(()),
            }
        }
        (None, None) => return Ok(()),
    };
    let stmt = sql(
        "UPDATE inbox_items SET read_by_them_at = $3 WHERE social_account_id = $1 \
         AND kind = 'dm' AND author_id = $2 \
         AND (read_by_them_at IS NULL OR read_by_them_at < $3)",
        vec![account.id.into(), r.author_id.clone().into(), at.into()],
    );
    app.db.execute_raw(stmt).await?;
    Ok(())
}

/// Whether a comment is one the account itself wrote. Instagram may name the commenter by an
/// id other than the entry's, so the username is compared with the account's handle too, and
/// the ids of replies we sent are remembered.
async fn is_ours(app: &AppState, account: &SocialAccount, event: &Fresh) -> Result<bool, DbErr> {
    if event.kind != "comment" {
        return Ok(false);
    }
    let named = account
        .handle
        .as_deref()
        .zip(event.author.handle.as_deref());
    if named.is_some_and(|(mine, theirs)| mine.eq_ignore_ascii_case(theirs)) {
        return Ok(true);
    }
    let stmt = sql(
        "SELECT EXISTS (SELECT 1 FROM inbox_replies r JOIN inbox_items i ON i.id = r.inbox_item_id \
         WHERE i.social_account_id = $1 AND r.remote_id = $2) AS ok",
        vec![account.id.into(), event.remote_id.clone().into()],
    );
    match app.db.query_one_raw(stmt).await? {
        Some(r) => r.try_get("", "ok"),
        None => Ok(false),
    }
}

fn sql(sql: &str, values: Vec<crate::database::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// After the webhook answered: fills in each new item, then runs automations on it.
/// Failures are logged; nothing here sends twice.
pub async fn follow_up(app: &AppState, fresh: Vec<(SocialAccount, InboxItem)>) {
    for (account, item) in fresh {
        if let Err(e) = enrich_and_run(app, &account, item).await {
            tracing::error!(error = %e, account = %account.id, "meta inbox follow-up failed");
        }
    }
}

/// Links of Instagram posts and attachments of Facebook posts, for the comments under them.
static LINKS: LazyLock<LookedUp<String>> = LazyLock::new(LookedUp::default);
static ATTACHED: LazyLock<LookedUp<Vec<String>>> = LazyLock::new(LookedUp::default);
/// How long those are kept: neither changes while the post is up.
const POST_HOLDS: std::time::Duration = std::time::Duration::from_secs(600);
/// A post that shows no attachment may be a Reel Meta still works on: asked again soon.
const NOTHING_HOLDS: std::time::Duration = std::time::Duration::from_secs(60);

/// The longest a comment waits for the link of its post, which only decorates.
const LINK_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);
/// The longest a comment waits to learn which of our posts it is under, which some rules need.
const ATTACHED_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);

/// The longest a new DM waits for its sender's name.
const NAME_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

pub(crate) async fn enrich_and_run(
    app: &AppState,
    account: &SocialAccount,
    mut item: InboxItem,
) -> Result<(), DbErr> {
    let instagram = account.provider == "instagram";
    let token = inbox::secret(app, account);
    if let Some(token) = &token {
        if item.kind == "dm" {
            let meta = &app.connectors.meta;
            let asked = meta.profile(instagram, token, &item.author_id);
            // The name only decorates, so the reply does not wait long for it: `{name}` is then
            // "there", and the person's next message asks again.
            if let Ok(Some(p)) = tokio::time::timeout(NAME_LIMIT, asked).await {
                // The contact learns the name with the item.
                let stmt = sql(
                    "WITH c AS (UPDATE contacts SET display_name = COALESCE($2, display_name), \
                     handle = COALESCE($3, handle), avatar_url = COALESCE($4, avatar_url) \
                     WHERE id = (SELECT contact_id FROM inbox_items WHERE id = $1)) \
                     UPDATE inbox_items SET author_name = COALESCE($2, author_name), \
                     author_handle = COALESCE($3, author_handle), \
                     author_avatar = COALESCE($4, author_avatar) WHERE id = $1 RETURNING *",
                    vec![
                        item.id.into(),
                        p.name.into(),
                        p.handle.into(),
                        p.avatar.into(),
                    ],
                );
                // The name is what a welcome DM's `{name}` stands for.
                if let Some(row) = app.db.query_one_raw(stmt).await? {
                    item = InboxItem::from_result(&row)?;
                }
            }
        } else if let (true, None, Some(media)) = (instagram, &item.permalink, &item.root_remote_id)
        {
            let ask = async {
                let asked = app.connectors.meta.permalink(token, media);
                let link = tokio::time::timeout(LINK_LIMIT, asked).await.ok()??;
                Some((link, POST_HOLDS))
            };
            if let Some(link) = LINKS.get(account.id, media, ask).await {
                let stmt = sql(
                    "UPDATE inbox_items SET permalink = $2 WHERE id = $1",
                    vec![item.id.into(), link.into()],
                );
                app.db.execute_raw(stmt).await?;
            }
        } else if let (false, "comment", None, Some(post)) = (
            instagram,
            item.kind.as_str(),
            item.post_id,
            &item.root_remote_id,
        ) {
            // A Reel's target keeps the video id, not the post id the comment names; only an
            // account with such a target (no `_`) pays for the lookup.
            if has_video_target(app, account.id).await? {
                let ask = async {
                    let asked = app.connectors.meta.attached(token, post);
                    let ids = tokio::time::timeout(ATTACHED_LIMIT, asked).await.ok()??;
                    let holds = match ids.is_empty() {
                        true => NOTHING_HOLDS,
                        false => POST_HOLDS,
                    };
                    Some((ids, holds))
                };
                // Which of our posts that is, is read each time: one published since counts.
                let ids = ATTACHED.get(account.id, post, ask).await;
                if let Some(ids) = ids.filter(|ids| !ids.is_empty()) {
                    let stmt = sql(
                        "UPDATE inbox_items i SET post_id = t.post_id FROM (SELECT post_id \
                         FROM post_targets WHERE social_account_id = $2 \
                         AND remote_id IN (SELECT jsonb_array_elements_text($3)) LIMIT 1) t \
                         WHERE i.id = $1 RETURNING i.post_id",
                        vec![item.id.into(), account.id.into(), Value::from(ids).into()],
                    );
                    if let Some(r) = app.db.query_one_raw(stmt).await? {
                        item.post_id = r.try_get("", "post_id")?;
                    }
                }
            }
        }
    }
    automations::run(app, account, &item).await?;
    // The commenter's photo, on its own: the next comment does not wait for it.
    if let (false, "comment", Some(token)) = (instagram, item.kind.as_str(), token) {
        pictures::avatar_later(app, account, token, item.author_id);
    }
    Ok(())
}

/// Whether the account has a target kept by a bare id (a Facebook Reel's video id).
async fn has_video_target(app: &AppState, account: Uuid) -> Result<bool, DbErr> {
    let stmt = sql(
        "SELECT EXISTS (SELECT 1 FROM post_targets WHERE social_account_id = $1 \
         AND strpos(remote_id, '_') = 0) AS ok",
        vec![account.into()],
    );
    match app.db.query_one_raw(stmt).await? {
        Some(r) => r.try_get("", "ok"),
        None => Ok(false),
    }
}

/// When the person last wrote to the account: the start of the messaging window.
async fn last_message(
    app: &AppState,
    account: Uuid,
    person: &str,
) -> Result<Option<DateTime<FixedOffset>>, DbErr> {
    let stmt = sql(
        "SELECT max(received_at) AS at FROM inbox_items WHERE social_account_id = $1 \
         AND kind = 'dm' AND author_id = $2",
        vec![account.into(), person.into()],
    );
    match app.db.query_one_raw(stmt).await? {
        Some(r) => r.try_get("", "at"),
        None => Ok(None),
    }
}

/// Why a DM reply to `item` would be refused right now, as `send` finds it: `outside_window`
/// once the person's last message is more than `MESSAGE_HOURS` old, or no message of theirs is
/// stored at all.
pub async fn dm_refusal(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
) -> Result<Option<&'static str>, DbErr> {
    let Some(last) = last_message(app, account.id, &item.author_id).await? else {
        return Ok(Some("outside_window"));
    };
    let open = last + Duration::hours(MESSAGE_HOURS) > Utc::now();
    Ok((!open).then_some("outside_window"))
}

/// How long a conversation stays open for a reply, from the person's last message `last`: Meta
/// takes a message for 24 hours, and a person's reply for 7 days with the HUMAN_AGENT tag when
/// the app holds that feature (`human_agent`, else `None`).
pub struct Window {
    pub closes_at: DateTime<FixedOffset>,
    pub human_agent_until: Option<DateTime<FixedOffset>>,
}

pub fn window(last: DateTime<FixedOffset>, human_agent: bool) -> Window {
    Window {
        closes_at: last + Duration::hours(MESSAGE_HOURS),
        human_agent_until: human_agent.then(|| last + Duration::days(HUMAN_AGENT_DAYS)),
    }
}

/// What a person may do to a comment from the inbox, as the action names: hide or show,
/// delete, and like or unlike (on Instagram through Meta's Like API, which needs
/// `instagram_manage_engagement`). Nothing for a comment
/// already deleted or an item that is not a comment of ours.
pub fn moderations(item: &InboxItem) -> Vec<&'static str> {
    let flag = |k: &str| item.moderation[k].as_bool() == Some(true);
    let meta = matches!(item.platform.as_str(), "facebook" | "instagram");
    if !meta || item.kind != "comment" || flag("deleted") {
        return Vec::new();
    }
    let mut can = vec![if flag("hidden") { "unhide" } else { "hide" }, "delete"];
    can.push(if flag("liked") { "unlike" } else { "like" });
    can
}

/// The link to one Instagram comment itself: the post's link (kept as `permalink`) with `/c/<id>/`.
/// Only a comment made directly on the post gets one; a reply to a comment keeps the post's link.
pub fn instagram_comment_link(item: &InboxItem) -> Option<String> {
    comment_link(
        &item.platform,
        &item.kind,
        item.permalink.as_deref()?,
        &item.remote_id,
        (
            item.parent_remote_id.as_deref(),
            item.root_remote_id.as_deref(),
        ),
    )
}

fn comment_link(
    platform: &str,
    kind: &str,
    permalink: &str,
    comment: &str,
    (parent, root): (Option<&str>, Option<&str>),
) -> Option<String> {
    let post = permalink.split(['?', '#']).next()?.trim_end_matches('/');
    let on_a_post = ["/p/", "/reel/", "/tv/"]
        .iter()
        .any(|k| post.starts_with("https://www.instagram.com/") && post.contains(k));
    let top_level = parent.is_some() && parent == root;
    (platform == "instagram"
        && kind == "comment"
        && on_a_post
        && top_level
        && !comment.is_empty()
        && comment.bytes().all(|b| b.is_ascii_digit()))
    .then(|| format!("{post}/c/{comment}/"))
}

/// Whether a reaction can be put on this item: a person's DM on Facebook or Instagram, or a DM
/// or comment on Telegram (where Telegram may still refuse: the bot must be allowed to react
/// in the chat, and only some emoji exist).
pub fn reactable(item: &InboxItem) -> bool {
    match item.platform.as_str() {
        "facebook" | "instagram" => item.kind == "dm",
        "telegram" => matches!(item.kind.as_str(), "dm" | "comment"),
        _ => false,
    }
}

/// How Facebook's own first message of a chat it made from a comment begins ("Facebook created
/// this chat because Ada commented on your post. Ada won't see this until you start a
/// conversation. You have 7 days before this chat disappears. See comment(...)").
const COMMENT_CHAT_NOTICE: &str = "Facebook created this chat because";

/// Which of `items` are in a chat Facebook made from a comment and are not a message the person
/// sent the Page: Facebook's own notice, and the copy of the comment it shows as a message (the
/// same words, by the same person, as a comment of this account within a day). Meta has no
/// message of the person to react to there ("This person isn't available right now", code 551)
/// until they write the Page themselves, and what they write then is not in this set. One query
/// for any number of items; only Facebook DMs are looked at (Instagram makes no such chat). The
/// notice is looked for once per person (`chat`), not once per item: that search reads the
/// person's whole chat when there is no notice, which is most chats.
pub async fn comment_chat(
    db: &impl ConnectionTrait,
    items: &[InboxItem],
) -> Result<HashSet<Uuid>, DbErr> {
    let ids: Vec<Uuid> = items
        .iter()
        .filter(|i| i.platform == "facebook" && i.kind == "dm")
        .map(|i| i.id)
        .collect();
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let like = format!("{COMMENT_CHAT_NOTICE}%");
    let rows = db
        .query_all_raw(sql(
            "WITH d AS MATERIALIZED (SELECT id, social_account_id, author_id, text, received_at \
               FROM inbox_items WHERE id = ANY($1)), \
             chat AS MATERIALIZED (SELECT p.social_account_id, p.author_id \
               FROM (SELECT DISTINCT social_account_id, author_id FROM d) p \
               CROSS JOIN LATERAL (SELECT 1 FROM inbox_items n \
                 WHERE n.social_account_id = p.social_account_id AND n.kind = 'dm' \
                 AND n.author_id = p.author_id AND n.text ILIKE $2 LIMIT 1) n) \
             SELECT d.id FROM d WHERE d.text ILIKE $2 OR ( \
               (d.social_account_id, d.author_id) IN (SELECT social_account_id, author_id FROM chat) \
               AND EXISTS (SELECT 1 FROM inbox_items c WHERE c.social_account_id = d.social_account_id \
                 AND c.kind = 'comment' AND c.author_id = d.author_id AND c.text = d.text \
                 AND abs(extract(epoch FROM (c.received_at - d.received_at))) < 86400))",
            vec![ids.into(), like.into()],
        ))
        .await?;
    rows.iter().map(|r| r.try_get::<Uuid>("", "id")).collect()
}

/// The emoji the account reacted to this message with, as kept on the item.
pub fn my_reaction(item: &InboxItem) -> Option<String> {
    item.moderation["reacted"].as_str().map(str::to_owned)
}

/// Whether `emoji` can be sent as a reaction: one to twelve characters, none of them a letter,
/// digit, space or control character (Meta takes any emoji; this keeps text out).
pub fn valid_emoji(emoji: &str) -> bool {
    let n = emoji.chars().count();
    (1..=12).contains(&n)
        && emoji
            .chars()
            .all(|c| !c.is_alphanumeric() && !c.is_whitespace() && !c.is_control())
}

/// Reacts to a person's DM as the account (`emoji`), or takes the reaction back (`None`), and
/// keeps it on the item. The inner `Err` says why nothing was done.
pub async fn react(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    emoji: Option<&str>,
) -> Result<Result<(), InboxError>, DbErr> {
    if !reactable(item) {
        return Ok(Err(InboxError::Invalid("not_supported")));
    }
    if comment_chat(&app.db, std::slice::from_ref(item))
        .await?
        .contains(&item.id)
    {
        return Ok(Err(InboxError::Invalid("comment_chat")));
    }
    let Some(token) = inbox::secret(app, account) else {
        return Ok(Err(InboxError::MetaReconnect));
    };
    // Instagram messages go out through the linked Page, and so does its reaction.
    let page = if account.provider == "instagram" {
        account.meta["page_id"].as_str().unwrap_or_default()
    } else {
        account.external_id.as_str()
    };
    let done = app
        .connectors
        .meta
        .react(page, &token, (&item.author_id, &item.remote_id), emoji)
        .await;
    if let Err(e) = &done {
        flag_reconnect_if_dead(app, account, e).await;
        // Meta's "not available" is worded for a message; for a reaction it means this message
        // cannot be reacted to (the person has not written the Page, or it is not theirs).
        return Ok(match done {
            Err(InboxError::Invalid("dm_unavailable")) => {
                Err(InboxError::Invalid("reaction_unavailable"))
            }
            other => other,
        });
    }
    let stmt = match emoji {
        Some(e) => sql(
            "UPDATE inbox_items SET moderation = moderation || $2::jsonb WHERE id = $1",
            vec![item.id.into(), serde_json::json!({ "reacted": e }).into()],
        ),
        None => sql(
            "UPDATE inbox_items SET moderation = moderation - 'reacted' WHERE id = $1",
            vec![item.id.into()],
        ),
    };
    app.db.execute_raw(stmt).await?;
    Ok(Ok(()))
}

/// Moderates a comment on Meta and keeps what was done on the item (a deleted comment is also
/// `done`). The inner `Err` says why nothing was done.
pub async fn moderate(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    action: Moderate,
) -> Result<Result<(), InboxError>, DbErr> {
    let wanted = match action {
        Moderate::Hide | Moderate::Unhide => ("hidden", action == Moderate::Hide),
        Moderate::Delete => ("deleted", true),
        Moderate::Like | Moderate::Unlike => ("liked", action == Moderate::Like),
    };
    // Either way round: hiding what is hidden is allowed and does nothing new.
    let can = moderations(item);
    if !can.contains(&action.as_str()) && !can.contains(&action.flipped().as_str()) {
        return Ok(Err(InboxError::Invalid("not_supported")));
    }
    let Some(token) = inbox::secret(app, account) else {
        return Ok(Err(InboxError::MetaReconnect));
    };
    let instagram = (account.provider == "instagram").then_some(account.external_id.as_str());
    let done = app
        .connectors
        .meta
        .moderate(instagram, &token, &item.remote_id, action)
        .await;
    if let Err(e) = &done {
        flag_reconnect_if_dead(app, account, e).await;
        return Ok(done);
    }
    let state = if action == Moderate::Delete {
        ", state = 'done'"
    } else {
        ""
    };
    let stmt = sql(
        &format!(
            "UPDATE inbox_items SET moderation = moderation || $2::jsonb{state} WHERE id = $1"
        ),
        vec![
            item.id.into(),
            serde_json::json!({ wanted.0: wanted.1 }).into(),
        ],
    );
    app.db.execute_raw(stmt).await?;
    Ok(Ok(()))
}

/// Whether a Facebook or Instagram comment is still on the network, asked of Meta with the
/// account's token: `Some(false)` only when Meta says the comment does not exist, `None` when it
/// cannot be told (not a comment of Meta's, a dead token, Meta out of reach).
pub async fn still_there(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
) -> Option<bool> {
    let meta = matches!(item.platform.as_str(), "facebook" | "instagram");
    if !meta || item.kind != "comment" {
        return None;
    }
    if item.moderation["deleted"].as_bool() == Some(true) {
        return Some(false);
    }
    let token = inbox::secret(app, account)?;
    match app
        .connectors
        .meta
        .history(&token, &item.remote_id, &[("fields", "id")])
        .await
    {
        Ok(_) => Some(true),
        Err(InboxError::Invalid("not_found")) => Some(false),
        Err(e) => {
            flag_reconnect_if_dead(app, account, &e).await;
            None
        }
    }
}

/// A comment Meta no longer has: kept as deleted and `done`, as when a person deletes it here,
/// so it leaves the open list and takes no reply.
pub async fn settle_gone(app: &AppState, item: &InboxItem) -> Result<(), DbErr> {
    let stmt = sql(
        "UPDATE inbox_items SET moderation = moderation || '{\"deleted\": true}'::jsonb, \
         state = 'done', ai_draft = NULL WHERE id = $1",
        vec![item.id.into()],
    );
    app.db.execute_raw(stmt).await.map(|_| ())
}

/// A token Meta refused: the account needs connecting again, which Home and Accounts then say.
pub async fn flag_reconnect_if_dead(app: &AppState, account: &SocialAccount, e: &InboxError) {
    if matches!(e, InboxError::MetaReconnect) {
        crate::jobs::expiry::flag_reconnect(&app.db, account.id).await;
    }
}

/// Whether a private reply to the comment already went out (Meta takes one per comment).
async fn private_reply_sent(app: &AppState, item: Uuid) -> Result<bool, DbErr> {
    let stmt = sql(
        "SELECT EXISTS (SELECT 1 FROM inbox_replies WHERE inbox_item_id = $1 AND kind = 'dm') \
         AS ok",
        vec![item.into()],
    );
    match app.db.query_one_raw(stmt).await? {
        Some(r) => r.try_get("", "ok"),
        None => Ok(false),
    }
}

/// What a read found: the items, and the ids of those someone from the account already answered
/// outside the inbox (a human replying in Messenger or on the post), which no automation may
/// answer again.
#[derive(Default)]
struct Found {
    items: Vec<Fresh>,
    answered: HashSet<String>,
    /// The Page's own Facebook comments, which `items` leaves out (Instagram's own stay in `items`
    /// until `backfill` sorts them out).
    own: Vec<Fresh>,
    /// The names a Page's own Facebook reply tags at its start (`message_tags`), by its id.
    tags: HashMap<String, Vec<String>>,
    /// What the account itself wrote in the conversations read, as DMs to the other person.
    sent: Vec<Fresh>,
}

/// A time as Graph writes it (`2026-11-25T10:00:00+0000`).
fn graph_time(v: &Value) -> Option<DateTime<FixedOffset>> {
    let s = v.as_str()?;
    DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%z")
        .or_else(|_| DateTime::parse_from_rfc3339(s))
        .ok()
}

/// A comment as Graph lists it under a Page post (`{post}/comments`), as the webhook's would
/// have been. `None` for the Page's own comments and ones that name no author.
fn listed_facebook_comment(v: &Value, post: &str, page: &str) -> Option<Fresh> {
    let (id, from) = (sid(&v["id"])?, &v["from"]);
    let author = sid(&from["id"]).filter(|a| a != page)?;
    let attachments = comment_attachments(v);
    Some(Fresh {
        kind: "comment",
        remote_id: id,
        remote_cid: None,
        parent: Some(sid(&v["parent"]["id"]).unwrap_or_else(|| post.to_owned())),
        root: (Some(post.to_owned()), None),
        convo_id: None,
        story: None,
        button_payload: None,
        author: Author {
            did: author,
            display_name: sid(&from["name"]),
            ..Author::default()
        },
        text: comment_body(v, &attachments),
        at: graph_time(&v["created_time"])?,
        permalink: Some(format!("https://www.facebook.com/{post}")),
        attachments,
    })
}

/// An Instagram comment as Graph lists it under a media (`{media}/comments`, or inside a
/// comment's `replies`); `parent` is the media for a top-level comment, else that comment.
fn listed_instagram_comment(v: &Value, media: &str, parent: &str) -> Option<Fresh> {
    let (id, from) = (sid(&v["id"])?, &v["from"]);
    // No id, no item: a username is not the id the webhook and DMs use, and a made-up identity
    // would split one person into two contacts (verify live that Graph returns `from`).
    let author = sid(&from["id"])?;
    Some(Fresh {
        kind: "comment",
        remote_id: id,
        remote_cid: None,
        parent: Some(parent.to_owned()),
        root: (Some(media.to_owned()), None),
        convo_id: None,
        story: None,
        button_payload: None,
        author: Author {
            did: author,
            handle: sid(&from["username"]).or_else(|| sid(&v["username"])),
            ..Author::default()
        },
        text: v["text"].as_str().unwrap_or_default().to_owned(),
        at: graph_time(&v["timestamp"])?,
        permalink: None,
        attachments: Vec::new(),
    })
}

/// The messages of one listed conversation that people sent `me`, newer than `floor`. A
/// message that carries only a photo, sticker or video is kept: its files are read from the
/// listing and its body is the placeholder.
fn listed_messages(conversation: &Value, me: &str, floor: DateTime<FixedOffset>) -> Vec<Fresh> {
    let messages = conversation["messages"]["data"].as_array();
    messages
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let (id, from) = (sid(&m["id"])?, &m["from"]);
            let sender = sid(&from["id"]).filter(|s| s != me)?;
            let text = message_body(m, m["message"].as_str())?;
            let at = graph_time(&m["created_time"]).filter(|t| *t >= floor)?;
            Some(Fresh {
                kind: "dm",
                remote_id: id,
                remote_cid: None,
                parent: None,
                root: (None, None),
                convo_id: Some(sender.clone()),
                story: None,
                button_payload: None,
                author: Author {
                    did: sender,
                    display_name: sid(&from["name"]),
                    handle: sid(&from["username"]),
                    ..Author::default()
                },
                text,
                at,
                permalink: None,
                attachments: message_attachments(m),
            })
        })
        .collect()
}

/// What the account itself wrote in a listed conversation since `floor`, as DMs to the other
/// person (`echo`'s shape). A conversation that does not name the other person gives none.
fn listed_sent(conversation: &Value, me: &str, floor: DateTime<FixedOffset>) -> Vec<Fresh> {
    let to = conversation["participants"]["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| sid(&p["id"]))
        .find(|id| id != me);
    let Some(to) = to else {
        return Vec::new();
    };
    conversation["messages"]["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = sid(&m["id"])?;
            (sid(&m["from"]["id"]).as_deref() == Some(me)).then_some(())?;
            let text = message_body(m, m["message"].as_str())?;
            let at = graph_time(&m["created_time"]).filter(|t| *t >= floor)?;
            Some(Fresh {
                kind: "dm",
                remote_id: id,
                remote_cid: None,
                parent: None,
                root: (None, None),
                convo_id: Some(to.clone()),
                story: None,
                button_payload: None,
                author: Author {
                    did: me.to_owned(),
                    ..Author::default()
                },
                text,
                at,
                permalink: None,
                attachments: Vec::new(),
            })
        })
        .collect()
}

/// When the account last wrote in a listed conversation.
fn last_from(conversation: &Value, me: &str) -> Option<DateTime<FixedOffset>> {
    let messages = conversation["messages"]["data"].as_array()?;
    let mine = messages
        .iter()
        .filter(|m| sid(&m["from"]["id"]).as_deref() == Some(me));
    mine.filter_map(|m| graph_time(&m["created_time"])).max()
}

/// Follows a Graph list through at most `pages` pages, giving `each` every entry until it says
/// stop (`false`), the time is up or the list ends.
async fn read_pages(
    app: &AppState,
    token: &str,
    (path, query): (&str, &[(&str, &str)]),
    (pages, deadline): (usize, Instant),
    mut each: impl FnMut(&Value) -> bool,
) -> Result<(), InboxError> {
    let mut after = String::new();
    for _ in 0..pages {
        if Instant::now() >= deadline {
            tracing::warn!(path, "meta backfill out of time");
            break;
        }
        let mut q = query.to_vec();
        if !after.is_empty() {
            q.push(("after", &after));
        }
        let body = app.connectors.meta.history(token, path, &q).await?;
        for entry in body["data"].as_array().into_iter().flatten() {
            if !each(entry) {
                return Ok(());
            }
        }
        match (
            body["paging"]["next"].is_string(),
            sid(&body["paging"]["cursors"]["after"]),
        ) {
            (true, Some(next)) => after = next,
            _ => break,
        }
    }
    Ok(())
}

/// The comments of the last days on a Facebook Page's posts (`pages_read_engagement` for the
/// list of posts, `pages_read_user_content` for their comments). `filter=stream` lists replies
/// with the top-level comments, each with its `parent`, so a reply to our reply is read too.
async fn facebook_comments(
    app: &AppState,
    (token, page, open): (&str, &str, Vec<String>),
    (floor, deadline): (DateTime<FixedOffset>, Instant),
    out: &mut Found,
) -> Result<(), InboxError> {
    let mut posts = Vec::new();
    let feed = format!("{page}/feed");
    let query = [("fields", "id,created_time"), ("limit", PAGE_SIZE)];
    read_pages(app, token, (&feed, &query), (POST_PAGES, deadline), |p| {
        // Newest first: the first post older than the window ends the list.
        if graph_time(&p["created_time"]).is_some_and(|t| t < floor) {
            return false;
        }
        posts.extend(sid(&p["id"]));
        true
    })
    .await?;
    for post in open {
        if !posts.contains(&post) {
            posts.push(post);
        }
    }
    let fields = "id,message,from,created_time,parent{id},attachment{type,url,media},message_tags";
    for post in posts {
        let path = format!("{post}/comments");
        let query = [
            ("filter", "stream"),
            ("order", "reverse_chronological"),
            ("fields", fields),
            ("limit", "100"),
        ];
        let read = read_pages(
            app,
            token,
            (&path, &query),
            (COMMENT_PAGES, deadline),
            |c| {
                if sid(&c["from"]["id"]).as_deref() == Some(page) {
                    out.answered.extend(sid(&c["parent"]["id"]));
                    // Read as anyone's ("" is no Page), so it is kept: answered on Facebook.
                    out.own.extend(listed_facebook_comment(c, &post, ""));
                    let tagged = leading_tags(c);
                    if let (Some(id), false) = (sid(&c["id"]), tagged.is_empty()) {
                        out.tags.insert(id, tagged);
                    }
                }
                let found = listed_facebook_comment(c, &post, page).filter(|f| f.at >= floor);
                out.items.extend(found);
                true
            },
        )
        .await;
        // One post gone or refused leaves the others to read; a dead token ends the read.
        match read {
            Err(InboxError::MetaReconnect) => return Err(InboxError::MetaReconnect),
            Err(e) => {
                tracing::warn!(code = e.code(), post = %post, "facebook comments read failed")
            }
            Ok(()) => {}
        }
    }
    Ok(())
}

/// The names a listed Facebook comment tags at its very start (`message_tags` at offset 0, as
/// Facebook writes a reply to a reply).
fn leading_tags(c: &Value) -> Vec<String> {
    let tags = c["message_tags"].as_array().into_iter().flatten();
    tags.filter(|t| t["offset"].as_i64() == Some(0))
        .filter_map(|t| sid(&t["name"]))
        .collect()
}

/// Whether the account itself wrote a listed Instagram reply: its id, or its handle when a
/// listing gives only that.
fn instagram_own(v: &Value, account: &str, handle: Option<&str>) -> bool {
    sid(&v["from"]["id"]).as_deref() == Some(account)
        || handle.is_some_and(|h| {
            let by = sid(&v["username"]).or_else(|| sid(&v["from"]["username"]));
            by.is_some_and(|u| u.eq_ignore_ascii_case(h))
        })
}

/// The replies of one listed comment past the page Graph sent inline (`{comment}/replies`).
/// Graph paginates a comment's replies on its own, so a comment with many replies has ones the
/// inline `replies` page does not hold, and a reply to one of our replies can be one of them.
async fn instagram_replies(
    app: &AppState,
    (token, media, comment, account, handle): (&str, &str, &str, &str, Option<&str>),
    (after, deadline): (&str, Instant),
    out: &mut Found,
) -> Result<(), InboxError> {
    let reply = "id,text,timestamp,username,from{id,username}";
    let path = format!("{comment}/replies");
    let query = [("fields", reply), ("limit", COMMENT_REPLIES)];
    let mut cursor = after.to_owned();
    for _ in 0..REPLY_PAGES {
        if Instant::now() >= deadline {
            break;
        }
        let mut q = query.to_vec();
        if !cursor.is_empty() {
            q.push(("after", &cursor));
        }
        let body = app.connectors.meta.history(token, &path, &q).await?;
        for r in body["data"].as_array().into_iter().flatten() {
            if instagram_own(r, account, handle) {
                out.answered.insert(comment.to_owned());
            }
            out.items
                .extend(listed_instagram_comment(r, media, comment));
        }
        match (
            body["paging"]["next"].is_string(),
            sid(&body["paging"]["cursors"]["after"]),
        ) {
            (true, Some(next)) => cursor = next,
            _ => break,
        }
    }
    Ok(())
}

/// The comments of the last days on an Instagram account's media, replies included
/// (`instagram_basic`, `instagram_manage_comments`).
async fn instagram_comments(
    app: &AppState,
    (token, account, handle, open): (&str, &str, Option<&str>, Vec<String>),
    (floor, deadline): (DateTime<FixedOffset>, Instant),
    out: &mut Found,
) -> Result<(), InboxError> {
    let mut media = Vec::new();
    let since = floor.timestamp().to_string();
    let path = format!("{account}/media");
    let query = [
        ("fields", "id,timestamp"),
        ("since", since.as_str()),
        ("limit", PAGE_SIZE),
    ];
    read_pages(app, token, (&path, &query), (POST_PAGES, deadline), |m| {
        media.extend(sid(&m["id"]));
        true
    })
    .await?;
    for id in open {
        if !media.contains(&id) {
            media.push(id);
        }
    }
    let reply = "id,text,timestamp,username,from{id,username}";
    let fields = format!("{reply},replies{{{reply}}}");
    let mut reply_reads = 0;
    for id in media {
        let path = format!("{id}/comments");
        let query = [("fields", fields.as_str()), ("limit", "50")];
        let mut listed = Vec::new();
        let read = read_pages(
            app,
            token,
            (&path, &query),
            (COMMENT_PAGES, deadline),
            |c| {
                listed.push(c.clone());
                true
            },
        )
        .await;
        // One media gone or refused leaves the others to read; a dead token ends the read.
        match read {
            Err(InboxError::MetaReconnect) => return Err(InboxError::MetaReconnect),
            Err(e) => {
                tracing::warn!(code = e.code(), media = %id, "instagram comments read failed")
            }
            Ok(()) => {}
        }
        for c in &listed {
            let top = sid(&c["id"]).unwrap_or_default();
            if top.is_empty() {
                continue;
            }
            out.items.extend(listed_instagram_comment(c, &id, &id));
            for r in c["replies"]["data"].as_array().into_iter().flatten() {
                if instagram_own(r, account, handle) {
                    out.answered.insert(top.clone());
                }
                out.items.extend(listed_instagram_comment(r, &id, &top));
            }
            // More replies than the inline page held: read the next ones, for the comments we
            // store, within the pass's budget.
            let more = c["replies"]["paging"]["next"].is_string();
            if more && reply_reads < REPLY_COMMENTS {
                reply_reads += 1;
                let after = sid(&c["replies"]["paging"]["cursors"]["after"]).unwrap_or_default();
                let keys = (token, id.as_str(), top.as_str(), account, handle);
                if let Err(e) = instagram_replies(app, keys, (&after, deadline), out).await {
                    // The inline comments are still stored; one comment's replies are not.
                    if e == InboxError::MetaReconnect {
                        return Err(e);
                    }
                    tracing::warn!(code = e.code(), comment = %top, "instagram replies read failed");
                }
            }
        }
    }
    // The account's own replies stay at any age: one may answer an older comment.
    let own = |f: &Fresh| {
        f.author.did == account
            || handle
                .zip(f.author.handle.as_deref())
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
    };
    out.items.retain(|f| f.at >= floor || own(f));
    Ok(())
}

/// The recent messages of a Page's conversations (`pages_messaging`) or, with `instagram`, of its
/// linked Instagram account (`instagram_manage_messages`). Conversations come newest first, and
/// Graph has no time filter for them: the first one untouched since `floor` ends the list.
async fn conversations(
    app: &AppState,
    (token, page, me): (&str, &str, &str),
    (instagram, floor, deadline): (bool, DateTime<FixedOffset>, Instant),
    out: &mut Found,
) -> Result<(), InboxError> {
    let path = format!("{page}/conversations");
    let files = "mime_type,file_url,image_data{url,preview_url,render_as_sticker,\
                 animated_gif_url,animated_gif_preview_url},video_data{url,preview_url},\
                 generic_template{media_url}";
    let fields = format!(
        "updated_time,participants,messages.limit({CONVERSATION_MESSAGES}){{id,message,from,created_time,\
         attachments{{{files}}},shares{{name,description,type,url,id}}}}"
    );
    let mut query = vec![("fields", fields.as_str()), ("limit", PAGE_SIZE)];
    if instagram {
        query.push(("platform", "instagram"));
    }
    let pages = (CONVERSATION_PAGES, deadline);
    read_pages(app, token, (&path, &query), pages, |c| {
        if graph_time(&c["updated_time"]).is_some_and(|t| t < floor) {
            return false;
        }
        let ours = last_from(c, me);
        out.sent.extend(listed_sent(c, me, floor));
        for m in listed_messages(c, me, floor) {
            if ours.is_some_and(|t| m.at <= t) {
                out.answered.insert(m.remote_id.clone());
            }
            out.items.push(m);
        }
        true
    })
    .await
}

/// Reads what `account` missed in the last `inbox::FIRST_DAYS` days and stores it; how many items
/// were new. `first`: the account was never read, so no automation may answer what is found. A section Meta refuses for a missing permission is logged and skipped, one that finds
/// the token dead flags the account for a reconnect and ends the read.
pub async fn backfill(
    app: &AppState,
    account: &SocialAccount,
    first: bool,
) -> Result<usize, DbErr> {
    let Some(token) = inbox::secret(app, account) else {
        return Ok(0);
    };
    let instagram = account.provider == "instagram";
    let page = if instagram {
        account.meta["page_id"].as_str().unwrap_or_default()
    } else {
        &account.external_id
    };
    let floor = (Utc::now() - Duration::days(inbox::FIRST_DAYS)).fixed_offset();
    let deadline = Instant::now() + BACKFILL_BUDGET;
    let mut found = Found::default();
    let id = account.external_id.as_str();
    let open = open_posts(app, account.id).await?;
    let comments = if instagram {
        let keys = (token.as_str(), id, account.handle.as_deref(), open);
        instagram_comments(app, keys, (floor, deadline), &mut found).await
    } else {
        let keys = (token.as_str(), id, open);
        facebook_comments(app, keys, (floor, deadline), &mut found).await
    };
    let mut results = vec![comments];
    if !page.is_empty() {
        let who = (token.as_str(), page, account.external_id.as_str());
        let window = (instagram, floor, deadline);
        results.push(conversations(app, who, window, &mut found).await);
    }
    for r in results {
        match r {
            Ok(()) => {}
            Err(InboxError::MetaReconnect) => {
                let stmt = sql(
                    "UPDATE social_accounts SET inbox_error_at = now() WHERE id = $1",
                    vec![account.id.into()],
                );
                app.db.execute_raw(stmt).await?;
                crate::jobs::expiry::flag_reconnect(&app.db, account.id).await;
                break;
            }
            Err(e) => {
                tracing::warn!(code = e.code(), account = %account.id, "meta backfill read failed")
            }
        }
    }
    // Whatever the account itself wrote, by id (a comment's name may differ from its handle).
    let Found {
        items,
        answered,
        own,
        tags,
        sent,
    } = found;
    let handle = account.handle.as_deref();
    let mine = |f: &Fresh| {
        f.author.did == account.external_id
            || (f.kind == "comment"
                && handle
                    .zip(f.author.handle.as_deref())
                    .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b)))
    };
    let (theirs, ours): (Vec<Fresh>, Vec<Fresh>) = items.into_iter().partition(|f| !mine(f));
    let mut items = theirs;
    // Oldest first, as a webhook would have delivered them.
    items.sort_by_key(|f| f.at);
    let mut added = 0;
    let old = Utc::now() - Duration::hours(AUTOMATE_WITHIN_HOURS);
    let listed: Vec<String> = items
        .iter()
        .filter(|f| f.kind == "dm")
        .map(|f| f.remote_id.clone())
        .collect();
    for event in items {
        if is_ours(app, account, &event).await?
            || near_duplicate(app, account, &event, &listed).await?
        {
            continue;
        }
        // Older than the connection (nothing could have reached it), or answered by a person.
        let stale = first
            || event.at < old
            || event.at < crate::models::chrono_of(account.created_at)
            || answered.contains(&event.remote_id);
        // A late `stop` must not undo a newer `start` the webhook already stored.
        let opt = !newer_message(app, account, &event).await?;
        if inbox::store_with(&app.db, account, event, (opt, stale), app.billing.on())
            .await?
            .is_some()
        {
            added += 1;
        }
    }
    // The account's own replies, written on Facebook or Instagram, answer what they are under.
    for reply in own.iter().chain(&ours).filter(|f| f.kind == "comment") {
        let tagged = tags
            .get(&reply.remote_id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for target in answered_targets(app, account, reply, tagged).await? {
            let mut reply = reply.clone();
            reply.parent = Some(target);
            inbox::answered_elsewhere(&app.db, account.id, &reply).await?;
        }
    }
    // What the account wrote in its conversations itself, oldest first.
    let mut sent = sent;
    sent.sort_by_key(|f| f.at);
    for f in &sent {
        inbox::sent_elsewhere(&app.db, account.id, f).await?;
    }
    // The text of the posts these comments sit under, once each. A failure costs the caption, not
    // the comment, and is tried again later.
    if let Err(e) = captions(app, account).await {
        tracing::warn!(error = %e, account = %account.id, "meta post captions not read");
    }
    Ok(added)
}

/// Reads the text of the posts the account's comments sit under, once each (`inbox_posts`), so the
/// Comments page shows what a comment answers without calling the network. Facebook gives a post's
/// `message`, Instagram its `caption`, by the id the comment carries. At most
/// `inbox::CAPTIONS_A_ROUND` posts a pass; a read that fails is recorded and tried again later.
/// Our own posts with media are read as well, for the picture the network shows for them.
///
/// The picture's link is a signed one that dies in days, so brain then keeps its own copy of each
/// (`pictures::posts`; a post whose link is already dead is read again here for a fresh one), and
/// of the profile photos of the people who commented on a Page (`pictures::avatars`).
pub async fn captions(app: &AppState, account: &SocialAccount) -> Result<usize, DbErr> {
    let Some(token) = inbox::secret(app, account) else {
        return Ok(0);
    };
    let instagram = account.provider == "instagram";
    let posts = inbox::captions_due(&app.db, account.id, true).await?;
    let mut read = 0;
    for post in posts {
        match caption(app, &token, instagram, &post).await {
            Ok(caption) => {
                inbox::keep_caption(&app.db, account.id, &post, &caption).await?;
                read += 1;
            }
            // A dead token would fail every post: the account is flagged by the read that came
            // before this, and the captions wait for a reconnect.
            Err(InboxError::MetaReconnect) => return Ok(read),
            Err(e) => {
                tracing::warn!(code = e.code(), account = %account.id, post = %post, "post caption read failed");
                inbox::caption_failed(&app.db, account.id, &post, e.code()).await?;
            }
        }
    }
    let token = token.as_str();
    let again = |post: String| async move {
        match caption(app, token, instagram, &post).await {
            Ok(caption) => pictures::Read::Post(caption),
            Err(InboxError::MetaReconnect | InboxError::RateLimited) => pictures::Read::Stop,
            Err(_) => pictures::Read::Failed,
        }
    };
    if let Err(e) = pictures::posts(app, account.id, again).await {
        tracing::warn!(error = %e, account = %account.id, "meta post pictures not kept");
    }
    if let Err(e) = pictures::avatars(app, account, token).await {
        tracing::warn!(error = %e, account = %account.id, "facebook commenter photos not kept");
    }
    Ok(read)
}

/// One post as its network gives it now: text, picture link, link and time.
async fn caption(
    app: &AppState,
    token: &str,
    instagram: bool,
    post: &str,
) -> Result<inbox::Caption, InboxError> {
    let fields = if instagram {
        "caption,media_type,media_url,thumbnail_url,permalink,timestamp"
    } else {
        "message,full_picture,permalink_url,created_time"
    };
    let v = app
        .connectors
        .meta
        .history(token, post, &[("fields", fields)])
        .await?;
    Ok(if instagram {
        instagram_caption(&v)
    } else {
        facebook_caption(&v)
    })
}

/// A Facebook post's text, picture, link and time, as Graph gives them.
fn facebook_caption(v: &Value) -> inbox::Caption {
    inbox::Caption {
        text: v["message"].as_str().unwrap_or_default().to_owned(),
        media_url: v["full_picture"]
            .as_str()
            .filter(|u| u.starts_with("https://"))
            .map(str::to_owned),
        url: v["permalink_url"]
            .as_str()
            .filter(|u| u.starts_with("https://"))
            .map(str::to_owned),
        posted_at: graph_time(&v["created_time"]),
    }
}

/// An Instagram post's caption, picture, link and time. A video's still comes first, and a
/// video's own file is never taken for a picture (`inbox::still`).
fn instagram_caption(v: &Value) -> inbox::Caption {
    inbox::Caption {
        text: v["caption"].as_str().unwrap_or_default().to_owned(),
        media_url: inbox::still(v),
        url: v["permalink"]
            .as_str()
            .filter(|u| u.starts_with("https://"))
            .map(str::to_owned),
        posted_at: graph_time(&v["timestamp"]),
    }
}

/// The posts (Instagram: media) of `account`'s unanswered comments from the last
/// `inbox::ANSWERED_DAYS` days, at most `OPEN_POSTS` a round, resumed after the saved cursor: read
/// again whatever their age, for the replies the account wrote there. A post the feed read above
/// already holds is not read twice.
async fn open_posts(app: &AppState, account: Uuid) -> Result<Vec<String>, DbErr> {
    let cursor = inbox::older_cursor(&app.db, account).await?;
    let (roots, next) =
        inbox::older_roots(&app.db, account, (OPEN_POSTS, &[]), cursor.as_deref()).await?;
    inbox::keep_older(&app.db, account, next.as_deref()).await?;
    Ok(roots)
}

/// What a reply the account wrote on Facebook or Instagram answers. Both keep two levels: a reply
/// to a reply is listed under the top comment, with the person it answers named at its start
/// (Facebook: a tag; Instagram: `@handle`). When that person wrote in the thread before it (the
/// top comment or a reply under it), it answers every one of theirs there; otherwise the comment
/// it is under.
async fn answered_targets(
    app: &AppState,
    account: &SocialAccount,
    reply: &Fresh,
    tagged: &[String],
) -> Result<Vec<String>, DbErr> {
    let Some(parent) = reply.parent.clone() else {
        return Ok(Vec::new());
    };
    let stmt = sql(
        "SELECT remote_id, author_name, author_handle FROM inbox_items \
         WHERE social_account_id = $1 AND kind = 'comment' AND received_at <= $3 \
         AND (remote_id = $2 OR parent_remote_id = $2)",
        vec![account.id.into(), parent.clone().into(), reply.at.into()],
    );
    let mut thread = Vec::new();
    for row in app.db.query_all_raw(stmt).await? {
        let id: String = row.try_get("", "remote_id")?;
        let name: Option<String> = row.try_get("", "author_name")?;
        let handle: Option<String> = row.try_get("", "author_handle")?;
        thread.push((id, name, handle));
    }
    let instagram = account.provider == "instagram";
    let named = if instagram {
        let handles = thread.iter().filter_map(|t| t.2.as_deref());
        addressed(&reply.text, handles, true)
    } else if tagged.is_empty() {
        addressed(
            &reply.text,
            thread.iter().filter_map(|t| t.1.as_deref()),
            false,
        )
    } else {
        // Facebook said exactly whom it tags.
        thread
            .iter()
            .filter_map(|t| t.1.clone())
            .find(|n| tagged.contains(n))
    };
    let Some(named) = named else {
        return Ok(vec![parent]);
    };
    let by = |t: &(String, Option<String>, Option<String>)| {
        if instagram {
            t.2.as_deref()
                .is_some_and(|h| h.eq_ignore_ascii_case(&named))
        } else {
            t.1.as_deref() == Some(named.as_str())
        }
    };
    Ok(thread
        .iter()
        .filter(|t| by(t))
        .map(|t| t.0.clone())
        .collect())
}

/// The one of `names` that `text` starts with as a whole word (Instagram: `@name`), the longest
/// when several do ("Ada Fan" over "Ada").
fn addressed<'a>(text: &str, names: impl Iterator<Item = &'a str>, at: bool) -> Option<String> {
    let text = if at { text.strip_prefix('@')? } else { text };
    names
        .filter(|n| !n.trim().is_empty())
        .filter(|n| {
            let rest = if at {
                let head = text.get(..n.len()).filter(|h| h.eq_ignore_ascii_case(n));
                head.map(|_| &text[n.len()..])
            } else {
                text.strip_prefix(*n)
            };
            rest.is_some_and(|r| {
                r.chars().next().is_none_or(|c| {
                    // An Instagram handle also holds `.` and `_`.
                    c.is_whitespace()
                        || (c.is_ascii_punctuation() && !(at && (c == '.' || c == '_')))
                })
            })
        })
        .max_by_key(|n| n.len())
        .map(str::to_owned)
}

/// Whether a DM with this text from this author is already stored within two minutes of it,
/// under another id (a message's id in a conversation listing is not guaranteed to be its
/// webhook `mid`). One stored under an id that is in `listed`, the DMs this read found, is another
/// message of that person who wrote the same twice.
async fn near_duplicate(
    app: &AppState,
    account: &SocialAccount,
    event: &Fresh,
    listed: &[String],
) -> Result<bool, DbErr> {
    if event.kind != "dm" {
        return Ok(false);
    }
    let stmt = sql(
        "SELECT EXISTS (SELECT 1 FROM inbox_items WHERE social_account_id = $1 AND kind = 'dm' \
         AND author_id = $2 AND text = $3 AND received_at BETWEEN $4 - interval '2 minutes' \
         AND $4 + interval '2 minutes' AND remote_id <> ALL($5)) AS ok",
        vec![
            account.id.into(),
            event.author.did.clone().into(),
            inbox::clip(&event.text).into(),
            event.at.into(),
            listed.to_vec().into(),
        ],
    );
    match app.db.query_one_raw(stmt).await? {
        Some(r) => r.try_get("", "ok"),
        None => Ok(false),
    }
}

/// Whether the author of the DM `event` has a newer `stop`, `unsubscribe` or `start` stored for
/// this team, which the late `event` must not overrule. Any other newer message says nothing.
async fn newer_message(
    app: &AppState,
    account: &SocialAccount,
    event: &Fresh,
) -> Result<bool, DbErr> {
    if event.kind != "dm" {
        return Ok(false);
    }
    let stmt = sql(
        "SELECT EXISTS (SELECT 1 FROM inbox_items WHERE team_id = $1 AND platform = $2 \
         AND author_id = $3 AND kind = 'dm' AND received_at > $4 \
         AND lower(btrim(text)) IN ('stop', 'unsubscribe', 'start')) AS ok",
        vec![
            account.team_id.into(),
            account.provider.clone().into(),
            event.author.did.clone().into(),
            event.at.into(),
        ],
    );
    match app.db.query_one_raw(stmt).await? {
        Some(r) => r.try_get("", "ok"),
        None => Ok(false),
    }
}

/// One tick: rounds of due accounts, oldest read first, until none is due or `TICK_BUDGET` is
/// spent. A round claims at most `BACKFILL_CHUNK` accounts not read for an hour (or ever: a new
/// connection) by stamping them, so a second instance skips them and a crash costs one hour, and
/// reads them `BACKFILL_SLOTS` at a time. An account whose token is known dead, or whose read was
/// refused in the last hour, waits.
pub async fn tick(app: &AppState) -> Result<(), DbErr> {
    app.within(tick_in_scope(app)).await
}

async fn tick_in_scope(app: &AppState) -> Result<(), DbErr> {
    let deadline = Instant::now() + TICK_BUDGET;
    while round(app).await? == BACKFILL_CHUNK as usize && Instant::now() < deadline {}
    Ok(())
}

/// Reads the Facebook and Instagram accounts of `team` now, instead of waiting for the hourly
/// read (`tick`), for a person who clicked Refresh: what was written on the network since
/// (a reply sent there, a late comment) is stored. An account read in the last
/// `REFRESH_MIN_SECONDS`, one never read, and one that needs a reconnect is left out. How many
/// accounts were read, and how many items were new. Ends after `REFRESH_BUDGET` whatever is
/// still unread.
pub async fn refresh_team(app: &AppState, team: Uuid) -> Result<(usize, usize), DbErr> {
    let claim = sql(
        "UPDATE social_accounts SET meta_synced_at = now() WHERE team_id = $1 \
         AND provider IN ('facebook', 'instagram') AND meta_synced_at IS NOT NULL \
         AND id IN (SELECT id FROM social_accounts WHERE team_id = $1 \
           AND provider IN ('facebook', 'instagram') \
           AND meta_synced_at < now() - make_interval(secs => $2) \
           AND COALESCE(meta->>'reconnect', 'false') <> 'true' \
           ORDER BY meta_synced_at LIMIT $3 FOR UPDATE SKIP LOCKED) RETURNING id",
        vec![
            team.into(),
            (REFRESH_MIN_SECONDS as f64).into(),
            REFRESH_ACCOUNTS.into(),
        ],
    );
    let ids: Vec<Uuid> = app
        .db
        .query_all_raw(claim)
        .await?
        .iter()
        .filter_map(|r| r.try_get("", "id").ok())
        .collect();
    let mut reads = Vec::new();
    for id in ids {
        let app = app.clone();
        reads.push(crate::http::task::spawn(async move {
            let _slot = REFRESH_SLOTS.acquire().await.ok()?;
            let account = SocialAccount::find(id)
                .await
                .map_err(crate::models::db_err)
                .ok()??;
            backfill(&app, &account, false).await.ok()
        }));
    }
    let (mut read, mut added) = (0, 0);
    let waited = tokio::time::timeout(REFRESH_BUDGET, async {
        for r in reads {
            if let Ok(Some(n)) = r.await {
                read += 1;
                added += n;
            }
        }
    })
    .await;
    if waited.is_err() {
        tracing::warn!(team = %team, "meta refresh ran out of time");
    }
    Ok((read, added))
}

/// An account read this recently is not read again by Refresh.
const REFRESH_MIN_SECONDS: i64 = 20;
/// Accounts one Refresh reads at most.
const REFRESH_ACCOUNTS: i64 = 10;
/// Reads for Refresh at once across the process, apart from `SLOTS`: a team that keeps clicking
/// never holds up the hourly read of the others.
static REFRESH_SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(BACKFILL_SLOTS));
/// A Refresh waits this long for its reads, and answers then.
const REFRESH_BUDGET: Wait = Wait::from_secs(40);

/// One chunk: claims it and reads it, returning how many accounts it claimed.
async fn round(app: &AppState) -> Result<usize, DbErr> {
    let claim = sql(
        "WITH due AS (SELECT id, meta_synced_at IS NULL AS first FROM social_accounts \
         WHERE provider IN ('facebook', 'instagram') \
         AND (meta_synced_at IS NULL OR meta_synced_at < now() - make_interval(mins => $1)) \
         AND (inbox_error_at IS NULL OR inbox_error_at < now() - make_interval(mins => $1)) \
         AND COALESCE(meta->>'reconnect', 'false') <> 'true' \
         ORDER BY meta_synced_at NULLS FIRST LIMIT $2 FOR UPDATE SKIP LOCKED) \
         UPDATE social_accounts a SET meta_synced_at = now() FROM due WHERE a.id = due.id \
         RETURNING a.id, due.first",
        vec![
            (BACKFILL_EVERY_MINUTES as i32).into(),
            BACKFILL_CHUNK.into(),
        ],
    );
    let rows = app.db.query_all_raw(claim).await?;
    let claimed = rows.len();
    let mut reads = Vec::new();
    for row in rows {
        let id: Uuid = row.try_get("", "id")?;
        let first: bool = row.try_get("", "first")?;
        let app = app.clone();
        reads.push(crate::http::task::spawn(async move {
            let Ok(_slot) = SLOTS.acquire().await else {
                return;
            };
            history(&app, id, first).await;
        }));
    }
    for r in reads {
        let _ = r.await;
    }
    Ok(claimed)
}

/// The read of one account that was claimed for it. `first`: it was never read before.
async fn history(app: &AppState, id: Uuid, first: bool) {
    let account = match SocialAccount::find(id).await.map_err(crate::models::db_err) {
        Ok(Some(a)) => a,
        Ok(None) => return,
        Err(e) => return tracing::error!(error = %e, account = %id, "meta backfill failed"),
    };
    if let Err(e) = resubscribe(app, &account).await {
        tracing::error!(error = %e, account = %id, "meta resubscribe failed");
    }
    match backfill(app, &account, first).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(account = %id, items = n, "meta backfill stored items"),
        Err(e) => tracing::error!(error = %e, account = %id, "meta backfill failed"),
    }
}

/// Told by a connect (`connected`), heard by `read_connected`.
static CONNECTED: Notify = Notify::const_new();
/// First reads at once across the process, apart from `SLOTS`: a new account does not wait for
/// the hourly reads of the others.
static FIRST_SLOTS: Semaphore = Semaphore::const_new(BACKFILL_SLOTS);

/// Accounts were just connected: their history is read now, in the background, instead of at the
/// next round. Only a word to the scheduler, so a connect takes no longer and cannot fail by it.
pub fn connected() {
    CONNECTED.notify_one();
}

/// Reads what was just connected, for as long as the process runs. An account it does not get to
/// (every place taken, a restart, another instance's connect) is read by the round (`tick`).
pub async fn read_connected(app: AppState) {
    loop {
        CONNECTED.notified().await;
        let app = app.clone();
        // Its own task: the next connect does not wait for this one's reads.
        crate::http::task::spawn(async move {
            if let Err(e) = first_reads(&app).await {
                tracing::warn!(error = %e, "meta first reads failed");
            }
        });
    }
}

/// Starts the read of every account never read. Each is claimed as the round claims it, and only
/// once it has a place, so no account is read by both and none waits here claimed.
async fn first_reads(app: &AppState) -> Result<(), DbErr> {
    loop {
        // Never closed.
        let place = FIRST_SLOTS.acquire().await;
        let claim = sql(
            "UPDATE social_accounts SET meta_synced_at = now() WHERE id = (\
               SELECT id FROM social_accounts WHERE provider IN ('facebook', 'instagram') \
               AND meta_synced_at IS NULL AND inbox_error_at IS NULL \
               AND COALESCE(meta->>'reconnect', 'false') <> 'true' \
               ORDER BY created_at DESC LIMIT 1 FOR UPDATE SKIP LOCKED) RETURNING id",
            vec![],
        );
        let Some(row) = app.db.query_one_raw(claim).await? else {
            return Ok(());
        };
        let id: Uuid = row.try_get("", "id")?;
        let app = app.clone();
        crate::http::task::spawn(async move {
            let _place = place;
            history(&app, id, true).await;
        });
    }
}

/// How long the hourly read waits for a Page to be subscribed again.
const RESUBSCRIBE_WAIT: Wait = Wait::from_secs(10);

/// Subscribes the account's Page to the app's webhooks again when it was last subscribed to
/// another list of fields (`WEBHOOK_FIELDS` grew since it was connected) or never was, so nobody
/// has to connect again. What it is subscribed to is kept on every account of that Page
/// (`meta.webhook_fields`), and a `webhook_error` of the connect goes. A refusal changes nothing
/// and is tried again at the next read.
async fn resubscribe(app: &AppState, account: &SocialAccount) -> Result<(), DbErr> {
    if account.meta["webhook_fields"].as_str() == Some(WEBHOOK_FIELDS) {
        return Ok(());
    }
    let page = match account.provider.as_str() {
        "facebook" => account.external_id.as_str(),
        _ => account.meta["page_id"].as_str().unwrap_or_default(),
    };
    let Some(token) = inbox::secret(app, account).filter(|_| !page.is_empty()) else {
        return Ok(());
    };
    let call = app.connectors.meta.subscribe_page(page, &token);
    if !matches!(
        tokio::time::timeout(RESUBSCRIBE_WAIT, call).await,
        Ok(Ok(()))
    ) {
        tracing::info!(account = %account.id, "meta page not subscribed again");
        return Ok(());
    }
    let stmt = sql(
        "UPDATE social_accounts SET meta = (meta - 'webhook_error') \
         || jsonb_build_object('webhook_fields', $2::text) \
         WHERE (provider = 'facebook' AND external_id = $1) \
         OR (provider = 'instagram' AND meta->>'page_id' = $1)",
        vec![page.into(), WEBHOOK_FIELDS.into()],
    );
    app.db.execute_raw(stmt).await.map(|_| ())
}

/// Whether `mark_seen` was refused for this account today for a permission it does not hold, so
/// nothing more is tried until the day turns.
async fn seen_denied(app: &AppState, account: Uuid) -> bool {
    let stmt = sql(
        "SELECT EXISTS (SELECT 1 FROM rate_limit_hits WHERE bucket = $1 \
         AND created_at > now() - interval '1 day') AS ok",
        vec![format!("meta-seen-denied:{account}").into()],
    );
    match app.db.query_one_raw(stmt).await {
        Ok(Some(r)) => r.try_get("", "ok").unwrap_or(false),
        Ok(None) => false,
        Err(e) => {
            tracing::warn!(error = %e, account = %account, "meta mark_seen state unreadable");
            false
        }
    }
}

/// Marks the conversation a member opened seen on Messenger or Instagram, so the person's phone
/// stops showing it unread until a reply goes out. A DM item only, once a minute for a
/// conversation, and never from a list: the item read calls it. Best effort: a refusal or a
/// timeout is logged and dropped, so the read always answers; a permission the account lacks is
/// recorded once and stops the tries for that account for the day.
pub async fn mark_seen(app: &AppState, item: &InboxItem) {
    if item.kind != "dm" || !matches!(item.platform.as_str(), "facebook" | "instagram") {
        return;
    }
    let account = match SocialAccount::find(item.social_account_id)
        .await
        .map_err(crate::models::db_err)
    {
        Ok(Some(account)) => account,
        Ok(None) => return,
        Err(e) => {
            return tracing::warn!(error = %e, account = %item.social_account_id,
                "meta mark_seen account read failed")
        }
    };
    if !matches!(account.provider.as_str(), "facebook" | "instagram") {
        return;
    }
    if seen_denied(app, account.id).await {
        return;
    }
    // The person, on this account: one conversation, however many of its items are opened.
    let conversation = format!("{}:{}", account.id, item.author_id);
    if !app.limiters.meta_seen.hit(&app.db, conversation).await {
        return;
    }
    let Some(token) = inbox::secret(app, &account) else {
        return;
    };
    // Instagram messages go out through the linked Page, and its mark_seen does too.
    let page = if account.provider == "instagram" {
        account.meta["page_id"].as_str().unwrap_or_default()
    } else {
        account.external_id.as_str()
    };
    if page.is_empty() {
        return;
    }
    let call = app.connectors.meta.mark_seen(page, &token, &item.author_id);
    match tokio::time::timeout(Wait::from_secs(5), call).await {
        Ok(Ok(())) => {}
        Ok(Err(e @ InboxError::MetaDenied(_))) => {
            // A permission this account does not hold: once is enough, and none more today.
            let bucket = format!("meta-seen-denied:{}", account.id);
            rate_limit::note(&app.db, &bucket).await;
            tracing::warn!(code = e.code(), account = %account.id,
                "meta mark_seen denied; not tried again today");
        }
        Ok(Err(e)) => {
            tracing::warn!(code = e.code(), account = %account.id, "meta mark_seen failed")
        }
        Err(_) => tracing::warn!(account = %account.id, "meta mark_seen timed out"),
    }
}

/// Sends `text` for `item` from a Facebook or Instagram `account`, once: a public reply under
/// a comment, a private reply to a comment (a `Dm` for a comment: within 7 days, one per
/// comment), or a DM to a person who wrote within 24 hours. `buttons` go with a DM as quick
/// replies, or as a button/generic template when a button opens a link. `human`: a person sent
/// it (not an automation), who may use the Human Agent tag.
/// `images` are brain's public links to pictures: in a DM each goes out as a message of its own
/// before the text (so the text's id is the one returned), on a Facebook comment the one picture
/// rides with the reply; if one fails, nothing after it is sent. The inner `Ok` is the sent id.
pub async fn send(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    via: Via,
    text: &str,
    (buttons, human, images): (&[Button], bool, &[String]),
) -> Result<Result<String, InboxError>, DbErr> {
    let instagram = account.provider == "instagram";
    // Instagram messages go out through the linked Page, like Facebook ones.
    let page = if instagram {
        account.meta["page_id"].as_str().unwrap_or_default()
    } else {
        &account.external_id
    };
    let Some(token) = inbox::secret(app, account) else {
        return Ok(Err(InboxError::MetaReconnect));
    };
    if item.moderation["deleted"].as_bool() == Some(true) {
        return Ok(Err(InboxError::Invalid("not_repliable")));
    }
    let sent = match (via, item.kind.as_str()) {
        (Via::Public, "comment") if images.len() > 1 => Err(InboxError::Invalid("too_many_images")),
        (Via::Public, "comment") => {
            let reply = (text, images.first().map(String::as_str));
            app.connectors
                .meta
                .reply_to_comment(instagram, &token, &item.remote_id, reply)
                .await
        }
        // A private reply to a comment is one message: no picture can go before its text.
        (Via::Dm, "comment") if !images.is_empty() => {
            Err(InboxError::Invalid("images_not_supported"))
        }
        (Via::Dm, "comment") => {
            let late = crate::models::chrono_of(item.received_at)
                < (Utc::now() - Duration::days(PRIVATE_REPLY_DAYS));
            if late {
                Err(InboxError::Invalid("outside_window"))
            } else if private_reply_sent(app, item.id).await? {
                Err(InboxError::Invalid("already_replied"))
            } else {
                let to = To::Comment(&item.remote_id);
                app.connectors
                    .meta
                    .message(page, &token, to, text, (buttons, false), instagram)
                    .await
            }
        }
        (Via::Dm, "dm") => {
            let last = last_message(app, account.id, &item.author_id).await?;
            let now = Utc::now();
            // 24 hours for anyone; a person's reply may use the Human Agent tag up to 7 days.
            let tagged = match last {
                Some(t) if t + Duration::hours(MESSAGE_HOURS) > now => Some(false),
                Some(t)
                    if human
                        && app.connectors.meta.human_agent()
                        && t + Duration::days(HUMAN_AGENT_DAYS) > now =>
                {
                    Some(true)
                }
                _ => None,
            };
            match tagged {
                Some(tag) => {
                    let to = To::Person(&item.author_id);
                    let mut pictures = Ok(());
                    for url in images {
                        let made = app
                            .connectors
                            .meta
                            .image_message((page, instagram), &token, &item.author_id, (url, tag))
                            .await;
                        if let Err(e) = made {
                            pictures = Err(e);
                            break;
                        }
                    }
                    match pictures {
                        Ok(()) => {
                            app.connectors
                                .meta
                                .message(page, &token, to, text, (buttons, tag), instagram)
                                .await
                        }
                        Err(e) => Err(e),
                    }
                }
                None => Err(InboxError::Invalid("outside_window")),
            }
        }
        _ => Err(InboxError::Invalid("not_repliable")),
    };
    if let Err(e) = &sent {
        flag_reconnect_if_dead(app, account, e).await;
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_instagram_comment_links_to_itself_under_its_post() {
        let top = (Some("179"), Some("179"));
        let link = |p, k, u, c, ids| comment_link(p, k, u, c, ids);
        assert_eq!(
            link(
                "instagram",
                "comment",
                "https://www.instagram.com/p/Cx1/",
                "1790012",
                top
            )
            .as_deref(),
            Some("https://www.instagram.com/p/Cx1/c/1790012/")
        );
        assert_eq!(
            link(
                "instagram",
                "comment",
                "https://www.instagram.com/reel/Cx1/?igsh=a",
                "1790012",
                top
            )
            .as_deref(),
            Some("https://www.instagram.com/reel/Cx1/c/1790012/")
        );
        // A reply to a comment, another network, a DM or a non-numeric id keep the plain link.
        let nested = (Some("1790011"), Some("179"));
        assert!(link(
            "instagram",
            "comment",
            "https://www.instagram.com/p/Cx1/",
            "1790012",
            nested
        )
        .is_none());
        assert!(link(
            "facebook",
            "comment",
            "https://www.instagram.com/p/Cx1/",
            "1790012",
            top
        )
        .is_none());
        assert!(link(
            "instagram",
            "dm",
            "https://www.instagram.com/p/Cx1/",
            "1790012",
            top
        )
        .is_none());
        assert!(link(
            "instagram",
            "comment",
            "https://www.instagram.com/p/Cx1/",
            "abc",
            top
        )
        .is_none());
        assert!(link(
            "instagram",
            "comment",
            "https://example.com/p/Cx1/",
            "1790012",
            top
        )
        .is_none());
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn a_reply_names_a_whole_name_at_its_start() {
        let one = |text: &str, names: &[&str], at: bool| addressed(text, names.iter().copied(), at);
        assert_eq!(
            one("Ada Fan thanks!", &["Ada Fan"], false).as_deref(),
            Some("Ada Fan")
        );
        let bn = one("হাসান মুন্না, ঠিক আছে", &["হাসান মুন্না"], false);
        assert_eq!(bn.as_deref(), Some("হাসান মুন্না"));
        assert_eq!(
            one("Ada Fan", &["Ada Fan"], false).as_deref(),
            Some("Ada Fan")
        );
        assert_eq!(one("Ada Fanning the flames", &["Ada Fan"], false), None);
        assert_eq!(one("Thanks Ada Fan", &["Ada Fan"], false), None);
        assert_eq!(one("anything", &[" "], false), None);
        // The longest whole name: "Ada" never takes a reply to "Ada Fan".
        let both = one("Ada Fan sure", &["Ada", "Ada Fan"], false);
        assert_eq!(both.as_deref(), Some("Ada Fan"));
        assert_eq!(
            one("Ada sure", &["Ada", "Ada Fan"], false).as_deref(),
            Some("Ada")
        );
        // Instagram: `@handle`, any case, the whole handle.
        assert_eq!(
            one("@Dee.x thanks", &["dee.x"], true).as_deref(),
            Some("dee.x")
        );
        assert_eq!(one("@dee.xy thanks", &["dee.x"], true), None);
        assert_eq!(one("dee.x thanks", &["dee.x"], true), None);
    }

    #[test]
    fn a_reaction_names_its_message_and_a_removal_names_nothing() {
        let entry = json!({"id": "101", "time": 1_700_000_000, "messaging": [
            {"sender": {"id": "777"}, "recipient": {"id": "101"}, "timestamp": 1_700_000_200_000i64,
                "reaction": {"mid": "m1", "action": "react", "reaction": "love", "emoji": "\u{2764}\u{fe0f}"}},
            {"sender": {"id": "101"}, "recipient": {"id": "777"},
                "reaction": {"mid": "m2", "action": "react", "reaction": "like", "emoji": "\u{1f44d}"}},
            {"sender": {"id": "777"}, "recipient": {"id": "101"},
                "reaction": {"mid": "m1", "action": "unreact"}}],
            "changes": [{"field": "message_reactions", "value": {"sender": {"id": "777"},
                "recipient": {"id": "101"}, "timestamp": 1_700_000_300_000i64,
                "reaction": {"mid": "m3", "action": "react", "reaction": "wow", "emoji": "\u{1f632}"}}}]});
        let got = reactions(&entry);
        let named: Vec<_> = got
            .iter()
            .map(|r| (r.mid.as_str(), r.emoji.as_deref(), r.removed()))
            .collect();
        // The account's own reaction (its id is the entry's) is left out; a Page sends its
        // reaction in `changes`, Instagram in `messaging`.
        assert_eq!(
            named,
            [
                ("m3", Some("\u{1f632}"), false),
                ("m1", Some("\u{2764}\u{fe0f}"), false),
                ("m1", None, true),
            ]
        );
        assert_eq!(got[1].author_id, "777");
        assert_eq!(got[1].reaction.as_deref(), Some("love"));
        assert_eq!(got[1].at.timestamp(), 1_700_000_200);
    }

    #[test]
    fn what_the_account_sent_comes_as_echoes_and_never_as_items() {
        let entry = json!({"id": "101", "time": 1_700_000_000, "messaging": [
            {"sender": {"id": "101"}, "recipient": {"id": "777"}, "timestamp": 1_700_000_300_000i64,
                "message": {"mid": "m2", "text": "re", "is_echo": true}},
            {"sender": {"id": "777"}, "recipient": {"id": "101"}, "message": {"mid": "m1", "text": "hi"}},
            {"sender": {"id": "101"}, "recipient": {"id": "777"},
                "message": {"mid": "m3", "text": "gone", "is_echo": true, "is_deleted": true}}]});
        let got = echoes(&entry);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].remote_id, "m2");
        assert_eq!(got[0].convo_id.as_deref(), Some("777"));
        assert_eq!(got[0].text, "re");
        assert_eq!(got[0].at.timestamp(), 1_700_000_300);
        assert_eq!(events("page", &entry).len(), 1);
        let change = json!({"id": "101", "time": 1_700_000_000, "changes": [
            {"field": "message_echoes", "value": {"sender": {"id": "101"},
                "recipient": {"id": "777"}, "message": {"mid": "m4", "text": "x", "is_echo": true}}}]});
        assert_eq!(echoes(&change).len(), 1);
    }

    #[test]
    fn a_listed_conversation_gives_what_the_account_wrote_to_the_other_person() {
        let convo = json!({"participants": {"data": [{"id": "101"}, {"id": "777"}]},
            "messages": {"data": [
                {"id": "a", "message": "hi", "from": {"id": "777"}, "created_time": "2026-12-10T10:00:00+0000"},
                {"id": "b", "message": "hello", "from": {"id": "101"}, "created_time": "2026-12-10T10:05:00+0000"}]}});
        let floor = graph_time(&json!("2026-12-01T00:00:00+0000")).unwrap();
        let got = listed_sent(&convo, "101", floor);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].remote_id, "b");
        assert_eq!(got[0].convo_id.as_deref(), Some("777"));
        assert!(listed_sent(&json!({"messages": convo["messages"]}), "101", floor).is_empty());
    }

    #[test]
    fn page_comments_and_messages_become_items() {
        let entry = json!({"id": "101", "time": 1_700_000_000, "changes": [
            {"field": "feed", "value": {"item": "comment", "verb": "add",
                "comment_id": "101_9_5", "post_id": "101_9", "parent_id": "101_9",
                "from": {"id": "777", "name": "Ada"}, "message": "hi", "created_time": 1_700_000_100}},
            {"field": "feed", "value": {"item": "reaction", "verb": "add"}},
            {"field": "feed", "value": {"item": "comment", "verb": "edited", "comment_id": "1"}},
            {"field": "feed", "value": {"item": "comment", "verb": "add", "comment_id": "101_9_6",
                "post_id": "101_9", "parent_id": "101_9_5", "from": {"id": "101", "name": "Cafe"},
                "message": "thanks"}}],
            "messaging": [
            {"sender": {"id": "777"}, "recipient": {"id": "101"}, "timestamp": 1_700_000_200_000i64,
                "message": {"mid": "m1", "text": "hello"}},
            {"sender": {"id": "101"}, "recipient": {"id": "777"}, "message": {"mid": "m2", "text": "re", "is_echo": true}},
            {"sender": {"id": "777"}, "recipient": {"id": "101"}, "read": {"watermark": 1}},
            {"sender": {"id": "777"}, "recipient": {"id": "101"},
                "message": {"mid": "m3", "attachments": [{"type": "image"}]}},
            {"sender": {"id": "777"}, "recipient": {"id": "101"}, "message": {"mid": "m4"}}]});
        let got = events("page", &entry);
        let ids: Vec<_> = got.iter().map(|f| f.remote_id.as_str()).collect();
        assert_eq!(ids, ["101_9_5", "m1", "m3"]);
        let comment = &got[0];
        assert_eq!(comment.kind, "comment");
        assert_eq!(comment.parent.as_deref(), Some("101_9"));
        assert_eq!(comment.root.0.as_deref(), Some("101_9"));
        assert_eq!(comment.author.display_name.as_deref(), Some("Ada"));
        assert_eq!(comment.at.timestamp(), 1_700_000_100);
        assert_eq!(
            comment.permalink.as_deref(),
            Some("https://www.facebook.com/101_9")
        );
        assert_eq!(got[1].kind, "dm");
        assert_eq!(got[1].convo_id.as_deref(), Some("777"));
        assert_eq!(got[1].at.timestamp(), 1_700_000_200);
        assert_eq!(got[2].text, "[attachment]");
        assert!(got.iter().all(|f| f.story.is_none()));
    }

    #[test]
    fn a_click_on_a_template_button_is_a_dm_with_its_payload() {
        let click = |at: i64, postback: Value| {
            json!({"sender": {"id": "777"}, "recipient": {"id": "101"}, "timestamp": at,
                "postback": postback})
        };
        let chat = json!({"mid": "m9", "title": "Chat", "payload": "chat"});
        let entry = json!({"id": "101", "time": 1_700_000_000, "messaging": [
            click(1_700_000_200_000, chat.clone()),
            // The button stays under the message: a second click is another one.
            click(1_700_000_300_000, chat.clone()),
            click(1_700_000_400_000, json!({"title": "Talk to us"})),
            click(1_700_000_500_000, json!({})),
            {"sender": {"id": "101"}, "recipient": {"id": "777"}, "postback": chat}]});
        for object in ["page", "instagram"] {
            let got = events(object, &entry);
            let ids: Vec<_> = got.iter().map(|f| f.remote_id.as_str()).collect();
            assert_eq!(
                ids,
                [
                    "m9:1700000200000",
                    "m9:1700000300000",
                    "postback:777:1700000400000"
                ]
            );
            assert_eq!(got[0].kind, "dm");
            assert_eq!(got[0].text, "Chat");
            assert_eq!(got[0].button_payload.as_deref(), Some("chat"));
            assert_eq!(got[0].convo_id.as_deref(), Some("777"));
            assert_eq!(got[0].at.timestamp(), 1_700_000_200);
            assert_eq!(got[2].button_payload, None);
        }
        let change = json!({"id": "1784", "time": 1_700_000_000, "changes": [
            {"field": "messaging_postbacks", "value": click(1_700_000_200_000,
                json!({"mid": "m9", "title": "Chat", "payload": "chat"}))}]});
        assert_eq!(events("instagram", &change).len(), 1);
    }

    #[test]
    fn a_message_meta_does_not_pass_on_still_says_something_came() {
        let entry = json!({"id": "1784", "time": 1_700_000_000, "messaging": [
            {"sender": {"id": "555"}, "recipient": {"id": "1784"},
             "message": {"mid": "u1", "is_unsupported": true}},
            {"sender": {"id": "555"}, "recipient": {"id": "1784"},
             "message": {"mid": "u2", "is_unsupported": true, "text": "hi"}},
            {"sender": {"id": "555"}, "recipient": {"id": "1784"}, "message": {"mid": "u3"}}]});
        let got = events("instagram", &entry);
        let said: Vec<_> = got
            .iter()
            .map(|f| (f.remote_id.as_str(), f.text.as_str()))
            .collect();
        assert_eq!(said, [("u1", inbox::ATTACHMENT_ONLY), ("u2", "hi")]);
    }

    #[test]
    fn a_sticker_only_message_is_kept_with_its_attachment() {
        let entry = json!({"id": "101", "time": 1_700_000_000, "messaging": [
            {"sender": {"id": "777"}, "recipient": {"id": "101"},
             "message": {"mid": "st1", "attachments": [
                {"type": "image", "payload": {"url": "https://cdn.example/s.png",
                    "sticker_id": 369239263222822i64}}]}}]});
        let got = events("page", &entry);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, "dm");
        // Nothing to read, but the reader names the sticker it has.
        assert_eq!(got[0].text, "");
        assert_eq!(got[0].attachments.len(), 1);
        assert_eq!(got[0].attachments[0].kind, "sticker");
        assert_eq!(got[0].attachments[0].url, "https://cdn.example/s.png");
    }

    #[test]
    fn instagram_photo_only_and_video_only_dms_are_kept() {
        let entry = json!({"id": "1784", "time": 1_700_000_000, "messaging": [
            {"sender": {"id": "555"}, "recipient": {"id": "1784"},
             "message": {"mid": "p1", "attachments": [
                {"type": "image", "payload": {"url": "https://cdn.example/p.jpg"}}]}},
            {"sender": {"id": "555"}, "recipient": {"id": "1784"},
             "message": {"mid": "v1", "attachments": [
                {"type": "video", "payload": {"url": "https://cdn.example/v.mp4"}}]}}]});
        let got = events("instagram", &entry);
        let ids: Vec<_> = got.iter().map(|f| f.remote_id.as_str()).collect();
        assert_eq!(ids, ["p1", "v1"]);
        assert!(got.iter().all(|f| f.text.is_empty()));
        assert_eq!(got[0].attachments[0].kind, "image");
        assert_eq!(got[1].attachments[0].kind, "video");
        assert_eq!(got[1].attachments[0].url, "https://cdn.example/v.mp4");
    }

    #[test]
    fn a_message_with_text_and_media_keeps_its_text() {
        let entry = json!({"id": "1784", "time": 1_700_000_000, "messaging": [
            {"sender": {"id": "555"}, "recipient": {"id": "1784"},
             "message": {"mid": "t1", "text": "look at this", "attachments": [
                {"type": "image", "payload": {"url": "https://cdn.example/p.jpg"}}]}}]});
        let got = events("instagram", &entry);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].text, "look at this");
        assert_eq!(got[0].attachments.len(), 1);
    }

    #[test]
    fn a_message_with_no_text_and_no_file_is_skipped() {
        let entry = json!({"id": "101", "time": 1_700_000_000, "messaging": [
            {"sender": {"id": "777"}, "recipient": {"id": "101"}, "message": {"mid": "e1"}},
            {"sender": {"id": "777"}, "recipient": {"id": "101"}, "message": {"mid": "e2", "text": ""}}]});
        assert!(events("page", &entry).is_empty());
    }

    #[test]
    fn a_comment_with_only_a_photo_is_stored() {
        let c = json!({"id": "101_9_7", "created_time": "2026-11-20T10:00:00+0000",
            "from": {"id": "777", "name": "Ada"},
            "photo": "https://scontent.example/a.jpg"});
        let got = listed_facebook_comment(&c, "101_9", "101").unwrap();
        assert_eq!(got.kind, "comment");
        assert_eq!(got.text, "");
        assert_eq!(got.attachments.len(), 1);
        assert_eq!(got.attachments[0].kind, "image");
        // The webhook's own shape, with no `message` at all.
        let entry = json!({"id": "101", "time": 1_700_000_000, "changes": [
            {"field": "feed", "value": {"item": "comment", "verb": "add",
                "comment_id": "101_9_8", "post_id": "101_9", "parent_id": "101_9",
                "from": {"id": "777", "name": "Ada"},
                "photo": "https://scontent.example/b.jpg"}}]});
        let got = events("page", &entry);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].text, "", "the reader names the photo it has");
        assert_eq!(got[0].attachments[0].kind, "image");
    }

    #[test]
    fn story_replies_are_marked_dms() {
        let entry = json!({"id": "1784", "time": 1_700_000_000, "messaging": [
            {"sender": {"id": "555"}, "recipient": {"id": "1784"}, "timestamp": 1_700_000_000_000i64,
             "message": {"mid": "s1", "text": "love this",
                "reply_to": {"story": {"id": "st9", "url": "https://cdn.example/st9.jpg"}}}},
            {"sender": {"id": "555"}, "recipient": {"id": "1784"},
             "message": {"mid": "s2", "text": "plain", "reply_to": {"mid": "s1"}}}]});
        let got = events("instagram", &entry);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].kind, "dm");
        assert_eq!(
            got[0].story,
            Some((
                Some("st9".into()),
                Some("https://cdn.example/st9.jpg".into())
            ))
        );
        assert_eq!(got[1].story, None);
    }

    #[test]
    fn a_story_mention_is_a_dm_with_a_story_mention_attachment() {
        let entry = json!({"id": "1784", "time": 1_700_000_000, "messaging": [
            {"sender": {"id": "555"}, "recipient": {"id": "1784"}, "timestamp": 1_700_000_000_000i64,
             "message": {"mid": "sm1", "attachments": [
                {"type": "story_mention", "payload": {"url": "https://cdn.example/s.jpg"}}]}}]});
        let got = events("instagram", &entry);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, "dm");
        let kinds: Vec<_> = got[0].attachments.iter().map(|a| a.kind.as_str()).collect();
        assert_eq!(kinds, ["story_mention"]);
    }

    #[test]
    fn instagram_comments_and_messages_become_items() {
        let entry = json!({"id": "1784", "time": 1_700_000_000, "changes": [
            {"field": "comments", "value": {"id": "c1", "text": "nice", "parent_id": "c0",
                "from": {"id": "555", "username": "jane"}, "media": {"id": "m9"}}},
            {"field": "comments", "value": {"id": "c2", "text": "mine",
                "from": {"id": "1784", "username": "cafe"}, "media": {"id": "m9"}}},
            {"field": "mentions", "value": {"media_id": "m9"}},
            {"field": "messages", "value": {"sender": {"id": "555"}, "recipient": {"id": "1784"},
                "timestamp": "1700000000", "message": {"mid": "d1", "text": "yo"}}}]});
        let got = events("instagram", &entry);
        let ids: Vec<_> = got.iter().map(|f| f.remote_id.as_str()).collect();
        assert_eq!(ids, ["c1", "d1"]);
        assert_eq!(got[0].parent.as_deref(), Some("c0"));
        assert_eq!(got[0].root.0.as_deref(), Some("m9"));
        assert_eq!(got[0].author.handle.as_deref(), Some("jane"));
        assert_eq!(got[0].at.timestamp(), 1_700_000_000);
        assert!(events("page", &entry).is_empty());
    }

    #[test]
    fn listed_comments_and_messages_become_items() {
        let c = json!({"id": "101_9_5", "message": "hi", "created_time": "2026-11-20T10:00:00+0000",
            "from": {"id": "777", "name": "Ada"}, "parent": {"id": "101_9_4"},
            "attachment": {"type": "photo", "media": {"image": {"src": "https://x.example/a.jpg"}}}});
        let got = listed_facebook_comment(&c, "101_9", "101").unwrap();
        assert_eq!(got.parent.as_deref(), Some("101_9_4"));
        assert_eq!(got.root.0.as_deref(), Some("101_9"));
        assert_eq!(got.author.display_name.as_deref(), Some("Ada"));
        assert_eq!(got.at.timestamp(), 1_795_168_800);
        assert_eq!(got.attachments.len(), 1);
        // A reply to the Page's own reply: Graph's `stream` filter lists it with its parent.
        let nested = json!({"id": "101_9_8", "message": "me three",
            "created_time": "2026-11-20T10:05:00+0000", "from": {"id": "888", "name": "Bo"},
            "parent": {"id": "101_9_6"}});
        let got = listed_facebook_comment(&nested, "101_9", "101").unwrap();
        assert_eq!(got.parent.as_deref(), Some("101_9_6"));
        assert_eq!(got.root.0.as_deref(), Some("101_9"));
        // A top-level comment answers the post; the Page's own and nameless ones are left out.
        let top =
            json!({"id": "1", "from": {"id": "7"}, "created_time": "2026-11-20T10:00:00+0000"});
        let top = listed_facebook_comment(&top, "101_9", "101").unwrap();
        assert_eq!(top.parent.as_deref(), Some("101_9"));
        let own =
            json!({"id": "2", "from": {"id": "101"}, "created_time": "2026-11-20T10:00:00+0000"});
        assert!(listed_facebook_comment(&own, "101_9", "101").is_none());
        let nameless = json!({"id": "3", "created_time": "2026-11-20T10:00:00+0000"});
        assert!(listed_facebook_comment(&nameless, "101_9", "101").is_none());

        let ig = json!({"id": "c1", "text": "nice", "timestamp": "2026-11-20T10:00:00+0000",
            "username": "jane", "from": {"id": "555"}});
        let got = listed_instagram_comment(&ig, "m9", "c0").unwrap();
        assert_eq!(got.parent.as_deref(), Some("c0"));
        assert_eq!(got.author.did, "555");
        assert_eq!(got.author.handle.as_deref(), Some("jane"));

        let floor = DateTime::parse_from_rfc3339("2026-11-19T00:00:00+00:00").unwrap();
        let convo = json!({"messages": {"data": [
            {"id": "m1", "message": "hello", "created_time": "2026-11-20T10:00:00+0000",
                "from": {"id": "777", "name": "Ada"}},
            {"id": "m2", "message": "ours", "created_time": "2026-11-20T10:01:00+0000", "from": {"id": "101"}},
            {"id": "m3", "message": "", "created_time": "2026-11-20T10:02:00+0000", "from": {"id": "777"}},
            {"id": "m4", "message": "old", "created_time": "2026-11-01T10:00:00+0000", "from": {"id": "777"}},
            {"id": "m5", "created_time": "2026-11-20T10:03:00+0000", "from": {"id": "777"},
                "attachments": {"data": [{"mime_type": "image/jpeg",
                    "image_data": {"url": "https://scontent.example/p.jpg",
                        "preview_url": "https://scontent.example/p2.jpg"}}]}},
            {"id": "m6", "created_time": "2026-11-20T10:04:00+0000", "from": {"id": "777"},
                "attachments": {"data": [{"mime_type": "video/mp4",
                    "video_data": {"url": "https://scontent.example/v.mp4",
                        "preview_url": "https://scontent.example/v2.jpg"}}]}}]}});
        let got = listed_messages(&convo, "101", floor);
        let ids: Vec<_> = got.iter().map(|m| m.remote_id.as_str()).collect();
        assert_eq!(ids, ["m1", "m5", "m6"]);
        assert_eq!(got[1].text, "");
        assert_eq!(got[1].attachments[0].kind, "image");
        assert_eq!(got[1].attachments[0].url, "https://scontent.example/p.jpg");
        assert_eq!(
            got[1].attachments[0].preview_url.as_deref(),
            Some("https://scontent.example/p2.jpg")
        );
        assert_eq!(got[2].attachments[0].kind, "video");
        assert_eq!(got[0].convo_id.as_deref(), Some("777"));
    }

    /// A listed message of a conversation, as Graph gives one.
    fn listed(id: &str, attachments: Value, shares: Value) -> Value {
        json!({"id": id, "created_time": "2026-11-20T10:00:00+0000", "from": {"id": "777"},
            "attachments": {"data": attachments}, "shares": {"data": shares}})
    }

    #[test]
    fn a_dm_keeps_one_photo_and_two_photos() {
        // A webhook lists every file of the message, so both photos are kept.
        let entry = json!({"id": "101", "time": 1_700_000_000, "messaging": [
            {"sender": {"id": "777"}, "recipient": {"id": "101"},
             "message": {"mid": "two", "attachments": [
                {"type": "image", "payload": {"url": "https://cdn.example/1.jpg"}},
                {"type": "image", "payload": {"url": "https://cdn.example/2.jpg"}}]}}]});
        let got = events("page", &entry);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].text, "", "a shown file needs no stand-in text");
        let urls: Vec<_> = got[0]
            .attachments
            .iter()
            .map(|a| (a.kind.as_str(), a.url.as_str()))
            .collect();
        assert_eq!(
            urls,
            [
                ("image", "https://cdn.example/1.jpg"),
                ("image", "https://cdn.example/2.jpg")
            ]
        );

        // A listed message gives the file and the still to show for it.
        let m = listed(
            "l1",
            json!([{"mime_type": "image/jpeg",
                "image_data": {"url": "https://scontent.example/p.jpg",
                    "preview_url": "https://scontent.example/p2.jpg"}}]),
            json!([]),
        );
        let files = message_attachments(&m);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].kind, "image");
        assert_eq!(files[0].url, "https://scontent.example/p.jpg");
        assert_eq!(
            files[0].preview_url.as_deref(),
            Some("https://scontent.example/p2.jpg")
        );

        // A listed photo that only names its preview is still shown.
        let m = listed(
            "l2",
            json!([{"image_data": {"preview_url": "https://scontent.example/only.jpg"}}]),
            json!([]),
        );
        let files = message_attachments(&m);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].url, "https://scontent.example/only.jpg");
    }

    #[test]
    fn a_dm_keeps_a_video_a_voice_note_and_a_file() {
        let entry = json!({"id": "101", "time": 1_700_000_000, "messaging": [
            {"sender": {"id": "777"}, "recipient": {"id": "101"},
             "message": {"mid": "mixed", "attachments": [
                {"type": "video", "payload": {"url": "https://cdn.example/v.mp4"}},
                {"type": "audio", "payload": {"url": "https://cdn.example/voice.mp4"}},
                {"type": "file", "payload": {"url": "https://cdn.example/doc.pdf"}}]}}]});
        let got = events("page", &entry);
        assert_eq!(got.len(), 1);
        let kinds: Vec<_> = got[0].attachments.iter().map(|a| a.kind.as_str()).collect();
        assert_eq!(kinds, ["video", "audio", "file"]);
        assert_eq!(got[0].attachments[1].url, "https://cdn.example/voice.mp4");

        // The listed shape names no type: the mime type does, and the file link carries it.
        let m = listed(
            "l3",
            json!([
                {"mime_type": "video/mp4", "video_data": {"url": "https://scontent.example/v.mp4",
                    "preview_url": "https://scontent.example/v.jpg"}},
                {"mime_type": "audio/mp4", "file_url": "https://scontent.example/voice.mp4"},
                {"mime_type": "application/pdf", "file_url": "https://scontent.example/doc.pdf"}]),
            json!([]),
        );
        let files = message_attachments(&m);
        let kinds: Vec<_> = files.iter().map(|a| a.kind.as_str()).collect();
        assert_eq!(kinds, ["video", "audio", "file"]);
        assert_eq!(
            files[0].preview_url.as_deref(),
            Some("https://scontent.example/v.jpg")
        );
        assert_eq!(files[2].url, "https://scontent.example/doc.pdf");
    }

    #[test]
    fn a_shared_post_is_kept_webhook_and_listed() {
        // Messenger and Instagram send a forwarded post as `post` or `ig_post`.
        let entry = json!({"id": "1784", "time": 1_700_000_000, "messaging": [
            {"sender": {"id": "555"}, "recipient": {"id": "1784"},
             "message": {"mid": "sh1", "attachments": [
                {"type": "ig_post", "payload": {"url": "https://www.instagram.com/p/abc/",
                    "id": 17900000i64}}]}}]});
        let got = events("instagram", &entry);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].attachments[0].kind, "link");
        assert_eq!(
            got[0].attachments[0].url,
            "https://www.instagram.com/p/abc/"
        );

        // A listed message keeps it under `shares`, not `attachments`, and it is an item on its
        // own even with no text.
        let floor = DateTime::parse_from_rfc3339("2026-11-19T00:00:00+00:00").unwrap();
        let convo = json!({"messages": {"data": [listed(
            "sh2",
            json!([]),
            json!([{"name": "Ada", "description": "a post",
                "type": "ig_post", "url": "https://www.instagram.com/p/xyz/", "id": "1"}])
        )]}});
        let got = listed_messages(&convo, "101", floor);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].text, "");
        assert_eq!(got[0].attachments.len(), 1);
        assert_eq!(got[0].attachments[0].kind, "link");
        assert_eq!(
            got[0].attachments[0].url,
            "https://www.instagram.com/p/xyz/"
        );
    }

    #[test]
    fn a_sticker_and_a_gif_are_kept_in_either_shape() {
        // Since 30 August 2026 a sticker comes as its own type, with no `image` beside it.
        let entry = json!({"id": "101", "time": 1_700_000_000, "messaging": [
            {"sender": {"id": "777"}, "recipient": {"id": "101"},
             "message": {"mid": "st2", "attachments": [
                {"type": "sticker", "payload": {"url": "https://cdn.example/s.png",
                    "sticker_id": 369239263222822i64}}]}}]});
        let got = events("page", &entry);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].attachments[0].kind, "sticker");
        assert_eq!(got[0].attachments[0].url, "https://cdn.example/s.png");

        // A listed sticker and GIF name their still and the GIF itself.
        let m = listed(
            "l4",
            json!([
                {"image_data": {"url": "https://scontent.example/s.png", "render_as_sticker": true}},
                {"image_data": {"url": "https://scontent.example/g.png",
                    "animated_gif_url": "https://scontent.example/g.gif",
                    "animated_gif_preview_url": "https://scontent.example/g-preview.png"}}]),
            json!([]),
        );
        let files = message_attachments(&m);
        let kinds: Vec<_> = files.iter().map(|a| a.kind.as_str()).collect();
        assert_eq!(kinds, ["sticker", "gif"]);
        assert_eq!(files[1].url, "https://scontent.example/g.gif");
        assert_eq!(
            files[1].preview_url.as_deref(),
            Some("https://scontent.example/g-preview.png")
        );
    }
}
