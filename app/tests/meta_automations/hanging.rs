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

/// A team whose AI answers every comment no other automation handled, and an automation of its
/// own on them with `actions`. Their ids: the automation's, then the AI reply's.
async fn answered_by_both(actions: Value) -> (Env, String, String) {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    *e.mock.ai_reply.lock().unwrap() = "Thanks so much!".into();
    let own = e
        .automation(json!({"name": "Own", "trigger": "comment_received", "actions": actions}))
        .await;
    let auto = json!({"source": "ours", "tone": "Short",
        "features": {"comment_replies": {"mode": "auto"}}});
    e.put("/v1/team/ai", auto).await.assert_status_ok();
    let list = e.get("/v1/automations").await.json::<Vec<Value>>();
    let ai = list.iter().find(|a| a["managed"] == true).unwrap();
    let ai = ai["id"].as_str().unwrap().to_owned();
    (e, own, ai)
}

fn own_reply() -> Value {
    json!([{"type": "reply_publicly", "text": "Sent by mail"}])
}

/// Two runners take one comment (the webhook's work and the sweep): the first hangs in the
/// automation's own reply when the second comes to the AI reply. The answers that went out, by
/// the time both are done; `refused`: Meta then refuses the first one.
async fn two_runners(refused: bool) -> (Env, String, Uuid) {
    let (e, _, ai) = answered_by_both(own_reply()).await;
    let item = e.store_item(&digits(), "love this").await;
    e.sql(&format!(
        "UPDATE inbox_items SET created_at = now() - interval '5 minutes' WHERE id = '{}'",
        item.id
    ))
    .await;
    e.mock.hang.lock().unwrap().push("Sent+by+mail".into());
    let (state, page, first) = (e.state.clone(), e.account.clone(), item.clone());
    let first = tokio::spawn(async move { automations::run(&state, &page, &first).await });
    assert!(
        within(5, || e.mock.hung.load(SeqCst) == 1).await,
        "it hangs"
    );
    automations::sweep(&e.state).await.unwrap();
    let early = e.mock.to("/comments").len();
    if refused {
        e.mock.refuse.lock().unwrap().push("Sent+by+mail".into());
    }
    e.mock.hang.lock().unwrap().clear();
    first.await.unwrap().unwrap();
    // Whatever is left of it is the next sweep's.
    automations::sweep(&e.state).await.unwrap();
    assert_eq!(early, 0, "the second runner answered beside the first");
    (e, ai, item.id)
}

#[tokio::test]
#[serial]
async fn the_ai_reply_waits_for_a_reply_that_is_still_going_out() {
    let (e, ai, item) = two_runners(false).await;
    let sent = e.mock.to("/comments");
    assert_eq!(sent.len(), 1, "one answer: {sent:?}");
    assert!(sent[0].contains("Sent+by+mail"));
    let why = e.run(&ai, item).await.unwrap().1;
    assert_eq!(why.as_deref(), Some("handled"));
    let open = format!(
        "SELECT count(*) AS n FROM inbox_items WHERE id = '{item}' AND automated_at IS NULL"
    );
    assert_eq!(e.count(&open).await, 0, "done, so no sweep takes it again");
}

#[tokio::test]
#[serial]
async fn the_ai_answers_when_the_reply_that_was_going_out_failed() {
    let (e, ai, item) = two_runners(true).await;
    assert_eq!(e.run(&ai, item).await.unwrap().0, "sent");
    let sent = e.mock.to("/comments");
    // The refused one, which the mock lists too, and the AI's.
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[1].contains("Thanks+so+much"), "{sent:?}");
}

#[tokio::test]
#[serial]
async fn only_a_run_that_is_answering_now_holds_the_ai_reply_and_not_for_good() {
    let silent = json!([{"type": "like_comment"}, {"type": "tag_contact", "tag": "fan"}]);
    // (the other automation's actions, how its run stands, whether the AI answers at once)
    for (actions, status, answers) in [
        (own_reply(), "running", false),
        (own_reply(), "waiting", true),
        (silent, "running", true),
    ] {
        let case = format!("{actions} {status}");
        let (e, own, ai) = answered_by_both(actions).await;
        let item = e.store_item(&digits(), "love this").await;
        e.sql(&format!(
            "INSERT INTO automation_runs (id, automation_id, inbox_item_id, team_id, status) \
             VALUES (gen_random_uuid(), '{own}', '{}', '{}', '{status}')",
            item.id, e.team
        ))
        .await;
        let run = || automations::run(&e.state, &e.account, &item);
        run().await.unwrap();
        assert_eq!(e.run(&ai, item.id).await.is_some(), answers, "{case}");
        if answers {
            assert_eq!(e.mock.to("/comments").len(), 1, "{case}");
            continue;
        }
        // Its process died: once the run is called interrupted, the AI answers.
        e.sql(&format!(
            "UPDATE automation_runs SET updated_at = now() - interval '20 minutes' \
             WHERE automation_id = '{own}'"
        ))
        .await;
        automations::recover_stuck(&e.db).await.unwrap();
        run().await.unwrap();
        assert_eq!(e.run(&ai, item.id).await.unwrap().0, "sent", "{case}");
        assert_eq!(e.mock.to("/comments").len(), 1, "{case}");
    }
}

/// A flow that goes on from its person's answer is at work on the comment it started from: an AI
/// reply not decided yet waits for it, and leaves the comment to the flow once it is done.
#[tokio::test]
#[serial]
async fn a_flow_going_on_from_an_answer_holds_the_ai_reply_and_not_for_good() {
    let (e, _, ai) = answered_by_both(json!([{"type": "tag_contact", "tag": "fan"}])).await;
    let flow = e
        .automation(json!({"name": "Guide", "trigger": "comment_received",
            "steps": [{"type": "send_dm", "text": "Want it?"},
                      {"type": "wait_for_reply", "minutes": 60},
                      {"type": "send_dm", "text": "Here it is"}]}))
        .await;
    let person = digits();
    let item = e.item("comment", &person, "the guide?", 0).await.id;
    assert_eq!(e.run(&flow, item).await.unwrap().0, "waiting");
    // As if brain had died before it came to the AI reply: the sweep takes the comment again.
    e.sql(&format!(
        "DELETE FROM automation_runs WHERE automation_id = '{ai}'; UPDATE inbox_items \
         SET automated_at = NULL, created_at = now() - interval '5 minutes' WHERE id = '{item}'"
    ))
    .await;
    e.mock.hang.lock().unwrap().push("Here+it+is".into());
    e.item("dm", &person, "yes", 0).await;
    e.hanging(1).await;
    automations::sweep(&e.state).await.unwrap();
    assert!(e.run(&ai, item).await.is_none(), "not decided yet");
    e.mock.hang.lock().unwrap().clear();
    e.answers_done().await;
    assert_eq!(e.run(&flow, item).await.unwrap().0, "sent");
    automations::sweep(&e.state).await.unwrap();
    let why = e.run(&ai, item).await.unwrap().1;
    assert_eq!(why.as_deref(), Some("handled"));
    assert_eq!(e.mock.to("/messages").len(), 2);
    assert_eq!(e.mock.to("/comments").len(), 0, "no second answer");
}
