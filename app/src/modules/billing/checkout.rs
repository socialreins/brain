//! Stripe for Cloud billing. `POST /v1/team/billing/checkout` and `/portal` send the owner to
//! Stripe; `POST /webhooks/stripe` is how Stripe tells brain what happened. The webhook is the
//! only thing that writes a team's subscription (`subscriptions`), and a team is only trusted
//! through the id brain put in the subscription's metadata, never through anything the browser
//! sends back.
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, TransactionTrait};
use axum::{
    body::Bytes,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use socialreins_core::team::Role;
use uuid::Uuid;

use crate::http::extract::State;
use crate::http::handlers::auth::{internal, Body, FromWeb};
use crate::http::handlers::teams::InTeam;
use crate::http::handlers::waitlist::error;
use crate::http::resources::waitlist::Error;
use crate::modules::billing;
use crate::modules::billing::redirect::Redirect;
use crate::modules::billing::requests::{CheckoutInput, CreditsInput};
use crate::modules::billing::stripe::PACKS;
use crate::state::AppState;

/// Largest delivery taken; a subscription event is a few KB.
pub(crate) const MAX_BODY_BYTES: usize = 256 * 1024;
/// The free trial of a team's first subscription.
const TRIAL_DAYS: u32 = 7;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn stmt(sql: &str, values: Vec<crate::database::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// `(status, customer id)` of the team's subscription row, if it has one.
async fn held(app: &AppState, team: Uuid) -> Result<Option<(String, Option<String>)>, DbErr> {
    let row = app
        .db
        .query_one_raw(stmt(
            "SELECT status, provider_customer_id FROM subscriptions WHERE team_id = $1",
            vec![team.into()],
        ))
        .await?;
    row.map(|r| {
        Ok((
            r.try_get("", "status")?,
            r.try_get("", "provider_customer_id")?,
        ))
    })
    .transpose()
}

/// The key of the person who would get a trial, when they have not had one: `Some` means the
/// trial is on offer. Trials are per person, so a new team does not start another.
pub(crate) async fn trial_offer(app: &AppState, email: &str) -> Result<Option<String>, DbErr> {
    let Some(key) = socialreins_core::email::person_key(email) else {
        return Ok(None);
    };
    let used = app
        .db
        .query_one_raw(stmt(
            "SELECT 1 FROM trial_uses WHERE person_key IN \
             ($1, encode(sha256(convert_to($1, 'UTF8')), 'hex'))",
            vec![key.clone().into()],
        ))
        .await?;
    Ok(used.is_none().then_some(key))
}

/// The card fingerprint of a subscription that is starting a trial, read from Stripe (GET only)
/// before the event is written. Best effort: a trial may collect no card at all (Stripe has a
/// payment method only when checkout collected one), and a failed read is treated the same, so
/// such a trial falls back to the person key alone. The fingerprint itself is never logged.
async fn trial_card(app: &AppState, subscription: &str) -> Option<String> {
    match app.billing.stripe().card_fingerprint(subscription).await {
        Ok(card) => card,
        Err(e) => {
            tracing::warn!(status = ?e.0, code = %e.1, "stripe payment method not read");
            None
        }
    }
}

/// The owner's checks every call here shares: only an owner, with a sign-in from the last 10
/// minutes, and only where billing is on and Stripe is set up.
fn gate(app: &AppState, t: &InTeam) -> Option<Response> {
    if t.role != Role::Owner {
        return Some(reply(StatusCode::FORBIDDEN, "forbidden"));
    }
    if !t.current.recent() {
        return Some(reply(StatusCode::FORBIDDEN, "reauth_required"));
    }
    if !app.billing.on() || !app.billing.stripe().configured() {
        return Some(reply(
            StatusCode::SERVICE_UNAVAILABLE,
            "billing_unavailable",
        ));
    }
    None
}

/// Stripe's idempotency key for a checkout: one per team, price and request per minute, so a
/// double click or two tabs open the same session instead of two that could both be paid. The
/// form is part of it: Stripe refuses a key reused with other parameters (another owner's email,
/// a trial that is no longer offered). Best effort: clicks a minute apart still make two.
fn checkout_key(team: Uuid, price: &str, form: &[(String, String)]) -> String {
    let text: String = form.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    let same = Uuid::new_v5(&Uuid::NAMESPACE_OID, text.as_bytes()).simple();
    format!(
        "checkout:{team}:{price}:{}:{same}",
        Utc::now().timestamp() / 60
    )
}

/// Mails the site admins (`ADMIN_EMAILS`) about something only a person can fix, in the
/// background and only once the event is stored (or answered for good), so a retried delivery
/// does not mail again. These are rare (a payment with nothing granted, a refund, a dispute, a
/// subscription left running), so there is no cap. Stripe ids only, never a card or email.
fn alert_admins(app: &AppState, subject: &str, text: String) {
    let app = app.clone();
    let subject = subject.to_owned();
    crate::http::task::spawn(async move {
        for to in &app.site.admin_emails {
            if let Err(e) = crate::mail::send(to, &subject, text.clone(), &app.site.web_url).await {
                tracing::warn!(error = %e, "stripe alert mail not sent");
            }
        }
    });
}

/// An alert waiting for its event to be settled: subject and text.
type Alert = (&'static str, String);

/// Starts a subscription: answers the Stripe Checkout page to send the browser to. The team's
/// first subscription has a 7-day trial, once for each person (a person who had a trial in any
/// team pays at once, and so does a team that had a subscription before). `409
/// already_subscribed` while a plan is live (change it in the portal), `422 invalid_plan`,
/// `503 billing_unavailable` when billing or Stripe is off, `502 stripe_failed` when Stripe
/// refuses. Owners only, with a sign-in from the last 10 minutes (else `403 reauth_required`).
#[utoipa::path(post, path = "/team/billing/checkout", tag = "billing",
    request_body = CheckoutInput,
    responses((status = 200, body = Redirect), (status = 401, body = Error),
        (status = 403, body = Error), (status = 409, body = Error), (status = 422, body = Error),
        (status = 502, body = Error), (status = 503, body = Error)))]
pub async fn checkout(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(body): Body<CheckoutInput>,
) -> Response {
    if let Some(res) = gate(&app, &t) {
        return res;
    }
    let stripe = app.billing.stripe();
    let Some(price) = stripe.price_of(&body.plan, &body.interval) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_plan");
    };
    let sub = match held(&app, t.team.id).await {
        Ok(s) => s,
        Err(e) => return internal(e, "billing read"),
    };
    if sub
        .as_ref()
        .is_some_and(|(status, _)| billing::live(status))
    {
        return reply(StatusCode::CONFLICT, "already_subscribed");
    }
    let team = t.team.id.to_string();
    let web = &app.site.web_url;
    let mut form = vec![
        ("mode".to_owned(), "subscription".to_owned()),
        ("line_items[0][price]".to_owned(), price.to_owned()),
        ("line_items[0][quantity]".to_owned(), "1".to_owned()),
        ("client_reference_id".to_owned(), team.clone()),
        ("subscription_data[metadata][team_id]".to_owned(), team),
        ("allow_promotion_codes".to_owned(), "true".to_owned()),
        // USD only: the price matches the pricing page, no conversion fee.
        ("adaptive_pricing[enabled]".to_owned(), "false".to_owned()),
        (
            "success_url".to_owned(),
            format!("{web}/billing?checkout=success"),
        ),
        (
            "cancel_url".to_owned(),
            format!("{web}/billing?checkout=canceled"),
        ),
    ];
    if sub.is_none() {
        let offer = match trial_offer(&app, &t.current.0.email).await {
            Ok(o) => o,
            Err(e) => return internal(e, "trial read"),
        };
        if let Some(key) = offer {
            let days = TRIAL_DAYS.to_string();
            form.push(("subscription_data[trial_period_days]".to_owned(), days));
            // The webhook writes the trial down under this key once Stripe starts it.
            form.push(("subscription_data[metadata][trial_key]".to_owned(), key));
        }
    }
    match sub.and_then(|(_, customer)| customer) {
        Some(customer) => form.push(("customer".to_owned(), customer)),
        None => form.push(("customer_email".to_owned(), t.current.0.email.clone())),
    }
    match stripe
        .checkout(&form, &checkout_key(t.team.id, price, &form))
        .await
    {
        Ok(url) => Json(Redirect { url }).into_response(),
        Err(e) => {
            tracing::error!(status = ?e.0, code = %e.1, "stripe checkout failed");
            reply(StatusCode::BAD_GATEWAY, "stripe_failed")
        }
    }
}

/// Buys a pack of X credits: answers a Stripe Checkout page for a one-time payment. The credits
/// are granted when Stripe reports the payment (`checkout.session.completed`), once. `422
/// invalid_pack`, `503 billing_unavailable` when billing, Stripe or the pack prices are off, `502
/// stripe_failed`. Same checks as checkout.
#[utoipa::path(post, path = "/team/billing/credits", tag = "billing",
    request_body = CreditsInput,
    responses((status = 200, body = Redirect), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error), (status = 502, body = Error),
        (status = 503, body = Error)))]
pub async fn buy_credits(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(body): Body<CreditsInput>,
) -> Response {
    if let Some(res) = gate(&app, &t) {
        return res;
    }
    let stripe = app.billing.stripe();
    if !stripe.packs_on() {
        return reply(StatusCode::SERVICE_UNAVAILABLE, "billing_unavailable");
    }
    let Some(price) = stripe.pack_price(&body.pack) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_pack");
    };
    let customer = match held(&app, t.team.id).await {
        Ok(s) => s.and_then(|(_, customer)| customer),
        Err(e) => return internal(e, "billing read"),
    };
    let team = t.team.id.to_string();
    let web = &app.site.web_url;
    let mut form = vec![
        ("mode".to_owned(), "payment".to_owned()),
        ("line_items[0][price]".to_owned(), price.to_owned()),
        ("line_items[0][quantity]".to_owned(), "1".to_owned()),
        ("client_reference_id".to_owned(), team.clone()),
        ("metadata[team_id]".to_owned(), team),
        ("metadata[pack]".to_owned(), body.pack.clone()),
        // On the payment too, so a refund or dispute (charge events) names the team and pack.
        (
            "payment_intent_data[metadata][team_id]".to_owned(),
            t.team.id.to_string(),
        ),
        (
            "payment_intent_data[metadata][pack]".to_owned(),
            body.pack.clone(),
        ),
        ("adaptive_pricing[enabled]".to_owned(), "false".to_owned()),
        (
            "success_url".to_owned(),
            format!("{web}/billing?credits=success"),
        ),
        (
            "cancel_url".to_owned(),
            format!("{web}/billing?credits=canceled"),
        ),
    ];
    match customer {
        Some(customer) => form.push(("customer".to_owned(), customer)),
        None => form.push(("customer_email".to_owned(), t.current.0.email.clone())),
    }
    match stripe
        .checkout(&form, &checkout_key(t.team.id, price, &form))
        .await
    {
        Ok(url) => Json(Redirect { url }).into_response(),
        Err(e) => {
            tracing::error!(status = ?e.0, code = %e.1, "stripe credits checkout failed");
            reply(StatusCode::BAD_GATEWAY, "stripe_failed")
        }
    }
}

/// Answers the Stripe customer portal page, where the owner changes the card, switches plan or
/// cancels. `409 no_customer` before any subscription. Same checks as checkout.
#[utoipa::path(post, path = "/team/billing/portal", tag = "billing",
    responses((status = 200, body = Redirect), (status = 401, body = Error),
        (status = 403, body = Error), (status = 409, body = Error), (status = 502, body = Error),
        (status = 503, body = Error)))]
pub async fn portal(_: FromWeb, State(app): State<AppState>, t: InTeam) -> Response {
    if let Some(res) = gate(&app, &t) {
        return res;
    }
    let customer = match held(&app, t.team.id).await {
        Ok(s) => s.and_then(|(_, customer)| customer),
        Err(e) => return internal(e, "billing read"),
    };
    let Some(customer) = customer else {
        return reply(StatusCode::CONFLICT, "no_customer");
    };
    let back = format!("{}/billing", app.site.web_url);
    match app.billing.stripe().portal(&customer, &back).await {
        Ok(url) => Json(Redirect { url }).into_response(),
        Err(e) => {
            tracing::error!(status = ?e.0, code = %e.1, "stripe portal failed");
            reply(StatusCode::BAD_GATEWAY, "stripe_failed")
        }
    }
}

/// Stripe's subscription status as ours; `None` for one that has not started (`incomplete`).
/// `unpaid` (retries ran out), `paused` and expired ones are not live.
fn status_of(stripe: &str) -> Option<&'static str> {
    match stripe {
        "trialing" => Some("trialing"),
        "active" => Some("active"),
        "past_due" => Some("past_due"),
        "canceled" | "unpaid" | "paused" | "incomplete_expired" => Some("canceled"),
        _ => None,
    }
}

fn time(v: &Value) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp(v.as_i64()?, 0)
}

/// What a subscription event came to.
enum Outcome {
    /// Written; `true` when it ended a live plan (the owners are told).
    Applied(bool),
    /// Not ours to apply (no team, no plan, not started): nothing is stored, not even the event
    /// id, so sending it again from the Stripe dashboard works once the cause is mended.
    Ignored,
    /// A live subscription while the team already has another live one: the team is billed
    /// twice. The new one is kept out of the books and cancelled in Stripe.
    Extra(String),
}

/// Writes one subscription event. Which team: the id in the subscription's metadata, else the
/// team already holding that subscription. A price that is no plan keeps the plan the team holds
/// that subscription for. An event for no team, for such a price on another subscription, or
/// older than the last one applied changes nothing. `card` is the trial's card fingerprint (read
/// from Stripe by the caller), when checkout collected a card.
async fn apply_subscription(
    app: &AppState,
    db: &impl ConnectionTrait,
    sub: &Value,
    at: DateTime<Utc>,
    card: Option<&str>,
) -> Result<Outcome, DbErr> {
    let id = sub["id"].as_str().unwrap_or_default();
    let team = match sub["metadata"]["team_id"]
        .as_str()
        .and_then(|t| t.parse::<Uuid>().ok())
    {
        Some(team) => Some(team),
        None => db
            .query_one_raw(stmt(
                "SELECT team_id FROM subscriptions \
                 WHERE provider = 'stripe' AND provider_subscription_id = $1",
                vec![id.into()],
            ))
            .await?
            .map(|r| r.try_get("", "team_id"))
            .transpose()?,
    };
    let item = &sub["items"]["data"][0];
    let stripe = app.billing.stripe();
    let plan = item["price"]["id"].as_str().and_then(|p| stripe.plan_of(p));
    let status = sub["status"].as_str().and_then(status_of);
    let (Some(team), Some(status)) = (team, status) else {
        tracing::warn!(subscription = id, "stripe subscription event ignored");
        return Ok(Outcome::Ignored);
    };
    let known = db
        .query_one_raw(stmt("SELECT 1 FROM teams WHERE id = $1", vec![team.into()]))
        .await?;
    if known.is_none() {
        tracing::warn!(subscription = id, "stripe subscription of an unknown team");
        return Ok(Outcome::Ignored);
    }
    // The team row is locked (a subscription row may not exist yet), so two events for one
    // team take turns and the second sees what the first wrote.
    db.execute_raw(stmt(
        "SELECT 1 FROM teams WHERE id = $1 FOR NO KEY UPDATE",
        vec![team.into()],
    ))
    .await?;
    let current = db
        .query_one_raw(stmt(
            "SELECT status, provider_subscription_id, CASE WHEN provider = 'stripe' \
               AND provider_subscription_id = $2 THEN plan_id END AS held_plan \
             FROM subscriptions WHERE team_id = $1",
            vec![team.into(), id.into()],
        ))
        .await?;
    let plan = match plan {
        Some(plan) => plan.to_owned(),
        None => {
            // A price changed in Stripe but not here: a renewal or an end still counts.
            tracing::warn!(
                subscription = id,
                "stripe subscription with an unknown price"
            );
            let held = match &current {
                Some(row) => row.try_get::<Option<String>>("", "held_plan")?,
                None => None,
            };
            let Some(held) = held else {
                return Ok(Outcome::Ignored);
            };
            held
        }
    };
    let mut was_live = false;
    if let Some(row) = current {
        let status_now: String = row.try_get("", "status")?;
        let sub_now: Option<String> = row.try_get("", "provider_subscription_id")?;
        was_live = billing::live(&status_now);
        if billing::live(&status_now)
            && billing::live(status)
            && sub_now.as_deref().is_some_and(|s| s != id)
        {
            tracing::error!(%team, subscription = id, "second live stripe subscription");
            return Ok(Outcome::Extra(id.to_owned()));
        }
    }
    // A trial that begins is that person's one trial, whatever happens to the team later. Two
    // checkouts opened before either finished both carry a trial: the second to start is cancelled
    // like any second live subscription, and the person pays at once by starting it again.
    // The card it is started with is one trial's card too, whatever the address: a second person
    // on the same card is written down as well (both rows are kept) and their trial is cancelled
    // the same way. A trial that collected no card (`card` is `None`) keeps the person rule alone.
    if let (Some(key), Some(_)) = (
        sub["metadata"]["trial_key"]
            .as_str()
            .filter(|k| !k.is_empty()),
        time(&sub["trial_end"]),
    ) {
        // One event per card at a time, as the person key's primary key does for one person: two
        // first deliveries for two addresses and one card cannot both read "unused" and both
        // write a trial. The lock is the card hash, never the fingerprint.
        let card_used = match card {
            Some(fingerprint) => {
                db.execute_raw(stmt(
                    "SELECT pg_advisory_xact_lock(hashtextextended( \
                       encode(sha256(convert_to($1::text, 'UTF8')), 'hex'), 0))",
                    vec![fingerprint.into()],
                ))
                .await?;
                db.query_one_raw(stmt(
                    "SELECT 1 FROM trial_uses \
                     WHERE card_hash = encode(sha256(convert_to($1::text, 'UTF8')), 'hex') \
                       AND person_key NOT IN \
                         ($2, encode(sha256(convert_to($2::text, 'UTF8')), 'hex')) LIMIT 1",
                    vec![fingerprint.into(), key.into()],
                ))
                .await?
                .is_some()
            }
            None => false,
        };
        let claimed = db
            .execute_raw(stmt(
                "INSERT INTO trial_uses (person_key, team_id, card_hash) \
                 SELECT $1::text, $2, CASE WHEN $3::text IS NULL THEN NULL \
                   ELSE encode(sha256(convert_to($3::text, 'UTF8')), 'hex') END \
                 WHERE NOT EXISTS (SELECT 1 FROM trial_uses \
                   WHERE person_key = encode(sha256(convert_to($1::text, 'UTF8')), 'hex')) \
                 ON CONFLICT DO NOTHING",
                vec![key.into(), team.into(), card.map(str::to_owned).into()],
            ))
            .await?
            .rows_affected()
            == 1;
        if claimed && card_used && status == "trialing" {
            tracing::warn!(%team, subscription = id, "second trial for one card");
            return Ok(Outcome::Extra(id.to_owned()));
        }
        if !claimed && status == "trialing" {
            let owner = db
                .query_one_raw(stmt(
                    "SELECT team_id FROM trial_uses WHERE person_key = $1",
                    vec![key.into()],
                ))
                .await?
                .and_then(|r| r.try_get::<Option<Uuid>>("", "team_id").ok().flatten());
            if owner.is_some_and(|o| o != team) {
                tracing::warn!(%team, subscription = id, "second trial for one person");
                return Ok(Outcome::Extra(id.to_owned()));
            }
        }
    }
    // Stripe moved the period end into the item in newer API versions.
    let period_end = time(&sub["current_period_end"]).or_else(|| time(&item["current_period_end"]));
    let sql = "INSERT INTO subscriptions (team_id, plan_id, status, provider, provider_customer_id, \
                 provider_subscription_id, trial_ends_at, current_period_end, cancel_at_period_end, \
                 provider_event_at, updated_at) \
               VALUES ($1, $2, $3, 'stripe', $4, $5, $6, $7, $8, $9, now()) \
               ON CONFLICT (team_id) DO UPDATE SET plan_id = EXCLUDED.plan_id, \
                 status = EXCLUDED.status, provider = 'stripe', \
                 provider_customer_id = EXCLUDED.provider_customer_id, \
                 provider_subscription_id = EXCLUDED.provider_subscription_id, \
                 trial_ends_at = EXCLUDED.trial_ends_at, \
                 current_period_end = EXCLUDED.current_period_end, \
                 cancel_at_period_end = EXCLUDED.cancel_at_period_end, \
                 provider_event_at = EXCLUDED.provider_event_at, updated_at = now() \
               WHERE (subscriptions.provider_event_at IS NULL \
                      OR subscriptions.provider_event_at <= EXCLUDED.provider_event_at) \
                 AND (subscriptions.provider_subscription_id IS NOT DISTINCT FROM \
                        EXCLUDED.provider_subscription_id \
                      OR subscriptions.status NOT IN ('trialing', 'active', 'past_due') \
                      OR (subscriptions.provider = 'comp' \
                          AND EXCLUDED.status IN ('trialing', 'active', 'past_due')))";
    // A comped team that pays anyway (a checkout opened before the comp) takes the paid plan;
    // a late event that ends some older subscription never ends the comp.
    let written = db
        .execute_raw(stmt(
            sql,
            vec![
                team.into(),
                plan.into(),
                status.into(),
                sub["customer"].as_str().map(str::to_owned).into(),
                id.into(),
                time(&sub["trial_end"]).into(),
                period_end.into(),
                sub["cancel_at_period_end"]
                    .as_bool()
                    .unwrap_or(false)
                    .into(),
                at.into(),
            ],
        ))
        .await?
        .rows_affected()
        == 1;
    Ok(Outcome::Applied(
        written && was_live && !billing::live(status),
    ))
}

/// A billing email to a team's owners, sent after the event is committed.
enum Notice {
    /// The trial ends at this time (`customer.subscription.trial_will_end`, 3 days before).
    TrialEnds(DateTime<Utc>),
    /// The first failed renewal (`invoice.payment_failed`); Stripe retries for 7 days.
    PaymentFailed,
    /// A live plan ended (cancelled, or the retries ran out).
    Ended,
}

/// The team whose subscription row holds this Stripe subscription id, only while `live` (when
/// asked): a mail goes to the team brain itself recorded, never to one named in the event.
async fn team_holding(
    db: &impl ConnectionTrait,
    sub: Option<&str>,
    live: bool,
) -> Result<Option<Uuid>, DbErr> {
    let Some(sub) = sub else { return Ok(None) };
    db.query_one_raw(stmt(
        "SELECT team_id FROM subscriptions WHERE provider = 'stripe' \
         AND provider_subscription_id = $1 \
         AND (NOT $2 OR status IN ('trialing', 'active', 'past_due'))",
        vec![sub.into(), live.into()],
    ))
    .await?
    .map(|r| r.try_get("", "team_id"))
    .transpose()
}

/// The team of a failed invoice's subscription, on its first attempt only: Stripe sends the
/// event for every retry, and the owner needs telling once.
async fn first_failure(db: &impl ConnectionTrait, invoice: &Value) -> Result<Option<Uuid>, DbErr> {
    if invoice["attempt_count"].as_i64() != Some(1) {
        return Ok(None);
    }
    // Newer API versions moved the subscription under `parent`.
    let sub = invoice["subscription"]
        .as_str()
        .or_else(|| invoice["parent"]["subscription_details"]["subscription"].as_str());
    // Only a live plan: "your team keeps working" would be wrong for one already ended.
    team_holding(db, sub, true).await
}

/// Mails the team's owners (billing is theirs). A failed send is logged, never retried: the
/// event is already taken.
async fn tell_owners(app: &AppState, team: Uuid, notice: Notice) {
    let found = async {
        let rows = app
            .db
            .query_all_raw(stmt(
                "SELECT u.email FROM team_user t JOIN users u ON u.id = t.user_id \
                 WHERE t.team_id = $1 AND t.role = 'owner' ORDER BY u.email",
                vec![team.into()],
            ))
            .await?;
        let plan = app
            .db
            .query_one_raw(stmt(
                "SELECT p.name FROM subscriptions s JOIN plans p ON p.id = s.plan_id WHERE s.team_id = $1",
                vec![team.into()],
            ))
            .await?
            .map(|r| r.try_get::<String>("", "name"))
            .transpose()?;
        let emails = rows
            .iter()
            .map(|r| r.try_get::<String>("", "email"))
            .collect::<Result<Vec<_>, _>>()?;
        Ok::<_, DbErr>((emails, plan.unwrap_or_else(|| "your plan".into())))
    };
    let (to, plan) = match found.await {
        Ok(f) => f,
        Err(e) => return tracing::error!(error = %e, %team, "billing mail: owners not read"),
    };
    let billing = format!("{}/billing", app.site.web_url);
    let (subject, text) = match notice {
        Notice::TrialEnds(at) => (
            format!("Your SocialReins trial ends on {}", at.format("%Y-%m-%d")),
            format!(
                "Your free trial of {plan} ends on {}. After that, {plan} is charged to the card you \
                 gave at checkout, and renews until you cancel.\n\nTo change the plan or cancel before \
                 then, open Billing and choose Manage billing:\n\n{billing}\n",
                at.format("%Y-%m-%d")
            ),
        ),
        Notice::PaymentFailed => (
            "Your SocialReins payment failed".to_owned(),
            format!(
                "We couldn't charge your card for {plan}. Your team keeps working while the card is \
                 tried again over the next 7 days. If it still fails, the plan ends and scheduled \
                 posts stop publishing; nothing is deleted.\n\nTo update the card, open Billing and \
                 choose Manage billing:\n\n{billing}\n"
            ),
        ),
        Notice::Ended => (
            "Your SocialReins plan has ended".to_owned(),
            format!(
                "{plan} has ended for your team, so scheduled posts no longer publish. Nothing is \
                 deleted: your posts, accounts and settings are kept.\n\nChoose a plan again to \
                 pick up where you left off:\n\n{billing}\n"
            ),
        ),
    };
    for email in to {
        if let Err(e) = crate::mail::send(&email, &subject, text.clone(), &app.site.web_url).await {
            tracing::warn!(error = %e, %team, "billing mail not sent");
        }
    }
}

/// Grants the credits of a paid one-time Checkout: the team and pack come only from the metadata
/// brain put on the session, and the session id keeps the grant to once. A subscription
/// checkout, or one not paid yet (an async payment follows with its own event), is taken and
/// changes nothing. `false` (ignored) for no known team or pack.
async fn apply_purchase(db: &impl ConnectionTrait, session: &Value) -> Result<bool, DbErr> {
    if session["mode"] != "payment" || session["payment_status"] != "paid" {
        return Ok(true);
    }
    let (Some(id), Some(team), Some(credits)) = (
        session["id"].as_str(),
        session["metadata"]["team_id"]
            .as_str()
            .and_then(|t| t.parse::<Uuid>().ok()),
        session["metadata"]["pack"]
            .as_str()
            .and_then(|p| PACKS.iter().find(|(id, _)| *id == p))
            .map(|(_, n)| *n),
    ) else {
        // Charged with nothing granted: a person must grant or refund it.
        tracing::error!(session = ?session["id"].as_str(), "paid stripe session with no team or pack");
        return Ok(false);
    };
    let known = db
        .query_one_raw(stmt("SELECT 1 FROM teams WHERE id = $1", vec![team.into()]))
        .await?;
    if known.is_none() {
        tracing::error!(%team, "paid stripe session for an unknown team");
        return Ok(false);
    }
    // The payment is in the reason so a refund or dispute of it finds this grant (`take_back`).
    let reason = match session["payment_intent"].as_str() {
        Some(pi) => format!("x pack {pi}"),
        None => "x pack".to_owned(),
    };
    billing::grant(db, team, billing::Kind::X, credits, &reason, Some(id)).await?;
    Ok(true)
}

/// What a refund or dispute took back of a credit pack.
struct TakenBack {
    team: Uuid,
    owed: i64,
    taken: i64,
}

/// Takes the credits of a refunded or disputed pack back, once per event. The pack is the grant
/// whose reason names the charge's payment intent (`apply_purchase`); anything else (a
/// subscription, a pack granted before reasons named the payment) is `None` and left to a person.
/// A refund takes back its share of the pack (`amount_refunded` of `amount`), a dispute all of
/// it; what earlier events of the payment already asked for is not asked again. Never below a
/// zero balance: the part already spent is not taken (the ledger reason and `credit_takebacks`
/// say how much). Under the team row lock, as `billing::spend`, so a post cannot spend what is
/// being taken. A won dispute does not give the credits back. Limits: credits held by an X post
/// that is still publishing count as spent, so `release_x` can give a few back if it fails; an
/// event that comes before its pack's grant (a failed first delivery) finds nothing and is only
/// mailed; a dispute asks for the whole pack whatever its `amount`.
async fn take_back(
    db: &impl ConnectionTrait,
    kind: &str,
    event: &str,
    charge: &Value,
) -> Result<Option<TakenBack>, DbErr> {
    let Some(pi) = charge["payment_intent"].as_str() else {
        return Ok(None);
    };
    let Some(grant) = db
        .query_one_raw(stmt(
            "SELECT team_id, amount FROM credit_ledger WHERE kind = 'x' AND amount > 0 \
             AND reason = $1 LIMIT 1",
            vec![format!("x pack {pi}").into()],
        ))
        .await?
    else {
        return Ok(None);
    };
    let team: Uuid = grant.try_get("", "team_id")?;
    let pack: i64 = grant.try_get("", "amount")?;
    let dispute = kind == "charge.dispute.created";
    let want = if dispute {
        pack
    } else {
        match (
            charge["amount"].as_i64(),
            charge["amount_refunded"].as_i64(),
        ) {
            (Some(paid), Some(back)) if paid > 0 && back > 0 => pack * back.min(paid) / paid,
            _ => return Ok(None),
        }
    };
    db.execute_raw(stmt(
        "SELECT id FROM teams WHERE id = $1 FOR NO KEY UPDATE",
        vec![team.into()],
    ))
    .await?;
    let asked: i64 = db
        .query_one_raw(stmt(
            "SELECT COALESCE(SUM(owed), 0)::bigint AS n FROM credit_takebacks WHERE payment_intent = $1",
            vec![pi.into()],
        ))
        .await?
        .map_or(Ok(0), |r| r.try_get("", "n"))?;
    let owed = want - asked;
    if owed <= 0 {
        return Ok(None);
    }
    let taken = owed.min(billing::balance(db, team, billing::Kind::X).await?.max(0));
    if taken > 0 {
        let what = if dispute { "dispute" } else { "refund" };
        let short = match owed - taken {
            0 => String::new(),
            n => format!(", {n} already spent"),
        };
        db.execute_raw(stmt(
            "INSERT INTO credit_ledger (id, team_id, kind, amount, reason, ref) \
             VALUES ($1, $2, 'x', $3, $4, $5)",
            vec![
                Uuid::now_v7().into(),
                team.into(),
                (-taken).into(),
                format!("x pack taken back, {what} of {pi}: {taken} of {owed}{short}").into(),
                format!("takeback:{event}").into(),
            ],
        ))
        .await?;
    }
    db.execute_raw(stmt(
        "INSERT INTO credit_takebacks (event_id, team_id, payment_intent, kind, owed, taken) \
         VALUES ($1, $2, $3, $4, $5, $6)",
        vec![
            event.into(),
            team.into(),
            pi.into(),
            (if dispute { "dispute" } else { "refund" }).into(),
            owed.into(),
            taken.into(),
        ],
    ))
    .await?;
    Ok(Some(TakenBack { team, owed, taken }))
}

/// `POST /webhooks/stripe`: `403` unless `Stripe-Signature` signs the raw body (timestamp within
/// 5 minutes), `404` while `STRIPE_WEBHOOK_SECRET` is unset. The event id is stored with the
/// change in one transaction, so a delivery seen before changes nothing and a failure is a
/// `500` that Stripe retries. Handled: `customer.subscription.created`, `.updated` and
/// `.deleted`, and `checkout.session.completed` and `.async_payment_succeeded` (credit packs).
/// The owners are mailed when a live plan ends, on `customer.subscription.trial_will_end` and on
/// the first `invoice.payment_failed` of an invoice. Every other event is taken and ignored.
pub async fn receive(State(app): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let stripe = app.billing.stripe();
    if !stripe.webhook_on() {
        return reply(StatusCode::NOT_FOUND, "not_found");
    }
    let signature = headers
        .get("stripe-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if !stripe.signed(&body, signature, Utc::now().timestamp()) {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let Ok(event) = serde_json::from_slice::<Value>(&body) else {
        tracing::warn!("stripe webhook: signed body is not JSON");
        return StatusCode::OK.into_response();
    };
    let (Some(id), Some(kind)) = (event["id"].as_str(), event["type"].as_str()) else {
        return StatusCode::OK.into_response();
    };
    let at = time(&event["created"]).unwrap_or_else(Utc::now);
    let handled = async {
        let mut alerts: Vec<Alert> = Vec::new();
        // A trial that starts may have a card: read it before the transaction, so a slow Stripe
        // never holds a team row. Only while `trialing`, so later events of a converted
        // subscription cost no read. Absent (checkout collected none, or Stripe failed): the
        // trial is recorded by its person key alone.
        let card = if matches!(
            kind,
            "customer.subscription.created" | "customer.subscription.updated"
        ) {
            let object = &event["data"]["object"];
            let key = object["metadata"]["trial_key"].as_str().unwrap_or_default();
            if object["status"] == "trialing"
                && !key.is_empty()
                && time(&object["trial_end"]).is_some()
            {
                trial_card(&app, object["id"].as_str().unwrap_or_default()).await
            } else {
                None
            }
        } else {
            None
        };
        let txn = app.db.begin().await?;
        let fresh = txn
            .execute_raw(stmt(
                "INSERT INTO stripe_events (id, type) VALUES ($1, $2) ON CONFLICT DO NOTHING",
                vec![id.into(), kind.into()],
            ))
            .await?
            .rows_affected()
            == 1;
        let subscription = matches!(
            kind,
            "customer.subscription.created"
                | "customer.subscription.updated"
                | "customer.subscription.deleted"
        );
        let paid = matches!(
            kind,
            "checkout.session.completed" | "checkout.session.async_payment_succeeded"
        );
        // A refund or dispute of a credit pack takes its credits back (never below zero); every
        // one, taken back or not, also goes to the admins.
        if fresh && matches!(kind, "charge.refunded" | "charge.dispute.created") {
            let object = &event["data"]["object"];
            let meta = &object["metadata"];
            let back = take_back(&txn, kind, id, object).await?;
            tracing::error!(kind, team = ?meta["team_id"].as_str(), pack = ?meta["pack"].as_str(),
                taken = ?back.as_ref().map(|b| (b.owed, b.taken)),
                "stripe payment refunded or disputed");
            let outcome = match back {
                Some(b) => format!(
                    "Credits taken back from team {}: {} of {}{}.",
                    b.team,
                    b.taken,
                    b.owed,
                    if b.taken < b.owed {
                        " (the rest was already spent)"
                    } else {
                        ""
                    }
                ),
                None => "No credits were taken back (not a pack payment brain granted, or nothing \
                         more is owed): a person looks at it."
                    .to_owned(),
            };
            alerts.push((
                "SocialReins: a Stripe payment was refunded or disputed",
                format!(
                    "Stripe event {id} ({kind}) on {}: a payment was refunded or disputed. Team {}, \
                     pack {}. {outcome}",
                    object["id"].as_str().unwrap_or("an unknown object"),
                    meta["team_id"].as_str().unwrap_or("unknown"),
                    meta["pack"].as_str().unwrap_or("unknown"),
                ),
            ));
        }
        if fresh && paid && !apply_purchase(&txn, &event["data"]["object"]).await? {
            alerts.push((
                "SocialReins: a paid Stripe checkout needs a person",
                format!(
                    "Stripe event {id} ({kind}) is a paid checkout session ({}) with no known team or \
                     pack, so nothing was granted. Grant the credits by hand or refund it in Stripe.",
                    event["data"]["object"]["id"].as_str().unwrap_or("unknown"),
                ),
            ));
            return Ok((None, None, alerts));
        }
        let object = &event["data"]["object"];
        let mut extra = None;
        let mut notice = None;
        if fresh && subscription {
            match apply_subscription(&app, &txn, object, at, card.as_deref()).await? {
                Outcome::Applied(ended) => {
                    if ended {
                        notice = team_holding(&txn, object["id"].as_str(), false)
                            .await?
                            .map(|t| (t, Notice::Ended));
                    }
                }
                // Dropping the transaction takes the event id back with it.
                Outcome::Ignored => return Ok::<_, DbErr>((None, None, alerts)),
                Outcome::Extra(sub) => {
                    // A trial charged nothing. A plan paid twice has to be refunded by hand.
                    if object["status"] != "trialing" {
                        alerts.push((
                            "SocialReins: a second Stripe subscription was paid",
                            format!(
                                "Team {} already has a live plan and paid for a second one: Stripe \
                                 subscription {sub}, customer {}. brain cancels the second one but \
                                 does not refund it. Refund it in Stripe.",
                                object["metadata"]["team_id"].as_str().unwrap_or("unknown"),
                                object["customer"].as_str().unwrap_or("unknown"),
                            ),
                        ));
                    }
                    extra = Some(sub);
                }
            }
        }
        // A trial already cancelled is not charged: the plan-ended mail follows instead.
        let cancelling = object["cancel_at_period_end"].as_bool() == Some(true)
            || object["cancel_at"].as_i64().is_some();
        if fresh && kind == "customer.subscription.trial_will_end" && !cancelling {
            // A trial ended early by hand fires this too, with an end already past: no mail.
            if let Some(end) = time(&object["trial_end"]).filter(|end| *end > Utc::now()) {
                notice = team_holding(&txn, object["id"].as_str(), true)
                    .await?
                    .map(|t| (t, Notice::TrialEnds(end)));
            }
        }
        if fresh && kind == "invoice.payment_failed" {
            notice = first_failure(&txn, object)
                .await?
                .map(|t| (t, Notice::PaymentFailed));
        }
        txn.commit().await?;
        Ok((extra, notice, alerts))
    };
    match handled.await {
        Ok((extra, notice, alerts)) => {
            for (subject, text) in alerts {
                alert_admins(&app, subject, text);
            }
            // After the commit, so a failed call leaves the event taken; it is logged for a
            // person to cancel (and refund) in Stripe.
            if let Some(sub) = extra {
                if let Err(e) = app.billing.stripe().cancel(&sub).await {
                    tracing::error!(subscription = %sub, status = ?e.0, code = %e.1, "extra stripe subscription not cancelled");
                    let text = format!(
                        "Stripe subscription {sub} is a second live plan for a team and could not be \
                         cancelled automatically ({}). Cancel it, and refund it, in Stripe.",
                        e.1
                    );
                    alert_admins(
                        &app,
                        "SocialReins: a second Stripe subscription is still running",
                        text,
                    );
                }
            }
            // In the background: a slow mail service must not hold Stripe's answer.
            if let Some((team, notice)) = notice {
                let app = app.clone();
                let sending = crate::mail::Sending::begin();
                crate::http::task::spawn(async move {
                    let _sending = sending;
                    tell_owners(&app, team, notice).await
                });
            }
            StatusCode::OK.into_response()
        }
        Err(e) => internal(e, "stripe webhook"),
    }
}

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(checkout, buy_credits, portal))]
pub struct Doc;
