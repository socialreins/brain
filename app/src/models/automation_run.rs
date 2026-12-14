use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// One run of an automation on an inbox item (`services::automations`).
#[model(table = "automation_runs")]
pub struct AutomationRun {
    pub id: Uuid,
    pub automation_id: Uuid,
    pub inbox_item_id: Uuid,
    pub team_id: Uuid,
    /// `running`, `waiting` (a flow at a `wait` step), `sent`, `failed` or `skipped`.
    pub status: String,
    pub reason: Option<String>,
    /// One `{type, status, reason, remote_id}` per action tried.
    #[default]
    pub results: serde_json::Value,
    /// A flow's step last tried, from 0; null for an automation with `actions`.
    pub step_index: Option<i32>,
    /// When a `waiting` run goes on. Still set on a `running` one that a round took up and
    /// has not started yet.
    pub resume_at: Option<Timestamp>,
    /// Parked at a `wait_for_reply` step: goes on when the person's next DM comes
    /// (`reply_item_id`), else ends `skipped: no_reply` at `resume_at`.
    #[default]
    pub awaiting_reply: bool,
    /// The DM that answered the `wait_for_reply`; later DM steps go out in its conversation.
    pub reply_item_id: Option<Uuid>,
    /// Tries again after a rate limit refused a send (by itself, at most `MAX_RETRIES`, or by a
    /// person).
    #[default]
    pub retries: i32,
    /// The step a retry sends again already took its hit of the team's daily cap.
    #[default]
    pub retry_paid: bool,
    /// A flow's run: the md5 of the steps (as jsonb text) it started on.
    pub steps_hash: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
