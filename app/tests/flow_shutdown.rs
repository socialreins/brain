//! A deploy while a flow goes on from a person's answer. A process of its own: it stops
//! automations for the whole process. Needs `DATABASE_URL` like the request tests.
#[path = "support/entities.rs"]
mod entities;
#[path = "support/sql.rs"]
#[allow(dead_code)]
mod sql;
#[path = "meta_automations/support.rs"]
#[allow(dead_code)]
mod support;

use app::services::{automations, in_flight};
use serde_json::{json, Value};

use support::*;

/// A flow that asks, waits for the answer, and says `last`.
fn asks(name: &str, keyword: &str, last: &str) -> Value {
    json!({"name": name, "trigger": "comment_received", "conditions": {"keywords": [keyword]},
        "steps": [{"type": "send_dm", "text": format!("{name}?")},
                  {"type": "wait_for_reply", "minutes": 60},
                  {"type": "send_dm", "text": last}]})
}

#[tokio::test]
async fn a_shutdown_waits_for_the_send_and_leaves_the_queued_answer_to_the_next_instance() {
    let e = env().await;
    let first = e.automation(asks("First", "guide", "first last")).await;
    let second = e.automation(asks("Second", "price", "second last")).await;
    let person = digits();
    let guide = e.item("comment", &person, "the guide?", 0).await;
    *e.mock.hang.lock().unwrap() = Some("first+last".into());
    e.item("dm", &person, "yes", 0).await;
    e.messages(2).await;
    // A second flow of the same person is answered while the first one's send hangs.
    let price = e.item("comment", &person, "the price?", 0).await;
    e.item("dm", &person, "yes", 0).await;
    in_flight::stop();
    let limit = std::time::Duration::from_millis(300);
    let started = std::time::Instant::now();
    in_flight::drain(limit).await;
    let waited = started.elapsed();
    *e.mock.hang.lock().unwrap() = None;
    in_flight::drain(std::time::Duration::from_secs(5)).await;
    let (sending, queued) = (
        e.run(&first, guide.id).await.unwrap().0,
        e.run(&second, price.id).await.unwrap().0,
    );
    in_flight::reopen();
    assert!(waited >= limit, "the send in progress is counted");
    assert_eq!((sending.as_str(), queued.as_str()), ("sent", "waiting"));
    assert_eq!(e.mock.to("/messages").len(), 3);
    // The next instance's round.
    automations::tick(&e.state).await.unwrap();
    e.answers_done().await;
    assert_eq!(e.run(&second, price.id).await.unwrap().0, "sent");
    assert_eq!(e.mock.to("/messages").len(), 4);
}
