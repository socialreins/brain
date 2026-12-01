//! A reaction someone puts on a message (`message_reactions`): the message is stored already, so
//! the reaction hangs off it, one row per person and message, and the latest emoji wins. A
//! reaction to a message the inbox does not hold makes no item at all.
use chrono::Utc;
use serde_json::{json, Value};
use serial_test::serial;

use super::support::*;

/// A reaction as Instagram sends it, in `messaging` (a Page sends the same object in `changes`).
fn reacted(entry: &str, mid: &str, from: &str, name: &str, emoji: &str, at: i64) -> Value {
    json!({"object": "instagram", "entry": [{"id": entry, "time": at, "messaging": [
        {"sender": {"id": from}, "recipient": {"id": entry}, "timestamp": at,
         "reaction": {"mid": mid, "action": "react", "reaction": name, "emoji": emoji}}]}]})
}

/// The removal: neither `reaction` nor `emoji` comes with it.
fn unreacted(entry: &str, mid: &str, from: &str, at: i64) -> Value {
    json!({"object": "instagram", "entry": [{"id": entry, "time": at, "messaging": [
        {"sender": {"id": from}, "recipient": {"id": entry}, "timestamp": at,
         "reaction": {"mid": mid, "action": "unreact"}}]}]})
}

/// The reactions the item read carries.
async fn reactions_of(e: &Env, item: uuid::Uuid) -> Vec<Value> {
    let res = e.get(&format!("/v1/inbox-items/{item}")).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    res.json::<Value>()["reactions"]
        .as_array()
        .expect("the item read always carries the list")
        .clone()
}

#[tokio::test]
#[serial]
async fn a_reaction_is_kept_on_its_message_one_per_person_and_the_latest_wins() {
    let mut e = env().await;
    e.instagram().await;
    let entry = e.account.external_id.clone();
    let who = digits();
    let item = e.item("dm", &who, "the guide?", 0).await;
    let at = Utc::now().timestamp_millis();

    let res = e
        .deliver(&reacted(&entry, &item.remote_id, &who, "love", "❤️", at))
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let got = reactions_of(&e, item.id).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["emoji"], "❤️");
    // Meta names no one in the event: the name comes from the message they sent.
    assert_eq!(got[0]["name"], "Ada");
    assert!(got[0]["handle"].is_null());

    // A second emoji replaces the first: one row per person and message.
    let res = e
        .deliver(&reacted(
            &entry,
            &item.remote_id,
            &who,
            "laugh",
            "😂",
            at + 1_000,
        ))
        .await;
    assert_eq!(res.status_code(), 200);
    let got = reactions_of(&e, item.id).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["emoji"], "😂");

    // One that arrives late, older than the reaction stored, changes nothing.
    let res = e
        .deliver(&reacted(
            &entry,
            &item.remote_id,
            &who,
            "sad",
            "😢",
            at - 1_000,
        ))
        .await;
    assert_eq!(res.status_code(), 200);
    assert_eq!(reactions_of(&e, item.id).await[0]["emoji"], "😂");

    // A removal clears it and leaves the message.
    let res = e
        .deliver(&unreacted(&entry, &item.remote_id, &who, at + 2_000))
        .await;
    assert_eq!(res.status_code(), 200);
    assert!(reactions_of(&e, item.id).await.is_empty());
    let items = e
        .count(&format!(
            "SELECT count(*) AS n FROM inbox_items WHERE social_account_id = '{}'",
            e.account.id
        ))
        .await;
    assert_eq!(items, 1, "a reaction never makes an item");
}

#[tokio::test]
#[serial]
async fn a_reaction_to_a_message_we_do_not_hold_is_ignored() {
    let e = env().await;
    let entry = e.account.external_id.clone();
    let at = Utc::now().timestamp_millis();
    let res = e
        .deliver(&reacted(
            &entry,
            "101_not_stored",
            &digits(),
            "like",
            "👍",
            at,
        ))
        .await;
    assert_eq!(res.status_code(), 200);
    assert_eq!(
        e.count(&format!(
            "SELECT count(*) AS n FROM inbox_items WHERE social_account_id = '{}'",
            e.account.id
        ))
        .await,
        0,
        "nothing is stored for a reaction alone"
    );
    assert_eq!(
        e.count(&format!(
            "SELECT count(*) AS n FROM inbox_reactions WHERE team_id = '{}'",
            e.team
        ))
        .await,
        0
    );
    // A comment has no reactions, and the read still carries the empty list.
    let comment = e.item("comment", &digits(), "nice one", 0).await;
    assert!(reactions_of(&e, comment.id).await.is_empty());
}

#[tokio::test]
#[serial]
async fn a_page_sends_its_reaction_as_a_change() {
    let e = env().await;
    let entry = e.account.external_id.clone();
    let who = digits();
    let item = e.item("dm", &who, "hello", 0).await;
    let at = Utc::now().timestamp_millis();
    let payload = json!({"object": "page", "entry": [{"id": entry, "time": at, "changes": [
        {"field": "message_reactions", "value": {"sender": {"id": who},
         "recipient": {"id": entry}, "timestamp": at,
         "reaction": {"mid": item.remote_id, "action": "react", "reaction": "wow",
                      "emoji": "\u{1f632}"}}}]}]});
    assert_eq!(e.deliver(&payload).await.status_code(), 200);
    let got = reactions_of(&e, item.id).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["emoji"], "😲");
    assert_eq!(got[0]["name"], "Ada");
}
