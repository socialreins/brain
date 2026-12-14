//! What `reply_learning` answers: the shapes its handlers serialise.
use crate::services::reply_learning::{Changes, EvidenceCounts, LearningCost};
use crate::services::reply_rules::{Level, Rule};
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

/// One run of one level, as it is answered.
#[derive(Serialize, ToSchema)]
pub struct LearningRun {
    pub id: Uuid,
    /// The runs one trigger started (the team's level and each set's) share this.
    pub batch_id: Uuid,
    pub level: Level,
    /// The set, when `level` is `set`.
    pub set_id: Option<Uuid>,
    /// `schedule` or `manual` ("Update now").
    pub trigger: String,
    /// `running`, `done`, `skipped_no_credits`, `skipped_no_evidence` or `failed`.
    pub status: String,
    /// Why it was skipped or failed: `not_enough_new_replies`, `no_ai_credits`,
    /// `ai_daily_cap`, `ai_failed` (the model gave no answer), `bad_answer` (an answer that
    /// could not be read), `ai_off`, `no_ai_key`, `interrupted` (a restart) or `internal`.
    pub reason: Option<String>,
    pub started_at: DateTime<FixedOffset>,
    pub finished_at: Option<DateTime<FixedOffset>>,
    /// How much evidence the level had.
    pub evidence: EvidenceCounts,
    /// What the run changed in the level's lines.
    pub changes: Changes,
    /// `changes` holds something.
    pub changed: bool,
    /// The tokens the provider counted for the call, when it says so.
    pub input_tokens: Option<i32>,
    pub output_tokens: Option<i32>,
    /// The AI calls the run was charged: 1, or 0 on the team's own key, when it was skipped
    /// or when it failed (a failed run is given back).
    pub cost: i32,
    /// What paid: `plan` (the monthly allowance), `credit`, `daily_cap` (billing off: one of
    /// the team's daily calls on our key), `own_key` or `free`; null when nothing was asked.
    pub charged: Option<String>,
    pub model: Option<String>,
}

/// The team's schedule, what it may pick and what a run costs.
#[derive(Serialize, ToSchema)]
pub struct Schedule {
    /// `off`, `weekly` or `daily`.
    pub schedule: String,
    /// The schedules this team may pick, `off` always among them. With billing on: `weekly`
    /// on every live plan, `daily` on the top plan; a self-hosted install and a team on its
    /// own AI key pick freely. Another one answers `402 plan_limit`.
    pub allowed: Vec<String>,
    /// When the next scheduled run is due; null while the schedule is off, the team's
    /// learning or AI is off, or a run is due now.
    pub next_run_at: Option<DateTime<FixedOffset>>,
    /// When "Update now" may be used again; null when it may be used now.
    pub update_now_at: Option<DateTime<FixedOffset>>,
    pub cost: LearningCost,
}

/// The learning run in `GET /team/ai`.
#[derive(Serialize, ToSchema)]
pub struct LearningSummary {
    pub schedule: Schedule,
    /// A run of the team is going on.
    pub running: bool,
    /// The team's newest run, of any level.
    pub last_run: Option<LearningRun>,
    /// `skipped_no_credits` or `failed` when the newest finished run ended so, to tell the
    /// owner; null otherwise.
    pub notice: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct LearnedLine {
    pub id: Uuid,
    /// One plain sentence, up to 200 characters.
    pub text: String,
    /// The run keeps it untouched.
    pub pinned: bool,
    /// A person changed its text: the run keeps their wording.
    pub edited: bool,
    /// `right` or `wrong`, a person's word for the next run; null for none. A line marked
    /// wrong is out of the prompt at once and removed by the next run; one marked right is
    /// kept as it is by the next run, which uses the mark up.
    pub verdict: Option<String>,
    /// The line is in the prompt of this level now.
    pub in_prompt: bool,
    /// Why it is not: `learn_off` (the team's learning is off), `marked_wrong`,
    /// `rule` (it goes against the checked rule in `rule`) or `repeated` (a rule or an
    /// earlier line already says it); null when it is.
    pub left_out: Option<String>,
    /// The rule a line with `left_out: "rule"` goes against, in the team's words.
    pub rule: Option<String>,
    /// The run that wrote or last reworded it.
    pub run_id: Option<Uuid>,
    pub created_at: DateTime<FixedOffset>,
    /// When it last changed: written, reworded, edited, pinned or marked.
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct LineLimits {
    /// Most learned lines one level holds.
    pub lines: usize,
    /// Longest line, in characters.
    pub line_chars: usize,
}

/// A set with a level of its own, in the team's answer.
#[derive(Serialize, ToSchema)]
pub struct SetLearning {
    pub set_id: Uuid,
    pub name: String,
    /// Its own learned lines.
    pub lines: i64,
    /// When a run last looked at it.
    pub last_run_at: Option<DateTime<FixedOffset>>,
}

#[derive(Serialize, ToSchema)]
pub struct Learning {
    pub level: Level,
    /// The set, when `level` is `set`.
    pub set_id: Option<Uuid>,
    /// The team's learning switch (`/team/ai`). Off: no run starts and no learned line is
    /// sent; the lines are kept and shown.
    pub learn: bool,
    /// The team saved its setup for AI replies: no run starts before.
    pub setup: bool,
    /// This level has a saved level of its own. A set without one has no learned lines of
    /// its own and no run looks at it: it follows the team.
    pub has_level: bool,
    /// The level's learned lines, in the order the prompt has them.
    pub lines: Vec<LearnedLine>,
    pub limits: LineLimits,
    /// A run of the team is going on (ask again in a few seconds).
    pub running: bool,
    /// The level's newest run.
    pub last_run: Option<LearningRun>,
    /// The level's newest run that changed its lines: "when they last changed and what".
    pub last_change: Option<LearningRun>,
    /// The level's newest runs, at most 10, newest first.
    pub history: Vec<LearningRun>,
    /// The team only: the schedule, the schedules it may pick and what a run costs.
    pub schedule: Option<Schedule>,
    /// The team only: the sets with a level of their own.
    pub sets: Vec<SetLearning>,
}

#[derive(Serialize, ToSchema)]
pub struct MadeRule {
    /// The level's rules after the line joined them, as `/reply-setup` answers them.
    pub rules: Vec<Rule>,
    /// The line's level without the line.
    pub learning: Learning,
}
