//! The scheduler's runner: a round runs now and then every period, each as a task of its own
//! inside the application's scope. What runs is listed in `console::kernel`; each
//! round is a module of `jobs::scheduled`. Several replicas run the same rounds: each round
//! takes its own advisory lock or claims its rows, so one of them does the work.
use std::time::Duration;

use crate::state::AppState;

/// The longest wait after panics in a row.
const BACKOFF_MAX: Duration = Duration::from_secs(300);

/// Far longer than any round takes (they budget minutes for themselves).
const MAX_ROUND: Duration = Duration::from_secs(60 * 60);

/// How long to wait after the `panics`-th panic in a row: one period, doubling, up to
/// `BACKOFF_MAX` (the next tick still waits out its own period). A round that always panics
/// is retried slower and slower, never in a hot loop.
fn backoff(period: Duration, panics: u32) -> Duration {
    period
        .saturating_mul(2u32.saturating_pow(panics.saturating_sub(1)))
        .min(BACKOFF_MAX)
}

/// Runs `round(state)` now and then every `period` (a late round delays the next), each round
/// as its own task: a panic is logged as an error with the loop's `name` and the loop waits a
/// bounded back-off and carries on, instead of ending for good with `/health` still ok.
/// Dropping the returned future (the runtime stopping) aborts the round with it. Rounds are
/// not waited for beyond their own return: a round that starts longer work spawns it itself.
///
/// A round that runs for `MAX_ROUND` is stuck (a database host that vanished without closing its
/// connections never answers): it is aborted, as a crash would end it, and the next one starts.
pub(crate) async fn every<S, F, Fut>(
    name: &'static str,
    when: (Duration, Duration),
    state: S,
    round: F,
) where
    S: Clone,
    F: Fn(S) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let round = move |state| {
        let work = round(state);
        async move {
            work.await;
            None
        }
    };
    every_or_at(name, when, state, round).await
}

/// `every`, but a round may answer when the next one starts, instead of `period` after it.
pub(crate) async fn every_or_at<S, F, Fut>(
    name: &'static str,
    (delay, period): (Duration, Duration),
    state: S,
    round: F,
) where
    S: Clone,
    F: Fn(S) -> Fut,
    Fut: std::future::Future<Output = Option<tokio::time::Instant>> + Send + 'static,
{
    super::ticks::register(name, period, delay, chrono::Utc::now());
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + delay, period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut panics: u32 = 0;
    loop {
        tick.tick().await;
        // A JoinSet, not `tokio::spawn`: dropping it aborts the round.
        let mut run = tokio::task::JoinSet::new();
        run.spawn(round(state.clone()));
        let Ok(done) = tokio::time::timeout(MAX_ROUND, run.join_next()).await else {
            tracing::error!(job = name, "background round stuck, aborted");
            continue;
        };
        match done {
            Some(Err(e)) => {
                panics = panics.saturating_add(1);
                tracing::error!(job = name, error = %e, consecutive_panics = panics, "background round panicked");
                tokio::time::sleep(backoff(period, panics)).await;
            }
            done => {
                panics = 0;
                super::ticks::finished(name, chrono::Utc::now());
                if let Some(Ok(Some(at))) = done {
                    tick.reset_at(at);
                }
            }
        }
    }
}

pub struct Schedule {
    app: AppState,
}

impl Schedule {
    pub fn new(app: AppState) -> Self {
        Self { app }
    }

    /// Starts a round: `handle` now (after its stagger) and then every `period`.
    pub fn job<F, Fut>(&self, name: &'static str, period: Duration, handle: F)
    where
        F: Fn(AppState) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        start(name, period, &self.app, handle);
    }

    pub fn app(&self) -> &AppState {
        &self.app
    }
}

fn start<F, Fut>(name: &'static str, period: Duration, app: &AppState, round: F)
where
    F: Fn(AppState) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    static STARTED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = STARTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    tokio::spawn(every(
        name,
        (stagger(n), period),
        app.clone(),
        in_scope(round),
    ));
}

/// A round that runs in the Laravel application's scope (`AppState::within`), so the Laravel
/// models and database helpers work in it as they do in a request. The rounds start before the
/// application is built, and a round that began without it would run, and spawn its tasks,
/// with no scope for good (the models panic): it waits for the application first.
pub(crate) fn in_scope<F, Fut, T>(
    round: F,
) -> impl Fn(AppState) -> std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send>>
where
    F: Fn(AppState) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    move |app: AppState| {
        let work = round(app.clone());
        Box::pin(async move {
            app.built().await;
            app.within(work).await
        })
    }
}

/// How long the `n`-th job started waits before its first round: 2 seconds each, back to none
/// after `STAGGER_JOBS`, so the minute loops do not all take a database connection in the same
/// second (reliability review 1). The publish loop is not staggered: it starts at once.
fn stagger(n: u32) -> Duration {
    STAGGER_STEP * (n % STAGGER_JOBS)
}

const STAGGER_STEP: Duration = Duration::from_secs(2);
const STAGGER_JOBS: u32 = 25;

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicU32, Ordering::SeqCst},
        Arc,
    };

    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[tokio::test]
    async fn a_panicking_round_does_not_end_the_loop() {
        let rounds = Arc::new(AtomicU32::new(0));
        let job = tokio::spawn(every(
            "test",
            (Duration::ZERO, 5 * MS),
            rounds.clone(),
            |rounds| async move {
                // The first round panics, the ones after it count.
                if rounds.fetch_add(1, SeqCst) == 0 {
                    panic!("boom");
                }
            },
        ));
        // Waits for the rounds, not for a fixed time: a loaded runner can take long over a panic.
        tokio::time::timeout(5000 * MS, async {
            while rounds.load(SeqCst) < 3 {
                tokio::time::sleep(5 * MS).await;
            }
        })
        .await
        .expect("rounds after the panic did not run");
        assert!(!job.is_finished(), "the loop ended");
        job.abort();
    }

    #[tokio::test]
    async fn a_round_that_returns_ticks_and_one_that_panics_does_not() {
        let ok = tokio::spawn(every(
            "tick test ok",
            (Duration::ZERO, 5 * MS),
            (),
            |()| async {},
        ));
        let bad = tokio::spawn(every(
            "tick test panic",
            (Duration::ZERO, 5 * MS),
            (),
            |()| async {
                panic!("boom");
            },
        ));
        tokio::time::sleep(150 * MS).await;
        let rounds = super::super::ticks::rounds();
        let named = |n: &str| rounds.iter().find(|r| r.name == n).unwrap().clone();
        assert!(
            named("tick test ok").last.is_some(),
            "a returned round ticks"
        );
        assert_eq!(named("tick test panic").last, None, "a panic does not");
        ok.abort();
        bad.abort();
    }

    #[tokio::test]
    async fn stopping_the_loop_aborts_the_round() {
        struct Dropped(Arc<AtomicU32>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.fetch_add(1, SeqCst);
            }
        }
        let started = Arc::new(AtomicU32::new(0));
        let dropped = Arc::new(AtomicU32::new(0));
        let job = tokio::spawn(every(
            "test",
            (Duration::ZERO, 5 * MS),
            (started.clone(), dropped.clone()),
            |(started, dropped)| async move {
                let _guard = Dropped(dropped);
                started.fetch_add(1, SeqCst);
                tokio::time::sleep(Duration::from_secs(3600)).await;
            },
        ));
        tokio::time::sleep(50 * MS).await;
        assert_eq!(started.load(SeqCst), 1);
        job.abort();
        let _ = job.await;
        tokio::time::sleep(50 * MS).await;
        assert_eq!(dropped.load(SeqCst), 1, "the round outlived the loop");
        assert_eq!(started.load(SeqCst), 1, "a round started after the stop");
    }

    #[tokio::test(start_paused = true)]
    async fn a_stuck_round_is_aborted_and_the_next_one_runs() {
        let started = Arc::new(AtomicU32::new(0));
        let job = tokio::spawn(every(
            "test",
            (Duration::ZERO, 60 * 1000 * MS),
            started.clone(),
            |started| async move {
                started.fetch_add(1, SeqCst);
                std::future::pending::<()>().await;
            },
        ));
        tokio::time::sleep(MAX_ROUND / 2).await;
        assert_eq!(started.load(SeqCst), 1);
        tokio::time::sleep(MAX_ROUND).await;
        assert_eq!(started.load(SeqCst), 2);
        job.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_round_can_say_when_the_next_one_starts() {
        let began = tokio::time::Instant::now();
        let rounds = Arc::new(std::sync::Mutex::new(Vec::new()));
        let job = tokio::spawn(every_or_at(
            "test",
            (Duration::ZERO, 60 * 1000 * MS),
            rounds.clone(),
            move |rounds| async move {
                let mut rounds = rounds.lock().unwrap();
                rounds.push(began.elapsed().as_secs());
                // The first asks for the 7th second, the rest leave it to the period.
                (rounds.len() == 1).then(|| began + 7 * 1000 * MS)
            },
        ));
        tokio::time::sleep(130 * 1000 * MS).await;
        assert_eq!(*rounds.lock().unwrap(), [0, 7, 67, 127]);
        job.abort();
    }

    #[tokio::test]
    async fn a_delayed_loop_waits_before_its_first_round() {
        let rounds = Arc::new(AtomicU32::new(0));
        let job = tokio::spawn(every(
            "test",
            (200 * MS, 5 * MS),
            rounds.clone(),
            |rounds| async move {
                rounds.fetch_add(1, SeqCst);
            },
        ));
        tokio::time::sleep(100 * MS).await;
        assert_eq!(rounds.load(SeqCst), 0, "a round before the delay");
        tokio::time::sleep(400 * MS).await;
        assert!(rounds.load(SeqCst) >= 2, "no rounds after the delay");
        job.abort();
    }

    #[test]
    fn jobs_start_two_seconds_apart_and_the_offset_is_bounded() {
        assert_eq!(stagger(0), Duration::ZERO);
        assert_eq!(stagger(1), Duration::from_secs(2));
        assert_eq!(stagger(24), Duration::from_secs(48));
        assert_eq!(stagger(25), Duration::ZERO);
        // The minute loops do not share a second.
        let mut seconds: Vec<_> = (0..20).map(stagger).collect();
        seconds.dedup();
        assert_eq!(seconds.len(), 20);
        assert!(seconds.iter().all(|s| *s < Duration::from_secs(60)));
    }

    #[test]
    fn the_wait_after_panics_doubles_and_is_bounded() {
        let min = Duration::from_secs(60);
        assert_eq!(backoff(min, 1), min);
        assert_eq!(backoff(min, 2), 2 * min);
        assert_eq!(backoff(min, 3), 4 * min);
        assert_eq!(backoff(min, 4), BACKOFF_MAX);
        assert_eq!(backoff(min, u32::MAX), BACKOFF_MAX);
        assert_eq!(backoff(Duration::from_secs(24 * 3600), 1), BACKOFF_MAX);
    }
}
