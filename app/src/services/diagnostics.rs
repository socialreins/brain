//! "Check my setup": the checks behind `POST /v1/admin/diagnostics` (decision 0050, the audit's gap
//! O4). Each check is a pure function from what was found to a `SetupCheck`, so each is tested with a
//! passing and a failing finding; `run` gathers the findings (database, storage, a call to the
//! public address, the settings) in parallel, each with a time limit and on a task of its own, so
//! one that fails or hangs never fails the report.
//!
//! Nothing here returns a secret or an environment value: a failed probe is reported as one of a
//! few fixed phrases (`Failure`), never as the error text, and the addresses shown are only the
//! scheme, host and port of `BRAIN_URL`, `WEB_URL` and the browser's own address.
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, FixedOffset, Utc};
use socialreins_core::crypto::Cipher;
use webauthn_rs::prelude::Url;

use crate::config::urls;
use crate::console::ticks::{self, Round};
use crate::database::{ConnectionTrait, DbBackend, Statement};
use crate::http::resources::admin::{
    Diagnostics, LoopTick, Running, SetupCheck, SetupCheckStatus as Status,
};
use crate::mail::operator_digest::Backup;
use crate::state::AppState;

/// Where the public address is called, and the header that carries the signed value.
pub const SELF_CHECK_PATH: &str = "/webhooks/self-check";
pub const SELF_CHECK_HEADER: &str = "x-self-check";

/// How long each probe may take. The slowest, storage, bounds the whole report.
const DATABASE_WAIT: Duration = Duration::from_secs(3);
const STORAGE_WAIT: Duration = Duration::from_secs(10);
const CALL_WAIT: Duration = Duration::from_secs(5);
/// A database that answers `SELECT now()` slower than this is warned about.
const SLOW_DATABASE: Duration = Duration::from_secs(1);
/// A signed self-call is refused when it is older than this (or from the future by this much).
const SELF_CHECK_WINDOW_SECONDS: i64 = 120;
/// What the signed value says, so the endpoint never decrypts something else for a caller.
const SELF_CHECK_PREFIX: &str = "selfcheck";
/// A clock this far from another server's is worth a warning, and past `CLOCK_FAIL` a failure
/// (sign-in links, signed webhooks and OAuth states all check time, mostly within 5 minutes).
const CLOCK_WARN: i64 = 30;
const CLOCK_FAIL: i64 = 300;
/// A backup older than this many hours is a warning (a run is due every 6), past `BACKUP_FAIL`
/// a failure.
const BACKUP_WARN_HOURS: i64 = 7;
const BACKUP_FAIL_HOURS: i64 = 48;
/// Where a docs page or an admin settings page is, as the web app serves it.
const OPERATE: &str = "/docs/self-hosted/operate";
const START: &str = "/docs/self-hosted/start";
const EMAIL: &str = "/admin/settings/email";
const STORAGE: &str = "/admin/settings/storage";
const MONITORING: &str = "/admin/settings/monitoring";

/// Why a probe found nothing. Fixed phrases only: what the server, the database or the storage
/// said is logged, never reported (it can name hosts, users and keys).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Timeout,
    Error(&'static str),
}

/// A server's clock read while we asked it something: its time and ours at the middle of the
/// call, so the time the call took does not count as skew.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub source: &'static str,
    pub server: DateTime<Utc>,
    pub ours: DateTime<Utc>,
}

impl Reading {
    /// Seconds the other clock is ahead of ours (negative: behind).
    fn skew(&self) -> i64 {
        (self.server - self.ours).num_seconds()
    }
}

/// A probe that answered: how long it took and, when it said, the clock it read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    pub took: Duration,
    pub reading: Option<Reading>,
}

/// What calling the server's own public address found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelfCall {
    /// `BRAIN_URL` is the machine itself, or no address: nothing was called.
    NotCalled,
    /// It answered the signed call as this server.
    Answered(Answer),
    /// Something answered with this status and not as this server (a proxy sending the path to
    /// another service, a firewall, a login page).
    Wrong(u16),
    /// This server could not open a connection to its own address.
    Unreachable,
    Timeout,
}

fn make(id: &str, label: &str, status: Status, detail: impl Into<String>) -> SetupCheck {
    SetupCheck {
        id: id.into(),
        label: label.into(),
        status,
        detail: detail.into(),
        fix: None,
        fix_link: None,
    }
}

fn fix(mut check: SetupCheck, hint: &str, link: &str) -> SetupCheck {
    check.fix = Some(hint.into());
    check.fix_link = Some(link.into());
    check
}

/// The scheme, host and port of `url` in one lowercase string with no path or user info: the
/// part of an address that is safe to show and that a browser calls an origin. `None` for
/// anything that is not an http or https address.
pub fn origin_of(url: &str) -> Option<String> {
    let url = Url::parse(url.trim()).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.origin().ascii_serialization())
}

fn is_local_origin(origin: &str) -> bool {
    urls::host(origin).is_some_and(|h| urls::is_local(&h))
}

pub fn database(found: &Result<Answer, Failure>) -> SetupCheck {
    let id = "database";
    let label = "Database";
    let help = "Check that Postgres is running and that DATABASE_URL points at it.";
    match found {
        Ok(a) if a.took >= SLOW_DATABASE => fix(
            make(
                id,
                label,
                Status::Warn,
                format!(
                    "Postgres answered, but slowly: {} ms for one tiny query.",
                    a.took.as_millis()
                ),
            ),
            "A slow database makes every page slow. Check the database host's load and the network between it and this server.",
            OPERATE,
        ),
        Ok(a) => make(
            id,
            label,
            Status::Ok,
            format!("Postgres answered in {} ms.", a.took.as_millis()),
        ),
        Err(Failure::Timeout) => fix(
            make(
                id,
                label,
                Status::Fail,
                format!(
                    "Postgres did not answer within {} seconds.",
                    DATABASE_WAIT.as_secs()
                ),
            ),
            help,
            START,
        ),
        Err(Failure::Error(why)) => fix(
            make(id, label, Status::Fail, format!("Postgres failed: {why}.")),
            help,
            START,
        ),
    }
}

pub fn scheduler(now: DateTime<Utc>, rounds: &[Round]) -> SetupCheck {
    let id = "scheduler";
    let label = "Background jobs";
    if rounds.is_empty() {
        return make(
            id,
            label,
            Status::Skipped,
            "No background loop has started on this server, so there is nothing to check.",
        );
    }
    let stale: Vec<&str> = rounds
        .iter()
        .filter(|r| r.stale(now))
        .map(|r| r.name)
        .collect();
    if stale.is_empty() {
        return make(
            id,
            label,
            Status::Ok,
            format!(
                "All {} background loops (publishing, replies, mail, clean-up) ran on time.",
                rounds.len()
            ),
        );
    }
    fix(
        make(
            id,
            label,
            Status::Fail,
            format!(
                "{} of {} background loops stopped running: {}. Posts may not publish and mail may not go out.",
                stale.len(),
                rounds.len(),
                stale.join(", ")
            ),
        ),
        "Restart the server. If it happens again, look in the logs for \"background round panicked\".",
        OPERATE,
    )
}

/// `provider` is `resend`, `smtp`, `log` or `none` (`AppSettings::mail_provider`).
pub fn mail(provider: &str, sends: bool) -> SetupCheck {
    let id = "mail";
    let label = "Email";
    if sends {
        let name = match provider {
            "resend" => "Resend",
            "smtp" => "SMTP",
            other => other,
        };
        return make(
            id,
            label,
            Status::Ok,
            format!("Sign-in links and notices go out through {name}. Send a test email to see one arrive."),
        );
    }
    if provider == "log" {
        return fix(
            make(
                id,
                label,
                Status::Warn,
                "Mail is only written to the server log, so sign-in links and notices are not emailed.",
            ),
            "Add an email provider (Resend or SMTP) so people can receive sign-in links.",
            EMAIL,
        );
    }
    fix(
        make(
            id,
            label,
            Status::Fail,
            "No email provider is set, so nobody can receive a sign-in link.",
        ),
        "Add an email provider (Resend or SMTP).",
        EMAIL,
    )
}

/// `provider` is `disk` or `bucket`. `found` is the outcome of writing, reading and deleting one
/// small file.
pub fn storage(provider: &str, found: &Result<(), Failure>) -> SetupCheck {
    let id = "storage";
    let label = "Media storage";
    match found {
        Ok(()) if provider == "disk" => make(
            id,
            label,
            Status::Ok,
            "Wrote, read and deleted a test file on this server's disk. Files on the disk are lost when the container is replaced unless the media folder is a volume.",
        ),
        Ok(()) => make(
            id,
            label,
            Status::Ok,
            "Wrote, read and deleted a test file in the bucket.",
        ),
        Err(Failure::Timeout) => fix(
            make(
                id,
                label,
                Status::Fail,
                format!(
                    "The {provider} did not answer within {} seconds.",
                    STORAGE_WAIT.as_secs()
                ),
            ),
            "Check the storage address and that this server can reach it.",
            STORAGE,
        ),
        Err(Failure::Error(step)) => fix(
            make(
                id,
                label,
                Status::Fail,
                format!("Could not {step} a test file on the {provider}."),
            ),
            "Check the bucket name, the keys and their permissions, or that the folder is writable.",
            STORAGE,
        ),
    }
}

/// What the page needs from the three addresses.
pub struct Addresses<'a> {
    pub brain_url: &'a str,
    pub web_url: &'a str,
    /// The address the admin's browser used, as the web app reports it.
    pub origin: Option<&'a str>,
    /// `CORS_ORIGINS`.
    pub cors: &'a [String],
}

pub fn urls_check(a: &Addresses) -> SetupCheck {
    let id = "urls";
    let label = "Public addresses";
    let browser = a.origin.and_then(origin_of);
    let web = origin_of(a.web_url);
    let brain = origin_of(a.brain_url);
    let shown = |o: &Option<String>| o.clone().unwrap_or_else(|| "(not an address)".into());
    let mut worst = Status::Ok;
    let mut lines: Vec<String> = Vec::new();
    let mut note = |status: Status, line: String| {
        if matches!(
            (worst, status),
            (Status::Ok, _) | (Status::Warn, Status::Fail)
        ) {
            worst = status;
        }
        lines.push(line);
    };
    // The browser is not on a laptop: a server address that is the machine itself is wrong.
    let remote = browser.as_deref().is_some_and(|b| !is_local_origin(b));
    for (name, found) in [("WEB_URL", &web), ("BRAIN_URL", &brain)] {
        match found {
            None => note(
                Status::Fail,
                format!("{name} is not an http or https address."),
            ),
            Some(o) if is_local_origin(o) => {
                let status = if remote { Status::Fail } else { Status::Warn };
                note(
                    status,
                    format!("{name} is {o}, the machine itself: emailed sign-in links and the redirect addresses of social apps point there."),
                );
            }
            Some(o) if o.starts_with("http://") => note(
                Status::Warn,
                format!("{name} is {o}, which is not https: browsers on https refuse to call it and social networks require https."),
            ),
            Some(_) => {}
        }
    }
    match (&browser, &web) {
        (Some(b), Some(w)) if b != w => {
            if a.cors.iter().any(|c| c == b) {
                note(
                    Status::Warn,
                    format!("You opened this page at {b}, but WEB_URL is {w}: sign-in links and notices point at {w}."),
                );
            } else {
                note(
                    Status::Fail,
                    format!("You opened this page at {b}, but WEB_URL is {w} and {b} is not in CORS_ORIGINS: changes made from this address are refused."),
                );
            }
        }
        (None, _) => note(
            Status::Warn,
            "The address of your browser was not sent, so it could not be compared with WEB_URL."
                .into(),
        ),
        _ => {}
    }
    if worst == Status::Ok {
        return make(
            id,
            label,
            Status::Ok,
            format!(
                "WEB_URL ({}) matches the address you opened and BRAIN_URL is {}.",
                shown(&web),
                shown(&brain)
            ),
        );
    }
    fix(
        make(id, label, worst, lines.join(" ")),
        "Set WEB_URL and BRAIN_URL to the public https addresses people really use, then restart the server.",
        START,
    )
}

pub fn webhook(call: &SelfCall, brain_url: &str) -> SetupCheck {
    let id = "webhook";
    let label = "Webhooks from the internet";
    let origin = origin_of(brain_url).unwrap_or_else(|| "BRAIN_URL".into());
    let hint = "Make sure the address reaches this brain service and that your proxy or firewall lets POST requests through to /webhooks/.";
    match call {
        SelfCall::NotCalled => fix(
            make(
                id,
                label,
                Status::Skipped,
                "BRAIN_URL is the machine itself or not an address, so no network can call it and nothing was tested.",
            ),
            "Set BRAIN_URL to the public address of this server.",
            START,
        ),
        SelfCall::Answered(a) => make(
            id,
            label,
            Status::Ok,
            format!(
                "A signed request to {origin} came back from this server in {} ms. This test is made from the server itself, so a firewall that only blocks other networks is not ruled out.",
                a.took.as_millis()
            ),
        ),
        SelfCall::Wrong(code) => fix(
            make(
                id,
                label,
                Status::Fail,
                format!("{origin} answered HTTP {code}, but not as this server: webhooks from Meta, Telegram and Stripe would not arrive."),
            ),
            hint,
            START,
        ),
        SelfCall::Unreachable => fix(
            make(
                id,
                label,
                Status::Warn,
                format!("This server could not open a connection to {origin}. Either the address is wrong, or this network does not let a server call its own public address."),
            ),
            "Open the address from another computer with /health added. If that works, this is only the server's own network and webhooks are fine.",
            START,
        ),
        SelfCall::Timeout => fix(
            make(
                id,
                label,
                Status::Warn,
                format!("{origin} did not answer within {} seconds.", CALL_WAIT.as_secs()),
            ),
            hint,
            START,
        ),
    }
}

/// Compares this server's clock with every clock that was read: the database and the public
/// address.
pub fn clock(readings: &[Reading]) -> SetupCheck {
    let id = "clock";
    let label = "Server clock";
    let Some(worst) = readings.iter().max_by_key(|r| r.skew().abs()) else {
        return make(
            id,
            label,
            Status::Skipped,
            "No other server's clock could be read, so this one could not be compared.",
        );
    };
    let skew = worst.skew();
    let seconds = skew.abs();
    if seconds < CLOCK_WARN {
        let sources: Vec<&str> = readings.iter().map(|r| r.source).collect();
        return make(
            id,
            label,
            Status::Ok,
            format!(
                "This server's clock agrees with {} to within {} seconds.",
                sources.join(" and "),
                CLOCK_WARN
            ),
        );
    }
    let status = if seconds >= CLOCK_FAIL {
        Status::Fail
    } else {
        Status::Warn
    };
    let side = if skew > 0 { "behind" } else { "ahead of" };
    fix(
        make(
            id,
            label,
            status,
            format!(
                "This server's clock is about {seconds} seconds {side} {}. Sign-in links, signed webhooks and logins fail when clocks differ by more than a few minutes.",
                worst.source
            ),
        ),
        "Turn on automatic time (NTP) on the machine that runs this server.",
        OPERATE,
    )
}

pub fn version(running: &Running) -> SetupCheck {
    let id = "version";
    let label = "Version";
    let commit: String = running.commit.chars().take(7).collect();
    let what = if running.release == "dev" {
        format!("A development build ({commit}), not a release.")
    } else {
        format!("Running {} ({commit}).", running.release)
    };
    if running.update_available {
        let latest = running.latest.as_deref().unwrap_or("a newer release");
        return fix(
            make(
                id,
                label,
                Status::Warn,
                format!("{what} {latest} is available."),
            ),
            "Update when it suits you: back up first, then pull the new image and restart.",
            OPERATE,
        );
    }
    if !running.update_check {
        return fix(
            make(
                id,
                label,
                Status::Ok,
                format!("{what} The update check is off, so a newer release would not be noticed."),
            ),
            "Turn on the update check to be told when a new release is out.",
            MONITORING,
        );
    }
    make(
        id,
        label,
        Status::Ok,
        format!("{what} It is the newest release found."),
    )
}

/// `groups` are the labels of the settings groups whose saved values differ from what the
/// server started with.
pub fn restart(groups: &[&str]) -> SetupCheck {
    let id = "restart";
    let label = "Saved settings in use";
    if groups.is_empty() {
        return make(
            id,
            label,
            Status::Ok,
            "Every saved setting is already in use: nothing waits for a restart.",
        );
    }
    fix(
        make(
            id,
            label,
            Status::Warn,
            format!(
                "Saved but not running yet: {}. They apply when the server restarts.",
                groups.join(", ")
            ),
        ),
        "Restart the server (Railway: redeploy the brain service; Docker: restart the container).",
        OPERATE,
    )
}

pub fn backup(found: &Backup) -> SetupCheck {
    let id = "backup";
    let label = "Database backup";
    match found {
        Backup::NeverWritten => fix(
            make(
                id,
                label,
                Status::Skipped,
                "No backup job has reported to this server's storage, so it cannot tell whether the database is backed up.",
            ),
            "Run the backup job, or make sure your host backs the database up, and test a restore.",
            OPERATE,
        ),
        Backup::Unreadable => fix(
            make(
                id,
                label,
                Status::Warn,
                "A backup record exists but could not be read, so the age of the newest backup is unknown.",
            ),
            "Look at the backup job's own log.",
            OPERATE,
        ),
        Backup::Age(age) => {
            let hours = age.num_hours().max(0);
            let when = if hours < 1 {
                "less than an hour".to_owned()
            } else {
                format!("{hours} hours")
            };
            if hours <= BACKUP_WARN_HOURS {
                make(
                    id,
                    label,
                    Status::Ok,
                    format!("The newest backup is {when} old."),
                )
            } else {
                let status = if hours >= BACKUP_FAIL_HOURS {
                    Status::Fail
                } else {
                    Status::Warn
                };
                fix(
                    make(
                        id,
                        label,
                        status,
                        format!("The newest backup is {when} old: the job runs every 6 hours."),
                    ),
                    "Look at the backup job's log and its schedule.",
                    OPERATE,
                )
            }
        }
    }
}

/// The lines brain wrote at start about settings that look like a slip.
pub fn config(warnings: &[String]) -> SetupCheck {
    let id = "config";
    let label = "Server settings";
    if warnings.is_empty() {
        return make(
            id,
            label,
            Status::Ok,
            "Nothing in the server's settings looks like a slip.",
        );
    }
    let detail: Vec<String> = warnings
        .iter()
        .map(|w| w.chars().take(500).collect())
        .collect();
    fix(
        make(id, label, Status::Warn, detail.join(" ")),
        "Read each line and fix the setting it names.",
        START,
    )
}

/// The report: the checks in the order the page lists them, and the loops.
pub fn report(now: DateTime<Utc>, checks: Vec<SetupCheck>, rounds: &[Round]) -> Diagnostics {
    Diagnostics {
        checked_at: now.fixed_offset(),
        checks,
        loops: rounds
            .iter()
            .map(|r| LoopTick {
                name: r.name.to_owned(),
                period_seconds: r.period.as_secs(),
                last_tick_at: r.last.map(|t| t.fixed_offset()),
                stale: r.stale(now),
            })
            .collect(),
    }
}

/// The signed value a self-call carries: `selfcheck:<unix seconds>:<nonce>`, sealed with
/// `ENCRYPTION_KEY`, so only a server with the same key (this one, or a replica of it) can make
/// it.
pub fn seal_self_check(cipher: &Cipher, now: i64, nonce: &str) -> String {
    let plain = format!("{SELF_CHECK_PREFIX}:{now}:{nonce}");
    URL_SAFE_NO_PAD.encode(cipher.encrypt(plain.as_bytes()))
}

/// The nonce inside a signed value, `None` when it is not one of ours, was sealed with another
/// key, or is older (or newer) than two minutes.
pub fn open_self_check(cipher: &Cipher, value: &str, now: i64) -> Option<String> {
    if value.len() > 512 {
        return None;
    }
    let sealed = URL_SAFE_NO_PAD.decode(value.trim()).ok()?;
    let plain = String::from_utf8(cipher.decrypt(&sealed)?).ok()?;
    let mut parts = plain.splitn(3, ':');
    let (prefix, at, nonce) = (parts.next()?, parts.next()?, parts.next()?);
    let at: i64 = at.parse().ok()?;
    ((prefix == SELF_CHECK_PREFIX)
        && (now - at).abs() <= SELF_CHECK_WINDOW_SECONDS
        && !nonce.is_empty()
        && nonce.len() <= 64)
        .then(|| nonce.to_owned())
}

/// What a failed storage step is called in the report: the step `probe_store` names, never its
/// error text.
fn storage_step(error: &str) -> &'static str {
    match error.split(':').next() {
        Some("write") => "write",
        Some("read") => "read",
        Some("delete") => "delete",
        _ => "use",
    }
}

/// Runs one probe on a task of its own with a limit, so a panic or a hang is a failed check and
/// nothing more.
async fn probe<T, F>(wait: Duration, work: F) -> Result<T, Failure>
where
    T: Send + 'static,
    F: std::future::Future<Output = Result<T, Failure>> + Send + 'static,
{
    let task = crate::http::task::spawn(async move {
        tokio::time::timeout(wait, work)
            .await
            .unwrap_or(Err(Failure::Timeout))
    });
    task.await
        .unwrap_or(Err(Failure::Error("the check stopped unexpectedly")))
}

fn midpoint(sent: DateTime<Utc>, received: DateTime<Utc>) -> DateTime<Utc> {
    sent + (received - sent) / 2
}

async fn database_probe(app: AppState) -> Result<Answer, Failure> {
    let (sent, started) = (Utc::now(), Instant::now());
    let row = app
        .db
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT now() AS now",
        ))
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "diagnostics: the database check failed");
            Failure::Error("the query failed")
        })?;
    let (took, received) = (started.elapsed(), Utc::now());
    let reading = row
        .and_then(|r| r.try_get::<DateTime<FixedOffset>>("", "now").ok())
        .map(|server| Reading {
            source: "the database",
            server: server.with_timezone(&Utc),
            ours: midpoint(sent, received),
        });
    Ok(Answer { took, reading })
}

async fn storage_probe(app: AppState) -> Result<(), Failure> {
    crate::services::media::probe_store(app.media.store.as_ref())
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "diagnostics: the storage check failed");
            Failure::Error(storage_step(&e))
        })
}

/// Calls the server's own public address (`BRAIN_URL`) with a signed value. Never the address of
/// the machine itself, and never anything but `BRAIN_URL`.
async fn self_call(app: AppState) -> SelfCall {
    match origin_of(&app.site.brain_url).filter(|o| !is_local_origin(o)) {
        Some(origin) => call_public(&origin, &app.cipher, CALL_WAIT).await,
        None => SelfCall::NotCalled,
    }
}

/// Posts a signed value to `{origin}/webhooks/self-check` and reads what comes back: it must
/// answer as this server (the same nonce), and its `Date` header is a clock to compare with. No
/// redirect is followed, and the call is over after `wait`.
pub async fn call_public(origin: &str, cipher: &Cipher, wait: Duration) -> SelfCall {
    let nonce = uuid::Uuid::now_v7().simple().to_string();
    let signed = seal_self_check(cipher, Utc::now().timestamp(), &nonce);
    let Ok(client) = reqwest::Client::builder()
        .timeout(wait)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("SocialReins self-check")
        .build()
    else {
        return SelfCall::Unreachable;
    };
    let (sent, started) = (Utc::now(), Instant::now());
    let res = match client
        .post(format!("{}{SELF_CHECK_PATH}", origin.trim_end_matches('/')))
        .header(SELF_CHECK_HEADER, signed)
        .send()
        .await
    {
        Ok(res) => res,
        Err(e) if e.is_timeout() => return SelfCall::Timeout,
        Err(_) => return SelfCall::Unreachable,
    };
    let (took, received) = (started.elapsed(), Utc::now());
    let status = res.status().as_u16();
    let date = res
        .headers()
        .get(reqwest::header::DATE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| DateTime::parse_from_rfc2822(v).ok())
        .map(|d| d.with_timezone(&Utc));
    let echoed = match res.json::<serde_json::Value>().await {
        Ok(body) => body["echo"].as_str() == Some(nonce.as_str()),
        Err(e) if e.is_timeout() => return SelfCall::Timeout,
        Err(_) => false,
    };
    if status != 200 || !echoed {
        return SelfCall::Wrong(status);
    }
    SelfCall::Answered(Answer {
        took,
        reading: date.map(|server| Reading {
            source: "the public address",
            server,
            ours: midpoint(sent, received),
        }),
    })
}

/// The labels of the settings groups that wait for a restart.
fn pending_restarts(app: &AppState) -> Vec<&'static str> {
    crate::services::settings::GROUPS
        .iter()
        .filter(|g| app.settings.restart_pending(g.key))
        .map(|g| g.label)
        .collect()
}

/// Runs every check now. `origin` is the address the admin's browser used, if the web app said.
pub async fn run(app: &AppState, origin: Option<&str>, running: Running) -> Diagnostics {
    let now = Utc::now();
    let (db, store, call, backup_found) = tokio::join!(
        probe(DATABASE_WAIT, {
            let app = app.clone();
            async move { database_probe(app).await }
        }),
        probe(STORAGE_WAIT, {
            let app = app.clone();
            async move { storage_probe(app).await }
        }),
        {
            let app = app.clone();
            async move {
                // The call has its own limit inside; the task keeps a panic from the report.
                crate::http::task::spawn(self_call(app))
                    .await
                    .unwrap_or(SelfCall::Unreachable)
            }
        },
        {
            let app = app.clone();
            async move {
                crate::http::task::spawn(async move {
                    crate::mail::operator_digest::backup(&app, Utc::now()).await
                })
                .await
                .unwrap_or(Backup::Unreadable)
            }
        },
    );
    // A warning an admin hid on the overview does not make this report warn either. If the hidden
    // ones cannot be read, every warning is said rather than one left out.
    let warnings: Vec<String> =
        match crate::services::config_warnings::read(&app.db, &app.config_warning_items()).await {
            Ok(items) => items
                .into_iter()
                .filter(|i| !i.hidden)
                .map(|i| i.text)
                .collect(),
            Err(_) => app
                .config_warning_items()
                .into_iter()
                .map(|w| w.text)
                .collect(),
        };
    let mut readings: Vec<Reading> = Vec::new();
    if let Ok(Answer {
        reading: Some(r), ..
    }) = &db
    {
        readings.push(*r);
    }
    if let SelfCall::Answered(Answer {
        reading: Some(r), ..
    }) = &call
    {
        readings.push(*r);
    }
    let rounds = ticks::rounds();
    let provider = if app.media.dir.is_some() {
        "disk"
    } else {
        "bucket"
    };
    let cors: Vec<String> = app
        .site
        .web_origins
        .iter()
        .filter_map(|o| o.to_str().ok().map(str::to_owned))
        .collect();
    let checks = vec![
        database(&db),
        scheduler(now, &rounds),
        mail(app.settings.mail_provider(), app.settings.mail_sends()),
        storage(provider, &store),
        urls_check(&Addresses {
            brain_url: &app.site.brain_url,
            web_url: &app.site.web_url,
            origin,
            cors: &cors,
        }),
        webhook(&call, &app.site.brain_url),
        clock(&readings),
        version(&running),
        restart(&pending_restarts(app)),
        backup(&backup_found),
        config(&warnings),
    ];
    report(now, checks, &rounds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::resources::admin::SetupCheckStatus::{Fail, Ok as Good, Skipped, Warn};

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    fn answered(ms: u64) -> Result<Answer, Failure> {
        Ok(Answer {
            took: Duration::from_millis(ms),
            reading: None,
        })
    }

    /// Everything a check says, as one string to look for a secret in.
    fn all_text(c: &SetupCheck) -> String {
        format!(
            "{} {} {} {} {}",
            c.id,
            c.label,
            c.detail,
            c.fix.clone().unwrap_or_default(),
            c.fix_link.clone().unwrap_or_default()
        )
    }

    // database

    #[test]
    fn the_database_passes_when_it_answers() {
        let c = database(&answered(4));
        assert_eq!((c.id.as_str(), c.status), ("database", Good));
        assert!(c.detail.contains("4 ms"), "{}", c.detail);
        assert_eq!(c.fix, None);
    }

    #[test]
    fn a_slow_database_warns_and_a_dead_one_fails() {
        assert_eq!(database(&answered(2500)).status, Warn);
        let down = database(&Err(Failure::Error("the query failed")));
        assert_eq!(down.status, Fail);
        assert!(down.detail.contains("the query failed"));
        assert!(down.fix.is_some() && down.fix_link.is_some());
        let slow = database(&Err(Failure::Timeout));
        assert_eq!(slow.status, Fail);
        assert!(slow.detail.contains("3 seconds"), "{}", slow.detail);
    }

    // scheduler

    fn round(name: &'static str, last: Option<i64>) -> Round {
        Round {
            name,
            period: Duration::from_secs(60),
            due: at(0),
            last: last.map(at),
        }
    }

    #[test]
    fn the_scheduler_passes_when_every_loop_ticked_lately() {
        let c = scheduler(at(100), &[round("a", Some(90)), round("b", Some(60))]);
        assert_eq!(c.status, Good);
        assert!(c.detail.contains("All 2"), "{}", c.detail);
    }

    #[test]
    fn the_scheduler_fails_and_names_the_loops_that_stopped() {
        let c = scheduler(
            at(5000),
            &[
                round("fresh", Some(4990)),
                round("old one", Some(100)),
                round("never", None),
            ],
        );
        assert_eq!(c.status, Fail);
        assert!(c.detail.starts_with("2 of 3"), "{}", c.detail);
        assert!(c.detail.contains("old one") && c.detail.contains("never"));
        assert!(!c.detail.contains("fresh"));
        assert!(c.fix.is_some());
    }

    #[test]
    fn a_server_with_no_loops_skips_the_scheduler_check() {
        assert_eq!(scheduler(at(0), &[]).status, Skipped);
    }

    // mail

    #[test]
    fn mail_passes_with_a_provider_warns_on_the_log_and_fails_with_none() {
        assert_eq!(mail("resend", true).status, Good);
        assert!(mail("smtp", true).detail.contains("SMTP"));
        let log = mail("log", false);
        assert_eq!(log.status, Warn);
        assert_eq!(log.fix_link.as_deref(), Some("/admin/settings/email"));
        assert_eq!(mail("none", false).status, Fail);
    }

    // storage

    #[test]
    fn storage_passes_on_a_disk_and_a_bucket() {
        let disk = storage("disk", &Ok(()));
        assert_eq!(disk.status, Good);
        assert!(disk.detail.contains("volume"));
        assert_eq!(storage("bucket", &Ok(())).status, Good);
    }

    #[test]
    fn storage_fails_with_the_step_that_broke_and_never_the_error_text() {
        let c = storage("bucket", &Err(Failure::Error("write")));
        assert_eq!(c.status, Fail);
        assert!(
            c.detail.contains("write a test file on the bucket"),
            "{}",
            c.detail
        );
        assert_eq!(c.fix_link.as_deref(), Some("/admin/settings/storage"));
        assert_eq!(storage("disk", &Err(Failure::Timeout)).status, Fail);
        // `probe_store`'s text is cut to its step, so a URL or a key in it is not carried.
        assert_eq!(
            storage_step("write: https://k:s@host/bucket denied"),
            "write"
        );
        assert_eq!(storage_step("read: x"), "read");
        assert_eq!(storage_step("delete: x"), "delete");
        assert_eq!(storage_step("whatever"), "use");
    }

    // addresses

    fn addresses<'a>(
        brain: &'a str,
        web: &'a str,
        origin: Option<&'a str>,
        cors: &'a [String],
    ) -> Addresses<'a> {
        Addresses {
            brain_url: brain,
            web_url: web,
            origin,
            cors,
        }
    }

    #[test]
    fn origins_drop_everything_but_scheme_host_and_port() {
        assert_eq!(
            origin_of("https://User:pw@App.Example.com:443/a?b=c#d").as_deref(),
            Some("https://app.example.com")
        );
        assert_eq!(
            origin_of("http://x.test:8080/p").as_deref(),
            Some("http://x.test:8080")
        );
        assert_eq!(origin_of("ftp://x.test"), None);
        assert_eq!(origin_of("nonsense"), None);
    }

    #[test]
    fn addresses_pass_when_the_browser_uses_web_url_over_https() {
        let cors = vec!["https://app.example.com".to_owned()];
        let c = urls_check(&addresses(
            "https://api.example.com",
            "https://app.example.com/",
            Some("https://app.example.com"),
            &cors,
        ));
        assert_eq!(c.status, Good, "{}", c.detail);
        assert!(c.detail.contains("https://api.example.com"));
    }

    #[test]
    fn a_server_still_on_localhost_fails_for_a_remote_browser() {
        let cors = vec!["http://localhost:3000".to_owned()];
        let c = urls_check(&addresses(
            "http://localhost:8080",
            "http://localhost:3000",
            Some("https://app.example.com"),
            &cors,
        ));
        assert_eq!(c.status, Fail);
        assert!(c.detail.contains("WEB_URL") && c.detail.contains("BRAIN_URL"));
        assert!(c.detail.contains("not in CORS_ORIGINS"));
    }

    #[test]
    fn localhost_on_a_laptop_is_only_a_warning() {
        let cors = vec!["http://localhost:3000".to_owned()];
        let c = urls_check(&addresses(
            "http://localhost:8080",
            "http://localhost:3000",
            Some("http://localhost:3000"),
            &cors,
        ));
        assert_eq!(c.status, Warn);
    }

    #[test]
    fn a_browser_address_that_is_allowed_but_not_web_url_warns_and_an_unlisted_one_fails() {
        let both = vec![
            "https://app.example.com".to_owned(),
            "https://www.example.com".to_owned(),
        ];
        let warn = urls_check(&addresses(
            "https://api.example.com",
            "https://app.example.com",
            Some("https://www.example.com"),
            &both,
        ));
        assert_eq!(warn.status, Warn);
        assert!(warn.detail.contains("www.example.com") && warn.detail.contains("app.example.com"));
        let only = vec!["https://app.example.com".to_owned()];
        let fail = urls_check(&addresses(
            "https://api.example.com",
            "https://app.example.com",
            Some("https://other.example.org"),
            &only,
        ));
        assert_eq!(fail.status, Fail);
    }

    #[test]
    fn http_addresses_and_a_missing_browser_address_warn() {
        let cors = vec!["http://app.example.com".to_owned()];
        let http = urls_check(&addresses(
            "https://api.example.com",
            "http://app.example.com",
            Some("http://app.example.com"),
            &cors,
        ));
        assert_eq!(http.status, Warn);
        assert!(http.detail.contains("not https"));
        let none = urls_check(&addresses(
            "https://api.example.com",
            "https://app.example.com",
            None,
            &[],
        ));
        assert_eq!(none.status, Warn);
        assert!(none.detail.contains("not sent"));
        let bad = urls_check(&addresses(
            "nonsense",
            "https://app.example.com",
            Some("https://app.example.com"),
            &["https://app.example.com".to_owned()],
        ));
        assert_eq!(bad.status, Fail);
    }

    #[test]
    fn the_address_check_never_shows_a_path_a_password_or_a_query() {
        let cors = vec!["https://app.example.com".to_owned()];
        let c = urls_check(&addresses(
            "https://user:hunter2@api.example.com/secret/path?token=abc",
            "https://app.example.com/x?key=def",
            Some("https://app.example.com/admin?z=1"),
            &cors,
        ));
        let text = all_text(&c);
        for leaked in ["hunter2", "secret/path", "token=abc", "key=def", "z=1"] {
            assert!(!text.contains(leaked), "{leaked} in {text}");
        }
    }

    // webhook

    #[test]
    fn the_webhook_check_passes_when_the_public_address_answers_as_this_server() {
        let c = webhook(
            &SelfCall::Answered(Answer {
                took: Duration::from_millis(120),
                reading: None,
            }),
            "https://api.example.com/some/path",
        );
        assert_eq!(c.status, Good);
        assert!(c.detail.contains("https://api.example.com ") && c.detail.contains("120 ms"));
    }

    #[test]
    fn the_webhook_check_fails_on_another_answer_and_warns_when_it_cannot_connect() {
        let wrong = webhook(&SelfCall::Wrong(502), "https://api.example.com");
        assert_eq!(wrong.status, Fail);
        assert!(wrong.detail.contains("502"));
        assert_eq!(
            webhook(&SelfCall::Unreachable, "https://api.example.com").status,
            Warn
        );
        assert_eq!(
            webhook(&SelfCall::Timeout, "https://api.example.com").status,
            Warn
        );
        let none = webhook(&SelfCall::NotCalled, "http://localhost:8080");
        assert_eq!(none.status, Skipped);
        assert!(none.fix.is_some());
    }

    // clock

    fn reading(source: &'static str, skew: i64) -> Reading {
        Reading {
            source,
            server: at(skew),
            ours: at(0),
        }
    }

    #[test]
    fn the_clock_passes_within_half_a_minute_of_every_other_clock() {
        let c = clock(&[
            reading("the database", 2),
            reading("the public address", -1),
        ]);
        assert_eq!(c.status, Good);
        assert!(c.detail.contains("the database and the public address"));
    }

    #[test]
    fn the_clock_warns_after_half_a_minute_and_fails_after_five() {
        let warn = clock(&[
            reading("the database", 2),
            reading("the public address", 90),
        ]);
        assert_eq!(warn.status, Warn);
        assert!(
            warn.detail.contains("90 seconds behind the public address"),
            "{}",
            warn.detail
        );
        let fail = clock(&[reading("the database", -400)]);
        assert_eq!(fail.status, Fail);
        assert!(
            fail.detail.contains("400 seconds ahead of the database"),
            "{}",
            fail.detail
        );
        assert!(fail.fix.is_some());
    }

    #[test]
    fn the_clock_check_is_skipped_with_nothing_to_compare() {
        assert_eq!(clock(&[]).status, Skipped);
    }

    #[test]
    fn a_reading_ignores_the_time_a_call_took() {
        // Sent at 0 s, received at 4 s, the other clock said 2 s: no skew.
        let r = Reading {
            source: "x",
            server: at(2),
            ours: midpoint(at(0), at(4)),
        };
        assert_eq!(r.skew(), 0);
    }

    // version

    fn running(release: &str, check: bool, latest: Option<&str>, newer: bool) -> Running {
        Running {
            release: release.into(),
            commit: "0123456789abcdef".into(),
            update_check: check,
            latest: latest.map(Into::into),
            latest_checked_at: None,
            update_available: newer,
        }
    }

    #[test]
    fn the_version_check_says_what_runs_and_warns_when_a_newer_release_exists() {
        let current = version(&running("v0.4.1", true, Some("v0.4.1"), false));
        assert_eq!(current.status, Good);
        assert!(
            current.detail.contains("v0.4.1 (0123456)"),
            "{}",
            current.detail
        );
        let behind = version(&running("v0.4.1", true, Some("v0.4.2"), true));
        assert_eq!(behind.status, Warn);
        assert!(behind.detail.contains("v0.4.2 is available"));
        let off = version(&running("v0.4.1", false, None, false));
        assert_eq!(off.status, Good);
        assert_eq!(off.fix_link.as_deref(), Some("/admin/settings/monitoring"));
        assert!(version(&running("dev", false, None, false))
            .detail
            .contains("development build"));
    }

    // restart

    #[test]
    fn a_restart_is_asked_for_only_when_a_group_waits() {
        assert_eq!(restart(&[]).status, Good);
        let c = restart(&["Media storage", "Billing"]);
        assert_eq!(c.status, Warn);
        assert!(c.detail.contains("Media storage, Billing"));
        assert!(c.fix.is_some());
    }

    // backup

    #[test]
    fn the_backup_check_follows_the_age_of_the_newest_backup() {
        let age = |h: i64| backup(&Backup::Age(chrono::Duration::hours(h)));
        assert_eq!(age(2).status, Good);
        assert_eq!(age(7).status, Good);
        assert_eq!(age(8).status, Warn);
        assert_eq!(age(47).status, Warn);
        assert_eq!(age(48).status, Fail);
        assert!(backup(&Backup::Age(chrono::Duration::minutes(10)))
            .detail
            .contains("less than an hour"));
        assert_eq!(
            backup(&Backup::Age(chrono::Duration::hours(-3))).status,
            Good
        );
    }

    #[test]
    fn no_backup_record_is_skipped_and_an_unreadable_one_warns() {
        let never = backup(&Backup::NeverWritten);
        assert_eq!(never.status, Skipped);
        assert!(never.fix.is_some());
        assert_eq!(backup(&Backup::Unreadable).status, Warn);
    }

    // config

    #[test]
    fn boot_warnings_become_one_warning() {
        assert_eq!(config(&[]).status, Good);
        let c = config(&[
            "WEB_URL is http://".into(),
            "TRUST_PROXY is not true".into(),
        ]);
        assert_eq!(c.status, Warn);
        assert!(c.detail.contains("WEB_URL is http:// TRUST_PROXY"));
    }

    // the signed self-call

    fn cipher(byte: u8) -> Cipher {
        let key = base64::engine::general_purpose::STANDARD.encode([byte; 32]);
        Cipher::from_base64(&key).unwrap()
    }

    #[test]
    fn a_signed_value_opens_with_the_same_key_inside_two_minutes() {
        let sealed = seal_self_check(&cipher(1), 1000, "abc123");
        assert_eq!(
            open_self_check(&cipher(1), &sealed, 1000).as_deref(),
            Some("abc123")
        );
        assert_eq!(
            open_self_check(&cipher(1), &sealed, 1120).as_deref(),
            Some("abc123")
        );
        assert_eq!(
            open_self_check(&cipher(1), &sealed, 880).as_deref(),
            Some("abc123")
        );
    }

    #[test]
    fn a_signed_value_is_refused_when_old_new_forged_or_not_ours() {
        let key = cipher(1);
        let sealed = seal_self_check(&key, 1000, "abc123");
        assert_eq!(open_self_check(&key, &sealed, 1121), None, "too old");
        assert_eq!(open_self_check(&key, &sealed, 879), None, "from the future");
        assert_eq!(
            open_self_check(&cipher(2), &sealed, 1000),
            None,
            "another key"
        );
        assert_eq!(open_self_check(&key, "not base64 !!", 1000), None);
        assert_eq!(open_self_check(&key, "", 1000), None);
        assert_eq!(
            open_self_check(&key, &"A".repeat(600), 1000),
            None,
            "too long"
        );
        let mut tampered = sealed.clone().into_bytes();
        let last = tampered.len() - 2;
        tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
        assert_eq!(
            open_self_check(&key, &String::from_utf8(tampered).unwrap(), 1000),
            None
        );
        // Another sealed value of the server (a stored token) never opens as a check.
        let other = URL_SAFE_NO_PAD.encode(key.encrypt(b"a stored access token"));
        assert_eq!(open_self_check(&key, &other, 1000), None);
        let wrong_prefix = URL_SAFE_NO_PAD.encode(key.encrypt(b"other:1000:abc"));
        assert_eq!(open_self_check(&key, &wrong_prefix, 1000), None);
    }

    // the report

    #[test]
    fn the_report_lists_the_loops_with_their_times_and_whether_they_are_stale() {
        let rounds = [round("fresh", Some(4990)), round("old", Some(100))];
        let r = report(at(5000), vec![make("x", "X", Good, "fine")], &rounds);
        assert_eq!(r.checks.len(), 1);
        assert_eq!(r.loops.len(), 2);
        assert_eq!(
            (r.loops[0].name.as_str(), r.loops[0].stale),
            ("fresh", false)
        );
        assert_eq!((r.loops[1].name.as_str(), r.loops[1].stale), ("old", true));
        assert_eq!(r.loops[0].period_seconds, 60);
        assert_eq!(r.loops[0].last_tick_at, Some(at(4990).fixed_offset()));
        assert_eq!(
            report(at(5000), vec![], &[round("never", None)]).loops[0].last_tick_at,
            None
        );
    }

    #[tokio::test]
    async fn a_probe_that_panics_or_hangs_is_a_failure_and_not_a_crash() {
        let panicked: Result<(), Failure> =
            probe(Duration::from_secs(1), async { panic!("boom") }).await;
        assert_eq!(
            panicked,
            Err(Failure::Error("the check stopped unexpectedly"))
        );
        let hung: Result<(), Failure> = probe(Duration::from_millis(20), async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(())
        })
        .await;
        assert_eq!(hung, Err(Failure::Timeout));
        let fine: Result<u8, Failure> = probe(Duration::from_secs(1), async { Ok(7) }).await;
        assert_eq!(fine, Ok(7));
    }

    #[test]
    fn no_check_text_carries_a_secret_even_for_hostile_input() {
        let secret = "sk_live_SECRETSECRET";
        let cors = vec![format!("https://{secret}.example.com")];
        let checks = [
            database(&Err(Failure::Error("the query failed"))),
            storage(
                "bucket",
                &Err(Failure::Error(storage_step(&format!("write: {secret}")))),
            ),
            urls_check(&addresses(
                &format!("https://x:{secret}@api.example.com/{secret}?k={secret}"),
                &format!("https://app.example.com/{secret}"),
                Some(&format!("https://app.example.com/{secret}")),
                &cors,
            )),
            webhook(
                &SelfCall::Wrong(500),
                &format!("https://x:{secret}@api.example.com/{secret}"),
            ),
            mail("none", false),
        ];
        for c in &checks {
            assert!(!all_text(c).contains(secret), "{}", all_text(c));
        }
    }
}
