//! A comment answered on the network is also done (`inbox::answered_elsewhere`), a comment by
//! another connected account of the team is the team answering (`inbox::store_with`), and the
//! one-off backfill does both for what was stored before. Needs `DATABASE_URL` like the request
//! tests; the backfill test makes a database of its own from it.
#[path = "support/entities.rs"]
mod entities;
use app::database::{ConnectionTrait, DatabaseConnection};
use app::services::connectors::bluesky::Author;
use app::services::inbox::{self, Fresh};
use app::{config::Config, connect};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use migration::{Migrator, MigratorTrait};
use sea_orm::Database;
use serial_test::serial;
use uuid::Uuid;

const NAME: &str = "m20270155_000001_answered_done";

async fn exec(db: &DatabaseConnection, sql: &str) {
    db.execute_unprepared(sql).await.unwrap();
}

/// Six characters of `socialreins_core::team::CODE_ALPHABET`, as `teams.code` requires.
fn code(team: Uuid) -> String {
    const ALPHABET: &[u8] = b"23456789abcdefghjkmnpqrstuvwxyz";
    let mut n = team.as_u128();
    (0..6)
        .map(|_| {
            let c = ALPHABET[(n % ALPHABET.len() as u128) as usize];
            n /= ALPHABET.len() as u128;
            c as char
        })
        .collect()
}

/// A team with two Bluesky accounts, `a` and `b`, and the handle `b.test` for `b`.
async fn team(db: &DatabaseConnection) -> (Uuid, Uuid, Uuid) {
    let (team, a, b) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    exec(
        db,
        &format!(
            "INSERT INTO teams (id, name, code) VALUES ('{team}', 'answered', '{}'); \
             INSERT INTO social_accounts (id, team_id, provider, external_id, handle, access_token) \
               VALUES ('{a}', '{team}', 'bluesky', 'did:plc:{a}', 'a.test', decode('00', 'hex')), \
                      ('{b}', '{team}', 'bluesky', 'did:plc:{b}', 'b.test', decode('00', 'hex'))",
            code(team)
        ),
    )
    .await;
    (team, a, b)
}

/// An item of `account`, `mins` minutes old.
async fn item(
    db: &DatabaseConnection,
    (team, account): (Uuid, Uuid),
    (remote, parent, author): (&str, &str, &str),
    mins: i64,
    state: &str,
) {
    exec(
        db,
        &format!(
            "INSERT INTO inbox_items (id, team_id, social_account_id, platform, kind, remote_id, \
             parent_remote_id, root_remote_id, author_id, text, received_at, state) VALUES \
             ('{}', '{team}', '{account}', 'bluesky', 'comment', '{remote}', '{parent}', 'root', \
             '{author}', 'hi', now() - interval '{mins} minutes', '{state}')",
            Uuid::now_v7()
        ),
    )
    .await;
}

/// State, whether answered, and how many replies written elsewhere, of `account`'s `remote`.
async fn seen(db: &DatabaseConnection, account: Uuid, remote: &str) -> (String, bool, i64) {
    let r = db
        .query_one_raw(app::database::Statement::from_string(
            app::database::DbBackend::Postgres,
            format!(
                "SELECT i.state, i.replied_at IS NOT NULL AS answered, (SELECT count(*) \
                 FROM inbox_replies r WHERE r.inbox_item_id = i.id AND r.elsewhere) AS n \
                 FROM inbox_items i WHERE i.social_account_id = '{account}' \
                 AND i.remote_id = '{remote}'"
            ),
        ))
        .await
        .unwrap()
        .unwrap();
    (
        r.try_get("", "state").unwrap(),
        r.try_get("", "answered").unwrap(),
        r.try_get("", "n").unwrap(),
    )
}

fn reply(remote: &str, parent: &str, by: &str, handle: Option<&str>, at: DateTime<Utc>) -> Fresh {
    Fresh {
        kind: "comment",
        remote_id: remote.into(),
        remote_cid: None,
        parent: Some(parent.into()),
        root: (Some("root".into()), None),
        convo_id: None,
        author: Author {
            did: by.into(),
            handle: handle.map(str::to_owned),
            display_name: None,
            avatar: None,
        },
        text: "thanks!".into(),
        at: DateTime::<FixedOffset>::from(at),
        permalink: None,
        story: None,
        button_payload: None,
        attachments: Vec::new(),
    }
}

/// The account's own reply answers its comment and marks it done, also when someone wrote under it
/// after the reply: that follow-up is its own open, unanswered item.
#[tokio::test]
#[serial]
async fn a_reply_on_the_network_marks_the_comment_done_and_leaves_a_follow_up_open() {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let db = connect(&config).await.expect("database reachable");
    let (team, a, _) = team(&db).await;
    let me = format!("did:plc:{a}");
    item(&db, (team, a), ("c1", "root", "did:plc:fan"), 30, "open").await;
    item(&db, (team, a), ("c2", "root", "did:plc:fan"), 30, "open").await;
    item(&db, (team, a), ("c2f", "c2", "did:plc:fan"), 5, "open").await;
    item(&db, (team, a), ("c3", "root", "did:plc:fan"), 30, "open").await;
    item(&db, (team, a), ("c3f", "c3", "did:plc:fan"), 5, "done").await;
    let at = Utc::now() - Duration::minutes(10);
    for (r, p) in [("r1", "c1"), ("r2", "c2"), ("r3", "c3")] {
        assert!(
            inbox::answered_elsewhere(&db, a, &reply(r, p, &me, None, at))
                .await
                .unwrap()
        );
    }
    assert_eq!(seen(&db, a, "c1").await, ("done".into(), true, 1));
    assert_eq!(seen(&db, a, "c2").await, ("done".into(), true, 1));
    assert_eq!(seen(&db, a, "c2f").await, ("open".into(), false, 0));
    assert_eq!(seen(&db, a, "c3").await, ("done".into(), true, 1));
    // Reopened by a person, then read again: the same reply changes nothing.
    exec(
        &db,
        "UPDATE inbox_items SET state = 'open' WHERE remote_id = 'c1'",
    )
    .await;
    assert!(
        !inbox::answered_elsewhere(&db, a, &reply("r1", "c1", &me, None, at))
            .await
            .unwrap()
    );
    assert_eq!(seen(&db, a, "c1").await.0, "open");
}

/// A comment by another account of the team, by its id or its handle, is stored done and answers
/// the comment it is under; one by a stranger, or by an account of another team, is open work.
#[tokio::test]
#[serial]
async fn a_comment_by_another_account_of_the_team_answers_its_parent() {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let db = connect(&config).await.expect("database reachable");
    let (team, a, b) = team(&db).await;
    let (_, other, _) = self::team(&db).await;
    let account = entities::account(&db, a).await;
    for c in ["c1", "c2", "c3"] {
        item(&db, (team, a), (c, "root", "did:plc:fan"), 30, "open").await;
    }
    let at = Utc::now() - Duration::minutes(10);
    let store = |f: Fresh| inbox::store(&db, &account, f, false);
    let by_id = store(reply("b1", "c1", &format!("did:plc:{b}"), None, at))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_id.state, "done");
    assert!(by_id.automated_at.is_some());
    assert_eq!(seen(&db, a, "c1").await, ("done".into(), true, 1));
    // The handle, in another case, when the id is not the account's.
    store(reply("b2", "c2", "did:plc:renamed", Some("B.Test"), at))
        .await
        .unwrap();
    assert_eq!(seen(&db, a, "c2").await, ("done".into(), true, 1));
    // Another team's account is a stranger here.
    let stranger = store(reply("o1", "c3", &format!("did:plc:{other}"), None, at))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stranger.state, "open");
    assert_eq!(seen(&db, a, "c3").await, ("open".into(), false, 0));
}

/// The backfill: answered comments are done unless an open follow-up came after the reply, the
/// team's own comments are done and answer their parents, and a second run changes nothing.
#[tokio::test]
async fn backfill_marks_answered_comments_done_once() {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let (server, _) = url.rsplit_once('/').unwrap();
    let name = format!("answered_{}", Uuid::now_v7().simple());
    let admin = entities::admin(&url).await;
    exec(&admin, &format!("CREATE DATABASE {name}")).await;
    let mig = Database::connect(format!("{server}/{name}")).await.unwrap();
    let db = entities::admin(format!("{server}/{name}")).await;
    let before = Migrator::migrations()
        .iter()
        .position(|m| m.name() == NAME)
        .unwrap();
    Migrator::up(&mig, Some(before as u32)).await.unwrap();

    let (team, a, b) = team(&db).await;
    let elsewhere = |item: &str, remote: &str, mins: i64| {
        format!(
            "INSERT INTO inbox_replies (id, inbox_item_id, kind, text, remote_id, created_at, \
             elsewhere) SELECT gen_random_uuid(), id, 'public', 'ok', '{remote}', \
             now() - interval '{mins} minutes', true FROM inbox_items WHERE remote_id = '{item}'; \
             UPDATE inbox_items SET replied_at = now() - interval '{mins} minutes' \
             WHERE remote_id = '{item}'"
        )
    };
    // c1 answered; c2 answered, then an open follow-up; c3 answered by b in a's inbox; c4 not.
    for c in ["c1", "c2", "c3", "c4"] {
        item(&db, (team, a), (c, "root", "did:plc:fan"), 30, "open").await;
    }
    item(&db, (team, a), ("c2f", "c2", "did:plc:fan"), 5, "open").await;
    item(
        &db,
        (team, a),
        ("b3", "c3", &format!("did:plc:{b}")),
        10,
        "open",
    )
    .await;
    exec(&db, &elsewhere("c1", "r1", 20)).await;
    exec(&db, &elsewhere("c2", "r2", 20)).await;

    for _ in 0..2 {
        exec(&db, migration::m20270155_000001_answered_done::BACKFILL).await;
        assert_eq!(seen(&db, a, "c1").await, ("done".into(), true, 1));
        assert_eq!(seen(&db, a, "c2").await, ("open".into(), true, 1));
        assert_eq!(seen(&db, a, "c2f").await, ("open".into(), false, 0));
        assert_eq!(seen(&db, a, "b3").await.0, "done");
        assert_eq!(seen(&db, a, "c3").await, ("done".into(), true, 1));
        assert_eq!(seen(&db, a, "c4").await, ("open".into(), false, 0));
    }
    // The migration itself runs the same statement.
    Migrator::up(&mig, None).await.unwrap();
    assert_eq!(seen(&db, a, "c3").await, ("done".into(), true, 1));
    drop(db);
    drop(mig);
    exec(&admin, &format!("DROP DATABASE {name} WITH (FORCE)")).await;
}

/// The second backfill: an open comment or mention with an answer is done, whatever came under it;
/// one with no answer, a DM and a follow-up with none stay open; a second run changes nothing.
#[tokio::test]
async fn backfill_marks_every_answered_comment_done() {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let (server, _) = url.rsplit_once('/').unwrap();
    let name = format!("replied_{}", Uuid::now_v7().simple());
    let admin = entities::admin(&url).await;
    exec(&admin, &format!("CREATE DATABASE {name}")).await;
    let mig = Database::connect(format!("{server}/{name}")).await.unwrap();
    let db = entities::admin(format!("{server}/{name}")).await;
    let before = Migrator::migrations()
        .iter()
        .position(|m| m.name() == "m20270158_000001_replied_is_done")
        .unwrap();
    Migrator::up(&mig, Some(before as u32)).await.unwrap();

    let (team, a, _) = team(&db).await;
    // c1 answered from here; c2 answered, then an open follow-up; c3 not answered.
    for c in ["c1", "c2", "c3"] {
        item(&db, (team, a), (c, "root", "did:plc:fan"), 30, "open").await;
    }
    item(&db, (team, a), ("c2f", "c2", "did:plc:fan"), 5, "open").await;
    exec(
        &db,
        "UPDATE inbox_items SET replied_at = now() - interval '20 minutes' \
         WHERE remote_id IN ('c1', 'c2')",
    )
    .await;
    for _ in 0..2 {
        exec(&db, migration::m20270158_000001_replied_is_done::BACKFILL).await;
        assert_eq!(seen(&db, a, "c1").await.0, "done");
        assert_eq!(seen(&db, a, "c2").await.0, "done");
        assert_eq!(seen(&db, a, "c2f").await.0, "open");
        assert_eq!(seen(&db, a, "c3").await.0, "open");
    }
    Migrator::up(&mig, None).await.unwrap();
    assert_eq!(seen(&db, a, "c3").await.0, "open");
    drop(db);
    drop(mig);
    exec(&admin, &format!("DROP DATABASE {name} WITH (FORCE)")).await;
}

/// A DM the account wrote on the network answers the conversation: kept as a reply written
/// elsewhere under the latest message before it, every earlier open message answered and done,
/// a later one left open, and a message already known (or the echo of one sent from here)
/// changes nothing.
#[tokio::test]
#[serial]
async fn a_dm_written_on_the_network_answers_its_conversation() {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let db = connect(&config).await.expect("database reachable");
    let (team, a, _) = team(&db).await;
    for (remote, mins) in [("d1", 30), ("d2", 20), ("d3", 2)] {
        exec(
            &db,
            &format!(
                "INSERT INTO inbox_items (id, team_id, social_account_id, platform, kind, \
                 remote_id, convo_id, author_id, text, received_at, state) VALUES \
                 ('{}', '{team}', '{a}', 'bluesky', 'dm', '{remote}', 'fan', 'fan', 'hi', \
                 now() - interval '{mins} minutes', 'open')",
                Uuid::now_v7()
            ),
        )
        .await;
    }
    let mut sent = reply("e1", "", "me", None, Utc::now() - Duration::minutes(10));
    sent.kind = "dm";
    sent.parent = None;
    sent.convo_id = Some("fan".into());
    assert!(inbox::sent_elsewhere(&db, a, &sent).await.unwrap());
    assert_eq!(seen(&db, a, "d1").await, ("done".into(), true, 0));
    assert_eq!(seen(&db, a, "d2").await, ("done".into(), true, 1));
    assert_eq!(seen(&db, a, "d3").await, ("open".into(), false, 0));
    assert!(!inbox::sent_elsewhere(&db, a, &sent).await.unwrap());
    let mut nobody = sent.clone();
    nobody.remote_id = "e2".into();
    nobody.convo_id = Some("stranger".into());
    assert!(!inbox::sent_elsewhere(&db, a, &nobody).await.unwrap());
}
