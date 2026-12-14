use chrono::{DateTime, FixedOffset};
use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

use super::timestamp_of;

#[model(table = "post_lists")]
#[derive(Default)]
pub struct PostList {
    pub id: Uuid,
    /// The number web addresses use: one counter over every team, set by the column's identity, so an
    /// insert leaves it `NotSet`.
    #[default]
    pub number: i64,
    pub team_id: Uuid,
    /// `null` for a team-wide list.
    pub social_set_id: Option<Uuid>,
    pub name: String,
    /// Unused: a list's playlists live in `list_playlists` (`crate::services::playlists`).
    #[default]
    pub remote_ids: serde_json::Value,
    /// The description of the list's playlists; may be empty.
    #[default]
    pub description: String,
    /// `public`, `unlisted` or `private`: the privacy of the list's playlists.
    #[default]
    pub privacy: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub deleted_at: Option<Timestamp>,
}

impl PostList {
    /// The row a SeaORM statement returned (`SELECT *` or `RETURNING *`), for the statements that
    /// run in a SeaORM transaction.
    pub fn from_result(r: &crate::database::QueryResult) -> Result<Self, crate::database::DbErr> {
        Ok(Self {
            id: r.try_get("", "id")?,
            number: r.try_get("", "number")?,
            team_id: r.try_get("", "team_id")?,
            social_set_id: r.try_get("", "social_set_id")?,
            name: r.try_get("", "name")?,
            remote_ids: r.try_get("", "remote_ids")?,
            description: r.try_get("", "description")?,
            privacy: r.try_get("", "privacy")?,
            created_at: timestamp_of(r.try_get::<DateTime<FixedOffset>>("", "created_at")?),
            updated_at: timestamp_of(r.try_get::<DateTime<FixedOffset>>("", "updated_at")?),
            deleted_at: r
                .try_get::<Option<DateTime<FixedOffset>>>("", "deleted_at")?
                .map(timestamp_of),
            ..Self::default()
        })
    }
}

impl PostList {
    /// The rows of a `SELECT` of `post_lists` columns run on a SeaORM connection or transaction,
    /// for the statements that must see the transaction's own writes or lock a row.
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
