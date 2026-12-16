//! When each scheduler round last finished a tick, kept in memory so the admin's diagnostics page
//! (`services::diagnostics`) can say that a loop has stopped. Every replica keeps its own record of
//! its own loops: nothing here is stored. A round that panics does not tick, so it goes stale.
use std::{sync::Mutex, time::Duration};

use chrono::{DateTime, Utc};

/// A loop that ran no round for this many of its periods (plus `GRACE`) counts as stale: a late
/// round delays the next one, so one missed period is not a failure.
const PERIODS: u32 = 3;
/// Added to the allowed silence, so a slow first round or a short period is not flagged.
const GRACE: Duration = Duration::from_secs(60);

/// One loop of the scheduler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Round {
    pub name: &'static str,
    pub period: Duration,
    /// When its first round was due: the start of the loop and its stagger.
    pub due: DateTime<Utc>,
    /// When a round last returned, `None` before the first.
    pub last: Option<DateTime<Utc>>,
}

impl Round {
    /// No round has finished for longer than `PERIODS` periods and `GRACE`, counted from the last
    /// tick or, before the first, from when it was due.
    pub fn stale(&self, now: DateTime<Utc>) -> bool {
        let since = self.last.unwrap_or(self.due);
        let allowed = self.period.saturating_mul(PERIODS).saturating_add(GRACE);
        chrono::Duration::from_std(allowed).is_ok_and(|allowed| now - since > allowed)
    }
}

static ROUNDS: Mutex<Vec<Round>> = Mutex::new(Vec::new());

fn rounds_locked() -> std::sync::MutexGuard<'static, Vec<Round>> {
    ROUNDS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A loop starts: its first round is due `delay` after `now`. Registering a name again (a test
/// that restarts a loop) replaces the earlier record.
pub fn register(name: &'static str, period: Duration, delay: Duration, now: DateTime<Utc>) {
    let due = now + chrono::Duration::from_std(delay).unwrap_or_default();
    let round = Round {
        name,
        period,
        due,
        last: None,
    };
    let mut rounds = rounds_locked();
    match rounds.iter_mut().find(|r| r.name == name) {
        Some(known) => *known = round,
        None => rounds.push(round),
    }
}

/// A round of `name` returned at `now`.
pub fn finished(name: &'static str, now: DateTime<Utc>) {
    if let Some(round) = rounds_locked().iter_mut().find(|r| r.name == name) {
        round.last = Some(now);
    }
}

/// Every loop that started, in the order they started.
pub fn rounds() -> Vec<Round> {
    rounds_locked().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    fn find(name: &str) -> Round {
        rounds().into_iter().find(|r| r.name == name).unwrap()
    }

    #[test]
    fn a_loop_is_recorded_when_it_starts_and_when_a_round_returns() {
        register(
            "ticks test a",
            Duration::from_secs(60),
            Duration::from_secs(4),
            at(0),
        );
        let started = find("ticks test a");
        assert_eq!(started.due, at(4));
        assert_eq!(started.last, None);
        finished("ticks test a", at(70));
        assert_eq!(find("ticks test a").last, Some(at(70)));
        // A name nobody started is ignored.
        finished("ticks test never started", at(70));
        assert!(rounds()
            .iter()
            .all(|r| r.name != "ticks test never started"));
    }

    #[test]
    fn starting_a_name_again_replaces_it_and_keeps_one_row() {
        let period = Duration::from_secs(60);
        register("ticks test b", period, Duration::ZERO, at(0));
        finished("ticks test b", at(60));
        register("ticks test b", period, Duration::ZERO, at(100));
        let all: Vec<_> = rounds()
            .into_iter()
            .filter(|r| r.name == "ticks test b")
            .collect();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].last, None);
        assert_eq!(all[0].due, at(100));
    }

    fn round(last: Option<i64>) -> Round {
        Round {
            name: "x",
            period: Duration::from_secs(60),
            due: at(0),
            last: last.map(at),
        }
    }

    #[test]
    fn a_loop_is_stale_after_three_periods_and_a_grace_with_no_round() {
        // Allowed silence for a minute loop: 3 x 60 s + 60 s = 240 s.
        assert!(!round(Some(1000)).stale(at(1000 + 240)));
        assert!(round(Some(1000)).stale(at(1000 + 241)));
        // Before its first round it counts from when it was due.
        assert!(!round(None).stale(at(240)));
        assert!(round(None).stale(at(241)));
        // A fresh tick resets it.
        assert!(!round(Some(5000)).stale(at(5100)));
    }

    #[test]
    fn a_daily_loop_is_given_three_days() {
        let daily = Round {
            name: "daily",
            period: Duration::from_secs(24 * 3600),
            due: at(0),
            last: Some(at(0)),
        };
        assert!(!daily.stale(at(3 * 24 * 3600 + 60)));
        assert!(daily.stale(at(3 * 24 * 3600 + 61)));
    }
}
