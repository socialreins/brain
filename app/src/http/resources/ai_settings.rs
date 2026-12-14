//! What `ai_settings` answers: the shapes its handlers serialise.
use crate::http::handlers::ai_settings::Features;
use crate::http::resources::ai_key::AiKey;
use crate::http::resources::reply_learning::LearningSummary;
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Usage {
    /// Calls on our key in the last 24 hours.
    pub used: i64,
    /// What a team may use in 24 hours (`AI_DAILY_CAP`); 0 is no cap.
    pub cap: i64,
}

#[derive(Serialize, ToSchema)]
pub struct AiSettings {
    /// `off`, `ours` or `own`.
    pub source: String,
    /// How replies should sound, in the team's words; null for the default.
    pub tone: Option<String>,
    pub features: Features,
    /// Our key is set on this server, so `ours` can be picked.
    pub ours_available: bool,
    /// Billing is on: our key is paid from the plan's allowance, then credits (see Billing).
    pub metered: bool,
    /// Billing off and source `ours`: the calls used against the daily allowance.
    pub usage: Option<Usage>,
    /// The team's own key without the key itself; owners and admins only, null otherwise.
    pub key: Option<AiKey>,
    /// The number of the automation `auto` runs as, while it is on.
    pub auto_automation: Option<i64>,
    /// Suggestions learn from the replies this team sent after asking for them (only ever
    /// this team's own). Off: nothing new is kept and none are used, no learning run starts
    /// and learned lines are not sent (they are kept, and sent again when it is back on).
    pub learn: bool,
    /// How the team's replies sound, written from them on demand and editable; null for none.
    /// It is in the prompt only until the team saves instructions of its own
    /// (`/team/ai/reply-setup`), which then take its place.
    pub voice: Option<String>,
    /// Replies kept to learn from.
    pub examples: i64,
    /// The team saved its setup for AI replies (`/team/ai/reply-setup`): until it has,
    /// suggestions answer `409 setup_needed`.
    pub reply_setup: bool,
    /// The learning run for AI replies (`/team/ai/learning`): its schedule, the schedules
    /// this team may pick, what a run costs, and how the newest run ended. `notice` is set
    /// when that run was skipped for lack of credits or failed, so it is never silent.
    pub learning: LearningSummary,
}

#[derive(Serialize, ToSchema)]
pub struct Suggestions {
    /// 1 to 5 replies, each fit to send on the item's network. Nothing was sent.
    pub suggestions: Vec<String>,
    pub model: Option<String>,
    /// The kept set these suggestions are: send it back as `suggestion.set_id`, with the
    /// picked one's position as `suggestion.index`, on the reply that uses one. `null` when
    /// the team's learning is off (nothing was kept).
    pub set_id: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct Voice {
    /// A short description of how the team's replies sound. Not saved: `PUT /team/ai` saves it.
    pub voice: String,
}
