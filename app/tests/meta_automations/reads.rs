//! A read receipt (`message_reads`): the person read the DM conversation up to Meta's watermark,
//! so the conversation's DM items carry `read_by_them_at` and the item read answers it. It only
//! moves forward, a read for a conversation the inbox does not hold makes no item, and Meta's
//! Instagram shape names the last message read instead of a time.
use chrono::{DateTime, FixedOffset, Utc};
use serde_json::{json, Value};
use serial_test::serial;

use super::support::*;

/// A Messenger read: the person, the Page, and the watermark in milliseconds.
fn read(entry: &str, who: &str, at: i64) -> Value {
    json!({"object": "page", "entry": [{"id": entry, "time": at, "messaging": [
        {"sender": {"id": who}, "recipient": {"id": entry}, "timestamp": at,
         "read": {"watermark": at}}]}]})
}

/// The Instagram shape: it names the last message read instead of a time.
fn read_to(entry: &str, who: &str, mid: &str, at: i64) -> Value {
    json!({"object": "instagram", "entry": [{"id": entry, "time": at, "messaging": [
        {"sender": {"id": who}, "recipient": {"id": entry}, "timestamp": at,
         "read": {"mid": mid}}]}]})
}

/// What the item read says the person last read, if anything.
async fn read_at(e: &Env, item: uuid::Uuid) -> Option<DateTime<FixedOffset>> {
    let res = e.get(&format!("/v1/inbox-items/{item}")).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let shown = res.json::<Value>();
    serde_json::from_value(shown["read_by_them_at"].clone()).ok()
}

#[tokio::test]
#[serial]
async fn a_read_sets_the_time_moves_it_forward_only_and_the_read_answers_it() {
    let e = env().await;
    let entry = e.account.external_id.clone();
    let who = digits();
    let item = e.item("dm", &who, "the guide?", 0).await;
    assert!(
        read_at(&e, item.id).await.is_none(),
        "nothing until Meta says"
    );

    let at = Utc::now().timestamp_millis();
    let res = e.deliver(&read(&entry, &who, at)).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let got = read_at(&e, item.id).await.expect("the person read it");
    assert_eq!(got.timestamp_millis(), at);

    // A late delivery of an older read changes nothing.
    let res = e.deliver(&read(&entry, &who, at - 60_000)).await;
    assert_eq!(res.status_code(), 200);
    assert_eq!(
        read_at(&e, item.id).await.unwrap().timestamp_millis(),
        at,
        "an older watermark never moves it back"
    );

    // The next read moves it forward, and every DM of the conversation carries it.
    let later = at + 60_000;
    let res = e.deliver(&read(&entry, &who, later)).await;
    assert_eq!(res.status_code(), 200);
    assert_eq!(
        read_at(&e, item.id).await.unwrap().timestamp_millis(),
        later
    );
    let second = e.item("dm", &who, "still there?", 0).await;
    assert_eq!(
        read_at(&e, second.id).await.unwrap().timestamp_millis(),
        later
    );

    // A comment carries no read time, and no line is shown for one.
    let comment = e.item("comment", &digits(), "nice one", 0).await;
    assert!(read_at(&e, comment.id).await.is_none());
}

#[tokio::test]
#[serial]
async fn a_read_for_a_conversation_the_inbox_does_not_hold_is_ignored() {
    let e = env().await;
    let entry = e.account.external_id.clone();
    let who = digits();
    let item = e.item("dm", &who, "hello", 0).await;
    let items = e
        .count(&format!(
            "SELECT count(*) AS n FROM inbox_items WHERE social_account_id = '{}'",
            e.account.id
        ))
        .await;

    let res = e
        .deliver(&read(&entry, &digits(), Utc::now().timestamp_millis()))
        .await;
    assert_eq!(res.status_code(), 200);
    assert_eq!(
        e.count(&format!(
            "SELECT count(*) AS n FROM inbox_items WHERE social_account_id = '{}'",
            e.account.id
        ))
        .await,
        items,
        "a read never makes an item"
    );
    assert!(
        read_at(&e, item.id).await.is_none(),
        "another conversation's read leaves ours alone"
    );
}

#[tokio::test]
#[serial]
async fn an_instagram_read_names_the_message_it_read() {
    let mut e = env().await;
    e.instagram().await;
    let entry = e.account.external_id.clone();
    let who = digits();
    let item = e.item("dm", &who, "is this fresh?", 0).await;

    let res = e
        .deliver(&read_to(
            &entry,
            &who,
            &item.remote_id,
            Utc::now().timestamp_millis(),
        ))
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let got = read_at(&e, item.id).await.expect("the person read it");
    assert_eq!(got.timestamp_millis(), item.received_at.as_millisecond());
}

#[tokio::test]
#[serial]
async fn an_instagram_read_of_our_reply_or_of_a_message_not_held_counts_too() {
    let mut e = env().await;
    e.instagram().await;
    let entry = e.account.external_id.clone();
    let who = digits();
    let item = e.item("dm", &who, "is this fresh?", 0).await;
    let replied = item.received_at.as_millisecond() + 60_000;
    e.sql(&format!(
        "INSERT INTO inbox_replies (id, inbox_item_id, kind, text, remote_id, created_at) VALUES \
         ('{}', '{}', 'dm', 'yes', 'mid.ours{who}', to_timestamp({replied} / 1000.0))",
        uuid::Uuid::now_v7(),
        item.id
    ))
    .await;

    // The reply they opened is ours: they read up to it.
    let later = replied + 60_000;
    let ours = format!("mid.ours{who}");
    let res = e.deliver(&read_to(&entry, &who, &ours, later)).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let got = read_at(&e, item.id).await.expect("the person read it");
    assert_eq!(got.timestamp_millis(), replied);

    // A message the inbox does not hold: they read the conversation when the event was made.
    let res = e.deliver(&read_to(&entry, &who, "mid.none", later)).await;
    assert_eq!(res.status_code(), 200);
    let got = read_at(&e, item.id).await.unwrap();
    assert_eq!(got.timestamp_millis(), later);
}
