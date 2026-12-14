use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A rule or flow that answers an inbox item on its own (`services::automations`).
#[model(table = "automations")]
pub struct Automation {
    pub id: Uuid,
    /// The number web addresses use: one counter over every team, set by the column's identity.
    #[default]
    pub number: i64,
    pub team_id: Uuid,
    pub name: String,
    #[default]
    pub active: bool,
    /// When it was last switched on; items received before it never run it.
    #[default]
    pub activated_at: Timestamp,
    /// `button_clicked`, `comment_received`, `dm_received`, `mention_received`, `new_follower`
    /// `story_mention` (Instagram: someone mentioned the account in a story) or `story_reply`.
    pub trigger: String,
    /// `automations::Conditions` as JSON.
    pub conditions: serde_json::Value,
    /// A JSON list of `automations::Action`; empty for a flow.
    #[default]
    pub actions: serde_json::Value,
    /// A flow: a JSON list of `automations::Step`. Null for an automation with `actions`.
    pub steps: Option<serde_json::Value>,
    pub fallback_public_reply: Option<String>,
    /// Minutes before it answers the same person again; null: no cool-down.
    pub cooldown_minutes: Option<i32>,
    /// Most runs of this automation in a day; null: only the team's cap.
    pub daily_cap: Option<i32>,
    pub created_by: Option<Uuid>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
