//! Places for work that waits on a network, shared by every account: at most `ALL` at once in the
//! process, and never all of them for one account. An account starts with `START`. Each piece of
//! its work that ends quickly earns it one more, up to `MOST`, so a busy account is served nearly
//! as fast as when it could take every place; work that ends slowly takes one away. An account
//! whose network hangs ends nothing, so it stays where it is and the others go on.
//!
//! Many accounts may hang at once. Work that has run for `QUICK` therefore leaves its shared
//! place to the next and goes on (`Shared::hold`), at most `SPARE` at a time; it keeps the place
//! of its account.
//!
//! Work starts in the order it came, for each account. What waits is held in memory only: the
//! caller must have it stored, and something that takes it up after a restart.
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use tokio::{
    sync::{Semaphore, SemaphorePermit},
    time::{sleep, timeout, Instant},
};
use uuid::Uuid;

use crate::database::{ConnectionTrait, DatabaseConnection};

const ALL: usize = 8;
const START: usize = 2;
const MOST: usize = 6;
/// Quick: less than this for each item. A call that hangs until a limit is never quick.
const QUICK: Duration = Duration::from_secs(5);
/// Slow work that goes on without a shared place. It waits on a network and holds no database
/// connection meanwhile; the limit is for when all of it goes on in the same moment.
const SPARE: usize = 64;

/// The database is well when it answers within this.
const WELL: Duration = Duration::from_millis(100);

/// Whether the database answers quickly, a free connection to it included.
pub async fn well(db: DatabaseConnection) -> bool {
    let asked = Instant::now();
    db.execute_unprepared("SELECT 1").await.is_ok() && asked.elapsed() < WELL
}

/// The places every account shares.
pub struct Shared {
    places: Semaphore,
    spare: Semaphore,
}

impl Shared {
    pub const fn new(places: usize) -> Self {
        Self {
            places: Semaphore::const_new(places),
            spare: Semaphore::const_new(SPARE),
        }
    }

    /// A place, once one is free (the semaphore is never closed).
    pub async fn place(&self) -> Option<SemaphorePermit<'_>> {
        self.places.acquire().await.ok()
    }

    /// Runs `work` to its end, whatever its time: it is never cut short. Its `place` goes to the
    /// next one when it ends, or once it is slow and there is a spare one for it. Not while the
    /// database is what makes it slow (`well`): more work at once would only wait longer for a
    /// connection, and fail.
    pub async fn hold<W: Future + Unpin, D: Future<Output = bool>>(
        &self,
        place: Option<SemaphorePermit<'_>>,
        well: impl Fn() -> D,
        mut work: W,
    ) -> W::Output {
        if let Ok(done) = timeout(QUICK, &mut work).await {
            return done;
        }
        let leave = async {
            while !well().await {
                sleep(QUICK).await;
            }
            self.spare.acquire().await
        };
        let _spare = tokio::select! {
            biased;
            done = &mut work => return done,
            spare = leave => spare,
        };
        drop(place);
        work.await
    }
}

struct Account {
    free: Semaphore,
    size: Mutex<usize>,
}

pub struct Places {
    all: Shared,
    /// Accounts with work running or waiting; the last one out removes its row.
    accounts: Mutex<HashMap<Uuid, Arc<Account>>>,
}

impl Default for Places {
    fn default() -> Self {
        Self {
            all: Shared::new(ALL),
            accounts: Mutex::default(),
        }
    }
}

impl Places {
    /// Runs `work` once `account` and the process have a place for it. `work` answers how many
    /// items it handled; none (someone else did them) says nothing about the account's network.
    pub async fn run<F: Future<Output = usize>, D: Future<Output = bool>>(
        &self,
        account: Uuid,
        well: impl Fn() -> D,
        work: impl FnOnce() -> F,
    ) {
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
        // It is never closed.
        let mut place = mine.free.acquire().await.ok();
        let turn = self.all.place().await;
        let started = Instant::now();
        // Made only now, and on the heap: thousands may wait, and its state is tens of kilobytes.
        let items = self.all.hold(turn, well, Box::pin(work())).await;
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
                places.run(account, || async { true }, work).await;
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
    async fn many_accounts_that_hang_leave_the_shared_places_and_only_so_many_go_on() {
        let places = Arc::new(Places::default());
        let hang = 1000 * SECOND;
        let started = |all: &[Arc<AtomicUsize>]| all.iter().map(|h| h.load(SeqCst)).sum::<usize>();
        let hung: Vec<_> = (0..10)
            .map(|_| start(&places, Uuid::now_v7(), 8, hang))
            .collect();
        tokio::time::sleep(SECOND).await;
        assert_eq!(started(&hung), ALL);
        let other = start(&places, Uuid::now_v7(), 4, SECOND);
        tokio::time::sleep(3 * QUICK).await;
        assert_eq!(other.load(SeqCst), 4);
        assert!(
            hung.iter().all(|h| h.load(SeqCst) == START),
            "each account keeps its own places"
        );
        // Far more than there are spare places: the rest waits as before.
        let more: Vec<_> = (0..60)
            .map(|_| start(&places, Uuid::now_v7(), 8, hang))
            .collect();
        tokio::time::sleep(100 * QUICK).await;
        assert_eq!(started(&hung) + started(&more), ALL + SPARE);
    }

    #[tokio::test(start_paused = true)]
    async fn slow_work_keeps_its_place_while_the_database_is_what_is_slow() {
        let places = Arc::new(Places::default());
        let well = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(AtomicUsize::new(0));
        for _ in 0..12 {
            let (places, well, started) = (places.clone(), well.clone(), started.clone());
            spawn(async move {
                let answers = || {
                    let well = well.clone();
                    async move { well.load(SeqCst) == 1 }
                };
                let work = || async {
                    started.fetch_add(1, SeqCst);
                    tokio::time::sleep(100 * SECOND).await;
                    1
                };
                places.run(Uuid::now_v7(), answers, work).await;
            });
        }
        tokio::time::sleep(10 * QUICK).await;
        assert_eq!(
            started.load(SeqCst),
            ALL,
            "no more work for a slow database"
        );
        // It is well again, and the work still waits on its network.
        well.store(1, SeqCst);
        tokio::time::sleep(2 * QUICK).await;
        assert_eq!(started.load(SeqCst), 12);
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
                places.run(one, || async { true }, work).await;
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
            places.run(account, || async { true }, || async { 0 }).await;
        }
        let more = start(&places, account, 8, 1000 * SECOND);
        tokio::time::sleep(SECOND).await;
        assert_eq!(hung.load(SeqCst) + more.load(SeqCst), START);
    }
}
