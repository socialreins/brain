//! Who is a site admin. The people in `ADMIN_EMAILS`, `OWNER_EMAIL` and the ones named in the
//! admin console (`site_admins`) are. When none of those exists, the oldest account is: a new
//! self-hosted install has no environment settings, and whoever signs in first sets it up. At
//! least one admin always remains: the console refuses to remove the last one named.
//!
//! The names saved in the console are read into a `Live` cell at start and every minute (the
//! scheduler), and a change made here applies at once on this replica.
use std::collections::HashSet;

use crate::database::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};
use uuid::Uuid;

use crate::services::provider_apps::Live;

/// The account `review_login` makes for the app stores' reviewers: never the first-user admin.
const DEMO_EMAIL: &str = "review@socialreins.com";

/// Where an admin's rights come from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    /// `ADMIN_EMAILS`.
    Env,
    /// `OWNER_EMAIL`.
    Owner,
    /// Named in the admin console.
    Saved,
    /// Nobody is named, so the oldest account is the admin.
    FirstUser,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Env => "env",
            Source::Owner => "owner",
            Source::Saved => "saved",
            Source::FirstUser => "first_user",
        }
    }
}

pub struct Entry {
    pub email: String,
    pub source: Source,
}

#[derive(Debug)]
pub enum RemoveError {
    /// Set by `ADMIN_EMAILS` or `OWNER_EMAIL`, which the console cannot change.
    SetByServer,
    /// The only admin named.
    LastAdmin,
    Db(DbErr),
}

impl From<DbErr> for RemoveError {
    fn from(e: DbErr) -> Self {
        Self::Db(e)
    }
}

/// The admins at one moment: what `contains` answers for a whole list without a query each.
pub struct Snapshot {
    entries: Vec<Entry>,
}

impl Snapshot {
    pub fn contains(&self, email: &str) -> bool {
        self.entries.iter().any(|e| e.email == email)
    }
}

#[derive(Clone)]
pub struct Admins {
    env: Vec<String>,
    owner: Option<String>,
    saved: Live<Vec<String>>,
}

impl Admins {
    pub fn new(env: Vec<String>, owner: Option<String>) -> Self {
        Self {
            env,
            owner,
            saved: Live::new(Vec::new()),
        }
    }

    /// Reads the names saved in the console.
    pub async fn load(&self, db: &DatabaseConnection) -> Result<(), DbErr> {
        let sql = "SELECT email FROM site_admins ORDER BY added_at, email";
        let rows = db
            .query_all_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await?;
        let mut saved = Vec::with_capacity(rows.len());
        for row in rows {
            saved.push(row.try_get("", "email")?);
        }
        self.saved.set(saved);
        Ok(())
    }

    /// Every admin named by the server's settings or the console, once each, in that order.
    fn named(&self) -> Vec<Entry> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let mut push = |email: &str, source| {
            if seen.insert(email.to_owned()) {
                out.push(Entry {
                    email: email.to_owned(),
                    source,
                });
            }
        };
        for email in &self.env {
            push(email, Source::Env);
        }
        if let Some(owner) = &self.owner {
            push(owner, Source::Owner);
        }
        for email in self.saved.get() {
            push(&email, Source::Saved);
        }
        out
    }

    /// Whether `email` is named an admin by the server's settings or the console (the first-user
    /// stand-in does not count).
    pub fn is_named(&self, email: &str) -> bool {
        self.named().iter().any(|e| e.email == email)
    }

    /// Whether `email` was named an admin in the console: such a person may sign up whatever the
    /// sign-up rules say.
    pub fn is_saved(&self, email: &str) -> bool {
        self.saved.get().iter().any(|e| e == email)
    }

    /// The oldest account, who is the admin while nobody is named.
    async fn first_user(db: &DatabaseConnection) -> Result<Option<String>, DbErr> {
        let sql = "SELECT email FROM users WHERE email <> $1 ORDER BY created_at, id LIMIT 1";
        let stmt = Statement::from_sql_and_values(DbBackend::Postgres, sql, [DEMO_EMAIL.into()]);
        match db.query_one_raw(stmt).await? {
            Some(row) => Ok(Some(row.try_get("", "email")?)),
            None => Ok(None),
        }
    }

    /// The admins now, with the first account standing in when nobody is named.
    pub async fn list(&self, db: &DatabaseConnection) -> Result<Vec<Entry>, DbErr> {
        let named = self.named();
        if !named.is_empty() {
            return Ok(named);
        }
        Ok(Self::first_user(db)
            .await?
            .map(|email| Entry {
                email,
                source: Source::FirstUser,
            })
            .into_iter()
            .collect())
    }

    pub async fn snapshot(&self, db: &DatabaseConnection) -> Result<Snapshot, DbErr> {
        Ok(Snapshot {
            entries: self.list(db).await?,
        })
    }

    pub async fn is_admin(&self, db: &DatabaseConnection, email: &str) -> Result<bool, DbErr> {
        let named = self.named();
        if named.is_empty() {
            return Ok(Self::first_user(db).await?.as_deref() == Some(email));
        }
        Ok(named.iter().any(|e| e.email == email))
    }

    /// Names `email` (already normalized) an admin. Naming one twice changes nothing.
    pub async fn add(&self, db: &DatabaseConnection, email: &str, by: Uuid) -> Result<(), DbErr> {
        let sql = "INSERT INTO site_admins (email, added_by) VALUES ($1, $2) \
                   ON CONFLICT (email) DO NOTHING";
        let stmt =
            Statement::from_sql_and_values(DbBackend::Postgres, sql, [email.into(), by.into()]);
        db.execute_raw(stmt).await?;
        self.load(db).await
    }

    /// Takes `email` off the names saved in the console. A name that is not saved is already
    /// gone. The last admin named cannot be removed.
    pub async fn remove(&self, db: &DatabaseConnection, email: &str) -> Result<(), RemoveError> {
        self.load(db).await?;
        let named = self.named();
        match named.iter().find(|e| e.email == email) {
            None => return Ok(()),
            Some(e) if e.source != Source::Saved => return Err(RemoveError::SetByServer),
            Some(_) => {}
        }
        if named.iter().all(|e| e.email == email) {
            return Err(RemoveError::LastAdmin);
        }
        let sql = "DELETE FROM site_admins WHERE email = $1";
        let stmt = Statement::from_sql_and_values(DbBackend::Postgres, sql, [email.into()]);
        db.execute_raw(stmt).await?;
        self.load(db).await?;
        Ok(())
    }
}
