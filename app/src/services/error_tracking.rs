//! Sentry error tracking, off until a DSN is set in the admin console (Settings, Error tracking). `SENTRY_DSN` in the
//! environment is an undocumented legacy fallback for SocialReins Cloud's existing deployment, not something to tell a
//! self-hoster to set.
//!
//! What it sends: panics, and `tracing::error!` events (the lines that need a person), each with a stack
//! trace, the release (the commit Railway built) and the environment. What it never sends: request bodies,
//! headers, cookies, the client's address or any user; info and warn lines are not sent at all. At most
//! `MAX_PER_MINUTE` events leave the process in a minute, so one bug in a loop cannot use up the free
//! plan's monthly quota in a day.
//!
//! The DSN in force is the saved one, else the environment's (`settings.rs`). It is read when the server
//! starts (`init` from the environment as early as possible, `start` again once the saved settings are
//! read), so a change is a restart-pending setting: a thread that already used Sentry's hub would keep the
//! client it was given, which is why a client is never swapped while the server runs.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use sentry::{protocol::Event, types::Dsn, ClientInitGuard, ClientOptions};

const MAX_PER_MINUTE: u32 = 20;

/// The DSN the process started Sentry with, and the guard that flushes on drop.
static ACTIVE: Mutex<Option<(String, ClientInitGuard)>> = Mutex::new(None);

/// Keeps Sentry's flush for the end of the process: dropping it sends what has not left yet.
pub struct Tracking(());

impl Drop for Tracking {
    fn drop(&mut self) {
        let guard = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(guard);
    }
}

/// A usable DSN: one Sentry's own parser accepts, over https (the browser may only report over https), or over
/// plain http to this machine for a local Sentry-compatible server.
pub fn parse_dsn(value: &str) -> Option<Dsn> {
    let dsn: Dsn = value.trim().parse().ok()?;
    // Sentry's own parser takes any project id; a real one is a number.
    let id = dsn.project_id().value();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let local = matches!(dsn.host(), "localhost" | "127.0.0.1" | "[::1]" | "::1");
    (dsn.scheme() == sentry::types::Scheme::Https || local).then_some(dsn)
}

pub fn valid_dsn(value: &str) -> bool {
    parse_dsn(value).is_some()
}

/// The host reports go to, for the console to show ("reports go to o123.ingest.de.sentry.io").
pub fn host_of(value: &str) -> Option<String> {
    parse_dsn(value).map(|d| d.host().to_owned())
}

/// Starts Sentry from the environment's `SENTRY_DSN` (the legacy fallback, kept for SocialReins Cloud's existing
/// deployment), as early as the server runs, so a failure to start is still reported. `start` replaces it when
/// the saved settings name another DSN.
pub fn init() -> Tracking {
    if let Ok(value) = std::env::var("SENTRY_DSN") {
        let value = value.trim();
        if !value.is_empty() && !start(value) {
            // The tracing subscriber is not up yet when this runs, so say it where it will be seen.
            #[allow(clippy::print_stderr)]
            {
                eprintln!("SENTRY_DSN is set but is not a valid DSN: error tracking stays off");
            }
        }
    }
    Tracking(())
}

/// Starts Sentry for `dsn`, unless it already runs with it. `false` when `dsn` is not a valid DSN
/// (error tracking then stays as it was).
pub fn start(dsn: &str) -> bool {
    let Some(parsed) = parse_dsn(dsn) else {
        return false;
    };
    let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    if active
        .as_ref()
        .is_some_and(|(running, _)| running == dsn.trim())
    {
        return true;
    }
    // Bound before the old guard is dropped, so no error falls between the two.
    let guard = sentry::init(options(parsed));
    let old = active.replace((dsn.trim().to_owned(), guard));
    drop(active);
    drop(old);
    true
}

/// The DSN this process reports to, `None` while error tracking is off.
pub fn running() -> Option<String> {
    ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|(dsn, _)| dsn.clone())
}

fn options(dsn: Dsn) -> ClientOptions {
    // ClientOptions is non_exhaustive: fields are set one by one, not with a struct expression.
    let mut options = ClientOptions::default();
    options.dsn = Some(dsn);
    options.release = std::env::var("RAILWAY_GIT_COMMIT_SHA").ok().map(Into::into);
    options.environment = Some(
        std::env::var("RAILWAY_ENVIRONMENT")
            .unwrap_or_else(|_| "local".into())
            .into(),
    );
    options.send_default_pii = false;
    options.attach_stacktrace = true;
    options.before_send(|event| scrub(event, &LIMIT))
}

/// What Sentry's server answered to a test event, for the console.
#[derive(Debug, PartialEq, Eq)]
pub struct TestSent {
    pub event_id: String,
    pub host: String,
}

/// Why a test event did not arrive.
#[derive(Debug, PartialEq, Eq)]
pub enum TestFailed {
    /// The DSN is not valid.
    Invalid,
    /// Sentry could not be reached.
    Unreachable,
    /// Sentry answered with this status (a wrong key or project is 401 or 403, a full quota 429).
    Refused(u16),
}

/// Posts one clearly marked test error to `dsn` and says whether Sentry accepted it. It goes straight to
/// Sentry's ingest address rather than through the running client, so it proves the DSN itself works even
/// while the server still runs with the old one (or none); `running` says whether the two are the same.
pub async fn send_test_event(dsn: &str, client: &reqwest::Client) -> Result<TestSent, TestFailed> {
    let dsn = parse_dsn(dsn).ok_or(TestFailed::Invalid)?;
    let options = options(dsn.clone());
    let event = Event {
        message: Some(
            "SocialReins test error (brain). An admin pressed Send a test error; nothing is wrong."
                .into(),
        ),
        level: sentry::Level::Error,
        release: options.release.clone(),
        environment: options.environment.clone(),
        ..Default::default()
    };
    let event_id = event.event_id.simple().to_string();
    let mut envelope = sentry::protocol::Envelope::new();
    envelope.add_item(event);
    let mut body = Vec::new();
    envelope
        .to_writer(&mut body)
        .map_err(|_| TestFailed::Unreachable)?;
    let sent = client
        .post(dsn.envelope_api_url())
        .header(
            "X-Sentry-Auth",
            dsn.to_auth(Some("socialreins-brain")).to_string(),
        )
        .header("Content-Type", "application/x-sentry-envelope")
        .body(body)
        .send()
        .await
        .map_err(|_| TestFailed::Unreachable)?;
    if sent.status().is_success() {
        Ok(TestSent {
            event_id,
            host: dsn.host().to_owned(),
        })
    } else {
        Err(TestFailed::Refused(sent.status().as_u16()))
    }
}

struct Window {
    since: Instant,
    sent: u32,
}
static LIMIT: Mutex<Option<Window>> = Mutex::new(None);

/// Takes everything about the request and the person off an event, and drops it past the per-minute cap.
fn scrub(mut event: Event<'static>, limit: &Mutex<Option<Window>>) -> Option<Event<'static>> {
    let mut window = limit.lock().ok()?;
    let now = Instant::now();
    match window.as_mut() {
        Some(w) if now.duration_since(w.since) < Duration::from_secs(60) => {
            if w.sent >= MAX_PER_MINUTE {
                return None;
            }
            w.sent += 1;
        }
        _ => {
            *window = Some(Window {
                since: now,
                sent: 1,
            })
        }
    }
    event.request = None;
    event.user = None;
    event.server_name = None;
    event.breadcrumbs = Default::default();
    Some(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sentry::protocol::{Request, User};

    #[test]
    fn nothing_tells_a_self_hoster_to_set_the_env_variable() {
        // The DSN is set in the admin panel. `SENTRY_DSN` stays a legacy fallback for SocialReins Cloud and is not documented.
        for (file, text) in [
            (".env.example", include_str!("../../../.env.example")),
            ("README.md", include_str!("../../../README.md")),
        ] {
            assert!(
                !text.contains("SENTRY_DSN"),
                "{file} must not name SENTRY_DSN"
            );
        }
    }

    #[test]
    fn a_dsn_is_a_sentry_address_over_https_or_a_local_one() {
        for good in [
            "https://abc123@o1.ingest.sentry.io/2",
            "  https://abc123@o1.ingest.de.sentry.io/2  ",
            "https://abc123@glitchtip.example.com/17",
            "http://abc123@127.0.0.1:9000/1",
            "http://abc123@localhost/1",
        ] {
            assert!(valid_dsn(good), "{good}");
        }
        for bad in [
            "",
            "   ",
            "garbage",
            "https://o1.ingest.sentry.io/2",
            "https://abc123@o1.ingest.sentry.io",
            "http://abc123@o1.ingest.sentry.io/2",
            "ftp://abc123@o1.ingest.sentry.io/2",
            "https://abc123@o1.ingest.sentry.io/not-a-number",
        ] {
            assert!(!valid_dsn(bad), "{bad}");
        }
    }

    #[test]
    fn the_host_is_what_the_console_shows() {
        assert_eq!(
            host_of("https://abc123@o1.ingest.de.sentry.io/2").as_deref(),
            Some("o1.ingest.de.sentry.io")
        );
        assert_eq!(host_of("garbage"), None);
    }

    #[test]
    fn an_event_leaves_without_the_request_the_user_or_breadcrumbs() {
        let limit = Mutex::new(None);
        let event = Event {
            request: Some(Request {
                url: Some("https://x.test/v1/inbox?token=secret".parse().unwrap()),
                data: Some("a private comment".into()),
                ..Default::default()
            }),
            user: Some(User {
                email: Some("a@b.test".into()),
                ip_address: Some(sentry::protocol::IpAddress::Auto),
                ..Default::default()
            }),
            server_name: Some("host".into()),
            ..Default::default()
        };
        let out = scrub(event, &limit).expect("sent");
        assert!(out.request.is_none());
        assert!(out.user.is_none());
        assert!(out.server_name.is_none());
        assert!(out.breadcrumbs.values.is_empty());
    }

    #[test]
    fn a_loop_of_errors_stops_at_the_cap_for_the_minute() {
        let limit = Mutex::new(None);
        let sent = (0..MAX_PER_MINUTE + 15)
            .filter(|_| scrub(Event::default(), &limit).is_some())
            .count();
        assert_eq!(sent, MAX_PER_MINUTE as usize);
    }

    #[test]
    fn a_new_minute_starts_a_new_count() {
        let limit = Mutex::new(Some(Window {
            since: Instant::now() - Duration::from_secs(61),
            sent: MAX_PER_MINUTE,
        }));
        assert!(scrub(Event::default(), &limit).is_some());
    }
}
