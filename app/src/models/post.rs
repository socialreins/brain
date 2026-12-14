use chrono::{DateTime, FixedOffset};
use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

use super::{chrono_of, timestamp_of};

#[model(table = "posts")]
#[derive(Default)]
pub struct Post {
    pub id: Uuid,
    /// The number web pages use (`/t/<team>/posts/48213`): one counter over every team, set by the
    /// column's identity, so an insert leaves it `NotSet`.
    #[default]
    pub number: i64,
    pub team_id: Uuid,
    pub social_set_id: Uuid,
    /// `bluesky` today; the CHECK also allows the platforms still to come.
    pub platform: String,
    #[default]
    pub body: String,
    /// A JSON list of public `https://` URLs.
    #[default]
    pub media: serde_json::Value,
    /// Alt texts parallel to `media`; null for none.
    pub media_alt: Option<serde_json::Value>,
    /// `draft`, `scheduled`, `queued`, `published`, `failed` or `deleted`.
    pub status: String,
    pub scheduled_at: Option<Timestamp>,
    pub published_at: Option<Timestamp>,
    pub error: Option<String>,
    /// The post holds a hit of its team's daily publish cap.
    #[default]
    pub quota_reserved: bool,
    pub created_by: Option<Uuid>,
    /// Shared by the posts of one `POST /v1/post-groups` call; `None` for a single post.
    pub group_id: Option<Uuid>,
    /// Follow-up parts of a thread, `[{body, media}]`, each a reply to the one before.
    #[default]
    pub thread: serde_json::Value,
    /// Text the account comments on the published post (Facebook, Instagram, LinkedIn, YouTube).
    pub first_comment: Option<String>,
    /// Cover image URL for a post's one video (Instagram, Facebook, YouTube).
    pub cover: Option<String>,
    /// TikTok settings (`connectors::tiktok::Options`); null for none.
    pub tiktok: Option<serde_json::Value>,
    /// YouTube settings (`connectors::youtube::Options`); null for none (private).
    pub youtube: Option<serde_json::Value>,
    /// Pinterest settings (`connectors::pinterest::Options`); null for none.
    pub pinterest: Option<serde_json::Value>,
    /// Instagram settings (`connectors::meta::InstagramOptions`); null for none (a normal post).
    pub instagram: Option<serde_json::Value>,
    /// The post's own UTM template (`utm::Template`) over its team's; null for none.
    pub utm: Option<serde_json::Value>,
    /// Whether the post's links go out as short links (`short_links.rs`), settled when the post
    /// is saved; null (a post made before the setting, or by an older brain) is off.
    pub short_links: Option<bool>,
    /// The targets were created (one per account of the platform in the set); a retry never
    /// adds more.
    #[default]
    pub fanned_out: bool,
    /// `pending`, `approved` or `rejected`; null when no approval was asked. The publish tick
    /// reads it only while `teams.require_approval` is on.
    pub approval: Option<String>,
    pub approval_note: Option<String>,
    /// Who approved or rejected it; null for an API token.
    pub approval_by: Option<Uuid>,
    pub approval_at: Option<Timestamp>,
    /// The repeat rule (`repeat::Repeat`); null for none. Only a `scheduled` post has one.
    pub repeat: Option<serde_json::Value>,
    /// The social accounts it goes to, a JSON list of ids of its platform in its set; null for
    /// every one of them.
    pub account_ids: Option<serde_json::Value>,
    /// A live process holds one of its team's publishing places until this time (decision 0009):
    /// set on claim, renewed every 30 s, null once nothing runs the post.
    pub lease_until: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Post {
    /// The row a SeaORM statement returned (`SELECT *` or `RETURNING *`), for the statements that
    /// run in a SeaORM transaction.
    pub fn from_result(r: &crate::database::QueryResult) -> Result<Self, crate::database::DbErr> {
        Ok(Self {
            id: r.try_get("", "id")?,
            number: r.try_get("", "number")?,
            team_id: r.try_get("", "team_id")?,
            social_set_id: r.try_get("", "social_set_id")?,
            platform: r.try_get("", "platform")?,
            body: r.try_get("", "body")?,
            media: r.try_get("", "media")?,
            media_alt: r.try_get("", "media_alt")?,
            status: r.try_get("", "status")?,
            scheduled_at: r
                .try_get::<Option<DateTime<FixedOffset>>>("", "scheduled_at")?
                .map(timestamp_of),
            published_at: r
                .try_get::<Option<DateTime<FixedOffset>>>("", "published_at")?
                .map(timestamp_of),
            error: r.try_get("", "error")?,
            quota_reserved: r.try_get("", "quota_reserved")?,
            created_by: r.try_get("", "created_by")?,
            group_id: r.try_get("", "group_id")?,
            thread: r.try_get("", "thread")?,
            first_comment: r.try_get("", "first_comment")?,
            cover: r.try_get("", "cover")?,
            tiktok: r.try_get("", "tiktok")?,
            youtube: r.try_get("", "youtube")?,
            pinterest: r.try_get("", "pinterest")?,
            instagram: r.try_get("", "instagram")?,
            utm: r.try_get("", "utm")?,
            short_links: r.try_get("", "short_links")?,
            fanned_out: r.try_get("", "fanned_out")?,
            approval: r.try_get("", "approval")?,
            approval_note: r.try_get("", "approval_note")?,
            approval_by: r.try_get("", "approval_by")?,
            approval_at: r
                .try_get::<Option<DateTime<FixedOffset>>>("", "approval_at")?
                .map(timestamp_of),
            repeat: r.try_get("", "repeat")?,
            account_ids: r.try_get("", "account_ids")?,
            lease_until: r
                .try_get::<Option<DateTime<FixedOffset>>>("", "lease_until")?
                .map(timestamp_of),
            created_at: timestamp_of(r.try_get::<DateTime<FixedOffset>>("", "created_at")?),
            updated_at: timestamp_of(r.try_get::<DateTime<FixedOffset>>("", "updated_at")?),
            ..Self::default()
        })
    }
}

impl Post {
    /// The team's post `id`.
    pub async fn of_team(team_id: Uuid, id: Uuid) -> laravel::Result<Option<Self>> {
        Self::query()
            .filter(Self::id.eq(id))
            .filter(Self::team_id.eq(team_id))
            .first()
            .await
    }
}

impl Post {
    /// Inserts the post on a SeaORM transaction, every column but `number` (the table's identity
    /// gives it one), and returns the stored row.
    pub async fn insert_on(
        &self,
        db: &impl crate::database::ConnectionTrait,
    ) -> Result<Self, crate::database::DbErr> {
        let row = db
            .query_one_raw(crate::database::Statement::from_sql_and_values(
                crate::database::DbBackend::Postgres,
                "INSERT INTO posts (id, team_id, social_set_id, platform, body, media, media_alt, status, scheduled_at, published_at, error, quota_reserved, created_by, group_id, thread, first_comment, cover, tiktok, youtube, pinterest, instagram, utm, short_links, fanned_out, approval, approval_note, approval_by, approval_at, repeat, account_ids, lease_until, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, $28, $29, $30, $31, $32, $33) RETURNING *",
                [
            self.id.into(),
            self.team_id.into(),
            self.social_set_id.into(),
            self.platform.clone().into(),
            self.body.clone().into(),
            self.media.clone().into(),
            self.media_alt.clone().into(),
            self.status.clone().into(),
            self.scheduled_at.map(chrono_of).into(),
            self.published_at.map(chrono_of).into(),
            self.error.clone().into(),
            self.quota_reserved.into(),
            self.created_by.into(),
            self.group_id.into(),
            self.thread.clone().into(),
            self.first_comment.clone().into(),
            self.cover.clone().into(),
            self.tiktok.clone().into(),
            self.youtube.clone().into(),
            self.pinterest.clone().into(),
            self.instagram.clone().into(),
            self.utm.clone().into(),
            self.short_links.into(),
            self.fanned_out.into(),
            self.approval.clone().into(),
            self.approval_note.clone().into(),
            self.approval_by.into(),
            self.approval_at.map(chrono_of).into(),
            self.repeat.clone().into(),
            self.account_ids.clone().into(),
            self.lease_until.map(chrono_of).into(),
            chrono_of(self.created_at).into(),
            chrono_of(self.updated_at).into(),
                ],
            ))
            .await?
            .ok_or_else(|| crate::database::DbErr::RecordNotInserted)?;
        Self::from_result(&row)
    }
}

impl Post {
    /// Posts of a set that is not deleted, as a condition.
    pub fn in_live_set() -> impl laravel::db::IntoCondition {
        laravel::db::raw!(
            "posts.social_set_id IN (SELECT id FROM social_sets WHERE deleted_at IS NULL)"
        )
    }
}

impl Post {
    /// The rows of a `SELECT * FROM posts ...` statement run on a SeaORM connection or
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
