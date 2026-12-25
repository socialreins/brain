//! What a disconnect keeps for 30 days: a snapshot of the account's inbox history and of its
//! places in sets and custom inboxes, put back when the same account (provider and the
//! network's own id) is connected to the same team again within those days.
//!
//! `archive` runs inside the disconnect's transaction before the account is deleted: one JSON
//! snapshot per table in `TABLES` (`to_jsonb` of each row). `restore` runs inside the connect's
//! transaction when `save_account` made a new row: it puts the rows back with the new account's
//! id, the same row ids, and `ON CONFLICT DO NOTHING`. A flow that was waiting comes back ended:
//! it must not send after days away. What named the account by id outside a foreign key
//! (`NAMED`) names the new one. Both are best effort and each inside a
//! savepoint: a snapshot or a restore that fails (a row that points at something deleted since)
//! leaves the disconnect or the connect as it was before this existed, and the history is gone
//! as it was. `purge` deletes the archives past their days.
use crate::database::{
    ConnectionTrait, DatabaseTransaction, DbBackend, DbErr, Statement, TransactionTrait,
};
use uuid::Uuid;

use crate::{models::SocialAccount, state::AppState};

/// Days a disconnected account's history is kept.
pub const KEEP_DAYS: i32 = 30;

/// The tables of the history and how their rows are found from `$1`, the account's id. In the
/// order they go back in: what the others point at first.
const ITEMS: &str = "(SELECT id FROM inbox_items WHERE social_account_id = $1)";
const TABLES: [(&str, &str); 11] = [
    (
        "contacts",
        "id IN (SELECT contact_id FROM inbox_items WHERE social_account_id = $1 \
         AND contact_id IS NOT NULL)",
    ),
    ("inbox_items", "social_account_id = $1"),
    ("inbox_replies", "inbox_item_id IN ITEMS"),
    ("inbox_notices", "item_id IN ITEMS"),
    (
        "inbox_reactions",
        "inbox_item_id IN ITEMS OR inbox_reply_id IN \
         (SELECT id FROM inbox_replies WHERE inbox_item_id IN ITEMS)",
    ),
    ("ai_reply_examples", "inbox_item_id IN ITEMS"),
    ("ai_reply_suggestion_sets", "inbox_item_id IN ITEMS"),
    ("automation_runs", "inbox_item_id IN ITEMS"),
    ("automation_misses", "inbox_item_id IN ITEMS"),
    ("inbox_accounts", "social_account_id = $1"),
    ("social_account_social_set", "social_account_id = $1"),
];

/// What names an account by its id with no foreign key: the table with the rows that do
/// (`$1` the team, `$2` the account's id as text), and what points them at the new id (`$3`). An
/// id is unique text of one length, so it is replaced as text. A post already fanned out has its
/// targets and is left alone.
const NAMED: [(&str, &str); 3] = [
    (
        "automations WHERE team_id = $1 AND conditions->'account_ids' ? $2::text",
        "conditions = jsonb_set(conditions, '{account_ids}', \
         replace((conditions->'account_ids')::text, $2::text, $3::text)::jsonb)",
    ),
    (
        "saved_views WHERE team_id = $1 AND strpos(filters::text, $2::text) > 0",
        "filters = replace(filters::text, $2::text, $3::text)::jsonb",
    ),
    (
        "posts WHERE team_id = $1 AND NOT fanned_out \
         AND status IN ('draft', 'scheduled', 'queued') AND account_ids ? $2::text",
        "account_ids = replace(account_ids::text, $2::text, $3::text)::jsonb",
    ),
];

fn stmt(sql: &str, values: impl IntoIterator<Item = crate::database::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

fn find(table: &str, rule: &str) -> String {
    format!(
        "SELECT COALESCE(jsonb_agg(to_jsonb(t)), '[]'::jsonb) FROM {table} t WHERE {}",
        rule.replace("IN ITEMS", &format!("IN {ITEMS}"))
    )
}

/// Keeps `account`'s history for `KEEP_DAYS`, replacing an older snapshot of the same account.
/// Nothing is kept for an account with no items that nothing names and that is in no custom inbox
/// or set, or for a LinkedIn or YouTube one. Never fails the disconnect.
pub async fn archive(txn: &DatabaseTransaction, account: &SocialAccount) {
    if let Err(e) = try_archive(txn, account).await {
        tracing::warn!(error = %e, account = %account.id, "account history not kept");
    }
}

async fn try_archive(txn: &DatabaseTransaction, account: &SocialAccount) -> Result<(), DbErr> {
    // A savepoint, so a failed statement leaves the disconnect's own transaction usable.
    let sp = txn.begin().await?;
    match snapshot(&sp, account).await {
        Ok(()) => sp.commit().await,
        Err(e) => {
            sp.rollback().await?;
            Err(e)
        }
    }
}

async fn snapshot(sp: &DatabaseTransaction, account: &SocialAccount) -> Result<(), DbErr> {
    // LinkedIn members' comments may not be kept that long (`linkedin_inbox`), and YouTube wants
    // what was read for a channel gone within 7 days of its disconnect.
    if matches!(account.provider.as_str(), "linkedin" | "youtube") {
        return Ok(());
    }
    let any = sp
        .query_one_raw(stmt(
            "SELECT 1 AS one FROM inbox_items WHERE social_account_id = $1 LIMIT 1",
            [account.id.into()],
        ))
        .await?;
    if any.is_none() && !named(sp, account).await? && !placed(sp, account).await? {
        return Ok(());
    }
    sp.execute_raw(stmt(
        "DELETE FROM account_archives WHERE team_id = $1 AND provider = $2 AND external_id = $3",
        [
            account.team_id.into(),
            account.provider.clone().into(),
            account.external_id.clone().into(),
        ],
    ))
    .await?;
    // The account's own id, so a restore knows which id the automations and posts still name.
    let id = account.id;
    sp.execute_raw(stmt(
        "INSERT INTO account_archives (id, team_id, provider, external_id, handle, expires_at) \
         VALUES ($1, $2, $3, $4, $5, now() + make_interval(days => $6))",
        [
            id.into(),
            account.team_id.into(),
            account.provider.clone().into(),
            account.external_id.clone().into(),
            account.handle.clone().into(),
            KEEP_DAYS.into(),
        ],
    ))
    .await?;
    for (table, rule) in TABLES {
        let sql = format!(
            "INSERT INTO account_archive_rows (archive_id, tbl, rows) SELECT $2, $3, ({})",
            find(table, rule)
        );
        sp.execute_raw(stmt(
            &sql,
            [account.id.into(), id.into(), table.to_owned().into()],
        ))
        .await?;
    }
    Ok(())
}

/// Whether anything of the team names `account` (`NAMED`).
async fn named(sp: &DatabaseTransaction, account: &SocialAccount) -> Result<bool, DbErr> {
    for (rows, _) in NAMED {
        let sql = format!("SELECT 1 AS one FROM {rows} LIMIT 1");
        let values = [account.team_id.into(), account.id.to_string().into()];
        if sp.query_one_raw(stmt(&sql, values)).await?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `account` is in a custom inbox, or in a set other than the default one, where every
/// connect puts it anyway.
async fn placed(sp: &DatabaseTransaction, account: &SocialAccount) -> Result<bool, DbErr> {
    let found = sp
        .query_one_raw(stmt(
            "SELECT 1 AS one WHERE EXISTS (SELECT 1 FROM inbox_accounts \
               WHERE social_account_id = $1) \
             OR EXISTS (SELECT 1 FROM social_account_social_set m \
               JOIN social_sets s ON s.id = m.social_set_id \
               WHERE m.social_account_id = $1 AND NOT s.is_default)",
            [account.id.into()],
        ))
        .await?;
    Ok(found.is_some())
}

/// Puts back the history kept for `account`, a newly made row, if the team disconnected the same
/// account within `KEEP_DAYS`. Never fails the connect.
pub async fn restore(txn: &DatabaseTransaction, account: &SocialAccount) {
    if let Err(e) = try_restore(txn, account).await {
        tracing::warn!(error = %e, account = %account.id, "account history not restored");
    }
}

async fn try_restore(txn: &DatabaseTransaction, account: &SocialAccount) -> Result<(), DbErr> {
    let found = txn
        .query_one_raw(stmt(
            "SELECT id FROM account_archives WHERE team_id = $1 AND provider = $2 \
             AND external_id = $3 AND expires_at > now()",
            [
                account.team_id.into(),
                account.provider.clone().into(),
                account.external_id.clone().into(),
            ],
        ))
        .await?;
    let Some(found) = found else {
        return Ok(());
    };
    let id: Uuid = found.try_get("", "id")?;
    // Before the rows are pointed at the new account: they say which id the old one had.
    rename(txn, id, account).await?;
    // Contacts and items first, together and with the rows pointed at the new account: with no
    // items there is no history to speak of. The rest each on their own savepoint, so one table
    // that cannot go back does not stop the others.
    let sp = txn.begin().await?;
    match put_back_items(&sp, id, account.id).await {
        Ok(()) => sp.commit().await?,
        Err(e) => {
            sp.rollback().await?;
            tracing::warn!(error = %e, account = %account.id, "account history not restored");
            return Ok(());
        }
    }
    for (table, _) in &TABLES[2..] {
        let sp = txn.begin().await?;
        let back = async {
            if *table == "automation_runs" {
                end_waiting(&sp, id).await?;
            }
            put_back(&sp, id, table).await
        };
        match back.await {
            Ok(()) => sp.commit().await?,
            Err(e) => {
                sp.rollback().await?;
                tracing::warn!(error = %e, table, "account history not restored");
            }
        }
    }
    txn.execute_raw(stmt(
        "DELETE FROM account_archives WHERE id = $1",
        [id.into()],
    ))
    .await
    .map(|_| ())
}

/// Points what still names the old account (`NAMED`) at `account`, each on its own savepoint.
async fn rename(
    txn: &DatabaseTransaction,
    archive: Uuid,
    account: &SocialAccount,
) -> Result<(), DbErr> {
    // An archive from before its id was the account's has the old id in its items.
    let old = txn
        .query_one_raw(stmt(
            "SELECT COALESCE((SELECT rows->0->>'social_account_id' FROM account_archive_rows \
             WHERE archive_id = $1 AND tbl = 'inbox_items'), $1::uuid::text) AS old",
            [archive.into()],
        ))
        .await?;
    let Some(old) = old else {
        return Ok(());
    };
    let old: String = old.try_get("", "old")?;
    for (rows, set) in NAMED {
        let Some((table, rule)) = rows.split_once(' ') else {
            continue;
        };
        let sql = format!("UPDATE {table} SET {set} {rule}");
        let values = [
            account.team_id.into(),
            old.clone().into(),
            account.id.to_string().into(),
        ];
        let sp = txn.begin().await?;
        match sp.execute_raw(stmt(&sql, values)).await {
            Ok(_) => sp.commit().await?,
            Err(e) => {
                sp.rollback().await?;
                tracing::warn!(error = %e, table, "the old account id is still named");
            }
        }
    }
    Ok(())
}

/// Ends the kept runs that were waiting (or taken up and not started), as switching the
/// automation off does: their next message was for a time that has passed.
async fn end_waiting(sp: &DatabaseTransaction, archive: Uuid) -> Result<(), DbErr> {
    sp.execute_raw(stmt(
        "UPDATE account_archive_rows r SET rows = COALESCE((SELECT jsonb_agg(CASE \
           WHEN e->>'status' = 'waiting' \
                OR (e->>'status' = 'running' AND e->>'resume_at' IS NOT NULL) \
           THEN e || '{\"status\": \"skipped\", \"reason\": \"automation_changed\", \
                      \"resume_at\": null}'::jsonb \
           ELSE e END) FROM jsonb_array_elements(r.rows) e), '[]'::jsonb) \
         WHERE r.archive_id = $1 AND r.tbl = 'automation_runs'",
        [archive.into()],
    ))
    .await
    .map(|_| ())
}

async fn put_back_items(
    sp: &DatabaseTransaction,
    archive: Uuid,
    account: Uuid,
) -> Result<(), DbErr> {
    // The rows point at the new account, not the one that went.
    sp.execute_raw(stmt(
        "UPDATE account_archive_rows r SET rows = COALESCE((SELECT jsonb_agg(CASE \
           WHEN e ? 'social_account_id' THEN jsonb_set(e, '{social_account_id}', to_jsonb($2::uuid)) \
           ELSE e END) FROM jsonb_array_elements(r.rows) e), '[]'::jsonb) \
         WHERE r.archive_id = $1",
        [archive.into(), account.into()],
    ))
    .await?;
    for (table, _) in &TABLES[..2] {
        put_back(sp, archive, table).await?;
    }
    Ok(())
}

async fn put_back(sp: &DatabaseTransaction, archive: Uuid, table: &str) -> Result<(), DbErr> {
    // An inbox or a set deleted since must not keep the account out of the others.
    let there = match table {
        "inbox_accounts" => "WHERE EXISTS (SELECT 1 FROM inboxes i WHERE i.id = r.inbox_id)",
        "social_account_social_set" => {
            "WHERE EXISTS (SELECT 1 FROM social_sets s WHERE s.id = r.social_set_id)"
        }
        _ => "",
    };
    // `table` is one of `TABLES`, never input.
    let sql = format!(
        "INSERT INTO {table} SELECT * FROM jsonb_populate_recordset(NULL::{table}, \
         (SELECT rows FROM account_archive_rows WHERE archive_id = $1 AND tbl = $2)) r \
         {there} ON CONFLICT DO NOTHING"
    );
    sp.execute_raw(stmt(&sql, [archive.into(), table.to_owned().into()]))
        .await
        .map(|_| ())
}

/// Deletes the snapshots past their days.
pub async fn purge(app: &AppState) -> Result<(), DbErr> {
    app.db
        .execute_raw(stmt(
            "DELETE FROM account_archives WHERE expires_at < now()",
            [],
        ))
        .await
        .map(|_| ())
}
