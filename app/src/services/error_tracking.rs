//! Sentry error tracking, off until `SENTRY_DSN` is set.
//!
//! What it sends: panics, and `tracing::error!` events (the lines that need a person), each with a stack
//! trace, the release (the commit Railway built) and the environment. What it never sends: request bodies,
//! headers, cookies, the client's address or any user; info and warn lines are not sent at all. At most
//! `MAX_PER_MINUTE` events leave the process in a minute, so one bug in a loop cannot use up the free
//! plan's monthly quota in a day.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use sentry::{protocol::Event, ClientInitGuard, ClientOptions};

const MAX_PER_MINUTE: u32 = 20;

/// Starts Sentry when `SENTRY_DSN` holds a valid DSN; the guard flushes on drop, so keep it for the process's life.
pub fn init() -> Option<ClientInitGuard> {
    let dsn = std::env::var("SENTRY_DSN").ok()?;
    let dsn = dsn.trim();
    if dsn.is_empty() {
        return None;
    }
    let Ok(dsn) = dsn.parse() else {
        // The tracing subscriber is not up yet when this runs, so say it where it will be seen.
        #[allow(clippy::print_stderr)]
        {
            eprintln!("SENTRY_DSN is set but is not a valid DSN: error tracking stays off");
        }
        return None;
    };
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
    let options = options.before_send(|event| scrub(event, &LIMIT));
    Some(sentry::init(options))
}

/// True once `init` has started Sentry, so the subscriber adds its layer only then.
pub fn enabled() -> bool {
    std::env::var("SENTRY_DSN").is_ok_and(|v| v.trim().parse::<sentry::types::Dsn>().is_ok())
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
