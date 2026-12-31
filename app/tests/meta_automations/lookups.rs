//! What is asked of Meta about a comment besides its answer: the post it is under once for all its
//! comments, and the person's photo without keeping the next answer waiting.
use serde_json::{json, Value};
use serial_test::serial;
use std::time::Duration;
use uuid::Uuid;

use super::support::*;

/// A comment by `person` on `post` of the Facebook Page `page`, later than any rule made this second.
fn on_page(page: &str, post: &str, person: &str) -> Value {
    let now = chrono::Utc::now().timestamp() + 5;
    json!({"object": "page", "entry": [{"id": page, "time": now, "changes": [{"field": "feed",
        "value": {"item": "comment", "verb": "add", "comment_id": format!("{post}_{}", digits()),
            "post_id": post, "parent_id": post, "from": {"id": person, "name": "Ada Fan"},
            "message": "hello", "created_time": now}}]}]})
}

fn on_instagram(account: &str, media: &str) -> Value {
    let now = chrono::Utc::now().timestamp() + 5;
    let who = digits();
    json!({"object": "instagram", "entry": [{"id": account, "time": now, "changes": [{
        "field": "comments", "value": {"id": digits(), "text": "hello", "media": {"id": media},
            "from": {"id": who, "username": format!("fan{who}")}}}]}]})
}

async fn count(e: &Env, from: &str) -> i64 {
    e.count(&format!("SELECT count(*) AS n FROM {from}")).await
}

/// Waits until the rows of `from` are `n`, at most `seconds`; whether they came to that.
async fn counts(e: &Env, seconds: u64, n: i64, from: &str) -> bool {
    for _ in 0..seconds * 20 {
        if count(e, from).await == n {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// How often Graph was asked for `path`.
fn asked(e: &Env, path: &str) -> usize {
    let path = format!("/v26.0{path}");
    let gets = e.mock.gets.lock().unwrap();
    gets.iter().filter(|g| **g == path).count()
}

fn graph(e: &Env, path: &str, answer: Value) {
    let mut graph = e.mock.graph.lock().unwrap();
    graph.insert(format!("/v26.0{path}"), answer);
}

#[tokio::test]
#[serial]
async fn the_comments_of_one_instagram_post_ask_for_its_link_once() {
    let e = env().await;
    let ig = new_account(&e.state, &e.db, e.team, "instagram", &digits()).await;
    let (one, other) = (digits(), digits());
    for media in [&one, &other] {
        let link = format!("https://www.instagram.com/p/{media}/");
        graph(&e, &format!("/{media}"), json!({"permalink": link}));
    }
    for media in [&one, &one, &one, &one, &one, &other] {
        e.deliver(&on_instagram(&ig.external_id, media)).await;
    }
    let linked = |media: &str| {
        format!(
            "inbox_items WHERE social_account_id = '{}' AND root_remote_id = '{media}' \
             AND permalink = 'https://www.instagram.com/p/{media}/'",
            ig.id
        )
    };
    assert!(counts(&e, 5, 5, &linked(&one)).await);
    assert!(counts(&e, 5, 1, &linked(&other)).await);
    assert_eq!(asked(&e, &format!("/{one}")), 1);
    assert_eq!(asked(&e, &format!("/{other}")), 1);
}

/// The link only decorates: a comment is answered without it when Meta does not give it.
#[tokio::test]
#[serial]
async fn a_link_lookup_that_hangs_costs_the_link_and_not_the_reply() {
    let e = env().await;
    let ig = new_account(&e.state, &e.db, e.team, "instagram", &digits()).await;
    e.automation(reply_all(json!({"conditions": {"account_ids": [ig.id]}})))
        .await;
    let media = digits();
    e.mock.hang.lock().unwrap().push(format!("/{media} "));
    for _ in 0..2 {
        e.deliver(&on_instagram(&ig.external_id, &media)).await;
    }
    let done = format!(
        "inbox_items WHERE social_account_id = '{}' AND automated_at IS NOT NULL",
        ig.id
    );
    let answered = counts(&e, 9, 2, &done).await;
    e.mock.hang.lock().unwrap().clear();
    assert!(answered, "the replies waited for the link");
    assert_eq!(e.mock.sent(), 2, "{:?}", e.mock.posts.lock().unwrap());
}

/// A Reel's target keeps its video id. What Graph says about the post is kept, but not that it
/// failed, and a Reel saved here only after the first comment is found by the next one.
#[tokio::test]
#[serial]
async fn the_comments_of_one_facebook_reel_ask_for_its_video_once_and_a_failure_is_not_kept() {
    let e = env().await;
    let page = &e.account.external_id;
    let (video, post) = (digits(), format!("{page}_{}", digits()));
    let path = format!("/{post}");
    let published = Uuid::now_v7();
    let target = |remote: &str, id: Uuid| {
        format!(
            "INSERT INTO posts (id, team_id, social_set_id, platform, body, status, published_at) \
             SELECT '{id}', '{t}', s.id, 'facebook', 'Reel', 'published', now() \
             FROM social_sets s WHERE s.team_id = '{t}' LIMIT 1; \
             INSERT INTO post_targets (id, post_id, social_account_id, status, remote_id) \
             VALUES (gen_random_uuid(), '{id}', '{a}', 'published', '{remote}')",
            t = e.team,
            a = e.account.id
        )
    };
    // Another Reel, so the lookup is worth its call.
    e.sql(&target(&digits(), Uuid::now_v7())).await;
    let items = format!("inbox_items WHERE social_account_id = '{}'", e.account.id);
    let done = format!("{items} AND automated_at IS NOT NULL");
    let found = format!("{items} AND post_id = '{published}'");

    e.deliver(&on_page(page, &post, &digits())).await;
    assert!(counts(&e, 5, 1, &done).await);
    assert_eq!(asked(&e, &path), 1, "Graph has no answer yet");
    let answer = json!({"attachments": {"data": [{"target": {"id": video}}]}});
    graph(&e, &path, answer);
    e.deliver(&on_page(page, &post, &digits())).await;
    assert!(counts(&e, 5, 2, &done).await);
    assert_eq!(asked(&e, &path), 2, "a failure is asked again");
    assert_eq!(count(&e, &found).await, 0);
    e.sql(&target(&video, published)).await;
    for _ in 0..5 {
        e.deliver(&on_page(page, &post, &digits())).await;
    }
    assert!(counts(&e, 5, 5, &found).await);
    assert_eq!(asked(&e, &path), 2, "an answer is kept");
}

#[tokio::test]
#[serial]
async fn a_photo_that_hangs_keeps_no_comment_waiting() {
    let e = env().await;
    e.automation(reply_all(json!({}))).await;
    let page = &e.account.external_id;
    let post = format!("{page}_{}", digits());
    let people: Vec<_> = (0..8).map(|_| digits()).collect();
    e.mock.hang.lock().unwrap().push("/picture".into());
    for person in &people {
        e.deliver(&on_page(page, &post, person)).await;
    }
    let done = format!(
        "inbox_items WHERE social_account_id = '{}' AND automated_at IS NOT NULL",
        e.account.id
    );
    let answered = counts(&e, 4, 8, &done).await;
    let replies = e.mock.to("/comments").len();
    e.mock.hang.lock().unwrap().clear();
    assert!(answered, "comments waited for photos: {replies} answered");
    assert_eq!(replies, 8);
    // Everyone's photo is asked for all the same.
    for person in &people {
        let path = format!("/{person}/picture");
        for _ in 0..100 {
            if asked(&e, &path) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(asked(&e, &path), 1, "{person}");
    }
    assert_eq!(e.mock.to("/comments").len(), 8, "nobody is answered twice");
}
