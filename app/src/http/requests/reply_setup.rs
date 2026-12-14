//! What `reply_setup` accepts: the bodies and queries its handlers read.
use crate::services::reply_rules::Check;
use schemars::JsonSchema;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RuleInput {
    /// The id of a rule saved before, to keep it (a set switches team rules off by id);
    /// absent for a new rule.
    #[serde(default)]
    pub id: Option<Uuid>,
    /// 1 to 200 characters, one line.
    pub text: String,
    /// `false`: state the rule only, never check it. Absent: `true`.
    #[serde(default = "yes")]
    pub checked: bool,
    /// A check set by hand, for a rule whose words name none. Leave it out to have the check
    /// read from the words: a wording that is recognised always wins over this.
    #[serde(default)]
    pub check: Option<Check>,
    /// As answered: `true` says `check` was read from the words, so it is read again and the
    /// `check` sent along is ignored. A saved rule can be sent back as it was answered.
    #[serde(default)]
    pub recognised: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplySetupInput {
    /// Up to 2000 characters; empty or null for none.
    #[serde(default)]
    pub instructions: Option<String>,
    /// Up to 30, the whole list (a rule left out is deleted).
    #[serde(default)]
    pub rules: Vec<RuleInput>,
    /// "I want none": needed to save a level with no instructions and no rules.
    #[serde(default)]
    pub none: bool,
    /// A set only: `off` or `suggest` for this set alone; null follows the team's switch.
    #[serde(default)]
    pub mode: Option<String>,
    /// A set only: the ids of the team rules to switch off for this set. An id that is no
    /// rule of the team is dropped.
    #[serde(default)]
    pub rules_off: Vec<Uuid>,
    /// The languages replies may be in. Absent: left as they are. A set sends `primary: null`
    /// to follow the team's languages again.
    #[serde(default)]
    pub languages: Option<LanguagesInput>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LanguagesInput {
    /// ISO 639-1 code of one of the listed languages. The team: null is English.
    pub primary: Option<String>,
    /// Up to 5 more, not the primary one.
    #[serde(default)]
    pub extra: Vec<String>,
}

#[derive(Deserialize, IntoParams, JsonSchema)]
pub struct PreviewQuery {
    /// A live set of the team: the preview is the team's part with this set's on top. Absent:
    /// the team's alone.
    pub set: Option<Uuid>,
}

fn yes() -> bool {
    true
}
