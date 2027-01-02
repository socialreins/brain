//! What a network said about a post, kept in memory for a while: a post's comments come many at
//! once and all need the same answer. Those who ask while it is on its way share that one call and
//! its outcome; a failure is told to them and then forgotten, so the next one asks again.
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use tokio::{sync::OnceCell, time::Instant};
use uuid::Uuid;

/// Answers held at most; the oldest goes first.
const MOST: usize = 1000;

struct Asked<T> {
    at: Instant,
    /// The answer and until when it holds; `None` for a failure.
    answer: Arc<OnceCell<Option<(T, Instant)>>>,
}

/// Answers by connected account and the network's id of the post.
pub struct LookedUp<T>(Mutex<HashMap<(Uuid, String), Asked<T>>>);

impl<T> Default for LookedUp<T> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<T: Clone> LookedUp<T> {
    /// What `ask` answers for `post`, from memory when it was asked already. `ask` says for how
    /// long its answer holds, or `None` when it failed.
    pub async fn get(
        &self,
        account: Uuid,
        post: &str,
        ask: impl Future<Output = Option<(T, Duration)>>,
    ) -> Option<T> {
        let key = (account, post.to_owned());
        let answer = {
            let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            let over = |a: &Asked<T>| match a.answer.get() {
                Some(Some((_, until))) => *until <= now,
                Some(None) => true,
                None => false,
            };
            if kept.get(&key).is_some_and(over) {
                kept.remove(&key);
            }
            if !kept.contains_key(&key) && kept.len() >= MOST {
                let oldest = kept.iter().min_by_key(|(_, a)| a.at);
                if let Some(oldest) = oldest.map(|(k, _)| k.clone()) {
                    kept.remove(&oldest);
                }
            }
            let new = || Asked {
                at: now,
                answer: Arc::default(),
            };
            kept.entry(key).or_insert_with(new).answer.clone()
        };
        let ask = async { ask.await.map(|(got, holds)| (got, Instant::now() + holds)) };
        let got = answer.get_or_init(|| ask).await;
        got.as_ref().map(|(got, _)| got.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    use super::*;

    const HOLDS: Duration = Duration::from_secs(600);

    /// Asks for `post`; the call takes a second, is counted, and answers `says`.
    async fn ask(
        kept: &LookedUp<u32>,
        calls: &AtomicUsize,
        (account, post): (Uuid, &str),
        says: Option<u32>,
    ) -> Option<u32> {
        let call = async {
            calls.fetch_add(1, SeqCst);
            tokio::time::sleep(Duration::from_secs(1)).await;
            says.map(|s| (s, HOLDS))
        };
        kept.get(account, post, call).await
    }

    #[tokio::test(start_paused = true)]
    async fn many_at_once_share_one_call_and_its_answer_holds_for_its_time() {
        let (kept, calls) = (LookedUp::default(), AtomicUsize::new(0));
        let post = (Uuid::now_v7(), "1");
        let all = (0..200).map(|_| ask(&kept, &calls, post, Some(7)));
        let got = futures_util::future::join_all(all).await;
        assert!(got.iter().all(|g| *g == Some(7)));
        assert_eq!(calls.load(SeqCst), 1);
        tokio::time::advance(HOLDS - Duration::from_secs(1)).await;
        assert_eq!(ask(&kept, &calls, post, Some(8)).await, Some(7));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(ask(&kept, &calls, post, Some(8)).await, Some(8));
        assert_eq!(calls.load(SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_is_shared_by_those_who_waited_and_not_kept() {
        let (kept, calls) = (LookedUp::default(), AtomicUsize::new(0));
        let post = (Uuid::now_v7(), "1");
        let began = Instant::now();
        let all = (0..6).map(|_| ask(&kept, &calls, post, None));
        let got = futures_util::future::join_all(all).await;
        assert!(got.iter().all(Option::is_none));
        assert_eq!(calls.load(SeqCst), 1);
        assert_eq!(began.elapsed(), Duration::from_secs(1), "not one by one");
        assert_eq!(ask(&kept, &calls, post, Some(7)).await, Some(7));
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_is_one_accounts_and_only_so_many_are_held() {
        let (kept, calls) = (LookedUp::default(), AtomicUsize::new(0));
        let (one, other) = (Uuid::now_v7(), Uuid::now_v7());
        assert_eq!(ask(&kept, &calls, (one, "1"), Some(1)).await, Some(1));
        assert_eq!(ask(&kept, &calls, (other, "1"), Some(2)).await, Some(2));
        for post in 0..MOST {
            ask(&kept, &calls, (other, &format!("p{post}")), Some(3)).await;
        }
        assert_eq!(kept.0.lock().unwrap().len(), MOST);
        // The oldest went, so it is asked for again.
        assert_eq!(ask(&kept, &calls, (one, "1"), Some(4)).await, Some(4));
    }
}
