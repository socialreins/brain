//! A team's plan and credits, read-only for now. Any member may read them (the app needs the
//! plan to show Upgrade); the payment provider writes them through its webhook, which comes
//! with the checkout. With `BILLING_ENABLED` off, `GET /team/billing` says `enabled: false` and
//! everything is allowed.
use crate::bridge::Old;
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use serde::Serialize;
use utoipa::ToSchema;

use crate::http::handlers::auth::internal;
use crate::http::handlers::{teams::InTeam, waitlist::Error};
use crate::services::billing::{self, Kind, Limit, Limits};
use crate::state::AppState;

#[derive(Serialize, ToSchema)]
pub struct PlanLimits {
    /// Connected accounts allowed; `null` is unlimited.
    pub accounts: Option<i64>,
    /// Members allowed; `null` is unlimited.
    pub members: Option<i64>,
    /// Automations, broadcasts and newsletters.
    pub automation: bool,
    /// Contacts the team may keep; `null` is unlimited. Past it a new person is no contact (their
    /// message still arrives); the ones there stay and keep updating.
    pub contacts: Option<i64>,
    /// Custom inboxes ("All" never counts); `null` is unlimited.
    pub inboxes: Option<i64>,
    /// AI replies a calendar month (UTC) on our key, before `ai` credits; `null` when nothing
    /// is metered (billing off). A team's own AI key is never counted.
    pub ai_monthly: Option<i64>,
    /// The learning run for AI replies may be scheduled `daily`; every live plan may pick
    /// `weekly` (`/team/ai/learning`). A team on its own AI key picks freely whatever this
    /// says.
    pub learn_daily: bool,
}

#[derive(Serialize, ToSchema)]
pub struct Usage {
    pub accounts: i64,
    pub members: i64,
    pub contacts: i64,
    /// Custom inboxes ("All" left out).
    pub inboxes: i64,
    /// AI replies on our key this calendar month (UTC) paid from the monthly allowance.
    pub ai_replies: i64,
    /// Learning runs for AI replies this calendar month (UTC) that asked the model, one for
    /// each level a run updated (`/team/ai/learning` has each of them).
    pub learning_runs: i64,
    /// The AI calls those runs were charged (allowance, credits, or the daily allowance with
    /// billing off); the ones paid from the monthly allowance are also in `ai_replies`.
    pub learning_run_calls: i64,
}

#[derive(Serialize, ToSchema)]
pub struct Plan {
    pub id: String,
    pub name: String,
    /// `trialing`, `active`, `past_due` or `canceled`.
    pub status: String,
    pub trial_ends_at: Option<DateTime<Utc>>,
    pub current_period_end: Option<DateTime<Utc>>,
    /// The plan ends at the period's end and does not renew.
    pub cancel_at_period_end: bool,
    /// A free plan an admin gave: nothing to pay, nothing to manage in Stripe.
    pub comped: bool,
    /// A change held to the period end (a smaller plan, or monthly instead of yearly), as the
    /// billing portal schedules it; `null` when none, or when Stripe could not be asked.
    pub next: Option<PlanChange>,
}

#[derive(Serialize, ToSchema)]
pub struct PlanChange {
    pub plan_id: String,
    pub plan_name: String,
    /// `month` or `year`.
    pub interval: String,
    /// When it starts: the end of the paid period.
    pub at: DateTime<Utc>,
    /// What that plan allows, to compare with `usage`.
    pub limits: PlanLimits,
}

#[derive(Serialize, ToSchema)]
pub struct Billing {
    /// `false` on a self-hosted install: nothing is capped.
    pub enabled: bool,
    /// The team's subscription; `null` when it has none.
    pub plan: Option<Plan>,
    /// What the team may use now. With billing on and no live plan, nothing.
    pub limits: PlanLimits,
    pub usage: Usage,
    /// Whether checkout would start with the 7-day trial: the team never had a plan and this
    /// person has not had a trial in any team.
    pub trial_available: bool,
    /// The plans checkout can sell now (`scheduler`, `automation`, and `agency` once its prices are set).
    pub offers: Vec<String>,
}

#[derive(Serialize, ToSchema)]
pub struct Credits {
    /// Credits for posts to X.
    pub x: i64,
    /// Credits for AI calls that run on our key.
    pub ai: i64,
}

fn limits(l: Limits) -> PlanLimits {
    PlanLimits {
        accounts: l.accounts,
        members: l.members,
        automation: l.automation,
        contacts: l.contacts,
        inboxes: l.inboxes,
        ai_monthly: l.ai_monthly,
        learn_daily: l.learn_daily,
    }
}

async fn count(app: &AppState, table: &str, team: uuid::Uuid) -> Result<i64, sea_orm::DbErr> {
    // `table` is one of the literals below, never input.
    let sql = format!("SELECT count(*)::bigint AS n FROM {table} WHERE team_id = $1");
    let row = app
        .db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            vec![team.into()],
        ))
        .await?;
    row.map_or(Ok(0), |r| r.try_get("", "n"))
}

/// `402 {"error": "plan_limit", "limit": ...}`: the plan does not allow this.
pub(crate) fn plan_limit(limit: Limit) -> Response {
    let body = serde_json::json!({"error": "plan_limit", "limit": limit.as_str()});
    (StatusCode::PAYMENT_REQUIRED, Json(body)).into_response()
}

/// `Some(reply)` when the team's plan has no automation (automations, broadcasts and
/// newsletters); `None` when it does, or billing is off.
pub(crate) async fn needs_automation(app: &AppState, team: uuid::Uuid) -> Option<Response> {
    match billing::limits_of(app.billing_enabled, &app.db, team).await {
        Ok(l) if l.automation => None,
        Ok(_) => Some(plan_limit(Limit::Automation)),
        Err(e) => Some(internal(e, "plan read")),
    }
}

/// `Some(402 plan_limit "plan")` when billing is on and the team has no live plan: publishing
/// now or retrying waits for one. `None` otherwise.
pub(crate) async fn needs_plan(app: &AppState, team: uuid::Uuid) -> Option<Response> {
    if !app.billing_enabled {
        return None;
    }
    match billing::has_plan(&app.db, team).await {
        Ok(true) => None,
        Ok(false) => Some(plan_limit(Limit::Plan)),
        Err(e) => Some(internal(e, "plan read")),
    }
}

/// The change a Stripe plan holds for its period end, read from Stripe (the webhook keeps no
/// copy): nothing for a comped plan, a plan that ends anyway, or a Stripe that does not answer
/// in 4 seconds.
async fn scheduled_change(
    app: &AppState,
    sub: Option<&billing::Subscription>,
) -> Option<PlanChange> {
    let s = sub?;
    if s.provider.as_deref() != Some("stripe")
        || !billing::live(&s.status)
        || s.cancel_at_period_end
        || !app.stripe.can_read()
    {
        return None;
    }
    let id = s.provider_subscription_id.as_deref()?;
    let (price, at) = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        app.stripe.scheduled_change(id, Utc::now().timestamp()),
    )
    .await
    .ok()?
    .ok()??;
    let plan = app.stripe.plan_of(&price)?;
    let interval = if app.stripe.price_of(plan, "month") == Some(price.as_str()) {
        "month"
    } else {
        "year"
    };
    let (plan_name, held) = billing::plan(&app.db, plan).await.ok()??;
    Some(PlanChange {
        plan_id: plan.to_owned(),
        plan_name,
        interval: interval.to_owned(),
        at: DateTime::from_timestamp(at, 0)?,
        limits: limits(held),
    })
}

/// The current team's plan, what it allows and what it uses. Any member.
#[utoipa::path(get, path = "/team/billing", tag = "billing",
    responses((status = 200, body = Billing), (status = 401, body = Error)))]
pub async fn show(Old(State(app)): Old<State<AppState>>, Old(t): Old<InTeam>) -> Response {
    let sub = match billing::subscription(&app.db, t.team.id).await {
        Ok(s) => s,
        Err(e) => return internal(e, "billing read"),
    };
    let (accounts, members, contacts, inboxes, ai_replies) = match (
        count(&app, "social_accounts", t.team.id).await,
        count(&app, "team_user", t.team.id).await,
        count(&app, "contacts", t.team.id).await,
        count(
            &app,
            "(SELECT team_id FROM inboxes WHERE NOT is_all) i",
            t.team.id,
        )
        .await,
        billing::ai_used(&app.db, t.team.id, Utc::now()).await,
    ) {
        (Ok(a), Ok(m), Ok(c), Ok(i), Ok(ai)) => (a, m, c, i, ai),
        (Err(e), _, _, _, _)
        | (_, Err(e), _, _, _)
        | (_, _, Err(e), _, _)
        | (_, _, _, Err(e), _)
        | (_, _, _, _, Err(e)) => return internal(e, "billing usage"),
    };
    let (learning_runs, learning_run_calls) =
        match crate::http::handlers::reply_learning::month_usage(&app.db, t.team.id, Utc::now())
            .await
        {
            Ok(u) => u,
            Err(e) => return internal(e, "billing usage"),
        };
    let trial_available = sub.is_none()
        && matches!(
            crate::http::handlers::stripe::trial_offer(&app, &t.current.0.email).await,
            Ok(Some(_))
        );
    let next = scheduled_change(&app, sub.as_ref()).await;
    Json(Billing {
        enabled: app.billing_enabled,
        trial_available,
        offers: app.stripe.offers().into_iter().map(String::from).collect(),
        limits: limits(billing::effective(app.billing_enabled, sub.as_ref())),
        plan: sub.map(|s| Plan {
            id: s.plan_id,
            name: s.plan_name,
            status: s.status,
            trial_ends_at: s.trial_ends_at,
            current_period_end: s.current_period_end,
            cancel_at_period_end: s.cancel_at_period_end,
            comped: s.provider.as_deref() == Some("comp"),
            next,
        }),
        usage: Usage {
            accounts,
            members,
            contacts,
            inboxes,
            ai_replies,
            learning_runs,
            learning_run_calls,
        },
    })
    .into_response()
}

/// The current team's credit balances. Any member.
#[utoipa::path(get, path = "/team/credits", tag = "billing",
    responses((status = 200, body = Credits), (status = 401, body = Error)))]
pub async fn credits(Old(State(app)): Old<State<AppState>>, Old(t): Old<InTeam>) -> Response {
    let read = |kind| billing::balance(&app.db, t.team.id, kind);
    match (read(Kind::X).await, read(Kind::Ai).await) {
        (Ok(x), Ok(ai)) => Json(Credits { x, ai }).into_response(),
        (Err(e), _) | (_, Err(e)) => internal(e, "credits read"),
    }
}

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(show, credits))]
pub struct Doc;
