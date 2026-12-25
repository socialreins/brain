//! What a disconnect keeps: the account's inbox history for 30
//! days, put back when the same account (provider and the network's own id) is connected to the
//! same team again, and deleted for good after that.
use app::database::TransactionTrait;
use app::services::{account_archive, automations};
use serde_json::json;

use serial_test::serial;

use super::support::*;

/// Items on the account, as the team's inbox holds them.
async fn items(e: &Env, account: uuid::Uuid) -> i64 {
    e.count(&format!(
        "SELECT count(*) AS n FROM inbox_items WHERE social_account_id = '{account}'"
    ))
    .await
}

async fn disconnect(e: &Env) {
    let res = e.delete(&format!("/v1/connections/{}", e.account.id)).await;
    assert_eq!(res.status_code(), 204, "{}", res.text());
}

/// Connects the same account again, as `save_account` does, and puts its history back.
async fn reconnect(e: &Env, external: &str) -> app::models::SocialAccount {
    let account = new_account(&e.state, &e.db, e.team, &e.account.provider, external).await;
    let txn = e.db.begin().await.unwrap();
    account_archive::restore(&txn, &account).await;
    txn.commit().await.unwrap();
    account
}

#[tokio::test]
#[serial]
async fn the_same_account_connected_again_gets_its_history_back() {
    let e = env().await;
    let item = e.store_item(&digits(), "Love it").await;
    e.post(
        &format!("/v1/inbox-items/{}/reply", item.id),
        json!({"text": "Thank you!"}),
    )
    .await
    .assert_status(axum::http::StatusCode::CREATED);
    let contact = item.contact_id;
    // Someone reacted to that reply.
    e.sql(&format!(
        "INSERT INTO inbox_reactions (id, team_id, inbox_reply_id, platform, author_id, emoji, \
         reacted_at) SELECT gen_random_uuid(), '{}', id, 'facebook', 'fan', '\u{1f44d}', now() \
         FROM inbox_replies WHERE inbox_item_id = '{}'",
        e.team, item.id
    ))
    .await;
    disconnect(&e).await;
    assert_eq!(items(&e, e.account.id).await, 0);
    assert_eq!(
        e.count(&format!(
            "SELECT count(*) AS n FROM account_archives WHERE team_id = '{}'",
            e.team
        ))
        .await,
        1
    );

    let again = reconnect(&e, &e.account.external_id).await;
    assert_ne!(again.id, e.account.id);
    // The same item, on the new account, with its reply and contact.
    assert_eq!(items(&e, again.id).await, 1);
    let back = e
        .count(&format!(
            "SELECT count(*) AS n FROM inbox_items WHERE id = '{}' AND social_account_id = '{}' \
             AND replied_at IS NOT NULL",
            item.id, again.id
        ))
        .await;
    assert_eq!(back, 1);
    let replies = e
        .count(&format!(
            "SELECT count(*) AS n FROM inbox_replies WHERE inbox_item_id = '{}'",
            item.id
        ))
        .await;
    assert_eq!(replies, 1);
    let reactions = e
        .count(&format!(
            "SELECT count(*) AS n FROM inbox_reactions x JOIN inbox_replies r \
             ON r.id = x.inbox_reply_id WHERE r.inbox_item_id = '{}'",
            item.id
        ))
        .await;
    assert_eq!(reactions, 1);
    if let Some(contact) = contact {
        let n = e
            .count(&format!(
                "SELECT count(*) AS n FROM contacts WHERE id = '{contact}'"
            ))
            .await;
        assert_eq!(n, 1);
    }
    // The snapshot is used up.
    assert_eq!(
        e.count(&format!(
            "SELECT count(*) AS n FROM account_archives WHERE team_id = '{}'",
            e.team
        ))
        .await,
        0
    );
}

#[tokio::test]
#[serial]
async fn another_account_or_an_old_snapshot_gets_nothing() {
    let e = env().await;
    e.store_item(&digits(), "hello").await;
    disconnect(&e).await;

    // Another account of the same team: nothing of this one's.
    let other = reconnect(&e, &digits()).await;
    assert_eq!(items(&e, other.id).await, 0);

    // Past its 30 days the snapshot is not put back, and the sweep deletes it.
    e.sql(&format!(
        "UPDATE account_archives SET expires_at = now() - interval '1 minute' WHERE team_id = '{}'",
        e.team
    ))
    .await;
    let again = reconnect(&e, &e.account.external_id).await;
    assert_eq!(items(&e, again.id).await, 0);
    account_archive::purge(&e.state).await.unwrap();
    assert_eq!(
        e.count(&format!(
            "SELECT count(*) AS n FROM account_archives WHERE team_id = '{}'",
            e.team
        ))
        .await,
        0
    );
}

#[tokio::test]
#[serial]
async fn an_account_with_no_history_keeps_nothing() {
    let e = env().await;
    disconnect(&e).await;
    assert_eq!(
        e.count(&format!(
            "SELECT count(*) AS n FROM account_archives WHERE team_id = '{}'",
            e.team
        ))
        .await,
        0
    );
}

/// With no history at all, the sets and custom inboxes the account was in are its places again,
/// except one deleted while it was away.
#[tokio::test]
#[serial]
async fn the_same_account_goes_back_to_its_sets_and_inboxes() {
    let e = env().await;
    let ids: Vec<uuid::Uuid> = (0..4).map(|_| uuid::Uuid::now_v7()).collect();
    let (set, gone_set, inbox, gone_inbox) = (ids[0], ids[1], ids[2], ids[3]);
    let (team, account) = (e.team, e.account.id);
    e.sql(&format!(
        "INSERT INTO social_sets (id, team_id, name) VALUES \
           ('{set}', '{team}', 'kept'), ('{gone_set}', '{team}', 'gone'); \
         INSERT INTO inboxes (id, team_id, name) VALUES \
           ('{inbox}', '{team}', 'kept'), ('{gone_inbox}', '{team}', 'gone'); \
         INSERT INTO social_account_social_set (social_account_id, social_set_id) VALUES \
           ('{account}', '{set}'), ('{account}', '{gone_set}'); \
         INSERT INTO inbox_accounts (inbox_id, social_account_id) VALUES \
           ('{inbox}', '{account}'), ('{gone_inbox}', '{account}')"
    ))
    .await;
    disconnect(&e).await;
    e.sql(&format!(
        "DELETE FROM social_sets WHERE id = '{gone_set}'; \
         DELETE FROM inboxes WHERE id = '{gone_inbox}'"
    ))
    .await;

    let again = reconnect(&e, &e.account.external_id).await.id;
    for (table, place, id) in [
        ("social_account_social_set", "social_set_id", set),
        ("inbox_accounts", "inbox_id", inbox),
    ] {
        let sql = format!("SELECT count(*) AS n FROM {table} WHERE social_account_id = '{again}'");
        assert_eq!(e.count(&sql).await, 1, "{table}");
        let sql = format!("{sql} AND {place} = '{id}'");
        assert_eq!(e.count(&sql).await, 1, "{table}");
    }
}

/// A flow that was waiting when the account went comes back ended, with the reason the web app
/// already words: its next message is never sent, days late.
#[tokio::test]
#[serial]
async fn a_flow_that_was_waiting_comes_back_ended() {
    let e = env().await;
    let a = e
        .automation(json!({"name": "Guide", "trigger": "comment_received",
            "steps": [{"type": "reply_publicly", "text": "One moment"},
                {"type": "wait", "minutes": 60},
                {"type": "reply_publicly", "text": "Here it is"}]}))
        .await;
    let waiting = e.item("comment", &digits(), "the guide?", 0).await;
    let taken_up = e.item("comment", &digits(), "me too", 0).await;
    for item in [waiting.id, taken_up.id] {
        assert_eq!(e.run(&a, item).await.unwrap().0, "waiting");
    }
    // One a round had taken up and not started when the account went.
    e.sql(&format!(
        "UPDATE automation_runs SET status = 'running' WHERE inbox_item_id = '{}'",
        taken_up.id
    ))
    .await;
    assert_eq!(e.mock.to("/comments").len(), 2);
    disconnect(&e).await;
    reconnect(&e, &e.account.external_id).await;

    for item in [waiting.id, taken_up.id] {
        assert_eq!(
            e.run(&a, item).await.unwrap(),
            ("skipped".to_owned(), Some("automation_changed".to_owned()))
        );
        let parked = e
            .count(&format!(
                "SELECT count(*) AS n FROM automation_runs WHERE inbox_item_id = '{item}' \
                 AND resume_at IS NOT NULL"
            ))
            .await;
        assert_eq!(parked, 0);
    }
    automations::resume_due(&e.state, std::time::Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(e.mock.to("/comments").len(), 2, "nothing more went out");
}

/// Whether the automation is limited to exactly `account`.
async fn limited_to(e: &Env, automation: &str, account: uuid::Uuid) -> bool {
    e.count(&format!(
        "SELECT count(*) AS n FROM automations WHERE id = '{automation}' \
         AND conditions->'account_ids' = '[\"{account}\"]'::jsonb"
    ))
    .await
        == 1
}

fn thanks() -> serde_json::Value {
    json!({"name": "Thanks", "trigger": "comment_received",
        "actions": [{"type": "reply_publicly", "text": "Thank you!"}]})
}

/// What named the account by its id names it again under its new one, even when the account had
/// no history: automations, saved filters and posts still to go out. Only in this team.
#[tokio::test]
#[serial]
async fn what_named_the_account_names_it_again() {
    let e = env().await;
    let old = e.account.id;
    let a = e.automation(thanks()).await;
    let kept = uuid::Uuid::now_v7();
    let res = e
        .post(
            "/v1/views",
            json!({"scope": "comments", "name": "Mine",
                "filters": {"account": format!("{old},{kept}"), "q": "hi"}}),
        )
        .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    for status in ["draft", "scheduled", "published"] {
        e.sql(&format!(
            "INSERT INTO posts (id, team_id, social_set_id, platform, body, status, account_ids, \
             fanned_out, scheduled_at) SELECT gen_random_uuid(), '{team}', \
             (SELECT id FROM social_sets WHERE team_id = '{team}' LIMIT 1), 'facebook', 'Hi', \
             '{status}', '[\"{old}\"]'::jsonb, '{status}' = 'published', \
             now() + interval '1 day'",
            team = e.team
        ))
        .await;
    }
    // Another team's automation that holds the same id stays as it is.
    let other = env().await;
    let theirs = other.automation(thanks()).await;
    other
        .sql(&format!(
            "UPDATE automations SET conditions = jsonb_set(conditions, '{{account_ids}}', \
             '[\"{old}\"]'::jsonb) WHERE id = '{theirs}'"
        ))
        .await;

    disconnect(&e).await;
    // Another account of the team takes nothing over.
    reconnect(&e, &digits()).await;
    assert!(limited_to(&e, &a, old).await);

    let again = reconnect(&e, &e.account.external_id).await;
    assert!(limited_to(&e, &a, again.id).await);
    assert!(limited_to(&other, &theirs, old).await);
    let views = e
        .count(&format!(
            "SELECT count(*) AS n FROM saved_views WHERE team_id = '{}' \
             AND filters = '{{\"account\": \"{},{kept}\", \"q\": \"hi\"}}'::jsonb",
            e.team, again.id
        ))
        .await;
    assert_eq!(views, 1);
    for (status, id) in [
        ("draft", again.id),
        ("scheduled", again.id),
        ("published", old),
    ] {
        let n = e
            .count(&format!(
                "SELECT count(*) AS n FROM posts WHERE team_id = '{}' AND status = '{status}' \
                 AND account_ids = '[\"{id}\"]'::jsonb",
                e.team
            ))
            .await;
        assert_eq!(n, 1, "{status}");
    }
    // It runs for the account again.
    let item = e.item_on(&again, &digits(), "Love it", "101_post").await;
    assert_eq!(e.run(&a, item.id).await.unwrap().0, "sent");
}

/// An archive from before its id was the account's own: its items say which id the account had.
#[tokio::test]
#[serial]
async fn an_older_archive_still_says_which_id_the_account_had() {
    let e = env().await;
    let a = e.automation(thanks()).await;
    e.store_item(&digits(), "hello").await;
    disconnect(&e).await;
    let made = uuid::Uuid::now_v7();
    e.sql(&format!(
        "UPDATE account_archives SET external_id = 'moved' WHERE id = '{old}'; \
         INSERT INTO account_archives (id, team_id, provider, external_id, expires_at) \
         SELECT '{made}', team_id, provider, '{ext}', expires_at FROM account_archives \
         WHERE id = '{old}'; \
         UPDATE account_archive_rows SET archive_id = '{made}' WHERE archive_id = '{old}'; \
         DELETE FROM account_archives WHERE id = '{old}'",
        old = e.account.id,
        ext = e.account.external_id
    ))
    .await;
    let again = reconnect(&e, &e.account.external_id).await;
    assert_eq!(items(&e, again.id).await, 1);
    assert!(limited_to(&e, &a, again.id).await);
}
