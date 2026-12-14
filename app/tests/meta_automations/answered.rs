//! Every reply SocialReins sends answers the comment it answers: a public reply, a private reply
//! (a comment answered by DM) and an AI-written one of either kind all set `replied_at`, so the
//! comment leaves Unanswered. A held AI draft is not an answer (`draft.rs`).
use app::database::ConnectionTrait;
use serde_json::json;

use serial_test::serial;

use super::support::*;

async fn replied(e: &Env, item: uuid::Uuid) -> bool {
    let stmt = app::database::Statement::from_sql_and_values(
        app::database::DbBackend::Postgres,
        "SELECT replied_at IS NOT NULL AS ok FROM inbox_items WHERE id = $1",
        [item.into()],
    );
    let row = e.db.query_one_raw(stmt).await.unwrap().unwrap();
    row.try_get("", "ok").unwrap()
}

#[tokio::test]
#[serial]
async fn every_reply_an_automation_sends_answers_its_comment() {
    let e = env_with(Opts {
        ai_key: true,
        ..Opts::default()
    })
    .await;
    *e.mock.ai_reply.lock().unwrap() = "Thanks for asking!".into();
    let flows = [
        (
            "Public",
            json!({"type": "reply_publicly", "text": "Thanks {name}!"}),
        ),
        (
            "Private",
            json!({"type": "send_dm", "text": "Sent you the guide"}),
        ),
        (
            "AI public",
            json!({"type": "ai_reply_publicly", "prompt": "Thank them"}),
        ),
        (
            "AI private",
            json!({"type": "ai_send_dm", "prompt": "Send the guide"}),
        ),
    ];
    for (n, (name, step)) in flows.into_iter().enumerate() {
        // A word only this flow matches, so no other flow answers its comment first.
        let word = format!("zq{n}");
        let a = e
            .automation(json!({"name": name, "trigger": "comment_received",
                "conditions": {"keywords": [word]}, "steps": [step]}))
            .await;
        let comment = e.item("comment", &digits(), &word, 0).await;
        let ran = e.run(&a, comment.id).await.unwrap();
        let why = e.results(&a, comment.id).await;
        assert_eq!(ran.0, "sent", "{name}: {ran:?} {why}");
        assert!(replied(&e, comment.id).await, "{name}: still unanswered");
    }
}

#[tokio::test]
#[serial]
async fn a_reply_that_did_not_go_out_leaves_the_comment_unanswered() {
    let e = env().await;
    let a = e.automation(reply_all(json!({}))).await;
    // Two days old: past the window an automation may answer in, so nothing is sent.
    let comment = e.item("comment", &digits(), "nice", 60 * 48).await;
    let _ = e.run(&a, comment.id).await;
    assert_eq!(e.mock.sent(), 0);
    assert!(!replied(&e, comment.id).await);
}
