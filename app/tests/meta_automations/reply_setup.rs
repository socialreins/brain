//! Setup for AI replies (decision 0037 in ArchBoss, step 2): a team's own instructions and
//! rules, for the team and for single sets (`/v1/team/ai/reply-setup`,
//! `/v1/social-sets/{id}/reply-setup`). Setup comes before the first suggestion, a team that
//! already used suggestions keeps working with its voice, a set adds to the team's and
//! switches single rules off, a reply that breaks a checked rule is asked again once and then
//! dropped, and the preview is the text the model is sent.
use axum::http::StatusCode;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use uuid::Uuid;

use serial_test::serial;

use super::support::*;

const SETUP: &str = "/v1/team/ai/reply-setup";
const FINE: [&str; 3] = ["Thanks!", "Glad you like it.", "See you soon."];

fn set_path(set: Uuid) -> String {
    format!("/v1/social-sets/{set}/reply-setup")
}

/// A team with our key and Comment replies on `mode`, whose model answers `FINE`. As every
/// team of `env_with` it counts as set up.
async fn team(mode: &str) -> Env {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    e.put(
        "/v1/team/ai",
        json!({"source": "ours", "tone": "Playful, short",
            "features": {"comment_replies": {"mode": mode}}}),
    )
    .await
    .assert_status_ok();
    *e.mock.ai_reply.lock().unwrap() = json!(FINE).to_string();
    e
}

/// Makes `e`'s team one that never set up: as a team that turns AI replies on from now.
async fn never_set_up(e: &Env) {
    e.sql(&format!(
        "DELETE FROM ai_reply_layers WHERE team_id = '{}'",
        e.team
    ))
    .await;
}

async fn suggest(e: &Env, item: Uuid) -> axum_test::TestResponse {
    e.post(&format!("/v1/inbox-items/{item}/suggestions"), json!({}))
        .await
}

fn code_of(res: &axum_test::TestResponse) -> (u16, Value) {
    (
        res.status_code().as_u16(),
        res.json::<Value>()["error"].clone(),
    )
}

/// The instructions and the message of the model's last call.
fn asked(e: &Env) -> (String, String) {
    let body = e.mock.ai_asked.lock().unwrap().last().unwrap().1.clone();
    let body: Value = serde_json::from_str(&body).unwrap();
    (
        body["system"].as_str().unwrap().to_owned(),
        body["messages"][0]["content"].as_str().unwrap().to_owned(),
    )
}

/// A new set of the team that holds `account`.
async fn new_set(e: &Env, name: &str, account: Uuid) -> Uuid {
    let res = e.post("/v1/social-sets", json!({"name": name})).await;
    assert_eq!(res.status_code(), StatusCode::CREATED, "{}", res.text());
    let id: Uuid = res.json::<Value>()["id"].as_str().unwrap().parse().unwrap();
    e.sql(&format!(
        "INSERT INTO social_account_social_set (social_account_id, social_set_id) \
         VALUES ('{account}', '{id}')"
    ))
    .await;
    id
}

/// A team code nobody has: six characters of the alphabet `teams.code` takes.
fn team_code() -> String {
    const ALPHABET: &[u8] = b"23456789abcdefghjkmnpqrstuvwxyz";
    let bytes = *Uuid::new_v4().as_bytes();
    bytes[..6]
        .iter()
        .map(|b| ALPHABET[usize::from(*b) % ALPHABET.len()] as char)
        .collect()
}

fn texts(rules: &Value) -> Vec<(String, Value, bool)> {
    rules
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["text"].as_str().unwrap().to_owned(),
                r["check"].clone(),
                r["recognised"].as_bool().unwrap(),
            )
        })
        .collect()
}

/// Turning AI replies on does not start suggestions: a team that turns them on from now is
/// led to setup first, nothing is asked or paid meanwhile, and "I want none" is a setup.
#[tokio::test]
#[serial]
async fn a_new_team_sets_up_before_suggestions_run() {
    let e = team("off").await;
    never_set_up(&e).await;
    e.put(
        "/v1/team/ai",
        json!({"source": "ours", "features": {"comment_replies": {"mode": "suggest"}}}),
    )
    .await
    .assert_status_ok();
    let got = e.get("/v1/team/ai").await.json::<Value>();
    assert_eq!(got["reply_setup"], false, "{got}");
    let shown = e.get(SETUP).await.json::<Value>();
    assert_eq!(shown["setup"], false, "{shown}");
    assert_eq!(shown["level"], "team");
    let limits = &shown["limits"];
    assert_eq!(
        (
            &limits["instructions_chars"],
            &limits["rules"],
            &limits["rule_chars"],
            &limits["extra_languages"]
        ),
        (&json!(2000), &json!(30), &json!(200), &json!(5))
    );
    // English until the team picks, and Bengali is one of the languages it may pick.
    assert_eq!(shown["language"], "en");
    assert_eq!(shown["extra_languages"], json!([]));
    assert!(limits["languages"]
        .as_array()
        .unwrap()
        .contains(&json!({"code": "bn", "name": "Bengali"})));

    let item = e.store_item(&digits(), "love it").await;
    let res = suggest(&e, item.id).await;
    assert_eq!(res.status_code(), StatusCode::CONFLICT, "{}", res.text());
    assert_eq!(
        res.json::<Value>(),
        json!({"error": "setup_needed", "level": "team", "set_id": null})
    );
    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), 0);
    assert_eq!(e.count_hits(&format!("ai-own:team:{}", e.team)).await, 0);

    // An empty setup has to be meant.
    let res = e.put(SETUP, json!({})).await;
    assert_eq!(code_of(&res), (422, json!("confirm_none")));
    let res = e
        .put(SETUP, json!({"instructions": "  ", "rules": []}))
        .await;
    assert_eq!(code_of(&res), (422, json!("confirm_none")));
    let res = suggest(&e, item.id).await;
    assert_eq!(res.status_code(), StatusCode::CONFLICT);

    let res = e.put(SETUP, json!({"none": true})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let saved = res.json::<Value>();
    assert_eq!(saved["setup"], true, "{saved}");
    assert!(saved["setup_at"].is_string());
    assert_eq!(saved["instructions"], Value::Null);
    assert_eq!(saved["rules"], json!([]));
    assert_eq!(
        e.get("/v1/team/ai").await.json::<Value>()["reply_setup"],
        true
    );
    let res = suggest(&e, item.id).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(res.json::<Value>()["suggestions"], json!(FINE));
    // With nothing written the prompt says nothing about team instructions.
    let (system, user) = asked(&e);
    assert!(!system.contains("team_instructions") && !user.contains("team_instructions"));
}

/// The migration's rule for "already using": a team whose AI source and Comment replies were
/// both on is set up without doing anything, and its prompt is the one it had, voice and all.
/// A team with either off is not. Saving instructions then takes the voice's place.
#[tokio::test]
#[serial]
async fn a_team_already_using_suggestions_keeps_working_with_its_voice() {
    let e = team("off").await;
    never_set_up(&e).await;
    e.put(
        "/v1/team/ai",
        json!({"source": "ours", "tone": "Playful, short", "voice": "Short and dry.",
            "features": {"comment_replies": {"mode": "suggest"}}}),
    )
    .await
    .assert_status_ok();
    // Two more teams as the migration finds them: replies off, and replies on with AI off.
    let (quiet, dark) = (Uuid::now_v7(), Uuid::now_v7());
    e.sql(&format!(
        "INSERT INTO teams (id, name, code) VALUES ('{quiet}', 'quiet', '{}'), \
           ('{dark}', 'dark', '{}'); \
         INSERT INTO team_ai (team_id, source, comment_replies) VALUES \
           ('{quiet}', 'ours', 'off'), ('{dark}', 'off', 'suggest')",
        team_code(),
        team_code()
    ))
    .await;
    e.sql(migration::m20270164_000001_reply_setup::ALREADY_USING)
        .await;
    let rows = |team: Uuid| {
        format!(
            "SELECT count(*) AS n FROM ai_reply_layers WHERE team_id = '{team}' \
             AND social_set_id IS NULL AND setup_at IS NOT NULL AND instructions IS NULL"
        )
    };
    assert_eq!(e.count(&rows(e.team)).await, 1);
    assert_eq!(e.count(&rows(quiet)).await, 0);
    assert_eq!(e.count(&rows(dark)).await, 0);
    // Run again (a second boot never happens, but the statement is safe): still one row.
    e.sql(migration::m20270164_000001_reply_setup::ALREADY_USING)
        .await;
    assert_eq!(e.count(&rows(e.team)).await, 1);

    let shown = e.get(SETUP).await.json::<Value>();
    assert_eq!(shown["setup"], true, "{shown}");
    assert_eq!(shown["instructions"], "Short and dry.");
    assert_eq!(shown["instructions_from"], "voice");

    let item = e.store_item(&digits(), "love it").await;
    let res = suggest(&e, item.id).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let (system, user) = asked(&e);
    assert!(
        user.contains("<tone>\nPlayful, short\n</tone>\n\n<voice>\nShort and dry.\n</voice>\n\n"),
        "{user}"
    );
    assert!(!system.contains("team_instructions") && !user.contains("team_instructions"));
    let preview = e
        .get("/v1/team/ai/reply-setup/preview")
        .await
        .json::<Value>();
    assert_eq!(
        preview["prompt"],
        "<tone>\nPlayful, short\n</tone>\n\n<voice>\nShort and dry.\n</voice>\n\n"
    );
    assert_eq!(preview["guidance"], "");
    assert_eq!(preview["lines"][1]["kind"], "voice");

    // Instructions of its own take the voice's place: the prompt never carries both.
    let res = e
        .put(SETUP, json!({"instructions": "We sell bikes. Dry humour."}))
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(res.json::<Value>()["instructions_from"], "saved");
    suggest(&e, item.id).await.assert_status_ok();
    let (system, user) = asked(&e);
    assert!(!user.contains("<voice>"), "{user}");
    assert!(
        user.contains("<instructions from=\"team\">\nWe sell bikes. Dry humour.\n</instructions>"),
        "{user}"
    );
    assert!(system.contains("<team_instructions> is written by the team"));
    // The voice itself is kept where it was.
    assert_eq!(
        e.get("/v1/team/ai").await.json::<Value>()["voice"],
        "Short and dry."
    );
}

/// The obvious rule wordings get their check when saved, the others are only stated, a saved
/// rule keeps its id when sent back, and the caps hold.
#[tokio::test]
#[serial]
async fn rules_are_recognised_when_saved_and_capped() {
    let e = team("suggest").await;
    let rule = |text: &str| json!({"text": text});
    let res = e
        .put(
            SETUP,
            json!({"instructions": " We sell bikes. ", "rules": [
                rule("No em dashes"), rule("Max 2 sentences"), rule("No emoji"),
                rule("No hashtags"), rule("Max 200 characters"), rule("Never say sorry"),
                rule("Don't use the word cheap"), rule("Never apologise for the bank"),
                {"text": "Keep it tight", "check": {"kind": "max_words", "max": 20}},
                {"text": "Never say thanks", "checked": false}]}),
        )
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let saved = res.json::<Value>();
    assert_eq!(saved["instructions"], "We sell bikes.");
    assert_eq!(saved["instructions_from"], "saved");
    let banned = |t: &str| json!({"kind": "banned_text", "text": t});
    let own = |t: &str, check: Value, recognised: bool| (t.to_owned(), check, recognised);
    assert_eq!(
        texts(&saved["rules"]),
        vec![
            own("No em dashes", banned("\u{2014}"), true),
            own(
                "Max 2 sentences",
                json!({"kind": "max_sentences", "max": 2}),
                true
            ),
            own("No emoji", json!({"kind": "no_emoji"}), true),
            own("No hashtags", json!({"kind": "no_hashtags"}), true),
            own(
                "Max 200 characters",
                json!({"kind": "max_characters", "max": 200}),
                true
            ),
            own("Never say sorry", banned("sorry"), true),
            own("Don't use the word cheap", banned("cheap"), true),
            own("Never apologise for the bank", Value::Null, false),
            own(
                "Keep it tight",
                json!({"kind": "max_words", "max": 20}),
                false
            ),
            own("Never say thanks", Value::Null, false),
        ]
    );
    assert_eq!(saved["rules"][9]["checked"], false);

    // Sent back as answered, with one rule reworded: ids stay, the check follows the words.
    let mut again = saved["rules"].clone();
    again[1]["text"] = json!("Max 3 sentences");
    let res = e.put(SETUP, json!({"rules": again})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let second = res.json::<Value>();
    assert_eq!(second["instructions"], Value::Null);
    for n in 0..10 {
        assert_eq!(second["rules"][n]["id"], saved["rules"][n]["id"]);
    }
    assert_eq!(
        second["rules"][1]["check"],
        json!({"kind": "max_sentences", "max": 3})
    );
    assert_eq!(second["rules"][8]["check"]["kind"], "max_words");
    assert_eq!(e.get(SETUP).await.json::<Value>()["rules"], second["rules"]);

    // The caps: 2000 characters of instructions, 30 rules, 200 characters a rule.
    let res = e
        .put(SETUP, json!({"instructions": "\u{0995}".repeat(2000)}))
        .await;
    assert_eq!(
        res.status_code(),
        200,
        "counted in characters: {}",
        res.text()
    );
    let res = e
        .put(SETUP, json!({"instructions": "i".repeat(2001)}))
        .await;
    assert_eq!(code_of(&res), (422, json!("invalid_instructions")));
    let many = |n: usize| -> Vec<Value> { (0..n).map(|i| rule(&format!("Rule {i}"))).collect() };
    let res = e.put(SETUP, json!({"rules": many(30)})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let res = e.put(SETUP, json!({"rules": many(31)})).await;
    assert_eq!(code_of(&res), (422, json!("too_many_rules")));
    let res = e
        .put(SETUP, json!({"rules": [rule(&"r".repeat(200))]}))
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let res = e
        .put(SETUP, json!({"rules": [rule(&"r".repeat(201))]}))
        .await;
    assert_eq!(code_of(&res), (422, json!("invalid_rule")));
    let res = e.put(SETUP, json!({"rules": [rule("  ")]})).await;
    assert_eq!(code_of(&res), (422, json!("invalid_rule")));
    let res = e
        .put(
            SETUP,
            json!({"rules": [{"text": "Tight", "check": {"kind": "max_words", "max": 0}}]}),
        )
        .await;
    assert_eq!(code_of(&res), (422, json!("invalid_check")));
    // A set's fields are not the team's.
    let res = e.put(SETUP, json!({"none": true, "mode": "suggest"})).await;
    assert_eq!(code_of(&res), (422, json!("invalid_mode")));
    let res = e
        .put(SETUP, json!({"none": true, "rules_off": [Uuid::now_v7()]}))
        .await;
    assert_eq!(code_of(&res), (422, json!("invalid_rules_off")));
    // A refused save changed nothing.
    assert_eq!(
        e.get(SETUP).await.json::<Value>()["rules"][0]["text"],
        "rrrrrrrrrr".repeat(20)
    );
}

/// A set keeps the team's instructions and rules and adds its own, the prompt names the level
/// of each, a team rule switched off for the set is gone for it only, and the preview is the
/// text the model is sent, made without asking it.
#[tokio::test]
#[serial]
async fn a_set_adds_to_the_team_and_the_preview_is_what_is_sent() {
    let e = team("suggest").await;
    let res = e
        .put(
            SETUP,
            json!({"instructions": "We sell bikes. See https://bikes.example/faq.",
                "rules": [{"text": "No em dashes"}, {"text": "Max 3 sentences"}]}),
        )
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let team_rules = res.json::<Value>()["rules"].clone();
    let set = new_set(&e, "Repairs", e.account.id).await;
    // Nothing saved for the set: it follows the team.
    let shown = e.get(&set_path(set)).await.json::<Value>();
    assert_eq!(
        (&shown["level"], &shown["setup"], &shown["mode"]),
        (&json!("set"), &json!(false), &Value::Null)
    );
    assert_eq!(shown["set_id"], set.to_string());

    let res = e
        .put(
            &set_path(set),
            json!({"instructions": "This is the repair desk.",
                "rules": [{"text": "Max 1 sentences"}, {"text": "no EM dashes"}],
                "rules_off": [team_rules[1]["id"], Uuid::now_v7()]}),
        )
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let saved = res.json::<Value>();
    assert_eq!(saved["setup"], true);
    assert_eq!(
        saved["rules_off"],
        json!([team_rules[1]["id"]]),
        "an id that is no team rule is dropped"
    );
    let listed = e.get(SETUP).await.json::<Value>();
    assert_eq!(
        listed["sets"],
        json!([{"set_id": set, "name": "Repairs", "mode": null, "setup": true}])
    );

    let calls = e.mock.ai_calls.load(Ordering::SeqCst);
    let preview = e
        .get(&format!("/v1/team/ai/reply-setup/preview?set={set}"))
        .await
        .json::<Value>();
    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), calls, "no model");
    assert_eq!(e.count_hits(&format!("ai-own:team:{}", e.team)).await, 0);
    assert_eq!(preview["level"], "set");
    let lines: Vec<(&str, &str, &str)> = preview["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            (
                l["kind"].as_str().unwrap(),
                l["from"].as_str().unwrap(),
                l["text"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        lines,
        vec![
            ("tone", "team", "Playful, short"),
            (
                "instructions",
                "team",
                "We sell bikes. See https://bikes.example/faq."
            ),
            ("instructions", "set", "This is the repair desk."),
            ("rule", "team", "No em dashes"),
            ("rule", "set", "Max 1 sentences"),
        ]
    );
    assert_eq!(
        preview["lines"][4]["check"],
        json!({"kind": "max_sentences", "max": 1})
    );
    assert_eq!(preview["rules_off"][0]["text"], "Max 3 sentences");
    assert_eq!(
        preview["prompt"],
        "<tone>\nPlayful, short\n</tone>\n\n<team_instructions>\n\
         <instructions from=\"team\">\nWe sell bikes. See https://bikes.example/faq.\n\
         </instructions>\n<instructions from=\"set\">\nThis is the repair desk.\n\
         </instructions>\n<rules>\n<rule from=\"team\">No em dashes</rule>\n\
         <rule from=\"set\">Max 1 sentences</rule>\n</rules>\n</team_instructions>\n\n"
    );

    // The real call for a comment of the set's account sends exactly that. An address the
    // team wrote in its instructions may be used; three sentences break the set's rule.
    e.mock.ai_queue.lock().unwrap().push_back(
        json!([
            "It is on bikes.example/faq.",
            "Yes. We do. Come by.",
            "Glad you asked!",
            "See you soon."
        ])
        .to_string(),
    );
    let item = e.store_item(&digits(), "do you fix brakes?").await;
    let res = suggest(&e, item.id).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let got = res.json::<Value>()["suggestions"].clone();
    assert_eq!(got[0], "It is on bikes.example/faq.", "{got}");
    assert!(!got
        .as_array()
        .unwrap()
        .contains(&json!("Yes. We do. Come by.")));
    let first = e.mock.ai_asked.lock().unwrap()[calls].1.clone();
    let first: Value = serde_json::from_str(&first).unwrap();
    let (system, user) = (
        first["system"].as_str().unwrap(),
        first["messages"][0]["content"].as_str().unwrap(),
    );
    assert!(user.contains(preview["prompt"].as_str().unwrap()), "{user}");
    let guidance = preview["guidance"].as_str().unwrap();
    assert!(
        !guidance.is_empty() && system.contains(guidance),
        "{system}"
    );

    // The team alone, and a comment of an account outside the set: the team's part only, with
    // the rule the set switched off.
    let alone = e
        .get("/v1/team/ai/reply-setup/preview")
        .await
        .json::<Value>();
    assert_eq!(alone["level"], "team");
    let alone = alone["prompt"].as_str().unwrap().to_owned();
    assert!(
        alone.contains("<rule from=\"team\">Max 3 sentences</rule>") && !alone.contains("\"set\"")
    );
    let other = new_account(&e.state, &e.db, e.team, "facebook", &digits()).await;
    let elsewhere = e.item_on(&other, &digits(), "nice bike", "102_post").await;
    suggest(&e, elsewhere.id).await.assert_status_ok();
    assert!(asked(&e).1.contains(&alone));

    // A set that is not the team's, or is deleted, is not found.
    let res = e
        .get(&format!(
            "/v1/team/ai/reply-setup/preview?set={}",
            Uuid::now_v7()
        ))
        .await;
    assert_eq!(code_of(&res), (404, json!("not_found")));
    let res = e.get("/v1/team/ai/reply-setup/preview?set=nonsense").await;
    assert_eq!(code_of(&res), (422, json!("invalid_query")));
    let res = e.get(&set_path(Uuid::now_v7())).await;
    assert_eq!(code_of(&res), (404, json!("not_found")));
    let res = e
        .put(&set_path(Uuid::now_v7()), json!({"none": true}))
        .await;
    assert_eq!(code_of(&res), (404, json!("not_found")));
}

/// Which set a comment belongs to when its account is in several: the set its post was
/// published from, then a set of the team's own before the default set, then the oldest. A set
/// without a saved level, or a deleted one, is never it.
#[tokio::test]
#[serial]
async fn a_comments_set_is_found_by_one_rule() {
    let e = team("suggest").await;
    let item = e.store_item(&digits(), "love it").await;
    let from = |user: &str| -> Vec<String> {
        user.lines()
            .filter(|l| l.starts_with("<rule from=\"set\">"))
            .map(str::to_owned)
            .collect()
    };
    let rule_of = |name: &str| json!({"rules": [{"text": format!("Sign as {name}")}]});
    let used = |name: &str| vec![format!("<rule from=\"set\">Sign as {name}</rule>")];
    // The default set holds every account, with or without a link row.
    let default: Uuid = {
        let sets = e.get("/v1/social-sets").await.json::<Value>();
        let set = sets
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["is_default"] == true)
            .unwrap();
        set["id"].as_str().unwrap().parse().unwrap()
    };
    e.put(&set_path(default), rule_of("all"))
        .await
        .assert_status_ok();
    suggest(&e, item.id).await.assert_status_ok();
    assert_eq!(from(&asked(&e).1), used("all"));

    // A set of the team's own comes before the default set; one without a level is skipped.
    let empty = new_set(&e, "Empty", e.account.id).await;
    let older = new_set(&e, "Older", e.account.id).await;
    let newer = new_set(&e, "Newer", e.account.id).await;
    e.sql(&format!(
        "UPDATE social_sets SET created_at = now() - interval '3 days' WHERE id = '{empty}'; \
         UPDATE social_sets SET created_at = now() - interval '2 days' WHERE id = '{older}'; \
         UPDATE social_sets SET created_at = now() - interval '1 day' WHERE id = '{newer}'"
    ))
    .await;
    e.put(&set_path(newer), rule_of("newer"))
        .await
        .assert_status_ok();
    suggest(&e, item.id).await.assert_status_ok();
    assert_eq!(from(&asked(&e).1), used("newer"));
    e.put(&set_path(older), rule_of("older"))
        .await
        .assert_status_ok();
    suggest(&e, item.id).await.assert_status_ok();
    assert_eq!(from(&asked(&e).1), used("older"), "the oldest of two");

    // The set the comment's post was published from comes first.
    e.sql(&format!(
        "INSERT INTO posts (id, team_id, social_set_id, platform, body, status) \
         VALUES (gen_random_uuid(), '{team}', '{newer}', 'facebook', 'Our new bike', \
           'published'); \
         UPDATE inbox_items SET post_id = (SELECT id FROM posts WHERE social_set_id = '{newer}') \
         WHERE id = '{item}'",
        team = e.team,
        item = item.id
    ))
    .await;
    suggest(&e, item.id).await.assert_status_ok();
    assert_eq!(from(&asked(&e).1), used("newer"), "the post's set");

    // A set the account is not in is never it, whatever it saved.
    let foreign = new_set(&e, "Foreign", e.account.id).await;
    e.sql(&format!(
        "DELETE FROM social_account_social_set WHERE social_set_id = '{foreign}'; \
         UPDATE social_sets SET created_at = now() - interval '9 days' WHERE id = '{foreign}'; \
         UPDATE inbox_items SET post_id = NULL WHERE id = '{}'",
        item.id
    ))
    .await;
    e.put(&set_path(foreign), rule_of("foreign"))
        .await
        .assert_status_ok();
    suggest(&e, item.id).await.assert_status_ok();
    assert_eq!(from(&asked(&e).1), used("older"));

    // Removing a set's level, or deleting the set, hands the comment to the next one.
    let res = e.delete(&set_path(older)).await;
    assert_eq!(res.status_code(), StatusCode::NO_CONTENT, "{}", res.text());
    assert_eq!(
        e.get(&set_path(older)).await.json::<Value>()["setup"],
        false
    );
    suggest(&e, item.id).await.assert_status_ok();
    assert_eq!(from(&asked(&e).1), used("newer"));
    e.delete(&format!("/v1/social-sets/{newer}"))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    suggest(&e, item.id).await.assert_status_ok();
    assert_eq!(from(&asked(&e).1), used("all"));
    // A deleted set's level is kept for a restore and goes when the set is purged.
    let kept = format!("SELECT count(*) AS n FROM ai_reply_layers WHERE social_set_id = '{newer}'");
    assert_eq!(e.count(&kept).await, 1);
    e.sql(&format!("DELETE FROM social_sets WHERE id = '{newer}'"))
        .await;
    assert_eq!(e.count(&kept).await, 0);
}

/// A suggestion that breaks a checked rule is not shown: the model is asked once more, told
/// what broke, and what breaks a rule again is dropped. The request is paid once, and one
/// where everything was dropped is given back like any other with nothing usable.
#[tokio::test]
#[serial]
async fn a_reply_that_breaks_a_checked_rule_is_asked_again_once_then_dropped() {
    let e = team("suggest").await;
    e.put(
        SETUP,
        json!({"rules": [{"text": "No em dashes"}, {"text": "Never say sorry"},
            {"text": "Be kind"}]}),
    )
    .await
    .assert_status_ok();
    let bucket = format!("ai-own:team:{}", e.team);
    e.mock.ai_queue.lock().unwrap().extend([
        json!([
            "Thanks \u{2014} glad you like it!",
            "Glad you like it.",
            "See you soon.",
            "Come by any day.",
            "Sorry, not today."
        ])
        .to_string(),
        json!(["Thanks, glad you like it!", "Still \u{2014} broken."]).to_string(),
    ]);
    let item = e.store_item(&digits(), "love it").await;
    let res = suggest(&e, item.id).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(
        res.json::<Value>()["suggestions"],
        json!([
            "Glad you like it.",
            "See you soon.",
            "Come by any day.",
            "Thanks, glad you like it!"
        ]),
        "three were fine, and still the two that broke a rule were asked for again"
    );
    assert_eq!(
        e.mock.ai_calls.load(Ordering::SeqCst),
        2,
        "once more, not twice"
    );
    assert_eq!(e.count_hits(&bucket).await, 1, "paid once");
    let (_, user) = asked(&e);
    assert!(
        user.contains("<reply broke=\"No em dashes\">Thanks \u{2014} glad you like it!</reply>"),
        "{user}"
    );
    assert!(
        user.contains("<reply broke=\"Never say sorry\">Sorry, not today.</reply>"),
        "{user}"
    );
    let first = e.mock.ai_asked.lock().unwrap()[0].1.clone();
    assert!(!first.contains("broke_rules"));

    // Nothing broke a rule and three were usable: one call.
    *e.mock.ai_reply.lock().unwrap() = json!(FINE).to_string();
    suggest(&e, item.id).await.assert_status_ok();
    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), 3);
    assert_eq!(e.count_hits(&bucket).await, 2);

    // Every reply of both answers breaks a rule: nothing usable, and the slot is given back.
    *e.mock.ai_reply.lock().unwrap() =
        json!(["One \u{2014} two.", "So sorry about that."]).to_string();
    let res = suggest(&e, item.id).await;
    assert_eq!(code_of(&res), (502, json!("ai_failed")));
    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), 5);
    assert_eq!(e.count_hits(&bucket).await, 2, "given back");
}

/// A reply in a script none of the picked languages uses breaks a rule like a checked one: it is
/// asked for again once (naming the languages) and what breaks it again is dropped.
#[tokio::test]
#[serial]
async fn a_reply_in_another_script_is_asked_again_and_dropped() {
    let e = team("suggest").await;
    let item = e.store_item(&digits(), "love it").await;
    e.put(SETUP, json!({"none": true})).await.assert_status_ok();
    *e.mock.ai_reply.lock().unwrap() = json!([
        "\u{09A7}\u{09A8}\u{09CD}\u{09AF}\u{09AC}\u{09BE}\u{09A6} \u{09AC}\u{09A8}\u{09CD}\u{09A7}\u{09C1}\u{0964}",
        "Thanks!",
        "Glad you like it.",
        "See you soon.",
        "Come by any day."
    ])
    .to_string();
    let res = suggest(&e, item.id).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let got = res.json::<Value>()["suggestions"].clone();
    assert_eq!(
        got,
        json!([
            "Thanks!",
            "Glad you like it.",
            "See you soon.",
            "Come by any day."
        ]),
        "English only: the Bengali one is gone"
    );
    assert_eq!(
        e.mock.ai_calls.load(Ordering::SeqCst),
        2,
        "asked again once"
    );
    let (_, user) = asked(&e);
    assert!(
        user.contains("broke=\"Write the reply only in English\""),
        "{user}"
    );

    // Bengali picked beside English: the same answer is fine in one call.
    e.put(
        SETUP,
        json!({"none": true, "languages": {"primary": "bn", "extra": ["en"]}}),
    )
    .await
    .assert_status_ok();
    let calls = e.mock.ai_calls.load(Ordering::SeqCst);
    let res = suggest(&e, item.id).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let got = res.json::<Value>()["suggestions"].clone();
    assert_eq!(
        got[0], "\u{09A7}\u{09A8}\u{09CD}\u{09AF}\u{09AC}\u{09BE}\u{09A6} \u{09AC}\u{09A8}\u{09CD}\u{09A7}\u{09C1}\u{0964}",
        "{got}"
    );
    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), calls + 1);
}

/// A set can switch Comment replies on or off for itself. Switched on, it needs its own setup
/// first, and the error names the set.
#[tokio::test]
#[serial]
async fn a_set_switched_on_for_itself_sets_up_first() {
    let e = team("off").await;
    let item = e.store_item(&digits(), "love it").await;
    assert_eq!(
        code_of(&suggest(&e, item.id).await),
        (422, json!("feature_off"))
    );
    let set = new_set(&e, "Shop", e.account.id).await;
    let res = e.put(&set_path(set), json!({"mode": "auto"})).await;
    assert_eq!(code_of(&res), (422, json!("invalid_mode")));
    let res = e.put(&set_path(set), json!({})).await;
    assert_eq!(code_of(&res), (422, json!("confirm_none")));

    // Only the switch: saved, and not a setup.
    let res = e.put(&set_path(set), json!({"mode": "suggest"})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let saved = res.json::<Value>();
    assert_eq!(
        (&saved["mode"], &saved["setup"]),
        (&json!("suggest"), &json!(false))
    );
    let res = suggest(&e, item.id).await;
    assert_eq!(res.status_code(), StatusCode::CONFLICT, "{}", res.text());
    assert_eq!(
        res.json::<Value>(),
        json!({"error": "setup_needed", "level": "set", "set_id": set})
    );
    assert_eq!(e.mock.ai_calls.load(Ordering::SeqCst), 0);

    let res = e
        .put(&set_path(set), json!({"mode": "suggest", "none": true}))
        .await;
    assert_eq!(res.json::<Value>()["setup"], true);
    let res = suggest(&e, item.id).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    // An account outside the set still follows the team, which has replies off.
    let other = new_account(&e.state, &e.db, e.team, "facebook", &digits()).await;
    let elsewhere = e.item_on(&other, &digits(), "nice", "102_post").await;
    assert_eq!(
        code_of(&suggest(&e, elsewhere.id).await),
        (422, json!("feature_off"))
    );

    // The team on and the set off: off for the set's comments only.
    e.put(
        "/v1/team/ai",
        json!({"source": "ours", "features": {"comment_replies": {"mode": "suggest"}}}),
    )
    .await
    .assert_status_ok();
    e.put(&set_path(set), json!({"mode": "off", "none": true}))
        .await
        .assert_status_ok();
    assert_eq!(
        code_of(&suggest(&e, item.id).await),
        (422, json!("feature_off"))
    );
    suggest(&e, elsewhere.id).await.assert_status_ok();
    // With AI off altogether nothing runs, whatever a set says.
    e.put(&set_path(set), json!({"mode": "suggest", "none": true}))
        .await
        .assert_status_ok();
    e.put(
        "/v1/team/ai",
        json!({"source": "off", "features": {"comment_replies": {"mode": "off"}}}),
    )
    .await
    .assert_status_ok();
    assert_eq!(code_of(&suggest(&e, item.id).await), (422, json!("ai_off")));
}

/// Every member reads the setup and the preview; only owners and admins change it, and only
/// from the web app.
#[tokio::test]
#[serial]
async fn members_read_the_setup_and_only_owners_and_admins_change_it() {
    let e = team("suggest").await;
    e.put(SETUP, json!({"rules": [{"text": "No em dashes"}]}))
        .await
        .assert_status_ok();
    let set = new_set(&e, "Shop", e.account.id).await;
    // The owner becomes a plain member.
    let demote = |role: &'static str| {
        format!(
            "UPDATE team_user SET role = '{role}' WHERE team_id = '{}'",
            e.team
        )
    };
    e.sql(&demote("member")).await;
    let preview = "/v1/team/ai/reply-setup/preview";
    for path in [SETUP.to_owned(), set_path(set), preview.to_owned()] {
        let res = e.get(&path).await;
        assert_eq!(res.status_code(), 200, "{path}: {}", res.text());
    }
    assert_eq!(
        e.get(SETUP).await.json::<Value>()["rules"][0]["text"],
        "No em dashes"
    );
    let res = e.put(SETUP, json!({"none": true})).await;
    assert_eq!(code_of(&res), (403, json!("forbidden")));
    let res = e.put(&set_path(set), json!({"none": true})).await;
    assert_eq!(code_of(&res), (403, json!("forbidden")));
    let res = e.delete(&set_path(set)).await;
    assert_eq!(code_of(&res), (403, json!("forbidden")));
    // A member still gets suggestions, with the team's rules.
    let item = e.store_item(&digits(), "love it").await;
    suggest(&e, item.id).await.assert_status_ok();
    assert!(asked(&e)
        .1
        .contains("<rule from=\"team\">No em dashes</rule>"));

    e.sql(&demote("admin")).await;
    e.put(&set_path(set), json!({"none": true}))
        .await
        .assert_status_ok();
    // Another site cannot drive a signed-in browser.
    let res =
        e.s.put(SETUP)
            .add_header("origin", "https://evil.example")
            .add_header("cookie", e.cookie.clone())
            .json(&json!({"none": true}))
            .await;
    assert_eq!(code_of(&res), (403, json!("forbidden_origin")));
    let res = e.s.get(SETUP).await;
    assert_eq!(res.status_code(), StatusCode::UNAUTHORIZED);
}

/// The team's and each set's level are in an owner's export and go with the team.
#[tokio::test]
#[serial]
async fn the_export_has_the_levels_and_they_go_with_the_team() {
    let e = team("suggest").await;
    e.put(
        SETUP,
        json!({"instructions": "We sell bikes.", "rules": [{"text": "No em dashes"}]}),
    )
    .await
    .assert_status_ok();
    let set = new_set(&e, "Shop", e.account.id).await;
    e.put(
        &set_path(set),
        json!({"mode": "suggest", "rules": [{"text": "Max 2 sentences"}]}),
    )
    .await
    .assert_status_ok();
    let res = e.post("/v1/account/export", json!({})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let v = res.json::<Value>();
    let team = v["teams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["team"]["id"] == e.team.to_string())
        .unwrap();
    let levels = team["ai_reply_layers"].as_array().unwrap();
    assert_eq!(levels.len(), 2, "{levels:?}");
    let own = levels
        .iter()
        .find(|l| l["social_set_id"].is_null())
        .unwrap();
    assert_eq!(own["instructions"], "We sell bikes.");
    assert_eq!(own["rules"][0]["text"], "No em dashes");
    assert_eq!(own["rules"][0]["check"]["kind"], "banned_text");
    assert!(own["setup_at"].is_string());
    assert!(own.get("team_id").is_none() && own.get("setup_by").is_none());
    let above = levels
        .iter()
        .find(|l| l["social_set_id"] == set.to_string())
        .unwrap();
    assert_eq!(above["mode"], "suggest");
    assert_eq!(above["rules"][0]["text"], "Max 2 sentences");

    let rows = format!(
        "SELECT count(*) AS n FROM ai_reply_layers WHERE team_id = '{}'",
        e.team
    );
    assert_eq!(e.count(&rows).await, 2);
    e.sql(&format!("DELETE FROM teams WHERE id = '{}'", e.team))
        .await;
    assert_eq!(e.count(&rows).await, 0);
}

/// Replies are in English until the team picks languages (decision 0040): a primary one the
/// reply falls back to and others it may also be in. A set follows the team's languages until
/// it picks a primary one of its own, and the preview and the prompt say which.
#[tokio::test]
#[serial]
async fn replies_are_in_the_languages_the_team_picked() {
    let e = team("suggest").await;
    let item = e.store_item(&digits(), "love it").await;
    let res = e.put(SETUP, json!({"none": true})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let saved = res.json::<Value>();
    assert_eq!(saved["language"], "en", "{saved}");
    assert_eq!(saved["extra_languages"], json!([]));
    let res = suggest(&e, item.id).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let (system, _) = asked(&e);
    assert!(system.contains("Is only ever in English"), "{system}");

    // Bengali first, English beside it; a language that is not listed is refused.
    let res = e
        .put(
            SETUP,
            json!({"none": true, "languages": {"primary": "bn", "extra": ["en", "bn", "en"]}}),
        )
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let saved = res.json::<Value>();
    assert_eq!(saved["language"], "bn", "{saved}");
    assert_eq!(saved["extra_languages"], json!(["en"]));
    let res = e
        .put(SETUP, json!({"none": true, "languages": {"primary": "xx"}}))
        .await;
    assert_eq!(code_of(&res), (422, json!("invalid_language")));
    // A save without languages leaves them as they are.
    let res = e
        .put(SETUP, json!({"instructions": "Be kind."}))
        .await
        .json::<Value>();
    assert_eq!(
        (&res["language"], &res["extra_languages"]),
        (&json!("bn"), &json!(["en"]))
    );
    let res = suggest(&e, item.id).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let (system, _) = asked(&e);
    assert!(system.contains("one of Bengali, English"), "{system}");
    assert!(
        system.contains("and in Bengali when it is any other"),
        "{system}"
    );
    let preview = e
        .get("/v1/team/ai/reply-setup/preview")
        .await
        .json::<Value>();
    assert_eq!(preview["languages"], json!(["bn", "en"]));

    // A set follows the team until it picks a primary language, then it brings its own list.
    let set = new_set(&e, "Hindi desk", e.account.id).await;
    let res = e
        .put(
            &set_path(set),
            json!({"instructions": "Hindi desk.", "languages": {"primary": "hi", "extra": ["en"]}}),
        )
        .await
        .json::<Value>();
    assert_eq!(
        (&res["language"], &res["extra_languages"]),
        (&json!("hi"), &json!(["en"]))
    );
    let preview = e
        .get(&format!("/v1/team/ai/reply-setup/preview?set={set}"))
        .await
        .json::<Value>();
    assert_eq!(preview["languages"], json!(["hi", "en"]));
    let res = e
        .put(
            &set_path(set),
            json!({"instructions": "Hindi desk.", "languages": {"primary": null, "extra": ["en"]}}),
        )
        .await
        .json::<Value>();
    assert_eq!(
        (&res["language"], &res["extra_languages"]),
        (&Value::Null, &json!([]))
    );
    let preview = e
        .get(&format!("/v1/team/ai/reply-setup/preview?set={set}"))
        .await
        .json::<Value>();
    assert_eq!(preview["languages"], json!(["bn", "en"]));
}
