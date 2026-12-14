//! Fixture rows written with plain SQL, for tables that are Laravel models in the app (the tests
//! hold a SeaORM connection to the same database).
#![allow(dead_code)]
use app::database::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};

/// A sign-in link of `email` that `secret` opens, valid for `seconds` more.
pub async fn magic_link(
    db: &DatabaseConnection,
    secret: &str,
    email: &str,
    name: Option<&str>,
    seconds: i64,
) {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO magic_links (token_hash, email, name, expires_at) \
         VALUES ($1, $2, $3, now() + make_interval(secs => $4::int))",
        [
            socialreins_core::token::hash(secret).into(),
            email.into(),
            name.map(str::to_owned).into(),
            seconds.into(),
        ],
    ))
    .await
    .unwrap();
}

/// Starts the session with token hash `hash` `by` ago.
pub async fn age_session(db: &DatabaseConnection, (hash, by): (String, chrono::Duration)) {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE sessions SET created_at = now() - make_interval(secs => $2::int) WHERE token_hash = $1",
        [hash.into(), by.num_seconds().into()],
    ))
    .await
    .unwrap();
}
