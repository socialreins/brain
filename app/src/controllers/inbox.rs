//! Inboxes and their items, for the current team. Members read inboxes, reply to items,
//! mark them done and assign them; owners and admins create, change and delete inboxes, as with sets. Every
//! team has an "All" inbox (made on first list) that holds every item and cannot be changed or
//! deleted. A custom inbox holds the items of its accounts (`inbox_accounts`; an account may be
//! in several), narrowed by its `filters`.
use std::collections::{BTreeMap, HashMap, HashSet};

use axum::{
    extract::{rejection::QueryRejection, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, FixedOffset, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use sea_orm::{
    sea_query::Expr, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseTransaction,
    DbBackend, DbErr, EntityTrait, FromQueryResult, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Statement, TransactionTrait, Value,
};
use serde::{Deserialize, Serialize};
use socialreins_core::team;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::numbered::{self, InboxId, ItemId, ID_PARAM};
use super::{
    auth::{internal, Body, FromWeb},
    billing::plan_limit,
    teams::{present, InTeam},
    waitlist::{error, Error},
};
use crate::{
    billing::{self, Limit},
    connectors::{
        bluesky::{self, InboxError},
        meta::Moderate,
    },
    inbox::{self, filter_sql, Filters, Via},
    meta_inbox,
    models::{
        inbox_items, inbox_reactions, inbox_replies, inboxes, social_accounts, team_user, users,
    },
    state::AppState,
    youtube_inbox,
};

/// Most inboxes one team holds, "All" included.
const MAX_INBOXES: u64 = 50;
const PAGE: u64 = 50;
const MAX_PAGE: u64 = 100;

#[derive(Serialize, ToSchema)]
pub struct Inbox {
    pub id: Uuid,
    /// The inbox's number, unique over every team: the address web pages use. Every `{id}` of an
    /// inbox route takes it as well as `id`.
    pub number: i64,
    pub name: String,
    /// The team's "All" inbox: every item, cannot be changed or deleted.
    pub is_all: bool,
    /// The accounts whose items it holds; empty for "All", which holds every account.
    pub account_ids: Vec<Uuid>,
    pub filters: Filters,
    pub created_at: DateTime<FixedOffset>,
    pub updated_at: DateTime<FixedOffset>,
    /// Its `open` items (follows left out); only in the list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_count: Option<i64>,
    /// Of `open_count`, the DMs; only in the list. What the Inbox page badges, since it lists DMs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_dm_count: Option<i64>,
    /// Of `open_count`, the comments and mentions; only in the list. What Comments badges.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_comment_count: Option<i64>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct InboxInput {
    /// 1 to 60 characters after trimming.
    pub name: String,
    /// 1 to 100 of the team's Bluesky, Facebook and Instagram accounts.
    #[serde(default)]
    pub account_ids: Vec<Uuid>,
    #[serde(default)]
    pub filters: Filters,
}

#[derive(Serialize, ToSchema)]
pub struct Author {
    /// The platform's id, e.g. a Bluesky DID.
    pub id: String,
    pub handle: Option<String>,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

/// A reply sent from SocialReins, by a person or an automation, or one the account wrote on the
/// network itself (`elsewhere`).
#[derive(Serialize, ToSchema)]
pub struct Reply {
    pub id: Uuid,
    /// `public` (in the thread) or `dm`.
    pub kind: String,
    pub text: String,
    /// The platform's id: a Bluesky post `at://` URI or a chat message id.
    pub remote_id: Option<String>,
    /// The public link, for public replies.
    pub remote_url: Option<String>,
    /// The member who sent it; `null` for automations.
    pub sent_by: Option<Uuid>,
    pub automation_id: Option<Uuid>,
    pub created_at: DateTime<FixedOffset>,
    /// Written on the network itself, outside SocialReins (found by the inbox sync).
    pub elsewhere: bool,
    /// Where the text came from, decided when it was sent: `manual` (a person's own words),
    /// `ai` (an AI suggestion sent unchanged), `ai_edited` (a suggestion changed before
    /// sending) or `automation`. `null` when it was not recorded: a reply sent before this was
    /// kept, one written on the network, a broadcast, or a person's reply while the team's AI
    /// learning is off.
    pub origin: Option<String>,
    /// For `ai` (0) and `ai_edited`: how much of the suggestion changed, 0 to 1.
    pub edit_ratio: Option<f32>,
}

/// The member an item is assigned to.
#[derive(Serialize, ToSchema)]
pub struct Assignee {
    pub id: Uuid,
    pub name: String,
}

/// A person's reaction to a message on Messenger or Instagram: one per person and message, the
/// latest wins. Meta sends none on a comment, so there is none there.
#[derive(Serialize, ToSchema, Clone)]
pub struct Reaction {
    /// The person's name, from their contact or what the network said; `null` when unknown.
    pub name: Option<String>,
    /// Their handle on the network, when it gives one.
    pub handle: Option<String>,
    /// The emoji Meta sent, or its own name for the reaction (`love`) when it sent no emoji.
    pub emoji: String,
    /// When they reacted, or last changed it.
    pub reacted_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct Item {
    pub id: Uuid,
    /// The item's number, unique over every team: the address web pages use. Every `{id}` of an
    /// inbox item route takes it as well as `id`.
    pub number: i64,
    pub social_account_id: Uuid,
    pub platform: String,
    /// `comment` (a reply to the account), `mention` (a mention or quote), `dm`, or activity,
    /// stored `done` and listed only when asked for: `follow` (a new Bluesky follower), `like`
    /// and `repost` (of one of the account's posts, `parent_remote_id`; `remote_url` is that post).
    pub kind: String,
    pub remote_id: String,
    /// The public link, for comments and mentions.
    pub remote_url: Option<String>,
    /// The post this one answers.
    pub parent_remote_id: Option<String>,
    /// The thread's first post.
    pub root_remote_id: Option<String>,
    /// The DM conversation.
    pub convo_id: Option<String>,
    /// Our post the thread hangs off, when it was published through SocialReins.
    pub post_id: Option<Uuid>,
    pub author: Author,
    pub text: String,
    pub received_at: DateTime<FixedOffset>,
    /// `open` or `done`.
    pub state: String,
    /// When the last reply went out.
    pub replied_at: Option<DateTime<FixedOffset>>,
    /// A Facebook or Instagram DM: when the person last read the conversation, from Meta's read
    /// `watermark`. `null` for a comment or when Meta never said (a Page subscribed before
    /// `message_reads`), so the reader shows nothing.
    pub read_by_them_at: Option<DateTime<FixedOffset>>,
    /// Replies sent from SocialReins, oldest first.
    pub replies: Vec<Reply>,
    /// A DM replying to one of the account's stories (Instagram).
    pub story_reply: bool,
    pub story_id: Option<String>,
    /// The story's media link, as Meta gave it (it expires).
    pub story_url: Option<String>,
    /// A DM that is a click on a quick reply button (Facebook, Instagram): its payload.
    pub button_payload: Option<String>,
    /// Photos, videos, stickers, files and links it carries, https only, at most 10. Meta's
    /// links expire after a while; `remote_url` keeps working.
    pub attachments: Vec<inbox::Attachment>,
    /// Facebook and Instagram comments: what was done to it from the inbox and what may still be
    /// (`POST /inbox-items/{id}/moderate`); `null` for any other item.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moderation: Option<Moderation>,
    /// YouTube comments: the video it is on, as last read (at most 7 days old); `null` for a
    /// comment on the channel itself, a video not read yet, or any other item.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<Video>,
    /// Comments and mentions: the post they sit under, for grouping by post. One of ours (`id`
    /// set) from what was published, else what the network said when the inbox first read it
    /// (Bluesky today); `null` when neither is known (a YouTube comment has `video` instead).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post: Option<PostSummary>,
    /// A reply to a comment or mention of the same account: the comment it answers, while it is still kept, with whether
    /// it was answered and liked from here, so a reply is read in its context. `null` for a comment on the post itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<ReplyTo>,
    /// Facebook and Instagram DMs: until when Meta takes a reply; `null` for any other item.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_window: Option<ReplyWindow>,
    /// Messenger and Instagram: the reactions people put on the message, one each, oldest first;
    /// empty elsewhere, since Meta sends none on a comment.
    pub reactions: Vec<Reaction>,
    /// Facebook and Instagram DMs: the emoji the account reacted to the message with, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub my_reaction: Option<String>,
    /// Whether `POST /inbox-items/{id}/reaction` applies: a person's DM on Facebook or Instagram.
    pub can_react: bool,
    /// The author's contact (`GET /contacts/{id}`).
    pub contact_id: Option<Uuid>,
    /// The contact's `number`.
    pub contact_number: Option<i64>,
    /// The contact's tags, by name.
    pub contact_tags: Vec<String>,
    /// An AI reply an automation wrote and held for review (`ai_draft_reply`), never sent by
    /// itself; `null` for none. A reply sent from SocialReins clears it, `discard_draft` does.
    pub ai_draft: Option<String>,
    /// The member it is assigned to; `null` for nobody.
    pub assigned_to: Option<Assignee>,
    /// The custom inboxes that hold it (its account is in them and it passes their filters);
    /// "All" is left out.
    pub inbox_ids: Vec<Uuid>,
    /// Only with `group=conversations`: the DM conversation this item is the latest of; `null`
    /// for a comment or mention.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Conversation>)]
    pub conversation: Option<Option<Conversation>>,
}

/// The YouTube video a comment is on.
#[derive(Serialize, ToSchema, Clone)]
pub struct Video {
    pub id: String,
    pub title: String,
    pub thumbnail_url: Option<String>,
    pub url: String,
}

/// The post a comment or mention sits under.
#[derive(Serialize, ToSchema, Clone)]
pub struct PostSummary {
    /// Our post, when it was published through SocialReins.
    pub id: Option<Uuid>,
    pub number: Option<i64>,
    /// The network's id of the post: the thread's first post.
    pub remote_id: Option<String>,
    /// Its text as published.
    pub text: String,
    /// A picture of the post, as a link (show it through `/v1/public/image`); null when there
    /// is none to show. It is the picture the network gives for the post (a video's still, a
    /// carousel's first picture), for a post published here as well: never a video file, and
    /// never an address the post's media was read from.
    pub media_url: Option<String>,
    pub posted_at: Option<DateTime<FixedOffset>>,
    /// The post on the network.
    pub url: Option<String>,
}

/// The comment a reply answers.
#[derive(Serialize, ToSchema, Clone)]
pub struct ReplyTo {
    pub id: Uuid,
    pub author_name: Option<String>,
    pub text: String,
    /// When it was first answered from here; `null` while nobody has.
    pub replied_at: Option<DateTime<FixedOffset>>,
    /// Facebook and Instagram: whether the account liked it from the inbox.
    pub liked: bool,
}

/// What was done to a Facebook or Instagram comment from the inbox, and what may be.
#[derive(Serialize, ToSchema)]
pub struct Moderation {
    pub hidden: bool,
    /// Liked as the Page (Facebook) or as the account (Instagram).
    pub liked: bool,
    /// Deleted on the platform; the item is `done` and cannot be answered.
    pub deleted: bool,
    /// Actions that work on it now: `hide` or `unhide`, `delete`, and on Facebook `like` or
    /// `unlike`. Deleting needs an owner or admin.
    pub can: Vec<String>,
}

/// How long Meta takes a reply to a DM: 24 hours after the person's last message.
#[derive(Serialize, ToSchema)]
pub struct ReplyWindow {
    /// The person's last message to the account.
    pub last_message_at: DateTime<FixedOffset>,
    /// A message goes out until then; after it only a person's reply with Meta's Human Agent
    /// feature does.
    pub closes_at: DateTime<FixedOffset>,
    /// Set only when the app holds the Human Agent feature (`META_HUMAN_AGENT`): until then a
    /// person's reply may still go out, up to 7 days after the last message. `null`: the
    /// feature is not granted, so nothing goes out after `closes_at`.
    pub human_agent_until: Option<DateTime<FixedOffset>>,
    /// Whether `closes_at` has not passed.
    pub open: bool,
}

/// A DM conversation: every `dm` item of one account and contact that the inbox holds.
#[derive(Serialize, ToSchema)]
pub struct Conversation {
    pub count: i64,
    /// How many of them are `open`.
    pub open_count: i64,
    pub first_at: DateTime<FixedOffset>,
    pub last_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct ItemPage {
    /// Newest first.
    pub items: Vec<Item>,
    /// Pass as `cursor` for the next page; `null` on the last.
    pub next_cursor: Option<Uuid>,
    /// For each post the page shows, how many items the same filters leave on it, and how many of
    /// those are unanswered. Counted over the whole post, not the page, so a group header does not
    /// shrink to what fits in one page. Empty when nothing on the page belongs to a post.
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub post_counts: HashMap<Uuid, PostCount>,
}

/// What one post holds under the filters sent.
#[derive(Serialize, ToSchema)]
pub struct PostCount {
    /// Every item on the post the filters leave.
    pub comments: i64,
    /// How many of them nobody answered yet (`replied_at IS NULL`, as `unanswered=true` reads it).
    pub unanswered: i64,
}

/// An inbox's count under the filters sent.
#[derive(Serialize, ToSchema)]
pub struct Count {
    /// How many of the inbox's items the filters leave; `state=open` answers the open badge.
    pub count: i64,
}

#[derive(Deserialize, IntoParams)]
pub struct ItemQuery {
    /// `open` or `done`; both when absent.
    pub state: Option<String>,
    /// `comment`, `mention`, `comments` (both), `dm`, `follow`, `like`, `repost`, or `activity` (the last three), within
    /// the inbox's own filters; every kind but activity when absent.
    pub kind: Option<String>,
    /// Case-insensitive search in the text and the author's name and handle, 1 to 100
    /// characters after trimming.
    pub q: Option<String>,
    /// Only items whose author's contact has this tag.
    pub tag: Option<String>,
    /// Only items assigned to `me`, to nobody (`none`) or to the member with this user id.
    pub assigned: Option<String>,
    /// Only items of this account.
    pub account_id: Option<Uuid>,
    /// Only items of this network, for example `bluesky`, `facebook`, `instagram`, `threads`,
    /// `x` or `youtube`.
    pub platform: Option<String>,
    /// Only items of any of these accounts: up to 100 account ids, comma separated.
    pub account_ids: Option<String>,
    /// Only items of any of these networks, comma separated.
    pub platforms: Option<String>,
    /// Only comments and mentions on this post of ours (`post_id` of an item).
    pub post_id: Option<Uuid>,
    /// Only items received at or after this time (RFC 3339).
    pub from: Option<DateTime<FixedOffset>>,
    /// Only items received before this time (RFC 3339).
    pub to: Option<DateTime<FixedOffset>>,
    /// `true`: only Facebook and Instagram comments hidden, and YouTube comments held for review.
    pub hidden: Option<bool>,
    /// `true`: only items nobody has replied to from SocialReins (`replied_at` is null); `false`:
    /// only items that have a reply.
    pub unanswered: Option<bool>,
    /// `next_cursor` of the previous page.
    pub cursor: Option<Uuid>,
    /// 1 to 100, default 50.
    pub limit: Option<u64>,
    /// `conversations`: the DMs of one account and contact become one row, the latest, with a
    /// `conversation` object. `state=open` keeps a conversation with any open item, `done` one
    /// with none; `q` and `tag` match any of its items, `assigned` its latest.
    pub group: Option<String>,
}

/// The narrowing a count shares with the item list: the same filters, without the paging.
#[derive(Deserialize, IntoParams)]
pub struct CountQuery {
    /// `open` or `done`; both when absent.
    pub state: Option<String>,
    /// `comment`, `mention`, `comments` (both), `dm`, `follow`, `like`, `repost`, or `activity` (the last three), within
    /// the inbox's own filters; every kind but activity when absent.
    pub kind: Option<String>,
    /// Case-insensitive search in the text and the author's name and handle, 1 to 100
    /// characters after trimming.
    pub q: Option<String>,
    /// Only items whose author's contact has this tag.
    pub tag: Option<String>,
    /// Only items assigned to `me`, to nobody (`none`) or to the member with this user id.
    pub assigned: Option<String>,
    /// Only items of this account.
    pub account_id: Option<Uuid>,
    /// Only items of this network, for example `bluesky`, `facebook`, `instagram`, `threads`,
    /// `x` or `youtube`.
    pub platform: Option<String>,
    /// Only items of any of these accounts: up to 100 account ids, comma separated.
    pub account_ids: Option<String>,
    /// Only items of any of these networks, comma separated.
    pub platforms: Option<String>,
    /// Only comments and mentions on this post of ours (`post_id` of an item).
    pub post_id: Option<Uuid>,
    /// Only items received at or after this time (RFC 3339).
    pub from: Option<DateTime<FixedOffset>>,
    /// Only items received before this time (RFC 3339).
    pub to: Option<DateTime<FixedOffset>>,
    /// `true`: only Facebook and Instagram comments hidden, and YouTube comments held for review.
    pub hidden: Option<bool>,
    /// `true`: only items nobody has replied to from SocialReins (`replied_at` is null); `false`:
    /// only items that have a reply.
    pub unanswered: Option<bool>,
}

/// The counts beside the Comments filter chips: the same scope the Comments list reads, one
/// statement, so no chip asks for a page of items.
#[derive(Serialize, ToSchema)]
pub struct CommentCounts {
    /// Every comment and mention the filters leave, whatever its reply state.
    pub all: i64,
    /// The ones nobody has replied to from SocialReins.
    pub unanswered: i64,
    /// The ones assigned to the reader.
    pub assigned_to_me: i64,
    /// The ones hidden on Facebook or Instagram, or held on YouTube.
    pub hidden: i64,
    /// `all` per network, for example `{"bluesky": 4}`.
    pub by_network: BTreeMap<String, i64>,
}

/// The filters the Comments counts share with the list: the ones that do not name a chip's own
/// number (`unanswered`, `assigned`, `hidden` and the network are the counts themselves).
#[derive(Deserialize, IntoParams)]
pub struct CommentCountsQuery {
    /// `open` or `done`; both when absent.
    pub state: Option<String>,
    /// Case-insensitive search in the text and the author's name and handle, 1 to 100
    /// characters after trimming.
    pub q: Option<String>,
    /// Only comments and mentions of any of these accounts: up to 100 account ids, comma separated.
    pub account_ids: Option<String>,
    /// Only comments and mentions on this post of ours (`post_id` of an item).
    pub post_id: Option<Uuid>,
    /// Only items received on or after this day (`YYYY-MM-DD`, in `tz`).
    pub from: Option<NaiveDate>,
    /// Only items received on or before this day (`YYYY-MM-DD`, in `tz`).
    pub to: Option<NaiveDate>,
    /// The reader's IANA zone for `from` and `to`, for example `Europe/Berlin`; UTC without it.
    pub tz: Option<String>,
}

#[derive(Deserialize, IntoParams)]
pub struct ConversationQuery {
    /// 1 to 100, default 50.
    pub limit: Option<u64>,
    /// The id of the oldest item of the previous page, for the page before it.
    pub before: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct ConversationPage {
    /// Oldest first, each with its `replies`.
    pub items: Vec<Item>,
    /// Older items are left: ask again with `before` set to the first item's id.
    pub has_more: bool,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplyInput {
    /// A public reply for comments and mentions (at most 300 graphemes), a DM in the
    /// conversation for DMs (at most 1000).
    pub text: String,
    /// For a DM: once the reply went out, every open item of its conversation is marked `done`.
    #[serde(default)]
    pub conversation: bool,
    /// Pictures on the reply (`text` is still required). A public reply on Bluesky takes up to 4
    /// (300 graphemes of text at most); a Facebook or Instagram DM takes up to 4, each sent as a
    /// message before the text; a public reply to a Facebook comment takes 1. On Facebook and
    /// Instagram a picture is a JPEG, PNG or GIF of at most 8 MB, and has no alt text. Any other
    /// reply (an Instagram comment, Threads, X, LinkedIn, YouTube, Telegram): `422
    /// images_not_supported`. More than the network takes: `422 too_many_images`.
    #[serde(default)]
    pub images: Vec<ReplyImage>,
    /// The AI suggestion `text` started from, when the person picked one (and maybe changed
    /// it). Leave it out for a reply typed by hand. It is a hint, never trusted: the reply's
    /// `origin` is decided from the suggestions kept for the item, and a hint that names none
    /// of them changes nothing about the send.
    #[serde(default)]
    pub suggestion: Option<ReplySuggestion>,
}

/// The suggestion a reply started from.
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplySuggestion {
    /// The `set_id` the suggestions call answered with the picked suggestion. Without it, the
    /// newest set kept for the item is meant.
    #[serde(default)]
    pub set_id: Option<Uuid>,
    /// The suggestion's position in that call's `suggestions`, from 0.
    pub index: u32,
}

/// A picture on a reply.
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplyImage {
    /// The `url` of a finished upload of the team (`POST /v1/uploads`). On Bluesky: a JPEG, PNG,
    /// WebP or GIF; over 1 MB it is shrunk to a JPEG that fits, except a GIF, which is refused.
    /// On Facebook and Instagram: a JPEG, PNG or GIF of at most 8 MB (WebP is refused, nothing
    /// is shrunk); Meta fetches it from brain's link.
    pub url: String,
    /// What the picture shows, for people who cannot see it: at most 1000 characters. Kept on
    /// Bluesky; Facebook and Instagram have no alt text on a message or comment, so it is ignored.
    #[serde(default)]
    pub alt: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemChange {
    /// `open` or `done`. Absent: unchanged.
    #[serde(default)]
    pub state: Option<String>,
    /// The user id of a member of the team, or `null` for nobody. Absent: unchanged.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<Uuid>)]
    pub assigned_to: Option<Option<Uuid>>,
    /// `true` drops the item's `ai_draft` (the reply an automation wrote and held).
    #[serde(default)]
    pub discard_draft: bool,
    /// For a DM: the change reaches every DM item of its conversation. Ignored for other kinds.
    #[serde(default)]
    pub conversation: bool,
}

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn forbidden() -> Response {
    reply(StatusCode::FORBIDDEN, "forbidden")
}

fn not_found() -> Response {
    reply(StatusCode::NOT_FOUND, "not_found")
}

fn inbox_json(i: inboxes::Model, account_ids: Vec<Uuid>) -> Inbox {
    Inbox {
        id: i.id,
        number: i.number,
        name: i.name,
        is_all: i.is_all,
        account_ids,
        filters: serde_json::from_value(i.filters).unwrap_or_default(),
        created_at: i.created_at,
        updated_at: i.updated_at,
        open_count: None,
        open_dm_count: None,
        open_comment_count: None,
    }
}

/// The inbox whose accounts hold its items: `None` for "All", which holds every one.
fn accounts_of(i: &inboxes::Model) -> Option<Uuid> {
    (!i.is_all).then_some(i.id)
}

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// The accounts of each of the team's inboxes, sorted.
async fn accounts_by_inbox(
    db: &impl ConnectionTrait,
    team_id: Uuid,
) -> Result<HashMap<Uuid, Vec<Uuid>>, DbErr> {
    let rows = db
        .query_all_raw(sql(
            "SELECT ia.inbox_id, ia.social_account_id FROM inbox_accounts ia \
             JOIN inboxes b ON b.id = ia.inbox_id WHERE b.team_id = $1 \
             ORDER BY ia.social_account_id",
            vec![team_id.into()],
        ))
        .await?;
    let mut out: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for r in rows {
        let (inbox, account) = (
            r.try_get("", "inbox_id")?,
            r.try_get("", "social_account_id")?,
        );
        out.entry(inbox).or_default().push(account);
    }
    Ok(out)
}

/// Makes `accounts` (checked by `checked`) the inbox's accounts.
async fn set_accounts(
    db: &impl ConnectionTrait,
    inbox: Uuid,
    accounts: &[Uuid],
) -> Result<(), DbErr> {
    db.execute_raw(sql(
        "DELETE FROM inbox_accounts WHERE inbox_id = $1",
        vec![inbox.into()],
    ))
    .await?;
    let mut values: Vec<Value> = vec![inbox.into()];
    let p = inbox::placeholders(&mut values, accounts.iter().map(|&a| a.into()));
    let insert = format!(
        "INSERT INTO inbox_accounts (inbox_id, social_account_id) \
         SELECT $1, id FROM social_accounts WHERE id IN ({p})"
    );
    db.execute_raw(sql(&insert, values)).await?;
    Ok(())
}

fn url_of(remote_id: &str) -> Option<String> {
    bluesky::post_url(remote_id)
}

/// Each contact's tags, by name.
pub(crate) async fn tags_of(
    db: &impl ConnectionTrait,
    contacts: impl IntoIterator<Item = Uuid>,
) -> Result<HashMap<Uuid, Vec<String>>, DbErr> {
    let mut values = Vec::new();
    let p = inbox::placeholders(&mut values, contacts.into_iter().map(Into::into));
    let mut tags: HashMap<Uuid, Vec<String>> = HashMap::new();
    if values.is_empty() {
        return Ok(tags);
    }
    let sql =
        format!("SELECT contact_id, tag FROM contact_tags WHERE contact_id IN ({p}) ORDER BY tag");
    let stmt = Statement::from_sql_and_values(DbBackend::Postgres, sql, values);
    for r in db.query_all_raw(stmt).await? {
        let (id, tag) = (r.try_get("", "contact_id")?, r.try_get("", "tag")?);
        tags.entry(id).or_default().push(tag);
    }
    Ok(tags)
}

/// The team's custom inboxes, each with its filters, oldest first.
async fn custom_inboxes(
    db: &impl ConnectionTrait,
    team_id: Uuid,
) -> Result<Vec<(Uuid, Filters)>, DbErr> {
    let rows = inboxes::Entity::find()
        .filter(inboxes::Column::TeamId.eq(team_id))
        .filter(inboxes::Column::IsAll.eq(false))
        .order_by_asc(inboxes::Column::CreatedAt)
        .order_by_asc(inboxes::Column::Id)
        .all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|i| {
            let f = serde_json::from_value(i.filters).unwrap_or_default();
            (i.id, f)
        })
        .collect())
}

/// For each of `items`, a column `c<n>` telling whether the n-th of `inboxes` holds it, decided
/// by `filter_sql` (ILIKE included) exactly as the inbox's list decides it.
pub fn held_sql(items: &[Uuid], inboxes: &[(Uuid, Filters)]) -> Statement {
    let mut values: Vec<Value> = Vec::new();
    let ids = inbox::placeholders(&mut values, items.iter().map(|&i| i.into()));
    let cols: String = inboxes
        .iter()
        .enumerate()
        .map(|(n, (id, f))| {
            let cond = filter_sql(Some(*id), f, &mut values);
            format!(", COALESCE(TRUE{cond}, false) AS c{n}")
        })
        .collect();
    let sql = format!("SELECT i.id{cols} FROM inbox_items i WHERE i.id IN ({ids})");
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// The custom inboxes that hold each of `items`.
async fn held_by(
    db: &impl ConnectionTrait,
    items: &[inbox_items::Model],
) -> Result<HashMap<Uuid, Vec<Uuid>>, DbErr> {
    let mut out: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    let Some(first) = items.first() else {
        return Ok(out);
    };
    let inboxes = custom_inboxes(db, first.team_id).await?;
    if inboxes.is_empty() {
        return Ok(out);
    }
    let ids: Vec<Uuid> = items.iter().map(|i| i.id).collect();
    for r in db.query_all_raw(held_sql(&ids, &inboxes)).await? {
        let mut held = Vec::new();
        for (n, (id, _)) in inboxes.iter().enumerate() {
            if r.try_get::<bool>("", &format!("c{n}"))? {
                held.push(*id);
            }
        }
        out.insert(r.try_get("", "id")?, held);
    }
    Ok(out)
}

/// The latest message each person (of the Meta DMs in `rows`) wrote to each account.
async fn last_messages(
    db: &impl ConnectionTrait,
    rows: &[inbox_items::Model],
) -> Result<HashMap<(Uuid, String), DateTime<FixedOffset>>, DbErr> {
    let meta_dm = |i: &&inbox_items::Model| {
        i.kind == "dm" && matches!(i.platform.as_str(), "facebook" | "instagram")
    };
    let dms: Vec<_> = rows.iter().filter(meta_dm).collect();
    if dms.is_empty() {
        return Ok(HashMap::new());
    }
    let latest = inbox_items::Entity::find()
        .select_only()
        .column(inbox_items::Column::SocialAccountId)
        .column(inbox_items::Column::AuthorId)
        .expr_as(
            sea_orm::sea_query::Func::max(Expr::col(inbox_items::Column::ReceivedAt)),
            "last",
        )
        .filter(inbox_items::Column::Kind.eq("dm"))
        .filter(inbox_items::Column::SocialAccountId.is_in(dms.iter().map(|i| i.social_account_id)))
        .filter(inbox_items::Column::AuthorId.is_in(dms.iter().map(|i| i.author_id.clone())))
        .group_by(inbox_items::Column::SocialAccountId)
        .group_by(inbox_items::Column::AuthorId)
        .into_tuple::<(Uuid, String, DateTime<FixedOffset>)>()
        .all(db)
        .await?;
    Ok(latest.into_iter().map(|(a, p, t)| ((a, p), t)).collect())
}

/// The videos (by id) the YouTube items in `rows` sit under, and the parent comments (by account and id) that the
/// replies among `rows` answer, on any network.
async fn thread_context(
    db: &impl ConnectionTrait,
    rows: &[inbox_items::Model],
) -> Result<(HashMap<String, Video>, HashMap<(Uuid, String), ReplyTo>), DbErr> {
    let yt: Vec<&inbox_items::Model> = rows.iter().filter(|i| i.platform == "youtube").collect();
    let ids: Vec<String> = yt.iter().filter_map(|i| i.root_remote_id.clone()).collect();
    let videos = if yt.is_empty() {
        HashMap::new()
    } else {
        db.query_all_raw(sql(
            "SELECT video_id, title, thumbnail FROM youtube_videos WHERE video_id = ANY($1)",
            vec![ids.into()],
        ))
        .await?
        .iter()
        .map(|r| {
            let id: String = r.try_get("", "video_id")?;
            let url = crate::connectors::youtube::watch_url(&id);
            let video = Video {
                id: id.clone(),
                title: r.try_get("", "title")?,
                thumbnail_url: r.try_get("", "thumbnail")?,
                url,
            };
            Ok((id, video))
        })
        .collect::<Result<_, DbErr>>()?
    };
    let replies: Vec<&inbox_items::Model> = rows
        .iter()
        .filter(|i| matches!(i.kind.as_str(), "comment" | "mention"))
        .filter(|i| i.parent_remote_id.is_some() && i.parent_remote_id != i.root_remote_id)
        .collect();
    let parents = if replies.is_empty() {
        HashMap::new()
    } else {
        inbox_items::Entity::find()
            .filter(
                inbox_items::Column::SocialAccountId
                    .is_in(replies.iter().map(|i| i.social_account_id)),
            )
            .filter(
                inbox_items::Column::RemoteId
                    .is_in(replies.iter().filter_map(|i| i.parent_remote_id.clone())),
            )
            .filter(inbox_items::Column::Kind.is_in(["comment", "mention"]))
            .all(db)
            .await?
            .into_iter()
            .map(|p| {
                let to = ReplyTo {
                    id: p.id,
                    author_name: p.author_name.or(p.author_handle),
                    text: p.text,
                    replied_at: p.replied_at,
                    liked: p.moderation["liked"].as_bool() == Some(true),
                };
                ((p.social_account_id, p.remote_id), to)
            })
            .collect()
    };
    Ok((videos, parents))
}

/// The posts the comments and mentions in `rows` sit under: ours by `post_id` (with this
/// account's published link and time), else the cached `inbox_posts` row of the thread's first
/// post. Two reads for the whole page; no network call.
///
/// A post's picture is the one its network gave (`inbox_posts.media_url`, read once by the inbox
/// sync), for ours as well, as brain's own kept copy of it once the sync made one
/// (`kept_pictures.url`, a `/pictures/` link that does not expire). `posts.media` and `posts.cover` hold the addresses the files were
/// read from at publish time (a share link to a video file, a signed link that expires, an upload
/// brain deletes once the post settles), and brain keeps no copy of its own, so none of them is a
/// picture to show later. One of ours the network gave no picture for has none.
async fn post_context(
    db: &impl ConnectionTrait,
    rows: &[inbox_items::Model],
) -> Result<
    (
        HashMap<(Uuid, Uuid), PostSummary>,
        HashMap<(Uuid, String), PostSummary>,
    ),
    DbErr,
> {
    let root = |i: &inbox_items::Model| {
        i.root_remote_id
            .clone()
            .unwrap_or_else(|| i.remote_id.clone())
    };
    let talk: Vec<&inbox_items::Model> = rows
        .iter()
        .filter(|i| i.kind == "comment" || i.kind == "mention")
        .collect();
    let mut by_root = HashMap::new();
    // What the network showed for each post, ours included: (account, post) to its picture.
    let mut pictures: HashMap<(Uuid, String), String> = HashMap::new();
    if !talk.is_empty() {
        let accounts: Vec<Uuid> = talk.iter().map(|i| i.social_account_id).collect();
        let roots: Vec<String> = talk.iter().map(|i| root(i)).collect();
        // Brain's own copy of the picture (`pictures.rs`) when it has one: the network's link
        // is signed and dies in days, the copy does not.
        let found = db
            .query_all_raw(sql(
                "SELECT p.social_account_id, p.remote_id, p.text, \
                 COALESCE(k.url, p.media_url) AS media_url, p.url, p.posted_at \
                 FROM inbox_posts p LEFT JOIN kept_pictures k \
                   ON k.social_account_id = p.social_account_id AND k.kind = 'post' \
                   AND k.remote_id = p.remote_id \
                 WHERE p.social_account_id = ANY($1) AND p.remote_id = ANY($2)",
                vec![accounts.into(), roots.into()],
            ))
            .await?;
        for r in found {
            let account: Uuid = r.try_get("", "social_account_id")?;
            let remote: String = r.try_get("", "remote_id")?;
            let summary = PostSummary {
                id: None,
                number: None,
                remote_id: Some(remote.clone()),
                text: r.try_get("", "text")?,
                media_url: r.try_get("", "media_url")?,
                posted_at: r.try_get("", "posted_at")?,
                url: r.try_get("", "url")?,
            };
            if let Some(picture) = &summary.media_url {
                pictures.insert((account, remote.clone()), picture.clone());
            }
            // A read that failed, or a post with nothing to show: the item keeps what it had
            // before the caption existed rather than an empty post over it.
            if summary.text.is_empty() && summary.media_url.is_none() && summary.url.is_none() {
                continue;
            }
            by_root.insert((account, remote), summary);
        }
    }
    let ours: Vec<&inbox_items::Model> = talk
        .iter()
        .copied()
        .filter(|i| i.post_id.is_some())
        .collect();
    let mut by_post = HashMap::new();
    if !ours.is_empty() {
        let posts: Vec<Uuid> = ours.iter().filter_map(|i| i.post_id).collect();
        let accounts: Vec<Uuid> = ours.iter().map(|i| i.social_account_id).collect();
        let found = db
            .query_all_raw(sql(
                "SELECT p.id, p.number, p.body, p.published_at, \
                 t.social_account_id, t.remote_id, t.remote_url, t.published_at AS target_at \
                 FROM posts p JOIN post_targets t ON t.post_id = p.id \
                 WHERE p.id = ANY($1) AND t.social_account_id = ANY($2)",
                vec![posts.into(), accounts.into()],
            ))
            .await?;
        for r in found {
            let id: Uuid = r.try_get("", "id")?;
            let account: Uuid = r.try_get("", "social_account_id")?;
            let at: Option<DateTime<FixedOffset>> = r.try_get("", "target_at")?;
            let remote_id: Option<String> = r.try_get("", "remote_id")?;
            // By the id its comments name, the one the sync read it by (a Reel's comments name
            // its post while its target keeps the video's id).
            let picture = ours
                .iter()
                .filter(|i| i.post_id == Some(id) && i.social_account_id == account)
                .find_map(|i| pictures.get(&(account, root(i))).cloned());
            let summary = PostSummary {
                id: Some(id),
                number: r.try_get("", "number")?,
                remote_id,
                text: r.try_get("", "body")?,
                media_url: picture,
                posted_at: at.or(r.try_get("", "published_at")?),
                url: r.try_get("", "remote_url")?,
            };
            by_post.insert((account, id), summary);
        }
    }
    Ok((by_post, by_root))
}

pub(crate) async fn items_json(
    db: &impl ConnectionTrait,
    rows: Vec<inbox_items::Model>,
    human_agent: bool,
) -> Result<Vec<Item>, DbErr> {
    let mut held = held_by(db, &rows).await?;
    let last = last_messages(db, &rows).await?;
    let (videos, parents) = thread_context(db, &rows).await?;
    let (by_post, by_root) = post_context(db, &rows).await?;
    let tags = tags_of(db, rows.iter().filter_map(|i| i.contact_id)).await?;
    let contacts =
        numbered::numbers(db, "contacts", rows.iter().filter_map(|i| i.contact_id)).await?;
    let names: HashMap<Uuid, String> = users::Entity::find()
        .filter(users::Column::Id.is_in(rows.iter().filter_map(|i| i.assigned_to)))
        .all(db)
        .await?
        .into_iter()
        .map(|u| (u.id, u.name))
        .collect();
    let replies = inbox_replies::Entity::find()
        .filter(inbox_replies::Column::InboxItemId.is_in(rows.iter().map(|i| i.id)))
        .order_by_asc(inbox_replies::Column::CreatedAt)
        .order_by_asc(inbox_replies::Column::Id)
        .all(db)
        .await?;
    let reactions = inbox_reactions::Entity::find()
        .filter(inbox_reactions::Column::InboxItemId.is_in(rows.iter().map(|i| i.id)))
        .order_by_asc(inbox_reactions::Column::ReactedAt)
        .order_by_asc(inbox_reactions::Column::Id)
        .all(db)
        .await?;
    let mut by_reaction: HashMap<Uuid, Vec<Reaction>> = HashMap::new();
    for r in reactions {
        by_reaction
            .entry(r.inbox_item_id)
            .or_default()
            .push(Reaction {
                name: r.author_name,
                handle: r.author_handle,
                emoji: if r.emoji.is_empty() {
                    r.reaction
                } else {
                    r.emoji
                },
                reacted_at: r.reacted_at,
            });
    }
    let mut by_item: HashMap<Uuid, Vec<Reply>> = HashMap::new();
    for r in replies {
        by_item.entry(r.inbox_item_id).or_default().push(Reply {
            id: r.id,
            remote_url: r.remote_id.as_deref().and_then(url_of),
            kind: r.kind,
            text: r.text,
            remote_id: r.remote_id,
            sent_by: r.sent_by,
            automation_id: r.automation_id,
            created_at: r.created_at,
            elsewhere: r.elsewhere,
            origin: r.origin,
            edit_ratio: r.edit_ratio,
        });
    }
    let now = chrono::Utc::now();
    Ok(rows
        .into_iter()
        .map(|i| Item {
            moderation: matches!(i.platform.as_str(), "facebook" | "instagram" | "youtube")
                .then(|| i.kind == "comment")
                .filter(|comment| *comment)
                .map(|_| {
                    let flag = |k: &str| i.moderation[k].as_bool() == Some(true);
                    let youtube = i.platform == "youtube";
                    Moderation {
                        // A YouTube comment is hidden while held for review, deleted once rejected.
                        hidden: flag(if youtube { "held" } else { "hidden" }),
                        liked: flag("liked"),
                        deleted: flag(if youtube { "rejected" } else { "deleted" }),
                        can: if youtube {
                            crate::youtube_inbox::moderations(&i)
                        } else {
                            meta_inbox::moderations(&i)
                        }
                        .into_iter()
                        .map(String::from)
                        .collect(),
                    }
                }),
            video: i
                .root_remote_id
                .as_ref()
                .and_then(|v| videos.get(v))
                .cloned(),
            post: match i.post_id {
                Some(p) => by_post.get(&(i.social_account_id, p)).cloned(),
                None => {
                    let root = i
                        .root_remote_id
                        .clone()
                        .unwrap_or_else(|| i.remote_id.clone());
                    by_root.get(&(i.social_account_id, root)).cloned()
                }
            },
            reply_to: i
                .parent_remote_id
                .as_ref()
                .filter(|_| i.parent_remote_id != i.root_remote_id)
                .and_then(|p| parents.get(&(i.social_account_id, p.clone())))
                .cloned(),
            reply_window: last
                .get(&(i.social_account_id, i.author_id.clone()))
                .map(|t| {
                    let w = meta_inbox::window(*t, human_agent);
                    ReplyWindow {
                        last_message_at: *t,
                        open: w.closes_at > now,
                        closes_at: w.closes_at,
                        human_agent_until: w.human_agent_until,
                    }
                })
                .filter(|_| i.kind == "dm"),
            inbox_ids: held.remove(&i.id).unwrap_or_default(),
            replies: by_item.remove(&i.id).unwrap_or_default(),
            reactions: by_reaction.remove(&i.id).unwrap_or_default(),
            my_reaction: meta_inbox::my_reaction(&i),
            can_react: meta_inbox::reactable(&i),
            id: i.id,
            number: i.number,
            social_account_id: i.social_account_id,
            remote_url: meta_inbox::instagram_comment_link(&i)
                .or(i.permalink)
                .or_else(|| url_of(&i.remote_id)),
            platform: i.platform,
            kind: i.kind,
            remote_id: i.remote_id,
            parent_remote_id: i.parent_remote_id,
            root_remote_id: i.root_remote_id,
            convo_id: i.convo_id,
            post_id: i.post_id,
            author: Author {
                id: i.author_id,
                handle: i.author_handle,
                name: i.author_name,
                avatar_url: i.author_avatar,
            },
            text: i.text,
            received_at: i.received_at,
            state: i.state,
            replied_at: i.replied_at,
            read_by_them_at: i.read_by_them_at,
            story_reply: i.story_reply,
            story_id: i.story_id,
            story_url: i.story_url,
            button_payload: i.button_payload,
            attachments: serde_json::from_value(i.attachments).unwrap_or_default(),
            contact_tags: i
                .contact_id
                .and_then(|c| tags.get(&c).cloned())
                .unwrap_or_default(),
            ai_draft: i.ai_draft,
            contact_id: i.contact_id,
            contact_number: i.contact_id.and_then(|c| contacts.get(&c).copied()),
            assigned_to: i.assigned_to.and_then(|id| {
                let name = names.get(&id)?.clone();
                Some(Assignee { id, name })
            }),
            conversation: None,
        })
        .collect())
}

async fn item_json(
    db: &impl ConnectionTrait,
    i: inbox_items::Model,
    human_agent: bool,
) -> Result<Item, DbErr> {
    let mut list = items_json(db, vec![i], human_agent).await?;
    list.pop()
        .ok_or_else(|| DbErr::RecordNotFound("item vanished".into()))
}

async fn find_inbox(
    db: &impl ConnectionTrait,
    team_id: Uuid,
    id: Uuid,
) -> Result<Option<inboxes::Model>, DbErr> {
    inboxes::Entity::find_by_id(id)
        .filter(inboxes::Column::TeamId.eq(team_id))
        .one(db)
        .await
}

async fn find_item(
    db: &impl ConnectionTrait,
    team_id: Uuid,
    id: Uuid,
) -> Result<Option<inbox_items::Model>, DbErr> {
    inbox_items::Entity::find_by_id(id)
        .filter(inbox_items::Column::TeamId.eq(team_id))
        .one(db)
        .await
}

/// The items of `item`'s conversation: every DM of its account and contact, or `item` alone when
/// it is no DM or has no contact.
fn conversation_of(item: &inbox_items::Model) -> sea_orm::Condition {
    let own = sea_orm::Condition::all().add(inbox_items::Column::TeamId.eq(item.team_id));
    match item.contact_id {
        Some(contact) if item.kind == "dm" => own
            .add(inbox_items::Column::Kind.eq("dm"))
            .add(inbox_items::Column::SocialAccountId.eq(item.social_account_id))
            .add(inbox_items::Column::ContactId.eq(contact)),
        _ => own.add(inbox_items::Column::Id.eq(item.id)),
    }
}

/// A checked inbox input.
struct Checked {
    name: String,
    /// Sorted, no repeats.
    account_ids: Vec<Uuid>,
    filters: Filters,
}

/// The input, checked; `Err` holds the 422 reply (`invalid_name`, `invalid_accounts` for none,
/// over 100, or one that is not the team's or has no inbox, `invalid_filters`).
async fn checked(
    db: &impl ConnectionTrait,
    team_id: Uuid,
    input: InboxInput,
) -> Result<Result<Checked, Response>, DbErr> {
    let refuse = |code| Ok(Err(reply(StatusCode::UNPROCESSABLE_ENTITY, code)));
    let Some(name) = team::name(&input.name) else {
        return refuse("invalid_name");
    };
    let filters = match input.filters.checked() {
        Ok(f) => f,
        Err(code) => return refuse(code),
    };
    let mut account_ids = input.account_ids;
    account_ids.sort();
    account_ids.dedup();
    if account_ids.is_empty() || account_ids.len() > inbox::MAX_INBOX_ACCOUNTS {
        return refuse("invalid_accounts");
    }
    let found = social_accounts::Entity::find()
        .filter(social_accounts::Column::TeamId.eq(team_id))
        .filter(social_accounts::Column::Id.is_in(account_ids.iter().copied()))
        // A LinkedIn Page, not a personal profile (nothing can be read from one).
        .filter(
            sea_orm::Condition::any()
                .add(social_accounts::Column::Provider.is_in(inbox::INBOX_PLATFORMS))
                .add(sea_orm::sea_query::Expr::cust(
                    "provider = 'linkedin' AND meta->>'organization' LIKE 'urn:li:organization:%'",
                )),
        )
        .count(db)
        .await?;
    if found != account_ids.len() as u64 {
        return refuse("invalid_accounts");
    }
    Ok(Ok(Checked {
        name,
        account_ids,
        filters,
    }))
}

/// Each inbox's `open_count`, in one query that reads the team's open items once. Each inbox is
/// its `accounts_of` and its filters.
pub fn open_counts_sql(team_id: Uuid, inboxes: &[(Option<Uuid>, Filters)]) -> Statement {
    let mut values: Vec<Value> = vec![team_id.into()];
    let counts: Vec<String> = inboxes
        .iter()
        .enumerate()
        .map(|(n, (accounts, f))| {
            let held = filter_sql(*accounts, f, &mut values);
            format!(
                "COUNT(*) FILTER (WHERE TRUE{held}) AS c{n}, \
                 COUNT(*) FILTER (WHERE i.kind = 'dm'{held}) AS d{n}, \
                 COUNT(*) FILTER (WHERE i.kind IN ('comment', 'mention'){held}) AS m{n}"
            )
        })
        .collect();
    let sql = format!(
        "SELECT {} FROM inbox_items i WHERE i.team_id = $1 AND i.state = 'open' \
         AND i.kind NOT IN ('follow', 'like', 'repost')",
        if counts.is_empty() {
            "1".into()
        } else {
            counts.join(", ")
        }
    );
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// The team's inboxes, "All" first, then oldest first, each with its `account_ids` and
/// `open_count`. Makes "All" when it is missing.
#[utoipa::path(get, path = "/inboxes", tag = "inbox",
    responses((status = 200, body = [Inbox]), (status = 401, body = Error)))]
async fn list(State(app): State<AppState>, t: InTeam) -> Response {
    let found = async {
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            // `WHERE NOT EXISTS`: a proposed row takes a number from the identity, kept or not.
            "INSERT INTO inboxes (id, team_id, name, is_all) SELECT $1, $2, 'All', true \
             WHERE NOT EXISTS (SELECT 1 FROM inboxes WHERE team_id = $2 AND is_all) \
             ON CONFLICT (team_id) WHERE is_all DO NOTHING",
            [Uuid::now_v7().into(), t.team.id.into()],
        );
        app.db.execute_raw(stmt).await?;
        let rows = inboxes::Entity::find()
            .filter(inboxes::Column::TeamId.eq(t.team.id))
            .order_by_desc(inboxes::Column::IsAll)
            .order_by_asc(inboxes::Column::CreatedAt)
            .order_by_asc(inboxes::Column::Id)
            .all(&app.db)
            .await?;
        let mut accounts = accounts_by_inbox(&app.db, t.team.id).await?;
        let filtered: Vec<(Option<Uuid>, Filters)> = rows
            .iter()
            .map(|i| {
                let f = serde_json::from_value(i.filters.clone()).unwrap_or_default();
                (accounts_of(i), f)
            })
            .collect();
        let list: Vec<Inbox> = rows
            .into_iter()
            .map(|i| {
                let ids = accounts.remove(&i.id).unwrap_or_default();
                inbox_json(i, ids)
            })
            .collect();
        let counts = app
            .db
            .query_one_raw(open_counts_sql(t.team.id, &filtered))
            .await?;
        list.into_iter()
            .enumerate()
            .map(|(n, i)| {
                let get = |col: &str| match &counts {
                    Some(r) => r.try_get("", &format!("{col}{n}")),
                    None => Ok(0),
                };
                Ok(Inbox {
                    open_count: Some(get("c")?),
                    open_dm_count: Some(get("d")?),
                    open_comment_count: Some(get("m")?),
                    ..i
                })
            })
            .collect::<Result<Vec<_>, DbErr>>()
    };
    match found.await {
        Ok(list) => Json(list).into_response(),
        Err(e) => internal(e, "inbox list"),
    }
}

/// Creates an inbox of 1 to 100 of the team's Bluesky, Facebook and Instagram accounts. Owners
/// and admins; at most 50 per team ("All" included), and with billing on at most the plan's
/// `inboxes` besides "All" (`402 plan_limit`).
#[utoipa::path(post, path = "/inboxes", tag = "inbox", request_body = InboxInput,
    responses((status = 201, body = Inbox), (status = 401, body = Error),
        (status = 402, body = Error), (status = 403, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
async fn create(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(input): Body<InboxInput>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    let made = async {
        let c = match checked(&app.db, t.team.id, input).await? {
            Ok(v) => v,
            Err(res) => return Ok(Err(res)),
        };
        let txn = app.db.begin().await?;
        // The team row lock keeps concurrent creates under the caps.
        txn.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT 1 FROM teams WHERE id = $1 FOR NO KEY UPDATE",
            [t.team.id.into()],
        ))
        .await?;
        let all = inboxes::Entity::find().filter(inboxes::Column::TeamId.eq(t.team.id));
        let custom = all.clone().filter(inboxes::Column::IsAll.eq(false));
        let limits = billing::limits_of(app.billing_enabled, &txn, t.team.id).await?;
        if let Some(max) = limits.inboxes {
            if custom.count(&txn).await? as i64 >= max {
                return Ok(Err(plan_limit(Limit::Inboxes)));
            }
        }
        if all.count(&txn).await? >= MAX_INBOXES {
            return Ok(Err(reply(StatusCode::CONFLICT, "too_many_inboxes")));
        }
        let row = inboxes::ActiveModel {
            id: Set(Uuid::now_v7()),
            team_id: Set(t.team.id),
            name: Set(c.name),
            is_all: Set(false),
            filters: Set(serde_json::json!(c.filters)),
            ..Default::default()
        };
        let made = inboxes::Entity::insert(row)
            .exec_with_returning(&txn)
            .await?;
        set_accounts(&txn, made.id, &c.account_ids).await?;
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(inbox_json(made, c.account_ids)))
    };
    match made.await {
        Ok(Ok(i)) => (StatusCode::CREATED, Json(i)).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "inbox insert"),
    }
}

/// Replaces an inbox's name, accounts and filters. Owners and admins; "All" is `409 all_inbox`.
#[utoipa::path(put, path = "/inboxes/{id}", tag = "inbox", request_body = InboxInput,
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Inbox), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
async fn update(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    InboxId(id): InboxId,
    Body(input): Body<InboxInput>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    let saved = async {
        let Some(found) = find_inbox(&app.db, t.team.id, id).await? else {
            return Ok(Err(not_found()));
        };
        if found.is_all {
            return Ok(Err(reply(StatusCode::CONFLICT, "all_inbox")));
        }
        let c = match checked(&app.db, t.team.id, input).await? {
            Ok(v) => v,
            Err(res) => return Ok(Err(res)),
        };
        let row = inboxes::ActiveModel {
            id: Set(id),
            name: Set(c.name),
            filters: Set(serde_json::json!(c.filters)),
            updated_at: Set(Utc::now().fixed_offset()),
            ..Default::default()
        };
        let txn = app.db.begin().await?;
        let saved = inboxes::Entity::update(row).exec(&txn).await?;
        set_accounts(&txn, id, &c.account_ids).await?;
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(inbox_json(saved, c.account_ids)))
    };
    match saved.await {
        Ok(Ok(i)) => Json(i).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "inbox update"),
    }
}

/// Deletes an inbox (its items stay, in the other inboxes). Owners and admins; "All" is
/// `409 not_deletable`.
#[utoipa::path(delete, path = "/inboxes/{id}", tag = "inbox", params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error), (status = 409, body = Error)))]
async fn destroy(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    InboxId(id): InboxId,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    let found = match find_inbox(&app.db, t.team.id, id).await {
        Ok(Some(i)) => i,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox read"),
    };
    if found.is_all {
        return reply(StatusCode::CONFLICT, "not_deletable");
    }
    match inboxes::Entity::delete_by_id(id).exec(&app.db).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => internal(e, "inbox delete"),
    }
}

/// What narrows one page of items beyond the inbox's filters.
#[derive(Default)]
pub struct Narrow<'a> {
    pub state: Option<&'a str>,
    pub kind: Option<&'a str>,
    /// Searched in the text and the author's name and handle.
    pub q: Option<&'a str>,
    /// A tag of the author's contact.
    pub tag: Option<&'a str>,
    /// Assigned to this member, or (`Some(None)`) to nobody.
    pub assigned: Option<Option<Uuid>>,
    /// Of this account.
    pub account: Option<Uuid>,
    /// Of this network.
    pub platform: Option<&'a str>,
    /// Of any of these accounts (besides `account`).
    pub accounts: &'a [Uuid],
    /// Of any of these networks (besides `platform`).
    pub platforms: &'a [String],
    /// Under this post of ours.
    pub post: Option<Uuid>,
    /// Received at or after, and before.
    pub from: Option<DateTime<FixedOffset>>,
    pub to: Option<DateTime<FixedOffset>>,
    /// Hidden on Facebook or Instagram, held on YouTube.
    pub hidden: bool,
    /// `Some(true)`: not replied to from SocialReins; `Some(false)`: replied to.
    pub unanswered: Option<bool>,
    pub cursor: Option<Uuid>,
}

/// The two halves of a `WHERE` over `inbox_items i`, written for the alias `i`: `scope`, what an
/// item must be to be in the inbox at all (its accounts and filters, the kind, account, network
/// and tag asked for), then `rest`, what narrows the rows a caller lists (`state`, `q`,
/// `assigned`, `cursor`). `hit` is what a search matches, `TRUE` when there is none; the
/// grouped page reads it per conversation. `values` already holds what came before, `$1` the
/// team. The item pages and the count are narrowed here, so they cannot disagree.
fn narrow_sql(
    accounts_of: Option<Uuid>,
    filters: &Filters,
    n: &Narrow<'_>,
    values: &mut Vec<Value>,
    grouped: bool,
) -> (String, String, String) {
    let Narrow {
        state,
        kind,
        q,
        tag,
        assigned,
        account,
        platform,
        accounts,
        platforms,
        post,
        from,
        to,
        hidden,
        unanswered,
        cursor,
    } = *n;
    let mut scope = filter_sql(accounts_of, filters, values);
    let mut rest = String::new();
    let mut hit = String::from("TRUE");
    if kind == Some("activity") {
        scope += " AND i.kind IN ('follow', 'like', 'repost')";
    } else if kind == Some("comments") {
        scope += " AND i.kind IN ('comment', 'mention')";
    } else if let Some(kind) = kind {
        values.push(kind.to_owned().into());
        scope += &format!(" AND i.kind = ${}", values.len());
    } else {
        scope += inbox::NOT_ACTIVITY;
    }
    if let Some(account) = account {
        values.push(account.into());
        scope += &format!(" AND i.social_account_id = ${}", values.len());
    }
    if let Some(platform) = platform {
        values.push(platform.to_owned().into());
        scope += &format!(" AND i.platform = ${}", values.len());
    }
    if !accounts.is_empty() {
        let p = inbox::placeholders(values, accounts.iter().map(|a| (*a).into()));
        scope += &format!(" AND i.social_account_id IN ({p})");
    }
    if !platforms.is_empty() {
        let p = inbox::placeholders(values, platforms.iter().map(|x| x.clone().into()));
        scope += &format!(" AND i.platform IN ({p})");
    }
    if let Some(post) = post {
        values.push(post.into());
        scope += &format!(" AND i.post_id = ${}", values.len());
    }
    if let Some(from) = from {
        values.push(from.into());
        scope += &format!(" AND i.received_at >= ${}", values.len());
    }
    if let Some(to) = to {
        values.push(to.into());
        scope += &format!(" AND i.received_at < ${}", values.len());
    }
    if hidden {
        scope += " AND (i.moderation->>'hidden' = 'true' OR i.moderation->>'held' = 'true')";
    }
    match unanswered {
        Some(true) => scope += " AND i.replied_at IS NULL",
        Some(false) => scope += " AND i.replied_at IS NOT NULL",
        None => {}
    }
    if let Some(tag) = tag {
        values.push(tag.to_owned().into());
        scope += &format!(
            " AND EXISTS (SELECT 1 FROM contact_tags ct WHERE ct.contact_id = i.contact_id \
             AND ct.tag = ${})",
            values.len()
        );
    }
    match state {
        Some("open") if grouped => rest += " AND i.conv_open > 0",
        Some(_) if grouped => rest += " AND i.conv_open = 0",
        Some(state) => {
            values.push(state.to_owned().into());
            rest += &format!(" AND i.state = ${}", values.len());
        }
        None => {}
    }
    if let Some(q) = q {
        values.push(format!("%{}%", inbox::escape_like(q)).into());
        let p = values.len();
        hit = format!(
            "(i.text ILIKE ${p} OR i.author_name ILIKE ${p} OR i.author_handle ILIKE ${p})"
        );
        rest += &if grouped {
            " AND i.conv_hit".to_owned()
        } else {
            format!(" AND {hit}")
        };
    }
    match assigned {
        Some(Some(user)) => {
            values.push(user.into());
            rest += &format!(" AND i.assigned_to = ${}", values.len());
        }
        Some(None) => rest += " AND i.assigned_to IS NULL",
        None => {}
    }
    if let Some(c) = cursor {
        values.push(c.into());
        let n = values.len();
        rest += &format!(
            " AND (i.received_at, i.id) < \
             (SELECT c.received_at, c.id FROM inbox_items c WHERE c.id = ${n} AND c.team_id = $1)"
        );
    }
    (scope, rest, hit)
}

/// The count of an inbox's items under the narrowing its list takes: one statement, the same
/// `WHERE`, without the paging. `state` absent counts open and done alike, so the caller that
/// wants the open badge asks for `state=open`.
pub fn count_sql(
    team_id: Uuid,
    accounts_of: Option<Uuid>,
    filters: &Filters,
    n: &Narrow<'_>,
) -> Statement {
    let mut values: Vec<Value> = vec![team_id.into()];
    let (scope, rest, _) = narrow_sql(accounts_of, filters, n, &mut values, false);
    let sql = format!("SELECT COUNT(*) FROM inbox_items i WHERE i.team_id = $1{scope}{rest}");
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// The Comments chips' numbers in one statement over the same scope the Comments list reads:
/// `all`, `unanswered`, `assigned_to_me`, `hidden`, and `all` per network. The filters a chip
/// counts are left out of the `WHERE`, so each number is the length of the list its chip opens.
fn comment_counts_sql(team_id: Uuid, me: Uuid, n: &Narrow<'_>) -> Statement {
    let mut values: Vec<Value> = vec![team_id.into()];
    let (scope, rest, _) = narrow_sql(None, &Filters::default(), n, &mut values, false);
    values.push(me.into());
    let me = values.len();
    let sql = format!(
        "SELECT COALESCE(SUM(c.total), 0)::bigint AS total, \
         COALESCE(SUM(c.unanswered), 0)::bigint AS unanswered, \
         COALESCE(SUM(c.assigned_to_me), 0)::bigint AS assigned_to_me, \
         COALESCE(SUM(c.hidden), 0)::bigint AS hidden, \
         COALESCE(jsonb_object_agg(c.platform, c.total), '{{}}'::jsonb) AS by_network \
         FROM (SELECT i.platform, COUNT(*) AS total, \
               COUNT(*) FILTER (WHERE i.replied_at IS NULL) AS unanswered, \
               COUNT(*) FILTER (WHERE i.assigned_to = ${me}) AS assigned_to_me, \
               COUNT(*) FILTER (WHERE i.moderation->>'hidden' = 'true' \
                 OR i.moderation->>'held' = 'true') AS hidden \
               FROM inbox_items i WHERE i.team_id = $1{scope}{rest} \
               GROUP BY i.platform) c"
    );
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// The start of `day` in `tz`, as an instant.
fn day_start(day: NaiveDate, tz: Tz) -> DateTime<Utc> {
    let local = day.and_hms_opt(0, 0, 0).expect("midnight is a time");
    tz.from_local_datetime(&local)
        .earliest()
        .or_else(|| {
            tz.from_local_datetime(&(local + chrono::Duration::hours(1)))
                .earliest()
        })
        .map(|at| at.to_utc())
        .unwrap_or_else(|| Utc.from_utc_datetime(&local))
}

/// The SQL for one page of an inbox's items, newest first; fetches `limit + 1` rows to tell
/// whether another page follows. Follows only when `kind` asks for them.
///
/// `grouped`: one row per DM conversation (the `dm` items of one account and contact), its
/// latest item, with `conv_count`, `conv_open` and `conv_first` over the items in the inbox's
/// scope; every other item is a group of its own. `state`, `q` and `assigned` then narrow the
/// groups, not the items.
pub fn items_sql(
    team_id: Uuid,
    accounts_of: Option<Uuid>,
    filters: &Filters,
    n: &Narrow<'_>,
    limit: u64,
    grouped: bool,
) -> Statement {
    let mut values: Vec<Value> = vec![team_id.into()];
    let state = n.state;
    let (scope, rest, hit) = narrow_sql(accounts_of, filters, n, &mut values, grouped);
    values.push(((limit + 1) as i64).into());
    let n = values.len();
    if grouped {
        return Statement::from_sql_and_values(
            DbBackend::Postgres,
            grouped_sql(&scope, &rest, &hit, n, state),
            values,
        );
    }
    let sql = format!(
        "SELECT i.* FROM inbox_items i WHERE i.team_id = $1{scope}{rest} \
         ORDER BY i.received_at DESC, i.id DESC LIMIT ${n}"
    );
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// How many items the filters leave on each of `posts`, and how many of them are unanswered. The
/// same scope and narrowing as the list, without its paging, grouped by post.
fn post_counts_sql(
    team_id: Uuid,
    accounts_of: Option<Uuid>,
    filters: &Filters,
    n: &Narrow<'_>,
    posts: &[Uuid],
) -> Statement {
    let mut values: Vec<Value> = vec![team_id.into()];
    let (scope, rest, _) = narrow_sql(accounts_of, filters, n, &mut values, false);
    let p = inbox::placeholders(&mut values, posts.iter().map(|id| (*id).into()));
    let sql = format!(
        "SELECT i.post_id, count(*) AS comments, \
         count(*) FILTER (WHERE i.replied_at IS NULL) AS unanswered \
         FROM inbox_items i WHERE i.team_id = $1{scope}{rest} AND i.post_id IN ({p}) \
         GROUP BY i.post_id"
    );
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// `scope` (written for the alias `i`) for another alias of `inbox_items`.
fn scope_as(scope: &str, alias: &str) -> String {
    scope
        .replace(" i.", &format!(" {alias}."))
        .replace("(i.", &format!("({alias}."))
}

/// The grouped page: two arms, each ordered and cut at `$limit` on its own so Postgres reads the
/// newest items first and stops once a page is found, not the team's whole inbox (a window over
/// every item was 1.1 s at 400,000 items, on every load and every 30 s refresh).
/// - singles: every item that is not a DM from a known contact is a group of its own;
/// - conversations: the DMs of one account and contact. The head is the newest DM of the scope
///   that no newer DM of the scope follows (one probe of `inbox_items_conversation_idx`), and
///   `conv_*` are counted over that conversation's items in the scope for the page's heads only.
///   For `state` `open` the conversations are found from the open DMs (a conversation is open
///   when one of its items is), so the work follows the open conversations, not the whole history
///   (a team with very many open conversations still reads them all, as the old query did).
///   Otherwise, for a search (`hit` is not `TRUE`), a head must also have a DM of its
///   conversation that matches (which `rest` demands anyway through `conv_hit`): Postgres can
///   then find the few conversations that match through the trigram indexes on `text`,
///   `author_name` and `author_handle`, or probe a conversation at a time when most match. A
///   search among open conversations is left as it was: its work already follows the open ones.
///
/// `state`, `q` and `assigned` (`rest`) narrow the groups after their `conv_*` are known.
fn grouped_sql(scope: &str, rest: &str, hit: &str, limit: usize, state: Option<&str>) -> String {
    let (h, n, o) = (
        scope_as(scope, "h"),
        scope_as(scope, "n"),
        scope_as(scope, "o"),
    );
    let single = "NOT (i.kind = 'dm' AND i.contact_id IS NOT NULL)";
    // A single is open or done by its own state: said plainly, so the open index can serve it.
    let single_state = match state {
        Some("open") => " AND i.state = 'open'",
        Some(_) => " AND i.state <> 'open'",
        None => "",
    };
    let count = format!(
        "SELECT count(*) AS conv_count, \
         count(*) FILTER (WHERE i.state = 'open') AS conv_open, \
         min(i.received_at) AS conv_first, bool_or({hit}) AS conv_hit \
         FROM inbox_items i WHERE i.team_id = $1{scope} AND i.kind = 'dm' \
         AND i.contact_id = h.contact_id AND i.social_account_id = h.social_account_id"
    );
    let heads = if state == Some("open") {
        format!(
            "FROM (SELECT DISTINCT o.social_account_id, o.contact_id FROM inbox_items o \
             WHERE o.team_id = $1{o} AND o.kind = 'dm' AND o.contact_id IS NOT NULL \
             AND o.state = 'open') k \
             CROSS JOIN LATERAL (SELECT h.* FROM inbox_items h WHERE h.team_id = $1{h} \
               AND h.kind = 'dm' AND h.contact_id = k.contact_id \
               AND h.social_account_id = k.social_account_id \
               ORDER BY h.received_at DESC, h.id DESC LIMIT 1) h \
             CROSS JOIN LATERAL ({count}) c"
        )
    } else {
        // A search: the head's conversation must have a DM in scope that matches, which `rest`
        // demands anyway through `conv_hit`. Said here too, Postgres can start from the few
        // matches (the trigram indexes) instead of every conversation.
        let matching = if hit == "TRUE" {
            String::new()
        } else {
            format!(
                " AND EXISTS (SELECT 1 FROM inbox_items o WHERE o.team_id = $1{o} AND o.kind = 'dm' \
                 AND o.contact_id = h.contact_id AND o.social_account_id = h.social_account_id \
                 AND {})",
                scope_as(hit, "o")
            )
        };
        format!(
            "FROM inbox_items h CROSS JOIN LATERAL ({count}) c \
             WHERE h.team_id = $1{h} AND h.kind = 'dm' AND h.contact_id IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM inbox_items n WHERE n.team_id = $1{n} \
               AND n.kind = 'dm' AND n.contact_id = h.contact_id \
               AND n.social_account_id = h.social_account_id \
               AND (n.received_at, n.id) > (h.received_at, h.id)){matching}"
        )
    };
    format!(
        "SELECT i.* FROM (\
         (SELECT i.* FROM (SELECT i.*, 1::bigint AS conv_count, \
            (CASE WHEN i.state = 'open' THEN 1 ELSE 0 END)::bigint AS conv_open, \
            i.received_at AS conv_first, {hit} AS conv_hit \
            FROM inbox_items i WHERE i.team_id = $1{scope} AND {single}{single_state}) i \
          WHERE TRUE{rest} ORDER BY i.received_at DESC, i.id DESC LIMIT ${limit}) \
         UNION ALL \
         (SELECT i.* FROM (SELECT h.*, c.conv_count, c.conv_open, c.conv_first, c.conv_hit \
            {heads}) i \
          WHERE TRUE{rest} ORDER BY i.received_at DESC, i.id DESC LIMIT ${limit})\
         ) i ORDER BY i.received_at DESC, i.id DESC LIMIT ${limit}"
    )
}

/// The lists of a query, checked: `None` is the `422 invalid_query` reply. At most 100 account ids
/// and every network known.
struct Lists {
    accounts: Vec<Uuid>,
    platforms: Vec<String>,
}

fn lists(account_ids: Option<&str>, platforms: Option<&str>) -> Option<Lists> {
    let parts = |t: Option<&str>| -> Vec<String> {
        t.map(|t| {
            t.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
    };
    let accounts = parts(account_ids)
        .iter()
        .map(|a| a.parse().ok())
        .collect::<Option<Vec<Uuid>>>()?;
    let platforms = parts(platforms);
    (accounts.len() <= 100
        && platforms.len() <= inbox::PLATFORMS.len()
        && platforms
            .iter()
            .all(|p| inbox::PLATFORMS.contains(&p.as_str())))
    .then_some(Lists {
        accounts,
        platforms,
    })
}

/// What a list or a count narrows by, checked; `None` is the `422 invalid_query` reply.
/// `search` comes back trimmed, `tag` cleaned by `inbox::tag`, `assigned` resolved to the member
/// asked for. `state`, `kind` and `platform` pass as they were sent once they hold their rules.
struct Narrowing<'a> {
    search: Option<&'a str>,
    tag: Option<String>,
    assigned: Option<Option<Uuid>>,
}

fn checked_narrow<'a>(
    user: Uuid,
    state: Option<&'a str>,
    kind: Option<&'a str>,
    search: Option<&'a str>,
    platform: Option<&'a str>,
    tag: Option<&'a str>,
    assigned: Option<&'a str>,
) -> Option<Narrowing<'a>> {
    let state_ok = state.is_none_or(|s| s == "open" || s == "done");
    let kind_ok = kind.is_none_or(|k| {
        matches!(k, "comment" | "mention" | "comments" | "dm" | "activity")
            || inbox::ACTIVITY.contains(&k)
    });
    let search = search.map(str::trim);
    let search_ok = search.is_none_or(|s| (1..=100).contains(&s.chars().count()));
    let platform_ok = platform.is_none_or(|p| inbox::PLATFORMS.contains(&p));
    let cleaned = tag.map(inbox::tag);
    let tags_ok = cleaned.as_ref().is_none_or(Option::is_some);
    let who = assigned.map(|a| match a {
        "me" => Some(Some(user)),
        "none" => Some(None),
        id => id.parse().ok().map(Some),
    });
    let who_ok = who.as_ref().is_none_or(Option::is_some);
    (state_ok && kind_ok && search_ok && platform_ok && tags_ok && who_ok).then_some(Narrowing {
        search,
        tag: cleaned.flatten(),
        assigned: who.flatten(),
    })
}

/// An inbox's items, newest first, a page at a time.
#[utoipa::path(get, path = "/inboxes/{id}/items", tag = "inbox",
    params(("id" = String, Path, description = ID_PARAM), ItemQuery),
    responses((status = 200, body = ItemPage), (status = 401, body = Error),
        (status = 404, body = Error), (status = 422, body = Error)))]
async fn items(
    State(app): State<AppState>,
    t: InTeam,
    InboxId(id): InboxId,
    q: Result<Query<ItemQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let limit = q.limit.unwrap_or(PAGE);
    let Some(Narrowing {
        search,
        tag,
        assigned,
    }) = checked_narrow(
        t.current.0.id,
        q.state.as_deref(),
        q.kind.as_deref(),
        q.q.as_deref(),
        q.platform.as_deref(),
        q.tag.as_deref(),
        q.assigned.as_deref(),
    )
    else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    if !(1..=MAX_PAGE).contains(&limit) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    }
    let Some(wide) = lists(q.account_ids.as_deref(), q.platforms.as_deref()) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let grouped = match q.group.as_deref() {
        None => false,
        Some("conversations") => true,
        Some(_) => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query"),
    };
    let found = async {
        let Some(found) = find_inbox(&app.db, t.team.id, id).await? else {
            return Ok(None);
        };
        let filters: Filters = serde_json::from_value(found.filters.clone()).unwrap_or_default();
        // Kept before `found` is shadowed by the page's rows below.
        let inbox_scope = accounts_of(&found);
        let narrow = Narrow {
            state: q.state.as_deref(),
            kind: q.kind.as_deref(),
            q: search,
            tag: tag.as_deref(),
            assigned,
            account: q.account_id,
            platform: q.platform.as_deref(),
            accounts: &wide.accounts,
            platforms: &wide.platforms,
            post: q.post_id,
            from: q.from,
            to: q.to,
            hidden: q.hidden == Some(true),
            unanswered: q.unanswered,
            cursor: q.cursor,
        };
        let stmt = items_sql(
            t.team.id,
            accounts_of(&found),
            &filters,
            &narrow,
            limit,
            grouped,
        );
        // A search is planned for its own pattern. After five runs of one statement Postgres
        // reuses a generic plan, which cannot tell a rare term from a common one: measured at
        // 400,000 items it took 8 to 11 s for a rare term (0.3 ms planned for it).
        let mut found = if search.is_some() || !filters.keywords.is_empty() {
            let tx = app.db.begin().await?;
            tx.execute_unprepared("SET LOCAL plan_cache_mode = force_custom_plan")
                .await?;
            let rows = tx.query_all_raw(stmt).await?;
            tx.commit().await?;
            rows
        } else {
            app.db.query_all_raw(stmt).await?
        };
        let more = found.len() as u64 > limit;
        found.truncate(limit as usize);
        let mut rows = Vec::new();
        let mut conversations = Vec::new();
        for r in &found {
            let row = inbox_items::Model::from_query_result(r, "")?;
            if grouped {
                conversations.push(if row.kind == "dm" {
                    Some(Conversation {
                        count: r.try_get("", "conv_count")?,
                        open_count: r.try_get("", "conv_open")?,
                        first_at: r.try_get("", "conv_first")?,
                        last_at: row.received_at,
                    })
                } else {
                    None
                });
            }
            rows.push(row);
        }
        let next_cursor = more.then(|| rows.last().map(|r| r.id)).flatten();
        // The whole post's counts under the same filters, for the posts this page shows: the
        // group header must not say 3 when the post holds 40 and the page cut it.
        let posts: Vec<Uuid> = rows
            .iter()
            .filter_map(|r| r.post_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let post_counts = if posts.is_empty() {
            HashMap::new()
        } else {
            let mut counts_narrow = narrow;
            counts_narrow.cursor = None;
            let stmt = post_counts_sql(t.team.id, inbox_scope, &filters, &counts_narrow, &posts);
            // The same custom plan as the list for a search: a generic plan cannot tell a rare
            // term from a common one, and this statement runs on every load and refresh.
            let rows = if search.is_some() || !filters.keywords.is_empty() {
                let tx = app.db.begin().await?;
                tx.execute_unprepared("SET LOCAL plan_cache_mode = force_custom_plan")
                    .await?;
                let rows = tx.query_all_raw(stmt).await?;
                tx.commit().await?;
                rows
            } else {
                app.db.query_all_raw(stmt).await?
            };
            let mut counts = HashMap::new();
            for r in rows {
                let post: Uuid = r.try_get("", "post_id")?;
                counts.insert(
                    post,
                    PostCount {
                        comments: r.try_get("", "comments")?,
                        unanswered: r.try_get("", "unanswered")?,
                    },
                );
            }
            counts
        };
        let mut items = items_json(&app.db, rows, app.meta.human_agent).await?;
        for (item, c) in items.iter_mut().zip(conversations) {
            item.conversation = Some(c);
        }
        Ok::<_, DbErr>(Some(ItemPage {
            items,
            next_cursor,
            post_counts,
        }))
    };
    match found.await {
        Ok(Some(page)) => Json(page).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox items"),
    }
}

/// An inbox's count under the same narrowing its list takes (`state`, `kind`, `q`, `tag`,
/// `assigned`, `account_id`, `platform`): one statement over the list's `WHERE`, without its
/// paging, so a narrowed view can badge itself with what it shows. The inbox list's
/// `open_count` stays the unfiltered total; `state=open` here answers the open badge. Every
/// member; `404` for another team's inbox.
#[utoipa::path(get, path = "/inboxes/{id}/count", tag = "inbox",
    params(("id" = String, Path, description = ID_PARAM), CountQuery),
    responses((status = 200, body = Count), (status = 401, body = Error),
        (status = 404, body = Error), (status = 422, body = Error)))]
async fn count(
    State(app): State<AppState>,
    t: InTeam,
    InboxId(id): InboxId,
    q: Result<Query<CountQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let Some(Narrowing {
        search,
        tag,
        assigned,
    }) = checked_narrow(
        t.current.0.id,
        q.state.as_deref(),
        q.kind.as_deref(),
        q.q.as_deref(),
        q.platform.as_deref(),
        q.tag.as_deref(),
        q.assigned.as_deref(),
    )
    else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let Some(wide) = lists(q.account_ids.as_deref(), q.platforms.as_deref()) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let found = async {
        let Some(found) = find_inbox(&app.db, t.team.id, id).await? else {
            return Ok(None);
        };
        let filters: Filters = serde_json::from_value(found.filters.clone()).unwrap_or_default();
        let narrow = Narrow {
            state: q.state.as_deref(),
            kind: q.kind.as_deref(),
            q: search,
            tag: tag.as_deref(),
            assigned,
            account: q.account_id,
            platform: q.platform.as_deref(),
            accounts: &wide.accounts,
            platforms: &wide.platforms,
            post: q.post_id,
            from: q.from,
            to: q.to,
            hidden: q.hidden == Some(true),
            unanswered: q.unanswered,
            cursor: None,
        };
        let stmt = count_sql(t.team.id, accounts_of(&found), &filters, &narrow);
        // A search is planned for its own pattern, as the list is.
        let row = if search.is_some() || !filters.keywords.is_empty() {
            let tx = app.db.begin().await?;
            tx.execute_unprepared("SET LOCAL plan_cache_mode = force_custom_plan")
                .await?;
            let row = tx.query_one_raw(stmt).await?;
            tx.commit().await?;
            row
        } else {
            app.db.query_one_raw(stmt).await?
        };
        let count = row
            .map(|r| r.try_get::<i64>("", "count"))
            .transpose()?
            .unwrap_or(0);
        Ok::<_, DbErr>(Some(Count { count }))
    };
    match found.await {
        Ok(Some(c)) => Json(c).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox count"),
    }
}

/// The numbers beside the Comments filter chips: each is the length of the list its chip opens,
/// read in one statement over the comments and mentions of the team's All inbox. The filters a
/// chip counts are not taken here: a chip's number never depends on the chip being on.
#[utoipa::path(get, path = "/comments/counts", tag = "inbox",
    params(CommentCountsQuery),
    responses((status = 200, body = CommentCounts), (status = 401, body = Error),
        (status = 422, body = Error)))]
async fn comment_counts(
    State(app): State<AppState>,
    t: InTeam,
    q: Result<Query<CommentCountsQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let state = q.state.as_deref();
    let state_ok = state.is_none_or(|s| s == "open" || s == "done");
    let search = q.q.as_deref().map(str::trim);
    let search_ok = search.is_none_or(|s| (1..=100).contains(&s.chars().count()));
    let Some(wide) = lists(q.account_ids.as_deref(), None) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    if !(state_ok && search_ok) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    }
    let tz = match q.tz.as_deref() {
        Some(zone) => match zone.parse::<Tz>() {
            Ok(tz) => tz,
            Err(_) => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_time_zone"),
        },
        None => Tz::UTC,
    };
    let from = q.from.map(|day| day_start(day, tz).fixed_offset());
    let to =
        q.to.map(|day| day_start(day.succ_opt().unwrap_or(day), tz).fixed_offset());
    let narrow = Narrow {
        state,
        kind: Some("comments"),
        q: search,
        tag: None,
        assigned: None,
        account: None,
        platform: None,
        accounts: &wide.accounts,
        platforms: &[],
        post: q.post_id,
        from,
        to,
        hidden: false,
        unanswered: None,
        cursor: None,
    };
    let found = async {
        let stmt = comment_counts_sql(t.team.id, t.current.0.id, &narrow);
        // A search is planned for its own pattern, as the list's is.
        let row = if search.is_some() {
            let tx = app.db.begin().await?;
            tx.execute_unprepared("SET LOCAL plan_cache_mode = force_custom_plan")
                .await?;
            let row = tx.query_one_raw(stmt).await?;
            tx.commit().await?;
            row
        } else {
            app.db.query_one_raw(stmt).await?
        };
        let Some(row) = row else {
            return Err(DbErr::RecordNotFound("comment counts".to_owned()));
        };
        let by_network: BTreeMap<String, i64> =
            serde_json::from_value(row.try_get("", "by_network")?)
                .map_err(|e| DbErr::Custom(format!("comment counts by network: {e}")))?;
        Ok::<_, DbErr>(CommentCounts {
            all: row.try_get("", "total")?,
            unanswered: row.try_get("", "unanswered")?,
            assigned_to_me: row.try_get("", "assigned_to_me")?,
            hidden: row.try_get("", "hidden")?,
            by_network,
        })
    };
    match found.await {
        Ok(counts) => Json(counts).into_response(),
        Err(e) => internal(e, "comment counts"),
    }
}

/// One item with the replies sent from SocialReins.
#[utoipa::path(get, path = "/inbox-items/{id}", tag = "inbox", params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Item), (status = 401, body = Error),
        (status = 404, body = Error)))]
async fn show_item(State(app): State<AppState>, t: InTeam, ItemId(id): ItemId) -> Response {
    let found = async {
        match find_item(&app.db, t.team.id, id).await? {
            Some(i) => {
                // Opening a Meta DM marks its conversation seen on the person's phone. The read
                // never waits for it, and a refusal there never reaches this answer.
                let seen = (app.clone(), i.clone());
                tokio::spawn(async move { meta_inbox::mark_seen(&seen.0, &seen.1).await });
                item_json(&app.db, i, app.meta.human_agent).await.map(Some)
            }
            None => Ok(None),
        }
    };
    match found.await {
        Ok(Some(i)) => Json(i).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox item read"),
    }
}

/// A DM item's conversation: every DM item of the same account and contact, each with its
/// `replies`. The newest page first, oldest first within it; `before` (the first item's id)
/// pages back. `422 not_a_conversation` for an item that is no DM.
#[utoipa::path(get, path = "/inbox-items/{id}/conversation", tag = "inbox",
    params(("id" = String, Path, description = ID_PARAM), ConversationQuery),
    responses((status = 200, body = ConversationPage), (status = 401, body = Error),
        (status = 404, body = Error), (status = 422, body = Error)))]
async fn conversation(
    State(app): State<AppState>,
    t: InTeam,
    ItemId(id): ItemId,
    q: Result<Query<ConversationQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let limit = q.limit.unwrap_or(PAGE);
    if !(1..=MAX_PAGE).contains(&limit) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    }
    let found = async {
        let Some(item) = find_item(&app.db, t.team.id, id).await? else {
            return Ok(Err(not_found()));
        };
        if item.kind != "dm" {
            let code = "not_a_conversation";
            return Ok(Err(reply(StatusCode::UNPROCESSABLE_ENTITY, code)));
        }
        let mut page = inbox_items::Entity::find().filter(conversation_of(&item));
        if let Some(before) = q.before {
            page = page.filter(Expr::cust_with_values(
                "(received_at, id) < (SELECT c.received_at, c.id FROM inbox_items c \
                 WHERE c.id = $1 AND c.team_id = $2)",
                [before, t.team.id],
            ));
        }
        let mut rows = page
            .order_by_desc(inbox_items::Column::ReceivedAt)
            .order_by_desc(inbox_items::Column::Id)
            .limit(limit + 1)
            .all(&app.db)
            .await?;
        let has_more = rows.len() as u64 > limit;
        rows.truncate(limit as usize);
        rows.reverse();
        let items = items_json(&app.db, rows, app.meta.human_agent).await?;
        Ok::<_, DbErr>(Ok(ConversationPage { items, has_more }))
    };
    match found.await {
        Ok(Ok(page)) => Json(page).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "inbox conversation"),
    }
}

/// The most replies `GET /inbox-items/{id}/replies` returns, and how deep it follows them.
const MAX_REPLIES: u64 = 200;
const MAX_REPLY_DEPTH: i32 = 10;

#[derive(Serialize, ToSchema)]
pub struct ReplyItems {
    /// The comment's replies stored as items of the team, at any depth, oldest first, each with
    /// its `parent_remote_id` to nest it. At most 200.
    pub items: Vec<Item>,
}

/// The replies under a comment or mention that are items of their own: every item of the same
/// account whose chain of `parent_remote_id` leads to it, open or done, oldest first. Replies the
/// team sent are the item's `replies`, not here. A DM or any other kind has none.
#[utoipa::path(get, path = "/inbox-items/{id}/replies", tag = "inbox",
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = ReplyItems), (status = 401, body = Error),
        (status = 404, body = Error)))]
async fn item_replies(State(app): State<AppState>, t: InTeam, ItemId(id): ItemId) -> Response {
    let found = async {
        let Some(item) = find_item(&app.db, t.team.id, id).await? else {
            return Ok(None);
        };
        if !matches!(item.kind.as_str(), "comment" | "mention") {
            return Ok(Some(Vec::new()));
        }
        // UNION, not UNION ALL, and the depth cap: a loop of parents (never expected) ends.
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "WITH RECURSIVE r AS ( \
               SELECT c.id, c.remote_id, 1 AS depth FROM inbox_items c \
               WHERE c.team_id = $1 AND c.social_account_id = $2 AND c.parent_remote_id = $3 \
                 AND c.id <> $4 \
               UNION \
               SELECT c.id, c.remote_id, r.depth + 1 FROM inbox_items c JOIN r \
                 ON c.parent_remote_id = r.remote_id \
               WHERE c.team_id = $1 AND c.social_account_id = $2 AND c.id <> $4 AND r.depth < $5) \
             SELECT DISTINCT id FROM r",
            [
                t.team.id.into(),
                item.social_account_id.into(),
                item.remote_id.clone().into(),
                item.id.into(),
                MAX_REPLY_DEPTH.into(),
            ],
        );
        let ids: Vec<Uuid> = app
            .db
            .query_all_raw(stmt)
            .await?
            .iter()
            .map(|r| r.try_get("", "id"))
            .collect::<Result<_, _>>()?;
        let rows = inbox_items::Entity::find()
            .filter(inbox_items::Column::TeamId.eq(t.team.id))
            .filter(inbox_items::Column::Id.is_in(ids))
            .order_by_asc(inbox_items::Column::ReceivedAt)
            .order_by_asc(inbox_items::Column::Id)
            .limit(MAX_REPLIES)
            .all(&app.db)
            .await?;
        Ok::<_, DbErr>(Some(items_json(&app.db, rows, app.meta.human_agent).await?))
    };
    match found.await {
        Ok(Some(items)) => Json(ReplyItems { items }).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox item replies"),
    }
}

#[derive(Serialize, ToSchema)]
pub struct ThreadPost {
    /// The post's `at://` URI.
    pub uri: String,
    /// Its page on bsky.app.
    pub url: Option<String>,
    pub author: Author,
    pub text: String,
    pub created_at: Option<DateTime<FixedOffset>>,
    pub attachments: Vec<inbox::Attachment>,
}

#[derive(Serialize, ToSchema)]
pub struct ThreadContext {
    /// The posts above the item in its thread, oldest first (the thread's root first, the post
    /// the item answers last). For a like or repost, what the liked post answers and then the
    /// liked post itself.
    pub posts: Vec<ThreadPost>,
    /// The chain stops at a post that was deleted or is hidden from the account.
    pub truncated: bool,
}

/// What a comment, mention, like or repost sits under, read from Bluesky (or, for a Threads reply
/// or mention, from Threads) as the account sees it: the parent post and the earlier replies
/// above it. `422 not_a_thread` for a DM or a
/// follow, `422 post_unavailable` when the post is gone, blocked or hidden, `429 rate_limited` past 60 reads a minute per user, and the other send errors (`429`,
/// `reconnect_required`) when Bluesky cannot be read.
#[utoipa::path(get, path = "/inbox-items/{id}/thread", tag = "inbox",
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = ThreadContext), (status = 401, body = Error),
        (status = 404, body = Error), (status = 422, body = Error), (status = 429, body = Error)))]
async fn thread(State(app): State<AppState>, t: InTeam, ItemId(id): ItemId) -> Response {
    let item = match find_item(&app.db, t.team.id, id).await {
        Ok(Some(i)) => i,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox item read"),
    };
    if item.platform == "threads" && matches!(item.kind.as_str(), "comment" | "mention") {
        return threads_thread(&app, &t, &item).await;
    }
    // The post to read upwards from: the item's own, or what a like or repost points at.
    let uri = match item.kind.as_str() {
        "comment" | "mention" => Some(item.remote_id.clone()),
        "like" | "repost" => item.parent_remote_id.clone(),
        _ => None,
    };
    let Some(uri) = uri.filter(|_| item.platform == "bluesky") else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "not_a_thread");
    };
    if !app.live_limiter.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let account = match social_accounts::Entity::find_by_id(item.social_account_id)
        .one(&app.db)
        .await
    {
        Ok(Some(a)) => a,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "account read"),
    };
    let with_post = matches!(item.kind.as_str(), "like" | "repost");
    let found = inbox::thread_above(&app, &account, &uri, with_post).await;
    match found {
        Ok(thread) => Json(ThreadContext {
            truncated: thread.truncated,
            posts: thread
                .posts
                .into_iter()
                .map(|p| ThreadPost {
                    url: bluesky::post_url(&p.uri),
                    uri: p.uri,
                    author: Author {
                        id: p.author.did,
                        handle: p.author.handle,
                        name: p.author.display_name,
                        avatar_url: p.author.avatar,
                    },
                    text: p.text,
                    created_at: p.at,
                    attachments: p.attachments,
                })
                .collect(),
        })
        .into_response(),
        Err(e) => send_error(&e),
    }
}

/// The thread context of a Threads reply or mention: the posts it answers, read as the account
/// sees them (`threads_inbox::above`).
async fn threads_thread(app: &AppState, t: &InTeam, item: &inbox_items::Model) -> Response {
    if !app.live_limiter.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let account = match social_accounts::Entity::find_by_id(item.social_account_id)
        .one(&app.db)
        .await
    {
        Ok(Some(a)) => a,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "account read"),
    };
    match crate::threads_inbox::above(app, &account, item).await {
        Ok((posts, truncated)) => Json(ThreadContext {
            truncated,
            posts: posts
                .into_iter()
                .map(|p| ThreadPost {
                    uri: p.id,
                    url: p.permalink,
                    author: Author {
                        id: p.author.did,
                        handle: p.author.handle,
                        name: p.author.display_name,
                        avatar_url: p.author.avatar,
                    },
                    text: p.text,
                    created_at: Some(p.at),
                    attachments: p.attachments,
                })
                .collect(),
        })
        .into_response(),
        Err(e) => send_error(&e),
    }
}

/// Marks an item `done` or `open` again (`state`), assigns it to a member of the team or to
/// nobody (`assigned_to`), drops a held AI reply (`discard_draft`), or any of them; with `conversation: true` on a DM, every DM item of its
/// conversation in one statement. Every member. `422 invalid_state`, `invalid_assignee` (not
/// a member of the team), and `invalid_body` when neither field is sent.
#[utoipa::path(patch, path = "/inbox-items/{id}", tag = "inbox", request_body = ItemChange,
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Item), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
async fn change_item(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ItemId(id): ItemId,
    Body(input): Body<ItemChange>,
) -> Response {
    let unprocessable = |code| reply(StatusCode::UNPROCESSABLE_ENTITY, code);
    if input.state.is_none() && input.assigned_to.is_none() && !input.discard_draft {
        return unprocessable("invalid_body");
    }
    if input
        .state
        .as_deref()
        .is_some_and(|s| s != "open" && s != "done")
    {
        return unprocessable("invalid_state");
    }
    let saved = async {
        let txn = app.db.begin().await?;
        // Held to the commit, so a removal of the member waits and then clears this too.
        if let Some(Some(user)) = input.assigned_to {
            let member = team_user::Entity::find_by_id((t.team.id, user))
                .lock_shared()
                .one(&txn)
                .await?;
            if member.is_none() {
                return Ok(Err(unprocessable("invalid_assignee")));
            }
        }
        let mut told = HashSet::new();
        let changed = change_one(&txn, t.team.id, t.current.0.id, id, &input, &mut told).await?;
        if changed.is_none() {
            return Ok(Ok(None));
        }
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(match find_item(&app.db, t.team.id, id).await? {
            Some(i) => Some(item_json(&app.db, i, app.meta.human_agent).await?),
            None => None,
        }))
    };
    match saved.await {
        Ok(Ok(Some(i))) => Json(i).into_response(),
        Ok(Ok(None)) => not_found(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "inbox item change"),
    }
}

/// Applies one item change in `txn`: `id`'s row, or with `conversation` every DM of its
/// conversation. `Some(changed)` says whether the item's own row moved (the same change again
/// changes nothing); `None` says the id is not the team's. An assignment queues the mail the new
/// assignee gets, once per person in a request (`told`), about the oldest item they were not
/// already on. The single PATCH and the bulk change both go through here, so they validate and
/// act alike.
async fn change_one(
    txn: &DatabaseTransaction,
    team: Uuid,
    by: Uuid,
    id: Uuid,
    input: &ItemChange,
    told: &mut HashSet<Uuid>,
) -> Result<Option<bool>, DbErr> {
    let Some(item) = find_item(txn, team, id).await? else {
        return Ok(None);
    };
    // Giving it to someone new mails them once (inbox_mail), queued with the change. For a DM
    // conversation the oldest item that was not already theirs is the one mailed about.
    let notice = match input.assigned_to {
        Some(Some(user)) => {
            let candidates = if input.conversation {
                inbox_items::Entity::find()
                    .filter(conversation_of(&item))
                    .filter(inbox_items::Column::Kind.is_in(["comment", "mention", "dm"]))
                    .order_by_asc(inbox_items::Column::ReceivedAt)
                    .all(txn)
                    .await?
            } else if matches!(item.kind.as_str(), "comment" | "mention" | "dm") {
                vec![item.clone()]
            } else {
                Vec::new()
            };
            candidates
                .into_iter()
                .find(|i| i.assigned_to != Some(user))
                .map(|i| (i.id, user))
        }
        _ => None,
    };
    let mut change = inbox_items::Entity::update_many();
    if input.conversation {
        change = change.filter(conversation_of(&item));
    } else {
        change = change
            .filter(inbox_items::Column::Id.eq(id))
            .filter(inbox_items::Column::TeamId.eq(team));
    }
    if let Some(state) = &input.state {
        change = change.col_expr(inbox_items::Column::State, state.clone().into());
    }
    if let Some(user) = input.assigned_to {
        change = change.col_expr(inbox_items::Column::AssignedTo, Expr::value(user));
    }
    if input.discard_draft {
        change = change.col_expr(
            inbox_items::Column::AiDraft,
            Expr::value(Option::<String>::None),
        );
    }
    change.exec(txn).await?;
    // Queued after the change, so the notice reads the new assignee; the guard above means only
    // an item that was not already theirs is mailed about.
    if let Some((item, user)) = notice {
        if told.insert(user) {
            crate::inbox_mail::queue_assigned(txn, item, user, Some(by)).await?;
        }
    }
    let moved = input.state.as_deref().is_some_and(|s| item.state != s)
        || input
            .assigned_to
            .is_some_and(|user| item.assigned_to != user);
    Ok(Some(moved))
}

/// The most items one bulk change takes.
const MAX_BULK: usize = 200;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BulkChange {
    /// The items to change: 1 to 200 ids, once each, all of the team's.
    pub ids: Vec<Uuid>,
    /// `open` or `done`. Absent: unchanged.
    #[serde(default)]
    pub state: Option<String>,
    /// The user id of a member of the team, or `null` for nobody. Absent: unchanged.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<Uuid>)]
    pub assigned_to: Option<Option<Uuid>>,
    /// For a DM: the change reaches every DM item of its conversation. Ignored for other kinds.
    #[serde(default)]
    pub conversation: bool,
}

#[derive(Serialize, ToSchema)]
pub struct BulkItemResult {
    /// The item, as it was sent.
    pub id: Uuid,
    /// Whether this item itself changed; `false` when it already was as asked, so a retry is
    /// safe and says so.
    pub changed: bool,
    /// Why it did not change, when it did not: `unchanged`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct BulkChanged {
    /// How many of the items changed.
    pub changed: usize,
    /// One row per id, in the order the ids came.
    pub results: Vec<BulkItemResult>,
}

#[derive(Serialize, ToSchema)]
pub struct ForeignIds {
    pub error: String,
    /// The ids that are not the team's. Nothing changed.
    pub ids: Vec<Uuid>,
}

/// The reply the bulk change gives when one id is not the team's: the ids, so the page can name
/// them, and nothing changed.
fn not_found_ids(ids: &[Uuid]) -> Response {
    let body = ForeignIds {
        error: "not_found".to_owned(),
        ids: ids.to_vec(),
    };
    (StatusCode::NOT_FOUND, Json(body)).into_response()
}

/// Marks items `done` or `open` again, assigns them to a member or to nobody, or both, exactly as
/// `PATCH /inbox-items/{id}` does (`invalid_body`, `invalid_state`, `invalid_assignee`), in one
/// transaction: either every id changes or none does. `404` with the `ids` that are not the
/// team's refuses the whole request. `422 invalid_ids` for no ids or more than 200. The answer
/// carries one result per id, `changed: false` with `unchanged` for an item already as asked, so a
/// repeat changes nothing. The new assignee gets one mail, not one per item. Every member.
#[utoipa::path(patch, path = "/inbox-items/bulk", tag = "inbox", request_body = BulkChange,
    responses((status = 200, body = BulkChanged), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = ForeignIds), (status = 422, body = Error)))]
async fn bulk_change(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(input): Body<BulkChange>,
) -> Response {
    let unprocessable = |code| reply(StatusCode::UNPROCESSABLE_ENTITY, code);
    if input.state.is_none() && input.assigned_to.is_none() {
        return unprocessable("invalid_body");
    }
    if input
        .state
        .as_deref()
        .is_some_and(|s| s != "open" && s != "done")
    {
        return unprocessable("invalid_state");
    }
    if input.ids.is_empty() || input.ids.len() > MAX_BULK {
        return unprocessable("invalid_ids");
    }
    // Once each, in the order sent, so the answer's rows line up with the request.
    let mut ids: Vec<Uuid> = Vec::with_capacity(input.ids.len());
    for id in &input.ids {
        if !ids.contains(id) {
            ids.push(*id);
        }
    }
    let saved = async {
        // One input for every id: the same rules as the single PATCH, which shares `change_one`.
        let one = ItemChange {
            state: input.state.clone(),
            assigned_to: input.assigned_to,
            discard_draft: false,
            conversation: input.conversation,
        };
        let txn = app.db.begin().await?;
        // Held to the commit, so a removal of the member waits and then clears this too.
        if let Some(Some(user)) = one.assigned_to {
            let member = team_user::Entity::find_by_id((t.team.id, user))
                .lock_shared()
                .one(&txn)
                .await?;
            if member.is_none() {
                return Ok(Err(unprocessable("invalid_assignee")));
            }
        }
        let mut told = HashSet::new();
        let mut results = Vec::with_capacity(ids.len());
        let mut missing = Vec::new();
        let mut changed = 0;
        for id in &ids {
            match change_one(&txn, t.team.id, t.current.0.id, *id, &one, &mut told).await? {
                None => missing.push(*id),
                Some(moved) => {
                    if moved {
                        changed += 1;
                    }
                    results.push(BulkItemResult {
                        id: *id,
                        changed: moved,
                        error: (!moved).then(|| "unchanged".to_owned()),
                    });
                }
            }
        }
        // One id that is not the team's refuses the whole request: roll back what the earlier
        // ids changed, and name them.
        if !missing.is_empty() {
            txn.rollback().await?;
            return Ok(Err(not_found_ids(&missing)));
        }
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(BulkChanged { changed, results }))
    };
    match saved.await {
        Ok(Ok(body)) => Json(body).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "inbox bulk change"),
    }
}

/// The reply for a send that did not happen: `429` when Bluesky rate limits, else `422`
/// (never 502: a proxy may swap a 502 body for its own page) with what to do in `message`.
fn send_error(e: &InboxError) -> Response {
    let status = match e {
        InboxError::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    let body = serde_json::json!({ "error": e.code(), "message": e.message() });
    (status, Json(body)).into_response()
}

/// Replies to an item from its account, once (never retried): a public reply in the thread for
/// a comment or mention, a DM in the conversation for a DM. `201` with the item and its
/// replies. A comment or mention is `done` once the reply went out (answered is not open work);
/// a DM's state is left alone, unless `conversation: true`: then every open item of its
/// conversation is `done` once the reply went out. Every member; at most 10 a minute per user, shared with publishing; `409
/// reply_in_progress` while another reply to the item is going out. Failures:
/// `422` with `error` (`reconnect_required`, `no_dm_access`, `dm_not_allowed`, `too_long`,
/// `not_repliable`, `bluesky_refused`, `bluesky_unreachable`; on Facebook and Instagram
/// `meta_reconnect_required`, `meta_failed`, `outside_window`, `dm_unavailable`) and a
/// `message`, or `429`.
#[utoipa::path(post, path = "/inbox-items/{id}/reply", tag = "inbox", request_body = ReplyInput,
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 201, body = Item), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error), (status = 429, body = Error)))]
async fn send_reply(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ItemId(id): ItemId,
    Body(input): Body<ReplyInput>,
) -> Response {
    reply_now(&app, t.team.id, t.current.0.id, id, input).await
}

/// The whole reply, from checks to the item answered: what `POST /inbox-items/{id}/reply` does
/// at once and what a queued reply does in the background (`reply_jobs`).
pub(crate) async fn reply_now(
    app: &AppState,
    team_id: Uuid,
    user_id: Uuid,
    id: Uuid,
    input: ReplyInput,
) -> Response {
    let item = match find_item(&app.db, team_id, id).await {
        Ok(Some(i)) => i,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox item read"),
    };
    let via = if item.kind == "dm" {
        Via::Dm
    } else {
        Via::Public
    };
    let text = input.text.trim();
    // X's limit depends on the account's plan, so it is checked once the account is read.
    if item.platform != "x" && !inbox::fits_on(&item.platform, via, text) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_text");
    }
    if !app.post_limiter.hit(&app.db, user_id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let account = match social_accounts::Entity::find_by_id(item.social_account_id)
        .one(&app.db)
        .await
    {
        Ok(Some(a)) => a,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "account read"),
    };
    if item.platform == "x" && !inbox::fits_for(&account, via, text) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_text");
    }
    // Read and shrunk before the lock, so a slow picture does not hold it; a picture that fails
    // here sends nothing, and the answer says so.
    let images: Vec<_> = input.images.into_iter().map(|i| (i.url, i.alt)).collect();
    let pictures = if images.is_empty() {
        inbox::Attached::default()
    } else {
        match inbox::reply_attachments(app, team_id, (&item.platform, via), &images).await {
            Ok(p) => p,
            Err(e) => return send_error(&e),
        }
    };
    // One reply per item at a time, so a double click cannot send twice: the lock lives in
    // this transaction, held across the send.
    let guard = async {
        let txn = app.db.begin().await?;
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_try_advisory_xact_lock(hashtextextended($1, 1)) AS ok",
            [item.id.to_string().into()],
        );
        let ok: bool = match txn.query_one_raw(stmt).await? {
            Some(r) => r.try_get("", "ok")?,
            None => false,
        };
        Ok::<_, DbErr>(ok.then_some(txn))
    };
    let guard = match guard.await {
        Ok(Some(txn)) => txn,
        Ok(None) => return reply(StatusCode::CONFLICT, "reply_in_progress"),
        Err(e) => return internal(e, "inbox reply lock"),
    };
    // Where the text came from, decided now from what was kept for the item: the client's hint
    // only says where to look.
    let claim = input.suggestion.as_ref().map(|s| (s.set_id, s.index));
    let origin = super::ai_settings::origin_of(&app.db, &item, text, claim).await;
    let sent = inbox::send_as_person(
        app,
        &account,
        &item,
        via,
        text,
        (user_id, &pictures),
        origin,
    )
    .await;
    let _ = guard.commit().await;
    match sent {
        Ok(Ok(_)) => super::ai_settings::learn_sent(&app.db, &item, text).await,
        Ok(Err(e)) => return send_error(&e),
        Err(e) => return internal(e, "inbox reply"),
    }
    if input.conversation && item.kind == "dm" {
        let done = inbox_items::Entity::update_many()
            .filter(conversation_of(&item))
            .filter(inbox_items::Column::State.eq("open"))
            .col_expr(inbox_items::Column::State, "done".into())
            .exec(&app.db)
            .await;
        if let Err(e) = done {
            return internal(e, "inbox conversation done");
        }
    }
    match find_item(&app.db, team_id, id).await {
        Ok(Some(i)) => match item_json(&app.db, i, app.meta.human_agent).await {
            Ok(i) => (StatusCode::CREATED, Json(i)).into_response(),
            Err(e) => internal(e, "inbox item read"),
        },
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox item read"),
    }
}

/// A queued reply, as the web app polls it.
#[derive(Serialize, ToSchema)]
pub struct ReplyJob {
    pub id: Uuid,
    /// The item the reply answers.
    pub inbox_item_id: Uuid,
    /// `queued`, `sending`, then `sent`, `failed` (nothing went out) or `unsure` (the send was
    /// cut off: the reply may be up, so check the conversation before sending again).
    pub state: String,
    /// For `failed`: the HTTP status the reply route would have answered (`422`, `429`, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<i32>,
    /// For `failed` or `unsure`: the code (`too_long`, `meta_failed`, `rate_limited`, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// For `failed` or `unsure`: what to do, in words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// For `sent`: the item as it stands with the reply on it, as the reply route answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<Item>,
}

/// Queues a reply to an item: the same body as `POST /inbox-items/{id}/reply`, answered at once
/// with `202` and the job (`queued`); a worker sends it, and `GET /reply-jobs/{id}` says how it
/// went (`sent`, `failed` with the reason, or `unsure`). Every check of the reply route runs in
/// the worker, so a refusal comes back as a `failed` job, not here. A reply is never sent twice:
/// `409 reply_in_progress` while another reply to the item is queued or going out.
#[utoipa::path(post, path = "/inbox-items/{id}/reply-jobs", tag = "inbox", request_body = ReplyInput,
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 202, body = ReplyJob), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error)))]
async fn queue_reply(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ItemId(id): ItemId,
    Body(input): Body<ReplyInput>,
) -> Response {
    match find_item(&app.db, t.team.id, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox item read"),
    }
    let job = Uuid::now_v7();
    let Ok(body) = serde_json::to_string(&input) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_text");
    };
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO reply_jobs (id, team_id, inbox_item_id, user_id, input) \
         VALUES ($1, $2, $3, $4, CAST($5 AS text)::jsonb)",
        [
            job.into(),
            t.team.id.into(),
            id.into(),
            t.current.0.id.into(),
            body.into(),
        ],
    );
    if let Err(e) = app.db.execute_raw(stmt).await {
        if e.to_string().contains("reply_jobs_active") {
            return reply(StatusCode::CONFLICT, "reply_in_progress");
        }
        return internal(e, "reply job insert");
    }
    crate::reply_jobs::start(&app, job);
    let queued = ReplyJob {
        id: job,
        inbox_item_id: id,
        state: "queued".into(),
        status: None,
        error: None,
        message: None,
        item: None,
    };
    (StatusCode::ACCEPTED, Json(queued)).into_response()
}

/// One queued reply of the team: where it stands, and for a refused one why.
#[utoipa::path(get, path = "/reply-jobs/{id}", tag = "inbox",
    params(("id" = Uuid, Path, description = "The reply job's id")),
    responses((status = 200, body = ReplyJob), (status = 401, body = Error),
        (status = 404, body = Error)))]
async fn show_reply_job(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    axum::extract::Path(id): axum::extract::Path<Uuid>,
) -> Response {
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT inbox_item_id, state, status, error, message FROM reply_jobs \
         WHERE id = $1 AND team_id = $2",
        [id.into(), t.team.id.into()],
    );
    let row = match app.db.query_one_raw(stmt).await {
        Ok(Some(r)) => r,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "reply job read"),
    };
    let read = || -> Result<ReplyJob, DbErr> {
        Ok(ReplyJob {
            id,
            inbox_item_id: row.try_get("", "inbox_item_id")?,
            state: row.try_get("", "state")?,
            status: row.try_get("", "status")?,
            error: row.try_get("", "error")?,
            message: row.try_get("", "message")?,
            item: None,
        })
    };
    let mut job = match read() {
        Ok(job) => job,
        Err(e) => return internal(e, "reply job read"),
    };
    if job.state == "sent" {
        // The item with its reply on it, as the reply route answers, so the web app needs no second read.
        match find_item(&app.db, t.team.id, job.inbox_item_id).await {
            Ok(Some(i)) => match item_json(&app.db, i, app.meta.human_agent).await {
                Ok(i) => job.item = Some(i),
                Err(e) => return internal(e, "inbox item read"),
            },
            Ok(None) => {}
            Err(e) => return internal(e, "inbox item read"),
        }
    }
    Json(job).into_response()
}

/// Whether a Facebook or Instagram comment is still on the network.
#[derive(Serialize, ToSchema)]
pub struct StillThere {
    /// `false` only when Meta says the comment does not exist; `null` when it cannot be told
    /// (not a Facebook or Instagram comment, a token Meta refused, Meta out of reach).
    pub exists: Option<bool>,
}

/// Asks Meta whether a Facebook or Instagram comment is still there (a read, nothing changes).
/// The web app asks when a comment is opened, so a comment gone on the network is told before a
/// reply is written. Every member; at most 60 a minute per user, shared with moderating.
#[utoipa::path(post, path = "/inbox-items/{id}/check", tag = "inbox",
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = StillThere), (status = 401, body = Error),
        (status = 404, body = Error), (status = 429, body = Error)))]
async fn check_item(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ItemId(id): ItemId,
) -> Response {
    let (item, account) = match item_and_account(&app, t.team.id, id).await {
        Ok(Some(found)) => found,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox item read"),
    };
    if !app.moderate_limiter.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let exists = meta_inbox::still_there(&app, &account, &item).await;
    Json(StillThere { exists }).into_response()
}

/// What a refresh did.
#[derive(Serialize, ToSchema)]
pub struct Refreshed {
    /// Facebook and Instagram accounts read now.
    pub accounts: usize,
    /// Items that were new.
    pub added: usize,
}

/// Reads the team's Facebook and Instagram accounts now instead of at the next hourly read, so
/// what was done on the network itself (a reply sent there) shows up: `200` with how many
/// accounts were read and how many items were new, once the read is over (up to 40 seconds).
/// An account read in the last 20 seconds is skipped. `429 rate_limited` past 60 a minute per
/// team. Every member.
#[utoipa::path(post, path = "/inbox/refresh", tag = "inbox",
    responses((status = 200, body = Refreshed), (status = 401, body = Error),
        (status = 429, body = Error)))]
async fn refresh(_: FromWeb, State(app): State<AppState>, t: InTeam) -> Response {
    if !app.live_limiter.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    match meta_inbox::refresh_team(&app, t.team.id).await {
        Ok((accounts, added)) => Json(Refreshed { accounts, added }).into_response(),
        Err(e) => internal(e, "inbox refresh"),
    }
}

/// Marks a comment Meta no longer has as deleted and `done`, after asking Meta again: `200` with
/// the item, or `409 still_there` (or `unknown`) when Meta does not say it is gone. Every member.
#[utoipa::path(post, path = "/inbox-items/{id}/gone", tag = "inbox",
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Item), (status = 401, body = Error),
        (status = 404, body = Error), (status = 409, body = Error), (status = 429, body = Error)))]
async fn settle_item_gone(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ItemId(id): ItemId,
) -> Response {
    let (item, account) = match item_and_account(&app, t.team.id, id).await {
        Ok(Some(found)) => found,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox item read"),
    };
    if !app.moderate_limiter.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    match meta_inbox::still_there(&app, &account, &item).await {
        Some(false) => {}
        Some(true) => return reply(StatusCode::CONFLICT, "still_there"),
        None => return reply(StatusCode::CONFLICT, "unknown"),
    }
    if let Err(e) = meta_inbox::settle_gone(&app, &item).await {
        return internal(e, "inbox item gone");
    }
    match find_item(&app.db, t.team.id, id).await {
        Ok(Some(i)) => match item_json(&app.db, i, app.meta.human_agent).await {
            Ok(i) => Json(i).into_response(),
            Err(e) => internal(e, "inbox item read"),
        },
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox item read"),
    }
}

async fn item_and_account(
    app: &AppState,
    team: Uuid,
    id: Uuid,
) -> Result<Option<(inbox_items::Model, social_accounts::Model)>, DbErr> {
    let Some(item) = find_item(&app.db, team, id).await? else {
        return Ok(None);
    };
    let account = social_accounts::Entity::find_by_id(item.social_account_id)
        .one(&app.db)
        .await?;
    Ok(account.map(|a| (item, a)))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ModerateInput {
    /// `hide`, `unhide`, `delete`, `like` or `unlike` on Facebook and Instagram; `hold`,
    /// `publish`, `reject`, `ban` or `delete_reply` on YouTube. The item's `moderation.can` says
    /// which work on it.
    pub action: String,
    /// `delete_reply` (YouTube): the reply (`replies[].id` of the item) to delete.
    pub reply_id: Option<Uuid>,
}

/// Moderates a Facebook or Instagram comment on the platform: hide or show it, delete it (owners
/// and admins only; the item becomes `done` and cannot be answered), or like it as the Page
/// (Instagram as the account). Needs `pages_manage_engagement` (Facebook) or `instagram_manage_comments`
/// and, for a like, `instagram_manage_engagement` (Instagram). Every member for the rest; at most 60 a minute per user. `200` with the item. `422` with `invalid_action`, or `not_supported` for an
/// action the item cannot take (a Bluesky item), or a Meta refusal worded as
/// for a reply (`meta_reconnect_required`, `meta_denied`, `meta_failed`, `rate_limited`).
#[utoipa::path(post, path = "/inbox-items/{id}/moderate", tag = "inbox",
    request_body = ModerateInput, params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Item), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error),
        (status = 429, body = Error)))]
async fn moderate_item(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ItemId(id): ItemId,
    Body(input): Body<ModerateInput>,
) -> Response {
    let item = match find_item(&app.db, t.team.id, id).await {
        Ok(Some(i)) => i,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox item read"),
    };
    let youtube = item.platform == "youtube";
    let wanted = input.action.trim();
    let meta_action = Moderate::parse(wanted).filter(|_| !youtube);
    let yt_action = youtube_inbox::Moderate::parse(wanted).filter(|_| youtube);
    let delete_reply = youtube && wanted == "delete_reply" && input.reply_id.is_some();
    if meta_action.is_none() && yt_action.is_none() && !delete_reply {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_action");
    }
    // Deleting, rejecting, banning and deleting a reply are for owners and admins.
    let destructive = meta_action == Some(Moderate::Delete)
        || delete_reply
        || matches!(
            yt_action,
            Some(youtube_inbox::Moderate::Reject | youtube_inbox::Moderate::Ban)
        );
    if destructive && !t.role.manages() {
        return forbidden();
    }
    let account = match social_accounts::Entity::find_by_id(item.social_account_id)
        .one(&app.db)
        .await
    {
        Ok(Some(a)) => a,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "account read"),
    };
    if !app.moderate_limiter.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let done = match (meta_action, yt_action, input.reply_id) {
        (Some(a), _, _) => meta_inbox::moderate(&app, &account, &item, a).await,
        (_, Some(a), _) => youtube_inbox::moderate(&app, &account, &item, a).await,
        (_, _, Some(reply)) => youtube_inbox::delete_reply(&app, &account, &item, reply).await,
        _ => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_action"),
    };
    match done {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return send_error(&e),
        Err(e) => return internal(e, "inbox moderation"),
    }
    match find_item(&app.db, t.team.id, id).await {
        Ok(Some(i)) => match item_json(&app.db, i, app.meta.human_agent).await {
            Ok(i) => Json(i).into_response(),
            Err(e) => internal(e, "inbox item read"),
        },
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox item read"),
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReactionInput {
    /// The emoji to react with (one to twelve characters, no letters or digits); a new one
    /// replaces the old. `null` takes the reaction back.
    pub emoji: Option<String>,
}

/// Reacts to a person's DM on Facebook or Instagram as the account with an emoji, or takes the
/// reaction back (Meta's Send API `react` and `unreact`, `pages_messaging` and
/// `instagram_manage_messages`). Every member; at most 60 a minute per user, shared with
/// moderation. `200` with the item (`my_reaction`). `422` with `invalid_emoji`, `not_supported`
/// for an item that is not such a DM, or a Meta refusal worded as for a reply
/// (`meta_reconnect_required`, `meta_denied`, `meta_failed`), or `429`.
#[utoipa::path(post, path = "/inbox-items/{id}/reaction", tag = "inbox",
    request_body = ReactionInput, params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Item), (status = 401, body = Error),
        (status = 404, body = Error), (status = 422, body = Error), (status = 429, body = Error)))]
async fn react_item(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ItemId(id): ItemId,
    Body(input): Body<ReactionInput>,
) -> Response {
    let emoji = input.emoji.as_deref().map(str::trim);
    if emoji.is_some_and(|e| !meta_inbox::valid_emoji(e)) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_emoji");
    }
    let item = match find_item(&app.db, t.team.id, id).await {
        Ok(Some(i)) => i,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "inbox item read"),
    };
    if !meta_inbox::reactable(&item) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "not_supported");
    }
    let account = match social_accounts::Entity::find_by_id(item.social_account_id)
        .one(&app.db)
        .await
    {
        Ok(Some(a)) => a,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "account read"),
    };
    if !app.moderate_limiter.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let done = if item.platform == "telegram" {
        crate::telegram_inbox::react(&app, &account, &item, emoji).await
    } else {
        meta_inbox::react(&app, &account, &item, emoji).await
    };
    match done {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return send_error(&e),
        Err(e) => return internal(e, "inbox reaction"),
    }
    match find_item(&app.db, t.team.id, id).await {
        Ok(Some(i)) => match item_json(&app.db, i, app.meta.human_agent).await {
            Ok(i) => Json(i).into_response(),
            Err(e) => internal(e, "inbox item read"),
        },
        Ok(None) => not_found(),
        Err(e) => internal(e, "inbox item read"),
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BulkModerateInput {
    /// The items to moderate: 1 to 200 ids, once each, all of the team's.
    pub ids: Vec<Uuid>,
    /// `hide`, `unhide` or `delete` on Facebook and Instagram comments, `hold` or `publish` on
    /// YouTube comments. `delete` is for owners and admins. A comment of another network, a DM or
    /// a like is skipped and named.
    pub action: String,
}

#[derive(Serialize, ToSchema)]
pub struct BulkModeratedItem {
    /// The item, as it was sent.
    pub id: Uuid,
    /// `hid`, `shown`, `deleted`, `held` or `published`; `unchanged` when it already was as
    /// asked; `skipped` when the action does not apply to it; or `failed`.
    pub state: String,
    /// Why it did not change: `already_hidden`, `already_visible`, `already_deleted`,
    /// `already_held`, `already_published`, `not_supported`, `rate_limited`,
    /// `youtube_write_budget`, `internal`, or the reason the network gave
    /// (`meta_reconnect_required`, `meta_failed`, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct BulkModerated {
    /// The action asked for, `hide` or `unhide`.
    pub action: String,
    /// One row per id, in the order the ids came.
    pub results: Vec<BulkModeratedItem>,
}

/// Moderates several comments at once, as `POST /inbox-items/{id}/moderate` does one: `hide`,
/// `unhide` or `delete` on Facebook and Instagram, `hold` or `publish` on YouTube. Each comment is
/// its own call to the network, so one refusal does not stop the rest: the answer carries one
/// result per id, `hid`, `shown`, `deleted`, `held` or `published`, or `unchanged` (already as
/// asked: `already_hidden`, `already_visible`, `already_held`, `already_published`), `skipped`
/// (`already_deleted` on the network, `not_supported` for another network, a DM or a like) or
/// `failed` with the network's code (`internal` for a local failure). `delete` is for owners and
/// admins, as with the single call (`403` otherwise); every other action is for any member. At
/// most 200 ids, once each, all of the team's; `404` with the `ids` that are not, before anything
/// changes. The same 60 a minute per user as the single call: past that, the rest answer
/// `rate_limited` and a second run finishes them, so a batch of 200 takes three runs. YouTube
/// spends 50 quota units a call and allows 40 a channel a Pacific day: once one answers
/// `youtube_write_budget`, the rest of that channel's answer it without asking.
#[utoipa::path(post, path = "/inbox-items/bulk-moderate", tag = "inbox",
    request_body = BulkModerateInput,
    responses((status = 200, body = BulkModerated), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = ForeignIds),
        (status = 422, body = Error)))]
async fn bulk_moderate(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(input): Body<BulkModerateInput>,
) -> Response {
    let unprocessable = |code| reply(StatusCode::UNPROCESSABLE_ENTITY, code);
    // What the action is, and which network's call it goes to.
    enum Action {
        Meta(Moderate),
        Youtube(youtube_inbox::Moderate),
    }
    let action = match input.action.trim() {
        "hide" => Action::Meta(Moderate::Hide),
        "unhide" => Action::Meta(Moderate::Unhide),
        "delete" => Action::Meta(Moderate::Delete),
        "hold" => Action::Youtube(youtube_inbox::Moderate::Hold),
        "publish" => Action::Youtube(youtube_inbox::Moderate::Publish),
        _ => return unprocessable("invalid_action"),
    };
    // Deleting a comment is for owners and admins, as with the single call; holding a YouTube
    // comment for review is not.
    if matches!(action, Action::Meta(Moderate::Delete)) && !t.role.manages() {
        return forbidden();
    }
    if input.ids.is_empty() || input.ids.len() > MAX_BULK {
        return unprocessable("invalid_ids");
    }
    // Once each, in the order sent, so the answer's rows line up with the request.
    let mut ids: Vec<Uuid> = Vec::with_capacity(input.ids.len());
    for id in &input.ids {
        if !ids.contains(id) {
            ids.push(*id);
        }
    }
    // Every id has to be the team's before anything changes on a network. One query, not one a
    // comment: a 200 id batch is the point of this call.
    let found = match inbox_items::Entity::find()
        .filter(inbox_items::Column::TeamId.eq(t.team.id))
        .filter(inbox_items::Column::Id.is_in(ids.clone()))
        .all(&app.db)
        .await
    {
        Ok(rows) => rows,
        Err(e) => return internal(e, "inbox item read"),
    };
    let by_id: HashMap<Uuid, inbox_items::Model> = found.into_iter().map(|i| (i.id, i)).collect();
    let missing: Vec<Uuid> = ids
        .iter()
        .filter(|id| !by_id.contains_key(id))
        .copied()
        .collect();
    if !missing.is_empty() {
        return not_found_ids(&missing);
    }
    // One read of the accounts they belong to, before anything goes to a network.
    let account_ids: HashSet<Uuid> = ids
        .iter()
        .filter_map(|id| by_id.get(id))
        .map(|i| i.social_account_id)
        .collect();
    let accounts: HashMap<Uuid, social_accounts::Model> = match social_accounts::Entity::find()
        .filter(social_accounts::Column::Id.is_in(account_ids.into_iter().collect::<Vec<_>>()))
        .all(&app.db)
        .await
    {
        Ok(rows) => rows.into_iter().map(|a| (a.id, a)).collect(),
        Err(e) => return internal(e, "account read"),
    };
    let mut results = Vec::with_capacity(ids.len());
    let mut out_of_budget = false;
    // YouTube's own budget (40 write calls a channel a Pacific day) is per channel: once one
    // account says it is spent, the rest of that channel's comments are told so without asking,
    // and another channel is untouched.
    let mut youtube_spent: HashSet<Uuid> = HashSet::new();
    for id in &ids {
        let item = by_id.get(id).expect("checked above");
        let youtube_comment = item.platform == "youtube" && item.kind == "comment";
        let skip = |state: &str, error: &str| BulkModeratedItem {
            id: item.id,
            state: state.to_owned(),
            error: Some(error.to_owned()),
        };
        // Each action belongs to one network, and the item's own `can` says whether it applies,
        // exactly as the single call reads it.
        let wanted = match action {
            Action::Meta(a) => a.as_str(),
            Action::Youtube(a) => a.as_str(),
        };
        // The actions this item offers, worked out from what it stores, as the single call does.
        let can = match action {
            Action::Meta(_) => meta_inbox::moderations(item).contains(&wanted),
            Action::Youtube(_) => youtube_inbox::moderations(item).contains(&wanted),
        };
        if !can {
            // Already as asked is worth saying: nothing was missed.
            let flag = |k: &str| item.moderation.get(k).and_then(|v| v.as_bool()) == Some(true);
            let already = match action {
                Action::Meta(Moderate::Hide) => flag("hidden"),
                Action::Meta(Moderate::Unhide) => {
                    item.moderation.get("hidden").is_some() && !flag("hidden")
                }
                Action::Meta(Moderate::Delete) => flag("deleted"),
                Action::Youtube(youtube_inbox::Moderate::Hold) => flag("held"),
                Action::Youtube(youtube_inbox::Moderate::Publish) => {
                    item.moderation.get("held").is_some() && !flag("held")
                }
                // Not reachable: only the five actions above are parsed.
                _ => false,
            };
            let code = match action {
                Action::Meta(Moderate::Hide) => "already_hidden",
                Action::Meta(Moderate::Unhide) => "already_visible",
                Action::Meta(Moderate::Delete) => "already_deleted",
                Action::Youtube(youtube_inbox::Moderate::Hold) => "already_held",
                Action::Youtube(youtube_inbox::Moderate::Publish) => "already_published",
                _ => "not_supported",
            };
            // Gone on the network: as asked when the action was delete, skipped for anything else.
            let gone = flag("deleted") || flag("rejected");
            results.push(
                if gone && !matches!(action, Action::Meta(Moderate::Delete)) {
                    skip("skipped", "already_deleted")
                } else if already {
                    skip("unchanged", code)
                } else {
                    skip("skipped", "not_supported")
                },
            );
            continue;
        }
        if youtube_comment && youtube_spent.contains(&item.social_account_id) {
            results.push(skip("failed", "youtube_write_budget"));
            continue;
        }
        // The budget is checked once per comment, as the single call does; once it is spent the
        // rest are told so rather than half done.
        if out_of_budget || !app.moderate_limiter.hit(&app.db, t.current.0.id).await {
            out_of_budget = true;
            results.push(skip("failed", "rate_limited"));
            continue;
        }
        let Some(account) = accounts.get(&item.social_account_id) else {
            results.push(skip("skipped", "not_supported"));
            continue;
        };
        let done = match action {
            Action::Meta(a) => meta_inbox::moderate(&app, account, item, a).await.map(|r| {
                (
                    r,
                    match a {
                        Moderate::Hide => "hid",
                        Moderate::Unhide => "shown",
                        _ => "deleted",
                    },
                )
            }),
            Action::Youtube(a) => youtube_inbox::moderate(&app, account, item, a)
                .await
                .map(|r| {
                    (
                        r,
                        match a {
                            youtube_inbox::Moderate::Hold => "held",
                            _ => "published",
                        },
                    )
                }),
        };
        results.push(match done {
            Ok((Ok(()), state)) => BulkModeratedItem {
                id: item.id,
                state: state.to_owned(),
                error: None,
            },
            Ok((Err(e), _)) => {
                let code = e.code();
                if code == "youtube_write_budget" {
                    youtube_spent.insert(item.social_account_id);
                }
                BulkModeratedItem {
                    id: item.id,
                    state: "failed".to_owned(),
                    error: Some(code.to_owned()),
                }
            }
            // A local failure on one comment does not take the answer away for the rest.
            Err(e) => {
                tracing::error!(error = %e, id = %item.id, "inbox bulk moderation step failed");
                BulkModeratedItem {
                    id: item.id,
                    state: "failed".to_owned(),
                    error: Some("internal".to_owned()),
                }
            }
        });
    }
    Json(BulkModerated {
        action: input.action.trim().to_owned(),
        results,
    })
    .into_response()
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list, create))
        .routes(routes!(update, destroy))
        .routes(routes!(items))
        .routes(routes!(count))
        .routes(routes!(comment_counts))
        .routes(routes!(bulk_change))
        .routes(routes!(bulk_moderate))
        .routes(routes!(queue_reply))
        .routes(routes!(check_item))
        .routes(routes!(settle_item_gone))
        .routes(routes!(refresh))
        .routes(routes!(show_reply_job))
        .routes(routes!(show_item, change_item))
        .routes(routes!(conversation))
        .routes(routes!(item_replies))
        .routes(routes!(thread))
        .routes(routes!(send_reply))
        .routes(routes!(moderate_item))
        .routes(routes!(react_item))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{v1, Route};
    vec![
        Route::get("/v1/inboxes", v1(super::MAX_BULK_BODY_BYTES), list),
        Route::get(
            "/v1/inboxes/{id}/items",
            v1(super::MAX_BULK_BODY_BYTES),
            items,
        ),
        Route::get(
            "/v1/inboxes/{id}/count",
            v1(super::MAX_BULK_BODY_BYTES),
            count,
        ),
        Route::get(
            "/v1/comments/counts",
            v1(super::MAX_BULK_BODY_BYTES),
            comment_counts,
        ),
        Route::get(
            "/v1/inbox-items/{id}",
            v1(super::MAX_BULK_BODY_BYTES),
            show_item,
        ),
        Route::get(
            "/v1/inbox-items/{id}/conversation",
            v1(super::MAX_BULK_BODY_BYTES),
            conversation,
        ),
        Route::get(
            "/v1/inbox-items/{id}/replies",
            v1(super::MAX_BULK_BODY_BYTES),
            item_replies,
        ),
        Route::get(
            "/v1/inbox-items/{id}/thread",
            v1(super::MAX_BULK_BODY_BYTES),
            thread,
        ),
        Route::get(
            "/v1/reply-jobs/{id}",
            v1(super::MAX_BULK_BODY_BYTES),
            show_reply_job,
        ),
        Route::post("/v1/inboxes", v1(super::MAX_BULK_BODY_BYTES), create),
        Route::put("/v1/inboxes/{id}", v1(super::MAX_BULK_BODY_BYTES), update),
        Route::delete("/v1/inboxes/{id}", v1(super::MAX_BULK_BODY_BYTES), destroy),
        Route::patch(
            "/v1/inbox-items/{id}",
            v1(super::MAX_BULK_BODY_BYTES),
            change_item,
        ),
        Route::patch(
            "/v1/inbox-items/bulk",
            v1(super::MAX_BULK_BODY_BYTES),
            bulk_change,
        ),
        Route::post(
            "/v1/inbox-items/{id}/reply",
            v1(super::MAX_BULK_BODY_BYTES),
            send_reply,
        ),
        Route::post(
            "/v1/inbox-items/{id}/reply-jobs",
            v1(super::MAX_BULK_BODY_BYTES),
            queue_reply,
        ),
        Route::post(
            "/v1/inbox-items/{id}/check",
            v1(super::MAX_BULK_BODY_BYTES),
            check_item,
        ),
        Route::post("/v1/inbox/refresh", v1(super::MAX_BULK_BODY_BYTES), refresh),
        Route::post(
            "/v1/inbox-items/{id}/gone",
            v1(super::MAX_BULK_BODY_BYTES),
            settle_item_gone,
        ),
        Route::post(
            "/v1/inbox-items/{id}/moderate",
            v1(super::MAX_BULK_BODY_BYTES),
            moderate_item,
        ),
        Route::post(
            "/v1/inbox-items/{id}/reaction",
            v1(super::MAX_BULK_BODY_BYTES),
            react_item,
        ),
        Route::post(
            "/v1/inbox-items/bulk-moderate",
            v1(super::MAX_BULK_BODY_BYTES),
            bulk_moderate,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scope_of_a_grouped_page_is_written_for_every_alias_it_uses() {
        let mut values = Vec::new();
        let f = Filters {
            kinds: vec!["dm".into()],
            keywords: vec!["hi".into()],
            unanswered: true,
        };
        let scope = inbox::filter_sql(Some(Uuid::nil()), &f, &mut values)
            + inbox::NOT_ACTIVITY
            + " AND EXISTS (SELECT 1 FROM contact_tags ct WHERE ct.contact_id = i.contact_id)";
        for alias in ["h", "n"] {
            let other = scope_as(&scope, alias);
            assert!(!other.contains(" i.") && !other.contains("(i."), "{other}");
            assert!(other.contains(&format!("{alias}.contact_id")), "{other}");
            assert!(other.contains("ia.inbox_id"), "{other}");
        }
        for state in [None, Some("open"), Some("done")] {
            let sql = grouped_sql(&scope, " AND i.conv_open > 0", "TRUE", 51, state);
            assert!(sql.contains("UNION ALL") && sql.contains("LIMIT $51"));
            assert_eq!(sql.contains("SELECT DISTINCT o."), state == Some("open"));
        }
    }

    #[test]
    fn a_search_makes_every_conversation_prove_a_matching_dm() {
        let hit = "(i.text ILIKE $2 OR i.author_name ILIKE $2 OR i.author_handle ILIKE $2)";
        let mut values = Vec::new();
        let scope = inbox::filter_sql(Some(Uuid::nil()), &Filters::default(), &mut values)
            + inbox::NOT_ACTIVITY;
        let probe = "EXISTS (SELECT 1 FROM inbox_items o WHERE o.team_id = $1";
        for state in [None, Some("done")] {
            let sql = grouped_sql(&scope, " AND i.conv_hit", hit, 51, state);
            assert_eq!(sql.matches(probe).count(), 1, "{sql}");
            // The probe joins on the head's conversation, keeps the scope and tests `o`'s text.
            assert!(
                sql.contains(
                    "o.contact_id = h.contact_id AND o.social_account_id = h.social_account_id \
                     AND (o.text ILIKE $2 OR o.author_name ILIKE $2 OR o.author_handle ILIKE $2))"
                ),
                "{sql}"
            );
            assert!(
                sql.contains("o.kind NOT IN ('follow', 'like', 'repost')"),
                "{sql}"
            );
            // It sits in the conversations arm (before the closing of `heads`), and the head
            // is still the newest of the scope.
            assert!(sql.contains("(n.received_at, n.id) > (h.received_at, h.id)) AND EXISTS"));
            // No search: no probe, the page is what it was.
            let plain = grouped_sql(&scope, "", "TRUE", 51, state);
            assert!(!plain.contains(probe), "{plain}");
        }
        // Open conversations are found from their open DMs and left alone by a search.
        let open = grouped_sql(&scope, " AND i.conv_hit", hit, 51, Some("open"));
        assert!(
            open.contains("SELECT DISTINCT o.") && !open.contains(probe),
            "{open}"
        );
    }

    #[test]
    fn item_pages_filter_then_page() {
        let team = Uuid::now_v7();
        let f = Filters {
            kinds: vec!["dm".into()],
            ..Filters::default()
        };
        let n = Narrow {
            state: Some("open"),
            kind: Some("dm"),
            cursor: Some(Uuid::nil()),
            ..Narrow::default()
        };
        let stmt = items_sql(team, Some(Uuid::nil()), &f, &n, 50, false);
        assert_eq!(
            stmt.sql,
            "SELECT i.* FROM inbox_items i WHERE i.team_id = $1 AND EXISTS (SELECT 1 FROM \
             inbox_accounts ia WHERE ia.inbox_id = $2 AND ia.social_account_id = i.social_account_id) \
             AND i.kind IN ($3) AND i.kind = $4 AND i.state = $5 AND (i.received_at, i.id) < \
             (SELECT c.received_at, c.id FROM inbox_items c WHERE c.id = $6 AND c.team_id = $1) \
             ORDER BY i.received_at DESC, i.id DESC LIMIT $7"
        );
        let values = stmt.values.unwrap().0;
        assert_eq!(values.len(), 7);
        assert_eq!(values[6], Value::from(51i64));
        // No kind: follows are left out. A search is one bound, escaped pattern.
        let n = Narrow {
            q: Some("50%_off"),
            ..Narrow::default()
        };
        let stmt = items_sql(team, None, &Filters::default(), &n, 10, false);
        assert_eq!(
            stmt.sql,
            "SELECT i.* FROM inbox_items i WHERE i.team_id = $1 AND i.kind NOT IN ('follow', 'like', 'repost') \
             AND (i.text ILIKE $2 OR i.author_name ILIKE $2 OR i.author_handle ILIKE $2) \
             ORDER BY i.received_at DESC, i.id DESC LIMIT $3"
        );
        assert_eq!(
            stmt.values.unwrap().0[1],
            Value::from("%50\\%\\_off%".to_owned())
        );
        // A contact tag and an assignee each narrow further.
        let n = Narrow {
            tag: Some("vip"),
            assigned: Some(None),
            ..Narrow::default()
        };
        let stmt = items_sql(team, None, &Filters::default(), &n, 10, false);
        assert!(stmt.sql.contains(
            " AND EXISTS (SELECT 1 FROM contact_tags ct WHERE ct.contact_id = i.contact_id \
             AND ct.tag = $2) AND i.assigned_to IS NULL ORDER BY"
        ));
        let n = Narrow {
            assigned: Some(Some(Uuid::nil())),
            ..Narrow::default()
        };
        let stmt = items_sql(team, None, &Filters::default(), &n, 10, false);
        assert!(stmt.sql.contains(" AND i.assigned_to = $2 ORDER BY"));
        // One account, within the inbox's.
        let n = Narrow {
            account: Some(Uuid::nil()),
            ..Narrow::default()
        };
        let stmt = items_sql(team, None, &Filters::default(), &n, 10, false);
        assert!(
            stmt.sql
                .contains(" AND i.kind NOT IN ('follow', 'like', 'repost') AND i.social_account_id = $2 ORDER BY"),
            "{}",
            stmt.sql
        );
        // One network, and one account of it.
        let n = Narrow {
            platform: Some("bluesky"),
            ..Narrow::default()
        };
        let stmt = items_sql(team, None, &Filters::default(), &n, 10, false);
        assert!(
            stmt.sql.contains(
                " AND i.kind NOT IN ('follow', 'like', 'repost') AND i.platform = $2 ORDER BY"
            ),
            "{}",
            stmt.sql
        );
        assert_eq!(stmt.values.unwrap().0[1], Value::from("bluesky".to_owned()));
        let n = Narrow {
            account: Some(Uuid::nil()),
            platform: Some("bluesky"),
            ..Narrow::default()
        };
        let stmt = items_sql(team, None, &Filters::default(), &n, 10, false);
        assert!(
            stmt.sql
                .contains(" AND i.social_account_id = $2 AND i.platform = $3 ORDER BY"),
            "{}",
            stmt.sql
        );
    }

    #[test]
    fn the_count_takes_the_lists_where_without_its_paging() {
        let team = Uuid::now_v7();
        let f = Filters {
            kinds: vec!["dm".into()],
            ..Filters::default()
        };
        let n = Narrow {
            state: Some("open"),
            kind: Some("dm"),
            q: Some("hi"),
            tag: Some("vip"),
            assigned: Some(Some(Uuid::nil())),
            account: Some(Uuid::nil()),
            platform: Some("bluesky"),
            ..Narrow::default()
        };
        let list = items_sql(team, Some(Uuid::nil()), &f, &n, 50, false);
        let count = count_sql(team, Some(Uuid::nil()), &f, &n);
        // The same `WHERE` as the page, without its ORDER BY and LIMIT.
        let where_of = list.sql.split_once(" ORDER BY").unwrap().0;
        assert_eq!(count.sql, where_of.replace("SELECT i.*", "SELECT COUNT(*)"));
        // One bound value fewer: the page's `limit`.
        assert_eq!(
            count.values.unwrap().0.len() + 1,
            list.values.unwrap().0.len()
        );
        // A grouped page narrows its conversations; a count never groups, so the grouped
        // spelling (`conv_open`, `conv_hit`) never reaches it.
        let count = count_sql(team, None, &Filters::default(), &Narrow::default());
        assert_eq!(
            count.sql,
            "SELECT COUNT(*) FROM inbox_items i WHERE i.team_id = $1 \
             AND i.kind NOT IN ('follow', 'like', 'repost')"
        );
    }

    #[test]
    fn held_sql_decides_each_inbox_like_its_list() {
        let f = Filters {
            keywords: vec!["Grüße".into()],
            ..Filters::default()
        };
        let stmt = held_sql(&[Uuid::nil()], &[(Uuid::nil(), f)]);
        assert_eq!(
            stmt.sql,
            "SELECT i.id, COALESCE(TRUE AND EXISTS (SELECT 1 FROM inbox_accounts ia \
             WHERE ia.inbox_id = $2 AND ia.social_account_id = i.social_account_id) \
             AND (i.text ILIKE $3), false) AS c0 FROM inbox_items i WHERE i.id IN ($1)"
        );
    }

    #[test]
    fn open_counts_are_one_query() {
        let f = Filters {
            kinds: vec!["dm".into()],
            ..Filters::default()
        };
        let stmt = open_counts_sql(
            Uuid::nil(),
            &[(None, Filters::default()), (Some(Uuid::nil()), f)],
        );
        assert_eq!(
            stmt.sql,
            "SELECT COUNT(*) FILTER (WHERE TRUE) AS c0, \
             COUNT(*) FILTER (WHERE i.kind = 'dm') AS d0, \
             COUNT(*) FILTER (WHERE i.kind IN ('comment', 'mention')) AS m0, \
             COUNT(*) FILTER (WHERE TRUE AND EXISTS (SELECT 1 FROM inbox_accounts ia \
             WHERE ia.inbox_id = $2 AND ia.social_account_id = i.social_account_id) \
             AND i.kind IN ($3)) AS c1, \
             COUNT(*) FILTER (WHERE i.kind = 'dm' AND EXISTS (SELECT 1 FROM inbox_accounts ia \
             WHERE ia.inbox_id = $2 AND ia.social_account_id = i.social_account_id) \
             AND i.kind IN ($3)) AS d1, \
             COUNT(*) FILTER (WHERE i.kind IN ('comment', 'mention') AND EXISTS (SELECT 1 \
             FROM inbox_accounts ia WHERE ia.inbox_id = $2 \
             AND ia.social_account_id = i.social_account_id) AND i.kind IN ($3)) AS m1 \
             FROM inbox_items i WHERE i.team_id = $1 AND i.state = 'open' AND i.kind NOT IN ('follow', 'like', 'repost')"
        );
    }
}
