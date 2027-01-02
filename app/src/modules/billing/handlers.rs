//! A team's plan and credits, read-only for now. Any member may read them (the app needs the
//! plan to show Upgrade); the payment provider writes them through its webhook, which comes
//! with the checkout. With `BILLING_ENABLED` off, `GET /team/billing` says `enabled: false` and
//! everything is allowed.
use crate::database::{ConnectionTrait, DbBackend, Statement};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};

use crate::http::extract::State;
use crate::http::handlers::auth::internal;
use crate::http::handlers::teams::InTeam;
use crate::http::resources::waitlist::Error;
use crate::modules::billing::resources::{
    Billing, BillingMoney, BillingPrices, Credits, Plan, PlanChange, PlanLimits, PlanPrice, Usage,
};
use crate::modules::billing::{self, Kind, Limit, Limits};
use crate::state::AppState;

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

async fn count(
    app: &AppState,
    table: &str,
    team: uuid::Uuid,
) -> Result<i64, crate::database::DbErr> {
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
    match billing::limits_of(app.billing.on(), &app.db, team).await {
        Ok(l) if l.automation => None,
        Ok(_) => Some(plan_limit(Limit::Automation)),
        Err(e) => Some(internal(e, "plan read")),
    }
}

/// `Some(402 plan_limit "plan")` when billing is on and the team has no live plan: publishing
/// now or retrying waits for one. `None` otherwise.
pub(crate) async fn needs_plan(app: &AppState, team: uuid::Uuid) -> Option<Response> {
    if !app.billing.on() {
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
    let stripe = app.billing.stripe();
    if s.provider.as_deref() != Some("stripe")
        || !billing::live(&s.status)
        || s.cancel_at_period_end
        || !stripe.can_read()
    {
        return None;
    }
    let id = s.provider_subscription_id.as_deref()?;
    let (price, at) = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        stripe.scheduled_change(id, Utc::now().timestamp()),
    )
    .await
    .ok()?
    .ok()??;
    let plan = stripe.plan_of(&price)?;
    let interval = if stripe.price_of(plan, "month") == Some(price.as_str()) {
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
pub async fn show(State(app): State<AppState>, t: InTeam) -> Response {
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
            crate::modules::billing::checkout::trial_offer(&app, &t.current.0.email).await,
            Ok(Some(_))
        );
    let next = scheduled_change(&app, sub.as_ref()).await;
    let shelf = if app.billing.on() {
        app.billing.stripe().shelf_prices().await
    } else {
        Default::default()
    };
    let money = |p: crate::modules::billing::stripe::PriceInfo| BillingMoney {
        amount: p.amount,
        currency: p.currency,
    };
    let pair = |p: Option<crate::modules::billing::stripe::PricePair>| {
        p.map(|p| PlanPrice {
            month: money(p.month),
            year: money(p.year),
        })
    };
    let prices = BillingPrices {
        scheduler: pair(shelf.scheduler),
        automation: pair(shelf.automation),
        agency: pair(shelf.agency),
        x100: shelf.x100.map(money),
        x500: shelf.x500.map(money),
    };
    Json(Billing {
        enabled: app.billing.on(),
        trial_available,
        offers: app
            .billing
            .stripe()
            .offers()
            .into_iter()
            .map(String::from)
            .collect(),
        prices,
        limits: limits(billing::effective(app.billing.on(), sub.as_ref())),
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
pub async fn credits(State(app): State<AppState>, t: InTeam) -> Response {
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
