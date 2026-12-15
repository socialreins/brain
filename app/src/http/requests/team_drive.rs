//! What `team_drive` accepts: the bodies its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DriveSwitch {
    /// Whether the team may use Google Drive for media.
    pub enabled: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DriveFile {
    /// The id of a file the person picked in Google's Picker (letters, digits, `-` and `_`).
    pub file_id: String,
}
