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
    // Emojis are allowed in AI replies until a team switches them off.
    assert_eq!(got["features"]["comment_replies"]["emojis"], true);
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
    e.sql(&format!(
        "UPDATE social_accounts SET display_name = 'Red Bike Co' WHERE team_id = '{}'",
        e.team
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
        // Who answers: the account's name, handle and kind, and the rules for judging its role.
        "<name>Red Bike Co</name>",
        "<handle>page</handle>",
        "<kind>a Facebook Page, which may be a business",
        "work out who is speaking and about what",
        "differ in approach",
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
    // Finished sentences, so only the length decides.
    let long = format!("{}.", "x".repeat(2000));
    let fits = format!("{}.", "y".repeat(1499));
    *e.mock.ai_reply.lock().unwrap() = json!(["Yes, we ship to Spain.", long, fits]).to_string();
    let res = e.post(&path(dm.id), json!({})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let got = res.json::<Value>();
    let shown = got["suggestions"].as_array().unwrap();
    assert_eq!(
        shown,
        &vec![json!("Yes, we ship to Spain."), json!(fits)],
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
    // One usable suggestion is under 3, so each call asked the model once more, paid once.
    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), 4);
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
    app::services::automations::run(&e.state, &e.account, &plain)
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
    assert_eq!(
        off.json::<Value>()["features"]["comment_replies"]["emojis"],
        true
    );
    let mut plain = settings("ours", "suggest");
    plain["features"]["comment_replies"]["emojis"] = json!(false);
    let saved = e.put("/v1/team/ai", plain).await;
    saved.assert_status_ok();
    assert_eq!(
        saved.json::<Value>()["features"]["comment_replies"]["emojis"],
        false
    );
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
async fn automatic_replies_follow_instructions_rules_and_learned_lines() {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    // The team writes instructions and a checked rule, and learns one line.
    let res = e
        .put(
            "/v1/team/ai/reply-setup",
            json!({
                "instructions": "We sell bikes. Sign off with Cheers.",
                "rules": [{"text": "No emoji"}]
            }),
        )
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    e.sql(&format!(
        "INSERT INTO ai_reply_learned_lines (id, team_id, layer_id, text, position, state) \
         SELECT gen_random_uuid(), '{team}', id, 'Mentions the bike shop', 0, 'active' \
         FROM ai_reply_layers WHERE team_id = '{team}' AND social_set_id IS NULL",
        team = e.team
    ))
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
        .expect("the managed automatic reply automation")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // The first answer breaks the checked no-emoji rule; the second keeps every rule.
    *e.mock.ai_queue.lock().unwrap() =
        ["Thanks \u{1F600}".into(), "Thanks for asking!".into()].into();
    let item = e.item("comment", &digits(), "love this", 0).await;
    assert_eq!(e.run(&id, item.id).await.unwrap().0, "sent");
    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), 2, "asked once more");
    let comments = e.mock.to("/comments");
    assert_eq!(comments.len(), 1);
    assert!(comments[0].contains("Thanks+for+asking"), "{}", comments[0]);
    let asked = e.mock.ai_asked.lock().unwrap();
    let first = serde_json::from_str::<Value>(&asked[0].1).unwrap();
    let first_text = first.to_string();
    assert!(first_text.contains("We sell bikes. Sign off with Cheers."));
    assert!(first_text.contains("No emoji"));
    assert!(first_text.contains("Mentions the bike shop"));
    assert!(
        first_text.contains("Playful, short"),
        "the stored automatic prompt stays"
    );
    let second = serde_json::from_str::<Value>(&asked[1].1).unwrap();
    assert!(second
        .to_string()
        .contains("broke these team rules: No emoji"));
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

/// Fewer than 3 usable suggestions (here a hashtag and a cut sentence) asks the model once more,
/// for new ones, and the call is paid once.
#[tokio::test]
#[serial]
async fn a_bad_first_answer_is_asked_again_once_and_paid_once() {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    e.put("/v1/team/ai", settings("ours", "suggest"))
        .await
        .assert_status_ok();
    e.mock.ai_queue.lock().unwrap().extend([
        json!(["Thanks so much!", "Love this #shop", "We will send it on"]).to_string(),
        json!([
            "Thanks so much!",
            "Glad you like it.",
            "It ships on Monday."
        ])
        .to_string(),
    ]);
    let bucket = format!("ai-own:team:{}", e.team);
    let comment = e.store_item(&digits(), "love it").await;
    let res = e
        .post(
            &format!("/v1/inbox-items/{}/suggestions", comment.id),
            json!({}),
        )
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(
        res.json::<Value>()["suggestions"],
        json!([
            "Thanks so much!",
            "Glad you like it.",
            "It ships on Monday."
        ])
    );
    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), 2);
    assert_eq!(e.count_hits(&bucket).await, 1, "paid once");
    // The second ask is told what was already kept, so it writes new ones.
    let asked = e.mock.ai_asked.lock().unwrap().clone();
    assert!(asked[1].1.contains("Thanks so much!"), "{}", asked[1].1);
}

/// A member's note on Regenerate reaches the prompt.
#[tokio::test]
#[serial]
async fn feedback_reaches_the_prompt() {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    e.put("/v1/team/ai", settings("ours", "suggest"))
        .await
        .assert_status_ok();
    *e.mock.ai_reply.lock().unwrap() =
        json!(["Thanks!", "Glad you like it.", "See you soon."]).to_string();
    let comment = e.store_item(&digits(), "love it").await;
    let res = e
        .post(
            &format!("/v1/inbox-items/{}/suggestions", comment.id),
            json!({"previous": ["Thank you!"], "feedback": "Shorter, mention the free plan"}),
        )
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let asked = e.mock.ai_asked.lock().unwrap().clone();
    assert!(asked[0].1.contains("Shorter, mention the free plan"));
    assert!(asked[0].1.contains("Thank you!"));
}

/// The reply a person sends after asking for suggestions is kept (and marked edited when it is
/// not one of them); a reply with no suggestions shown, or a team that turned learning off,
/// keeps nothing. A kept reply shows in the next prompt of the same team, never another's, and
/// goes with its item.
#[tokio::test]
#[serial]
async fn sent_replies_are_learned_per_team_only_when_the_team_learns() {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    e.put("/v1/team/ai", settings("ours", "suggest"))
        .await
        .assert_status_ok();
    *e.mock.ai_reply.lock().unwrap() =
        json!(["Thanks!", "Glad you like it.", "See you soon."]).to_string();
    let kept = |team: uuid::Uuid| {
        format!("SELECT count(*) AS n FROM ai_reply_examples WHERE team_id = '{team}' AND reply IS NOT NULL")
    };
    let suggest = |id: uuid::Uuid| format!("/v1/inbox-items/{id}/suggestions");
    let send = |id: uuid::Uuid| format!("/v1/inbox-items/{id}/reply");

    // Asked, then a reply of our own words: kept, edited.
    let a = e.store_item(&digits(), "where do you ship from").await;
    e.post(&suggest(a.id), json!({})).await.assert_status_ok();
    e.post(&send(a.id), json!({"text": "From Dhaka, every weekday."}))
        .await
        .assert_status(axum::http::StatusCode::CREATED);
    assert_eq!(e.count(&kept(e.team)).await, 1);
    assert_eq!(
        e.count(&format!(
            "SELECT count(*) AS n FROM ai_reply_examples WHERE inbox_item_id = '{}' AND edited",
            a.id
        ))
        .await,
        1
    );
    // Not asked: nothing kept.
    let b = e.store_item(&digits(), "nice").await;
    e.post(&send(b.id), json!({"text": "Thanks!"}))
        .await
        .assert_status(axum::http::StatusCode::CREATED);
    assert_eq!(e.count(&kept(e.team)).await, 1);

    // Another team's reply, stored as theirs, never reaches this team's prompt.
    let other = uuid::Uuid::now_v7();
    let other_account = uuid::Uuid::now_v7();
    let other_item = uuid::Uuid::now_v7();
    e.sql(&format!(
        "INSERT INTO teams (id, name, code) VALUES ('{other}', 'other', 'zz{}'); \
         INSERT INTO social_accounts (id, team_id, provider, external_id, access_token) \
           VALUES ('{other_account}', '{other}', 'facebook', 'x{}', decode('00', 'hex')); \
         INSERT INTO inbox_items (id, team_id, social_account_id, platform, kind, remote_id, \
           author_id, text, received_at) VALUES ('{other_item}', '{other}', '{other_account}', \
           'facebook', 'comment', 'o1', 'p', 'their comment', now()); \
         INSERT INTO ai_reply_examples (id, team_id, social_account_id, inbox_item_id, platform, \
           via, comment, reply, sent_at) VALUES (gen_random_uuid(), '{other}', '{other_account}', \
           '{other_item}', 'facebook', 'public', 'their comment', 'OTHER TEAM SECRET REPLY', now())",
        digits()[..4].replace(['0', '1'], "a"),
        digits()
    ))
    .await;
    let c = e.store_item(&digits(), "do you ship to Chittagong").await;
    e.post(&suggest(c.id), json!({})).await.assert_status_ok();
    let prompt = e.mock.ai_asked.lock().unwrap().last().unwrap().1.clone();
    assert!(
        prompt.contains("<sent>From Dhaka, every weekday.</sent>"),
        "{prompt}"
    );
    assert!(!prompt.contains("OTHER TEAM SECRET REPLY"), "{prompt}");

    // Learning off: asked and answered, nothing kept, and no examples in the prompt.
    let mut off = settings("ours", "suggest");
    off["learn"] = json!(false);
    e.put("/v1/team/ai", off).await.assert_status_ok();
    e.post(&send(c.id), json!({"text": "Yes, in 3 days."}))
        .await
        .assert_status(axum::http::StatusCode::CREATED);
    assert_eq!(e.count(&kept(e.team)).await, 1);
    let d = e.store_item(&digits(), "and Sylhet").await;
    e.post(&suggest(d.id), json!({})).await.assert_status_ok();
    let prompt = e.mock.ai_asked.lock().unwrap().last().unwrap().1.clone();
    assert!(!prompt.contains("<example>"), "{prompt}");

    // The kept reply goes with its item.
    e.sql(&format!("DELETE FROM inbox_items WHERE id = '{}'", a.id))
        .await;
    assert_eq!(e.count(&kept(e.team)).await, 0);
}

/// The voice is written from the team's own kept replies: under 3 it says so, from 3 it answers
/// the model's draft.
#[tokio::test]
#[serial]
async fn the_voice_is_written_from_the_teams_own_replies() {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    e.put("/v1/team/ai", settings("ours", "suggest"))
        .await
        .assert_status_ok();
    let res = e.post("/v1/team/ai/voice", json!({})).await;
    assert_eq!(
        res.json::<Value>()["error"],
        "no_examples",
        "{}",
        res.text()
    );
    for n in 0..3 {
        let item = e.store_item(&digits(), &format!("question {n}")).await;
        e.sql(&format!(
            "INSERT INTO ai_reply_examples (id, team_id, social_account_id, inbox_item_id, \
             platform, via, comment, reply, sent_at) VALUES (gen_random_uuid(), '{}', '{}', '{}', \
             'facebook', 'public', 'question {n}', 'Answer {n}.', now())",
            e.team, item.social_account_id, item.id
        ))
        .await;
    }
    *e.mock.ai_reply.lock().unwrap() = "Warm, short, plain words.".into();
    let res = e.post("/v1/team/ai/voice", json!({})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(res.json::<Value>()["voice"], "Warm, short, plain words.");
    let asked = e.mock.ai_asked.lock().unwrap().last().unwrap().1.clone();
    assert!(asked.contains("Answer 2."), "{asked}");
}
