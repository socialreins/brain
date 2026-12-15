//! What `team_drive` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct DriveStatus {
    /// Whether this server offers Google Drive for media (a Google app, a Picker API key and a
    /// project number are set). When not, nothing else here can be used.
    pub offered: bool,
    /// The team's switch (off by default).
    pub enabled: bool,
    /// Whether an account is connected.
    pub connected: bool,
    /// Google refused the connection (access removed in the Google account, or expired): connect
    /// again. Posts that use its files are warned about.
    pub needs_reconnect: bool,
    /// The connected Google account's address, for the people who use its files to see whose it is.
    pub account_email: Option<String>,
    pub connected_at: Option<DateTime<FixedOffset>>,
    /// Whether the composer may offer Google Drive now: offered, on, connected and working.
    pub available: bool,
    /// Whether the caller may switch, connect and disconnect (owners and admins).
    pub can_manage: bool,
}

#[derive(Serialize, ToSchema)]
pub struct DrivePicker {
    /// Lets Google's Picker list the files of the team's account for about an hour. Never stored
    /// by the web app beyond the open picker.
    pub access_token: String,
    /// Seconds it still works.
    pub expires_in: u64,
    /// The Picker API key (restricted to the web app's address in the Google console).
    pub api_key: String,
    /// The Google Cloud project number (the Picker's app id).
    pub app_id: String,
}

#[derive(Serialize, ToSchema)]
pub struct DriveFileRef {
    /// What to put in a post's `media`: brain's own address for the file.
    pub url: String,
    pub file_id: String,
    pub size: u64,
    /// `video/mp4` or `video/quicktime`.
    pub content_type: String,
    pub duration_ms: Option<u64>,
}
