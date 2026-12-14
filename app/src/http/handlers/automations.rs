//! Automations of the current team: trigger, conditions and actions (see `crate::services::automations`).
//! Members read them and their runs; owners and admins create, change, switch and delete them,
//! as with inboxes and sets.
use crate::bridge::{Old, OldBody};
use axum::{
    extract::{rejection::QueryRejection, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use laravel::db;
use laravel::model::{create, update};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, DbErr, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Statement,
};
use socialreins_core::team;
use uuid::Uuid;

use crate::http::handlers::auth::{internal, Body, FromWeb};
use crate::http::handlers::teams::InTeam;
use crate::http::handlers::waitlist::error;
use crate::http::requests::automations::{AutomationInput, RunQuery, TestInput};
use crate::http::resources::automations::{
    Automation, Estimate, LinkedInAccount, LinkedInStatus, MissList, ReasonCount, Run, RunPage,
    RunStats, VerdictList,
};
use crate::http::resources::waitlist::Error;
use crate::services::automation_misses::{self};
use crate::services::automations::{self as rules, Action, Conditions, Step};
use crate::services::dry_run::{self, Outcome, Sample};
use crate::services::inbox;
use crate::services::numbered::{self, AutomationId, ItemId, RunId, ID_PARAM};
use crate::services::x_automation;
use crate::{
    models::{
        chrono_of, db_err, inbox_items, social_accounts, Automation as AutomationRow,
        AutomationRun, TeamUser,
    },
    state::AppState,
};

/// Most automations one team holds.
const MAX_AUTOMATIONS: u64 = 50;
const PAGE: u64 = 50;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn forbidden() -> Response {
    reply(StatusCode::FORBIDDEN, "forbidden")
}

fn not_found() -> Response {
    reply(StatusCode::NOT_FOUND, "not_found")
}

fn run_json(
    r: AutomationRun,
    a: Option<&AutomationRow>,
    items: &std::collections::HashMap<Uuid, i64>,
) -> Run {
    Run {
        can_retry: a.is_some_and(|a| rules::retryable(&r, a)),
        retries: r.retries,
        resume_at: r.resume_at.filter(|_| r.status == "waiting").map(chrono_of),
        id: r.id,
        automation_id: r.automation_id,
        inbox_item_id: r.inbox_item_id,
        inbox_item_number: items.get(&r.inbox_item_id).copied(),
        status: r.status,
        reason: r.reason,
        results: serde_json::from_value(r.results).unwrap_or_default(),
        step_index: r.step_index,
        created_at: chrono_of(r.created_at),
        updated_at: chrono_of(r.updated_at),
    }
}

fn automation_json(a: AutomationRow) -> Automation {
    Automation {
        id: a.id,
        number: a.number,
        name: a.name,
        active: a.active,
        activated_at: chrono_of(a.activated_at),
        trigger: a.trigger,
        conditions: serde_json::from_value(a.conditions).unwrap_or_default(),
        actions: serde_json::from_value(a.actions).unwrap_or_default(),
        steps: a.steps.and_then(|s| serde_json::from_value(s).ok()),
        fallback_public_reply: a.fallback_public_reply,
        cooldown_minutes: a.cooldown_minutes,
        daily_cap: a.daily_cap,
        created_by: a.created_by,
        created_at: chrono_of(a.created_at),
        updated_at: chrono_of(a.updated_at),
        runs: None,
        managed: false,
    }
}

/// `409 managed` when `id` is the automation the team's AI settings own.
async fn refuse_managed(db: &impl ConnectionTrait, team: Uuid, id: Uuid) -> Option<Response> {
    match crate::http::handlers::ai_settings::managed_id(db, team).await {
        Ok(m) if m != Some(id) => None,
        Ok(_) => Some(reply(StatusCode::CONFLICT, "managed")),
        Err(e) => Some(internal(e, "automation managed read")),
    }
}

async fn find(team_id: Uuid, id: Uuid) -> Result<Option<AutomationRow>, DbErr> {
    AutomationRow::query()
        .filter(AutomationRow::id.eq(id) & AutomationRow::team_id.eq(team_id))
        .first()
        .await
        .map_err(db_err)
}

/// What to store for the input's cool-down: `absent` when it names none, no cool-down for null
/// or 0.
fn cooldown(input: Option<Option<u32>>, absent: Option<i32>) -> Option<i32> {
    match input {
        None => absent,
        Some(None | Some(0)) => None,
        Some(Some(v)) => Some(v as i32),
    }
}

/// The cool-down a new automation gets when its input names none: one answer to the same person
/// in 10 minutes, so a hostile bot cannot run an automation into its daily cap. Automations made
/// before this keep what they stored (a null stays "no cool-down").
const DEFAULT_COOLDOWN_MINUTES: i32 = 10;

/// The input checked and normalized; `Err` holds the 422 reply.
async fn checked(
    db: &DatabaseConnection,
    (team_id, linkedin_on): (Uuid, Option<bool>),
    mut input: AutomationInput,
) -> Result<Result<(String, AutomationInput), Response>, DbErr> {
    let Some(name) = team::name(&input.name) else {
        return Ok(Err(reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_name")));
    };
    let in_range = |v: Option<u32>, max: u32| v.is_none_or(|v| (1..=max).contains(&v));
    // 0 is "no cool-down", asked for on purpose.
    if input.cooldown_minutes.flatten().is_some_and(|v| v > 10_080) {
        return Ok(Err(reply(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_cooldown",
        )));
    }
    if !in_range(input.daily_cap, rules::RUNS_PER_DAY as u32) {
        return Ok(Err(reply(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_daily_cap",
        )));
    }
    input.fallback_public_reply = input
        .fallback_public_reply
        .map(|f| f.trim().to_owned())
        .filter(|f| !f.is_empty());
    let fallback = input.fallback_public_reply.as_deref();
    let (trigger, conditions) = (input.trigger.as_str(), &mut input.conditions);
    let shape = match (&input.actions, &mut input.steps) {
        (Some(_), Some(_)) => Err("actions_and_steps"),
        (_, Some(_)) if fallback.is_some() => Err("invalid_fallback"),
        (_, Some(steps)) => rules::validate_steps(trigger, conditions, steps),
        (actions, None) => {
            let actions = actions.as_deref().unwrap_or_default();
            rules::validate(trigger, conditions, actions, fallback)
        }
    };
    if let Err(code) = shape {
        return Ok(Err(reply(StatusCode::UNPROCESSABLE_ENTITY, code)));
    }
    let c = &input.conditions;
    if !inbox::owned(db, team_id, c.social_set_id, &c.account_ids).await? {
        return Ok(Err(reply(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_conditions",
        )));
    }
    let actions = input.actions.as_deref().unwrap_or_default();
    let steps = input.steps.as_deref();
    let assignees = actions
        .iter()
        .filter_map(|a| match a {
            Action::Assign { user_id } => Some(*user_id),
            _ => None,
        })
        .chain(steps.into_iter().flatten().filter_map(|s| match s {
            Step::Assign { user_id } => Some(*user_id),
            _ => None,
        }));
    for user in assignees {
        if TeamUser::query()
            .filter(TeamUser::team_id.eq(team_id) & TeamUser::user_id.eq(user))
            .first()
            .await
            .map_err(db_err)?
            .is_none()
        {
            return Ok(Err(reply(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_actions",
            )));
        }
    }
    if let Some(code) = scope_limits(
        db,
        (team_id, linkedin_on),
        &input.trigger,
        c,
        actions,
        steps,
    )
    .await?
    {
        return Ok(Err(reply(StatusCode::UNPROCESSABLE_ENTITY, code)));
    }
    // Limited to X accounts alone, its replies are held to what X takes (280, or 25,000 on a
    // paid plan).
    let fallback = input.fallback_public_reply.as_deref();
    let named = x_accounts(db, team_id, c, true).await?;
    let metas: Vec<&serde_json::Value> = named.iter().map(|a| &a.meta).collect();
    if x_automation::text_limits(&metas, actions, steps, fallback).is_err() {
        return Ok(Err(reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_text")));
    }
    Ok(Ok((name, input)))
}

/// The team's X accounts an automation with `c` acts on. With `named_only`, those it names, and
/// only when it names X accounts alone (a mixed scope is left to fail item by item); else every X
/// account of its set or of the team too.
async fn x_accounts(
    db: &DatabaseConnection,
    team_id: Uuid,
    c: &Conditions,
    named_only: bool,
) -> Result<Vec<social_accounts::Model>, DbErr> {
    if named_only && c.account_ids.is_empty() {
        return Ok(Vec::new());
    }
    let all = social_accounts::Entity::find()
        .filter(social_accounts::Column::TeamId.eq(team_id))
        .filter(social_accounts::Column::Provider.eq("x"))
        .all(db)
        .await?;
    if named_only {
        let on_x = all.iter().filter(|a| c.account_ids.contains(&a.id)).count();
        if on_x != c.account_ids.len() {
            return Ok(Vec::new());
        }
    }
    let mut out = Vec::new();
    for a in all {
        let named = c.account_ids.is_empty() || c.account_ids.contains(&a.id);
        let in_set = match c.social_set_id {
            Some(s) => rules::live_set_ids(db, a.id).await?.contains(&s),
            None => true,
        };
        if named && in_set {
            out.push(a);
        }
    }
    Ok(out)
}

/// `rules::network_limits` for an automation limited to accounts by name; `None` otherwise.
async fn scope_limits(
    db: &impl ConnectionTrait,
    (team_id, linkedin_on): (Uuid, Option<bool>),
    trigger: &str,
    c: &Conditions,
    actions: &[Action],
    steps: Option<&[Step]>,
) -> Result<Option<&'static str>, DbErr> {
    if c.account_ids.is_empty() {
        return Ok(None);
    }
    let named: Vec<(String, serde_json::Value)> = social_accounts::Entity::find()
        .select_only()
        .column(social_accounts::Column::Provider)
        .column(social_accounts::Column::Meta)
        .filter(social_accounts::Column::TeamId.eq(team_id))
        .filter(social_accounts::Column::Id.is_in(c.account_ids.iter().copied()))
        .into_tuple()
        .all(db)
        .await?;
    let providers: Vec<&str> = named.iter().map(|(p, _)| p.as_str()).collect();
    if let Some(why) = rules::network_limits(trigger, &providers, actions, steps).err() {
        return Ok(Some(why));
    }
    // A LinkedIn account that cannot read comments yet (no approval, a personal profile, a Page
    // without the scopes) could never fire it: said plainly, before it is switched on.
    let blocked = named
        .iter()
        .filter(|(p, _)| p == "linkedin")
        .filter_map(|(_, meta)| {
            linkedin_on.map(|on| crate::services::linkedin_inbox::capability_of(on, meta))
        })
        .find(|c| *c != crate::services::linkedin_inbox::Capability::Ready);
    Ok(blocked.map(crate::services::linkedin_inbox::Capability::code))
}

/// Run counts by status and the last run, per automation of the team (or of `only` that one).
async fn run_stats(
    db: &impl ConnectionTrait,
    team_id: Uuid,
    only: Option<Uuid>,
) -> Result<std::collections::HashMap<Uuid, RunStats>, DbErr> {
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT automation_id, COUNT(*) AS total, \
             COUNT(*) FILTER (WHERE status = 'sent') AS sent, \
             COUNT(*) FILTER (WHERE status = 'skipped') AS skipped, \
             COUNT(*) FILTER (WHERE status = 'failed') AS failed, \
             COUNT(*) FILTER (WHERE status = 'running') AS running, \
             COUNT(*) FILTER (WHERE status = 'waiting') AS waiting, \
             MAX(created_at) AS last_at FROM automation_runs \
             WHERE team_id = $1 AND ($2::uuid IS NULL OR automation_id = $2) \
             GROUP BY automation_id",
            [team_id.into(), only.into()],
        ))
        .await?;
    let mut stats = rows
        .iter()
        .map(|r| {
            let id: Uuid = r.try_get("", "automation_id")?;
            let total = r.try_get("", "total")?;
            let stats = RunStats {
                sent: r.try_get("", "sent")?,
                skipped: r.try_get("", "skipped")?,
                failed: r.try_get("", "failed")?,
                running: r.try_get("", "running")?,
                waiting: r.try_get("", "waiting")?,
                total,
                count: total,
                last_at: r.try_get("", "last_at")?,
                reasons: Vec::new(),
            };
            Ok((id, stats))
        })
        .collect::<Result<std::collections::HashMap<_, _>, DbErr>>()?;
    let why = db
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT automation_id, reason, COUNT(*) AS n FROM automation_runs \
             WHERE team_id = $1 AND ($2::uuid IS NULL OR automation_id = $2) \
             AND status IN ('skipped', 'failed') AND reason IS NOT NULL GROUP BY automation_id, reason ORDER BY n DESC, reason",
            [team_id.into(), only.into()],
        ))
        .await?;
    for r in &why {
        let id: Uuid = r.try_get("", "automation_id")?;
        if let Some(s) = stats.get_mut(&id) {
            s.reasons.push(ReasonCount {
                reason: r.try_get("", "reason")?,
                count: r.try_get("", "n")?,
            });
        }
    }
    Ok(stats)
}

/// The team's automations, oldest first, each with its run counts by status and last run.
#[utoipa::path(get, path = "/automations", tag = "automations",
    responses((status = 200, body = [Automation]), (status = 401, body = Error)))]
pub async fn list(Old(State(app)): Old<State<AppState>>, Old(t): Old<InTeam>) -> Response {
    let found = async {
        let rows = AutomationRow::query()
            .filter(AutomationRow::team_id.eq(t.team.id))
            .order_by(AutomationRow::created_at.asc())
            .order_by(AutomationRow::id.asc())
            .get()
            .await
            .map_err(db_err)?;
        let mut stats = run_stats(&app.db, t.team.id, None).await?;
        let managed = crate::http::handlers::ai_settings::managed_id(&app.db, t.team.id).await?;
        Ok::<_, DbErr>(
            rows.into_iter()
                .map(|a| {
                    let runs = stats.remove(&a.id).unwrap_or_default();
                    Automation {
                        runs: Some(runs),
                        managed: managed == Some(a.id),
                        ..automation_json(a)
                    }
                })
                .collect::<Vec<_>>(),
        )
    };
    match found.await {
        Ok(list) => Json(list).into_response(),
        Err(e) => internal(e, "automation list"),
    }
}

/// One automation, with its run counts by status and last run.
#[utoipa::path(get, path = "/automations/{id}", tag = "automations", params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Automation), (status = 401, body = Error),
        (status = 404, body = Error)))]
pub async fn show(
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    Old(AutomationId(id)): Old<AutomationId>,
) -> Response {
    let found = async {
        let Some(a) = find(t.team.id, id).await? else {
            return Ok(None);
        };
        let runs = run_stats(&app.db, t.team.id, Some(id)).await?.remove(&id);
        let managed =
            crate::http::handlers::ai_settings::managed_id(&app.db, t.team.id).await? == Some(id);
        Ok::<_, DbErr>(Some(Automation {
            runs: Some(runs.unwrap_or_default()),
            managed,
            ..automation_json(a)
        }))
    };
    match found.await {
        Ok(Some(a)) => Json(a).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "automation read"),
    }
}

/// Creates an automation; it acts on items received from now on. Owners and admins; at
/// most 50 per team. Unknown fields, triggers, condition keys and action types are refused
/// (`422 invalid_body`, `invalid_trigger`, `invalid_conditions`, `invalid_actions`,
/// `invalid_text`, `invalid_fallback`, and for a flow `invalid_steps` and `actions_and_steps`).
#[utoipa::path(post, path = "/automations", tag = "automations", request_body = AutomationInput,
    responses((status = 201, body = Automation), (status = 401, body = Error),
        (status = 403, body = Error), (status = 409, body = Error), (status = 422, body = Error)))]
pub async fn create(
    Old(_): Old<FromWeb>,
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    OldBody(Body(input)): OldBody<Body<AutomationInput>>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    if let Some(res) = crate::http::handlers::billing::needs_automation(&app, t.team.id).await {
        return res;
    }
    let made = async {
        let (name, input) = match checked(
            &app.db,
            (t.team.id, Some(app.linkedin.community_api)),
            input,
        )
        .await?
        {
            Ok(v) => v,
            Err(res) => return Ok(Err(res)),
        };
        let team = t.team.id;
        let (id, active, trigger) = (Uuid::now_v7(), input.active, input.trigger);
        let conditions = serde_json::json!(input.conditions);
        let actions = serde_json::json!(input.actions.unwrap_or_default());
        let steps = input.steps.map(|s| serde_json::json!(s));
        let (fallback, by) = (input.fallback_public_reply, t.current.0.id);
        let cooldown = cooldown(input.cooldown_minutes, Some(DEFAULT_COOLDOWN_MINUTES));
        let daily_cap = input.daily_cap.map(|v| v as i32);
        let made = db::transaction(async |_| {
            db::query!("SELECT 1 FROM teams WHERE id = {team} FOR UPDATE")
                .select()
                .await?;
            let n = AutomationRow::query()
                .filter(AutomationRow::team_id.eq(team))
                .count()
                .await?;
            if n >= MAX_AUTOMATIONS {
                return Ok(Err(reply(StatusCode::CONFLICT, "too_many_automations")));
            }
            create!(AutomationRow {
                id,
                team_id: team,
                name,
                active,
                trigger,
                conditions,
                actions,
                steps,
                fallback_public_reply: fallback,
                cooldown_minutes: cooldown,
                daily_cap,
                created_by: Some(by),
            })
            .await?;
            let row = AutomationRow::find(id)
                .await?
                .ok_or_else(|| laravel::Error::msg("automation vanished"))?;
            Ok(Ok(row))
        })
        .await
        .map_err(db_err)?;
        Ok::<_, DbErr>(made.map(automation_json))
    };
    match made.await {
        Ok(Ok(a)) => (StatusCode::CREATED, Json(a)).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "automation insert"),
    }
}

/// Sets `active`, moving `activated_at` to now when it switches on. `None` when not found.
/// Switching off ends its waiting runs.
async fn switch(team_id: Uuid, id: Uuid, active: bool) -> laravel::Result<Option<AutomationRow>> {
    let changed = db::query!(
        "UPDATE automations SET active = {active}, updated_at = now(), \
         activated_at = CASE WHEN {active} AND NOT active THEN now() ELSE activated_at END \
         WHERE id = {id} AND team_id = {team_id}"
    )
    .update()
    .await?;
    if changed == 0 {
        return Ok(None);
    }
    if !active {
        rules::cancel_waiting_now(id).await?;
    }
    AutomationRow::find(id).await
}

/// Replaces an automation. Owners and admins. Its runs stay; changing its steps (or switching
/// it off) ends its waiting runs as `skipped: automation_changed`.
#[utoipa::path(put, path = "/automations/{id}", tag = "automations",
    request_body = AutomationInput, params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Automation), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
pub async fn update(
    Old(_): Old<FromWeb>,
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    Old(AutomationId(id)): Old<AutomationId>,
    OldBody(Body(input)): OldBody<Body<AutomationInput>>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    if let Some(res) = refuse_managed(&app.db, t.team.id, id).await {
        return res;
    }
    if input.active {
        if let Some(res) = crate::http::handlers::billing::needs_automation(&app, t.team.id).await {
            return res;
        }
    }
    let saved = async {
        let (name, input) = match checked(
            &app.db,
            (t.team.id, Some(app.linkedin.community_api)),
            input,
        )
        .await?
        {
            Ok(v) => v,
            Err(res) => return Ok(Err(res)),
        };
        let steps = input.steps.map(|s| serde_json::json!(s));
        let actions = serde_json::json!(input.actions.unwrap_or_default());
        let team = t.team.id;
        let (trigger, conditions) = (input.trigger, serde_json::json!(input.conditions));
        let (fallback, daily_cap) = (
            input.fallback_public_reply,
            input.daily_cap.map(|v| v as i32),
        );
        let (set_cooldown, active) = (input.cooldown_minutes, input.active);
        let saved = db::transaction(async |_| {
            let Some(old) = AutomationRow::query()
                .filter(AutomationRow::id.eq(id) & AutomationRow::team_id.eq(team))
                .first()
                .await?
            else {
                return Ok(Err(not_found()));
            };
            // A waiting action list (it runs again after an AI outage) holds the actions it started on.
            if old.steps != steps || old.actions != actions {
                rules::cancel_waiting_now(id).await?;
            }
            let cooldown_minutes = cooldown(set_cooldown, old.cooldown_minutes);
            let done = update!(AutomationRow::query()
                .filter(AutomationRow::id.eq(id) & AutomationRow::team_id.eq(team)) {
                name,
                trigger,
                conditions,
                actions,
                steps,
                fallback_public_reply: fallback,
                cooldown_minutes,
                daily_cap,
            })
            .await?;
            if done == 0 {
                return Ok(Err(not_found()));
            }
            Ok(switch(team, id, active)
                .await?
                .map(automation_json)
                .ok_or_else(not_found))
        })
        .await
        .map_err(db_err)?;
        Ok::<_, DbErr>(saved)
    };
    match saved.await {
        Ok(Ok(a)) => Json(a).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "automation update"),
    }
}

async fn set_active(app: &AppState, t: &InTeam, id: Uuid, active: bool) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    if let Some(res) = refuse_managed(&app.db, t.team.id, id).await {
        return res;
    }
    if active {
        if let Some(res) = crate::http::handlers::billing::needs_automation(app, t.team.id).await {
            return res;
        }
        // One saved before a rule existed is checked again before it may run.
        let refused = async {
            let Some(a) = find(t.team.id, id).await? else {
                return Ok(None);
            };
            let parsed = (
                serde_json::from_value::<Conditions>(a.conditions.clone()),
                serde_json::from_value::<Vec<Action>>(a.actions.clone()),
                a.steps
                    .clone()
                    .map(serde_json::from_value::<Vec<Step>>)
                    .transpose(),
            );
            let (Ok(c), Ok(actions), Ok(steps)) = parsed else {
                return Ok(None);
            };
            scope_limits(
                &app.db,
                (t.team.id, Some(app.linkedin.community_api)),
                &a.trigger,
                &c,
                &actions,
                steps.as_deref(),
            )
            .await
        };
        match refused.await {
            Ok(Some(code)) => return reply(StatusCode::UNPROCESSABLE_ENTITY, code),
            Ok(None) => {}
            Err(e) => return internal(e, "automation switch"),
        }
    }
    match switch(t.team.id, id, active).await {
        Ok(Some(a)) => Json(automation_json(a)).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(db_err(e), "automation switch"),
    }
}

/// Switches an automation on; it acts on items received from now on. Owners and admins.
#[utoipa::path(post, path = "/automations/{id}/enable", tag = "automations",
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Automation), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error)))]
pub async fn enable(
    Old(_): Old<FromWeb>,
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    Old(AutomationId(id)): Old<AutomationId>,
) -> Response {
    set_active(&app, &t, id, true).await
}

/// Switches an automation off. Owners and admins. Its waiting runs end as
/// `skipped: automation_changed`.
#[utoipa::path(post, path = "/automations/{id}/disable", tag = "automations",
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Automation), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error)))]
pub async fn disable(
    Old(_): Old<FromWeb>,
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    Old(AutomationId(id)): Old<AutomationId>,
) -> Response {
    set_active(&app, &t, id, false).await
}

/// Deletes an automation and its runs, waiting ones included; replies it sent stay on their
/// items. Owners and admins.
#[utoipa::path(delete, path = "/automations/{id}", tag = "automations",
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
pub async fn destroy(
    Old(_): Old<FromWeb>,
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    Old(AutomationId(id)): Old<AutomationId>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    if let Some(res) = refuse_managed(&app.db, t.team.id, id).await {
        return res;
    }
    let gone = AutomationRow::query()
        .filter(AutomationRow::id.eq(id) & AutomationRow::team_id.eq(t.team.id))
        .delete()
        .await;
    match gone {
        Ok(1) => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => not_found(),
        Err(e) => internal(db_err(e), "automation delete"),
    }
}

/// An automation's runs, newest first, 50 a page. At most 500 runs act per team a day (a flow
/// counts once per send step); past that a run is `skipped: daily_cap`.
#[utoipa::path(get, path = "/automations/{id}/runs", tag = "automations",
    params(("id" = String, Path, description = ID_PARAM), RunQuery),
    responses((status = 200, body = RunPage), (status = 401, body = Error),
        (status = 404, body = Error), (status = 422, body = Error)))]
pub async fn runs(
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    Old(AutomationId(id)): Old<AutomationId>,
    Old(q): Old<Result<Query<RunQuery>, QueryRejection>>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let found = async {
        if find(t.team.id, id).await?.is_none() {
            return Ok(None);
        }
        // Run ids are v7 UUIDs, so they sort by creation.
        let mut sel = AutomationRun::query().filter(AutomationRun::automation_id.eq(id));
        if let Some(c) = q.cursor {
            sel = sel.filter(AutomationRun::id.lt(c));
        }
        if let Some(status) = &q.status {
            sel = sel.filter(AutomationRun::status.eq(status.as_str()));
        }
        if let Some(reason) = &q.reason {
            sel = sel.filter(AutomationRun::reason.eq(reason.as_str()));
        }
        let automation = find(t.team.id, id).await?;
        let mut rows = sel
            .order_by(AutomationRun::id.desc())
            .limit(PAGE + 1)
            .get()
            .await
            .map_err(db_err)?;
        let more = rows.len() as u64 > PAGE;
        rows.truncate(PAGE as usize);
        let next_cursor = more.then(|| rows.last().map(|r| r.id)).flatten();
        let items =
            numbered::numbers(&app.db, "inbox_items", rows.iter().map(|r| r.inbox_item_id)).await?;
        let runs = rows
            .into_iter()
            .map(|r| run_json(r, automation.as_ref(), &items))
            .collect();
        Ok::<_, DbErr>(Some(RunPage { runs, next_cursor }))
    };
    match found.await {
        Ok(Some(p)) => Json(p).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "automation runs"),
    }
}

/// Tries a run again after the platform rate limited a send (`Run.can_retry`), which sent
/// nothing, so it can never send twice: an action list is run again now, a flow sends its last
/// step again at the next round (within a minute; its `status` is `waiting`). Owners and
/// admins. `409 not_retryable` for any other run (a send that failed some other way may have
/// gone out), `409 paused` while the team's automations are paused.
#[utoipa::path(post, path = "/automations/{id}/runs/{run_id}/retry", tag = "automations",
    params(("id" = String, Path, description = ID_PARAM), ("run_id" = Uuid, Path)),
    responses((status = 200, body = Run), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error)))]
pub async fn retry(
    Old(_): Old<FromWeb>,
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    Old(AutomationId(id)): Old<AutomationId>,
    Old(RunId(run_id)): Old<RunId>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    let done = async {
        let Some(a) = find(t.team.id, id).await? else {
            return Ok(Err(not_found()));
        };
        let run = AutomationRun::query()
            .filter(AutomationRun::id.eq(run_id) & AutomationRun::automation_id.eq(id))
            .first()
            .await
            .map_err(db_err)?;
        let Some(run) = run else {
            return Ok(Err(not_found()));
        };
        match rules::retry(&app, &a, &run).await? {
            Ok(()) => {}
            Err(code) => return Ok(Err(reply(StatusCode::CONFLICT, code))),
        }
        let run = AutomationRun::find(run_id).await.map_err(db_err)?;
        let items =
            numbered::numbers(&app.db, "inbox_items", run.iter().map(|r| r.inbox_item_id)).await?;
        Ok::<_, DbErr>(
            run.map(|r| run_json(r, Some(&a), &items))
                .ok_or_else(not_found),
        )
    };
    match done.await {
        Ok(Ok(run)) => Json(run).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "automation run retry"),
    }
}

/// Tries an automation on a sample comment, mention or message from a stranger, as the account
/// in `sample.account_id`: whether it matches (or why not), any rule that would stop it, and
/// each action with its final text, AI text included. Nothing is sent and no inbox item or run
/// is stored. An AI step is written by the real model with the real key choice and counted
/// against the AI allowance like a run. At most 100 tests a team a day, an AI step counting as
/// one more each (`429 rate_limited`).
/// Owners and admins on the Automation plan.
#[utoipa::path(post, path = "/automations/test", tag = "automations", request_body = TestInput,
    responses((status = 200, body = Outcome), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error), (status = 429, body = Error)))]
pub async fn test(
    Old(_): Old<FromWeb>,
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    OldBody(Body(input)): OldBody<Body<TestInput>>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    if let Some(res) = crate::http::handlers::billing::needs_automation(&app, t.team.id).await {
        return res;
    }
    let TestInput { automation, sample } = input;
    let text = sample.text.trim();
    // A follow, like or repost carries no text.
    let textless = matches!(
        automation.trigger.as_str(),
        "new_follower" | "like_received" | "repost_received"
    );
    if (text.is_empty() && !textless)
        || text.chars().count() > dry_run::MAX_SAMPLE_CHARS
        || sample.age_minutes > dry_run::MAX_SAMPLE_AGE_MINUTES
    {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_sample");
    }
    let sample = Sample {
        text: text.to_owned(),
        ..sample
    };
    let tried = async {
        let (_, input) = match checked(&app.db, (t.team.id, None), automation).await? {
            Ok(v) => v,
            Err(res) => return Ok(Err(res)),
        };
        let account = social_accounts::Entity::find_by_id(sample.account_id)
            .filter(social_accounts::Column::TeamId.eq(t.team.id))
            .one(&app.db)
            .await?;
        let Some(account) = account.filter(|a| rules::AUTOMATED.contains(&a.provider.as_str()))
        else {
            return Ok(Err(reply(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_sample",
            )));
        };
        // A hit for the test and one for each AI step, which spends like a run.
        let ai = input.actions.iter().flatten().filter(|a| a.ai()).count()
            + input.steps.iter().flatten().filter(|s| s.ai()).count()
            + usize::from(!input.conditions.sentiment.is_empty());
        let bucket = (dry_run::quota_bucket(t.team.id), dry_run::TESTS_PER_DAY);
        let caps = vec![bucket; 1 + ai];
        if crate::services::rate_limit::daily_reserve(&app.db, &caps)
            .await?
            .is_none()
        {
            return Ok(Err(reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited")));
        }
        // Run apart from the request: a dropped request must not stop it between an AI spend and
        // its refund.
        let app = app.clone();
        let task = crate::http::task::spawn(async move {
            let given = (
                input.trigger.as_str(),
                &input.conditions,
                input.actions.as_deref().unwrap_or_default(),
                input.steps.as_deref(),
                input.fallback_public_reply.as_deref(),
            );
            dry_run::test(&app, &account, given, &sample).await
        });
        match task.await {
            Ok(outcome) => Ok::<_, DbErr>(Ok(outcome?)),
            Err(e) => Err(DbErr::Custom(e.to_string())),
        }
    };
    match tried.await {
        Ok(Ok(outcome)) => Json(outcome).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "automation test"),
    }
}

/// Recent items this automation was not run on, with why: the conditions that failed
/// (`wrong_set`, `wrong_account`, `wrong_post`, `no_keyword`, `not_first_from_author`,
/// `not_first_message`, `button_not_named` and the time, language and link conditions),
/// `not_yet_on` (switched on after the item came), `followed_before` (a follower it welcomed
/// already), `no_public_page` and `stopped_by_other` (an earlier automation on the item stops the
/// others). Items for another trigger, or another account or set, are left out. Items it was held
/// back on for a safety reason (paused, cool-down, caps) are in `runs`, skipped, with that
/// reason. `GET /inbox-items/{id}/automations` has all of them for one item.
#[utoipa::path(get, path = "/automations/{id}/misses", tag = "automations",
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = MissList), (status = 401, body = Error),
        (status = 404, body = Error)))]
pub async fn misses(
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    Old(AutomationId(id)): Old<AutomationId>,
) -> Response {
    let found = async {
        if find(t.team.id, id).await?.is_none() {
            return Ok(None);
        }
        let misses = automation_misses::for_automation(&app.db, t.team.id, id).await?;
        Ok::<_, DbErr>(Some(MissList { misses }))
    };
    match found.await {
        Ok(Some(l)) => Json(l).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "automation misses"),
    }
}

/// What each automation did with an inbox item: `ran`, `failed` or `skipped` (a run, with its
/// reason) or `not_matched` (with the codes of why). Kept 14 days after the item.
#[utoipa::path(get, path = "/inbox-items/{id}/automations", tag = "automations",
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = VerdictList), (status = 401, body = Error),
        (status = 404, body = Error)))]
pub async fn item_verdicts(
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    Old(ItemId(id)): Old<ItemId>,
) -> Response {
    let found = async {
        let item = inbox_items::Entity::find_by_id(id)
            .filter(inbox_items::Column::TeamId.eq(t.team.id))
            .one(&app.db)
            .await?;
        if item.is_none() {
            return Ok(None);
        }
        let automations = automation_misses::for_item(&app.db, t.team.id, id).await?;
        Ok::<_, DbErr>(Some(VerdictList { automations }))
    };
    match found.await {
        Ok(Some(l)) => Json(l).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "item automations"),
    }
}

/// What one run of an automation costs on X, from its actions or steps and its trigger, without
/// checking or saving it, so an edit shows its price while it is typed. Owners and admins.
#[utoipa::path(post, path = "/automations/estimate", tag = "automations",
    request_body = AutomationInput,
    responses((status = 200, body = Estimate), (status = 401, body = Error),
        (status = 403, body = Error)))]
pub async fn estimate(
    Old(_): Old<FromWeb>,
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    OldBody(Body(input)): OldBody<Body<AutomationInput>>,
) -> Response {
    if !t.role.manages() {
        return forbidden();
    }
    match x_accounts(&app.db, t.team.id, &input.conditions, false).await {
        Ok(x) if x.is_empty() => Json(Estimate {
            x: false,
            cost: None,
        })
        .into_response(),
        Ok(_) => {
            let actions = input.actions.as_deref().unwrap_or_default();
            let cost = x_automation::cost(&input.trigger, actions, input.steps.as_deref());
            Json(Estimate {
                x: true,
                cost: Some(cost),
            })
            .into_response()
        }
        Err(e) => internal(e, "automation estimate"),
    }
}

/// Whether automations can run on each of the team's LinkedIn accounts. Automations on LinkedIn
/// answer and like comments on a Page's posts and send no messages; nothing is read or sent for
/// an account that is not `ready`.
#[utoipa::path(get, path = "/automations/linkedin", tag = "automations",
    responses((status = 200, body = LinkedInStatus), (status = 401, body = Error)))]
pub async fn linkedin(Old(State(app)): Old<State<AppState>>, Old(t): Old<InTeam>) -> Response {
    let found = social_accounts::Entity::find()
        .filter(social_accounts::Column::TeamId.eq(t.team.id))
        .filter(social_accounts::Column::Provider.eq("linkedin"))
        .order_by_asc(social_accounts::Column::CreatedAt)
        .all(&app.db)
        .await;
    match found {
        Ok(rows) => Json(LinkedInStatus {
            approved: app.linkedin.community_api,
            accounts: rows
                .iter()
                .map(|a| {
                    let c = crate::services::linkedin_inbox::capability(&app, a);
                    LinkedInAccount {
                        id: a.id,
                        status: c.code().into(),
                        message: c.message().into(),
                    }
                })
                .collect(),
        })
        .into_response(),
        Err(e) => internal(e, "linkedin automations"),
    }
}

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(
    linkedin,
    estimate,
    test,
    misses,
    item_verdicts,
    list,
    create,
    show,
    update,
    destroy,
    enable,
    disable,
    runs,
    retry
))]
pub struct Doc;
