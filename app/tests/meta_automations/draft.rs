//! `ai_draft_reply` as a flow step: the reply is written, held on the comment and never sent.
//! The cool-down and daily cap hold the flow as they hold a reply, an item someone answered
//! first pays nothing, a call whose text had no home gives its slot back, and the queue the
//! scheduler runs takes a waiting flow to its end.
use app::database::ConnectionTrait;
use app::services::automations;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

use serial_test::serial;

use super::support::*;

/// A flow whose only step is the held draft.
fn draft_flow(name: &str) -> Value {
    json!({"name": name, "trigger": "comment_received",
        "steps": [{"type": "ai_draft_reply", "prompt": "Thank whoever wrote it"}]})
}

#[tokio::test]
#[serial]
async fn a_draft_step_holds_the_reply_and_never_sends_it() {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    *e.mock.ai_reply.lock().unwrap() = "Thanks for the kind words!".into();
    let a = e.automation(draft_flow("Draft")).await;
    let item = e.item("comment", &digits(), "love this", 0).await;
    let (status, reason) = e.run(&a, item.id).await.unwrap();
    assert_eq!((status.as_str(), reason), ("sent", None));
    let results = e.results(&a, item.id).await;
    assert_eq!(results[0]["type"], "ai_draft_reply", "{results}");
    assert_eq!(results[0]["status"], "done", "{results}");
    // The platform was never asked to say anything.
    assert_eq!(e.mock.sent(), 0, "a draft is not a send");
    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), 1);
    // The text is on the item, and the Comments reader hands it to a member.
    assert_eq!(
        e.draft(item.id).await.as_deref(),
        Some("Thanks for the kind words!")
    );
    let listed = e.comments().await;
    let shown = listed
        .iter()
        .find(|i| i["id"] == json!(item.id))
        .expect("the comment the reader lists");
    assert_eq!(shown["ai_draft"], "Thanks for the kind words!", "{shown}");
    assert_eq!(shown["replied_at"], Value::Null, "{shown}");
}

#[tokio::test]
#[serial]
async fn the_cooldown_and_the_daily_cap_hold_a_draft_only_flow() {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    *e.mock.ai_reply.lock().unwrap() = "Thanks!".into();
    let mut cooled_body = draft_flow("Cooled");
    cooled_body["cooldown_minutes"] = json!(60);
    let cooled = e.automation(cooled_body).await;
    let who = digits();
    let first = e.item("comment", &who, "hi", 0).await;
    assert_eq!(e.run(&cooled, first.id).await.unwrap().0, "sent");
    let again = e.item("comment", &who, "hi again", 0).await;
    let (status, reason) = e.run(&cooled, again.id).await.unwrap();
    assert_eq!(
        (status.as_str(), reason.as_deref()),
        ("skipped", Some("cooldown"))
    );
    assert_eq!(
        e.mock.ai_calls.load(Ordering::SeqCst),
        1,
        "one call, one draft"
    );
    assert_eq!(e.draft(again.id).await, None);
    // The daily cap: one draft is the day's, whatever a second comment asks.
    e.post(&format!("/v1/automations/{cooled}/disable"), json!({}))
        .await;
    let mut capped_body = draft_flow("Capped");
    capped_body["daily_cap"] = json!(1);
    let capped = e.automation(capped_body).await;
    let one = e.item("comment", &digits(), "one", 0).await;
    let two = e.item("comment", &digits(), "two", 0).await;
    assert_eq!(e.run(&capped, one.id).await.unwrap().0, "sent");
    let (status, reason) = e.run(&capped, two.id).await.unwrap();
    assert_eq!(
        (status.as_str(), reason.as_deref()),
        ("skipped", Some("automation_cap"))
    );
    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), 2);
    assert_eq!(e.draft(two.id).await, None);
}

#[tokio::test]
#[serial]
async fn an_item_someone_answered_first_pays_nothing() {
    let e = env_with(Opts {
        ai_key: true,
        ai_cap: Some(1),
        ..Opts::default()
    })
    .await;
    *e.mock.ai_reply.lock().unwrap() = "Thanks!".into();
    // The action form: the DM is refused and the fallback answers the comment, so the draft
    // after it has nothing to hold and no call is made.
    e.sql(&format!(
        "UPDATE social_accounts SET dm_access = false WHERE id = '{}'",
        e.account.id
    ))
    .await;
    let with_fallback = e
        .automation(json!({"name": "Fallback", "trigger": "comment_received",
            "actions": [{"type": "send_dm", "text": "Here it is"},
                        {"type": "ai_draft_reply", "prompt": "Say hi"}],
            "fallback_public_reply": "{name}, open your DMs"}))
        .await;
    let answered = e.item("comment", &digits(), "the guide?", 0).await;
    assert_eq!(e.run(&with_fallback, answered.id).await.unwrap().0, "sent");
    let results = e.results(&with_fallback, answered.id).await;
    let draft = results
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["type"] == "ai_draft_reply")
        .unwrap();
    assert_eq!(draft["status"], "skipped", "{results}");
    assert_eq!(draft["reason"], "already_replied", "{results}");
    assert_eq!(
        e.mock.ai_calls.load(Ordering::SeqCst),
        0,
        "no call was made"
    );
    assert_eq!(e.count_hits(&format!("ai-own:team:{}", e.team)).await, 0);
    assert_eq!(e.draft(answered.id).await, None);
    e.post(
        &format!("/v1/automations/{with_fallback}/disable"),
        json!({}),
    )
    .await;
    // A person answered before the step: the same, through a flow.
    let person = e.automation(draft_flow("Person")).await;
    let item = e.store_item(&digits(), "thanks").await;
    e.sql(&format!(
        "UPDATE inbox_items SET replied_at = now() WHERE id = '{}'",
        item.id
    ))
    .await;
    automations::run(&e.state, &e.account, &item).await.unwrap();
    let results = e.results(&person, item.id).await;
    assert_eq!(results[0]["reason"], "already_replied", "{results}");
    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), 0);
    assert_eq!(e.draft(item.id).await, None);
    // A call whose text had no home gives its slot back: a person answers while the model
    // writes, so the store that would have held the draft changes nothing.
    let held = e.store_item(&digits(), "so nice").await;
    e.mock.ai_hold.store(true, Ordering::SeqCst);
    let (mock, db, id) = (e.mock.clone(), e.db.clone(), held.id);
    let answer = tokio::spawn(async move {
        mock.ai_started.notified().await;
        db.execute_unprepared(&format!(
            "UPDATE inbox_items SET replied_at = now() WHERE id = '{id}'"
        ))
        .await
        .unwrap();
        mock.ai_release.notify_one();
    });
    automations::run(&e.state, &e.account, &held).await.unwrap();
    answer.await.unwrap();
    e.mock.ai_hold.store(false, Ordering::SeqCst);
    let results = e.results(&person, held.id).await;
    assert_eq!(results[0]["status"], "skipped", "{results}");
    assert_eq!(results[0]["reason"], "already_replied", "{results}");
    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), 1);
    assert_eq!(e.draft(held.id).await, None);
    assert_eq!(
        e.count_hits(&format!("ai-own:team:{}", e.team)).await,
        0,
        "the call is given back"
    );
    // The one call of the day is still there for a draft that has a use.
    *e.mock.ai_reply.lock().unwrap() = "Glad to help!".into();
    let after = e.item("comment", &digits(), "nice one", 0).await;
    let results = e.results(&person, after.id).await;
    assert_eq!(results[0]["status"], "done", "{results}");
    assert_eq!(e.count_hits(&format!("ai-own:team:{}", e.team)).await, 1);
}

#[tokio::test]
#[serial]
async fn the_queue_takes_a_draft_flow_to_its_end() {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    *e.mock.ai_reply.lock().unwrap() = "Thanks!".into();
    let a = e
        .automation(json!({"name": "Queued", "trigger": "comment_received",
            "steps": [{"type": "notify_team"},
                      {"type": "wait", "minutes": 1},
                      {"type": "ai_draft_reply", "prompt": "Say hi"}]}))
        .await;
    let item = e.item("comment", &digits(), "hello", 0).await;
    let (status, reason) = e.run(&a, item.id).await.unwrap();
    assert_eq!((status.as_str(), reason), ("waiting", None));
    assert_eq!(
        e.draft(item.id).await,
        None,
        "nothing is written before the wait"
    );
    // The scheduler's round, which `automations::tick` waits for, takes the due run on.
    e.sql(&format!(
        "UPDATE automation_runs SET resume_at = now() - interval '1 second' \
         WHERE inbox_item_id = '{}' AND status = 'waiting'",
        item.id
    ))
    .await;
    automations::tick(&e.state).await.unwrap();
    let (status, reason) = e.run(&a, item.id).await.unwrap();
    assert_eq!(
        (status.as_str(), reason),
        ("sent", None),
        "done, not dropped"
    );
    let results = e.results(&a, item.id).await;
    let kinds: Vec<(Value, Value)> = results
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["type"].clone(), r["status"].clone()))
        .collect();
    assert_eq!(
        kinds,
        [
            (json!("notify_team"), json!("done")),
            (json!("ai_draft_reply"), json!("done"))
        ]
    );
    assert_eq!(e.draft(item.id).await.as_deref(), Some("Thanks!"));
    assert_eq!(e.mock.sent(), 0);
}
