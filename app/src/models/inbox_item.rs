use chrono::{DateTime, FixedOffset};
use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

use super::timestamp_of;

/// A comment, mention or direct message that reached one of a team's accounts: the inbox
/// (`http::handlers::inbox`, `services::inbox`). Filled by `services::inbox::store`, one row per
/// remote message (`remote_id` is unique per account).
#[model(table = "inbox_items")]
#[derive(Default)]
pub struct InboxItem {
    pub id: Uuid,
    /// The number web addresses use: one counter over every team, set by the column's identity.
    #[default]
    pub number: i64,
    pub team_id: Uuid,
    pub social_account_id: Uuid,
    pub platform: String,
    /// `comment`, `mention` or `dm`.
    pub kind: String,
    pub remote_id: String,
    pub remote_cid: Option<String>,
    pub parent_remote_id: Option<String>,
    pub root_remote_id: Option<String>,
    pub root_remote_cid: Option<String>,
    pub convo_id: Option<String>,
    pub post_id: Option<Uuid>,
    pub author_id: String,
    pub author_handle: Option<String>,
    pub author_name: Option<String>,
    pub author_avatar: Option<String>,
    pub text: String,
    pub received_at: Timestamp,
    pub state: String,
    pub replied_at: Option<Timestamp>,
    pub permalink: Option<String>,
    pub story_reply: bool,
    pub story_id: Option<String>,
    pub story_url: Option<String>,
    pub button_payload: Option<String>,
    pub contact_id: Option<Uuid>,
    pub assigned_to: Option<Uuid>,
    pub automated_at: Option<Timestamp>,
    /// What the item carries besides text: `inbox::Attachment`s, https links only.
    pub attachments: serde_json::Value,
    /// What was done to a Meta comment from the inbox: `hidden`, `liked`, `deleted`.
    pub moderation: serde_json::Value,
    pub ai_draft: Option<String>,
    pub read_by_them_at: Option<Timestamp>,
    #[default]
    pub created_at: Timestamp,
}

impl InboxItem {
    /// The team's item `id`.
    pub async fn of_team(team_id: Uuid, id: Uuid) -> laravel::Result<Option<Self>> {
        Self::query()
            .filter(Self::id.eq(id))
            .filter(Self::team_id.eq(team_id))
            .first()
            .await
    }
}

impl InboxItem {
    /// The item in a row a SeaORM statement returned (`SELECT i.*`), for the statements that run in
    /// a SeaORM transaction or are assembled at run time.
    pub fn from_result(r: &crate::database::QueryResult) -> Result<Self, crate::database::DbErr> {
        Ok(Self {
            id: r.try_get("", "id")?,
            number: r.try_get("", "number")?,
            team_id: r.try_get("", "team_id")?,
            social_account_id: r.try_get("", "social_account_id")?,
            platform: r.try_get("", "platform")?,
            kind: r.try_get("", "kind")?,
            remote_id: r.try_get("", "remote_id")?,
            remote_cid: r.try_get("", "remote_cid")?,
            parent_remote_id: r.try_get("", "parent_remote_id")?,
            root_remote_id: r.try_get("", "root_remote_id")?,
            root_remote_cid: r.try_get("", "root_remote_cid")?,
            convo_id: r.try_get("", "convo_id")?,
            post_id: r.try_get("", "post_id")?,
            author_id: r.try_get("", "author_id")?,
            author_handle: r.try_get("", "author_handle")?,
            author_name: r.try_get("", "author_name")?,
            author_avatar: r.try_get("", "author_avatar")?,
            text: r.try_get("", "text")?,
            received_at: timestamp_of(r.try_get::<DateTime<FixedOffset>>("", "received_at")?),
            state: r.try_get("", "state")?,
            replied_at: r
                .try_get::<Option<DateTime<FixedOffset>>>("", "replied_at")?
                .map(timestamp_of),
            permalink: r.try_get("", "permalink")?,
            story_reply: r.try_get("", "story_reply")?,
            story_id: r.try_get("", "story_id")?,
            story_url: r.try_get("", "story_url")?,
            button_payload: r.try_get("", "button_payload")?,
            contact_id: r.try_get("", "contact_id")?,
            assigned_to: r.try_get("", "assigned_to")?,
            automated_at: r
                .try_get::<Option<DateTime<FixedOffset>>>("", "automated_at")?
                .map(timestamp_of),
            attachments: r.try_get("", "attachments")?,
            moderation: r.try_get("", "moderation")?,
            ai_draft: r.try_get("", "ai_draft")?,
            read_by_them_at: r
                .try_get::<Option<DateTime<FixedOffset>>>("", "read_by_them_at")?
                .map(timestamp_of),
            created_at: timestamp_of(r.try_get::<DateTime<FixedOffset>>("", "created_at")?),
            ..Self::default()
        })
    }
}
