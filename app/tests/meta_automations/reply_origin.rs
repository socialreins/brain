//! Where a sent reply came from (decision 0037 in ArchBoss, step 1): every reply that goes out
//! through the inbox is tagged `manual`, `ai`, `ai_edited` or `automation` when it is sent, from
//! the suggestion sets brain kept and never from the client's word alone; every set shown is
//! kept with the Regenerate note that produced it; a team that turned learning off keeps
//! nothing; and the kept rows go with their item and are in the team's export.
use axum::http::StatusCode;
use serde_json::{json, Value};

use serial_test::serial;

use super::support::*;

const SUGGESTED: [&str; 3] = ["Thanks!", "Glad you like it.", "See you soon."];

/// A team with suggestions on, whose model answers `SUGGESTED`.
async fn suggesting() -> Env {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    e.put(
        "/v1/team/ai",
        json!({"source": "ours", "tone": "Playful, short",
            "features": {"comment_replies": {"mode": "suggest"}}}),
    )
    .await
    .assert_status_ok();
    *e.mock.ai_reply.lock().unwrap() = json!(SUGGESTED).to_string();
    e
}

/// Asks for suggestions for `item` and answers the kept set's id.
async fn suggest(e: &Env, item: uuid::Uuid, body: Value) -> Value {
    let res = e
        .post(&format!("/v1/inbox-items/{item}/suggestions"), body)
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let got = res.json::<Value>();
    assert_eq!(got["suggestions"], json!(SUGGESTED), "{got}");
    got["set_id"].clone()
}

/// Sends `body` as the reply to `item` and answers the reply the item now shows last.
async fn send(e: &Env, item: uuid::Uuid, body: Value) -> Value {
    let res = e.post(&format!("/v1/inbox-items/{item}/reply"), body).await;
    assert_eq!(res.status_code(), StatusCode::CREATED, "{}", res.text());
    res.json::<Value>()["replies"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone()
}

/// The origin columns of the item's newest reply, as stored: (origin, set, index, ratio).
async fn stored(e: &Env, item: uuid::Uuid) -> Value {
    use app::database::{ConnectionTrait, DbBackend, Statement};
    let sql = format!(
        "SELECT to_jsonb(r) AS j FROM (SELECT origin, suggestion_set_id, suggestion_index, \
         edit_ratio FROM inbox_replies WHERE inbox_item_id = '{item}' \
         ORDER BY created_at DESC, id DESC LIMIT 1) r"
    );
    e.db.query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
        .await
        .unwrap()
        .map(|r| r.try_get::<Value>("", "j").unwrap())
        .unwrap_or(Value::Null)
}

fn sets_of(item: uuid::Uuid) -> String {
    format!("SELECT count(*) AS n FROM ai_reply_suggestion_sets WHERE inbox_item_id = '{item}'")
}

/// A reply typed by hand to an item nobody asked suggestions for is `manual`, and an old client
/// that sends only the text keeps working.
#[tokio::test]
#[serial]
async fn a_reply_with_no_suggestions_is_manual() {
    let e = suggesting().await;
    let item = e.store_item(&digits(), "nice").await;
    let reply = send(&e, item.id, json!({"text": "Thank you, really."})).await;
    assert_eq!(reply["origin"], "manual", "{reply}");
    assert_eq!(reply["edit_ratio"], Value::Null);
    assert_eq!(
        stored(&e, item.id).await,
        json!({"origin": "manual", "suggestion_set_id": null, "suggestion_index": null,
            "edit_ratio": null})
    );
    assert_eq!(e.count(&sets_of(item.id)).await, 0);
}

/// A suggestion sent as it was is `ai` with the set and position it came from, with the
/// client's hint and without it (the text alone says so).
#[tokio::test]
#[serial]
async fn a_suggestion_sent_unchanged_is_ai() {
    let e = suggesting().await;
    let item = e.store_item(&digits(), "love it").await;
    let set = suggest(&e, item.id, json!({})).await;
    assert!(set.is_string(), "the answer names the kept set");
    let reply = send(
        &e,
        item.id,
        json!({"text": SUGGESTED[1], "suggestion": {"set_id": set, "index": 1}}),
    )
    .await;
    assert_eq!(reply["origin"], "ai", "{reply}");
    assert_eq!(reply["edit_ratio"], 0.0);
    assert_eq!(
        stored(&e, item.id).await,
        json!({"origin": "ai", "suggestion_set_id": set, "suggestion_index": 1,
            "edit_ratio": 0})
    );

    // No hint at all: the sent text is one of the kept suggestions, so it is `ai` all the same.
    let other = e.store_item(&digits(), "love it too").await;
    let set = suggest(&e, other.id, json!({})).await;
    send(&e, other.id, json!({"text": SUGGESTED[2]})).await;
    assert_eq!(
        stored(&e, other.id).await,
        json!({"origin": "ai", "suggestion_set_id": set, "suggestion_index": 2,
            "edit_ratio": 0})
    );
}

/// A suggestion changed before sending is `ai_edited`, with how much of it changed; a hint
/// without a set means the item's newest.
#[tokio::test]
#[serial]
async fn an_edited_suggestion_is_ai_edited_with_its_ratio() {
    let e = suggesting().await;
    let item = e.store_item(&digits(), "love it").await;
    let set = suggest(&e, item.id, json!({})).await;
    // "Glad you like it." with five characters added: 5 edits over the 22 of the longer text.
    let reply = send(
        &e,
        item.id,
        json!({"text": "Glad you like it, Sam.", "suggestion": {"index": 1}}),
    )
    .await;
    assert_eq!(reply["origin"], "ai_edited", "{reply}");
    let kept = stored(&e, item.id).await;
    assert_eq!(kept["origin"], "ai_edited", "{kept}");
    assert_eq!(kept["suggestion_set_id"], set);
    assert_eq!(kept["suggestion_index"], 1);
    let ratio = kept["edit_ratio"].as_f64().unwrap();
    assert!((ratio - 5.0 / 22.0).abs() < 1e-6, "{ratio}");
    assert!((reply["edit_ratio"].as_f64().unwrap() - ratio).abs() < 1e-6);
}

/// The client's word is not taken: a hint that names no kept suggestion of the item (nothing
/// kept, another item's set, a position past the end) leaves the reply `manual`, and the send
/// goes out all the same.
#[tokio::test]
#[serial]
async fn a_false_claim_falls_back_to_manual() {
    let e = suggesting().await;
    let manual = json!({"origin": "manual", "suggestion_set_id": null,
        "suggestion_index": null, "edit_ratio": null});
    // Nothing was ever suggested for this item.
    let bare = e.store_item(&digits(), "nice").await;
    send(
        &e,
        bare.id,
        json!({"text": "Thanks!", "suggestion": {"index": 0}}),
    )
    .await;
    assert_eq!(stored(&e, bare.id).await, manual);

    // Another item's set, and a position the set does not have.
    let asked = e.store_item(&digits(), "love it").await;
    let set = suggest(&e, asked.id, json!({})).await;
    let other = e.store_item(&digits(), "me too").await;
    send(
        &e,
        other.id,
        json!({"text": "My own words.", "suggestion": {"set_id": set, "index": 0}}),
    )
    .await;
    assert_eq!(stored(&e, other.id).await, manual);
    send(
        &e,
        asked.id,
        json!({"text": "My own words.", "suggestion": {"set_id": set, "index": 9}}),
    )
    .await;
    assert_eq!(stored(&e, asked.id).await, manual);

    // A hint that is not the documented shape is refused before anything is sent.
    let third = e.store_item(&digits(), "and me").await;
    let res = e
        .post(
            &format!("/v1/inbox-items/{}/reply", third.id),
            json!({"text": "Hi.", "suggestion": {"index": -1}}),
        )
        .await;
    assert!(res.status_code().is_client_error(), "{}", res.text());
    assert_eq!(stored(&e, third.id).await, Value::Null);
}

/// An automation's reply is `automation`, whatever its text.
#[tokio::test]
#[serial]
async fn an_automations_reply_is_automation() {
    let e = suggesting().await;
    let a = e.automation(reply_all(json!({}))).await;
    let item = e.item("comment", &digits(), "love it", 0).await;
    assert_eq!(e.run(&a, item.id).await.unwrap().0, "sent");
    assert_eq!(
        stored(&e, item.id).await,
        json!({"origin": "automation", "suggestion_set_id": null, "suggestion_index": null,
            "edit_ratio": null})
    );
}

/// Every set shown is kept, with the Regenerate note that produced it, so the picked suggestion
/// and the ones passed over can be told apart later; the kept rows go with their item.
#[tokio::test]
#[serial]
async fn each_set_shown_and_its_note_are_kept_and_go_with_the_item() {
    let e = suggesting().await;
    let item = e.store_item(&digits(), "love it").await;
    let first = suggest(&e, item.id, json!({})).await;
    *e.mock.ai_reply.lock().unwrap() =
        json!(["Cheers!", "Happy to hear it.", "Come by again."]).to_string();
    let res = e
        .post(
            &format!("/v1/inbox-items/{}/suggestions", item.id),
            json!({"previous": SUGGESTED, "feedback": "  Shorter, warmer  "}),
        )
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let second = res.json::<Value>()["set_id"].clone();
    *e.mock.ai_reply.lock().unwrap() = json!(SUGGESTED).to_string();
    assert_ne!(first, second);
    assert_eq!(e.count(&sets_of(item.id)).await, 2);
    let note = |set: &Value, note: &str| {
        format!(
            "SELECT count(*) AS n FROM ai_reply_suggestion_sets WHERE id = '{}' AND team_id = '{}' \
             AND social_account_id = '{}' AND feedback IS NOT DISTINCT FROM {note}",
            set.as_str().unwrap(),
            e.team,
            e.account.id
        )
    };
    assert_eq!(e.count(&note(&first, "NULL")).await, 1);
    assert_eq!(e.count(&note(&second, "'Shorter, warmer'")).await, 1);
    assert_eq!(
        e.count(&format!(
            "SELECT count(*) AS n FROM ai_reply_suggestion_sets WHERE id = '{}' \
             AND suggested = '{}'::jsonb",
            first.as_str().unwrap(),
            json!(SUGGESTED)
        ))
        .await,
        1
    );

    // One of the first set is sent after the regenerate: the reply names that set, so the
    // other two of it and the whole second set are the ones passed over.
    send(
        &e,
        item.id,
        json!({"text": SUGGESTED[0], "suggestion": {"set_id": first, "index": 0}}),
    )
    .await;
    assert_eq!(
        stored(&e, item.id).await,
        json!({"origin": "ai", "suggestion_set_id": first, "suggestion_index": 0,
            "edit_ratio": 0})
    );

    // Unanswered sets go after 7 days on the team's next suggestion call; answered ones stay.
    let idle = e.store_item(&digits(), "hello").await;
    let stale = suggest(&e, idle.id, json!({})).await;
    e.sql(
        "UPDATE ai_reply_suggestion_sets SET created_at = created_at - interval '8 days'; \
         UPDATE inbox_replies SET created_at = created_at - interval '8 days' \
           WHERE origin IS NOT NULL",
    )
    .await;
    // The reply above was sent after its sets were shown: keep that order.
    e.sql(&format!(
        "UPDATE inbox_replies SET created_at = created_at + interval '1 hour' \
         WHERE inbox_item_id = '{}'",
        item.id
    ))
    .await;
    let fresh = e.store_item(&digits(), "hi").await;
    suggest(&e, fresh.id, json!({})).await;
    assert_eq!(e.count(&sets_of(idle.id)).await, 0, "{stale} is pruned");
    assert_eq!(e.count(&sets_of(item.id)).await, 2);

    // Deleting the item takes its sets and its reply along.
    e.sql(&format!("DELETE FROM inbox_items WHERE id = '{}'", item.id))
        .await;
    assert_eq!(e.count(&sets_of(item.id)).await, 0);
    assert_eq!(stored(&e, item.id).await, Value::Null);
    // And an account's go with the account.
    e.sql(&format!(
        "DELETE FROM social_accounts WHERE id = '{}'",
        e.account.id
    ))
    .await;
    assert_eq!(e.count(&sets_of(fresh.id)).await, 0);
}

/// Learning off: no set and no note is kept, the answer names no set, and a person's reply is
/// left untagged rather than guessed (an automation's is still `automation`).
#[tokio::test]
#[serial]
async fn learning_off_keeps_nothing_new() {
    let e = suggesting().await;
    e.put(
        "/v1/team/ai",
        json!({"source": "ours", "tone": "Playful, short", "learn": false,
            "features": {"comment_replies": {"mode": "suggest"}}}),
    )
    .await
    .assert_status_ok();
    let item = e.store_item(&digits(), "love it").await;
    let set = suggest(&e, item.id, json!({"feedback": "Shorter"})).await;
    assert_eq!(set, Value::Null);
    let kept = format!(
        "SELECT (SELECT count(*) FROM ai_reply_suggestion_sets WHERE team_id = '{0}') + \
         (SELECT count(*) FROM ai_reply_examples WHERE team_id = '{0}') AS n",
        e.team
    );
    assert_eq!(e.count(&kept).await, 0);
    let reply = send(
        &e,
        item.id,
        json!({"text": SUGGESTED[0], "suggestion": {"index": 0}}),
    )
    .await;
    assert_eq!(reply["origin"], Value::Null, "{reply}");
    assert_eq!(
        stored(&e, item.id).await,
        json!({"origin": null, "suggestion_set_id": null, "suggestion_index": null,
            "edit_ratio": null})
    );
    assert_eq!(e.count(&kept).await, 0);

    let a = e.automation(reply_all(json!({}))).await;
    let next = e.item("comment", &digits(), "great", 0).await;
    assert_eq!(e.run(&a, next.id).await.unwrap().0, "sent");
    assert_eq!(stored(&e, next.id).await["origin"], "automation");
}

/// The team's export holds the kept sets with their notes and each reply's origin.
#[tokio::test]
#[serial]
async fn the_export_has_the_sets_the_notes_and_the_origins() {
    let e = suggesting().await;
    let item = e.store_item(&digits(), "love it").await;
    let set = suggest(&e, item.id, json!({"feedback": "Warmer"})).await;
    send(
        &e,
        item.id,
        json!({"text": "Glad you like it, Sam.", "suggestion": {"set_id": set, "index": 1}}),
    )
    .await;
    let res = e.post("/v1/account/export", json!({})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let v = res.json::<Value>();
    let team = v["teams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["team"]["id"] == e.team.to_string())
        .unwrap();
    let sets = team["ai_reply_suggestion_sets"].as_array().unwrap();
    assert_eq!(sets.len(), 1, "{sets:?}");
    assert_eq!(sets[0]["id"], set);
    assert_eq!(sets[0]["inbox_item_id"], item.id.to_string());
    assert_eq!(sets[0]["suggested"], json!(SUGGESTED));
    assert_eq!(sets[0]["feedback"], "Warmer");
    assert!(sets[0].get("team_id").is_none());
    let reply = team["inbox_replies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["inbox_item_id"] == item.id.to_string())
        .unwrap();
    assert_eq!(reply["origin"], "ai_edited", "{reply}");
    assert_eq!(reply["suggestion_set_id"], set);
    assert_eq!(reply["suggestion_index"], 1);
    assert!((reply["edit_ratio"].as_f64().unwrap() - 5.0 / 22.0).abs() < 1e-6);
}
