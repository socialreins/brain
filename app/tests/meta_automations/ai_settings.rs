//! The team's AI settings (`/v1/team/ai`): AI is off until a team turns it on, a team's own
//! compatible endpoint is used and can be tested, reply suggestions read the post and the thread
//! and send nothing, and automatic replies answer a comment once and leave alone what another
//! automation handled.
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

use serial_test::serial;

use super::support::*;

fn settings(source: &str, mode: &str) -> Value {
    json!({"source": source, "tone": "Playful, short",
        "features": {"comment_replies": {"mode": mode}}})
}

#[tokio::test]
#[serial]
async fn ai_is_off_until_the_team_turns_it_on() {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    e.sql(&format!("DELETE FROM team_ai WHERE team_id = '{}'", e.team))
        .await;
    let got = e.get("/v1/team/ai").await.json::<Value>();
    assert_eq!(got["source"], "off", "{got}");
    assert_eq!(got["features"]["comment_replies"]["mode"], "off");
    assert_eq!(got["ours_available"], true);

    *e.mock.ai_reply.lock().unwrap() = "Thanks!".into();
    let a = e
        .automation(json!({"name": "AI", "trigger": "comment_received",
            "actions": [{"type": "ai_reply_publicly", "prompt": "Thank them"}]}))
        .await;
    let item = e.item("comment", &digits(), "love it", 0).await;
    let run = e.run(&a, item.id).await.unwrap();
    assert_eq!(
        (run.0.as_str(), run.1.as_deref()),
        ("skipped", Some("ai_off"))
    );
    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), 0);

    // A feature needs a source, and "own" needs a key.
    let res = e.put("/v1/team/ai", settings("off", "suggest")).await;
    assert_eq!(
        (
            res.status_code().as_u16(),
            res.json::<Value>()["error"].clone()
        ),
        (422, json!("ai_off"))
    );
    let res = e.put("/v1/team/ai", settings("own", "off")).await;
    assert_eq!(res.json::<Value>()["error"], "no_ai_key");
    let res = e
        .put(
            "/v1/team/ai",
            json!({"source": "ours", "tone": "{name}",
        "features": {"comment_replies": {"mode": "off"}}}),
        )
        .await;
    assert_eq!(res.json::<Value>()["error"], "invalid_tone");

    let res = e.put("/v1/team/ai", settings("ours", "off")).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let got = res.json::<Value>();
    assert_eq!(got["source"], "ours");
    assert_eq!(got["tone"], "Playful, short");
    assert_eq!(got["usage"], json!({"used": 0, "cap": 200}), "{got}");
    let next = e.item("comment", &digits(), "love it too", 0).await;
    assert_eq!(e.run(&a, next.id).await.unwrap().0, "sent");
    let got = e.get("/v1/team/ai").await.json::<Value>();
    assert_eq!(got["usage"]["used"], 1, "the allowance shows what was used");
}

#[tokio::test]
#[serial]
async fn a_compatible_endpoint_is_saved_tested_and_used() {
    let e = env().await;
    let key = json!({"provider": "openai", "key": "gsk_testkey1234",
        "base_url": format!("{}/openai/v1/", e.base), "model": "llama-x"});
    let mut no_model = key.clone();
    no_model["model"] = Value::Null;
    let res = e.put("/v1/team/ai-key", no_model).await;
    assert_eq!(res.json::<Value>()["error"], "invalid_model");
    let mut bad_url = key.clone();
    bad_url["base_url"] = json!("ftp://example.com/v1");
    let res = e.put("/v1/team/ai-key", bad_url).await;
    assert_eq!(res.json::<Value>()["error"], "invalid_base_url");

    let res = e.put("/v1/team/ai-key", key).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let saved = res.json::<Value>();
    assert_eq!(saved["base_url"], format!("{}/openai/v1", e.base));
    assert_eq!(saved["model"], "llama-x");
    assert_eq!(saved["last4"], "1234");
    assert!(saved.get("key").is_none());
    // Saving a key makes it the team's source.
    let got = e.get("/v1/team/ai").await.json::<Value>();
    assert_eq!(got["source"], "own");
    assert_eq!(got["key"]["model"], "llama-x");
    assert_eq!(
        got["usage"],
        Value::Null,
        "the team's own key is not metered"
    );

    *e.mock.ai_reply.lock().unwrap() = "OK".into();
    let res = e.post("/v1/team/ai-key/test", json!({})).await;
    assert_eq!(
        res.json::<Value>(),
        json!({"ok": true, "status": null, "model": "llama-x"})
    );
    let asked = e.mock.ai_asked.lock().unwrap().clone();
    assert_eq!(asked[0].0, "/openai/v1/chat/completions");
    let body: Value = serde_json::from_str(&asked[0].1).unwrap();
    assert_eq!(body["model"], "llama-x");
    assert_eq!(
        body["max_tokens"], 4000,
        "compatible servers take max_tokens"
    );
}

#[tokio::test]
#[serial]
async fn suggestions_read_the_post_and_the_thread_and_send_nothing() {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    let path = |id: uuid::Uuid| format!("/v1/inbox-items/{id}/suggestions");
    let first = e.store_item(&digits(), "Is it in blue?").await;
    let item = e.store_item(&digits(), "How much is it?").await;
    // Off until the feature is on.
    let res = e.post(&path(item.id), json!({})).await;
    assert_eq!(res.json::<Value>()["error"], "feature_off");
    e.put("/v1/team/ai", settings("ours", "suggest"))
        .await
        .assert_status_ok();

    // The comment is under one of the team's posts.
    e.sql(&format!(
        "INSERT INTO posts (id, team_id, social_set_id, platform, body, media, media_alt, status) \
         SELECT gen_random_uuid(), team_id, id, 'facebook', 'Our new red bike', \
         '[\"https://cdn.example/a.jpg\"]', '[\"a red bike by a lake\"]', 'published' \
         FROM social_sets WHERE team_id = '{}' LIMIT 1;
         UPDATE inbox_items SET post_id = (SELECT id FROM posts WHERE team_id = '{}' LIMIT 1) \
         WHERE id = '{}'",
        e.team, e.team, item.id
    ))
    .await;
    *e.mock.ai_reply.lock().unwrap() = r#"["It is 300 dollars!", "Visit evil.com",
        "it is 300 dollars!", "Glad you asked.", "DM us!"]"#
        .into();
    let res = e.post(&path(item.id), json!({})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let got = res.json::<Value>();
    assert_eq!(
        got["suggestions"],
        json!(["It is 300 dollars!", "Glad you asked.", "DM us!"]),
        "a link nobody gave and a repeat are dropped: {got}"
    );
    let asked = e.mock.ai_asked.lock().unwrap().clone();
    let prompt = &asked[0].1;
    for part in [
        "Our new red bike",
        "a red bike by a lake",
        "Is it in blue?",
        "How much is it?",
        "Playful, short",
    ] {
        assert!(prompt.contains(part), "{part} in {prompt}");
    }
    assert_eq!(e.mock.sent(), 0, "a suggestion is never sent");
    assert_eq!(e.count_hits(&format!("ai-own:team:{}", e.team)).await, 1);

    // A respin names what was shown, and an answer with nothing usable gives its slot back.
    *e.mock.ai_reply.lock().unwrap() = r#"["It is 300 dollars!"]"#.into();
    let res = e
        .post(&path(item.id), json!({"previous": ["It is 300 dollars!"]}))
        .await;
    assert_eq!(
        (
            res.status_code().as_u16(),
            res.json::<Value>()["error"].clone()
        ),
        (502, json!("ai_failed"))
    );
    assert!(e.mock.ai_asked.lock().unwrap()[1]
        .1
        .contains("unlike these already shown"));
    assert_eq!(e.count_hits(&format!("ai-own:team:{}", e.team)).await, 1);

    let like = e.item("like", &digits(), "liked our post", 0).await;
    let res = e.post(&path(like.id), json!({})).await;
    assert_eq!(res.json::<Value>()["error"], "not_a_comment");
    let _ = first;
}

#[tokio::test]
#[serial]
async fn a_dm_gets_suggestions_within_its_message_limit() {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    let path = |id: uuid::Uuid| format!("/v1/inbox-items/{id}/suggestions");
    e.put("/v1/team/ai", settings("ours", "suggest"))
        .await
        .assert_status_ok();

    // Two messages of one conversation, so the prompt reads the thread.
    let person = digits();
    e.store_dm(&e.account, &person, "Hello, do you ship to Spain?", 20)
        .await;
    let dm = e
        .store_dm(&e.account, &person, "And how long does it take?", 5)
        .await;
    let long = "x".repeat(2001);
    let fits = "y".repeat(1500);
    *e.mock.ai_reply.lock().unwrap() = json!(["Yes, we ship to Spain.", long, fits]).to_string();
    let res = e.post(&path(dm.id), json!({})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let got = res.json::<Value>();
    let shown = got["suggestions"].as_array().unwrap();
    assert_eq!(
        shown,
        &vec![json!("Yes, we ship to Spain."), json!("y".repeat(1500))],
        "a 2001 character reply is over Facebook's 2000 limit, 1500 is not: {got}"
    );
    let asked = e.mock.ai_asked.lock().unwrap().clone();
    let prompt = &asked[0].1;
    for part in [
        "direct message",
        "at most 1000 characters",
        "Hello, do you ship to Spain?",
        "And how long does it take?",
        "Playful, short",
    ] {
        assert!(prompt.contains(part), "{part} in {prompt}");
    }
    assert!(!prompt.contains("<post>"), "a DM has no post: {prompt}");
    assert_eq!(e.mock.sent(), 0, "a suggestion is never sent");

    // `previous` asks for different ones, and an answer that repeats them gives its slot back.
    *e.mock.ai_reply.lock().unwrap() = "Yes, we ship to Spain.".into();
    let res = e
        .post(
            &path(dm.id),
            json!({"previous": ["Yes, we ship to Spain."]}),
        )
        .await;
    assert_eq!(
        (
            res.status_code().as_u16(),
            res.json::<Value>()["error"].clone()
        ),
        (502, json!("ai_failed"))
    );
    assert!(e.mock.ai_asked.lock().unwrap()[1]
        .1
        .contains("unlike these already shown"));
}

#[tokio::test]
#[serial]
async fn a_dm_a_reply_could_not_take_is_refused_with_its_code() {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    let path = |id: uuid::Uuid| format!("/v1/inbox-items/{id}/suggestions");
    e.put("/v1/team/ai", settings("ours", "suggest"))
        .await
        .assert_status_ok();
    *e.mock.ai_reply.lock().unwrap() = "Sure!".into();

    // Threads has no messages at all.
    let threads = new_account(&e.state, &e.db, e.team, "threads", &digits()).await;
    let dm = e.store_dm(&threads, &digits(), "hi", 0).await;
    let res = e.post(&path(dm.id), json!({})).await;
    assert_eq!(
        (
            res.status_code().as_u16(),
            res.json::<Value>()["error"].clone()
        ),
        (422, json!("threads_no_dm"))
    );

    // Meta takes a message for 24 hours after the person's last one.
    let late = e.store_dm(&e.account, &digits(), "hello?", 25 * 60).await;
    let res = e.post(&path(late.id), json!({})).await;
    assert_eq!(
        (
            res.status_code().as_u16(),
            res.json::<Value>()["error"].clone()
        ),
        (422, json!("outside_window"))
    );

    // A Bluesky account connected without DM access, and an X token without the DM scope.
    let bluesky = new_account(&e.state, &e.db, e.team, "bluesky", &digits()).await;
    let dm = e.store_dm(&bluesky, &digits(), "hi", 0).await;
    let res = e.post(&path(dm.id), json!({})).await;
    assert_eq!(
        (
            res.status_code().as_u16(),
            res.json::<Value>()["error"].clone()
        ),
        (422, json!("no_dm_access"))
    );
    let x = new_account(&e.state, &e.db, e.team, "x", &digits()).await;
    let dm = e.store_dm(&x, &digits(), "hi", 0).await;
    let res = e.post(&path(dm.id), json!({})).await;
    assert_eq!(
        (
            res.status_code().as_u16(),
            res.json::<Value>()["error"].clone()
        ),
        (422, json!("x_reconnect_required"))
    );

    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), 0, "nobody is asked");
    assert_eq!(
        e.count_hits(&format!("ai-own:team:{}", e.team)).await,
        0,
        "and nothing is charged"
    );
}

#[tokio::test]
#[serial]
async fn a_dm_suggestion_is_charged_like_a_comment_one() {
    let e = env_with(Opts {
        ai_key: true,
        ai_cap: Some(2),
        ..Opts::default()
    })
    .await;
    let path = |id: uuid::Uuid| format!("/v1/inbox-items/{id}/suggestions");
    e.put("/v1/team/ai", settings("ours", "suggest"))
        .await
        .assert_status_ok();
    *e.mock.ai_reply.lock().unwrap() = r#"["Thanks!"]"#.into();
    let bucket = format!("ai-own:team:{}", e.team);

    let comment = e.store_item(&digits(), "love it").await;
    let res = e.post(&path(comment.id), json!({})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(e.count_hits(&bucket).await, 1);

    let dm = e.store_dm(&e.account, &digits(), "hello", 0).await;
    let res = e.post(&path(dm.id), json!({})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(
        e.count_hits(&bucket).await,
        2,
        "a DM takes the same slot as a comment"
    );

    // The same cap: the next call, on a DM, is refused before anyone is asked.
    let next = e.store_dm(&e.account, &digits(), "and again", 0).await;
    let res = e.post(&path(next.id), json!({})).await;
    assert_eq!(
        (
            res.status_code().as_u16(),
            res.json::<Value>()["error"].clone()
        ),
        (429, json!("ai_daily_cap"))
    );
    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
#[serial]
async fn automatic_replies_answer_once_and_skip_what_an_automation_handled() {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    *e.mock.ai_reply.lock().unwrap() = "Thanks so much!".into();
    // Another automation holds a draft for comments about the price.
    let draft = e
        .automation(json!({"name": "Price", "trigger": "comment_received",
            "conditions": {"keywords": ["price"]},
            "actions": [{"type": "ai_draft_reply", "prompt": "Say the price is on the site"}]}))
        .await;
    let res = e.put("/v1/team/ai", settings("ours", "auto")).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert!(res.json::<Value>()["auto_automation"].is_i64());
    let list = e.get("/v1/automations").await.json::<Vec<Value>>();
    let managed = list
        .iter()
        .find(|a| a["managed"] == true)
        .expect("the managed one");
    let id = managed["id"].as_str().unwrap().to_owned();
    assert_eq!(managed["cooldown_minutes"], 10);
    assert_eq!(managed["actions"][0]["type"], "ai_reply_publicly");
    assert!(managed["actions"][0]["prompt"]
        .as_str()
        .unwrap()
        .contains("Playful, short"));
    // Changed only in the AI settings.
    let res = e.delete(&format!("/v1/automations/{id}")).await;
    assert_eq!(
        (
            res.status_code().as_u16(),
            res.json::<Value>()["error"].clone()
        ),
        (409, json!("managed"))
    );
    let res = e
        .post(&format!("/v1/automations/{id}/disable"), json!({}))
        .await;
    assert_eq!(res.status_code(), 409);

    let plain = e.item("comment", &digits(), "love this", 0).await;
    assert_eq!(e.run(&id, plain.id).await.unwrap().0, "sent");
    assert_eq!(e.mock.to("/comments").len(), 1, "one public reply");
    // The same comment again (the sweep takes it) is never answered twice.
    socialreins_brain::automations::run(&e.state, &e.account, &plain)
        .await
        .unwrap();
    assert_eq!(e.mock.to("/comments").len(), 1);

    let priced = e.item("comment", &digits(), "what is the price", 0).await;
    assert_eq!(e.run(&draft, priced.id).await.unwrap().0, "sent");
    let run = e.run(&id, priced.id).await.unwrap();
    assert_eq!(
        (run.0.as_str(), run.1.as_deref()),
        ("skipped", Some("handled"))
    );
    assert_eq!(e.mock.to("/comments").len(), 1);

    // With the sub-option off it answers that kind too.
    let mut body = settings("ours", "auto");
    body["features"]["comment_replies"]["skip_handled"] = json!(false);
    e.put("/v1/team/ai", body).await.assert_status_ok();
    let again = e.item("comment", &digits(), "price please", 0).await;
    assert_eq!(e.run(&id, again.id).await.unwrap().0, "sent");
    assert_eq!(e.mock.to("/comments").len(), 2);

    // Off switches the automation off and keeps it for its history.
    let off = e.put("/v1/team/ai", settings("ours", "suggest")).await;
    assert_eq!(off.json::<Value>()["auto_automation"], Value::Null);
    let shown = e
        .get(&format!("/v1/automations/{id}"))
        .await
        .json::<Value>();
    assert_eq!(
        (shown["active"].clone(), shown["managed"].clone()),
        (json!(false), json!(true))
    );
    let quiet = e.item("comment", &digits(), "nice", 0).await;
    assert_eq!(e.run(&id, quiet.id).await, None);
}

#[tokio::test]
#[serial]
async fn only_a_reply_dm_or_draft_counts_as_handled() {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    *e.mock.ai_reply.lock().unwrap() = "Thanks so much!".into();
    let me = e.get("/auth/me").await.json::<Value>();
    let assign = e
        .automation(json!({"name": "Assign", "trigger": "comment_received",
            "conditions": {"keywords": ["help"]},
            "actions": [{"type": "assign", "user_id": me["id"]}]}))
        .await;
    let dm = e
        .automation(json!({"name": "DM", "trigger": "comment_received",
            "conditions": {"keywords": ["link"]},
            "actions": [{"type": "send_dm", "text": "Here you go"}]}))
        .await;
    e.put("/v1/team/ai", settings("ours", "auto"))
        .await
        .assert_status_ok();
    let id = e
        .get("/v1/automations")
        .await
        .json::<Vec<Value>>()
        .into_iter()
        .find(|a| a["managed"] == true)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Assigning answered nobody: the automatic reply still goes.
    let assigned = e.item("comment", &digits(), "help please", 0).await;
    assert_eq!(e.run(&assign, assigned.id).await.unwrap().0, "sent");
    assert_eq!(e.run(&id, assigned.id).await.unwrap().0, "sent");
    assert_eq!(e.mock.to("/comments").len(), 1);

    // A DM did: the automatic reply leaves it alone.
    let linked = e.item("comment", &digits(), "send the link", 0).await;
    assert_eq!(e.run(&dm, linked.id).await.unwrap().0, "sent");
    let run = e.run(&id, linked.id).await.unwrap();
    assert_eq!(
        (run.0.as_str(), run.1.as_deref()),
        ("skipped", Some("handled"))
    );
    assert_eq!(e.mock.to("/comments").len(), 1);
}
