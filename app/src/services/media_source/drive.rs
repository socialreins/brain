//! Google Drive as a media source: a file the team picked (scope `drive.file`, so the app sees
//! only what someone chose in Google's Picker), read with the Drive API's `files.get` for facts
//! and `files.get?alt=media` with `Range` for the bytes.
//!
//! The connection (its sealed refresh token) lives behind `Connections`; this client only turns
//! it into short-lived access tokens, the way YouTube's connector does: renewed when one is
//! about to end, renewed once more when Drive answers `401`, and a refresh Google refuses
//! (`invalid_grant`, the access was revoked) marks the connection broken (`Connections::broken`)
//! and reads as `Gone`. Tokens are cached in memory only and never logged.
use std::{
    collections::HashMap,
    ops::Range,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use reqwest::{RequestBuilder, StatusCode};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::{Account, Facts, PickerToken, Ref, Source, SourceError};
use crate::services::provider_apps::Creds;

/// What Drive for media asks Google for: only the files someone picks in Google's Picker.
pub const SCOPE: &str = "https://www.googleapis.com/auth/drive.file";
pub const API_URL: &str = "https://www.googleapis.com";
pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// Used when Google leaves `expires_in` out.
const DEFAULT_EXPIRES_IN: u64 = 3600;
/// A token with less than this left is renewed before it is used.
const SPARE: Duration = Duration::from_secs(60);
/// The call that reads the facts and checks `Range` gets this long.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Bytes read to prove the file can be read in parts and is the type it says.
const PROBE_BYTES: u64 = 512;
/// What `files.get` is asked for.
const FIELDS: &str = "id,mimeType,size,trashed,videoMediaMetadata/durationMillis";

/// The team connections a `Drive` reads through: where the refresh tokens are kept.
#[async_trait]
pub trait Connections: Send + Sync {
    /// The refresh token of the connection `connection` of `team`, in the clear; `None` when
    /// there is no working one (never made, removed, another team's, or already broken).
    async fn refresh_token(&self, team: Uuid, connection: Uuid) -> Option<String>;

    /// Google refused this connection's refresh token: it is broken until it is connected again.
    async fn broken(&self, team: Uuid, connection: Uuid);

    /// Whether the connection still works (made, not removed, not broken), asked before a
    /// cached token is used, so removing a connection stops reads at once, not when the token
    /// ends.
    async fn active(&self, _team: Uuid, _connection: Uuid) -> bool {
        true
    }
}

/// No connections at all: every file reads as gone.
pub struct NoConnections;

#[async_trait]
impl Connections for NoConnections {
    async fn refresh_token(&self, _: Uuid, _: Uuid) -> Option<String> {
        None
    }

    async fn broken(&self, _: Uuid, _: Uuid) {}
}

/// Access tokens by (team, connection), with when each ends.
type Tokens = HashMap<(Uuid, Uuid), (String, Instant)>;

/// No `Debug`: it holds the client secret's cell and cached tokens.
#[derive(Clone)]
pub struct Drive {
    /// `(client id, client secret)` of the Google app, shared with YouTube and sign-in.
    app: Creds,
    connections: Arc<dyn Connections>,
    /// Tests point these at a mock.
    pub api_url: String,
    pub token_url: String,
    client: reqwest::Client,
    /// The access token of each (team, connection) and when it ends. Keyed by the team too, so a
    /// reference to another team's connection never finds a token of it.
    tokens: Arc<Mutex<Tokens>>,
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    expires_in: Option<u64>,
}

#[derive(Deserialize)]
struct Metadata {
    #[serde(rename = "mimeType")]
    mime_type: Option<String>,
    size: Option<String>,
    #[serde(default)]
    trashed: bool,
    #[serde(rename = "videoMediaMetadata")]
    video: Option<Value>,
}

impl Drive {
    pub fn new(app: Creds, connections: Arc<dyn Connections>) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            // No total timeout: a video is streamed for as long as its size takes. A stall is cut.
            .read_timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::limited(3))
            .user_agent("SocialReins")
            .build()
            .expect("the drive http client builds");
        Self {
            app,
            connections,
            api_url: API_URL.into(),
            token_url: TOKEN_URL.into(),
            client,
            tokens: Arc::default(),
        }
    }

    fn cached(&self, team: Uuid, connection: Uuid) -> Option<String> {
        let tokens = self.tokens.lock().ok()?;
        let (token, until) = tokens.get(&(team, connection))?;
        (*until > Instant::now() + SPARE).then(|| token.clone())
    }

    fn forget(&self, team: Uuid, connection: Uuid) {
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.remove(&(team, connection));
        }
    }

    /// An access token for the team's connection: the cached one while it has time, else a new
    /// one from the refresh token. A refusal by Google marks the connection broken.
    async fn token(&self, team: Uuid, connection: Uuid) -> Result<String, SourceError> {
        if !self.connections.active(team, connection).await {
            self.forget(team, connection);
            return Err(SourceError::Gone);
        }
        if let Some(token) = self.cached(team, connection) {
            return Ok(token);
        }
        let Some((id, secret)) = self.app.get() else {
            return Err(SourceError::Gone);
        };
        let Some(refresh) = self.connections.refresh_token(team, connection).await else {
            return Err(SourceError::Gone);
        };
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh.as_str()),
            ("client_id", id.as_str()),
            ("client_secret", secret.as_str()),
        ];
        let sent = self
            .client
            .post(&self.token_url)
            .timeout(CALL_TIMEOUT)
            .form(&form)
            .send()
            .await;
        let res = sent.map_err(|e| {
            tracing::warn!(error = %e.without_url(), "drive token renewal failed");
            SourceError::Down
        })?;
        let status = res.status();
        let body: Value = res.json().await.unwrap_or(Value::Null);
        if status == StatusCode::BAD_REQUEST || status == StatusCode::UNAUTHORIZED {
            // `invalid_grant`: revoked, expired or replaced. Any other 400 or 401 is the client's
            // own credentials, which the admin has to mend: the connection stays as it is.
            if body["error"] == "invalid_grant" {
                self.forget(team, connection);
                self.connections.broken(team, connection).await;
                return Err(SourceError::Gone);
            }
            tracing::warn!(
                status = status.as_u16(),
                "google refused the drive app credentials"
            );
            return Err(SourceError::Failed);
        }
        if !status.is_success() {
            tracing::warn!(
                status = status.as_u16(),
                "drive token renewal answered an error"
            );
            return Err(SourceError::Down);
        }
        let t: TokenAnswer = serde_json::from_value(body).map_err(|_| SourceError::Failed)?;
        let life = t
            .expires_in
            .filter(|s| *s > 0)
            .unwrap_or(DEFAULT_EXPIRES_IN);
        if let Ok(mut tokens) = self.tokens.lock() {
            let until = Instant::now() + Duration::from_secs(life);
            tokens.insert((team, connection), (t.access_token.clone(), until));
        }
        Ok(t.access_token)
    }

    /// Sends the request `build` makes with the connection's token; a `401` renews the token and
    /// asks once more. Whatever status comes back is the caller's to read.
    async fn send(
        &self,
        team: Uuid,
        connection: Uuid,
        build: impl Fn(&reqwest::Client, &str) -> RequestBuilder,
    ) -> Result<reqwest::Response, SourceError> {
        let mut renewed = false;
        loop {
            let token = self.token(team, connection).await?;
            let sent = build(&self.client, &self.api_url)
                .bearer_auth(&token)
                .send()
                .await;
            let res = sent.map_err(|e| {
                tracing::warn!(error = %e.without_url(), "drive call failed");
                SourceError::Down
            })?;
            if res.status() == StatusCode::UNAUTHORIZED && !renewed {
                renewed = true;
                self.forget(team, connection);
                continue;
            }
            return Ok(res);
        }
    }

    /// What a refused call means. Drive says why in `error.errors[0].reason`.
    async fn refusal(res: reqwest::Response) -> SourceError {
        let status = res.status();
        let body: Value = res.json().await.unwrap_or(Value::Null);
        let reason = body["error"]["errors"][0]["reason"]
            .as_str()
            .unwrap_or_default();
        tracing::info!(status = status.as_u16(), reason, "drive refused a call");
        match (status.as_u16(), reason) {
            // The token works but the app may not read this file: not the one picked, or the
            // access to it was removed.
            (404, _) | (403, "forbidden" | "insufficientFilePermissions" | "notFound") => {
                SourceError::NoFile
            }
            (403, "downloadQuotaExceeded" | "userRateLimitExceeded" | "rateLimitExceeded")
            | (429, _) => SourceError::Quota,
            (401, _) => SourceError::Gone,
            (403, "cannotDownloadFile") => SourceError::NoFile,
            (500..=599, _) => SourceError::Down,
            _ => SourceError::Failed,
        }
    }

    fn media_url(&self, file: &Ref) -> String {
        format!(
            "{}/drive/v3/files/{}?alt=media&supportsAllDrives=true",
            self.api_url, file.file_id
        )
    }
}

fn span(range: &Range<u64>) -> String {
    format!("bytes={}-{}", range.start, range.end.saturating_sub(1))
}

#[async_trait]
impl Source for Drive {
    async fn account(&self, access_token: &str) -> Result<Account, SourceError> {
        let url = format!("{}/drive/v3/about", self.api_url);
        let sent = self
            .client
            .get(url)
            .query(&[("fields", "user(emailAddress,permissionId)")])
            .bearer_auth(access_token)
            .timeout(CALL_TIMEOUT)
            .send()
            .await;
        let res = sent.map_err(|e| {
            tracing::warn!(error = %e.without_url(), "drive account lookup failed");
            SourceError::Down
        })?;
        if !res.status().is_success() {
            return Err(Self::refusal(res).await);
        }
        let body: Value = res.json().await.map_err(|_| SourceError::Failed)?;
        let user = &body["user"];
        let id = user["permissionId"]
            .as_str()
            .filter(|i| !i.is_empty() && i.len() <= 128)
            .ok_or(SourceError::Failed)?;
        let email = user["emailAddress"]
            .as_str()
            .filter(|e| !e.is_empty() && e.len() <= 254)
            .map(str::to_owned);
        Ok(Account {
            id: id.to_owned(),
            email,
        })
    }

    async fn picker_token(&self, team: Uuid, connection: Uuid) -> Result<PickerToken, SourceError> {
        let access_token = self.token(team, connection).await?;
        let left = self
            .tokens
            .lock()
            .ok()
            .and_then(|t| t.get(&(team, connection)).map(|(_, until)| *until))
            .map_or(0, |until| {
                until.saturating_duration_since(Instant::now()).as_secs()
            });
        Ok(PickerToken {
            access_token,
            expires_in: left,
        })
    }

    async fn describe(&self, team: Uuid, file: &Ref) -> Result<Facts, SourceError> {
        let res = self
            .send(team, file.connection, |client, api| {
                let url = format!("{api}/drive/v3/files/{}", file.file_id);
                let query = [("fields", FIELDS), ("supportsAllDrives", "true")];
                client.get(url).query(&query).timeout(CALL_TIMEOUT)
            })
            .await?;
        if !res.status().is_success() {
            return Err(Self::refusal(res).await);
        }
        let meta: Metadata = res.json().await.map_err(|_| SourceError::Failed)?;
        if meta.trashed {
            return Err(SourceError::NoFile);
        }
        // A Google Docs file has no size: it would have to be exported, not read in parts.
        let size: u64 = meta
            .size
            .and_then(|s| s.parse().ok())
            .filter(|s| *s > 0)
            .ok_or(SourceError::NoSize)?;
        let listed = match meta.mime_type.as_deref() {
            Some("video/mp4") => "video/mp4",
            Some("video/quicktime") => "video/quicktime",
            _ => return Err(SourceError::NotVideo),
        };
        // Proof that the file can be read in parts, and is the video it says: the first bytes
        // come back as `206` whose total is the size, and look like the type.
        let head = 0..size.min(PROBE_BYTES);
        let res = self.open(team, file, head.clone()).await?;
        let total = res
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit('/').next())
            .and_then(|n| n.parse::<u64>().ok());
        if total != Some(size) {
            return Err(SourceError::NoRange);
        }
        let bytes = res.bytes().await.map_err(|_| SourceError::Down)?;
        if bytes.len() as u64 != head.end {
            return Err(SourceError::Failed);
        }
        if crate::services::media::sniff(&bytes) != Some(listed) {
            return Err(SourceError::NotVideo);
        }
        let duration_ms = meta
            .video
            .as_ref()
            .and_then(|v| v["durationMillis"].as_str())
            .and_then(|d| d.parse().ok());
        Ok(Facts {
            size,
            content_type: listed,
            duration_ms,
        })
    }

    async fn open(
        &self,
        team: Uuid,
        file: &Ref,
        range: Range<u64>,
    ) -> Result<reqwest::Response, SourceError> {
        let url = self.media_url(file);
        let res = self
            .send(team, file.connection, |client, _| {
                client
                    .get(&url)
                    .header(reqwest::header::RANGE, span(&range))
            })
            .await?;
        match res.status() {
            StatusCode::PARTIAL_CONTENT => Ok(res),
            // `Range` ignored: the whole file would come, which is never what a chunk is.
            StatusCode::OK => Err(SourceError::NoRange),
            _ => Err(Self::refusal(res).await),
        }
    }
}
