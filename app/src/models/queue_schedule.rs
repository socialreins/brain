use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A social set's posting slots, in its own time zone (`http::handlers::queue`).
#[model(table = "queue_schedules")]
pub struct QueueSchedule {
    #[key]
    pub social_set_id: Uuid,
    pub team_id: Uuid,
    /// An IANA zone, e.g. `Asia/Dhaka`.
    pub time_zone: String,
    /// Sorted minutes of the week: `weekday * 1440 + minute_of_day`, weekday 0 is Sunday.
    pub slots: serde_json::Value,
    /// The minutes of the week (as in `slots`) of the slots that are secondary; the others are primary.
    pub secondary: serde_json::Value,
    pub updated_at: Timestamp,
}
