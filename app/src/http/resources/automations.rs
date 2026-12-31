//! What `automations` answers: the shapes its handlers serialise.
use crate::http::resources::inbox::Author;
use crate::services::automation_misses::{Miss, Verdict};
use crate::services::automations::{Action, ActionResult, Conditions, Step};
use crate::services::x_automation;
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Automation {
    pub id: Uuid,
    /// The automation's number, unique over every team: the address web pages use. Every `{id}`
    /// of an automation route takes it as well as `id`.
    pub number: i64,
    pub name: String,
    pub active: bool,
    /// When it was last switched on; items received before that never run it.
    pub activated_at: DateTime<FixedOffset>,
    /// `button_clicked`, `comment_received`, `dm_received`, `like_received`,
    /// `mention_received`, `new_follower`, `repost_received`, `story_mention` or `story_reply`.
    pub trigger: String,
    pub conditions: Conditions,
    /// Empty for a flow.
    pub actions: Vec<Action>,
    /// A flow's steps, in order; null for an automation with `actions`.
    pub steps: Option<Vec<Step>>,
    /// A public reply sent when a `send_dm` could not go (`dm_not_allowed`, `no_dm_access`)
    /// and no `reply_publicly` went out.
    pub fallback_public_reply: Option<String>,
    /// Minutes before it answers the same person again (1 to 10080); null: no cool-down.
    pub cooldown_minutes: Option<i32>,
    /// Most runs of this automation in a day (1 to 500); null: only the team's daily cap.
    pub daily_cap: Option<i32>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<FixedOffset>,
    pub updated_at: DateTime<FixedOffset>,
    /// How often it ran, by status; in the list and on `GET /automations/{id}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runs: Option<RunStats>,
    /// It is the team's AI comment replies (`/v1/team/ai`): changed, switched and deleted only
    /// there (`409 managed`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub managed: bool,
}

#[derive(Serialize, ToSchema, Default, Debug, PartialEq, Eq)]
pub struct RunStats {
    pub sent: i64,
    pub skipped: i64,
    pub failed: i64,
    pub running: i64,
    /// Runs of a flow at a `wait` step.
    pub waiting: i64,
    pub total: i64,
    /// The same as `total`, kept for older clients.
    pub count: i64,
    pub last_at: Option<DateTime<FixedOffset>>,
    /// Why runs were skipped or failed, with how many each (`reason` of the run), most first.
    pub reasons: Vec<ReasonCount>,
}

#[derive(Serialize, ToSchema, Debug, PartialEq, Eq)]
pub struct ReasonCount {
    pub reason: String,
    pub count: i64,
}

#[derive(Serialize, ToSchema)]
pub struct Run {
    pub id: Uuid,
    pub automation_id: Uuid,
    pub inbox_item_id: Uuid,
    /// The item's `number`; `null` once the item is gone.
    pub inbox_item_number: Option<i64>,
    /// Who wrote the item, as in `GET /inbox-items/{id}`; `null` once the item is gone.
    pub author: Option<Author>,
    /// `running`, `waiting` (a flow at a `wait` step, or an action list that runs again after its AI provider gave no answer: `step_index` null, `results` empty, `resume_at` set), `sent`, `failed` or `skipped`. A flow's
    /// run is `sent` once every step went out, else it has the status of the send that ended it.
    pub status: String,
    /// Why not everything was sent: `dm_not_allowed`, `no_dm_access`, `rate_limited`,
    /// `no_public_page`, `daily_cap`, `reconnect_required`, `interrupted`, `bluesky_refused`, ...
    /// and, for a waiting run of a flow that was switched off or whose steps were changed,
    /// `automation_changed`.
    pub reason: Option<String>,
    pub results: Vec<ActionResult>,
    /// A flow's step last tried, from 0 (the `wait` itself while `waiting`); null for an
    /// automation with `actions`.
    pub step_index: Option<i32>,
    /// When a `waiting` run goes on; null otherwise.
    pub resume_at: Option<DateTime<FixedOffset>>,
    /// How often it was tried again after a rate limit refused a send (by itself up to 3
    /// times, 5, 10 and 15 minutes later, or by a person).
    pub retries: i32,
    /// A person may try it again (`POST /automations/{id}/runs/{run_id}/retry`): the platform
    /// rate limited a send, so nothing of it went out.
    pub can_retry: bool,
    pub created_at: DateTime<FixedOffset>,
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct RunPage {
    /// Newest first.
    pub runs: Vec<Run>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct MissList {
    /// Newest first, at most 50, kept 14 days.
    pub misses: Vec<Miss>,
}

#[derive(Serialize, ToSchema)]
pub struct VerdictList {
    /// Oldest automation first; only those that were on when the item came and have a run or a
    /// recorded reason.
    pub automations: Vec<Verdict>,
}

#[derive(Serialize, ToSchema)]
pub struct Estimate {
    /// The automation acts on at least one X account of the team.
    pub x: bool,
    /// What one run costs on X (see `Outcome::cost`); absent when `x` is false.
    pub cost: Option<x_automation::Cost>,
}

/// One LinkedIn account and why automations do not run on it.
#[derive(Serialize, ToSchema)]
pub struct LinkedInAccount {
    pub id: Uuid,
    /// `linkedin_no_automations` (its comments can be read, and LinkedIn forbids answering them
    /// automatically), `linkedin_needs_approval` (LinkedIn has not approved the Community Management API
    /// for this app), `linkedin_personal_profile` (apps cannot read comments on a member's
    /// posts) or `linkedin_needs_scope` (a Page connected without the comment permissions).
    pub status: String,
    /// What it means and what to do.
    pub message: String,
}

#[derive(Serialize, ToSchema)]
pub struct LinkedInStatus {
    /// Whether this server says LinkedIn approved the Community Management API for the app
    /// (`LINKEDIN_COMMUNITY_API`). Off until then, and every account is `linkedin_needs_approval`.
    pub approved: bool,
    pub accounts: Vec<LinkedInAccount>,
}
