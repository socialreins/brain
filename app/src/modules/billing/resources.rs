//! What `billing` answers: the shapes its handlers serialise.
use chrono::{DateTime, Utc};
use serde::Serialize;
use utoipa::ToSchema;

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
    /// The amounts of the configured Stripe prices, so the billing page shows the prices this
    /// server actually charges. Empty fields when Stripe is off or could not be read.
    pub prices: BillingPrices,
}

/// A Stripe price's amount in its smallest currency unit and lowercase currency code.
#[derive(Serialize, ToSchema, Clone, Debug)]
pub struct BillingMoney {
    pub amount: i64,
    pub currency: String,
}

/// A plan's monthly and yearly price, both only when both could be read.
#[derive(Serialize, ToSchema, Clone, Debug)]
pub struct PlanPrice {
    pub month: BillingMoney,
    pub year: BillingMoney,
}

/// What the configured Stripe prices cost, from the admin's own Stripe catalog. A field is
/// `null` when its price is not set or could not be read.
#[derive(Serialize, ToSchema, Clone, Debug, Default)]
pub struct BillingPrices {
    pub scheduler: Option<PlanPrice>,
    pub automation: Option<PlanPrice>,
    pub agency: Option<PlanPrice>,
    pub x100: Option<BillingMoney>,
    pub x500: Option<BillingMoney>,
}

#[derive(Serialize, ToSchema)]
pub struct Credits {
    /// Credits for posts to X.
    pub x: i64,
    /// Credits for AI calls that run on our key.
    pub ai: i64,
}
