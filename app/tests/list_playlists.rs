//! A list's playlists against a mock YouTube (no real call): one playlist per list and channel
//! holding the published videos in list order, nothing made twice (a second round, a lost
//! answer), a failure kept on the list without touching the post and tried again later, a
//! renamed list, a playlist deleted on YouTube, a network without playlists, and a deleted list.
//! Needs `DATABASE_URL` like the request tests.
#[path = "support/cut.rs"]
mod cut;
#[path = "support/sql.rs"]
mod sql;
use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc, Mutex,
};

use app::{config::Config, connect, state::AppState};

use app::services::connectors::youtube::YouTube;

use app::database::{ConnectionTrait, DatabaseConnection};
use app::services::playlists;
use axum::{
    body::Bytes,
    extract::State,
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use axum_test::TestServer;
use chrono::Utc;
use serde_json::{json, Value};
use serial_test::serial;
use socialreins_core::token;
use uuid::Uuid;

const WEB: &str = "http://localhost:3000";

/// 0 works, 1 quota used up, 2 a create is made but its answer is a server error, 3 the same for
/// adding a video, 4 the playlist is gone, 5 YouTube answers "playlist not found" when asked for
/// the items of a playlist that is there (it never clears), 6 the same for adding a video.
#[derive(Default)]
struct Mock {
    mode: AtomicU8,
    /// (method, path, body)
    calls: Mutex<Vec<(String, String, Value)>>,
    /// (id, title, description, privacy)
    playlists: Mutex<Vec<(String, String, String, String)>>,
    /// Per playlist id, its video ids in order.
    items: Mutex<Vec<(String, Vec<String>)>>,
    /// Reads of this path get half an answer.
    cut: Mutex<Option<&'static str>>,
}

impl Mock {
    fn seen(&self, method: &str, path: &str) -> Vec<Value> {
        let calls = self.calls.lock().unwrap();
        let hit = calls.iter().filter(|c| c.0 == method && c.1 == path);
        hit.map(|c| c.2.clone()).collect()
    }
    fn writes(&self) -> usize {
        let calls = self.calls.lock().unwrap();
        calls.iter().filter(|c| c.0 != "GET").count()
    }
    fn videos(&self, playlist: &str) -> Vec<String> {
        let items = self.items.lock().unwrap();
        let found = items.iter().find(|(p, _)| p == playlist);
        found.map(|(_, v)| v.clone()).unwrap_or_default()
    }
}

fn refused(status: StatusCode, reason: &str) -> Response {
    let b = json!({"error": {"code": status.as_u16(), "message": reason,
        "errors": [{"reason": reason}]}});
    (status, Json(b)).into_response()
}

fn param(query: &str, key: &str) -> String {
    let found = query
        .split('&')
        .find_map(|p| p.strip_prefix(&format!("{key}=")));
    found.unwrap_or_default().to_owned()
}

async fn handler(State(m): State<Arc<Mock>>, method: Method, uri: Uri, body: Bytes) -> Response {
    let (path, query) = (uri.path().to_owned(), uri.query().unwrap_or_default());
    let b: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    m.calls
        .lock()
        .unwrap()
        .push((method.to_string(), path.clone(), b.clone()));
    if method == Method::GET && *m.cut.lock().unwrap() == Some(path.as_str()) {
        return cut::cut();
    }
    let mode = m.mode.load(Ordering::SeqCst);
    if mode == 1 {
        return refused(StatusCode::FORBIDDEN, "quotaExceeded");
    }
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    match (method.as_str(), path.as_str()) {
        ("POST", "/youtube/v3/playlists") => {
            let mut all = m.playlists.lock().unwrap();
            let id = format!("PL{}", all.len() + 1);
            all.push((
                id.clone(),
                text(&b["snippet"]["title"]),
                text(&b["snippet"]["description"]),
                text(&b["status"]["privacyStatus"]),
            ));
            if mode == 2 {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            Json(json!({"id": id})).into_response()
        }
        ("PUT", "/youtube/v3/playlists") => {
            let mut all = m.playlists.lock().unwrap();
            let Some(p) = all
                .iter_mut()
                .find(|p| mode != 4 && b["id"] == p.0.as_str())
            else {
                return refused(StatusCode::NOT_FOUND, "playlistNotFound");
            };
            p.1 = text(&b["snippet"]["title"]);
            p.2 = text(&b["snippet"]["description"]);
            p.3 = text(&b["status"]["privacyStatus"]);
            Json(json!({"id": p.0})).into_response()
        }
        ("GET", "/youtube/v3/playlists") => {
            let all = m.playlists.lock().unwrap();
            let id = param(query, "id");
            let items: Vec<Value> = all
                .iter()
                .filter(|p| id.is_empty() || (p.0 == id && mode != 4))
                .map(|p| {
                    json!({"id": p.0, "snippet": {"title": p.1,
                    "publishedAt": Utc::now().to_rfc3339()}})
                })
                .collect();
            Json(json!({"items": items})).into_response()
        }
        ("GET", "/youtube/v3/playlistItems") => {
            if mode == 4 || mode == 5 {
                return refused(StatusCode::NOT_FOUND, "playlistNotFound");
            }
            let (playlist, video) = (param(query, "playlistId"), param(query, "videoId"));
            let held = m.videos(&playlist).contains(&video);
            let items = if held {
                vec![json!({"id": format!("item-{video}")})]
            } else {
                vec![]
            };
            Json(json!({"items": items})).into_response()
        }
        ("POST", "/youtube/v3/playlistItems") => {
            let (playlist, video) = (
                text(&b["snippet"]["playlistId"]),
                text(&b["snippet"]["resourceId"]["videoId"]),
            );
            if video == "deleted" {
                return refused(StatusCode::NOT_FOUND, "videoNotFound");
            }
            if mode == 4 || mode == 6 {
                return refused(StatusCode::NOT_FOUND, "playlistNotFound");
            }
            let mut items = m.items.lock().unwrap();
            if !items.iter().any(|(p, _)| *p == playlist) {
                items.push((playlist.clone(), vec![]));
            }
            let list = &mut items.iter_mut().find(|(p, _)| *p == playlist).unwrap().1;
            let at = b["snippet"]["position"]
                .as_u64()
                .map_or(list.len(), |p| p as usize);
            list.insert(at.min(list.len()), video.clone());
            if mode == 3 {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            Json(json!({"id": format!("item-{video}")})).into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

struct Env {
    s: TestServer,
    db: DatabaseConnection,
    state: AppState,
    cookie: String,
    mock: Arc<Mock>,
    team: Uuid,
    set: Uuid,
    /// The YouTube channel.
    account: Uuid,
    list: Uuid,
}

async fn env() -> Env {
    let mock = Arc::new(Mock::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(handler).with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.trust_proxy = true;
    let mut y = YouTube::new(Some(("app".into(), "secret".into()))).unwrap();
    y.api_url = base.clone();
    y.token_url = format!("{base}/token");
    config.youtube = y;
    let db = connect(&config).await.expect("database reachable");
    // Lists other runs left would be worked on by this test's rounds, through this test's mock,
    // and their writes count towards the day's budget.
    db.execute_unprepared(
        "UPDATE post_lists SET deleted_at = now() WHERE deleted_at IS NULL; \
         DELETE FROM list_playlist_items; DELETE FROM playlist_writes",
    )
    .await
    .unwrap();
    let state = AppState::new(db.clone(), &config);
    let s = TestServer::new(app::bootstrap::front_blocking(state.clone(), &config));
    let secret = token::new();
    let b = token::new().into_bytes();
    sql::magic_link(
        &db,
        &secret,
        &format!("{}@example.com", Uuid::now_v7()),
        None,
        15 * 60,
    )
    .await;
    let res = s
        .post("/auth/magic")
        .add_header("origin", "http://localhost:8080")
        .add_header("x-forwarded-for", format!("10.{}.{}.{}", b[0], b[1], b[2]))
        .form(&[("token", secret.as_str())])
        .await;
    let cookie = res.header("set-cookie").to_str().unwrap().to_owned();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let get = |path: &'static str| s.get(path).add_header("cookie", cookie.clone());
    let team: Uuid = get("/v1/team").await.json::<Value>()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let (set, account, bluesky) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let sealed = hex(&state.cipher.encrypt(b"ytok"));
    db.execute_unprepared(&format!(
        "INSERT INTO social_sets (id, team_id, name) VALUES ('{set}', '{team}', 'series'); \
         INSERT INTO social_accounts (id, team_id, provider, external_id, handle, access_token, \
           token_expires_at) VALUES \
           ('{account}', '{team}', 'youtube', 'UCus', 'us', '\\x{sealed}', now() + interval '2 hours'), \
           ('{bluesky}', '{team}', 'bluesky', 'did:plc:us', 'us.test', '\\x{sealed}', NULL); \
         INSERT INTO social_account_social_set (social_account_id, social_set_id) VALUES \
           ('{account}', '{set}'), ('{bluesky}', '{set}')"
    ))
    .await
    .unwrap();
    let mut e = Env {
        s,
        db,
        state,
        cookie,
        mock,
        team,
        set,
        account,
        list: Uuid::nil(),
    };
    let made = e
        .send(
            Method::POST,
            "/v1/lists",
            json!({"name": "My series", "social_set_id": set,
            "description": "All parts"}),
        )
        .await;
    assert_eq!(made.status_code(), 201, "{}", made.text());
    e.list = made.json::<Value>()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    e
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Env {
    async fn send(&self, method: Method, path: &str, body: Value) -> axum_test::TestResponse {
        self.s
            .method(method, path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }
    async fn sql(&self, sql: &str) {
        self.db.execute_unprepared(sql).await.unwrap();
    }
    /// A post in the list at the end; `video` publishes it on the channel as that video.
    async fn post(&self, video: Option<&str>) -> Uuid {
        let post = Uuid::now_v7();
        let (team, set, account) = (self.team, self.set, self.account);
        self.sql(&format!(
            "INSERT INTO posts (id, team_id, social_set_id, platform, status) \
             VALUES ('{post}', '{team}', '{set}', 'youtube', 'draft'); \
             INSERT INTO post_targets (id, post_id, social_account_id, status) \
             VALUES (gen_random_uuid(), '{post}', '{account}', 'pending')"
        ))
        .await;
        let path = format!("/v1/lists/{}/posts", self.list);
        let added = self
            .send(Method::POST, &path, json!({"post_id": post}))
            .await;
        assert_eq!(added.status_code(), 200, "{}", added.text());
        if let Some(v) = video {
            self.publish(post, v).await;
        }
        post
    }
    async fn publish(&self, post: Uuid, video: &str) {
        self.sql(&format!(
            "UPDATE posts SET status = 'published' WHERE id = '{post}'; \
             UPDATE post_targets SET status = 'published', remote_id = '{video}', \
             published_at = now() WHERE post_id = '{post}'"
        ))
        .await;
    }
    async fn tick(&self) {
        playlists::tick(&self.state).await.unwrap();
    }
    /// Makes every playlist's last write old enough for the next update to go out.
    async fn settled(&self) {
        self.sql("UPDATE list_playlists SET synced_at = now() - interval '16 minutes'")
            .await;
    }
    /// Ends every back-off, as time passing would.
    async fn later(&self) {
        self.sql("UPDATE list_playlists SET retry_at = now() WHERE retry_at <> 'infinity'")
            .await;
    }
    async fn detail(&self) -> Value {
        let path = format!("/v1/lists/{}", self.list);
        let res = self.s.get(&path).add_header("cookie", self.cookie.clone());
        res.await.json()
    }
    /// The list's playlist on the YouTube channel.
    async fn playlist(&self) -> Value {
        let d = self.detail().await;
        let all = d["playlists"].as_array().unwrap();
        let account = self.account.to_string();
        let found = all
            .iter()
            .find(|p| p["social_account_id"] == account.as_str());
        found.unwrap().clone()
    }
    async fn retry(&self) -> axum_test::TestResponse {
        let path = format!("/v1/lists/{}/playlists/{}/retry", self.list, self.account);
        self.send(Method::POST, &path, json!({})).await
    }
}

#[tokio::test]
#[serial]
async fn a_list_becomes_one_playlist_with_its_videos_in_list_order() {
    let e = env().await;
    let first = e.post(None).await;
    e.post(Some("vidB")).await;
    // Nothing is published on a network with playlists yet.
    assert_eq!(e.playlist().await["status"], "pending");
    let third = e.post(None).await;
    e.tick().await;
    let made = e.mock.seen("POST", "/youtube/v3/playlists");
    assert_eq!(made.len(), 1);
    assert_eq!(
        made[0]["snippet"],
        json!({"title": "My series", "description": "All parts"})
    );
    assert_eq!(made[0]["status"]["privacyStatus"], "public");
    // Part 1 and part 3 publish after part 2, and still land in list order.
    e.publish(third, "vidC").await;
    e.tick().await;
    e.publish(first, "vidA").await;
    e.tick().await;
    assert_eq!(e.mock.videos("PL1"), ["vidA", "vidB", "vidC"]);
    let p = e.playlist().await;
    assert_eq!(
        (&p["status"], &p["videos"], &p["url"], &p["error"]),
        (
            &json!("created"),
            &json!(3),
            &json!("https://www.youtube.com/playlist?list=PL1"),
            &Value::Null
        )
    );
    // The post says where it stands too.
    let d = e.detail().await;
    let on_post = &d["items"][0]["post"]["lists"][0]["playlists"];
    assert_eq!(on_post[0]["status"], "added");
    assert_eq!(
        on_post[0]["url"],
        "https://www.youtube.com/playlist?list=PL1"
    );
    // More rounds make nothing more.
    let writes = e.mock.writes();
    e.tick().await;
    e.tick().await;
    assert_eq!(e.mock.writes(), writes);
    assert_eq!(e.mock.playlists.lock().unwrap().len(), 1);
}

#[tokio::test]
#[serial]
async fn a_scheduled_post_gets_its_list_the_playlist_before_any_video_publishes() {
    let e = env().await;
    let first = e.post(None).await;
    // A draft waits: nothing is made for it.
    e.tick().await;
    assert_eq!(e.mock.writes(), 0);
    assert_eq!(e.playlist().await["status"], "pending");
    // Once it is scheduled the playlist is made, empty, and has its address. Publishing makes the
    // post's targets only when it is queued, so a scheduled post has none yet.
    e.sql(&format!(
        "DELETE FROM post_targets WHERE post_id = '{first}'"
    ))
    .await;
    e.sql(&format!(
        "UPDATE posts SET status = 'scheduled', scheduled_at = now() + interval '3 days' WHERE id = '{first}'"
    ))
    .await;
    e.tick().await;
    assert_eq!(e.mock.seen("POST", "/youtube/v3/playlists").len(), 1);
    let p = e.playlist().await;
    assert_eq!(
        (&p["status"], &p["videos"], &p["url"]),
        (
            &json!("created"),
            &json!(0),
            &json!("https://www.youtube.com/playlist?list=PL1")
        )
    );
    // The video that publishes later goes into the same playlist, and nothing is made twice.
    let account = e.account;
    e.sql(&format!(
        "INSERT INTO post_targets (id, post_id, social_account_id, status) \
         VALUES (gen_random_uuid(), '{first}', '{account}', 'pending')"
    ))
    .await;
    e.publish(first, "vidA").await;
    e.tick().await;
    assert_eq!(e.mock.videos("PL1"), ["vidA"]);
    assert_eq!(e.mock.playlists.lock().unwrap().len(), 1);
}

/// A post an API token or an assistant made, or a member's where the team requires approval, may
/// not write to YouTube before a person approves it: its list's playlist waits too.
#[tokio::test]
#[serial]
async fn a_post_waiting_for_approval_makes_no_playlist() {
    let e = env().await;
    let post = e.post(None).await;
    e.sql(&format!(
        "DELETE FROM post_targets WHERE post_id = '{post}'; \
         UPDATE posts SET status = 'scheduled', scheduled_at = now() + interval '3 days', \
         approval = 'pending' WHERE id = '{post}'"
    ))
    .await;
    e.tick().await;
    assert_eq!(e.mock.writes(), 0);
    // Approved by a person, the playlist is made.
    e.sql(&format!(
        "UPDATE posts SET approval = 'approved' WHERE id = '{post}'"
    ))
    .await;
    e.tick().await;
    assert_eq!(e.mock.seen("POST", "/youtube/v3/playlists").len(), 1);
}

#[tokio::test]
#[serial]
async fn part_counts_a_post_among_those_of_its_own_network() {
    let e = env().await;
    e.post(None).await;
    // A Bluesky post between two YouTube ones: it is the list's second post, and its first Part.
    let (team, set) = (e.team, e.set);
    let other = Uuid::now_v7();
    e.sql(&format!(
        "INSERT INTO posts (id, team_id, social_set_id, platform, status) \
         VALUES ('{other}', '{team}', '{set}', 'bluesky', 'draft')"
    ))
    .await;
    let path = format!("/v1/lists/{}/posts", e.list);
    let added = e.send(Method::POST, &path, json!({"post_id": other})).await;
    assert_eq!(added.status_code(), 200, "{}", added.text());
    e.post(None).await;
    let d = e.detail().await;
    let seen: Vec<(i64, i64, String)> = d["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["position"].as_i64().unwrap(),
                i["part"].as_i64().unwrap(),
                i["post"]["platform"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (1, 1, "youtube".to_owned()),
            (2, 1, "bluesky".to_owned()),
            (3, 2, "youtube".to_owned())
        ]
    );
    // The post says the same.
    let on_post = &d["items"][2]["post"]["lists"][0];
    assert_eq!(
        (&on_post["position"], &on_post["part"]),
        (&json!(3), &json!(2))
    );
}

#[tokio::test]
#[serial]
async fn a_lost_answer_never_makes_a_second_playlist_or_item() {
    let e = env().await;
    e.post(Some("vidA")).await;
    // YouTube made the playlist, but its answer never arrived.
    e.mock.mode.store(2, Ordering::SeqCst);
    e.tick().await;
    assert_eq!(e.playlist().await["status"], "failed");
    // The same for the video.
    e.mock.mode.store(3, Ordering::SeqCst);
    e.later().await;
    e.tick().await;
    assert_eq!(e.playlist().await["status"], "failed");
    e.mock.mode.store(0, Ordering::SeqCst);
    e.later().await;
    e.tick().await;
    assert_eq!(e.mock.seen("POST", "/youtube/v3/playlists").len(), 1);
    assert_eq!(e.mock.seen("POST", "/youtube/v3/playlistItems").len(), 1);
    assert_eq!(e.mock.videos("PL1"), ["vidA"]);
    let p = e.playlist().await;
    assert_eq!((&p["status"], &p["videos"]), (&json!("created"), &json!(1)));
}

#[tokio::test]
#[serial]
async fn a_failure_stays_on_the_list_waits_and_can_be_retried() {
    let e = env().await;
    let post = e.post(Some("vidA")).await;
    e.mock.mode.store(1, Ordering::SeqCst);
    e.tick().await;
    let p = e.playlist().await;
    assert_eq!(p["status"], "failed");
    assert!(p["error"].as_str().unwrap().contains("daily quota"), "{p}");
    // The post itself is untouched, and says its playlist failed.
    let d = e.detail().await;
    let shown = &d["items"][0]["post"];
    assert_eq!(shown["id"], post.to_string().as_str());
    assert_eq!(shown["status"], "published");
    assert_eq!(shown["lists"][0]["playlists"][0]["status"], "failed");
    // It waits out its back-off: the next rounds call nothing.
    let calls = e.mock.calls.lock().unwrap().len();
    e.tick().await;
    assert_eq!(e.mock.calls.lock().unwrap().len(), calls);
    // Retry tries now.
    e.mock.mode.store(0, Ordering::SeqCst);
    let res = e.retry().await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    e.tick().await;
    let p = e.playlist().await;
    assert_eq!(
        (&p["status"], &p["error"]),
        (&json!("created"), &Value::Null)
    );
    assert_eq!(e.mock.videos("PL1"), ["vidA"]);
    // Nothing failed any more, so there is nothing to retry.
    assert_eq!(e.retry().await.status_code(), 404);
}

#[tokio::test]
#[serial]
async fn a_video_gone_from_youtube_is_left_out_and_the_rest_go_on() {
    let e = env().await;
    e.post(Some("deleted")).await;
    e.post(Some("vidB")).await;
    e.tick().await;
    assert_eq!(e.mock.videos("PL1"), ["vidB"]);
    let d = e.detail().await;
    assert_eq!(e.playlist().await["status"], "created");
    let gone = &d["items"][0]["post"]["lists"][0]["playlists"][0];
    assert_eq!(gone["status"], "failed");
    assert_eq!(gone["error"], playlists::VIDEO_GONE);
}

#[tokio::test]
#[serial]
async fn an_edited_list_updates_its_playlist() {
    let e = env().await;
    e.post(Some("vidA")).await;
    e.tick().await;
    let path = format!("/v1/lists/{}", e.list);
    for (body, code) in [
        (json!({"privacy": "secret"}), "invalid_privacy"),
        (json!({"description": "a <b>"}), "invalid_description"),
        (json!({"name": "a > b"}), "invalid_name"),
    ] {
        let res = e.send(Method::PATCH, &path, body).await;
        assert_eq!(res.status_code(), 422);
        assert_eq!(res.json::<Value>()["error"], code);
    }
    let res = e
        .send(Method::PATCH, &path, json!({"name": "Season 1"}))
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    // The description and privacy it had are kept.
    assert_eq!(res.json::<Value>()["description"], "All parts");
    e.settled().await;
    e.tick().await;
    let res = e
        .send(Method::PATCH, &path, json!({"privacy": "unlisted"}))
        .await;
    assert_eq!(res.status_code(), 200);
    e.settled().await;
    e.tick().await;
    e.tick().await;
    assert_eq!(e.mock.seen("PUT", "/youtube/v3/playlists").len(), 2);
    let all = e.mock.playlists.lock().unwrap().clone();
    let want = ["PL1", "Season 1", "All parts", "unlisted"].map(String::from);
    let [id, title, description, privacy] = want;
    assert_eq!(all, [(id, title, description, privacy)]);
}

#[tokio::test]
#[serial]
async fn a_playlist_deleted_on_youtube_waits_for_a_person() {
    let e = env().await;
    e.post(Some("vidA")).await;
    e.tick().await;
    e.post(Some("vidB")).await;
    // A playlist made a while ago: one just made is never taken as deleted.
    e.sql("UPDATE list_playlists SET made_at = now() - interval '1 hour'")
        .await;
    e.mock.mode.store(4, Ordering::SeqCst);
    e.tick().await;
    let p = e.playlist().await;
    assert_eq!(
        (&p["status"], &p["error"]),
        (&json!("failed"), &json!(playlists::GONE))
    );
    // No new playlist by itself, however long it waits.
    e.mock.mode.store(0, Ordering::SeqCst);
    e.later().await;
    e.tick().await;
    assert_eq!(e.mock.playlists.lock().unwrap().len(), 1);
    // Retry makes a new one with every video of the list.
    assert_eq!(e.retry().await.status_code(), 200);
    e.tick().await;
    assert_eq!(e.mock.videos("PL2"), ["vidA", "vidB"]);
    assert_eq!(
        e.playlist().await["url"],
        "https://www.youtube.com/playlist?list=PL2"
    );
}

#[tokio::test]
#[serial]
async fn other_networks_are_unsupported_and_a_deleted_list_leaves_youtube_alone() {
    let e = env().await;
    let d = e.detail().await;
    let all = d["playlists"].as_array().unwrap();
    let by: Vec<(&str, &str)> = all
        .iter()
        .map(|p| {
            (
                p["platform"].as_str().unwrap(),
                p["status"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(by, [("bluesky", "unsupported"), ("youtube", "pending")]);
    e.post(Some("vidA")).await;
    e.tick().await;
    let gone = e
        .send(Method::DELETE, &format!("/v1/lists/{}", e.list), json!({}))
        .await;
    assert_eq!(gone.status_code(), 204);
    // A later video of the deleted list goes nowhere, and nothing is deleted on YouTube.
    let post = Uuid::now_v7();
    e.sql(&format!(
        "INSERT INTO posts (id, team_id, social_set_id, platform, status) \
         VALUES ('{post}', '{}', '{}', 'youtube', 'published'); \
         INSERT INTO post_targets (id, post_id, social_account_id, status, remote_id) \
         VALUES (gen_random_uuid(), '{post}', '{}', 'published', 'vidB'); \
         INSERT INTO post_list_items (list_id, post_id, position) VALUES ('{}', '{post}', 2)",
        e.team, e.set, e.account, e.list
    ))
    .await;
    let calls = e.mock.calls.lock().unwrap().len();
    e.tick().await;
    assert_eq!(e.mock.calls.lock().unwrap().len(), calls);
    assert!(e.mock.calls.lock().unwrap().iter().all(|c| c.0 != "DELETE"));
    assert_eq!(e.mock.videos("PL1"), ["vidA"]);
}

#[tokio::test]
#[serial]
async fn writes_keep_to_the_team_and_project_budgets_and_wait_for_the_reset() {
    let other = env().await;
    let e = env().await;
    for n in 1..=12 {
        e.post(Some(&format!("vid{n:02}"))).await;
    }
    // A team's day: 500 units, so the playlist and nine videos.
    e.tick().await;
    assert_eq!(e.mock.writes(), 10);
    assert_eq!(e.mock.videos("PL1").len(), 9);
    // Waiting is no failure, and a playlist that cannot write is left alone until the reset:
    // no call at all, however many rounds pass.
    assert_eq!(e.playlist().await["status"], "created");
    let waits =
        e.db.query_one_raw(app::database::Statement::from_string(
            app::database::DbBackend::Postgres,
            format!(
                "SELECT retry_at > now() + interval '1 minute' AS w FROM list_playlists \
                 WHERE list_id = '{}'",
                e.list
            ),
        ))
        .await
        .unwrap()
        .unwrap();
    assert!(waits.try_get::<bool>("", "w").unwrap());
    let calls = e.mock.calls.lock().unwrap().len();
    e.tick().await;
    e.tick().await;
    assert_eq!(e.mock.calls.lock().unwrap().len(), calls);
    // The next day the team may write again, but the project's own budget (1,500 units over
    // every team) is used up by another team.
    e.sql(&format!(
        "UPDATE playlist_writes SET created_at = now() - interval '2 days'; \
         INSERT INTO playlist_writes (team_id, units) VALUES ('{}', 1500)",
        other.team
    ))
    .await;
    e.later().await;
    e.tick().await;
    assert_eq!(e.mock.calls.lock().unwrap().len(), calls);
    // Once that is over too, the rest go in, in list order.
    e.sql(&format!(
        "DELETE FROM playlist_writes WHERE team_id = '{}'",
        other.team
    ))
    .await;
    e.later().await;
    e.tick().await;
    let want: Vec<String> = (1..=12).map(|n| format!("vid{n:02}")).collect();
    assert_eq!(e.mock.videos("PL1"), want);
}

#[tokio::test]
#[serial]
async fn quick_renames_send_only_the_latest_name_once() {
    let e = env().await;
    e.post(Some("vidA")).await;
    e.tick().await;
    let path = format!("/v1/lists/{}", e.list);
    for name in ["One", "Two", "Three"] {
        let res = e.send(Method::PATCH, &path, json!({"name": name})).await;
        assert_eq!(res.status_code(), 200);
        e.tick().await;
    }
    // The playlist was written less than 15 minutes ago: nothing is sent yet.
    assert!(e.mock.seen("PUT", "/youtube/v3/playlists").is_empty());
    e.settled().await;
    e.tick().await;
    e.send(Method::PATCH, &path, json!({"name": "Four"})).await;
    e.tick().await;
    let sent = e.mock.seen("PUT", "/youtube/v3/playlists");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["snippet"]["title"], "Three");
}

#[tokio::test]
#[serial]
async fn a_set_token_cannot_retry_the_playlist_of_a_team_wide_list() {
    let e = env().await;
    let made = e
        .send(Method::POST, "/v1/lists", json!({"name": "Whole team"}))
        .await;
    let list = made.json::<Value>()["id"].as_str().unwrap().to_owned();
    e.sql(&format!(
        "INSERT INTO list_playlists (list_id, social_account_id, error, retry_at) \
         VALUES ('{list}', '{}', 'failed', 'infinity')",
        e.account
    ))
    .await;
    let token = e
        .send(
            Method::POST,
            "/v1/api-tokens",
            json!({"name": "t", "social_set_id": e.set}),
        )
        .await;
    assert_eq!(token.status_code(), 201, "{}", token.text());
    let secret = token.json::<Value>()["secret"].as_str().unwrap().to_owned();
    let path = format!("/v1/lists/{list}/playlists/{}/retry", e.account);
    let res =
        e.s.post(&path)
            .add_header("authorization", format!("Bearer {secret}"))
            .json(&json!({}))
            .await;
    assert_eq!(res.status_code(), 403, "{}", res.text());
    // A member may.
    assert_eq!(
        e.send(Method::POST, &path, json!({})).await.status_code(),
        200
    );
}

#[tokio::test]
#[serial]
async fn a_read_that_never_finds_the_playlist_still_adds_the_videos() {
    let e = env().await;
    e.post(Some("vidA")).await;
    e.post(Some("vidB")).await;
    // Seen live: asked for the items of a playlist it had just made, YouTube answered
    // `playlistNotFound`. Here it never stops saying so.
    e.mock.mode.store(5, Ordering::SeqCst);
    e.tick().await;
    assert_eq!(e.mock.playlists.lock().unwrap().len(), 1);
    assert_eq!(e.mock.videos("PL1"), ["vidA", "vidB"]);
    let p = e.playlist().await;
    assert_eq!(
        (&p["status"], &p["error"]),
        (&json!("created"), &Value::Null)
    );
}

#[tokio::test]
#[serial]
async fn an_add_refused_as_not_found_keeps_a_playlist_youtube_still_has() {
    let e = env().await;
    e.post(Some("vidA")).await;
    e.mock.mode.store(6, Ordering::SeqCst);
    e.tick().await;
    let p = e.playlist().await;
    assert_eq!(p["status"], "failed");
    assert_ne!(p["error"], playlists::GONE);
    // A new playlist is never taken as deleted, and YouTube is not even asked.
    assert!(e
        .mock
        .calls
        .lock()
        .unwrap()
        .iter()
        .all(|c| !(c.0 == "GET" && c.1 == "/youtube/v3/playlists")));
    // An older one is asked for by id, and kept while YouTube has it. The time of the first
    // attempt does not count: only when the playlist was made.
    e.sql(
        "UPDATE list_playlists SET made_at = now() - interval '1 hour', \
         started_at = now()",
    )
    .await;
    e.later().await;
    e.tick().await;
    assert_ne!(e.playlist().await["error"], playlists::GONE);
    assert_eq!(e.mock.seen("GET", "/youtube/v3/playlists").len(), 1);
    // The video goes in once YouTube takes it: no second playlist.
    e.mock.mode.store(0, Ordering::SeqCst);
    e.later().await;
    e.tick().await;
    assert_eq!(e.mock.playlists.lock().unwrap().len(), 1);
    assert_eq!(e.mock.videos("PL1"), ["vidA"]);
    assert_eq!(e.playlist().await["status"], "created");
}

/// Half an answer is not "none": it makes no second playlist or item, and closes no playlist.
#[tokio::test]
#[serial]
async fn a_read_that_breaks_off_makes_nothing_twice_and_closes_nothing() {
    let e = env().await;
    let cut = |path| *e.mock.cut.lock().unwrap() = path;
    e.post(Some("vidA")).await;
    // Made, but the answer was lost; the look for it breaks off.
    e.mock.mode.store(2, Ordering::SeqCst);
    e.tick().await;
    e.mock.mode.store(3, Ordering::SeqCst);
    cut(Some("/youtube/v3/playlists"));
    e.later().await;
    e.tick().await;
    assert_eq!(e.mock.playlists.lock().unwrap().len(), 1);
    // The same for the video in it.
    cut(None);
    e.later().await;
    e.tick().await;
    e.mock.mode.store(0, Ordering::SeqCst);
    cut(Some("/youtube/v3/playlistItems"));
    e.later().await;
    e.tick().await;
    assert_eq!(e.mock.videos("PL1"), ["vidA"]);
    cut(None);
    e.later().await;
    e.tick().await;
    assert_eq!(e.playlist().await["status"], "created");
    // "Playlist not found" for a new video, and the check of the playlist breaks off.
    e.post(Some("vidB")).await;
    e.sql("UPDATE list_playlists SET made_at = now() - interval '1 hour'")
        .await;
    e.mock.mode.store(6, Ordering::SeqCst);
    cut(Some("/youtube/v3/playlists"));
    e.tick().await;
    let p = e.playlist().await;
    assert_eq!(p["status"], "failed");
    assert_ne!(p["error"], playlists::GONE);
    e.mock.mode.store(0, Ordering::SeqCst);
    cut(None);
    e.later().await;
    e.tick().await;
    assert_eq!(e.mock.videos("PL1"), ["vidA", "vidB"]);
    assert_eq!(e.mock.playlists.lock().unwrap().len(), 1);
}
