use std::collections::HashMap;

use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, Value};
use uuid::Uuid;

/// The pivot of accounts and sets (`social_account_social_set`): which of a team's connected
/// accounts a set holds. A pivot has no model of its own, as in Laravel: it is read and changed
/// through the two sides, by statement, so the connect and the set edits can run it on their
/// transaction. A link to a deleted set stays, so restoring the set brings its accounts back.
pub struct Membership;

/// Live sets only: `social_set_id` of a set that is not deleted.
const LIVE: &str = "social_set_id IN (SELECT id FROM social_sets WHERE deleted_at IS NULL)";

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

impl Membership {
    /// The live sets of each of `accounts`, in set id order.
    pub async fn sets_of(
        db: &impl ConnectionTrait,
        accounts: &[Uuid],
    ) -> Result<HashMap<Uuid, Vec<Uuid>>, DbErr> {
        let rows = db
            .query_all_raw(sql(
                &format!(
                    "SELECT social_account_id, social_set_id FROM social_account_social_set \
                     WHERE social_account_id = ANY($1) AND {LIVE} ORDER BY social_set_id"
                ),
                vec![accounts.to_vec().into()],
            ))
            .await?;
        let mut map: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
        for r in rows {
            map.entry(r.try_get("", "social_account_id")?)
                .or_default()
                .push(r.try_get("", "social_set_id")?);
        }
        Ok(map)
    }

    /// The live sets that hold `account`.
    pub async fn live_sets_of(
        db: &impl ConnectionTrait,
        account: Uuid,
    ) -> Result<Vec<Uuid>, DbErr> {
        Ok(Self::sets_of(db, &[account])
            .await?
            .remove(&account)
            .unwrap_or_default())
    }

    /// The account ids of each of `sets` (any set, deleted or not), in account id order.
    pub async fn accounts_of(
        db: &impl ConnectionTrait,
        sets: &[Uuid],
    ) -> Result<Vec<(Uuid, Uuid)>, DbErr> {
        let rows = db
            .query_all_raw(sql(
                "SELECT social_account_id, social_set_id FROM social_account_social_set \
                 WHERE social_set_id = ANY($1) ORDER BY social_account_id",
                vec![sets.to_vec().into()],
            ))
            .await?;
        rows.iter()
            .map(|r| {
                Ok((
                    r.try_get("", "social_set_id")?,
                    r.try_get("", "social_account_id")?,
                ))
            })
            .collect()
    }

    /// Puts `account` in `set`, once.
    pub async fn attach(db: &impl ConnectionTrait, account: Uuid, set: Uuid) -> Result<(), DbErr> {
        db.execute_raw(sql(
            "INSERT INTO social_account_social_set (social_account_id, social_set_id) \
             VALUES ($1, $2) ON CONFLICT DO NOTHING",
            vec![account.into(), set.into()],
        ))
        .await
        .map(|_| ())
    }

    /// Makes `sets` the live sets of `account`; links to deleted sets stay.
    pub async fn sync(
        db: &impl ConnectionTrait,
        account: Uuid,
        sets: &[Uuid],
    ) -> Result<(), DbErr> {
        db.execute_raw(sql(
            &format!(
                "DELETE FROM social_account_social_set WHERE social_account_id = $1 AND {LIVE}"
            ),
            vec![account.into()],
        ))
        .await?;
        db.execute_raw(sql(
            "INSERT INTO social_account_social_set (social_account_id, social_set_id) \
             SELECT $1, s FROM unnest($2::uuid[]) AS s",
            vec![account.into(), sets.to_vec().into()],
        ))
        .await
        .map(|_| ())
    }
}
