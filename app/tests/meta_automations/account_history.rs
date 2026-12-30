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
    a_waiting_flow_ends(false).await;
    a_waiting_flow_ends(true).await;
}

/// `before`: from an archive in the form of `as_before`.
async fn a_waiting_flow_ends(before: bool) {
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
    if before {
        as_before(&e).await;
    }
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

/// Turns the team's archives into the form from before each row was kept on its own: one JSON
/// of all rows per table, under the table's bare name.
async fn as_before(e: &Env) {
    e.sql(&format!(
        "WITH gone AS (DELETE FROM account_archive_rows r USING account_archives a \
           WHERE a.id = r.archive_id AND a.team_id = '{}' RETURNING r.*) \
         INSERT INTO account_archive_rows (archive_id, tbl, rows) \
         SELECT archive_id, split_part(tbl, '/', 1), jsonb_agg(x) \
         FROM gone, jsonb_array_elements(rows) x GROUP BY 1, 2",
        e.team
    ))
    .await;
}

/// The team's history as one hash, without the account it is on.
async fn history(e: &Env) -> i64 {
    let team = e.team;
    let parts: Vec<String> = [
        "contacts",
        "inbox_items",
        "inbox_replies",
        "inbox_notices",
        "inbox_reactions",
        "ai_reply_examples",
        "ai_reply_suggestion_sets",
        "automation_runs",
    ]
    .iter()
    .map(|t| {
        let rule = if *t == "inbox_replies" {
            format!("inbox_item_id IN (SELECT id FROM inbox_items WHERE team_id = '{team}')")
        } else {
            format!("team_id = '{team}'")
        };
        format!("SELECT '{t}' || (to_jsonb(x) - 'social_account_id')::text AS r FROM {t} x WHERE {rule}")
    })
    .collect();
    e.count(&format!(
        "SELECT hashtextextended(string_agg(r, ',' ORDER BY r), 0) AS n FROM ({}) h",
        parts.join(" UNION ALL ")
    ))
    .await
}

/// 250 items with replies and reactions come back exactly as they were, from an archive in
/// today's form and from one in the form before it.
#[tokio::test]
#[serial]
async fn every_row_comes_back_as_it_was_from_either_form() {
    for before in [false, true] {
        let e = env().await;
        let a = e.automation(thanks()).await;
        let one = e.store_item(&digits(), "Love \u{1f44d} \"it\"").await;
        assert_eq!(e.run(&a, one.id).await, None);
        e.sql(&format!(
            "INSERT INTO inbox_items SELECT r.* FROM inbox_items i, generate_series(1, 249) g, \
               jsonb_populate_record(i, jsonb_build_object('id', gen_random_uuid(), \
                 'number', (random() * 9e15)::bigint, 'remote_id', i.remote_id || '_' || g, \
                 'text', repeat('long ', g))) r WHERE i.id = '{id}'; \
             INSERT INTO inbox_replies (id, inbox_item_id, kind, text) \
               SELECT gen_random_uuid(), id, 'public', 'Thanks' FROM inbox_items WHERE team_id = '{team}'; \
             INSERT INTO inbox_reactions (id, team_id, inbox_reply_id, platform, author_id, emoji, \
               reacted_at) SELECT gen_random_uuid(), '{team}', r.id, 'facebook', 'fan', 'x', now() \
               FROM inbox_replies r JOIN inbox_items i ON i.id = r.inbox_item_id \
               WHERE i.team_id = '{team}'; \
             INSERT INTO automation_runs (id, automation_id, team_id, inbox_item_id, status) \
               SELECT gen_random_uuid(), '{a}', '{team}', id, 'sent' FROM inbox_items \
               WHERE team_id = '{team}'",
            id = one.id,
            team = e.team
        ))
        .await;
        let was = history(&e).await;
        disconnect(&e).await;
        if before {
            as_before(&e).await;
        }
        let again = reconnect(&e, &e.account.external_id).await;
        assert_eq!(items(&e, again.id).await, 250);
        assert_eq!(history(&e).await, was, "the form before: {before}");
        assert!(limited_to(&e, &a, again.id).await);
    }
}

/// No JSON value grows with the account: one of a whole table took Postgres's memory with it.
#[tokio::test]
#[serial]
async fn each_kept_row_is_on_its_own() {
    let e = env().await;
    for _ in 0..3 {
        e.store_item(&digits(), "hello").await;
    }
    disconnect(&e).await;
    let rows = "FROM account_archive_rows r JOIN account_archives a ON a.id = r.archive_id";
    let team = e.team;
    let most = format!(
        "SELECT max(jsonb_array_length(rows))::bigint AS n {rows} WHERE a.team_id = '{team}'"
    );
    assert_eq!(e.count(&most).await, 1);
    let kept = format!(
        "SELECT count(*) AS n {rows} WHERE a.team_id = '{team}' AND r.tbl LIKE 'inbox_items%'"
    );
    assert_eq!(e.count(&kept).await, 3);
}

/// A disconnect that fails after the history was kept leaves the account, its items and no
/// archive; one that only cannot keep the history goes through, with no half of it kept.
#[tokio::test]
#[serial]
async fn a_failure_half_way_leaves_no_half() {
    let e = env().await;
    e.store_item(&digits(), "hello").await;
    let id = e.account.id;
    let archives = format!(
        "SELECT count(*) AS n FROM account_archives WHERE team_id = '{}'",
        e.team
    );
    e.sql(
        "CREATE FUNCTION test_refuses() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$",
    )
    .await;
    e.sql(&format!(
        "CREATE TRIGGER test_refuses BEFORE DELETE ON social_accounts FOR EACH ROW \
         WHEN (OLD.id = '{id}') EXECUTE FUNCTION test_refuses()"
    ))
    .await;
    let res = e.delete(&format!("/v1/connections/{id}")).await;
    let left = (items(&e, id).await, e.count(&archives).await);
    e.sql(&format!(
        "DROP TRIGGER test_refuses ON social_accounts; \
         CREATE TRIGGER test_refuses BEFORE INSERT ON account_archive_rows FOR EACH ROW \
         WHEN (NEW.archive_id = '{id}' AND NEW.tbl LIKE 'inbox_items%') \
         EXECUTE FUNCTION test_refuses()"
    ))
    .await;
    let second = e.delete(&format!("/v1/connections/{id}")).await;
    e.sql("DROP FUNCTION test_refuses CASCADE").await;
    assert_eq!(res.status_code(), 500);
    assert_eq!(left, (1, 0));
    assert_eq!(second.status_code(), 204);
    assert_eq!(items(&e, id).await, 0);
    assert_eq!(e.count(&archives).await, 0);
}
