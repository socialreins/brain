//! Setup for AI replies (decision 0037 in ArchBoss, step 2): a team's own instructions and
//! rules, for the team and for single social sets, and the preview of the prompt part they
//! make. `reply_rules` has the rules themselves (inheritance, checks, recognised wordings);
//! this module stores a level (`ai_reply_layers`), finds the set a comment belongs to, and
//! decides whether suggestions may run yet.
//!
//! **Setup comes first.** Turning Comment replies on does not start suggestions: until the
//! level in effect has saved its setup (instructions or rules, or `none: true` for "I want
//! none"), `POST /v1/inbox-items/{id}/suggestions` answers `409 setup_needed` with the level.
//! The level in effect is the set when the item's set has switched replies on for itself
//! (`mode: "suggest"`), else the team. Teams that had suggestions on when migration
//! `m20270164` ran count as set up.
//!
//! **Which set a comment belongs to** (`set_of_item`): of the live sets that hold the item's
//! account and have a saved level, the set the comment's post was published from comes first,
//! then a set of the team's own making before the default set (which holds every account),
//! then the oldest set, then the lowest id. An account in no such set has the team's level only.
//!
//! **The voice.** Until a team saves instructions of its own, its `team_ai.voice` (decision
//! 0034) stands in for them: it is sent as `<voice>` while the team learns, exactly as before,
//! and `GET` answers it as the instructions with `instructions_from: "voice"`. Once
//! instructions are saved (also empty ones) the voice is no longer sent, so the prompt never
//! carries both. The tone stays what it was.
//!
//! **Learned lines** (step 3, `reply_learning`) are the third part of a level, read here for
//! the prompt (`with_learned`): the active lines of the team's level and of the set's, not
//! the ones a person marked wrong, and only while the team learns (`team_ai.learn`). The
//! preview shows them as `kind: "learned"` and names the ones a checked rule keeps out.
use axum::{
    extract::{rejection::QueryRejection, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, FixedOffset};
use schemars::JsonSchema;
use sea_orm::{ConnectionTrait, DbBackend, DbErr, QueryResult, Statement};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{
    ai_settings::{row_of, Row},
    auth::{internal, Body, FromWeb},
    teams::InTeam,
    waitlist::{error, Error},
};
use crate::{
    ai,
    models::inbox_items,
    reply_rules::{
        combine, recognise, Check, Kind, Languages, Layer, Learned, Level, Rule, Saved,
        LANGUAGE_NAMES, MAX_INSTRUCTIONS_CHARS, MAX_RULES, MAX_RULE_CHARS,
    },
    state::AppState,
};

/// What a set may say about Comment replies for itself; null follows the team.
pub const SET_MODES: [&str; 2] = ["off", "suggest"];

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn stmt(sql: &str, values: Vec<sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// One level as it is stored.
pub(super) struct Stored {
    /// The row's id; nil for a level that saved nothing (`shown`).
    pub(super) id: Uuid,
    pub(super) set: Option<Uuid>,
    pub(super) mode: Option<String>,
    /// NULL on the team's row: never written, the voice stands in.
    pub(super) instructions: Option<String>,
    pub(super) rules: Vec<Rule>,
    pub(super) rules_off: Vec<Uuid>,
    pub(super) setup_at: Option<DateTime<FixedOffset>>,
    /// The primary language of replies; NULL is English (team) or the team's (set).
    pub(super) language: Option<String>,
    pub(super) extra_languages: Vec<String>,
    /// The level's learned lines for the prompt; empty until `with_learned` reads them.
    pub(super) learned: Vec<Learned>,
}

pub(super) const COLS: &str =
    "l.id, l.social_set_id, l.mode, l.instructions, l.rules, l.rules_off, l.setup_at, \
     l.language, l.extra_languages";

pub(super) fn read(r: &QueryResult) -> Result<Stored, DbErr> {
    let rules: serde_json::Value = r.try_get("", "rules")?;
    let off: serde_json::Value = r.try_get("", "rules_off")?;
    let extra: serde_json::Value = r.try_get("", "extra_languages")?;
    Ok(Stored {
        id: r.try_get("", "id")?,
        learned: Vec::new(),
        set: r.try_get("", "social_set_id")?,
        mode: r.try_get("", "mode")?,
        instructions: r.try_get("", "instructions")?,
        rules: serde_json::from_value(rules).unwrap_or_default(),
        rules_off: serde_json::from_value(off).unwrap_or_default(),
        setup_at: r.try_get("", "setup_at")?,
        language: r.try_get("", "language")?,
        extra_languages: serde_json::from_value(extra).unwrap_or_default(),
    })
}

pub(super) async fn team_level(
    db: &impl ConnectionTrait,
    team: Uuid,
) -> Result<Option<Stored>, DbErr> {
    let sql = format!(
        "SELECT {COLS} FROM ai_reply_layers l WHERE l.team_id = $1 AND l.social_set_id IS NULL"
    );
    let row = db.query_one_raw(stmt(&sql, vec![team.into()])).await?;
    row.as_ref().map(read).transpose()
}

/// The saved level of the team's live set `set`.
pub(super) async fn set_level(
    db: &impl ConnectionTrait,
    team: Uuid,
    set: Uuid,
) -> Result<Option<Stored>, DbErr> {
    let sql = format!(
        "SELECT {COLS} FROM ai_reply_layers l JOIN social_sets s ON s.id = l.social_set_id \
         WHERE l.team_id = $1 AND l.social_set_id = $2 AND s.deleted_at IS NULL"
    );
    let row = db
        .query_one_raw(stmt(&sql, vec![team.into(), set.into()]))
        .await?;
    row.as_ref().map(read).transpose()
}

/// The saved level of the set `item` belongs to, by the rule in the module docs; `None` when
/// no live set that holds its account has one.
async fn set_of_item(
    db: &impl ConnectionTrait,
    item: &inbox_items::Model,
) -> Result<Option<Stored>, DbErr> {
    let sql = format!(
        "SELECT {COLS} FROM ai_reply_layers l JOIN social_sets s ON s.id = l.social_set_id \
         WHERE l.team_id = $1 AND s.team_id = $1 AND s.deleted_at IS NULL \
           AND (s.is_default OR EXISTS (SELECT 1 FROM social_account_social_set m \
                WHERE m.social_set_id = s.id AND m.social_account_id = $2)) \
         ORDER BY (s.id = (SELECT p.social_set_id FROM posts p \
                           WHERE p.id = $3 AND p.team_id = $1)) IS TRUE DESC, \
           s.is_default ASC, s.created_at ASC, s.id ASC LIMIT 1"
    );
    let values = vec![
        item.team_id.into(),
        item.social_account_id.into(),
        item.post_id.into(),
    ];
    let row = db.query_one_raw(stmt(&sql, values)).await?;
    row.as_ref().map(read).transpose()
}

/// The team's part of a suggestion prompt: what `ai::team_part` writes it from. Made here and
/// nowhere else, for the real call (`for_item`) and for the preview alike.
pub(super) struct Part {
    pub tone: String,
    pub voice: String,
    pub layer: Layer,
}

impl Part {
    /// The part of the message, exactly as it is sent.
    pub fn prompt(&self) -> String {
        ai::team_part(&self.tone, &self.voice, &self.layer)
    }
}

/// The saved level as `combine` takes it. Learned lines go along only while the team learns
/// (`learn`): off means they are not sent, as the voice and the examples are not (0034).
pub(super) fn saved(level: &Stored, learn: bool) -> Saved {
    Saved {
        instructions: level.instructions.clone().unwrap_or_default(),
        rules: level.rules.clone(),
        rules_off: level.rules_off.clone(),
        learned: if learn {
            level.learned.clone()
        } else {
            Vec::new()
        },
    }
}

/// Reads the learned lines of the team's level and the set's into them, for the prompt.
pub(super) async fn with_learned(
    db: &impl ConnectionTrait,
    team: &mut Option<Stored>,
    set: &mut Option<Stored>,
) -> Result<(), DbErr> {
    for level in [team, set].into_iter().flatten() {
        level.learned = super::reply_learning::for_prompt(db, level.id).await?;
    }
    Ok(())
}

/// The languages in effect: the team's, with a set's on top.
pub(super) fn languages_of(team: Option<&Stored>, set: Option<&Stored>) -> Languages {
    let none: (Option<String>, Vec<String>) = (None, Vec::new());
    let of = |l: Option<&Stored>| {
        l.map_or(none.clone(), |l| {
            (l.language.clone(), l.extra_languages.clone())
        })
    };
    let (team_l, set_l) = (of(team), of(set));
    Languages::of((&team_l.0, &team_l.1), (&set_l.0, &set_l.1))
}

/// The languages a reply to `item` may be in (decision 0040): its team's, with the set that
/// holds the comment on top. For the automatic replies, which do not run the suggestion setup.
pub async fn languages_for_item(
    db: &impl ConnectionTrait,
    item: &inbox_items::Model,
) -> Result<Languages, DbErr> {
    let team = team_level(db, item.team_id).await?;
    let set = set_of_item(db, item).await?;
    Ok(languages_of(team.as_ref(), set.as_ref()))
}

pub(super) fn part(settings: &Row, team: Option<&Stored>, set: Option<&Stored>) -> Part {
    let written = team.and_then(|t| t.instructions.as_deref());
    // The voice stands in until the team writes instructions, and only while it learns (0034).
    let voice = match written {
        None if settings.learn => settings.voice.clone().unwrap_or_default(),
        _ => String::new(),
    };
    let own = Saved {
        rules_off: Vec::new(),
        ..team.map(|t| saved(t, settings.learn)).unwrap_or_default()
    };
    let above = set.map(|s| saved(s, settings.learn));
    let mut layer = combine(&own, above.as_ref());
    layer.languages = languages_of(team, set);
    Part {
        tone: settings.tone.clone().unwrap_or_default(),
        voice,
        layer,
    }
}

/// Whether suggestions may run for an item, and with what.
pub(super) enum Gate {
    /// Comment replies are off for the item: the team's switch, or its set's own.
    FeatureOff,
    /// The level in effect has not saved its setup.
    SetupNeeded {
        level: Level,
        set: Option<Uuid>,
    },
    Ready(Part),
}

/// The gate for `item` of a team with `settings` (module docs have the rule).
pub(super) async fn for_item(
    db: &impl ConnectionTrait,
    settings: &Row,
    item: &inbox_items::Model,
) -> Result<Gate, DbErr> {
    let mut team = team_level(db, item.team_id).await?;
    let mut set = set_of_item(db, item).await?;
    if settings.learn {
        with_learned(db, &mut team, &mut set).await?;
    }
    let level = match set.as_ref().and_then(|s| s.mode.as_deref()) {
        Some("off") => return Ok(Gate::FeatureOff),
        Some(_) => Level::Set,
        None if settings.mode == "off" => return Ok(Gate::FeatureOff),
        None => Level::Team,
    };
    let done = match level {
        Level::Team => team.as_ref().is_some_and(|t| t.setup_at.is_some()),
        Level::Set => set.as_ref().is_some_and(|s| s.setup_at.is_some()),
    };
    if !done {
        let set = set.and_then(|s| s.set).filter(|_| level == Level::Set);
        return Ok(Gate::SetupNeeded { level, set });
    }
    Ok(Gate::Ready(part(settings, team.as_ref(), set.as_ref())))
}

/// Whether the team's own level finished setup, for `GET /v1/team/ai`.
pub(super) async fn team_done(db: &impl ConnectionTrait, team: Uuid) -> Result<bool, DbErr> {
    Ok(team_level(db, team)
        .await?
        .is_some_and(|t| t.setup_at.is_some()))
}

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

pub(super) fn setup_needed(level: Level, set: Option<Uuid>) -> Response {
    let body = SetupNeeded {
        error: "setup_needed".into(),
        level,
        set_id: set,
    };
    (StatusCode::CONFLICT, Json(body)).into_response()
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

/// The languages a level may pick and the most it may add beside its primary one.
const MAX_EXTRA_LANGUAGES: usize = 5;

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

fn limits() -> Limits {
    Limits {
        instructions_chars: MAX_INSTRUCTIONS_CHARS,
        rules: MAX_RULES,
        rule_chars: MAX_RULE_CHARS,
        languages: LANGUAGE_NAMES
            .iter()
            .map(|(code, name)| LanguageOption { code, name })
            .collect(),
        extra_languages: MAX_EXTRA_LANGUAGES,
    }
}

pub(super) fn shown(
    level: Level,
    set: Option<Uuid>,
    stored: Option<Stored>,
    voice: Option<&str>,
) -> ReplySetup {
    let written = stored.as_ref().and_then(|s| s.instructions.clone());
    let voice = voice.map(str::trim).filter(|v| !v.is_empty());
    let (instructions, from) = match (written, voice) {
        (Some(text), _) => (Some(text).filter(|t| !t.is_empty()), Some("saved")),
        (None, Some(v)) if level == Level::Team => (Some(v.to_owned()), Some("voice")),
        _ => (None, None),
    };
    let from = from.filter(|_| instructions.is_some()).map(str::to_owned);
    let stored = stored.unwrap_or(Stored {
        id: Uuid::nil(),
        learned: Vec::new(),
        set,
        mode: None,
        instructions: None,
        rules: Vec::new(),
        rules_off: Vec::new(),
        setup_at: None,
        language: None,
        extra_languages: Vec::new(),
    });
    ReplySetup {
        level,
        set_id: set,
        setup: stored.setup_at.is_some(),
        setup_at: stored.setup_at,
        mode: stored.mode,
        instructions,
        instructions_from: from,
        rules: stored.rules,
        rules_off: stored.rules_off,
        language: stored
            .language
            .or_else(|| (level == Level::Team).then(|| "en".to_owned())),
        extra_languages: stored.extra_languages,
        sets: Vec::new(),
        limits: limits(),
    }
}

pub(super) async fn team_answer(app: &AppState, team: Uuid) -> Result<ReplySetup, DbErr> {
    let settings = row_of(&app.db, team).await?;
    let stored = team_level(&app.db, team).await?;
    let mut out = shown(Level::Team, None, stored, settings.voice.as_deref());
    let rows = app
        .db
        .query_all_raw(stmt(
            "SELECT s.id, s.name, l.mode, l.setup_at FROM ai_reply_layers l \
             JOIN social_sets s ON s.id = l.social_set_id \
             WHERE l.team_id = $1 AND s.deleted_at IS NULL \
             ORDER BY s.is_default DESC, s.created_at, s.id",
            vec![team.into()],
        ))
        .await?;
    for r in &rows {
        let at: Option<DateTime<FixedOffset>> = r.try_get("", "setup_at")?;
        out.sets.push(SetSummary {
            set_id: r.try_get("", "id")?,
            name: r.try_get("", "name")?,
            mode: r.try_get("", "mode")?,
            setup: at.is_some(),
        });
    }
    Ok(out)
}

/// Whether `set` is a live set of `team`.
pub(super) async fn live(db: &impl ConnectionTrait, team: Uuid, set: Uuid) -> Result<bool, DbErr> {
    let row = db
        .query_one_raw(stmt(
            "SELECT 1 AS one FROM social_sets WHERE id = $1 AND team_id = $2 \
             AND deleted_at IS NULL",
            vec![set.into(), team.into()],
        ))
        .await?;
    Ok(row.is_some())
}

/// The team's own instructions and rules for AI replies, and the sets that have their own.
/// Every member.
#[utoipa::path(get, path = "/team/ai/reply-setup", tag = "billing",
    responses((status = 200, body = ReplySetup), (status = 401, body = Error)))]
async fn show_team(State(app): State<AppState>, t: InTeam) -> Response {
    match team_answer(&app, t.team.id).await {
        Ok(s) => Json(s).into_response(),
        Err(e) => internal(e, "reply setup read"),
    }
}

/// One set's own instructions and rules for AI replies, on top of the team's; empty for a set
/// that saved none (it follows the team). Every member. `404` for a set that is not a live set
/// of the team.
#[utoipa::path(get, path = "/social-sets/{id}/reply-setup", tag = "social-sets",
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ReplySetup), (status = 401, body = Error),
        (status = 404, body = Error)))]
async fn show_set(State(app): State<AppState>, t: InTeam, Path(id): Path<Uuid>) -> Response {
    let found = async {
        if !live(&app.db, t.team.id, id).await? {
            return Ok(None);
        }
        let stored = set_level(&app.db, t.team.id, id).await?;
        Ok::<_, DbErr>(Some(shown(Level::Set, Some(id), stored, None)))
    };
    match found.await {
        Ok(Some(s)) => Json(s).into_response(),
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "reply setup read"),
    }
}

fn yes() -> bool {
    true
}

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

/// The languages as they are kept: known codes only, each once, the primary one not among the
/// others. The error is the `422` code.
pub(super) fn languages_from(
    input: LanguagesInput,
) -> Result<(Option<String>, Vec<String>), &'static str> {
    let known = |c: &str| LANGUAGE_NAMES.iter().any(|(code, _)| *code == c);
    let primary = input.primary.filter(|p| !p.is_empty());
    if primary.as_deref().is_some_and(|p| !known(p)) {
        return Err("invalid_language");
    }
    let mut extra: Vec<String> = Vec::new();
    for c in input.extra {
        if !known(&c) {
            return Err("invalid_language");
        }
        if primary.as_deref() != Some(c.as_str()) && !extra.contains(&c) {
            extra.push(c);
        }
    }
    if extra.len() > MAX_EXTRA_LANGUAGES {
        return Err("too_many_languages");
    }
    // Other languages with no primary one are beside English.
    if primary.is_none() {
        extra.retain(|c| c != "en");
    }
    Ok((primary, extra))
}

/// The rules as they are kept: trimmed to one line, the check read from the words, a repeated
/// rule kept once. The error is the `422` code.
pub(super) fn rules_from(input: Vec<RuleInput>) -> Result<Vec<Rule>, &'static str> {
    if input.len() > MAX_RULES {
        return Err("too_many_rules");
    }
    let mut out: Vec<Rule> = Vec::with_capacity(input.len());
    for r in input {
        let text = r.text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() || text.chars().count() > MAX_RULE_CHARS {
            return Err("invalid_rule");
        }
        if out
            .iter()
            .any(|o| o.text.to_lowercase() == text.to_lowercase())
        {
            continue;
        }
        let read = recognise(&text).filter(|_| r.checked);
        let given = r.check.filter(|_| r.checked && !r.recognised);
        if read.is_none() && given.as_ref().is_some_and(|c| !c.valid()) {
            return Err("invalid_check");
        }
        let recognised = read.is_some();
        let check = read.or(given).map(|c| match c {
            Check::BannedText { text } => Check::BannedText {
                text: text.trim().to_owned(),
            },
            other => other,
        });
        // An id is kept as sent, unless another rule of this list already has it.
        let id =
            r.id.filter(|id| out.iter().all(|o| o.id != *id))
                .unwrap_or_else(Uuid::now_v7);
        out.push(Rule {
            id,
            text,
            checked: r.checked,
            check,
            recognised,
        });
    }
    Ok(out)
}

/// What a `PUT` saves, after its checks.
struct Save {
    instructions: String,
    rules: Vec<Rule>,
    /// The save finishes the level's setup (it has content, or `none` was confirmed).
    marks: bool,
}

/// The checks both levels share. `mode_only` (a set): a save with nothing but the set's switch
/// is fine and leaves the setup as it was.
fn checked(input: ReplySetupInput, mode_only: bool) -> Result<Save, &'static str> {
    let instructions = input.instructions.unwrap_or_default().trim().to_owned();
    if instructions.chars().count() > MAX_INSTRUCTIONS_CHARS {
        return Err("invalid_instructions");
    }
    let rules = rules_from(input.rules)?;
    let content = !instructions.is_empty() || !rules.is_empty() || !input.rules_off.is_empty();
    if !content && !input.none && !mode_only {
        return Err("confirm_none");
    }
    Ok(Save {
        instructions,
        rules,
        marks: content || input.none,
    })
}

/// Keeps the level's languages, after `write` made its row.
async fn write_languages(
    db: &impl ConnectionTrait,
    (team, set): (Uuid, Option<Uuid>),
    (primary, extra): (Option<String>, Vec<String>),
) -> Result<(), DbErr> {
    let sql = "UPDATE ai_reply_layers SET language = $3, extra_languages = $4 \
               WHERE team_id = $1 AND social_set_id IS NOT DISTINCT FROM $2";
    let values = vec![
        team.into(),
        set.into(),
        primary.into(),
        serde_json::json!(extra).into(),
    ];
    db.execute_raw(stmt(sql, values)).await.map(|_| ())
}

async fn write(
    db: &impl ConnectionTrait,
    (team, set, by): (Uuid, Option<Uuid>, Uuid),
    mode: Option<String>,
    save: Save,
    rules_off: Vec<Uuid>,
) -> Result<(), DbErr> {
    let target = match set {
        None => "(team_id) WHERE social_set_id IS NULL",
        Some(_) => "(social_set_id) WHERE social_set_id IS NOT NULL",
    };
    let sql = format!(
        "INSERT INTO ai_reply_layers (id, team_id, social_set_id, mode, instructions, rules, \
           rules_off, setup_at, setup_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, CASE WHEN $8 THEN now() END, \
           CASE WHEN $8 THEN $9::uuid END) \
         ON CONFLICT {target} DO UPDATE SET mode = EXCLUDED.mode, \
           instructions = EXCLUDED.instructions, rules = EXCLUDED.rules, \
           rules_off = EXCLUDED.rules_off, \
           setup_at = COALESCE(ai_reply_layers.setup_at, EXCLUDED.setup_at), \
           setup_by = CASE WHEN ai_reply_layers.setup_at IS NULL THEN EXCLUDED.setup_by \
             ELSE ai_reply_layers.setup_by END, \
           updated_at = now()"
    );
    let values = vec![
        Uuid::now_v7().into(),
        team.into(),
        set.into(),
        mode.into(),
        save.instructions.into(),
        serde_json::json!(save.rules).into(),
        serde_json::json!(rules_off).into(),
        save.marks.into(),
        by.into(),
    ];
    db.execute_raw(stmt(&sql, values)).await.map(|_| ())
}

/// Saves the team's instructions and rules for AI replies, the whole level at once, and with
/// it the team's setup: suggestions run from then on. Owners and admins. A rule whose words
/// name a check ("No em dashes", "Max 2 sentences", "No emoji", "No hashtags", "Max 200
/// characters", "Never say X", "Don't use the word X") is answered with it and `recognised`.
/// Saved instructions replace the team's voice in the prompt, also when they are empty. `422`
/// `invalid_instructions` (over 2000 characters), `too_many_rules` (over 30), `invalid_rule`
/// (empty or over 200 characters), `invalid_check`, `confirm_none` (nothing to save and no
/// `none: true`), `invalid_mode` and `invalid_rules_off` (both are a set's).
#[utoipa::path(put, path = "/team/ai/reply-setup", tag = "billing",
    request_body = ReplySetupInput,
    responses((status = 200, body = ReplySetup), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error)))]
async fn update_team(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(mut input): Body<ReplySetupInput>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let unprocessable = |code: &str| reply(StatusCode::UNPROCESSABLE_ENTITY, code);
    if input.mode.is_some() {
        return unprocessable("invalid_mode");
    }
    if !input.rules_off.is_empty() {
        return unprocessable("invalid_rules_off");
    }
    let languages = match input.languages.take().map(languages_from).transpose() {
        Ok(l) => l,
        Err(code) => return unprocessable(code),
    };
    let save = match checked(input, false) {
        Ok(s) => s,
        Err(code) => return unprocessable(code),
    };
    let who = (t.team.id, None, t.current.0.id);
    let saved = async {
        write(&app.db, who, None, save, Vec::new()).await?;
        match languages {
            Some(l) => write_languages(&app.db, (t.team.id, None), l).await,
            None => Ok(()),
        }
    };
    if let Err(e) = saved.await {
        return internal(e, "reply setup save");
    }
    match team_answer(&app, t.team.id).await {
        Ok(s) => Json(s).into_response(),
        Err(e) => internal(e, "reply setup read"),
    }
}

/// Saves one set's instructions and rules for AI replies, the whole level at once. Owners and
/// admins. The set keeps the team's and adds its own: its instructions come after the team's
/// and win where they disagree, its rules join the team's, and `rules_off` switches single
/// team rules off for this set. `mode` switches Comment replies for this set alone (`suggest`
/// or `off`; null follows the team); a set switched on needs its own setup before suggestions
/// run for it, and a save with only `mode` leaves the setup as it was. `404` for a set that is
/// not a live set of the team; `422` as for the team, and `invalid_mode`.
#[utoipa::path(put, path = "/social-sets/{id}/reply-setup", tag = "social-sets",
    request_body = ReplySetupInput, params(("id" = Uuid, Path)),
    responses((status = 200, body = ReplySetup), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
async fn update_set(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
    Body(mut input): Body<ReplySetupInput>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let unprocessable = |code: &str| reply(StatusCode::UNPROCESSABLE_ENTITY, code);
    match live(&app.db, t.team.id, id).await {
        Ok(true) => {}
        Ok(false) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "social set lookup"),
    }
    let mode = input.mode.take();
    if mode.as_deref().is_some_and(|m| !SET_MODES.contains(&m)) {
        return unprocessable("invalid_mode");
    }
    if input.rules_off.len() > MAX_RULES {
        return unprocessable("invalid_rules_off");
    }
    // Only rules the team has can be switched off.
    let theirs = match team_level(&app.db, t.team.id).await {
        Ok(t) => t.map(|t| t.rules).unwrap_or_default(),
        Err(e) => return internal(e, "reply setup read"),
    };
    input
        .rules_off
        .retain(|id| theirs.iter().any(|r| r.id == *id));
    input.rules_off.sort();
    input.rules_off.dedup();
    let rules_off = input.rules_off.clone();
    // A set with no primary language follows the team's, so its other languages go too.
    let languages = match input.languages.take().map(languages_from).transpose() {
        Ok(l) => l.map(|(p, e)| {
            if p.is_some() {
                (p, e)
            } else {
                (None, Vec::new())
            }
        }),
        Err(code) => return unprocessable(code),
    };
    let save = match checked(input, mode.is_some() || languages.is_some()) {
        Ok(s) => s,
        Err(code) => return unprocessable(code),
    };
    let who = (t.team.id, Some(id), t.current.0.id);
    let saved = async {
        write(&app.db, who, mode, save, rules_off).await?;
        if let Some(l) = languages {
            write_languages(&app.db, (t.team.id, Some(id)), l).await?;
        }
        set_level(&app.db, t.team.id, id).await
    };
    match saved.await {
        Ok(stored) => Json(shown(Level::Set, Some(id), stored, None)).into_response(),
        Err(e) => internal(e, "reply setup save"),
    }
}

/// Removes a set's own level: the set follows the team again, switch, instructions and rules.
/// Owners and admins. `204` also when the set had none; `404` for a set that is not a live set
/// of the team.
#[utoipa::path(delete, path = "/social-sets/{id}/reply-setup", tag = "social-sets",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
async fn destroy_set(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let done = async {
        if !live(&app.db, t.team.id, id).await? {
            return Ok(false);
        }
        app.db
            .execute_raw(stmt(
                "DELETE FROM ai_reply_layers WHERE team_id = $1 AND social_set_id = $2",
                vec![t.team.id.into(), id.into()],
            ))
            .await?;
        Ok::<_, DbErr>(true)
    };
    match done.await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "reply setup delete"),
    }
}

#[derive(Deserialize, IntoParams, JsonSchema)]
pub struct PreviewQuery {
    /// A live set of the team: the preview is the team's part with this set's on top. Absent:
    /// the team's alone.
    pub set: Option<Uuid>,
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

fn preview_of(level: Level, set: Option<Uuid>, part: &Part) -> Preview {
    let line = |kind: &str, from: &str, text: &str| PreviewLine {
        kind: kind.into(),
        from: from.into(),
        text: text.into(),
        rule_id: None,
        check: None,
        line_id: None,
    };
    let mut lines = vec![if part.tone.trim().is_empty() {
        line("tone", "default", ai::DEFAULT_TONE)
    } else {
        line("tone", "team", &part.tone)
    }];
    if !part.voice.trim().is_empty() {
        lines.push(line("voice", "team", part.voice.trim()));
    }
    for l in &part.layer.lines {
        let kind = match l.kind {
            Kind::Instructions => "instructions",
            Kind::Rule => "rule",
            Kind::Learned => "learned",
        };
        lines.push(PreviewLine {
            rule_id: l.rule,
            line_id: l.learned,
            check: l.check.clone(),
            ..line(kind, l.from.name(), &l.text)
        });
    }
    Preview {
        level,
        set_id: set,
        prompt: part.prompt(),
        guidance: ai::layer_guidance(&part.layer),
        languages: part
            .layer
            .languages
            .all()
            .into_iter()
            .map(str::to_owned)
            .collect(),
        lines,
        rules_off: part.layer.off.clone(),
        learned_off: part
            .layer
            .learned_off
            .iter()
            .map(|l| LearnedOff {
                line_id: l.id,
                from: l.from.name().into(),
                text: l.text.clone(),
                rule: l.rule.clone(),
            })
            .collect(),
    }
}

/// The team's part of the suggestion prompt exactly as it is sent, for the team alone or with
/// one set on top (`?set=`), and which line comes from where: the tone, the instructions, the
/// rules and, last and weakest, the learned lines (`kind: "learned"`). Built by the function the
/// suggestion call uses; no model is asked and nothing is charged. Every member. The rest of a
/// prompt (the fixed instructions, the account, the post, the thread, the comment and the
/// team's kept replies as examples) depends on the comment and is not part of this. `404` for a
/// set that is not a live set of the team, `422 invalid_query`.
#[utoipa::path(get, path = "/team/ai/reply-setup/preview", tag = "billing",
    params(PreviewQuery),
    responses((status = 200, body = Preview), (status = 401, body = Error),
        (status = 404, body = Error), (status = 422, body = Error)))]
async fn preview(
    State(app): State<AppState>,
    t: InTeam,
    q: Result<Query<PreviewQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let built = async {
        let mut set = match q.set {
            Some(id) if !live(&app.db, t.team.id, id).await? => return Ok(None),
            Some(id) => set_level(&app.db, t.team.id, id).await?,
            None => None,
        };
        let settings = row_of(&app.db, t.team.id).await?;
        let mut team = team_level(&app.db, t.team.id).await?;
        if settings.learn {
            with_learned(&app.db, &mut team, &mut set).await?;
        }
        let level = if q.set.is_some() {
            Level::Set
        } else {
            Level::Team
        };
        let part = part(&settings, team.as_ref(), set.as_ref());
        Ok::<_, DbErr>(Some(preview_of(level, q.set, &part)))
    };
    match built.await {
        Ok(Some(p)) => Json(p).into_response(),
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "reply setup preview"),
    }
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(show_team, update_team))
        .routes(routes!(preview))
        .routes(routes!(show_set, update_set, destroy_set))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{v1, Route};
    vec![
        Route::get(
            "/v1/team/ai/reply-setup",
            v1(super::MAX_GROUP_BODY_BYTES),
            show_team,
        ),
        Route::get(
            "/v1/social-sets/{id}/reply-setup",
            v1(super::MAX_GROUP_BODY_BYTES),
            show_set,
        ),
        Route::get(
            "/v1/team/ai/reply-setup/preview",
            v1(super::MAX_GROUP_BODY_BYTES),
            preview,
        ),
        Route::put(
            "/v1/team/ai/reply-setup",
            v1(super::MAX_GROUP_BODY_BYTES),
            update_team,
        ),
        Route::put(
            "/v1/social-sets/{id}/reply-setup",
            v1(super::MAX_GROUP_BODY_BYTES),
            update_set,
        ),
        Route::delete(
            "/v1/social-sets/{id}/reply-setup",
            v1(super::MAX_GROUP_BODY_BYTES),
            destroy_set,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(text: &str) -> RuleInput {
        RuleInput {
            id: None,
            text: text.into(),
            checked: true,
            check: None,
            recognised: false,
        }
    }

    #[test]
    fn a_saved_rule_gets_its_check_from_its_words() {
        let hand = Check::MaxWords { max: 20 };
        let id = Uuid::now_v7();
        let rules = rules_from(vec![
            input("  No em   dashes "),
            input("no EM dashes"),
            RuleInput {
                id: Some(id),
                check: Some(hand.clone()),
                ..input("Keep it tight")
            },
            // Sent back as answered after its words changed: the old check does not stick.
            RuleInput {
                id: Some(id),
                check: Some(Check::NoEmoji),
                recognised: true,
                ..input("No emoji unless they use one")
            },
            // A recognised wording wins over a check sent along.
            RuleInput {
                check: Some(Check::MaxSentences { max: 2 }),
                ..input("Max 3 sentences")
            },
            RuleInput {
                checked: false,
                ..input("Never say sorry")
            },
        ])
        .unwrap();
        let got: Vec<(&str, Option<&Check>, bool)> = rules
            .iter()
            .map(|r| (r.text.as_str(), r.check.as_ref(), r.recognised))
            .collect();
        let dash = Check::BannedText {
            text: "\u{2014}".into(),
        };
        assert_eq!(
            got,
            vec![
                ("No em dashes", Some(&dash), true),
                ("Keep it tight", Some(&hand), false),
                ("No emoji unless they use one", None, false),
                (
                    "Max 3 sentences",
                    Some(&Check::MaxSentences { max: 3 }),
                    true
                ),
                ("Never say sorry", None, false),
            ]
        );
        assert_eq!(rules[1].id, id);
        assert_ne!(rules[2].id, id, "an id is one rule's");
        assert_eq!(rules_from(vec![input(" ")]).err(), Some("invalid_rule"));
        let long = "r".repeat(MAX_RULE_CHARS + 1);
        assert_eq!(rules_from(vec![input(&long)]).err(), Some("invalid_rule"));
        let bad = RuleInput {
            check: Some(Check::MaxWords { max: 0 }),
            ..input("Keep it tight")
        };
        assert_eq!(rules_from(vec![bad]).err(), Some("invalid_check"));
        let many = (0..=MAX_RULES)
            .map(|n| input(&format!("Rule {n}")))
            .collect();
        assert_eq!(rules_from(many).err(), Some("too_many_rules"));
    }
    #[test]
    fn languages_are_kept_as_known_codes_each_once() {
        let kept = |primary: Option<&str>, extra: &[&str]| {
            languages_from(LanguagesInput {
                primary: primary.map(str::to_owned),
                extra: extra.iter().map(|c| (*c).to_owned()).collect(),
            })
        };
        assert_eq!(kept(None, &[]), Ok((None, vec![])));
        // The primary language is not repeated among the others, and nothing is kept twice.
        assert_eq!(
            kept(Some("bn"), &["en", "bn", "en"]),
            Ok((Some("bn".into()), vec!["en".into()]))
        );
        // Without a primary language English is the primary one, so it is not an extra.
        assert_eq!(kept(None, &["en", "hi"]), Ok((None, vec!["hi".into()])));
        assert_eq!(kept(Some("xx"), &[]), Err("invalid_language"));
        assert_eq!(kept(Some("en"), &["xx"]), Err("invalid_language"));
        assert_eq!(
            kept(Some("en"), &["bn", "hi", "ar", "fr", "de", "es"]),
            Err("too_many_languages")
        );
    }
}
