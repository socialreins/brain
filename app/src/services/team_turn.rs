//! A team's writes that start by locking the team's row (creates under a cap, role changes, the
//! team's deletion) take turns here before they ask for a connection. They run one after another
//! in the database anyway; waiting there, each held one of the few connections that every other
//! team's requests need, and a handful of them behind one slow delete stopped all of brain.
//! The row lock stays what is right across processes: this only keeps the queue in memory.
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, PoisonError, Weak},
};

use uuid::Uuid;

type Turn = tokio::sync::Mutex<()>;
static TURNS: LazyLock<Mutex<HashMap<Uuid, Weak<Turn>>>> = LazyLock::new(Mutex::default);

/// Waits for `team`'s turn, first come first served; it ends when what this returns is dropped.
/// Take it before the transaction, never inside one, and one at a time.
pub async fn team_turn(team: Uuid) -> tokio::sync::OwnedMutexGuard<()> {
    let turn = {
        let mut turns = TURNS.lock().unwrap_or_else(PoisonError::into_inner);
        turns.retain(|_, turn| turn.strong_count() > 0);
        let turn: Arc<Turn> = turns.get(&team).and_then(Weak::upgrade).unwrap_or_default();
        turns.insert(team, Arc::downgrade(&turn));
        turn
    };
    turn.lock_owned().await
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const SOON: Duration = Duration::from_millis(50);

    #[tokio::test]
    async fn a_team_has_one_turn_and_another_team_its_own() {
        let (one, two) = (Uuid::now_v7(), Uuid::now_v7());
        let first = team_turn(one).await;
        assert!(tokio::time::timeout(SOON, team_turn(one)).await.is_err());
        tokio::time::timeout(SOON, team_turn(two))
            .await
            .expect("another team does not wait");
        drop(first);
        tokio::time::timeout(SOON, team_turn(one))
            .await
            .expect("the turn ended");
    }

    #[tokio::test]
    async fn an_ended_turn_leaves_nothing_behind() {
        let team = Uuid::now_v7();
        drop(team_turn(team).await);
        let _other = team_turn(Uuid::now_v7()).await;
        assert!(!TURNS.lock().unwrap().contains_key(&team));
    }
}
