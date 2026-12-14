use chrono::{DateTime, FixedOffset};
use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

use super::timestamp_of;

/// A network account a team connected (`http::handlers::connections` and one handler per
/// network). The token is sealed by `socialreins_core::crypto::Cipher`; never log it or send it to
/// a client. The table has more columns (the ingest cursors and the like); they are read and
/// written by statement where a service needs them.
#[model(table = "social_accounts")]
#[derive(Default)]
pub struct SocialAccount {
    pub id: Uuid,
    pub team_id: Uuid,
    /// `bluesky`, `facebook`, `instagram`, `threads`, `linkedin`, `x`, ...
    pub provider: String,
    /// The platform's id for the account, e.g. a Bluesky DID.
    pub external_id: String,
    pub handle: Option<String>,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    /// Sealed by `socialreins_core::crypto::Cipher`.
    pub access_token: Vec<u8>,
    pub token_expires_at: Option<Timestamp>,
    #[default]
    pub meta: serde_json::Value,
    /// The app password may read and send DMs (Bluesky: "Allow access to your direct messages").
    #[default]
    pub dm_access: bool,
    /// The composer ticks the account for a new post (`PUT /connections/{id}/default`).
    #[default]
    pub post_by_default: bool,
    /// Ingest cursors: the newest notification and DM already read.
    pub notifications_seen_at: Option<Timestamp>,
    pub messages_seen_at: Option<Timestamp>,
    /// The platform refused the stored password at ingest; ingest pauses for an hour.
    pub inbox_error_at: Option<Timestamp>,
    pub created_by: Option<Uuid>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl SocialAccount {
    /// The account in a row a SeaORM statement returned (`SELECT *` or `RETURNING *`), for the
    /// statements that run in a SeaORM transaction.
    pub fn from_result(r: &crate::database::QueryResult) -> Result<Self, crate::database::DbErr> {
        Ok(Self {
            id: r.try_get("", "id")?,
            team_id: r.try_get("", "team_id")?,
            provider: r.try_get("", "provider")?,
            external_id: r.try_get("", "external_id")?,
            handle: r.try_get("", "handle")?,
            display_name: r.try_get("", "display_name")?,
            avatar_url: r.try_get("", "avatar_url")?,
            access_token: r.try_get("", "access_token")?,
            token_expires_at: r
                .try_get::<Option<DateTime<FixedOffset>>>("", "token_expires_at")?
                .map(timestamp_of),
            meta: r.try_get("", "meta")?,
            dm_access: r.try_get("", "dm_access")?,
            post_by_default: r.try_get("", "post_by_default")?,
            notifications_seen_at: r
                .try_get::<Option<DateTime<FixedOffset>>>("", "notifications_seen_at")?
                .map(timestamp_of),
            messages_seen_at: r
                .try_get::<Option<DateTime<FixedOffset>>>("", "messages_seen_at")?
                .map(timestamp_of),
            inbox_error_at: r
                .try_get::<Option<DateTime<FixedOffset>>>("", "inbox_error_at")?
                .map(timestamp_of),
            created_by: r.try_get("", "created_by")?,
            created_at: timestamp_of(r.try_get::<DateTime<FixedOffset>>("", "created_at")?),
            updated_at: timestamp_of(r.try_get::<DateTime<FixedOffset>>("", "updated_at")?),
            ..Self::default()
        })
    }
}

impl SocialAccount {
    /// The accounts that belong to `set` (`social_account_social_set`), as a condition on the
    /// account's id.
    pub fn in_set(set: Uuid) -> impl laravel::db::IntoCondition {
        laravel::db::raw!(
            "social_accounts.id IN (SELECT social_account_id FROM social_account_social_set \
             WHERE social_set_id = {set})"
        )
    }
}

impl SocialAccount {
    /// The team's account `id` of `provider`, within `set` when a set token limits the caller.
    pub async fn of_team(
        team: Uuid,
        id: Uuid,
        provider: &str,
        set: Option<Uuid>,
    ) -> laravel::Result<Option<Self>> {
        let mut query = Self::query()
            .filter(Self::id.eq(id))
            .filter(Self::team_id.eq(team))
            .filter(Self::provider.eq(provider));
        if let Some(own) = set {
            query = query.filter(Self::in_set(own));
        }
        query.first().await
    }
}

impl SocialAccount {
    /// The team's account `id`, whatever its network.
    pub async fn in_team(team: Uuid, id: Uuid) -> laravel::Result<Option<Self>> {
        Self::query()
            .filter(Self::id.eq(id))
            .filter(Self::team_id.eq(team))
            .first()
            .await
    }
}
