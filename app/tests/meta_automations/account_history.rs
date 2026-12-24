//! What a disconnect keeps: the account's inbox history for 30
//! days, put back when the same account (provider and the network's own id) is connected to the
//! same team again, and deleted for good after that.
use app::database::TransactionTrait;
use app::services::account_archive;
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
