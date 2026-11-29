//! The networks condition and the post filter as the engine runs them, not only as a save
//! checks them: a rule that fits an item runs, and one that does not leaves its reason in the
//! why-not log (`automation_misses`, the table `GET /v1/automations/{id}/misses` reads; a
//! condition the item fails is not a run, so it never reaches `automation_runs`).
use serde_json::json;

use super::support::*;

#[tokio::test]
async fn a_networks_condition_runs_on_its_network_only() {
    let e = env().await;
    let instagram = new_account(&e.state, &e.db, e.team, "instagram", &digits()).await;
    let both = json!([e.account.id, instagram.id]);
    let rule = |name: &str, network: &str| {
        reply_all(json!({"name": name,
            "conditions": {"networks": [network], "account_ids": both.clone()}}))
    };
    let on_facebook = e.automation(rule("Facebook", "facebook")).await;
    let on_instagram = e.automation(rule("Instagram", "instagram")).await;
    let from_facebook = e.item("comment", &digits(), "love it", 0).await;
    let from_instagram = e.item_on(&instagram, &digits(), "love it", "ig_post").await;
    // Each rule runs on the comment from its own network...
    assert_eq!(
        e.run(&on_facebook, from_facebook.id).await.unwrap().0,
        "sent"
    );
    assert_eq!(
        e.run(&on_instagram, from_instagram.id).await.unwrap().0,
        "sent"
    );
    // ...and says why it skipped the one from another.
    assert!(e.run(&on_facebook, from_instagram.id).await.is_none());
    assert_eq!(
        e.misses(&on_facebook, from_instagram.id).await,
        ["wrong_network"]
    );
    assert!(e.run(&on_instagram, from_facebook.id).await.is_none());
    assert_eq!(
        e.misses(&on_instagram, from_facebook.id).await,
        ["wrong_network"]
    );
    // One reply each: Facebook answers on `/comments`, Instagram on `/replies`.
    assert_eq!(e.mock.sent(), 2);
}

#[tokio::test]
async fn a_post_filter_runs_on_its_post_only() {
    let e = env().await;
    let under_one = e
        .automation(reply_all(
            json!({"name": "One post", "conditions": {"post_remote_ids": ["101_post"]}}),
        ))
        .await;
    let mine = e.item("comment", &digits(), "nice", 0).await;
    let elsewhere = e
        .item_on(&e.account, &digits(), "nice", "101_another_post")
        .await;
    assert_eq!(e.run(&under_one, mine.id).await.unwrap().0, "sent");
    assert!(e.run(&under_one, elsewhere.id).await.is_none());
    assert_eq!(e.misses(&under_one, elsewhere.id).await, ["wrong_post"]);
    assert_eq!(e.mock.to("/comments").len(), 1);
}
