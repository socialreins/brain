//! A team's writes that start by locking the team's row (creates under a cap, role changes, the
//! team's deletion) take turns here before they ask for a connection. They run one after another
//! in the database anyway; waiting there, each held one of the few connections that every other
//! team's requests need, and a handful of them behind one slow delete stopped all of brain.
//! The row lock stays what is right across processes: this only keeps the queue in memory.
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, PoisonError, Weak},
    time::Duration,
};

use uuid::Uuid;

type Turn = tokio::sync::Mutex<()>;

/// Under the 10 seconds after which the web app gives up: a write saved later than that would be
/// made twice by the person who saw an error and tried again.
const LONGEST_WAIT: Duration = Duration::from_secs(8);

/// The wait for a team's turn took longer than `LONGEST_WAIT`: nothing is wrong with the write.
#[derive(Clone, Copy, Debug)]
pub struct TeamBusy;

impl std::fmt::Display for TeamBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("waited too long behind another write of the team")
    }
}

impl std::error::Error for TeamBusy {}

static TURNS: LazyLock<Mutex<HashMap<Uuid, Weak<Turn>>>> = LazyLock::new(Mutex::default);

/// Waits for `team`'s turn, first come first served; it ends when what this returns is dropped.
/// Take it before the transaction, never inside one, and one at a time. `TeamBusy` after
/// `LONGEST_WAIT`, as when no connection is free: nothing is written then.
pub async fn team_turn(team: Uuid) -> laravel::Result<tokio::sync::OwnedMutexGuard<()>> {
    let turn = {
        let mut turns = TURNS.lock().unwrap_or_else(PoisonError::into_inner);
        turns.retain(|_, turn| turn.strong_count() > 0);
        let turn: Arc<Turn> = turns.get(&team).and_then(Weak::upgrade).unwrap_or_default();
        turns.insert(team, Arc::downgrade(&turn));
        turn
    };
    let turn = tokio::time::timeout(LONGEST_WAIT, turn.lock_owned()).await;
    Ok(turn.map_err(|_| TeamBusy)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOON: Duration = Duration::from_millis(50);

    #[tokio::test]
    async fn a_team_has_one_turn_and_another_team_its_own() {
        let (one, two) = (Uuid::now_v7(), Uuid::now_v7());
        let first = team_turn(one).await.unwrap();
        assert!(tokio::time::timeout(SOON, team_turn(one)).await.is_err());
        tokio::time::timeout(SOON, team_turn(two))
            .await
            .expect("another team does not wait")
            .unwrap();
        drop(first);
        tokio::time::timeout(SOON, team_turn(one))
            .await
            .expect("the turn ended")
            .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_ends_before_the_web_app_gives_up() {
        let team = Uuid::now_v7();
        let first = team_turn(team).await.unwrap();
        let start = tokio::time::Instant::now();
        assert!(team_turn(team).await.unwrap_err().is::<TeamBusy>());
        assert!(start.elapsed() < Duration::from_secs(10));
        drop(first);
        assert!(team_turn(team).await.is_ok());
    }

    #[tokio::test]
    async fn an_ended_turn_leaves_nothing_behind() {
        let team = Uuid::now_v7();
        drop(team_turn(team).await.unwrap());
        let _other = team_turn(Uuid::now_v7()).await.unwrap();
        assert!(!TURNS.lock().unwrap().contains_key(&team));
    }
}
