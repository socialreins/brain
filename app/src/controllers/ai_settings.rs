//! A team's AI settings (decision 0024 in ArchBoss): the source of every AI call (`off` until
//! the team turns it on, `ours` for our key, `own` for the team's key, see `ai_key`), the team's
//! tone, and the features. The first feature is Comment replies: `suggest` gives a member 3 to 5
//! reply suggestions for one comment, mention or DM (`POST /v1/inbox-items/{id}/suggestions`),
//! nothing sent;
//! `auto` also replies to comments by itself, as one automation these settings own (an
//! `ai_reply_publicly` on every account, 10 minute cool-down, run after the team's other
//! automations and, unless `skip_handled` is off, never on a comment one of them handled).
//! Every AI call of a team is paid and gated in one place, `automations::ai_pay`.
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{Duration, Utc};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Statement, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{
    ai_key::{self, AiKey},
    auth::{internal, Body, FromWeb},
    numbered::{ItemId, ID_PARAM},
    reply_learning::{self, LearningSummary},
    reply_setup::{self, Gate, SetupNeeded},
    teams::InTeam,
    waitlist::{error, Error},
};
use crate::{
    ai,
    automations::{self as rules, Action, AiAccess, Conditions},
    inbox::{self, Via},
    models::{automations, inbox_items, inbox_replies, posts, social_accounts},
    state::AppState,
};

pub const SOURCES: [&str; 3] = ["off", "ours", "own"];
pub const MODES: [&str; 3] = ["off", "suggest", "auto"];
/// Longest tone a team may write: it goes into the automatic reply's prompt, under
/// `ai::MAX_PROMPT_CHARS` with room for the words around it.
pub const MAX_TONE_CHARS: usize = 1500;
/// The name of the automation `auto` runs as.
const AUTO_NAME: &str = "AI comment replies";
const AUTO_COOLDOWN_MINUTES: i32 = 10;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn stmt(sql: &str, values: Vec<sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// A team's row, or the defaults of a team that never saved one.
pub(super) struct Row {
    pub(super) source: String,
    pub(super) tone: Option<String>,
    pub(super) mode: String,
    skip_handled: bool,
    auto: Option<Uuid>,
    pub(super) learn: bool,
    pub(super) voice: Option<String>,
    /// Replies may use an emoji where it fits (`features.comment_replies.emojis`).
    pub(super) emojis: bool,
    /// The learning run's schedule, `weekly` or `daily`; `None` is off (`reply_learning`).
    pub(super) learn_schedule: Option<String>,
    pub(super) learn_next_at: Option<chrono::DateTime<chrono::FixedOffset>>,
}

pub(super) async fn row_of(db: &impl ConnectionTrait, team: Uuid) -> Result<Row, DbErr> {
    let found = db
        .query_one_raw(stmt(
            "SELECT source, tone, comment_replies, skip_handled, auto_automation_id, learn, \
             voice, emojis, learn_schedule, learn_next_at FROM team_ai WHERE team_id = $1",
            vec![team.into()],
        ))
        .await?;
    Ok(match found {
        Some(r) => Row {
            source: r.try_get("", "source")?,
            tone: r.try_get("", "tone")?,
            mode: r.try_get("", "comment_replies")?,
            skip_handled: r.try_get("", "skip_handled")?,
            auto: r.try_get("", "auto_automation_id")?,
            learn: r.try_get("", "learn")?,
            voice: r.try_get("", "voice")?,
            emojis: r.try_get("", "emojis")?,
            learn_schedule: r.try_get("", "learn_schedule")?,
            learn_next_at: r.try_get("", "learn_next_at")?,
        },
        None => Row {
            source: "off".into(),
            tone: None,
            mode: "off".into(),
            skip_handled: true,
            auto: None,
            learn: true,
            voice: None,
            emojis: true,
            learn_schedule: None,
            learn_next_at: None,
        },
    })
}

/// The team's AI source: `off` (no AI call is made), `ours` or `own`.
pub async fn source_of(db: &impl ConnectionTrait, team: Uuid) -> Result<String, DbErr> {
    Ok(row_of(db, team).await?.source)
}

/// The automation automatic comment replies run as, while they are on, and whether it leaves
/// alone comments another automation handled.
pub async fn auto_of(db: &impl ConnectionTrait, team: Uuid) -> Result<(Option<Uuid>, bool), DbErr> {
    let r = row_of(db, team).await?;
    let on = r.mode == "auto" && r.source != "off";
    Ok((r.auto.filter(|_| on), r.skip_handled))
}

/// The automation the team's AI settings own, on or off: it is changed only there.
pub async fn managed_id(db: &impl ConnectionTrait, team: Uuid) -> Result<Option<Uuid>, DbErr> {
    Ok(row_of(db, team).await?.auto)
}

/// What the automatic reply is written from: the team's tone inside fixed instructions.
fn auto_prompt(tone: Option<&str>, emojis: bool) -> String {
    let tone = tone.unwrap_or("Friendly, warm and brief.");
    let emoji = if emojis {
        "Use an emoji or two where it fits, such as a smile or a heart after thanks, and none for a serious or upset comment."
    } else {
        "Use no emoji."
    };
    format!(
        "Reply to this public comment on behalf of the business. Thank the person, answer \
         what they ask when you can, keep it short, and never promise anything. {emoji} Tone: {tone}"
    )
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CommentReplies {
    /// `off`, `suggest` (suggestions in Comments, nothing sent) or `auto` (suggestions, and
    /// replies sent by themselves).
    pub mode: String,
    /// `auto`: leave alone a comment another automation already acted on or holds a draft for.
    #[serde(default = "yes")]
    pub skip_handled: bool,
    /// Replies may use an emoji or two where it fits, so they read lively; absent: on. Off
    /// goes back to no emoji unless the person used one.
    #[serde(default = "yes")]
    pub emojis: bool,
}

fn yes() -> bool {
    true
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Features {
    pub comment_replies: CommentReplies,
}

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

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiSettingsInput {
    pub source: String,
    /// Up to 1500 characters, no `{name}` or `{page}`; empty or null for the default.
    pub tone: Option<String>,
    pub features: Features,
    /// Learn from the team's sent replies; absent: on.
    #[serde(default = "yes")]
    pub learn: bool,
    /// Up to 1000 characters; empty or null for none.
    #[serde(default)]
    pub voice: Option<String>,
}

async fn answer(app: &AppState, t: &InTeam) -> Result<AiSettings, DbErr> {
    let r = row_of(&app.db, t.team.id).await?;
    let usage = if r.source == "ours" && !app.billing_enabled {
        let now = Utc::now();
        let bucket = rules::ai_cap_bucket(t.team.id);
        let used = crate::rate_limit::count_since(&app.db, &bucket, (now - Duration::days(1), now))
            .await?;
        Some(Usage {
            used,
            cap: app.ai.daily_cap,
        })
    } else {
        None
    };
    let key = if t.role.manages() {
        ai_key::shown(&app.db, t.team.id).await?
    } else {
        None
    };
    let on = r.mode == "auto" && r.source != "off";
    let auto_automation = match r.auto.filter(|_| on) {
        Some(id) => {
            automations::Entity::find_by_id(id)
                .select_only()
                .column(automations::Column::Number)
                .into_tuple::<i64>()
                .one(&app.db)
                .await?
        }
        None => None,
    };
    let examples = db_count(
        &app.db,
        "SELECT count(*) AS n FROM ai_reply_examples WHERE team_id = $1 AND reply IS NOT NULL",
        t.team.id,
    )
    .await?;
    let reply_setup = reply_setup::team_done(&app.db, t.team.id).await?;
    let learning = reply_learning::summary(app, t.team.id, &r).await?;
    Ok(AiSettings {
        reply_setup,
        learning,
        learn: r.learn,
        voice: r.voice,
        examples,
        source: r.source,
        tone: r.tone,
        features: Features {
            comment_replies: CommentReplies {
                mode: r.mode,
                skip_handled: r.skip_handled,
                emojis: r.emojis,
            },
        },
        ours_available: app.ai.own_key.is_some(),
        metered: app.billing_enabled,
        usage,
        key,
        auto_automation,
    })
}

/// The team's AI settings. Every member reads them (the Comments page asks whether to offer
/// suggestions); only owners and admins see the key.
#[utoipa::path(get, path = "/team/ai", tag = "billing",
    responses((status = 200, body = AiSettings), (status = 401, body = Error)))]
async fn show(State(app): State<AppState>, t: InTeam) -> Response {
    match answer(&app, &t).await {
        Ok(s) => Json(s).into_response(),
        Err(e) => internal(e, "ai settings read"),
    }
}

/// Replaces the team's AI settings. Owners and admins. `422` `invalid_source`, `invalid_mode`,
/// `invalid_tone`, `no_ai_key` (`own` with no key saved), `ours_unavailable` (no key of ours on
/// this server) and `ai_off` (a feature on while the source is `off`). `auto` switches on the
/// automation it runs as (made the first time), anything else switches it off; with billing on
/// it needs a plan with automations (`402 plan_limit`).
#[utoipa::path(put, path = "/team/ai", tag = "billing", request_body = AiSettingsInput,
    responses((status = 200, body = AiSettings), (status = 401, body = Error),
        (status = 402, body = Error), (status = 403, body = Error), (status = 422, body = Error)))]
async fn update(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(input): Body<AiSettingsInput>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let unprocessable = |code: &str| reply(StatusCode::UNPROCESSABLE_ENTITY, code);
    let source = input.source.as_str();
    let c = &input.features.comment_replies;
    if !SOURCES.contains(&source) {
        return unprocessable("invalid_source");
    }
    if !MODES.contains(&c.mode.as_str()) {
        return unprocessable("invalid_mode");
    }
    let tone = input
        .tone
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    if tone.is_some_and(|t| {
        t.chars().count() > MAX_TONE_CHARS || t.contains("{name}") || t.contains("{page}")
    }) {
        return unprocessable("invalid_tone");
    }
    let voice = input
        .voice
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());
    if voice.is_some_and(|v| v.chars().count() > ai::MAX_VOICE_CHARS) {
        return unprocessable("invalid_voice");
    }
    if source == "off" && c.mode != "off" {
        return unprocessable("ai_off");
    }
    if source == "ours" && app.ai.own_key.is_none() {
        return unprocessable("ours_unavailable");
    }
    if source == "own" {
        match ai_key::shown(&app.db, t.team.id).await {
            Ok(Some(_)) => {}
            Ok(None) => return unprocessable("no_ai_key"),
            Err(e) => return internal(e, "ai key read"),
        }
    }
    let auto = c.mode == "auto";
    if auto {
        if let Some(res) = super::billing::needs_automation(&app, t.team.id).await {
            return res;
        }
    }
    let saved = async {
        let txn = app.db.begin().await?;
        let old = txn
            .query_one_raw(stmt(
                "INSERT INTO team_ai (team_id) VALUES ($1) ON CONFLICT (team_id) \
                 DO UPDATE SET updated_at = now() RETURNING auto_automation_id",
                vec![t.team.id.into()],
            ))
            .await?
            .map(|r| r.try_get::<Option<Uuid>>("", "auto_automation_id"))
            .transpose()?
            .flatten();
        let found = match old {
            Some(id) => {
                automations::Entity::find_by_id(id)
                    .filter(automations::Column::TeamId.eq(t.team.id))
                    .lock_exclusive()
                    .one(&txn)
                    .await?
            }
            None => None,
        };
        let actions = serde_json::json!([Action::AiReplyPublicly {
            prompt: auto_prompt(tone, c.emojis)
        }]);
        let managed = match (auto, found) {
            (true, Some(a)) => {
                // A run waiting on the old prompt (an AI outage) must not send the old text.
                if a.actions != actions || !a.active {
                    rules::cancel_waiting(&txn, a.id).await?;
                }
                txn.execute_raw(stmt(
                    "UPDATE automations SET actions = $2, updated_at = now(), active = true, \
                     activated_at = CASE WHEN active THEN activated_at ELSE now() END \
                     WHERE id = $1",
                    vec![a.id.into(), actions.into()],
                ))
                .await?;
                Some(a.id)
            }
            (true, None) => {
                let row = automations::ActiveModel {
                    id: Set(Uuid::now_v7()),
                    team_id: Set(t.team.id),
                    name: Set(AUTO_NAME.into()),
                    active: Set(true),
                    trigger: Set("comment_received".into()),
                    conditions: Set(serde_json::json!(Conditions::default())),
                    actions: Set(actions),
                    cooldown_minutes: Set(Some(AUTO_COOLDOWN_MINUTES)),
                    created_by: Set(Some(t.current.0.id)),
                    ..Default::default()
                };
                let a = automations::Entity::insert(row)
                    .exec_with_returning(&txn)
                    .await?;
                Some(a.id)
            }
            (false, Some(a)) => {
                if a.active {
                    txn.execute_raw(stmt(
                        "UPDATE automations SET active = false, updated_at = now() WHERE id = $1",
                        vec![a.id.into()],
                    ))
                    .await?;
                    rules::cancel_waiting(&txn, a.id).await?;
                }
                Some(a.id)
            }
            (false, None) => None,
        };
        txn.execute_raw(stmt(
            "UPDATE team_ai SET source = $2, tone = $3, comment_replies = $4, \
             skip_handled = $5, auto_automation_id = $6, learn = $7, voice = $8, \
             emojis = $9, updated_at = now() WHERE team_id = $1",
            vec![
                t.team.id.into(),
                source.into(),
                tone.map(str::to_owned).into(),
                c.mode.clone().into(),
                c.skip_handled.into(),
                managed.into(),
                input.learn.into(),
                voice.map(str::to_owned).into(),
                c.emojis.into(),
            ],
        ))
        .await?;
        txn.commit().await
    };
    if let Err(e) = saved.await {
        return internal(e, "ai settings save");
    }
    match answer(&app, &t).await {
        Ok(s) => Json(s).into_response(),
        Err(e) => internal(e, "ai settings read"),
    }
}

#[derive(Deserialize, ToSchema, Default)]
#[serde(deny_unknown_fields)]
pub struct SuggestInput {
    /// The suggestions already shown (a regenerate asks for different ones), at most 10.
    #[serde(default)]
    pub previous: Vec<String>,
    /// What a member wants changed this time ("shorter, mention the free plan"), at most 300
    /// characters; empty for none.
    #[serde(default)]
    pub feedback: String,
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

/// The post a comment is under and the earlier messages of its thread, ours included; for a DM,
/// the earlier messages of its conversation instead (a DM has no post).
async fn context_of(
    db: &impl ConnectionTrait,
    item: &inbox_items::Model,
) -> Result<ai::Context, DbErr> {
    let mut ctx = ai::Context::default();
    let dm = item.kind == "dm";
    if let Some(post) = item.post_id {
        let found = posts::Entity::find_by_id(post)
            .filter(posts::Column::TeamId.eq(item.team_id))
            .one(db)
            .await?;
        if let Some(p) = found {
            let count = p.media.as_array().map_or(0, Vec::len);
            let alts: Vec<String> = p
                .media_alt
                .as_ref()
                .and_then(|a| a.as_array().cloned())
                .unwrap_or_default()
                .iter()
                .filter_map(|a| a.as_str().map(str::trim).map(str::to_owned))
                .filter(|a| !a.is_empty())
                .collect();
            ctx.media = (count > 0).then(|| match alts.is_empty() {
                true => format!("{count} attached"),
                false => format!("{count} attached: {}", alts.join("; ")),
            });
            ctx.caption = Some(p.body);
        }
    }
    let earlier = if dm {
        let Some(contact) = item.contact_id else {
            return Ok(ctx);
        };
        inbox_items::Entity::find()
            .filter(inbox_items::Column::SocialAccountId.eq(item.social_account_id))
            .filter(inbox_items::Column::Kind.eq("dm"))
            .filter(inbox_items::Column::ContactId.eq(contact))
            .filter(inbox_items::Column::Id.ne(item.id))
            .filter(inbox_items::Column::ReceivedAt.lte(item.received_at))
            .order_by_desc(inbox_items::Column::ReceivedAt)
            .limit(ai::MAX_THREAD as u64)
            .all(db)
            .await?
    } else {
        let Some(root) = item.root_remote_id.as_deref() else {
            return Ok(ctx);
        };
        inbox_items::Entity::find()
            .filter(inbox_items::Column::SocialAccountId.eq(item.social_account_id))
            .filter(inbox_items::Column::RootRemoteId.eq(root))
            .filter(inbox_items::Column::Id.ne(item.id))
            .filter(inbox_items::Column::ReceivedAt.lte(item.received_at))
            .order_by_desc(inbox_items::Column::ReceivedAt)
            .limit(ai::MAX_THREAD as u64)
            .all(db)
            .await?
    };
    let mut earlier = earlier;
    earlier.reverse();
    let mut ids: Vec<Uuid> = earlier.iter().map(|i| i.id).collect();
    ids.push(item.id);
    let ours = inbox_replies::Entity::find()
        .filter(inbox_replies::Column::InboxItemId.is_in(ids))
        .filter(inbox_replies::Column::Kind.eq(if dm { "dm" } else { "public" }))
        .order_by_asc(inbox_replies::Column::CreatedAt)
        .all(db)
        .await?;
    let mut thread: Vec<(chrono::DateTime<chrono::FixedOffset>, bool, String)> = earlier
        .into_iter()
        .map(|i| (i.received_at, false, i.text))
        .chain(ours.into_iter().map(|r| (r.created_at, true, r.text)))
        .collect();
    thread.sort_by_key(|m| m.0);
    ctx.thread = thread.into_iter().map(|(_, o, t)| (o, t)).collect();
    Ok(ctx)
}

/// Why a DM reply to `item` would be refused right now, as `inbox::send` finds it, or `None`
/// when a message could go. The same codes a person's DM reply gives.
async fn dm_refusal(
    app: &AppState,
    account: &social_accounts::Model,
    item: &inbox_items::Model,
) -> Result<Option<&'static str>, DbErr> {
    let code = match account.provider.as_str() {
        "threads" => Some("threads_no_dm"),
        "youtube" => Some("youtube_no_dm"),
        "linkedin" => Some("linkedin_no_dm"),
        "bluesky" if !account.dm_access => Some("no_dm_access"),
        "x" if !crate::connectors::x::inbox::Granted::of(account.meta["scope"].as_str()).dms => {
            Some("x_reconnect_required")
        }
        "facebook" | "instagram" => crate::meta_inbox::dm_refusal(app, account, item).await?,
        "bluesky" | "x" => None,
        _ => Some("unsupported_platform"),
    };
    Ok(code)
}

/// 3 to 5 reply suggestions for a comment, mention or DM, written by AI from the comment (its
/// post's caption and media, the earlier messages of its thread) or the DM (its conversation)
/// and the team's tone, a member's `feedback` and, when the team learns, its voice and up to 8
/// of its own sent replies as examples. The prompt also gets the account's name, handle and
/// kind (`ai::account_kind`), so the replies are written as that account: a person talking
/// about someone else's product is not answered for like a brand's support desk. Nothing is
/// sent: a person picks one, edits it and sends
/// it; the reply that goes out is kept to learn from (`learn_sent`). Every member, when the
/// team's Comment replies are on. Paid as one AI call (`automations::ai_pay`); when fewer than 3
/// suggestions are usable (a finished sentence, no hashtag, no emoji the person did not use, no
/// address nobody gave, within the network's limit) the model is asked once more, and a request
/// that gave nothing usable is given back.
///
/// The team's own instructions and rules (`/team/ai/reply-setup`, and the set's the comment
/// belongs to) are part of the prompt. A suggestion that breaks a checked rule is not used:
/// the model is asked once more, told which rules were broken, and what still breaks one is
/// dropped. That second ask is the same one as above: a request makes at most two model calls
/// and is paid once, and one where every suggestion was dropped is given back like any other
/// with nothing usable (`502 ai_failed`).
///
/// Setup comes first: `409 setup_needed` (with `level` and `set_id`) until the level in effect,
/// the team or a set that switched replies on for itself, has saved its setup. `422`
/// `invalid_feedback`,
/// `not_a_comment` (a like, a follow or anything else that is not a reply), a DM's refusal as
/// its reply gives it (`threads_no_dm`, `no_dm_access`, `outside_window`, ...), `ai_off`,
/// `feature_off`, `no_ai_key`; `402 no_ai_credits`; `429` `ai_daily_cap` or `rate_limited`;
/// `502 ai_failed`.
#[utoipa::path(post, path = "/inbox-items/{id}/suggestions", tag = "inbox",
    request_body = SuggestInput, params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Suggestions), (status = 401, body = Error),
        (status = 402, body = Error), (status = 404, body = Error),
        (status = 409, body = SetupNeeded), (status = 422, body = Error),
        (status = 429, body = Error), (status = 502, body = Error)))]
async fn suggest(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ItemId(id): ItemId,
    Body(input): Body<SuggestInput>,
) -> Response {
    let unprocessable = |code: &str| reply(StatusCode::UNPROCESSABLE_ENTITY, code);
    if input.previous.len() > 10 || input.previous.iter().any(|p| p.chars().count() > 2000) {
        return unprocessable("invalid_previous");
    }
    if input.feedback.chars().count() > ai::MAX_FEEDBACK_CHARS {
        return unprocessable("invalid_feedback");
    }
    let found = async {
        let Some(item) = inbox_items::Entity::find_by_id(id)
            .filter(inbox_items::Column::TeamId.eq(t.team.id))
            .one(&app.db)
            .await?
        else {
            return Ok(None);
        };
        let account = social_accounts::Entity::find_by_id(item.social_account_id)
            .one(&app.db)
            .await?;
        Ok::<_, DbErr>(account.map(|a| (item, a)))
    };
    let (item, account) = match found.await {
        Ok(Some(f)) => f,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "inbox item read"),
    };
    let via = match item.kind.as_str() {
        "comment" | "mention" => Via::Public,
        "dm" => Via::Dm,
        _ => return unprocessable("not_a_comment"),
    };
    let settings = match row_of(&app.db, t.team.id).await {
        Ok(r) => r,
        Err(e) => return internal(e, "ai settings read"),
    };
    if settings.source == "off" {
        return unprocessable("ai_off");
    }
    // The team's switch or the set's own, then setup: nothing is asked or paid before it.
    let team_part = match reply_setup::for_item(&app.db, &settings, &item).await {
        Ok(Gate::Ready(part)) => part,
        Ok(Gate::FeatureOff) => return unprocessable("feature_off"),
        Ok(Gate::SetupNeeded { level, set }) => return reply_setup::setup_needed(level, set),
        Err(e) => return internal(e, "reply setup read"),
    };
    if !app.live_limiter.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    // A DM has to be one a reply could go to: the same reasons a person's reply gives.
    if via == Via::Dm {
        match dm_refusal(&app, &account, &item).await {
            Ok(None) => {}
            Ok(Some(code)) => return unprocessable(code),
            Err(e) => return internal(e, "suggestion dm check"),
        }
    }
    let ctx = match context_of(&app.db, &item).await {
        Ok(c) => c,
        Err(e) => return internal(e, "suggestion context"),
    };
    let reference = format!("ai:suggest:{}:{}", item.id, Uuid::now_v7());
    let AiAccess { target, paid } = match rules::ai_pay(&app, t.team.id, &reference).await {
        Ok(a) => a,
        Err((_, reason)) => {
            let status = match reason {
                "ai_daily_cap" => StatusCode::TOO_MANY_REQUESTS,
                "no_ai_credits" => StatusCode::PAYMENT_REQUIRED,
                "ai_off" | "no_ai_key" => StatusCode::UNPROCESSABLE_ENTITY,
                "ai_failed" => StatusCode::BAD_GATEWAY,
                _ => return internal(reason, "suggestion pay"),
            };
            return reply(status, reason);
        }
    };
    let reply_setup::Part { tone, voice, layer } = team_part;
    let examples = if settings.learn {
        match examples_of(&app.db, &item, via).await {
            Ok(e) => e,
            Err(e) => return internal(e, "suggestion examples"),
        }
    } else {
        Vec::new()
    };
    let name = rules::safe_name(item.author_name.as_deref());
    let limit = ai::budget(&account.provider, via);
    let feedback = input.feedback.trim();
    let account_name = account
        .display_name
        .as_deref()
        .or(account.handle.as_deref())
        .unwrap_or_default();
    // An address may come from the tone, the team's instructions and rules, the caption or
    // the member's feedback, as the person can see them.
    let allowed = format!(
        "{tone}\n{}\n{feedback}\n{}",
        layer.text(),
        ctx.caption.as_deref().unwrap_or_default()
    );
    let mut seen: Vec<String> = input.previous.iter().map(|p| p.to_lowercase()).collect();
    let mut out: Vec<String> = Vec::new();
    let mut model = None;
    // The first answer's replies that broke a checked rule of the team, with the rules.
    let mut broke: Vec<(String, Vec<String>)> = Vec::new();
    // One more call when the first gave fewer than `ai::ENOUGH` usable ones (an error, a cut
    // answer, replies that break a rule of ours) or when a reply broke a checked rule of the
    // team; it asks for new ones, names the team's rules that were broken, and the request is
    // paid once. What breaks a team rule again is dropped.
    for round in 0..2 {
        if round == 1 && out.len() >= ai::ENOUGH && broke.is_empty() {
            break;
        }
        let again = std::mem::take(&mut broke);
        let avoid: Vec<String> = input.previous.iter().chain(out.iter()).cloned().collect();
        let (system, user) = ai::suggest_prompt(&ai::Ask {
            tone: &tone,
            voice: &voice,
            feedback,
            platform: &account.provider,
            account: account_name,
            handle: account.handle.as_deref().unwrap_or_default(),
            kind: ai::account_kind(&account.provider, &account.meta),
            via,
            limit,
            incoming: &item.text,
            name: name.as_deref(),
            ctx: &ctx,
            avoid: &avoid,
            examples: &examples,
            layer: &layer,
            broke: &again,
            emojis: settings.emojis,
        });
        match app.ai.write(&target, &system, &user).await {
            Ok((answer, m)) => {
                model = Some(m);
                for s in ai::parse_suggestions(&answer) {
                    let low = s.to_lowercase();
                    let usable = ai::well_formed(&s, &item.text, settings.emojis)
                        && !ai::invents_link(&s, &allowed)
                        && !ai::repeats_prompt(&s, &tone)
                        && inbox::fits_for(&account, via, &s)
                        && !seen.contains(&low);
                    if !usable || out.len() >= ai::SUGGESTIONS {
                        continue;
                    }
                    let rules = layer.broken_by(&s);
                    if rules.is_empty() {
                        seen.push(low);
                        out.push(s);
                    } else if round == 0 && broke.len() < ai::SUGGESTIONS {
                        broke.push((s, rules));
                    }
                }
            }
            Err(status) => {
                tracing::warn!(?status, provider = %target.provider, item = %item.id, round, "suggestions not written");
            }
        }
        if !broke.is_empty() {
            tracing::info!(item = %item.id, count = broke.len(), "suggestions broke a team rule");
        }
    }
    if out.is_empty() {
        rules::ai_refund(&app, t.team.id, paid, &reference, "ai suggestions unusable").await;
        return reply(StatusCode::BAD_GATEWAY, "ai_failed");
    }
    let mut set_id = None;
    if settings.learn {
        match shown(&app.db, &item, via, &out, feedback).await {
            Ok(id) => set_id = Some(id),
            Err(e) => {
                tracing::warn!(error = %e, item = %item.id, "suggestions not kept to learn from");
            }
        }
    }
    Json(Suggestions {
        suggestions: out,
        model,
        set_id,
    })
    .into_response()
}

fn via_name(via: Via) -> &'static str {
    match via {
        Via::Public => "public",
        Via::Dm => "dm",
    }
}

async fn db_count(db: &impl ConnectionTrait, sql: &str, team: Uuid) -> Result<i64, DbErr> {
    let row = db.query_one_raw(stmt(sql, vec![team.into()])).await?;
    row.map_or(Ok(0), |r| r.try_get("", "n"))
}

/// The team's own sent replies a prompt shows as examples, newest first, those of the same
/// account, then the same kind (public or DM), then the same network ahead. Only `item`'s team.
async fn examples_of(
    db: &impl ConnectionTrait,
    item: &inbox_items::Model,
    via: Via,
) -> Result<Vec<ai::Example>, DbErr> {
    let rows = db
        .query_all_raw(stmt(
            "SELECT comment, reply FROM ai_reply_examples \
             WHERE team_id = $1 AND reply IS NOT NULL AND inbox_item_id IS DISTINCT FROM $5 \
             ORDER BY (social_account_id = $2) DESC, (via = $3) DESC, (platform = $4) DESC, \
             sent_at DESC LIMIT $6",
            vec![
                item.team_id.into(),
                item.social_account_id.into(),
                via_name(via).into(),
                item.platform.clone().into(),
                item.id.into(),
                (ai::MAX_EXAMPLES as i64).into(),
            ],
        ))
        .await?;
    rows.iter()
        .map(|r| {
            Ok(ai::Example {
                comment: r.try_get("", "comment")?,
                reply: r.try_get("", "reply")?,
            })
        })
        .collect()
}

/// Keeps the suggestions shown for `item`, so the reply a person sends next can be learned
/// from (`learn_sent`). Rows of the team never answered in 7 days go. Every set shown is also
/// kept as its own `ai_reply_suggestion_sets` row with the Regenerate note (`feedback`) that
/// produced it (decision 0037), so a later run can tell the picked suggestion from the ones
/// passed over; the answer is that row's id. Both writes are one transaction.
async fn shown(
    db: &sea_orm::DatabaseConnection,
    item: &inbox_items::Model,
    via: Via,
    suggested: &[String],
    feedback: &str,
) -> Result<Uuid, DbErr> {
    let txn = db.begin().await?;
    txn.execute_raw(stmt(
        "DELETE FROM ai_reply_examples WHERE team_id = $1 AND reply IS NULL \
         AND created_at < now() - interval '7 days'",
        vec![item.team_id.into()],
    ))
    .await?;
    // The same 7 days for a set no person answered after it was shown (a tagged reply of a
    // person to its item, sent after the set was made).
    txn.execute_raw(stmt(
        "DELETE FROM ai_reply_suggestion_sets s WHERE s.team_id = $1 \
         AND s.created_at < now() - interval '7 days' AND NOT EXISTS \
         (SELECT 1 FROM inbox_replies r WHERE r.inbox_item_id = s.inbox_item_id \
          AND r.origin IN ('manual', 'ai', 'ai_edited') AND r.created_at >= s.created_at)",
        vec![item.team_id.into()],
    ))
    .await?;
    txn.execute_raw(stmt(
        "INSERT INTO ai_reply_examples \
           (id, team_id, social_account_id, inbox_item_id, platform, via, comment, suggested) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
         ON CONFLICT (inbox_item_id) DO UPDATE SET suggested = \
           CASE WHEN ai_reply_examples.reply IS NULL THEN EXCLUDED.suggested \
           ELSE ai_reply_examples.suggested END, \
           created_at = CASE WHEN ai_reply_examples.reply IS NULL THEN now() \
           ELSE ai_reply_examples.created_at END",
        vec![
            Uuid::now_v7().into(),
            item.team_id.into(),
            item.social_account_id.into(),
            item.id.into(),
            item.platform.clone().into(),
            via_name(via).into(),
            item.text.chars().take(2000).collect::<String>().into(),
            serde_json::json!(suggested).into(),
        ],
    ))
    .await?;
    let set = Uuid::now_v7();
    txn.execute_raw(stmt(
        "INSERT INTO ai_reply_suggestion_sets \
           (id, team_id, social_account_id, inbox_item_id, suggested, feedback) \
         VALUES ($1, $2, $3, $4, $5, $6)",
        vec![
            set.into(),
            item.team_id.into(),
            item.social_account_id.into(),
            item.id.into(),
            serde_json::json!(suggested).into(),
            Some(feedback.to_owned()).filter(|f| !f.is_empty()).into(),
        ],
    ))
    .await?;
    txn.commit().await?;
    Ok(set)
}

/// The most sets of one item `origin_of` reads, newest first.
const ORIGIN_SETS: i64 = 50;

/// Where the reply `text` a person is about to send to `item` came from (decision 0037 in
/// ArchBoss), decided by brain from the suggestion sets kept for the item. `claim` is the
/// client's hint, `(set_id, index)`: the suggestion the person started from, in the named set
/// or, without one, the item's newest. It only says where to look and is never believed:
///
/// - `text` equal to a kept suggestion of the item (the claimed one first, then any other,
///   newest set first) is `ai`, claimed or not;
/// - else a claim that names a kept suggestion is `ai_edited`, with how much of it changed
///   (`socialreins_core::edit::ratio`);
/// - else (no claim, or one that names nothing kept: another item's or team's set, a position
///   past the end) it is `manual`.
///
/// While the team's learning is off nothing is read and the reply stays untagged: no sets are
/// kept then, so `manual` would be a guess. A read that fails is logged and leaves the reply
/// untagged too, never the sender's problem.
pub async fn origin_of(
    db: &impl ConnectionTrait,
    item: &inbox_items::Model,
    text: &str,
    claim: Option<(Option<Uuid>, u32)>,
) -> inbox::Origin {
    match origin_read(db, item, text, claim).await {
        Ok(o) => o,
        Err(e) => {
            tracing::warn!(error = %e, item = %item.id, "reply origin not worked out");
            inbox::Origin::default()
        }
    }
}

async fn origin_read(
    db: &impl ConnectionTrait,
    item: &inbox_items::Model,
    text: &str,
    claim: Option<(Option<Uuid>, u32)>,
) -> Result<inbox::Origin, DbErr> {
    if !row_of(db, item.team_id).await?.learn {
        return Ok(inbox::Origin::default());
    }
    let rows = db
        .query_all_raw(stmt(
            "SELECT id, suggested FROM ai_reply_suggestion_sets \
             WHERE inbox_item_id = $1 AND team_id = $2 ORDER BY created_at DESC, id DESC LIMIT $3",
            vec![item.id.into(), item.team_id.into(), ORIGIN_SETS.into()],
        ))
        .await?;
    let mut sets: Vec<(Uuid, Vec<String>)> = Vec::with_capacity(rows.len());
    for r in &rows {
        let suggested: serde_json::Value = r.try_get("", "suggested")?;
        let texts = suggested
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|s| s.as_str().unwrap_or_default().to_owned())
                    .collect()
            })
            .unwrap_or_default();
        sets.push((r.try_get("", "id")?, texts));
    }
    Ok(origin_from(&sets, text, claim))
}

/// `origin_of`'s rule over the item's kept `sets` (newest first), with no database.
fn origin_from(
    sets: &[(Uuid, Vec<String>)],
    text: &str,
    claim: Option<(Option<Uuid>, u32)>,
) -> inbox::Origin {
    let text = text.trim();
    // The suggestion the client names, when the item has it.
    let claimed = claim.and_then(|(set, index)| {
        let (id, texts) = match set {
            Some(id) => sets.iter().find(|s| s.0 == id)?,
            None => sets.first()?,
        };
        let index = i16::try_from(index).ok()?;
        let suggestion = texts.get(usize::try_from(index).ok()?)?;
        Some((*id, index, suggestion.as_str()))
    });
    if let Some((set, index, _)) = claimed.filter(|c| c.2.trim() == text) {
        return inbox::Origin::suggested(set, index, 0.0);
    }
    for (set, texts) in sets {
        if let Some(at) = texts.iter().position(|s| s.trim() == text) {
            if let Ok(index) = i16::try_from(at) {
                return inbox::Origin::suggested(*set, index, 0.0);
            }
        }
    }
    match claimed {
        Some((set, index, suggestion)) => {
            let ratio = socialreins_core::edit::ratio(suggestion.trim(), text);
            // The texts differ, so a ratio of 0 can only be a difference past the compared
            // start of two very long texts: still an edit.
            inbox::Origin::suggested(set, index, ratio.max(f32::EPSILON))
        }
        None => inbox::Origin::manual(),
    }
}

/// A person's reply to `item` went out: when suggestions were shown for it in the last day and
/// the team learns, that reply (edited or not) is kept as an example of how the team answers.
/// Only the first reply counts. Errors are logged, never the sender's problem.
pub async fn learn_sent(db: &impl ConnectionTrait, item: &inbox_items::Model, text: &str) {
    let done = db
        .execute_raw(stmt(
            "UPDATE ai_reply_examples e SET reply = $3, sent_at = now(), \
               edited = NOT (e.suggested @> jsonb_build_array($3::text)) \
             FROM team_ai a \
             WHERE e.inbox_item_id = $1 AND e.team_id = $2 AND e.reply IS NULL \
               AND e.created_at > now() - interval '1 day' \
               AND a.team_id = e.team_id AND a.learn",
            vec![item.id.into(), item.team_id.into(), text.to_owned().into()],
        ))
        .await;
    if let Err(e) = done {
        tracing::warn!(error = %e, item = %item.id, "sent reply not kept to learn from");
    }
}

#[derive(Serialize, ToSchema)]
pub struct Voice {
    /// A short description of how the team's replies sound. Not saved: `PUT /team/ai` saves it.
    pub voice: String,
}

/// Writes the team's reply voice from up to 30 of its newest sent replies (only its own), as a
/// draft to read, edit and save with `PUT /team/ai`. Owners and admins; one AI call, paid like
/// any other. `422` `ai_off`, `no_examples` (fewer than 3 replies kept), `no_ai_key`; `402`,
/// `429` and `502 ai_failed` as for suggestions.
#[utoipa::path(post, path = "/team/ai/voice", tag = "billing",
    responses((status = 200, body = Voice), (status = 401, body = Error),
        (status = 402, body = Error), (status = 403, body = Error), (status = 422, body = Error),
        (status = 429, body = Error), (status = 502, body = Error)))]
async fn write_voice(_: FromWeb, State(app): State<AppState>, t: InTeam) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    match source_of(&app.db, t.team.id).await {
        Ok(s) if s == "off" => return reply(StatusCode::UNPROCESSABLE_ENTITY, "ai_off"),
        Ok(_) => {}
        Err(e) => return internal(e, "ai settings read"),
    }
    if !app.live_limiter.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let rows = app
        .db
        .query_all_raw(stmt(
            "SELECT comment, reply FROM ai_reply_examples \
             WHERE team_id = $1 AND reply IS NOT NULL ORDER BY sent_at DESC LIMIT 30",
            vec![t.team.id.into()],
        ))
        .await;
    let examples: Vec<ai::Example> = match rows {
        Ok(rows) => rows
            .iter()
            .filter_map(|r| {
                Some(ai::Example {
                    comment: r.try_get("", "comment").ok()?,
                    reply: r.try_get("", "reply").ok()?,
                })
            })
            .collect(),
        Err(e) => return internal(e, "voice examples"),
    };
    if examples.len() < 3 {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "no_examples");
    }
    let reference = format!("ai:voice:{}:{}", t.team.id, Uuid::now_v7());
    let AiAccess { target, paid } = match rules::ai_pay(&app, t.team.id, &reference).await {
        Ok(a) => a,
        Err((_, reason)) => {
            let status = match reason {
                "ai_daily_cap" => StatusCode::TOO_MANY_REQUESTS,
                "no_ai_credits" => StatusCode::PAYMENT_REQUIRED,
                "ai_off" | "no_ai_key" => StatusCode::UNPROCESSABLE_ENTITY,
                "ai_failed" => StatusCode::BAD_GATEWAY,
                _ => return internal(reason, "voice pay"),
            };
            return reply(status, reason);
        }
    };
    let (system, user) = ai::voice_prompt(&examples);
    let voice = match app.ai.write(&target, &system, &user).await {
        Ok((text, _)) => Some(
            text.trim()
                .chars()
                .take(ai::MAX_VOICE_CHARS)
                .collect::<String>(),
        )
        .filter(|v| !v.is_empty() && !ai::invents_link(v, "")),
        Err(status) => {
            tracing::warn!(?status, provider = %target.provider, "voice not written");
            None
        }
    };
    match voice {
        Some(voice) => Json(Voice { voice }).into_response(),
        None => {
            rules::ai_refund(&app, t.team.id, paid, &reference, "ai voice unusable").await;
            reply(StatusCode::BAD_GATEWAY, "ai_failed")
        }
    }
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .merge(reply_setup::api())
        .merge(reply_learning::api())
        .routes(routes!(show, update))
        .routes(routes!(suggest))
        .routes(routes!(write_voice))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{v1, Route};
    vec![
        Route::get("/v1/team/ai", v1(super::MAX_GROUP_BODY_BYTES), show),
        Route::put("/v1/team/ai", v1(super::MAX_GROUP_BODY_BYTES), update),
        Route::post(
            "/v1/inbox-items/{id}/suggestions",
            v1(super::MAX_GROUP_BODY_BYTES),
            suggest,
        ),
        Route::post(
            "/v1/team/ai/voice",
            v1(super::MAX_GROUP_BODY_BYTES),
            write_voice,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_auto_prompt_fits_an_ai_reply() {
        let long = "t".repeat(MAX_TONE_CHARS);
        assert!(auto_prompt(Some(&long), true).chars().count() <= ai::MAX_PROMPT_CHARS);
        assert!(auto_prompt(None, true).contains("Friendly"));
        assert!(auto_prompt(None, true).contains("an emoji or two"));
        assert!(auto_prompt(None, false).contains("Use no emoji."));
    }

    #[test]
    fn a_reply_origin_is_decided_from_the_kept_sets_not_the_claim() {
        let (new, old) = (Uuid::now_v7(), Uuid::now_v7());
        let texts = |t: &[&str]| t.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        // Newest first, as `origin_read` hands them over.
        let sets = vec![
            (new, texts(&["Thanks a lot!", "Glad you like it."])),
            (old, texts(&["Thank you.", "See you soon."])),
        ];
        let kind = |o: &inbox::Origin| o.kind.unwrap();
        // No claim: own words are manual, a kept suggestion sent as it was is `ai`.
        assert_eq!(
            origin_from(&sets, "From us, with love.", None),
            inbox::Origin::manual()
        );
        let o = origin_from(&sets, " See you soon. ", None);
        assert_eq!(
            (kind(&o), o.suggestion, o.edit_ratio),
            ("ai", Some((old, 1)), Some(0.0))
        );
        // A claim without a set means the newest; unchanged is `ai`, changed is `ai_edited`.
        let o = origin_from(&sets, "Glad you like it.", Some((None, 1)));
        assert_eq!((kind(&o), o.suggestion), ("ai", Some((new, 1))));
        let o = origin_from(&sets, "Glad you like it!", Some((None, 1)));
        assert_eq!((kind(&o), o.suggestion), ("ai_edited", Some((new, 1))));
        assert_eq!(o.edit_ratio, Some(1.0 / 17.0));
        // A claim for one suggestion with the text of another: the one that was sent.
        let o = origin_from(&sets, "Thank you.", Some((Some(new), 0)));
        assert_eq!(
            (kind(&o), o.suggestion, o.edit_ratio),
            ("ai", Some((old, 0)), Some(0.0))
        );
        // A claim that names nothing kept (an unknown set, a position past the end) is
        // manual, unless the text is a kept suggestion anyway.
        let unknown = Some((Some(Uuid::now_v7()), 0));
        assert_eq!(
            origin_from(&sets, "My own words.", unknown),
            inbox::Origin::manual()
        );
        assert_eq!(
            origin_from(&sets, "My own words.", Some((Some(new), 2))),
            inbox::Origin::manual()
        );
        assert_eq!(
            origin_from(&sets, "My own words.", Some((None, u32::MAX))),
            inbox::Origin::manual()
        );
        assert_eq!(kind(&origin_from(&sets, "Thank you.", unknown)), "ai");
        // Nothing kept for the item: always manual.
        assert_eq!(
            origin_from(&[], "Thanks a lot!", Some((None, 0))),
            inbox::Origin::manual()
        );
    }
}
