//! What `inbox` answers: the shapes its handlers serialise.
use crate::services::inbox::{self, Filters};
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use utoipa::ToSchema;
use uuid::Uuid;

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
    /// Messenger, Instagram and Telegram: the reactions people put on it, one each, oldest first.
    pub reactions: Vec<Reaction>,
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
    /// A reply to it queued or sending: after a reload the web app shows it as Sending and polls
    /// `GET /v1/reply-jobs/{id}`. Absent when nothing is on its way.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_reply: Option<PendingReply>,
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
    /// Facebook, Instagram, YouTube and LinkedIn comments: what was done to it from the inbox and what may still be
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
    /// Whether `POST /inbox-items/{id}/reaction` applies: a person's DM on Facebook or Instagram
    /// that Meta has a message of theirs behind (not `react_blocked`).
    pub can_react: bool,
    /// Why a DM that looks reactable is not: `comment_chat`, the chat Facebook made from the
    /// person's comment (its notice, and the copy of the comment shown as a message). Meta takes
    /// a reaction once they message the Page. Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub react_blocked: Option<&'static str>,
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

/// What was done to a comment on the network from the inbox, and what may be.
#[derive(Serialize, ToSchema)]
pub struct Moderation {
    pub hidden: bool,
    /// Liked as the Page (Facebook, LinkedIn) or as the account (Instagram).
    pub liked: bool,
    /// Deleted on the platform; the item is `done` and cannot be answered.
    pub deleted: bool,
    /// Actions that work on it now: `hide` or `unhide`, `delete`, and `like` or `unlike` (the
    /// only ones on LinkedIn). Deleting needs an owner or admin.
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

#[derive(Serialize, ToSchema)]
pub struct ConversationPage {
    /// Oldest first, each with its `replies`.
    pub items: Vec<Item>,
    /// Older items are left: ask again with `before` set to the first item's id.
    pub has_more: bool,
}

#[derive(Serialize, ToSchema)]
pub struct ReplyItems {
    /// The comment's replies stored as items of the team, at any depth, oldest first, each with
    /// its `parent_remote_id` to nest it. At most 200.
    pub items: Vec<Item>,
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

/// A reply to an item that is queued or sending: what it will post and its job.
#[derive(Serialize, ToSchema)]
pub struct PendingReply {
    pub id: Uuid,
    /// `queued` or `sending`.
    pub state: String,
    pub input: ReplyInput,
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

/// Whether a Facebook or Instagram comment is still on the network.
#[derive(Serialize, ToSchema)]
pub struct StillThere {
    /// `false` only when Meta says the comment does not exist; `null` when it cannot be told
    /// (not a Facebook or Instagram comment, a token Meta refused, Meta out of reach).
    pub exists: Option<bool>,
}

/// What a refresh did.
#[derive(Serialize, ToSchema)]
pub struct Refreshed {
    /// Facebook and Instagram accounts read now.
    pub accounts: usize,
    /// Items that were new.
    pub added: usize,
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
