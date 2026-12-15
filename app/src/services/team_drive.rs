//! A team's Google Drive for media: the switch (off by default, set by owners and admins), the one
//! connection (an owner or admin signs in to Google; its refresh token is kept sealed in
//! `team_media_drive`) and what depends on it. Drive is offered only when the server has the
//! Google app and the Picker key and project number (`offered`), and used only when the team has
//! switched it on and connected an account that still works (`Row::available`).
//!
//! The warnings (`warnings`) are read, not stored: a post that names a Drive file of a connection
//! that is gone (removed, another account, or broken because Google refused its token) says so
//! every time it is read, so nothing has to be updated when a connection goes.
use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use socialreins_core::crypto::Cipher;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::database::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};
use crate::services::media_source::{drive::Connections, Provider, Ref};
use crate::state::AppState;

fn stmt(sql: &str, values: Vec<crate::database::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// Whether this server offers Drive for media at all: the Google app (client id and secret) and
/// the Picker API key and project number are set. Without them nothing of it is reachable.
pub fn offered(app: &AppState) -> bool {
    app.connectors.youtube.configured() && app.settings.drive_picker().is_some()
}

/// A team's row.
pub struct Row {
    pub enabled: bool,
    pub connection: Option<Uuid>,
    pub account_email: Option<String>,
    pub connected_at: Option<DateTime<FixedOffset>>,
    /// Google refused the refresh token: connect again.
    pub broken: bool,
}

impl Row {
    /// A connection that works.
    pub fn working(&self) -> Option<Uuid> {
        self.connection.filter(|_| !self.broken)
    }
}

pub async fn row(db: &impl ConnectionTrait, team: Uuid) -> Result<Option<Row>, DbErr> {
    let found = db
        .query_one_raw(stmt(
            "SELECT enabled, connection_id, account_email, connected_at, \
             broken_at IS NOT NULL AS broken FROM team_media_drive WHERE team_id = $1",
            vec![team.into()],
        ))
        .await?;
    found
        .map(|r| {
            Ok(Row {
                enabled: r.try_get("", "enabled")?,
                connection: r.try_get("", "connection_id")?,
                account_email: r.try_get("", "account_email")?,
                connected_at: r.try_get("", "connected_at")?,
                broken: r.try_get("", "broken")?,
            })
        })
        .transpose()
}

/// The team's working connection when Drive can be used now: offered, switched on, connected and
/// not broken.
pub async fn available(app: &AppState, team: Uuid) -> Result<Option<Uuid>, DbErr> {
    if !offered(app) {
        return Ok(None);
    }
    Ok(row(&app.db, team)
        .await?
        .filter(|r| r.enabled)
        .and_then(|r| r.working()))
}

/// The refresh tokens of `team_media_drive`, for `Drive`.
pub struct DbConnections {
    pub db: DatabaseConnection,
    pub cipher: Arc<Cipher>,
}

#[async_trait]
impl Connections for DbConnections {
    async fn refresh_token(&self, team: Uuid, connection: Uuid) -> Option<String> {
        let found = self
            .db
            .query_one_raw(stmt(
                "SELECT refresh_token FROM team_media_drive \
                 WHERE team_id = $1 AND connection_id = $2 AND broken_at IS NULL \
                 AND refresh_token IS NOT NULL",
                vec![team.into(), connection.into()],
            ))
            .await
            .map_err(|e| tracing::error!(error = %e, "drive connection read failed"))
            .ok()??;
        let sealed: Vec<u8> = found.try_get("", "refresh_token").ok()?;
        String::from_utf8(self.cipher.decrypt(&sealed)?).ok()
    }

    async fn broken(&self, team: Uuid, connection: Uuid) {
        let marked = self
            .db
            .execute_raw(stmt(
                "UPDATE team_media_drive SET broken_at = now(), updated_at = now() \
                 WHERE team_id = $1 AND connection_id = $2 AND broken_at IS NULL",
                vec![team.into(), connection.into()],
            ))
            .await;
        if let Err(e) = marked {
            tracing::error!(error = %e, "drive connection could not be marked broken");
        }
    }

    async fn active(&self, team: Uuid, connection: Uuid) -> bool {
        let found = self
            .db
            .query_one_raw(stmt(
                "SELECT 1 AS one FROM team_media_drive \
                 WHERE team_id = $1 AND connection_id = $2 AND broken_at IS NULL \
                 AND refresh_token IS NOT NULL",
                vec![team.into(), connection.into()],
            ))
            .await;
        // A database that cannot answer reads as not active: nothing is read on a guess.
        matches!(found, Ok(Some(_)))
    }
}

/// Seals a refresh token for the table.
pub fn seal(cipher: &Cipher, refresh_token: &str) -> Vec<u8> {
    cipher.encrypt(refresh_token.as_bytes())
}

/// A post that cannot be sent as it is, said before its time comes.
#[derive(Clone, Serialize, ToSchema, PartialEq, Eq, Debug)]
pub struct MediaWarning {
    /// `source_disconnected` (the team's connection was removed or is another account's: pick
    /// the file again) or `source_broken` (Google no longer lets us read it: connect again).
    pub code: String,
    /// `drive`.
    pub provider: String,
    /// A plain sentence for the person.
    pub detail: String,
}

fn warning(code: &str, provider: Provider, detail: String) -> MediaWarning {
    MediaWarning {
        code: code.to_owned(),
        provider: provider.as_str().to_owned(),
        detail,
    }
}

/// The remote files `urls` name.
fn refs<'a>(urls: impl IntoIterator<Item = &'a str>) -> Vec<Ref> {
    urls.into_iter().filter_map(Ref::in_url).collect()
}

/// What each post names: the warnings of the posts whose Drive files cannot be read now.
pub struct Warnings {
    /// The team's working connection, if any, and whether the row says it is broken.
    working: Option<Uuid>,
    broken: Option<Uuid>,
}

impl Warnings {
    pub async fn of_team(db: &impl ConnectionTrait, team: Uuid) -> Result<Self, DbErr> {
        let row = row(db, team).await?;
        Ok(Self {
            working: row.as_ref().and_then(Row::working),
            broken: row.as_ref().filter(|r| r.broken).and_then(|r| r.connection),
        })
    }

    /// The warnings for a post naming `urls`, at most one for each kind.
    pub fn for_urls<'a>(&self, urls: impl IntoIterator<Item = &'a str>) -> Vec<MediaWarning> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for file in refs(urls) {
            let name = file.provider.label();
            let w = if self.working == Some(file.connection) {
                continue;
            } else if self.broken == Some(file.connection) {
                warning(
                    "source_broken",
                    file.provider,
                    format!(
                        "{name} no longer lets us read your team's files. Connect it again in \
                         Team settings, or this post cannot be sent."
                    ),
                )
            } else {
                warning(
                    "source_disconnected",
                    file.provider,
                    format!(
                        "This post uses a video from {name}, but that connection was removed. \
                         Pick the video again from your team's {name}, or this post cannot be sent."
                    ),
                )
            };
            if seen.insert(w.code.clone()) {
                out.push(w);
            }
        }
        out
    }
}

/// Whether any of `urls` is a remote file; a post without one needs no lookup.
pub fn any_remote<'a>(urls: impl IntoIterator<Item = &'a str>) -> bool {
    urls.into_iter().any(|u| Ref::in_url(u).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(connection: Uuid) -> String {
        format!("https://brain.example.com/media/remote/drive/{connection}/abc123")
    }

    #[test]
    fn a_file_of_the_working_connection_has_no_warning() {
        let c = Uuid::now_v7();
        let w = Warnings {
            working: Some(c),
            broken: None,
        };
        assert!(w
            .for_urls([url(c).as_str(), "https://example.com/a.png"])
            .is_empty());
    }

    #[test]
    fn a_removed_or_replaced_connection_says_to_pick_again() {
        let (old, new) = (Uuid::now_v7(), Uuid::now_v7());
        let w = Warnings {
            working: Some(new),
            broken: None,
        };
        let got = w.for_urls([url(old).as_str(), url(old).as_str()]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].code, "source_disconnected");
        assert_eq!(got[0].provider, "drive");
        let none = Warnings {
            working: None,
            broken: None,
        };
        assert_eq!(
            none.for_urls([url(old).as_str()])[0].code,
            "source_disconnected"
        );
    }

    #[test]
    fn a_broken_connection_says_to_connect_again() {
        let c = Uuid::now_v7();
        let w = Warnings {
            working: None,
            broken: Some(c),
        };
        let got = w.for_urls([url(c).as_str()]);
        assert_eq!(got[0].code, "source_broken");
        assert!(got[0].detail.contains("Team settings"));
    }

    #[test]
    fn only_our_remote_addresses_count() {
        assert!(!any_remote([
            "https://example.com/a.mp4",
            "https://x.test/media/remote/zip/1/2"
        ]));
        assert!(any_remote([url(Uuid::now_v7()).as_str()]));
        assert!(Ref::in_url("not a url").is_none());
    }
}
