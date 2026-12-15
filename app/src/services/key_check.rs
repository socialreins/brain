//! Is `ENCRYPTION_KEY` the key that sealed this database? Asked once at start, after the database
//! connects and before anything is read with the key or written with it.
//!
//! A malformed key never gets this far (`config`). A well-formed but different one used to start
//! brain all the same: every saved login then failed to open, the first publish flagged the
//! account `reconnect` and blamed the network, and the flag stayed after the right key was back.
//!
//! The proof is `key_check`, one row holding a constant sealed with the key. It is written on the
//! first start of a database that proves the key: an empty one (any valid key is the key), or an
//! older one whose sealed values open (a few of each secret table). An install from before this
//! check has no row, so the sealed values it already holds stand in for it once, and the row is
//! written after they open. A refusal writes nothing. One unreadable sealed row never
//! stops a start: the key is refused only when every row tried fails.
use std::fmt;

use socialreins_core::crypto::Cipher;

use crate::database::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};

/// What the check row holds, once sealed. The text carries no meaning; it only has to be known.
const CANARY: &[u8] = b"socialreins encryption key check";

/// Sealed values read from each table that holds any, per table: enough to get past a few bad
/// rows, few enough to cost nothing at start.
const PER_TABLE: u32 = 5;

/// Every place a secret is sealed with `ENCRYPTION_KEY`: (column, table).
const SEALED: [(&str, &str); 7] = [
    ("access_token", "social_accounts"),
    ("sealed", "app_settings"),
    ("key", "team_ai_keys"),
    ("secret", "team_webhooks"),
    ("client_secret", "provider_apps"),
    ("client_secret", "mastodon_apps"),
    ("url", "chat_channels"),
];

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A new database: any valid key is the key, and the check is recorded.
    Recorded,
    /// The recorded check opened.
    Checked,
    /// No check was recorded yet (an older install): a sealed value opened, and the check is
    /// recorded now.
    Sampled,
    /// The key did not match and the operator asked for the new one (`ACCEPT_NEW_ENCRYPTION_KEY`):
    /// the check now belongs to the new key. What the old key sealed stays unreadable.
    Replaced,
}

#[derive(Debug)]
pub enum Error {
    /// The key is well formed and is not the one that sealed this database.
    Mismatch,
    Db(DbErr),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mismatch => f.write_str(
                "ENCRYPTION_KEY does not match the key that sealed this database: nothing was \
                 changed. Use the original key.",
            ),
            Self::Db(e) => write!(
                f,
                "could not check ENCRYPTION_KEY against the database: {e}"
            ),
        }
    }
}

impl std::error::Error for Error {}

impl From<DbErr> for Error {
    fn from(e: DbErr) -> Self {
        Self::Db(e)
    }
}

/// Checks `cipher` against the database, recording the check when this is the first start that
/// can prove the key. `accept_new` takes the key even when it does not match (the original is
/// lost): the check is replaced and everything sealed before stays unreadable.
pub async fn verify(
    db: &DatabaseConnection,
    cipher: &Cipher,
    accept_new: bool,
) -> Result<Outcome, Error> {
    match check(db, cipher).await {
        Err(Error::Mismatch) if accept_new => {
            record(db, cipher, true).await?;
            Ok(Outcome::Replaced)
        }
        other => other,
    }
}

async fn check(db: &DatabaseConnection, cipher: &Cipher) -> Result<Outcome, Error> {
    if let Some(sealed) = recorded(db).await? {
        return match cipher.decrypt(&sealed).as_deref() {
            Some(CANARY) => Ok(Outcome::Checked),
            _ => Err(Error::Mismatch),
        };
    }
    let sample = sample(db).await?;
    let outcome = if sample.is_empty() {
        Outcome::Recorded
    } else if sample.iter().any(|sealed| cipher.decrypt(sealed).is_some()) {
        Outcome::Sampled
    } else {
        return Err(Error::Mismatch);
    };
    record(db, cipher, false).await?;
    Ok(outcome)
}

async fn recorded(db: &DatabaseConnection) -> Result<Option<Vec<u8>>, DbErr> {
    let row = db
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT sealed FROM key_check".to_owned(),
        ))
        .await?;
    row.map(|r| r.try_get("", "sealed")).transpose()
}

/// A few sealed values from each table that holds any, none when there are none.
async fn sample(db: &DatabaseConnection) -> Result<Vec<Vec<u8>>, DbErr> {
    let sql = SEALED
        .iter()
        .map(|(col, table)| {
            format!(
                "(SELECT {col} AS sealed FROM {table} WHERE {col} IS NOT NULL LIMIT {PER_TABLE})"
            )
        })
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    db.query_all_raw(Statement::from_string(DbBackend::Postgres, sql))
        .await?
        .iter()
        .map(|row| row.try_get("", "sealed"))
        .collect()
}

/// Writes the check. Another brain starting at the same moment may have written it first: the
/// first row stays, unless `replace`.
async fn record(db: &DatabaseConnection, cipher: &Cipher, replace: bool) -> Result<(), DbErr> {
    let on_conflict = if replace {
        "DO UPDATE SET sealed = EXCLUDED.sealed, created_at = now()"
    } else {
        "DO NOTHING"
    };
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!("INSERT INTO key_check (sealed) VALUES ($1) ON CONFLICT (id) {on_conflict}"),
        [cipher.encrypt(CANARY).into()],
    ))
    .await?;
    Ok(())
}
