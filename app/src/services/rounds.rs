//! How the inbox rounds that read many accounts go through them (Threads, Mastodon, the history of
//! Facebook and Instagram).
use std::{future::Future, time::Duration};

use futures_util::stream::{FuturesUnordered, StreamExt};
use tokio::{task::JoinHandle, time::Instant};

use crate::database::DbErr;

/// Claims due accounts a chunk at a time and starts their reads, until a claim gives fewer than
/// `chunk` or `budget` is spent, and returns when every read has ended. `claim` stamps the
/// accounts and starts one task for each; the tasks share `places`. The next chunk is claimed as
/// soon as one of those is free, so an account whose network hangs holds its own place and
/// nobody else's, and no more accounts wait claimed than a chunk holds.
pub async fn keep_full<C>(
    (places, chunk): (usize, usize),
    budget: Duration,
    mut claim: impl FnMut() -> C,
) -> Result<(), DbErr>
where
    C: Future<Output = Result<Vec<JoinHandle<()>>, DbErr>>,
{
    let deadline = Instant::now() + budget;
    let mut reads = FuturesUnordered::new();
    let claimed = loop {
        let new = match claim().await {
            Ok(new) => new,
            Err(e) => break Err(e),
        };
        let more = new.len() == chunk;
        reads.extend(new);
        while more && reads.len() >= places {
            reads.next().await;
        }
        if !more || Instant::now() >= deadline {
            break Ok(());
        }
    };
    while reads.next().await.is_some() {}
    claimed
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        Arc, Mutex,
    };

    use tokio::sync::Semaphore;

    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    /// A round over accounts that take this many seconds each, in chunks of 4 with 2 places: when
    /// each started (in the order they did), how many claims it took, and what it gave.
    async fn round(
        takes: Vec<u64>,
        budget: Duration,
        fails_at: usize,
    ) -> (Vec<(usize, u64)>, usize, Result<(), DbErr>, u64) {
        let began = Instant::now();
        let slots = Arc::new(Semaphore::new(2));
        let started = Arc::new(Mutex::new(Vec::new()));
        let ended = Arc::new(AtomicUsize::new(0));
        let mut due = takes.into_iter().enumerate();
        let mut claims = 0;
        let mut taken = 0;
        let done = keep_full((2, 4), budget, || {
            claims += 1;
            let failed = claims == fails_at;
            let chunk: Vec<_> = due.by_ref().take(if failed { 0 } else { 4 }).collect();
            taken += chunk.len();
            let reads = chunk.into_iter().map(|(i, takes)| {
                let (slots, started, ended) = (slots.clone(), started.clone(), ended.clone());
                crate::http::task::spawn(async move {
                    let _slot = slots.acquire().await;
                    let at = began.elapsed().as_secs();
                    started.lock().unwrap().push((i, at));
                    tokio::time::sleep(takes as u32 * SECOND).await;
                    ended.fetch_add(1, SeqCst);
                })
            });
            let reads: Vec<_> = reads.collect();
            async move {
                if failed {
                    return Err(DbErr::Custom("no".into()));
                }
                Ok(reads)
            }
        })
        .await;
        assert_eq!(ended.load(SeqCst), taken, "it waits for every read");
        let started = started.lock().unwrap().clone();
        (started, claims, done, began.elapsed().as_secs())
    }

    #[tokio::test(start_paused = true)]
    async fn an_account_that_hangs_holds_its_own_place_only() {
        let mut takes = vec![1; 10];
        takes[0] = 60;
        let (started, claims, done, took) = round(takes, 45 * SECOND, 0).await;
        // The other place goes on through all the rest, one a second.
        let others: Vec<_> = (1..10).map(|i| (i, i as u64 - 1)).collect();
        assert_eq!(started[2..], others[1..]);
        assert_eq!((claims, took), (3, 60));
        done.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_claimed_past_the_budget_and_what_was_claimed_is_read() {
        let (started, claims, done, _) = round(vec![3; 100], 7 * SECOND, 0).await;
        // The second chunk is claimed at 6 s, a third at 12 s would be too late.
        assert_eq!((started.len(), claims), (8, 2));
        done.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_claim_that_fails_ends_the_round_after_the_reads_that_run() {
        let (started, claims, done, took) = round(vec![1, 9, 1, 1, 1], 45 * SECOND, 2).await;
        assert_eq!((started.len(), claims, took), (4, 2, 9));
        assert!(done.is_err());
    }
}
