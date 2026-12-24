//! What `inbox` accepts: the bodies and queries its handlers read.
use crate::http::requests::teams::present;
use crate::services::inbox::Filters;
use chrono::{DateTime, FixedOffset, NaiveDate};
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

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

#[derive(Default, Deserialize, IntoParams)]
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

/// The filters the Comments counts share with the list: the ones that do not name a chip's own
/// number (`unanswered`, `assigned`, `hidden` and the network are the counts themselves).
#[derive(Deserialize, IntoParams)]
pub struct CommentCountsQuery {
    /// `open` or `done`; both when absent.
    pub state: Option<String>,
    /// Case-insensitive search in the text and the author's name and handle, 1 to 100
    /// characters after trimming.
    pub q: Option<String>,
    /// Only comments and mentions whose author's contact has this tag.
    pub tag: Option<String>,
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

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ModerateInput {
    /// `hide`, `unhide`, `delete`, `like` or `unlike` on Facebook and Instagram; `like` or
    /// `unlike` on a LinkedIn Page's comment; `hold`,
    /// `publish`, `reject`, `ban` or `delete_reply` on YouTube. The item's `moderation.can` says
    /// which work on it.
    pub action: String,
    /// `delete_reply` (YouTube): the reply (`replies[].id` of the item) to delete.
    pub reply_id: Option<Uuid>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReactionInput {
    /// The emoji to react with (one to twelve characters, no letters or digits); a new one
    /// replaces the old. `null` takes the reaction back.
    pub emoji: Option<String>,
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
