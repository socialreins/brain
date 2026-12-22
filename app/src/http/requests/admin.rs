//! What `admin` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Deserialize, IntoParams)]
pub struct ListQuery {
    /// Case-insensitive substring to match, at most 200 characters.
    pub q: Option<String>,
    /// Rows per page, 1 to 200. 50 when absent.
    pub limit: Option<u64>,
    /// Rows to skip. 0 when absent.
    pub offset: Option<u64>,
}

/// `GET /admin/failed-posts`.
#[derive(Deserialize, IntoParams)]
pub struct FailedPostsQuery {
    /// Only this team's posts.
    pub team_id: Option<Uuid>,
    /// Only this network's posts, e.g. `bluesky`: lowercase letters, at most 30. Blank means all.
    pub platform: Option<String>,
    /// Rows per page, 1 to 200. 50 when absent.
    pub limit: Option<u64>,
    /// Rows to skip. 0 when absent.
    pub offset: Option<u64>,
}

#[derive(Deserialize, IntoParams)]
pub struct InviteQuery {
    /// How many to invite, 1 to 50.
    pub count: Option<u64>,
}

#[derive(Deserialize, ToSchema)]
pub struct InviteBody {
    /// The signups to invite, 1 to 50: the ids a preview listed.
    pub ids: Vec<Uuid>,
}

#[derive(Deserialize, ToSchema)]
pub struct TakeDown {
    /// `true` switches the page off for everyone, `false` gives it back.
    pub taken_down: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct DisableShortLink {
    /// `true` switches the link off for everyone, `false` gives it back.
    pub disabled: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct DisableTeamShortLinks {
    /// `true` switches all of the team's short links off, `false` gives them back.
    pub disabled: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct HideWall {
    /// `true` takes the wall down for everyone, `false` gives it back.
    pub hidden: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct NewCredits {
    /// `x` or `ai`.
    pub kind: String,
    /// 1 to 1,000,000.
    pub amount: i64,
}

#[derive(Deserialize, ToSchema)]
pub struct CompPlan {
    /// `scheduler` or `automation`.
    pub plan: String,
}

#[derive(Deserialize, ToSchema)]
pub struct NewSignupSettings {
    /// `open`, `closed` or `domains`.
    pub mode: String,
    /// At most 50 domains or email addresses; trimmed, lowercased and deduplicated. Mode
    /// `domains` needs at least one.
    #[serde(default)]
    pub domains: Vec<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct NewSocialApp {
    /// The app's id, 1 to 200 characters without spaces.
    pub client_id: String,
    /// The app's secret, up to 500 characters without spaces. Left out or blank, the saved secret
    /// stays (`422 client_secret_required` when none is saved here).
    #[serde(default)]
    pub client_secret: Option<String>,
    /// Only for the networks that list an `extra` field: up to 200 characters without spaces.
    /// Left out, the saved value stays; an empty string clears it.
    #[serde(default)]
    pub extra: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct HideConfigWarning {
    /// `true` hides the warning as it reads now; `false` shows it again.
    pub hidden: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct NewSetupState {
    /// Every step now skipped: the list replaces the saved one. Up to 30 ids of lower case letters,
    /// digits, `-` and `_`, at most 40 characters each.
    pub skipped: Vec<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct NewAppFlag {
    /// Ticked (`true`) or not. A saved answer replaces the server's setting either way.
    pub enabled: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct NewAdmin {
    /// An email address; it need not belong to a user yet.
    pub email: String,
}

#[derive(Deserialize, ToSchema)]
pub struct NewServerSettings {
    /// Key to value. A blank value clears a setting that is not a secret and keeps a secret.
    pub values: std::collections::BTreeMap<String, String>,
}

#[derive(Deserialize, ToSchema)]
pub struct TestMail {
    /// Where to send the test mail, usually the admin's own address.
    pub to: String,
}

#[derive(Deserialize, ToSchema)]
pub struct RunDiagnostics {
    /// The address the admin's browser used for the console (`window.location.origin`), so the
    /// report can compare it with `WEB_URL` and `CORS_ORIGINS`. Anything that is not an http
    /// or https address, or is longer than 300 characters, is ignored.
    #[serde(default)]
    pub origin: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct NewStorageBudget {
    /// Bytes: 0 is unlimited for this team, and the most is 1 TiB (1099511627776). `null`
    /// clears the team's own budget, which returns it to `TEAM_STORAGE_BYTES`.
    pub bytes: Option<i64>,
}
