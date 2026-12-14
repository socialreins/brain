//! What `reply_setup` answers: the shapes its handlers serialise.
use crate::services::reply_rules::{Check, Level, Rule};
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

/// The body of `409 setup_needed`.
#[derive(Serialize, ToSchema)]
pub struct SetupNeeded {
    /// `setup_needed`.
    pub error: String,
    /// The level whose setup is missing: `team`, or `set` for a set that switched replies on
    /// for itself.
    pub level: Level,
    /// The set, when `level` is `set`.
    pub set_id: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct Limits {
    /// Longest instructions one level saves, in characters.
    pub instructions_chars: usize,
    /// Most rules one level holds.
    pub rules: usize,
    /// Longest rule, in characters.
    pub rule_chars: usize,
    /// The languages a level may pick, with their names.
    pub languages: Vec<LanguageOption>,
    /// Most other languages beside the primary one.
    pub extra_languages: usize,
}

#[derive(Serialize, ToSchema)]
pub struct LanguageOption {
    /// ISO 639-1 code.
    pub code: &'static str,
    pub name: &'static str,
}

/// A set with a saved level, in the team's answer.
#[derive(Serialize, ToSchema)]
pub struct SetSummary {
    pub set_id: Uuid,
    pub name: String,
    /// `off` or `suggest` for this set alone; null follows the team.
    pub mode: Option<String>,
    pub setup: bool,
}

#[derive(Serialize, ToSchema)]
pub struct ReplySetup {
    pub level: Level,
    /// The set, when `level` is `set`.
    pub set_id: Option<Uuid>,
    /// This level saved its setup. For the team: suggestions run. For a set it matters only
    /// while the set's `mode` is `suggest`.
    pub setup: bool,
    pub setup_at: Option<DateTime<FixedOffset>>,
    /// A set only: `off` or `suggest` for this set alone; null follows the team's switch.
    pub mode: Option<String>,
    /// Free text, up to 2000 characters; null for none.
    pub instructions: Option<String>,
    /// `saved`: written here. `voice` (the team only): never written, and this is the team's
    /// voice from `/v1/team/ai` standing in, sent as before while the team learns. Null when
    /// there are none.
    pub instructions_from: Option<String>,
    pub rules: Vec<Rule>,
    /// A set only: the ids of the team rules it switched off for itself.
    pub rules_off: Vec<Uuid>,
    /// The primary language of replies, an ISO 639-1 code: the one a reply is written in when
    /// the commenter's language is not one of `extra_languages`. The team: `en` until picked.
    /// A set: null follows the team's languages.
    pub language: Option<String>,
    /// The other languages replies may be in, beside `language`.
    pub extra_languages: Vec<String>,
    /// The team only: the sets that saved a level of their own, the default set first.
    pub sets: Vec<SetSummary>,
    pub limits: Limits,
}

/// One part of the previewed prompt and where it comes from.
#[derive(Serialize, ToSchema)]
pub struct PreviewLine {
    /// `tone`, `voice`, `instructions`, `rule` or `learned` (a learned line, the weakest
    /// part: a set's own come before the team's).
    pub kind: String,
    /// `team`, `set`, or `default` for the tone of a team that wrote none.
    pub from: String,
    pub text: String,
    /// A rule's id.
    pub rule_id: Option<Uuid>,
    /// A rule's check, when it is checked on every suggestion.
    pub check: Option<Check>,
    /// A learned line's id.
    pub line_id: Option<Uuid>,
}

/// A learned line that is not in the previewed prompt because it goes against a checked rule.
#[derive(Serialize, ToSchema)]
pub struct LearnedOff {
    pub line_id: Uuid,
    /// `team` or `set`: the level the line belongs to.
    pub from: String,
    pub text: String,
    /// The rule it goes against, in the team's words.
    pub rule: String,
}

#[derive(Serialize, ToSchema)]
pub struct Preview {
    pub level: Level,
    pub set_id: Option<Uuid>,
    /// The team's part of the message a suggestion call sends, character for character: the
    /// tone, the voice (only while it stands in for instructions) and the instructions and
    /// rules of the team and the set.
    pub prompt: String,
    /// What the fixed instructions say about the team's instructions and rules, as sent;
    /// empty when there are none.
    pub guidance: String,
    /// The languages replies may be in under this level, the primary one first (ISO 639-1
    /// codes); a reply in any other is written in the first.
    pub languages: Vec<String>,
    /// The parts of `prompt` in order, each with the level it comes from.
    pub lines: Vec<PreviewLine>,
    /// The team rules this set switched off: not in the prompt.
    pub rules_off: Vec<Rule>,
    /// The learned lines a checked rule keeps out of the prompt. A line a person marked
    /// wrong, and every learned line while the team's learning is off, is not sent either
    /// and not listed here.
    pub learned_off: Vec<LearnedOff>,
}
