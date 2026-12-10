//! Reacting to a person's DM from the inbox (`POST /v1/inbox-items/{id}/reaction`): Meta's Send
//! API `react` and `unreact` for Messenger and Instagram. One emoji at a time, a new one replaces
//! the old, `null` takes it back, and only a DM of a person takes one.
use std::sync::atomic::Ordering;

use serde_json::{json, Value};

use serial_test::serial;

use super::support::*;

async fn react(e: &Env, item: uuid::Uuid, body: Value) -> axum_test::TestResponse {
    e.post(&format!("/v1/inbox-items/{item}/reaction"), body)
        .await
}

#[tokio::test]
#[serial]
async fn a_dm_takes_a_reaction_that_can_change_and_be_taken_back() {
    let e = env().await;
    let dm = e.store_dm(&e.account, &digits(), "hello", 0).await;
    let shown = e
        .get(&format!("/v1/inbox-items/{}", dm.id))
        .await
        .json::<Value>();
    assert_eq!(shown["can_react"], true, "{shown}");
    assert!(shown.get("my_reaction").is_none(), "{shown}");

    // Only the reaction calls count: reading a DM can send a `mark_seen` in the background, which
    // would otherwise be the last message and bump the count.
    let reactions = |e: &Env| {
        e.mock
            .to("/messages")
            .into_iter()
            .filter(|m| m.contains("sender_action=react") || m.contains("sender_action=unreact"))
            .collect::<Vec<_>>()
    };
    let before = reactions(&e).len();
    let res = react(&e, dm.id, json!({"emoji": "\u{1F44D}"})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(res.json::<Value>()["my_reaction"], "\u{1F44D}");
    let sent = reactions(&e);
    assert_eq!(sent.len(), before + 1);
    let last = sent.last().unwrap();
    assert!(last.contains("sender_action=react"), "{last}");
    assert!(last.contains(&dm.remote_id), "{last}");
    assert!(last.contains(&dm.author_id), "{last}");

    // Another emoji replaces it.
    let res = react(&e, dm.id, json!({"emoji": "\u{2764}\u{FE0F}"})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(res.json::<Value>()["my_reaction"], "\u{2764}\u{FE0F}");

    // Taken back.
    let res = react(&e, dm.id, json!({"emoji": null})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert!(res.json::<Value>().get("my_reaction").is_none());
    let last = reactions(&e).pop().unwrap();
    assert!(last.contains("sender_action=unreact"), "{last}");
}

#[tokio::test]
#[serial]
async fn only_an_emoji_on_a_dm_of_a_person_is_sent() {
    let e = env().await;
    let dm = e.store_dm(&e.account, &digits(), "hello", 0).await;
    let comment = e.store_item(&digits(), "love it").await;
    let before = e.mock.sent();
    for bad in ["hi", "thumbs up", "1", "", "   ", "\u{1F44D}\u{1F44D}\u{1F44D}\u{1F44D}\u{1F44D}\u{1F44D}\u{1F44D}\u{1F44D}\u{1F44D}\u{1F44D}\u{1F44D}\u{1F44D}\u{1F44D}"] {
        let res = react(&e, dm.id, json!({"emoji": bad})).await;
        assert_eq!(res.status_code(), 422, "{bad}: {}", res.text());
        assert_eq!(res.json::<Value>()["error"], "invalid_emoji", "{bad}");
    }
    // A comment is not a message.
    let res = react(&e, comment.id, json!({"emoji": "\u{1F44D}"})).await;
    assert_eq!(res.status_code(), 422, "{}", res.text());
    assert_eq!(res.json::<Value>()["error"], "not_supported");
    assert_eq!(e.mock.sent(), before, "nothing went to Meta");
    let shown = e
        .get(&format!("/v1/inbox-items/{}", comment.id))
        .await
        .json::<Value>();
    assert_eq!(shown["can_react"], false);
    // Not another team's item.
    let res = react(&e, uuid::Uuid::now_v7(), json!({"emoji": "\u{1F44D}"})).await;
    assert_eq!(res.status_code(), 404);
}

#[tokio::test]
#[serial]
async fn a_refusal_from_meta_leaves_the_reaction_as_it_was() {
    let e = env().await;
    let dm = e.store_dm(&e.account, &digits(), "hello", 0).await;
    react(&e, dm.id, json!({"emoji": "\u{1F44D}"}))
        .await
        .assert_status_ok();
    e.mock.mode.store(2, Ordering::SeqCst);
    let res = react(&e, dm.id, json!({"emoji": "\u{1F602}"})).await;
    e.mock.mode.store(0, Ordering::SeqCst);
    assert_eq!(res.status_code(), 422, "{}", res.text());
    let shown = e
        .get(&format!("/v1/inbox-items/{}", dm.id))
        .await
        .json::<Value>();
    assert_eq!(shown["my_reaction"], "\u{1F44D}", "{shown}");
}
