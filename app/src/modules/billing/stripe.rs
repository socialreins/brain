//! Stripe for Cloud billing: checkout and customer portal sessions, and the webhook signature.
//! Nothing here runs unless the `STRIPE_*` settings are set. The plan and what it allows
//! stay in brain (`billing`); Stripe only holds the money, and tells brain through the webhook
//! (`modules::billing::checkout`).
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

pub const DEFAULT_API_URL: &str = "https://api.stripe.com";
/// How far a webhook's timestamp may be from now, the same as Stripe's own libraries.
pub const TOLERANCE_SECONDS: i64 = 300;
/// Pages of 100 read when listing subscriptions (`Stripe::subscriptions`).
const LIST_PAGES: usize = 20;
/// X credit packs: `(pack id, credits)`, one-time, never expire.
pub const PACKS: [(&str, i64); 2] = [("x100", 100), ("x500", 500)];
/// How long a price amount read from Stripe is reused before reading again.
const PRICE_CACHE: Duration = Duration::from_secs(300);
/// How long an empty read (Stripe down or refused) waits before trying again.
const PRICE_RETRY: Duration = Duration::from_secs(30);
/// How long one price read may take, so a slow Stripe never holds up the billing page.
const PRICE_TIMEOUT: Duration = Duration::from_secs(3);

/// A Stripe price's amount in its smallest currency unit (cents for USD) and lowercase code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PriceInfo {
    pub amount: i64,
    pub currency: String,
}

/// A plan's monthly and yearly prices, both only when both could be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PricePair {
    pub month: PriceInfo,
    pub year: PriceInfo,
}

/// What the configured Stripe prices cost, so the billing page shows an admin's own prices
/// instead of fixed numbers. A field is `None` when its price is not set or could not be read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShelfPrices {
    pub scheduler: Option<PricePair>,
    pub automation: Option<PricePair>,
    pub agency: Option<PricePair>,
    pub x100: Option<PriceInfo>,
    pub x500: Option<PriceInfo>,
}

impl ShelfPrices {
    pub fn is_empty(&self) -> bool {
        self.scheduler.is_none()
            && self.automation.is_none()
            && self.agency.is_none()
            && self.x100.is_none()
            && self.x500.is_none()
    }
}

/// `STRIPE_SECRET_KEY`, `STRIPE_WEBHOOK_SECRET` and a monthly and a yearly price per plan. No
/// `Debug`: it holds the keys.
#[derive(Clone)]
pub struct Stripe {
    secret: Option<String>,
    webhook_secret: Option<String>,
    /// `(plan id, interval, Stripe price id)`, the interval `month` or `year`.
    prices: Vec<(String, String, String)>,
    /// `(pack id, Stripe price id)` of the X credit packs.
    packs: Vec<(String, String)>,
    /// Tests point this at a mock.
    pub api_url: String,
    client: reqwest::Client,
    /// Price amounts read from Stripe, kept briefly so a billing page load is one read.
    price_cache: Arc<Mutex<Option<(Instant, Duration, ShelfPrices)>>>,
}

/// Why a call to Stripe failed: the HTTP status and Stripe's error code, never a key or a body.
#[derive(Debug)]
pub struct StripeError(pub Option<u16>, pub String);

impl Stripe {
    /// A key that is not `sk_` or `rk_`, a webhook secret that is not `whsec_` or a price that
    /// is not `price_` fails at start, so a pasted wrong value does not wait for the first sale.
    pub fn new(
        secret: Option<String>,
        webhook_secret: Option<String>,
        prices: [(&str, &str, Option<String>); 4],
        packs: [(&str, Option<String>); 2],
    ) -> Result<Self, &'static str> {
        let shaped = |v: &Option<String>, prefixes: &[&str]| {
            v.as_deref()
                .is_none_or(|s| prefixes.iter().any(|p| s.starts_with(p)))
        };
        if !shaped(&secret, &["sk_", "rk_"]) {
            return Err("STRIPE_SECRET_KEY: not a Stripe secret key");
        }
        if !shaped(&webhook_secret, &["whsec_"]) {
            return Err("STRIPE_WEBHOOK_SECRET: not a Stripe signing secret (whsec_...)");
        }
        let mut have: Vec<(String, String, String)> = Vec::new();
        for (plan, interval, price) in prices {
            if !shaped(&price, &["price_"]) {
                return Err("STRIPE_PRICE_*: not a Stripe price id (price_...)");
            }
            if let Some(p) = price {
                if have.iter().any(|(_, _, q)| *q == p) {
                    return Err("STRIPE_PRICE_*: two plans or intervals have the same price");
                }
                have.push((plan.to_owned(), interval.to_owned(), p));
            }
        }
        let mut sold: Vec<(String, String)> = Vec::new();
        for (pack, price) in packs {
            if !shaped(&price, &["price_"]) {
                return Err("STRIPE_PRICE_X*: not a Stripe price id (price_...)");
            }
            if let Some(p) = price {
                if have.iter().any(|(_, _, q)| *q == p) || sold.iter().any(|(_, q)| *q == p) {
                    return Err(
                        "STRIPE_PRICE_*: two plans, intervals or packs have the same price",
                    );
                }
                sold.push((pack.to_owned(), p));
            }
        }
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| "the Stripe HTTP client could not be built")?;
        Ok(Self {
            secret,
            webhook_secret,
            prices: have,
            packs: sold,
            api_url: DEFAULT_API_URL.into(),
            client,
            price_cache: Arc::new(Mutex::new(None)),
        })
    }

    /// The Agency plan's prices, which are optional: both or neither. Until they are
    /// set the plan is not offered, so checkout of the other two plans is never held up by it.
    pub fn with_agency(
        mut self,
        monthly: Option<String>,
        yearly: Option<String>,
    ) -> Result<Self, &'static str> {
        let (monthly, yearly) = match (monthly, yearly) {
            (None, None) => return Ok(self),
            (Some(m), Some(y)) => (m, y),
            _ => return Err("STRIPE_PRICE_AGENCY and STRIPE_PRICE_AGENCY_YEARLY go together"),
        };
        if !monthly.starts_with("price_") || !yearly.starts_with("price_") {
            return Err("STRIPE_PRICE_AGENCY*: not a Stripe price id (price_...)");
        }
        let taken = |p: &str| {
            self.prices.iter().any(|(_, _, q)| q == p) || self.packs.iter().any(|(_, q)| q == p)
        };
        if monthly == yearly || taken(&monthly) || taken(&yearly) {
            return Err("STRIPE_PRICE_*: two plans, intervals or packs have the same price");
        }
        self.prices.push(("agency".into(), "month".into(), monthly));
        self.prices.push(("agency".into(), "year".into(), yearly));
        Ok(self)
    }

    /// Whether sessions can be made: the key and both prices of the Scheduler and Automation plans.
    pub fn configured(&self) -> bool {
        self.secret.is_some()
            && ["scheduler", "automation"]
                .iter()
                .all(|p| self.price_of(p, "month").is_some() && self.price_of(p, "year").is_some())
    }

    /// The plans a team can buy now: those with a monthly and a yearly price, cheapest first.
    pub fn offers(&self) -> Vec<&'static str> {
        if !self.configured() {
            return Vec::new();
        }
        ["scheduler", "automation", "agency"]
            .into_iter()
            .filter(|p| self.price_of(p, "month").is_some() && self.price_of(p, "year").is_some())
            .collect()
    }

    /// Whether subscriptions can be read: the key alone.
    pub fn can_read(&self) -> bool {
        self.secret.is_some()
    }

    /// Reads one Stripe price's amount and currency for the billing display. Missing
    /// `unit_amount` (a tiered, metered or missing price) is `None`.
    async fn read_price_amount(&self, price: &str) -> Option<PriceInfo> {
        let key = self.secret.as_deref()?;
        if !id_shaped(price, "price_") {
            return None;
        }
        let url = format!("{}/v1/prices/{price}", self.api_url);
        let call = self.client.get(url).basic_auth(key, None::<&str>).send();
        let res = tokio::time::timeout(PRICE_TIMEOUT, call).await.ok()?.ok()?;
        if !res.status().is_success() {
            return None;
        }
        let body: Value = res.json().await.ok()?;
        let amount = body["unit_amount"].as_i64()?;
        let currency = body["currency"].as_str()?.to_ascii_lowercase();
        Some(PriceInfo { amount, currency })
    }

    /// The configured plans' and credit packs' amounts, in parallel, cached briefly. Empty
    /// fields when Stripe is not configured, a price is missing, or Stripe cannot be read.
    pub async fn shelf_prices(&self) -> ShelfPrices {
        if self.secret.is_none() {
            return ShelfPrices::default();
        }
        if let Ok(cache) = self.price_cache.lock() {
            if let Some((at, ttl, shelf)) = cache.as_ref() {
                if at.elapsed() < *ttl {
                    return shelf.clone();
                }
            }
        }
        let spec: [(&str, &str, Option<&str>); 8] = [
            ("scheduler", "month", self.price_of("scheduler", "month")),
            ("scheduler", "year", self.price_of("scheduler", "year")),
            ("automation", "month", self.price_of("automation", "month")),
            ("automation", "year", self.price_of("automation", "year")),
            ("agency", "month", self.price_of("agency", "month")),
            ("agency", "year", self.price_of("agency", "year")),
            ("x100", "", self.pack_price("x100")),
            ("x500", "", self.pack_price("x500")),
        ];
        let wanted: Vec<(usize, &str)> = spec
            .iter()
            .enumerate()
            .filter_map(|(i, (_, _, id))| id.map(|id| (i, id)))
            .collect();
        let reads = wanted.iter().map(|(_, id)| self.read_price_amount(id));
        let found = futures_util::future::join_all(reads).await;
        let mut values: Vec<Option<PriceInfo>> = spec.iter().map(|_| None).collect();
        for ((i, _), value) in wanted.into_iter().zip(found) {
            values[i] = value;
        }
        let at = |plan: &str, interval: &str| -> Option<PriceInfo> {
            let i = spec
                .iter()
                .position(|(p, iv, _)| *p == plan && *iv == interval)?;
            values[i].clone()
        };
        let pair = |plan: &str| match (at(plan, "month"), at(plan, "year")) {
            (Some(month), Some(year)) => Some(PricePair { month, year }),
            _ => None,
        };
        let shelf = ShelfPrices {
            scheduler: pair("scheduler"),
            automation: pair("automation"),
            agency: pair("agency"),
            x100: at("x100", ""),
            x500: at("x500", ""),
        };
        let ttl = if shelf.is_empty() {
            PRICE_RETRY
        } else {
            PRICE_CACHE
        };
        if let Ok(mut cache) = self.price_cache.lock() {
            *cache = Some((Instant::now(), ttl, shelf.clone()));
        }
        shelf
    }

    /// Whether credit packs can be sold: the key and both pack prices.
    pub fn packs_on(&self) -> bool {
        self.secret.is_some() && self.packs.len() == PACKS.len()
    }

    pub fn pack_price(&self, pack: &str) -> Option<&str> {
        self.packs
            .iter()
            .find(|(p, _)| p == pack)
            .map(|(_, price)| price.as_str())
    }

    /// Whether the webhook can be checked.
    pub fn webhook_on(&self) -> bool {
        self.webhook_secret.is_some()
    }

    pub fn price_of(&self, plan: &str, interval: &str) -> Option<&str> {
        self.prices
            .iter()
            .find(|(p, i, _)| p == plan && i == interval)
            .map(|(_, _, price)| price.as_str())
    }

    /// The plan a price (monthly or yearly) belongs to.
    pub fn plan_of(&self, price: &str) -> Option<&str> {
        self.prices
            .iter()
            .find(|(_, _, p)| p == price)
            .map(|(plan, _, _)| plan.as_str())
    }

    /// Whether `header` (`Stripe-Signature`) signs the raw `body` at a time within the
    /// tolerance. Never true without a signing secret.
    pub fn signed(&self, body: &[u8], header: &str, now: i64) -> bool {
        self.webhook_secret.as_deref().is_some_and(|secret| {
            socialreins_core::webhook::verify_timestamped(
                secret,
                body,
                header,
                now,
                TOLERANCE_SECONDS,
            )
        })
    }

    async fn post(&self, path: &str, form: &[(String, String)]) -> Result<Value, StripeError> {
        self.call(reqwest::Method::POST, path, form, None).await
    }

    /// `idempotency`: Stripe's `Idempotency-Key`, so the same call made twice (a double click, a
    /// retry) answers the first one's result instead of making a second thing.
    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        form: &[(String, String)],
        idempotency: Option<&str>,
    ) -> Result<Value, StripeError> {
        let key = self
            .secret
            .as_deref()
            .ok_or_else(|| StripeError(None, "not_configured".into()))?;
        let mut req = self
            .client
            .request(method.clone(), format!("{}{path}", self.api_url))
            .basic_auth(key, None::<&str>);
        // A read puts its filters in the query, a write sends a form.
        req = if method == reqwest::Method::GET {
            req.query(form)
        } else {
            req.form(form)
        };
        if let Some(k) = idempotency {
            req = req.header("Idempotency-Key", k);
        }
        let res = req
            .send()
            .await
            .map_err(|_| StripeError(None, "unreachable".into()))?;
        let status = res.status();
        let body: Value = res.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        let code = body["error"]["code"]
            .as_str()
            .or(body["error"]["type"].as_str())
            .unwrap_or("error");
        Err(StripeError(
            Some(status.as_u16()),
            code.chars().take(60).collect(),
        ))
    }

    /// Every subscription Stripe still holds (the ended ones are left out by Stripe: `active`,
    /// `trialing`, `past_due`, `unpaid`, `paused`, `incomplete`), at most `LIST_PAGES` pages of
    /// 100. Read only.
    pub async fn subscriptions(&self) -> Result<Vec<Value>, StripeError> {
        let mut out: Vec<Value> = Vec::new();
        for _ in 0..LIST_PAGES {
            let mut query = vec![("limit".to_owned(), "100".to_owned())];
            if let Some(last) = out.last().and_then(|s| s["id"].as_str()) {
                query.push(("starting_after".to_owned(), last.to_owned()));
            }
            let page = self
                .call(reqwest::Method::GET, "/v1/subscriptions", &query, None)
                .await?;
            let data = page["data"].as_array().cloned().unwrap_or_default();
            out.extend(data);
            if page["has_more"].as_bool() != Some(true) {
                return Ok(out);
            }
        }
        // shortcut: more than LIST_PAGES x 100 live subscriptions are not all read; raise it then.
        Err(StripeError(None, "too_many".into()))
    }

    /// The change a subscription holds for later: the price its next phase moves to and when it
    /// starts, as a downgrade or a switch to monthly the portal held to the period end. `None`
    /// when there is no schedule or no phase ahead of `now`. Read only, one GET.
    pub async fn scheduled_change(
        &self,
        subscription: &str,
        now: i64,
    ) -> Result<Option<(String, i64)>, StripeError> {
        let sub = self
            .call(
                reqwest::Method::GET,
                &format!("/v1/subscriptions/{subscription}"),
                &[("expand[]".to_owned(), "schedule".to_owned())],
                None,
            )
            .await?;
        Ok(next_phase(&sub["schedule"], now))
    }

    /// The card fingerprint of the payment method a subscription charges (`card.fingerprint`):
    /// one token per card across customers, so a trial can be limited per card as well as per
    /// person. Read only, at most two GETs: the subscription's default payment method (expanded),
    /// else the customer's `invoice_settings` default. `None` when no card was collected. The
    /// fingerprint is never logged; `trial_uses.card_hash` keeps its SHA-256.
    pub async fn card_fingerprint(
        &self,
        subscription: &str,
    ) -> Result<Option<String>, StripeError> {
        if !id_shaped(subscription, "sub_") {
            return Err(StripeError(None, "invalid_id".into()));
        }
        let query = [("expand[0]".to_owned(), "default_payment_method".to_owned())];
        let sub = self
            .call(
                reqwest::Method::GET,
                &format!("/v1/subscriptions/{subscription}"),
                &query,
                None,
            )
            .await?;
        if let Some(card) = card_of(&sub["default_payment_method"]) {
            return Ok(Some(card));
        }
        let Some(customer) = sub["customer"].as_str().filter(|c| id_shaped(c, "cus_")) else {
            return Ok(None);
        };
        let query = [(
            "expand[0]".to_owned(),
            "invoice_settings.default_payment_method".to_owned(),
        )];
        let customer = self
            .call(
                reqwest::Method::GET,
                &format!("/v1/customers/{customer}"),
                &query,
                None,
            )
            .await?;
        Ok(card_of(
            &customer["invoice_settings"]["default_payment_method"],
        ))
    }

    /// A Checkout Session: the URL to send the customer to. Called twice with the same `key`
    /// (and form) within Stripe's 24 hours it answers the same session, so two clicks start one
    /// checkout, not two.
    pub async fn checkout(
        &self,
        form: &[(String, String)],
        key: &str,
    ) -> Result<String, StripeError> {
        let session = self
            .call(
                reqwest::Method::POST,
                "/v1/checkout/sessions",
                form,
                Some(key),
            )
            .await?;
        session["url"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| StripeError(None, "no_url".into()))
    }

    /// Cancels a subscription at once, for a second live one a team started by mistake. `id` is
    /// a Stripe id (letters, digits and `_`), so it cannot add to the path.
    pub async fn cancel(&self, id: &str) -> Result<(), StripeError> {
        if !id_shaped(id, "sub_") {
            return Err(StripeError(None, "invalid_id".into()));
        }
        self.call(
            reqwest::Method::DELETE,
            &format!("/v1/subscriptions/{id}"),
            &[],
            None,
        )
        .await
        .map(|_| ())
    }

    /// A Billing Portal session for `customer`: where they manage the card, switch plan and
    /// cancel. It uses our own portal configuration (`portal_configuration`), so an upgrade is
    /// charged now for the time left and a downgrade waits for the period end. Should that
    /// configuration not be made, the account's default portal opens instead, never an error.
    pub async fn portal(&self, customer: &str, return_url: &str) -> Result<String, StripeError> {
        let mut form = vec![
            ("customer".to_owned(), customer.to_owned()),
            ("return_url".to_owned(), return_url.to_owned()),
        ];
        match self.portal_configuration().await {
            Ok(id) => form.push(("configuration".to_owned(), id)),
            Err(e) => {
                tracing::warn!(status = ?e.0, code = %e.1, "stripe portal configuration failed");
            }
        }
        self.post("/v1/billing_portal/sessions", &form).await?["url"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| StripeError(None, "no_url".into()))
    }

    /// The id of the portal configuration for the plans sold now, found by its tag (the sorted
    /// plan prices, in `metadata`) or made when there is none, so a new price makes a new one and
    /// nothing is kept in brain. Switching up is prorated and invoiced at once,
    /// switching down or to a shorter interval waits for the end of the paid period, and
    /// cancelling ends at the period end.
    async fn portal_configuration(&self) -> Result<String, StripeError> {
        let mut prices: Vec<&str> = self.prices.iter().map(|(_, _, p)| p.as_str()).collect();
        prices.sort_unstable();
        let tag = prices.join(",");
        let query = [
            ("active".to_owned(), "true".to_owned()),
            ("limit".to_owned(), "100".to_owned()),
        ];
        let found = self
            .call(
                reqwest::Method::GET,
                "/v1/billing_portal/configurations",
                &query,
                None,
            )
            .await?;
        let existing = found["data"].as_array().and_then(|list| {
            list.iter()
                .find(|c| c["metadata"]["socialreins"].as_str() == Some(tag.as_str()))
                .and_then(|c| c["id"].as_str())
        });
        if let Some(id) = existing {
            return Ok(id.to_owned());
        }
        // Stripe wants each product with the prices of it that may be switched between.
        let mut products: Vec<(String, Vec<String>)> = Vec::new();
        for price in &prices {
            if !id_shaped(price, "price_") {
                return Err(StripeError(None, "invalid_id".into()));
            }
            let read = self
                .call(
                    reqwest::Method::GET,
                    &format!("/v1/prices/{price}"),
                    &[],
                    None,
                )
                .await?;
            let product = read["product"]
                .as_str()
                .ok_or_else(|| StripeError(None, "no_product".into()))?;
            match products.iter_mut().find(|(p, _)| p == product) {
                Some((_, list)) => list.push((*price).to_owned()),
                None => products.push((product.to_owned(), vec![(*price).to_owned()])),
            }
        }
        let made = self
            .post(
                "/v1/billing_portal/configurations",
                &portal_form(&tag, &products),
            )
            .await?;
        made["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| StripeError(None, "no_id".into()))
    }
}

/// The price and start of the first phase of a subscription schedule that begins after `now`.
/// A schedule that is only an id (not expanded) or has no phase ahead answers `None`.
fn next_phase(schedule: &Value, now: i64) -> Option<(String, i64)> {
    schedule["phases"]
        .as_array()?
        .iter()
        .filter_map(|phase| {
            let start = phase["start_date"].as_i64().filter(|s| *s > now)?;
            let price = &phase["items"][0]["price"];
            let id = price.as_str().or_else(|| price["id"].as_str())?;
            Some((id.to_owned(), start))
        })
        .min_by_key(|(_, start)| *start)
}

/// The form for the portal configuration of `tag`: `products` are `(product, its prices)`.
fn portal_form(tag: &str, products: &[(String, Vec<String>)]) -> Vec<(String, String)> {
    let mut form: Vec<(String, String)> = [
        ("name", "SocialReins plans".to_owned()),
        ("metadata[socialreins]", tag.to_owned()),
        ("features[invoice_history][enabled]", "true".into()),
        ("features[payment_method_update][enabled]", "true".into()),
        ("features[customer_update][enabled]", "true".into()),
        (
            "features[customer_update][allowed_updates][0]",
            "email".into(),
        ),
        (
            "features[customer_update][allowed_updates][1]",
            "address".into(),
        ),
        (
            "features[customer_update][allowed_updates][2]",
            "tax_id".into(),
        ),
        ("features[subscription_cancel][enabled]", "true".into()),
        (
            "features[subscription_cancel][mode]",
            "at_period_end".into(),
        ),
        (
            "features[subscription_cancel][proration_behavior]",
            "none".into(),
        ),
        ("features[subscription_update][enabled]", "true".into()),
        (
            "features[subscription_update][default_allowed_updates][0]",
            "price".into(),
        ),
        (
            "features[subscription_update][proration_behavior]",
            "always_invoice".into(),
        ),
        (
            "features[subscription_update][schedule_at_period_end][conditions][0][type]",
            "decreasing_item_amount".into(),
        ),
        (
            "features[subscription_update][schedule_at_period_end][conditions][1][type]",
            "shortening_interval".into(),
        ),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    for (i, (product, prices)) in products.iter().enumerate() {
        form.push((
            format!("features[subscription_update][products][{i}][product]"),
            product.clone(),
        ));
        for (j, price) in prices.iter().enumerate() {
            form.push((
                format!("features[subscription_update][products][{i}][prices][{j}]"),
                price.clone(),
            ));
        }
    }
    form
}

/// Whether a Stripe id has `prefix` and only the characters Stripe uses (`sub_...`, `cus_...`),
/// so it cannot add to a URL path.
fn id_shaped(id: &str, prefix: &str) -> bool {
    id.len() > prefix.len()
        && id.starts_with(prefix)
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The card fingerprint of an expanded payment method, if it is a card.
fn card_of(payment_method: &Value) -> Option<String> {
    payment_method["card"]["fingerprint"]
        .as_str()
        .filter(|fingerprint| !fingerprint.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::{next_phase, Stripe};

    #[test]
    fn the_next_phase_is_the_first_one_that_starts_later() {
        let schedule = serde_json::json!({"phases": [
            {"start_date": 100, "items": [{"price": "price_a"}]},
            {"start_date": 300, "items": [{"price": {"id": "price_s"}}]},
            {"start_date": 500, "items": [{"price": "price_later"}]},
        ]});
        assert_eq!(next_phase(&schedule, 200), Some(("price_s".into(), 300)));
        assert_eq!(next_phase(&schedule, 50), Some(("price_a".into(), 100)));
        assert_eq!(next_phase(&schedule, 500), None);
        // Not expanded, released or missing: nothing is held.
        assert_eq!(next_phase(&serde_json::json!("sub_sched_1"), 0), None);
        assert_eq!(next_phase(&serde_json::Value::Null, 0), None);
    }

    fn stripe() -> Stripe {
        Stripe::new(
            Some("sk_test_1".into()),
            Some("whsec_1".into()),
            [
                ("scheduler", "month", Some("price_s".into())),
                ("automation", "month", Some("price_a".into())),
                ("scheduler", "year", Some("price_sy".into())),
                ("automation", "year", Some("price_ay".into())),
            ],
            [
                ("x100", Some("price_p1".into())),
                ("x500", Some("price_p5".into())),
            ],
        )
        .unwrap()
    }

    #[test]
    fn the_portal_prorates_upgrades_and_holds_downgrades_to_the_period_end() {
        let form = super::portal_form(
            "price_a,price_s",
            &[("prod_1".into(), vec!["price_a".into(), "price_s".into()])],
        );
        let get = |k: &str| form.iter().find(|(f, _)| f == k).map(|(_, v)| v.as_str());
        assert_eq!(get("metadata[socialreins]"), Some("price_a,price_s"));
        assert_eq!(
            get("features[subscription_update][proration_behavior]"),
            Some("always_invoice")
        );
        assert_eq!(
            get("features[subscription_update][schedule_at_period_end][conditions][0][type]"),
            Some("decreasing_item_amount")
        );
        assert_eq!(
            get("features[subscription_update][schedule_at_period_end][conditions][1][type]"),
            Some("shortening_interval")
        );
        assert_eq!(
            get("features[subscription_cancel][mode]"),
            Some("at_period_end")
        );
        assert_eq!(
            get("features[subscription_update][products][0][prices][1]"),
            Some("price_s")
        );
    }

    #[test]
    fn agency_is_offered_only_with_both_prices_and_never_holds_up_the_others() {
        let s = stripe();
        assert_eq!(s.offers(), vec!["scheduler", "automation"]);
        let both = |m: Option<&str>, y: Option<&str>| {
            stripe().with_agency(m.map(Into::into), y.map(Into::into))
        };
        let on = both(Some("price_g"), Some("price_gy")).unwrap();
        assert!(on.configured());
        assert_eq!(on.offers(), vec!["scheduler", "automation", "agency"]);
        assert_eq!(on.price_of("agency", "year"), Some("price_gy"));
        assert_eq!(on.plan_of("price_g"), Some("agency"));
        assert_eq!(both(None, None).unwrap().offers().len(), 2);
        assert!(both(Some("price_g"), None).is_err());
        assert!(both(Some("prod_g"), Some("price_gy")).is_err());
        assert!(both(Some("price_g"), Some("price_g")).is_err());
        assert!(both(Some("price_a"), Some("price_gy")).is_err());
        assert!(both(Some("price_p1"), Some("price_gy")).is_err());
        let none = Stripe::new(
            Some("sk_test_1".into()),
            None,
            [
                ("scheduler", "month", None),
                ("automation", "month", None),
                ("scheduler", "year", None),
                ("automation", "year", None),
            ],
            [("x100", None), ("x500", None)],
        )
        .unwrap();
        assert!(none.offers().is_empty());
    }

    #[test]
    fn prices_map_both_ways_and_values_are_shape_checked() {
        let s = stripe();
        assert!(s.configured() && s.webhook_on());
        assert_eq!(s.price_of("automation", "month"), Some("price_a"));
        assert_eq!(s.price_of("automation", "year"), Some("price_ay"));
        assert_eq!(s.price_of("automation", "week"), None);
        assert_eq!(s.plan_of("price_s"), Some("scheduler"));
        assert_eq!(s.plan_of("price_sy"), Some("scheduler"));
        assert_eq!(s.plan_of("price_x"), None);
        assert!(s.packs_on());
        assert_eq!(s.pack_price("x500"), Some("price_p5"));
        assert_eq!(s.pack_price("x1"), None);
        let nopacks = || [("x100", None), ("x500", None)];
        let none = || {
            [
                ("scheduler", "month", None),
                ("automation", "month", None),
                ("scheduler", "year", None),
                ("automation", "year", None),
            ]
        };
        assert!(!Stripe::new(None, None, none(), nopacks())
            .unwrap()
            .configured());
        let mut monthly_only = none();
        monthly_only[0].2 = Some("price_1".into());
        monthly_only[1].2 = Some("price_2".into());
        let half = Stripe::new(Some("sk_test_1".into()), None, monthly_only, nopacks()).unwrap();
        assert!(!half.configured());
        let mut same = none();
        same[0].2 = Some("price_1".into());
        same[3].2 = Some("price_1".into());
        assert!(Stripe::new(None, None, same, nopacks()).is_err());
        assert!(Stripe::new(Some("nope".into()), None, none(), nopacks()).is_err());
        assert!(Stripe::new(None, Some("sk_test_x".into()), none(), nopacks()).is_err());
        let mut bad = none();
        bad[0].2 = Some("prod_1".into());
        assert!(Stripe::new(None, None, bad, nopacks()).is_err());
        let mut taken = none();
        taken[0].2 = Some("price_1".into());
        assert!(Stripe::new(
            None,
            None,
            taken,
            [("x100", Some("price_1".into())), ("x500", None)]
        )
        .is_err());
    }
}
