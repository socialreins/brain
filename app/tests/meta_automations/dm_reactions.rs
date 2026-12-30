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

/// The fields of a form body the mock took, decoded (`+` is a space, `%XX` a byte).
fn form(body: &str) -> std::collections::HashMap<String, String> {
    let decode = |s: &str| {
        let s = s.replace('+', " ");
        let b = s.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
                i += 3;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    };
    body.split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (decode(k), decode(v)))
        .collect()
}

/// Meta's Send API documents one shape for a reaction: `recipient` is the person's page-scoped
/// id, `sender_action` is `react` or `unreact`, and `payload` holds the `message_id` and, to
/// react, the emoji as `reaction` (`unreact` sends the `message_id` alone).
#[tokio::test]
#[serial]
async fn the_request_to_meta_is_the_documented_shape() {
    let e = env().await;
    let dm = e.store_dm(&e.account, &digits(), "hello", 0).await;
    let taken = |e: &Env| {
        e.mock
            .to("/messages")
            .into_iter()
            .map(|b| form(&b))
            .filter(|f| {
                matches!(
                    f.get("sender_action").map(String::as_str),
                    Some("react" | "unreact")
                )
            })
            .collect::<Vec<_>>()
    };
    react(&e, dm.id, json!({"emoji": "\u{2764}\u{FE0F}"}))
        .await
        .assert_status_ok();
    let sent = taken(&e).pop().expect("a react call");
    assert_eq!(sent["sender_action"], "react");
    let recipient: Value = serde_json::from_str(&sent["recipient"]).unwrap();
    assert_eq!(recipient, json!({"id": dm.author_id}));
    let payload: Value = serde_json::from_str(&sent["payload"]).unwrap();
    assert_eq!(
        payload,
        json!({"message_id": dm.remote_id, "reaction": "\u{2764}\u{FE0F}"})
    );
    assert_eq!(
        sent.len(),
        3,
        "only recipient, sender_action and payload: {sent:?}"
    );

    react(&e, dm.id, json!({"emoji": null}))
        .await
        .assert_status_ok();
    let sent = taken(&e).pop().expect("an unreact call");
    assert_eq!(sent["sender_action"], "unreact");
    let payload: Value = serde_json::from_str(&sent["payload"]).unwrap();
    assert_eq!(payload, json!({"message_id": dm.remote_id}));
}

const NOTICE: &str =
    "Facebook created this chat because Ada commented on your post. Ada won't see \
    this until you start a conversation. You have 7 days before this chat disappears. See \
    comment(https://www.facebook.com/101/posts/1?comment_id=2)";

/// A chat Facebook makes from a comment holds Facebook's own notice and a copy of the comment
/// shown as a message. Neither is a message the person sent the Page, so Meta refuses a reaction
/// to them ("This person isn't available right now", code 551): none is offered and none is sent.
#[tokio::test]
#[serial]
async fn a_chat_facebook_made_from_a_comment_takes_no_reaction() {
    let e = env().await;
    let who = digits();
    let said = "Great idea no body will focus on that rejection word";
    let comment = e.store_item(&who, said).await;
    let notice = e.store_dm(&e.account, &who, NOTICE, 2).await;
    let copy = e.store_dm(&e.account, &who, said, 1).await;
    let shown = |id: uuid::Uuid| {
        let e = &e;
        async move {
            e.get(&format!("/v1/inbox-items/{id}"))
                .await
                .json::<Value>()
        }
    };
    for item in [&notice, &copy] {
        let got = shown(item.id).await;
        assert_eq!(got["can_react"], false, "{got}");
        assert_eq!(got["react_blocked"], "comment_chat", "{got}");
    }
    // The comment itself is not a message and says nothing about a chat.
    assert!(shown(comment.id).await.get("react_blocked").is_none());

    let before = e.mock.sent();
    for item in [&notice, &copy] {
        let res = react(&e, item.id, json!({"emoji": "\u{2764}\u{FE0F}"})).await;
        assert_eq!(res.status_code(), 422, "{}", res.text());
        let body = res.json::<Value>();
        assert_eq!(body["error"], "comment_chat", "{body}");
        assert!(
            body["message"].as_str().unwrap().contains("message"),
            "says what to wait for: {body}"
        );
    }
    assert_eq!(e.mock.sent(), before, "nothing went to Meta");

    // Once the person writes the Page, that message takes a reaction like any DM.
    let later = e
        .store_dm(&e.account, &who, "thanks, one question", 0)
        .await;
    let got = shown(later.id).await;
    assert_eq!(got["can_react"], true, "{got}");
    assert!(got.get("react_blocked").is_none(), "{got}");
    react(&e, later.id, json!({"emoji": "\u{1F44D}"}))
        .await
        .assert_status_ok();

    // The same words from a person who never commented are an ordinary DM.
    let other = e.store_dm(&e.account, &digits(), said, 0).await;
    assert_eq!(shown(other.id).await["can_react"], true);
}

/// A page of items holds many people and accounts: each is judged by its own chat, and only the
/// copy of a comment beside a notice is taken for one.
#[tokio::test]
#[serial]
async fn each_person_and_account_of_a_page_is_judged_by_its_own_chat() {
    let mut e = env().await;
    let page = e.account.clone();
    let other = new_account(&e.state, &e.db, e.team, "facebook", &digits()).await;
    let said = "is this still for sale";
    let (ada, bob, cyd, dan) = (digits(), digits(), digits(), digits());

    // Ada: a notice, the copy of the comment, and a real message.
    let comment = e.store_item(&ada, said).await;
    let notice = e.store_dm(&page, &ada, NOTICE, 3).await;
    let copy = e.store_dm(&page, &ada, said, 2).await;
    let wrote = e.store_dm(&page, &ada, "thanks", 1).await;
    // The same person and words on another Page, where there is no notice.
    let elsewhere = e.store_dm(&other, &ada, said, 1).await;
    // Bob: a notice, but no comment with those words.
    let bobs_notice = e.store_dm(&page, &bob, NOTICE, 2).await;
    let bobs = e.store_dm(&page, &bob, said, 1).await;
    // Cyd: a comment with the same words, but no notice.
    e.store_item(&cyd, said).await;
    let cyds = e.store_dm(&page, &cyd, said, 1).await;
    // Dan: a notice, and the words of his comment more than a day away from it.
    e.store_item(&dan, said).await;
    let dans_notice = e.store_dm(&page, &dan, NOTICE, 2).await;
    let dans = e.store_dm(&page, &dan, said, 2 * 24 * 60).await;
    // Instagram makes no such chat.
    e.instagram().await;
    let insta = e.store_dm(&e.account, &ada, NOTICE, 1).await;

    let blocked = app::services::meta_inbox::comment_chat(
        &e.db,
        &[
            comment.clone(),
            notice.clone(),
            copy.clone(),
            wrote,
            elsewhere,
            bobs_notice.clone(),
            bobs,
            cyds,
            dans_notice.clone(),
            dans,
            insta.clone(),
        ],
    )
    .await
    .unwrap();
    let want = [notice.id, copy.id, bobs_notice.id, dans_notice.id];
    assert_eq!(blocked, want.into_iter().collect());

    // The notice counts when it is not among the items asked about.
    let alone = app::services::meta_inbox::comment_chat(&e.db, std::slice::from_ref(&copy))
        .await
        .unwrap();
    assert_eq!(alone, [copy.id].into_iter().collect());
    // Nothing to ask about.
    let none = app::services::meta_inbox::comment_chat(&e.db, &[comment, insta])
        .await
        .unwrap();
    assert!(none.is_empty());
}

/// If Meta still says "not available" to a reaction, the person is told what it means for a
/// reaction, not that a message cannot be delivered.
#[tokio::test]
#[serial]
async fn meta_refusing_a_reaction_as_not_available_is_explained() {
    let e = env().await;
    let dm = e.store_dm(&e.account, &digits(), "hello", 0).await;
    e.mock.mode.store(3, Ordering::SeqCst);
    let res = react(&e, dm.id, json!({"emoji": "\u{1F44D}"})).await;
    e.mock.mode.store(0, Ordering::SeqCst);
    assert_eq!(res.status_code(), 422, "{}", res.text());
    let body = res.json::<Value>();
    assert_eq!(body["error"], "reaction_unavailable", "{body}");
    let said = body["message"].as_str().unwrap();
    assert!(said.contains("reaction"), "{said}");
    assert!(!said.contains("cannot deliver"), "{said}");
    let shown = e
        .get(&format!("/v1/inbox-items/{}", dm.id))
        .await
        .json::<Value>();
    assert!(shown.get("my_reaction").is_none(), "{shown}");
}
