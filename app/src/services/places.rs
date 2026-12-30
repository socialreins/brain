//! Places for work that waits on a network, shared by every account: at most `ALL` at once in the
//! process, and never all of them for one account. An account starts with `START`. Each piece of
//! its work that ends quickly earns it one more, up to `MOST`, so a busy account is served nearly
//! as fast as when it could take every place; work that ends slowly takes one away. An account
//! whose network hangs ends nothing, so it stays where it is and the others go on.
//!
//! Work starts in the order it came, for each account. What waits is held in memory only: the
//! caller must have it stored, and something that takes it up after a restart.
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use tokio::{sync::Semaphore, time::Instant};
use uuid::Uuid;

const ALL: usize = 8;
const START: usize = 2;
const MOST: usize = 6;
/// Quick: less than this for each item. A call that hangs until a limit is never quick.
const QUICK: Duration = Duration::from_secs(5);

struct Account {
    free: Semaphore,
    size: Mutex<usize>,
}

pub struct Places {
    all: Semaphore,
    /// Accounts with work running or waiting; the last one out removes its row.
    accounts: Mutex<HashMap<Uuid, Arc<Account>>>,
}

impl Default for Places {
    fn default() -> Self {
        Self {
            all: Semaphore::new(ALL),
            accounts: Mutex::default(),
        }
    }
}

impl Places {
    /// Runs `work` once `account` and the process have a place for it. `work` answers how many
    /// items it handled; none (someone else did them) says nothing about the account's network.
    pub async fn run<F: Future<Output = usize>>(&self, account: Uuid, work: impl FnOnce() -> F) {
        let mine = {
            let mut accounts = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
            let new = || {
                Arc::new(Account {
                    free: Semaphore::new(START),
                    size: Mutex::new(START),
                })
            };
            accounts.entry(account).or_insert_with(new).clone()
        };
        // The account's own place first: work that waits for it holds none of the shared ones.
        // Neither semaphore is ever closed.
        let mut place = mine.free.acquire().await.ok();
        let turn = self.all.acquire().await;
        let started = Instant::now();
        // Made only now, and on the heap: thousands may wait, and its state is tens of kilobytes.
        let items = Box::pin(work()).await;
        drop(turn);
        if items > 0 {
            let quick = started.elapsed() < QUICK * u32::try_from(items).unwrap_or(u32::MAX);
            let mut size = mine.size.lock().unwrap_or_else(PoisonError::into_inner);
            if quick && *size < MOST {
                *size += 1;
                mine.free.add_permits(1);
            } else if !quick && *size > START {
                *size -= 1;
                if let Some(place) = place.take() {
                    place.forget();
                }
            }
        }
        drop(place);
        // Let go under the lock, so the last of several that end together sees it is the last.
        let mut accounts = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
        drop(mine);
        if accounts
            .get(&account)
            .is_some_and(|a| Arc::strong_count(a) == 1)
        {
            accounts.remove(&account);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    use super::*;
    use crate::http::task::spawn;

    const SECOND: Duration = Duration::from_secs(1);

    /// Runs `n` pieces of work of `each` for `account`; the counter holds how many have started.
    fn start(places: &Arc<Places>, account: Uuid, n: usize, each: Duration) -> Arc<AtomicUsize> {
        let started = Arc::new(AtomicUsize::new(0));
        for _ in 0..n {
            let (places, started) = (places.clone(), started.clone());
            spawn(async move {
                let work = || async {
                    started.fetch_add(1, SeqCst);
                    tokio::time::sleep(each).await;
                    1
                };
                places.run(account, work).await;
            });
        }
        started
    }

    #[tokio::test(start_paused = true)]
    async fn three_accounts_that_hang_leave_places_for_the_others() {
        let places = Arc::new(Places::default());
        let hang = 1000 * SECOND;
        let hung: Vec<_> = (0..3)
            .map(|_| start(&places, Uuid::now_v7(), 8, hang))
            .collect();
        tokio::time::sleep(SECOND).await;
        assert!(hung.iter().all(|h| h.load(SeqCst) == START));
        let other = start(&places, Uuid::now_v7(), 4, SECOND);
        tokio::time::sleep(3 * SECOND).await;
        assert_eq!(other.load(SeqCst), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn a_quick_account_earns_places_but_never_all_and_loses_them_when_it_slows() {
        let places = Arc::new(Places::default());
        let busy = Uuid::now_v7();
        let quick = start(&places, busy, 20, SECOND);
        // 2, then 4, then 6 at once.
        tokio::time::sleep(SECOND / 2).await;
        for started in [2, 6, 12, 18] {
            assert_eq!(quick.load(SeqCst), started);
            tokio::time::sleep(SECOND).await;
        }
        let slow = start(&places, busy, 40, 10 * SECOND);
        tokio::time::sleep(5 * SECOND).await;
        assert_eq!(
            slow.load(SeqCst),
            MOST,
            "two places are left for the others"
        );
        // Each slow end takes one place away, down to the two it began with.
        tokio::time::sleep(10 * SECOND).await;
        let before = slow.load(SeqCst);
        tokio::time::sleep(10 * SECOND).await;
        assert_eq!(slow.load(SeqCst) - before, START);
    }

    #[tokio::test(start_paused = true)]
    async fn many_accounts_share_the_places_and_work_starts_in_the_order_it_came() {
        let places = Arc::new(Places::default());
        let all: Vec<_> = (0..10)
            .map(|_| start(&places, Uuid::now_v7(), 2, 3 * SECOND))
            .collect();
        tokio::time::sleep(SECOND).await;
        assert_eq!(all.iter().map(|s| s.load(SeqCst)).sum::<usize>(), ALL);
        tokio::time::sleep(20 * SECOND).await;
        assert!(places.accounts.lock().unwrap().is_empty(), "no row stays");

        let (order, one) = (Arc::new(Mutex::new(Vec::new())), Uuid::now_v7());
        for i in 0..12 {
            let (places, order) = (places.clone(), order.clone());
            spawn(async move {
                let work = || async {
                    order.lock().unwrap().push(i);
                    tokio::time::sleep(SECOND).await;
                    1
                };
                places.run(one, work).await;
            });
        }
        tokio::time::sleep(20 * SECOND).await;
        assert_eq!(*order.lock().unwrap(), (0..12).collect::<Vec<_>>());
    }

    #[tokio::test(start_paused = true)]
    async fn work_that_found_nothing_to_do_earns_no_place() {
        let places = Arc::new(Places::default());
        let account = Uuid::now_v7();
        let hung = start(&places, account, 1, 1000 * SECOND);
        for _ in 0..5 {
            places.run(account, || async { 0 }).await;
        }
        let more = start(&places, account, 8, 1000 * SECOND);
        tokio::time::sleep(SECOND).await;
        assert_eq!(hung.load(SeqCst) + more.load(SeqCst), START);
    }
}
