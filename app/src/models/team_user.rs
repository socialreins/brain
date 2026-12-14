use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A user's membership of a team. The table's key is `(team_id, user_id)`, which a model cannot
/// name, so it is read and written by query, never by `find`.
#[model(table = "team_user")]
pub struct TeamUser {
    #[key]
    pub team_id: Uuid,
    pub user_id: Uuid,
    /// `owner`, `admin` or `member` (see `socialreins_core::team::Role`).
    pub role: String,
    #[default]
    pub created_at: Timestamp,
}
