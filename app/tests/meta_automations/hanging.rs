//! A Page whose calls to Meta hang keeps nobody else waiting: other Pages are still answered, the
//! Bluesky round still ends, and what hung goes out once.
use app::models::SocialAccount;
use app::services::{automations, inbox};
use serde_json::{json, Value};
use serial_test::serial;
use std::{sync::atomic::Ordering::SeqCst, time::Duration};
use uuid::Uuid;

use super::support::*;

/// Answers every DM of the team, on any of its Pages.
async fn answer_dms(e: &Env, pages: &[&SocialAccount]) {
    let ids: Vec<Uuid> = pages.iter().map(|p| p.id).collect();
    e.automation(json!({"name": "Hi", "trigger": "dm_received",
        "conditions": {"account_ids": ids},
        "actions": [{"type": "send_dm", "text": "Hi {name}"}]}))
        .await;
}

fn dm(page: &str, person: &str) -> Value {
    let now = chrono::Utc::now().timestamp_millis();
    json!({"object": "page", "entry": [{"id": page, "time": now, "messaging": [{
        "sender": {"id": person}, "recipient": {"id": page}, "timestamp": now,
        "message": {"mid": format!("m_{}", Uuid::now_v7().simple()), "text": "hello"}}]}]})
}

/// The messages that went out to `person`.
fn sent_to(e: &Env, person: &str) -> Vec<String> {
    let mut all = e.mock.to("/messages");
    all.retain(|m| m.contains(person));
    all
}

/// Waits until `done`, at most `seconds`; whether it came.
async fn within(seconds: u64, done: impl Fn() -> bool) -> bool {
    for _ in 0..seconds * 20 {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    done()
}

/// A DM stored 5 minutes ago whose automations never ran, as after a crash.
async fn left_behind(e: &Env, page: &SocialAccount, person: &str) -> Uuid {
    let id = e.store_dm(page, person, "hello", 0).await.id;
    e.sql(&format!(
        "UPDATE inbox_items SET created_at = now() - interval '5 minutes' WHERE id = '{id}'"
    ))
    .await;
    id
}

#[tokio::test]
#[serial]
async fn pages_that_hang_leave_the_others_answered() {
    let e = env().await;
    let more = [digits(), digits(), digits()];
    let mut pages = vec![e.account.clone()];
    for id in &more {
        pages.push(new_account(&e.state, &e.db, e.team, "facebook", id).await);
    }
    answer_dms(&e, &pages.iter().collect::<Vec<_>>()).await;
    let (well, hung) = pages.split_last().unwrap();
    let ids = hung.iter().map(|p| p.external_id.clone());
    e.mock.hang.lock().unwrap().extend(ids);
    let mut waiting = Vec::new();
    for _ in 0..4 {
        for page in hung {
            let person = digits();
            e.deliver(&dm(&page.external_id, &person)).await;
            waiting.push(person);
        }
    }
    assert!(
        within(5, || e.mock.hung.load(SeqCst) >= 6).await,
        "they hang"
    );
    let person = digits();
    let res = e.deliver(&dm(&well.external_id, &person)).await;
    assert_eq!(res.status_code(), 200);
    let answered = within(3, || !sent_to(&e, &person).is_empty()).await;
    // The network is back: whoever waited is answered, everyone once.
    e.mock.hang.lock().unwrap().clear();
    assert!(answered, "the Page that works waited for the others");
    assert!(within(10, || waiting.iter().all(|p| !sent_to(&e, p).is_empty())).await);
    waiting.push(person);
    for p in &waiting {
        assert_eq!(sent_to(&e, p).len(), 1, "{p}");
    }
}

#[tokio::test]
#[serial]
async fn a_name_lookup_that_hangs_costs_the_name_and_not_the_reply() {
    let e = env().await;
    answer_dms(&e, &[&e.account]).await;
    let person = digits();
    // Only the lookup names the person in its path; a send has them in its body.
    e.mock.hang.lock().unwrap().push(format!("/{person} "));
    e.deliver(&dm(&e.account.external_id, &person)).await;
    let answered = within(8, || !sent_to(&e, &person).is_empty()).await;
    e.mock.hang.lock().unwrap().clear();
    assert!(answered);
    let sent = sent_to(&e, &person);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("Hi+there"), "{sent:?}");
}

#[tokio::test]
#[serial]
async fn the_sweep_goes_on_past_a_page_that_hangs_and_the_bluesky_round_does_not_wait_for_it() {
    let e = env().await;
    let well = new_account(&e.state, &e.db, e.team, "facebook", &digits()).await;
    answer_dms(&e, &[&e.account, &well]).await;
    let hung: Vec<String> = (0..3).map(|_| digits()).collect();
    for p in &hung {
        left_behind(&e, &e.account, p).await;
    }
    let person = digits();
    left_behind(&e, &well, &person).await;
    let page = e.account.external_id.clone();
    e.mock.hang.lock().unwrap().push(page);

    let state = e.state.clone();
    let sweep = tokio::spawn(async move { automations::sweep(&state).await });
    let answered = within(10, || !sent_to(&e, &person).is_empty()).await;
    let hangs = within(5, || e.mock.hung.load(SeqCst) == 1).await;
    // Its items are still not done, and this round is not the one that waits for them.
    let round = tokio::time::timeout(Duration::from_secs(60), inbox::tick(&e.state)).await;
    let still = !sweep.is_finished();
    e.mock.hang.lock().unwrap().clear();
    assert!(answered, "the Page that works waited for the other");
    assert!(hangs, "one item at a time for an account");
    assert!(round.is_ok(), "the Bluesky round waited");
    assert!(still);
    sweep.await.unwrap().unwrap();
    automations::sweep(&e.state).await.unwrap();
    for p in hung.iter().chain([&person]) {
        assert_eq!(sent_to(&e, p).len(), 1, "{p}");
    }
}
