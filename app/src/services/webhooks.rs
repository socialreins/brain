//! Outbound webhooks: one https URL per team, signed with HMAC-SHA256 (see
//! `socialreins_core::webhook`). A target's status change queues its event in
//! `webhook_deliveries` in the same statement (`with_event`), once per target, event and try (`next_try`); a tick
//! every minute sends due rows, batch after batch while there are any, retrying with backoff.
//! The URL must be public: names resolve through `PublicOnly` and reqwest connects to exactly
//! the checked addresses, with redirects off.
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, TransactionTrait, Value};
use chrono::{DateTime, Utc};
use reqwest::{header::CONTENT_TYPE, Url};
use socialreins_core::{token, webhook};
use uuid::Uuid;

use crate::state::AppState;

use crate::services::connectors::bluesky::{public, PublicOnly, NOT_PUBLIC};
use crate::services::in_flight;

pub const MAX_URL_CHARS: usize = 2000;
/// Characters of random secret after `whsec_`.
const SECRET_CHARS: usize = 48;
/// Wait before the next try, by tries made so far; after the last, it gives up.
const BACKOFF_MINUTES: [i32; 7] = [1, 5, 30, 120, 360, 720, 1440];
pub const MAX_ATTEMPTS: i32 = BACKOFF_MINUTES.len() as i32 + 1;
/// Deliveries sent at once; the next batch starts when all of them are answered.
const BATCH: usize = 50;
/// What one team gets of a batch after a round's first, so that a long queue reaches its
/// receiver no harder than one batch does.
const TEAM_SHARE: i64 = 10;
/// How long a round may start batches: with the last one's timeout it ends inside its minute.
const ROUND: Duration = Duration::from_secs(45);
/// A receiver that took longer than this to answer holds up the others (see `Tries`).
const SLOW: Duration = Duration::from_secs(2);
/// The longest a receiver's `Retry-After` holds its team's deliveries.
const HOLD_MAX: u64 = 3600;
const DELIVERY_LOCK: i64 = 0x0057_4542_484f_4f4b;

/// The HTTP client for webhooks.
#[derive(Clone)]
pub struct Webhooks {
    client: reqwest::Client,
    /// Tests only, never read from the environment: allows plain http and private address
    /// literals, for a receiver on 127.0.0.1. Names still resolve to public addresses only.
    pub allow_private: bool,
}

impl Default for Webhooks {
    fn default() -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(Arc::new(PublicOnly))
            .user_agent("SocialReins-Webhooks")
            .build()
            .expect("the webhook http client builds");
        Self {
            client,
            allow_private: false,
        }
    }
}

/// A new signing secret, `whsec_` and 48 hex characters.
pub fn new_secret() -> String {
    format!("whsec_{}", &token::new()[..SECRET_CHARS])
}

impl Webhooks {
    /// `https://`, at most 2000 characters, no credentials, and a host that is a name other
    /// than `localhost` or a public address. Checked when saved and again when sent.
    pub fn check_url(&self, raw: &str) -> Option<Url> {
        if raw.chars().count() > MAX_URL_CHARS {
            return None;
        }
        let url = Url::parse(raw).ok()?;
        public_url(&url, self.allow_private).then_some(url)
    }

    /// POSTs `body`, signed; what the receiver answered, or an error code: `blocked_address`,
    /// `timeout` or `unreachable`. The response body is never read.
    pub async fn send(
        &self,
        url: &str,
        secret: &str,
        event: &str,
        id: Uuid,
        body: String,
    ) -> Result<Reply, &'static str> {
        let url = self.check_url(url).ok_or("blocked_address")?;
        let signature = webhook::signature(secret, Utc::now().timestamp(), &body);
        let sent = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .header("SocialReins-Signature", signature)
            .header("SocialReins-Event", event)
            .header("SocialReins-Delivery", id.to_string())
            .body(body)
            .send()
            .await;
        match sent {
            Ok(res) => Ok(Reply::of(&res)),
            Err(e) => Err(error_code(&e)),
        }
    }
}

impl Webhooks {
    /// POSTs `body` to a Slack, Discord or Telegram channel's URL (`kind`), unsigned: only that
    /// platform's own hosts and the public-address rule of `send`. The receiver's status code, or an error
    /// code.
    pub async fn post_chat(
        &self,
        kind: &str,
        url: &str,
        body: String,
    ) -> Result<Reply, &'static str> {
        let url = self.check_url(url).ok_or("blocked_address")?;
        if !self.allow_private && !crate::services::chat::host_ok(kind, &url) {
            return Err("blocked_address");
        }
        let (url, body) = if kind == "telegram" {
            crate::services::chat::telegram_request(url, body)
        } else {
            (url, body)
        };
        let sent = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await;
        match sent {
            Ok(res) => Ok(Reply::of(&res)),
            Err(e) => Err(error_code(&e)),
        }
    }
}

/// What a receiver answered: the status, and `Retry-After` in seconds when it sent one.
#[derive(Clone, Copy, Debug)]
pub struct Reply {
    pub status: u16,
    pub retry_after: Option<u64>,
}

impl Reply {
    fn of(res: &reqwest::Response) -> Self {
        let wait = res.headers().get(reqwest::header::RETRY_AFTER);
        Self {
            status: res.status().as_u16(),
            retry_after: wait
                .and_then(|v| v.to_str().ok())
                .and_then(|v| retry_after(v, Utc::now())),
        }
    }
}

/// The seconds a `Retry-After` asks for, given as a number or as an HTTP date.
fn retry_after(value: &str, now: DateTime<Utc>) -> Option<u64> {
    let value = value.trim();
    if let Ok(secs) = value.parse::<f64>() {
        return (secs.is_finite() && secs >= 0.0).then(|| secs.ceil() as u64);
    }
    let at = DateTime::parse_from_rfc2822(value).ok()?;
    u64::try_from((at.to_utc() - now).num_seconds()).ok()
}

/// `https://`, no credentials, and a host that is a name other than `localhost` or a public
/// address. `allow_private` (tests only) also takes plain http and private address literals.
pub fn public_url(url: &Url, allow_private: bool) -> bool {
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if !url.username().is_empty() || url.password().is_some() || host.is_empty() {
        return false;
    }
    if allow_private {
        return matches!(url.scheme(), "https" | "http");
    }
    let ok_host = match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(ip) => public(ip),
        Err(_) => host != "localhost" && !host.ends_with(".localhost"),
    };
    url.scheme() == "https" && ok_host
}

fn error_code(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        return "timeout";
    }
    let mut cause: Option<&dyn std::error::Error> = Some(e);
    while let Some(c) = cause {
        if c.to_string() == NOT_PUBLIC {
            return "blocked_address";
        }
        cause = c.source();
    }
    "unreachable"
}

/// Minutes to wait after `attempts` failed tries; `None`: give up.
pub fn retry_in(attempts: i32) -> Option<i32> {
    let i = usize::try_from(attempts.checked_sub(1)?).ok()?;
    BACKOFF_MINUTES.get(i).copied()
}

/// Wraps `update`, an `UPDATE post_targets ... ` without `RETURNING`, so the same statement
/// queues `post.target.<new status>` for every changed target of a team with a webhook. The
/// result has one `post_id` row per changed target.
pub fn with_event(update: &str) -> String {
    format!(
        "WITH changed AS ({update} \
           RETURNING id, post_id, social_account_id, status, remote_url, error), \
         queued AS (INSERT INTO webhook_deliveries (id, team_id, target_id, event, payload) \
           SELECT c.did, w.team_id, c.id, 'post.target.' || c.status, jsonb_build_object( \
             'id', c.did, 'type', 'post.target.' || c.status, 'created_at', now(), \
             'data', jsonb_build_object('post_id', c.post_id, 'post_number', p.number, \
               'group_id', p.group_id, \
               'target_id', c.id, 'social_account_id', c.social_account_id, \
               'platform', p.platform, 'status', c.status, 'remote_url', c.remote_url, \
               'error', c.error)) \
           FROM (SELECT gen_random_uuid() AS did, * FROM changed) c \
           JOIN posts p ON p.id = c.post_id AND p.platform <> 'youtube' \
           JOIN team_webhooks w ON w.team_id = p.team_id \
           ON CONFLICT (target_id, event) DO NOTHING), \
         chat AS (INSERT INTO chat_deliveries (id, channel_id, event, dedupe_key, payload) \
           SELECT gen_random_uuid(), ch.id, e.name, c.id::text || ':' || c.status, \
             jsonb_build_object('event', e.name, 'team', t.name, \
               'code', COALESCE(t.slug, t.code), 'post_number', p.number, \
               'platform', p.platform, 'error', CASE WHEN ch.snippets THEN c.error END) \
           FROM changed c JOIN posts p ON p.id = c.post_id JOIN teams t ON t.id = p.team_id \
           CROSS JOIN LATERAL (SELECT CASE c.status WHEN 'failed' THEN 'post_failed' \
             WHEN 'published' THEN 'post_published' END AS name) e \
           JOIN chat_channels ch ON ch.team_id = p.team_id AND ch.dead_at IS NULL \
             AND e.name = ANY(ch.events) \
           ON CONFLICT (channel_id, dedupe_key) DO NOTHING) \
         SELECT post_id FROM changed"
    )
}

/// Lets the targets `ids`, about to be sent again, fire `publishing` and `failed` once more (and
/// tell the chat channels): `with_event` queues an event once per target, so the ones of the
/// last try that are settled go. One still waiting for its delivery stays, and stands for both.
pub async fn next_try(db: &impl ConnectionTrait, ids: &[Uuid]) -> Result<(), DbErr> {
    let settled = format!("(delivered_at IS NOT NULL OR attempts >= {MAX_ATTEMPTS})");
    db.execute_raw(sql(
        &format!(
            "WITH hooks AS (DELETE FROM webhook_deliveries WHERE target_id = ANY($1) \
               AND event IN ('post.target.publishing', 'post.target.failed') AND {settled}) \
             DELETE FROM chat_deliveries WHERE event = 'post_failed' AND {settled} \
               AND dedupe_key IN (SELECT t::text || ':failed' FROM unnest($1::uuid[]) t)"
        ),
        vec![ids.to_vec().into()],
    ))
    .await?;
    Ok(())
}

/// Delivered or given-up deliveries older than 30 days, for the hourly purge.
pub fn purge_sql() -> String {
    purge_table_sql("webhook_deliveries")
}

/// The same purge for `chat_deliveries`.
pub fn purge_chat_sql() -> String {
    purge_table_sql("chat_deliveries")
}

fn purge_table_sql(table: &str) -> String {
    format!(
        "DELETE FROM {table} WHERE created_at < now() - interval '30 days' \
         AND (delivered_at IS NOT NULL OR attempts >= {MAX_ATTEMPTS})"
    )
}

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// How the receiver of one team does in a round.
#[derive(Default)]
struct Tries {
    made: usize,
    failed: usize,
    /// More than half of its last batch failed: it broke down.
    broke: bool,
    /// It asked for less (429, `Retry-After`), held up the batch, or an outcome was not saved.
    stop: bool,
}

impl Tries {
    /// Its team waits for the next round. A rare failure is no reason: the delivery is tried
    /// again later anyway.
    fn rests(&self) -> bool {
        self.stop || self.broke || self.failed * 10 > self.made
    }
}

/// One delivery round: a batch of up to 50 due deliveries, then more of them, `TEAM_SHARE` a
/// team, until none is due or `ROUND` is over. Each outcome is recorded before the next batch
/// is read. Skips while another instance holds the lock.
pub async fn tick(app: &AppState) -> Result<(), DbErr> {
    app.within(tick_in_scope(app)).await
}

async fn tick_in_scope(app: &AppState) -> Result<(), DbErr> {
    let Some(_held) = in_flight::begin() else {
        return Ok(());
    };
    let started = Instant::now();
    let lock = app.db.begin().await?;
    let row = lock
        .query_one_raw(sql(
            "SELECT pg_try_advisory_xact_lock($1) AS ok",
            vec![DELIVERY_LOCK.into()],
        ))
        .await?;
    let locked: bool = match row {
        Some(r) => r.try_get("", "ok")?,
        None => false,
    };
    if !locked {
        return Ok(());
    }
    let mut teams = HashMap::new();
    let mut more = batch(app, &mut teams, BATCH as i64).await?;
    // Slack, Discord and Telegram alerts go out in the same round, under the same lock: once a
    // round, as a channel takes one message a minute.
    crate::services::chat::tick(app).await?;
    while more && started.elapsed() < ROUND && !in_flight::stopping() {
        // The lock went with its connection: another instance may be sending these by now.
        lock.execute_raw(sql("SELECT 1", vec![])).await?;
        more = batch(app, &mut teams, TEAM_SHARE).await?;
    }
    lock.commit().await
}

/// Sends one batch of due deliveries at once, up to `share` a team, and none of the teams whose
/// receiver rests; whether there were any.
async fn batch(
    app: &AppState,
    teams: &mut HashMap<Uuid, Tries>,
    share: i64,
) -> Result<bool, DbErr> {
    let resting: Vec<Uuid> = teams
        .iter()
        .filter(|(_, t)| t.rests())
        .map(|(id, _)| *id)
        .collect();
    let due = app
        .db
        .query_all_raw(sql(
            // The teams take turns, so one with many events, or a receiver that never answers,
            // does not hold up the others.
            "SELECT d.id, d.team_id, d.event, d.payload, d.attempts, w.url, w.secret \
             FROM (SELECT *, row_number() OVER (PARTITION BY team_id \
                 ORDER BY next_attempt_at, created_at, id) AS turn \
               FROM webhook_deliveries \
               WHERE delivered_at IS NULL AND attempts < $1 AND next_attempt_at <= now() \
                 AND team_id <> ALL($3)) d \
             JOIN team_webhooks w ON w.team_id = d.team_id \
             WHERE d.turn <= $4 \
             ORDER BY d.turn, d.next_attempt_at, d.created_at, d.id LIMIT $2",
            vec![
                MAX_ATTEMPTS.into(),
                (BATCH as i64).into(),
                resting.into(),
                share.into(),
            ],
        ))
        .await?;
    let any = !due.is_empty();
    let mut runs = Vec::new();
    for r in due {
        let id: Uuid = r.try_get("", "id")?;
        let team: Uuid = r.try_get("", "team_id")?;
        let event: String = r.try_get("", "event")?;
        let payload: serde_json::Value = r.try_get("", "payload")?;
        let attempts: i32 = r.try_get("", "attempts")?;
        let url: String = r.try_get("", "url")?;
        let sealed: Vec<u8> = r.try_get("", "secret")?;
        let app = app.clone();
        let run = crate::http::task::spawn(async move {
            let secret = app
                .cipher
                .decrypt(&sealed)
                .and_then(|b| String::from_utf8(b).ok());
            let began = Instant::now();
            let sent = match secret {
                Some(s) => {
                    let body = payload.to_string();
                    app.webhooks.send(&url, &s, &event, id, body).await
                }
                None => Err("secret_unreadable"),
            };
            let hold = match sent {
                Ok(r) if matches!(r.status, 429 | 503) => r.retry_after.unwrap_or(0),
                _ => 0,
            };
            let sent = sent.map(|r| r.status);
            let failed = !matches!(sent, Ok(code) if (200..300).contains(&code));
            let mut stop = sent == Ok(429) || began.elapsed() > SLOW;
            if let Err(e) = record(&app, "webhook_deliveries", id, attempts + 1, sent).await {
                tracing::error!(error = %e, delivery = %id, "webhook outcome not saved");
                // Still due: the next batch must not send it again at once.
                stop = true;
            }
            (failed, stop, hold)
        });
        runs.push((team, run));
    }
    // By team: the tries of this batch, those that failed, and the longest `Retry-After`.
    let mut tally: HashMap<Uuid, (usize, usize, u64)> = HashMap::new();
    for (team, run) in runs {
        let (failed, stop, hold) = run.await.unwrap_or((true, true, 0));
        let n = tally.entry(team).or_default();
        *n = (n.0 + 1, n.1 + usize::from(failed), n.2.max(hold));
        teams.entry(team).or_default().stop |= stop;
    }
    for (team, (made, failed, secs)) in tally {
        let tries = teams.entry(team).or_default();
        tries.made += made;
        tries.failed += failed;
        tries.broke = failed * 2 > made;
        if secs > 0 {
            // Events too old to be held are still due.
            tries.stop = true;
            if let Err(e) = hold(app, team, secs).await {
                tracing::error!(error = %e, %team, "webhook hold not saved");
            }
        }
    }
    Ok(any)
}

/// Leaves a receiver alone for the `secs` it asked for, `HOLD_MAX` at most: what waits for it is
/// due then, or later when its own backoff says so. Not what is over a day old: a receiver that
/// asks again and again would keep it from its tries, and so from being given up, for ever.
async fn hold(app: &AppState, team: Uuid, secs: u64) -> Result<(), DbErr> {
    let stmt = sql(
        "UPDATE webhook_deliveries SET next_attempt_at = \
           GREATEST(next_attempt_at, now() + make_interval(secs => $2)) \
         WHERE team_id = $1 AND delivered_at IS NULL AND attempts < $3 \
           AND created_at > now() - interval '1 day'",
        vec![
            team.into(),
            (secs.min(HOLD_MAX) as f64).into(),
            MAX_ATTEMPTS.into(),
        ],
    );
    app.db.execute_raw(stmt).await.map(|_| ())
}

/// Saves one try of a delivery in `table` (`webhook_deliveries` or `chat_deliveries`):
/// delivered on a 2xx, else the next try after the backoff, or none.
pub(crate) async fn record(
    app: &AppState,
    table: &str,
    id: Uuid,
    attempts: i32,
    sent: Result<u16, &'static str>,
) -> Result<(), DbErr> {
    let (delivered, status, error) = match sent {
        Ok(code) if (200..300).contains(&code) => (true, Some(i32::from(code)), None),
        Ok(code) => (false, Some(i32::from(code)), Some("http_status")),
        Err(code) => (false, None, Some(code)),
    };
    let retry = if delivered { None } else { retry_in(attempts) };
    if !delivered {
        tracing::warn!(delivery = %id, table, attempts, status, error, "webhook delivery failed");
    }
    let stmt = sql(
        &format!(
            "UPDATE {table} SET attempts = $2, last_status = $3, last_error = $4, \
             delivered_at = CASE WHEN $5 THEN now() END, \
             next_attempt_at = CASE WHEN $6::int IS NULL THEN next_attempt_at \
               ELSE now() + make_interval(mins => $6::int) END \
             WHERE id = $1"
        ),
        vec![
            id.into(),
            attempts.into(),
            status.into(),
            error.map(str::to_owned).into(),
            delivered.into(),
            retry.into(),
        ],
    );
    app.db.execute_raw(stmt).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_must_be_public_https() {
        let w = Webhooks::default();
        for ok in [
            "https://example.com/hook",
            "https://hooks.example.com:8443/a?b=c",
            "https://8.8.8.8/x",
            "https://[2606:4700::1111]/x",
        ] {
            assert!(w.check_url(ok).is_some(), "{ok}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_CHARS));
        for bad in [
            "http://example.com/hook",
            "https://user:pw@example.com/",
            "https://user@example.com/",
            "https://localhost/x",
            "https://LOCALHOST./x",
            "https://api.localhost/x",
            "https://127.0.0.1/x",
            "https://10.0.0.1/x",
            "https://192.168.0.10/x",
            "https://169.254.169.254/latest",
            "https://100.64.0.1/x",
            "https://0.0.0.0/x",
            "https://224.0.0.1/x",
            "https://[::1]/x",
            "https://[fd00::1]/x",
            "https://[fe80::1]/x",
            "https://[::ffff:10.0.0.1]/x",
            "https://2130706433/x",
            "https://0x7f.1/x",
            "ftp://example.com/",
            "not a url",
            long.as_str(),
        ] {
            assert!(w.check_url(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn private_literals_need_the_test_flag() {
        let mut w = Webhooks::default();
        assert!(w.check_url("http://127.0.0.1:9/x").is_none());
        w.allow_private = true;
        assert!(w.check_url("http://127.0.0.1:9/x").is_some());
        assert!(w.check_url("http://u:p@127.0.0.1:9/x").is_none());
    }

    #[test]
    fn retries_back_off_then_give_up() {
        let waits: Vec<_> = (1..=MAX_ATTEMPTS).map(retry_in).collect();
        assert_eq!(
            waits,
            [1, 5, 30, 120, 360, 720, 1440]
                .map(Some)
                .into_iter()
                .chain([None])
                .collect::<Vec<_>>()
        );
        assert_eq!(retry_in(0), None);
    }

    #[test]
    fn retry_after_is_seconds_or_a_date() {
        let now = DateTime::parse_from_rfc3339("2026-12-31T10:00:00Z")
            .unwrap()
            .to_utc();
        for (value, secs) in [
            ("120", Some(120)),
            (" 0.2 ", Some(1)),
            ("Thu, 31 Dec 2026 10:02:00 GMT", Some(120)),
            ("Thu, 31 Dec 2026 09:00:00 GMT", None),
            ("-5", None),
            ("inf", None),
            ("soon", None),
        ] {
            assert_eq!(retry_after(value, now), secs, "{value}");
        }
    }

    #[test]
    fn secrets_look_like_whsec() {
        let (a, b) = (new_secret(), new_secret());
        assert!(a.starts_with("whsec_") && a.len() == 6 + SECRET_CHARS);
        assert_ne!(a, b);
    }

    #[tokio::test]
    async fn names_resolving_to_private_addresses_are_blocked() {
        use reqwest::dns::Resolve;
        // `localhost` resolves without a network; `check_url` refuses it by name as well.
        let found = PublicOnly.resolve("localhost".parse().unwrap()).await;
        let err = found.err().expect("loopback is refused");
        assert_eq!(err.to_string(), NOT_PUBLIC);
    }
}
