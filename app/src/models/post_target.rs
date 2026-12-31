use chrono::{DateTime, FixedOffset};
use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

use super::timestamp_of;

#[model(table = "post_targets")]
#[derive(Default)]
pub struct PostTarget {
    pub id: Uuid,
    pub post_id: Uuid,
    /// `null` once the account was disconnected.
    pub social_account_id: Option<Uuid>,
    /// `pending`, `publishing`, `published`, `failed` or `deleted`.
    pub status: String,
    /// The platform's id for the published post, e.g. a Bluesky `at://` URI.
    pub remote_id: Option<String>,
    pub remote_url: Option<String>,
    pub error: Option<String>,
    pub published_at: Option<Timestamp>,
    /// Bluesky's content hash of the root post, which a reply names with its URI.
    pub remote_cid: Option<String>,
    /// The thread parts published so far, in order: `[{remote_id, cid, remote_url,
    /// published_at}]`.
    #[default]
    pub parts: serde_json::Value,
    /// The first comment: `None` not tried, `posting`, `posted` or `failed`.
    pub comment_status: Option<String>,
    pub comment_id: Option<String>,
    pub comment_error: Option<String>,
    /// Why the cover image could not be set on the published video (a warning).
    pub cover_error: Option<String>,
    /// Why a network did not get the images' alt text (a warning; the post went out without it).
    pub alt_error: Option<String>,
    /// The network kept the published post more private than the post asked, and how.
    pub visibility_note: Option<String>,
    /// A target waiting for its one automatic retry is not claimed before this.
    pub retry_at: Option<Timestamp>,
    /// The target was sent again once automatically, after an error that sent nothing.
    #[default]
    pub retried: bool,
    /// How the post the mentioned one went out here: `quote`, `repost` or `None`.
    pub share: Option<String>,
    /// The quoted or reposted post's id on the platform, and its Bluesky cid.
    pub shared_id: Option<String>,
    pub shared_cid: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl PostTarget {
    /// The row a SeaORM statement returned (`SELECT *` or `RETURNING *`), for the statements that
    /// run in a SeaORM transaction.
    pub fn from_result(r: &crate::database::QueryResult) -> Result<Self, crate::database::DbErr> {
        Ok(Self {
            id: r.try_get("", "id")?,
            post_id: r.try_get("", "post_id")?,
            social_account_id: r.try_get("", "social_account_id")?,
            status: r.try_get("", "status")?,
            remote_id: r.try_get("", "remote_id")?,
            remote_url: r.try_get("", "remote_url")?,
            error: r.try_get("", "error")?,
            published_at: r
                .try_get::<Option<DateTime<FixedOffset>>>("", "published_at")?
                .map(timestamp_of),
            remote_cid: r.try_get("", "remote_cid")?,
            parts: r.try_get("", "parts")?,
            comment_status: r.try_get("", "comment_status")?,
            comment_id: r.try_get("", "comment_id")?,
            comment_error: r.try_get("", "comment_error")?,
            cover_error: r.try_get("", "cover_error")?,
            alt_error: r.try_get("", "alt_error")?,
            visibility_note: r.try_get("", "visibility_note")?,
            retry_at: r
                .try_get::<Option<DateTime<FixedOffset>>>("", "retry_at")?
                .map(timestamp_of),
            retried: r.try_get("", "retried")?,
            share: r.try_get("", "share")?,
            shared_id: r.try_get("", "shared_id")?,
            shared_cid: r.try_get("", "shared_cid")?,
            created_at: timestamp_of(r.try_get::<DateTime<FixedOffset>>("", "created_at")?),
            updated_at: timestamp_of(r.try_get::<DateTime<FixedOffset>>("", "updated_at")?),
            ..Self::default()
        })
    }
}

impl PostTarget {
    /// The rows of a `SELECT * FROM post_targets ...` statement run on a SeaORM connection or
    /// transaction, for the statements that must see the transaction's own writes.
    pub async fn select_on(
        db: &impl crate::database::ConnectionTrait,
        sql: &str,
        values: Vec<crate::database::Value>,
    ) -> Result<Vec<Self>, crate::database::DbErr> {
        db.query_all_raw(crate::database::Statement::from_sql_and_values(
            crate::database::DbBackend::Postgres,
            sql,
            values,
        ))
        .await?
        .iter()
        .map(Self::from_result)
        .collect()
    }
}
