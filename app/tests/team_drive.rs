//! A team's Google Drive for media over HTTP: the server offering it, the team switch, connecting
//! an account through the shared OAuth flow, the Picker token a member gets, checking a picked
//! file, and what a removed or refused connection does to the posts that use its files. Google is
//! a mock on loopback (token endpoint, `about`, files): no real Google. Needs `DATABASE_URL` like
//! the request tests.
#[path = "support/sql.rs"]
mod sql;
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

use app::{
    config::Config,
    connect,
    database::{ConnectionTrait, DatabaseConnection, DbBackend, Statement},
    services::{
        connectors::youtube::YouTube,
        media_source::{
            drive::{Drive, SCOPE},
            Provider, Sources,
        },
        team_drive::DbConnections,
    },
    state::AppState,
};
use axum::{
    extract::{Form, Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use axum_test::TestServer;
use serde_json::{json, Value};
use serial_test::serial;
use socialreins_core::token;
use uuid::Uuid;

const WEB: &str = "http://localhost:3000";
const BRAIN: &str = "http://localhost:8080";
const PICKER_KEY: &str = "AIzaSyFakeFakeFakeFakeFake1234567890";
const APP_ID: &str = "123456789012";

/// A video: an MP4 header and a pattern.
fn video(len: usize) -> Vec<u8> {
    let mut v = vec![
        0, 0, 0, 0x18, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm', 0, 0, 2, 0, b'i', b's',
        b'o', b'm', b'm', b'p', b'4', b'1',
    ];
    v.extend((v.len()..len).map(|i| (i % 251) as u8));
    v
}

/// What the mock Google holds and saw.
struct Mock {
    /// The Google account a new connection is made by: `(permission id, email)`.
    account: (String, String),
    /// Refresh tokens Google no longer accepts.
    revoked: HashSet<String>,
    /// Refresh tokens handed out, so each connect has its own.
    issued: u32,
    renewals: u32,
    /// The refresh tokens it was asked with.
    refreshed_with: Vec<String>,
    file: Vec<u8>,
    mime: &'static str,
}

type Shared = Arc<Mutex<Mock>>;

async fn token_endpoint(
    State(m): State<Shared>,
    Form(form): Form<std::collections::HashMap<String, String>>,
) -> axum::response::Response {
    let mut m = m.lock().unwrap();
    assert_eq!(form["client_id"], "id");
    assert_eq!(form["client_secret"], "secret");
    match form["grant_type"].as_str() {
        "authorization_code" => {
            assert_eq!(
                form["redirect_uri"],
                format!("{BRAIN}/connect/drive/callback")
            );
            m.issued += 1;
            let scope = match form["code"].as_str() {
                "partial" => "openid email",
                _ => SCOPE,
            };
            let mut body = json!({
                "access_token": format!("at-code-{}", m.issued),
                "expires_in": 3599,
                "scope": scope,
            });
            if form["code"] != "no-refresh" {
                body["refresh_token"] = json!(format!("rt-secret-{}", m.issued));
            }
            Json(body).into_response()
        }
        "refresh_token" => {
            let used = form["refresh_token"].clone();
            m.refreshed_with.push(used.clone());
            if m.revoked.contains(&used) {
                let refused = Json(json!({"error": "invalid_grant"}));
                return (StatusCode::BAD_REQUEST, refused).into_response();
            }
            m.renewals += 1;
            let access = format!("at-{}", m.renewals);
            Json(json!({"access_token": access, "expires_in": 3599})).into_response()
        }
        other => panic!("unexpected grant {other}"),
    }
}

async fn about(State(m): State<Shared>, headers: HeaderMap) -> axum::response::Response {
    let m = m.lock().unwrap();
    assert!(headers["authorization"]
        .to_str()
        .unwrap()
        .starts_with("Bearer at-code-"));
    let (id, email) = m.account.clone();
    Json(json!({"user": {"permissionId": id, "emailAddress": email}})).into_response()
}

async fn files(
    State(m): State<Shared>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
) -> axum::response::Response {
    let m = m.lock().unwrap();
    if id == "gone" {
        let body = Json(json!({"error": {"code": 404, "errors": [{"reason": "notFound"}]}}));
        return (StatusCode::NOT_FOUND, body).into_response();
    }
    if q.get("alt").map(String::as_str) != Some("media") {
        return Json(json!({
            "id": id, "mimeType": m.mime, "size": m.file.len().to_string(), "trashed": false,
            "videoMediaMetadata": {"durationMillis": "42000"},
        }))
        .into_response();
    }
    let asked = headers["range"].to_str().unwrap().to_owned();
    let (from, to) = asked.trim_start_matches("bytes=").split_once('-').unwrap();
    let from: usize = from.parse().unwrap();
    let to: usize = to.parse::<usize>().unwrap().min(m.file.len() - 1);
    (
        StatusCode::PARTIAL_CONTENT,
        [(
            "content-range",
            format!("bytes {from}-{to}/{}", m.file.len()),
        )],
        m.file[from..=to].to_vec(),
    )
        .into_response()
}

/// Which parts of Drive the server has set up.
#[derive(Clone, Copy)]
struct Setup {
    google_app: bool,
    picker: bool,
}

const READY: Setup = Setup {
    google_app: true,
    picker: true,
};

struct Env {
    s: TestServer,
    db: DatabaseConnection,
    m: Shared,
    owner: String,
    team: String,
}

/// Signs `email` in, returns the session cookie.
async fn sign_in(s: &TestServer, db: &DatabaseConnection, email: &str) -> String {
    let secret = token::new();
    let b = token::new().into_bytes();
    sql::magic_link(db, &secret, email, None, 15 * 60).await;
    let res = s
        .post("/auth/magic")
        .add_header("origin", BRAIN)
        .add_header("x-forwarded-for", format!("10.{}.{}.{}", b[0], b[1], b[2]))
        .form(&[("token", secret.as_str())])
        .await;
    res.header("set-cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

async fn text(db: &DatabaseConnection, sql: &str) -> String {
    let row = db
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            format!("SELECT ({sql})::text AS v"),
        ))
        .await
        .unwrap()
        .unwrap();
    row.try_get::<String>("", "v").unwrap_or_default()
}

async fn env(setup: Setup) -> Env {
    let m: Shared = Arc::new(Mutex::new(Mock {
        account: ("perm-1".into(), "files@example.org".into()),
        revoked: HashSet::new(),
        issued: 0,
        renewals: 0,
        refreshed_with: Vec::new(),
        file: video(4096),
        mime: "video/mp4",
    }));
    let router = Router::new()
        .route("/token", post(token_endpoint))
        .route("/drive/v3/about", get(about))
        .route("/drive/v3/files/{id}", get(files))
        .with_state(m.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });

    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.trust_proxy = true;
    config.billing_enabled = false;
    let mut y = YouTube::new(setup.google_app.then(|| ("id".into(), "secret".into()))).unwrap();
    y.token_url = format!("{base}/token");
    config.youtube = y;
    if setup.picker {
        config
            .settings_env
            .insert("google_drive.picker_api_key".into(), PICKER_KEY.into());
        config
            .settings_env
            .insert("google_drive.app_id".into(), APP_ID.into());
    }
    let db = connect(&config).await.expect("database reachable");
    let mut state = AppState::new(db.clone(), &config);
    let mut drive = Drive::new(
        state.connectors.youtube.app_cell(),
        Arc::new(DbConnections {
            db: db.clone(),
            cipher: config.cipher.clone(),
        }),
    );
    drive.api_url = base.clone();
    drive.token_url = format!("{base}/token");
    state.media.sources = Sources::default().with(Provider::Drive, Arc::new(drive));
    let s = TestServer::new(app::bootstrap::front_blocking(state, &config));
    let owner = sign_in(&s, &db, &format!("{}@example.com", Uuid::now_v7())).await;
    let team = s
        .get("/v1/team")
        .add_header("cookie", owner.clone())
        .await
        .json::<Value>()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    Env {
        s,
        db,
        m,
        owner,
        team,
    }
}

impl Env {
    /// A new person in the team with `role`: their session cookie.
    async fn person(&self, role: &str) -> String {
        let email = format!("{}@example.com", Uuid::now_v7());
        let cookie = sign_in(&self.s, &self.db, &email).await;
        let user = text(
            &self.db,
            &format!("SELECT id FROM users WHERE email = '{email}'"),
        )
        .await;
        self.db
            .execute_unprepared(&format!(
                "INSERT INTO team_user (team_id, user_id, role) VALUES ('{}', '{user}', '{role}'); \
                 UPDATE users SET current_team_id = '{}' WHERE id = '{user}'",
                self.team, self.team
            ))
            .await
            .unwrap();
        cookie
    }

    async fn get(&self, cookie: &str, path: &str) -> axum_test::TestResponse {
        self.s
            .get(path)
            .add_header("origin", WEB)
            .add_header("cookie", cookie.to_owned())
            .await
    }

    async fn send(
        &self,
        method: &str,
        cookie: &str,
        path: &str,
        body: Value,
    ) -> axum_test::TestResponse {
        let req = match method {
            "PUT" => self.s.put(path),
            "DELETE" => self.s.delete(path),
            _ => self.s.post(path),
        };
        req.add_header("origin", WEB)
            .add_header("cookie", cookie.to_owned())
            .json(&body)
            .await
    }

    async fn status(&self, cookie: &str) -> Value {
        self.get(cookie, "/v1/team/media-drive").await.json()
    }

    /// Runs the whole connect as `cookie` with the Google `code`; where the browser lands.
    async fn connect(&self, cookie: &str, code: &str) -> String {
        let start = self
            .s
            .get("/connections/drive/redirect")
            .add_header("cookie", cookie.to_owned())
            .await;
        let location = start.header("location").to_str().unwrap().to_owned();
        let Some(state) = location
            .split(['?', '&'])
            .find_map(|p| p.strip_prefix("state="))
        else {
            return location;
        };
        let jar = start
            .header("set-cookie")
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let done = self
            .s
            .get(&format!(
                "/connect/drive/callback?code={code}&state={state}"
            ))
            .add_header("cookie", format!("{cookie}; {jar}"))
            .await;
        done.header("location").to_str().unwrap().to_owned()
    }

    async fn turn_on(&self) {
        self.send(
            "PUT",
            &self.owner,
            "/v1/team/media-drive",
            json!({"enabled": true}),
        )
        .await
        .assert_status_ok();
    }

    /// A draft post of the team naming `url` as its media; its id.
    async fn post_with(&self, url: &str) -> String {
        let (set, post) = (Uuid::now_v7(), Uuid::now_v7());
        self.db
            .execute_unprepared(&format!(
                "INSERT INTO social_sets (id, team_id, name) VALUES ('{set}', '{}', '{set}'); \
                 INSERT INTO posts (id, team_id, social_set_id, platform, status, media) \
                 VALUES ('{post}', '{}', '{set}', 'youtube', 'draft', '[\"{url}\"]'::jsonb)",
                self.team, self.team
            ))
            .await
            .unwrap();
        post.to_string()
    }

    async fn warnings(&self, post: &str) -> Value {
        let res = self.get(&self.owner, &format!("/v1/posts/{post}")).await;
        res.assert_status_ok();
        res.json::<Value>()["media_warnings"].clone()
    }

    async fn connection(&self) -> String {
        text(
            &self.db,
            &format!(
                "SELECT connection_id FROM team_media_drive WHERE team_id = '{}'",
                self.team
            ),
        )
        .await
    }
}

fn remote_url(connection: &str, file: &str) -> String {
    format!("{BRAIN}/media/remote/drive/{connection}/{file}")
}

#[tokio::test]
#[serial]
async fn nothing_works_while_the_server_does_not_offer_drive() {
    for setup in [
        Setup {
            google_app: false,
            picker: true,
        },
        Setup {
            google_app: true,
            picker: false,
        },
    ] {
        let e = env(setup).await;
        // The web app learns from the public providers whether to let Google's Picker load.
        assert_eq!(
            e.s.get("/auth/providers").await.json::<Value>()["drive"],
            false
        );
        let st = e.status(&e.owner).await;
        assert_eq!(
            (
                st["offered"].clone(),
                st["enabled"].clone(),
                st["available"].clone()
            ),
            (json!(false), json!(false), json!(false))
        );
        let on = e
            .send(
                "PUT",
                &e.owner,
                "/v1/team/media-drive",
                json!({"enabled": true}),
            )
            .await;
        on.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(on.json::<Value>()["error"], "drive_not_offered");
        e.get(&e.owner, "/v1/team/media-drive/picker")
            .await
            .assert_status_not_found();
        let landed = e.connect(&e.owner, "good").await;
        assert!(landed.contains("connect_error=not_configured"), "{landed}");
    }
}

#[tokio::test]
#[serial]
async fn the_team_switch_gates_connecting_and_only_managers_set_it() {
    let e = env(READY).await;
    assert_eq!(
        e.s.get("/auth/providers").await.json::<Value>()["drive"],
        true
    );
    let st = e.status(&e.owner).await;
    assert_eq!(st["offered"], true);
    assert_eq!(st["enabled"], false, "off by default");
    assert_eq!(st["can_manage"], true);
    // Off: connecting is refused, and so are the picker and a file check.
    let landed = e.connect(&e.owner, "good").await;
    assert!(
        landed.contains("/app/team/drive") && landed.contains("connect_error=drive_off"),
        "{landed}"
    );
    e.get(&e.owner, "/v1/team/media-drive/picker")
        .await
        .assert_status_not_found();
    // A member may read the status but not change it.
    let member = e.person("member").await;
    let st = e.status(&member).await;
    assert_eq!(
        (st["can_manage"].clone(), st["enabled"].clone()),
        (json!(false), json!(false))
    );
    e.send(
        "PUT",
        &member,
        "/v1/team/media-drive",
        json!({"enabled": true}),
    )
    .await
    .assert_status_forbidden();
    // An admin may.
    let admin = e.person("admin").await;
    let on = e
        .send(
            "PUT",
            &admin,
            "/v1/team/media-drive",
            json!({"enabled": true}),
        )
        .await;
    on.assert_status_ok();
    assert_eq!(on.json::<Value>()["enabled"], true);
    // A member cannot start the connect.
    let landed = e.connect(&member, "good").await;
    assert!(landed.contains("connect_error=forbidden"), "{landed}");
    // The switch is a browser call: another site cannot flip it.
    e.s.put("/v1/team/media-drive")
        .add_header("origin", "https://evil.example")
        .add_header("cookie", e.owner.clone())
        .json(&json!({"enabled": false}))
        .await
        .assert_status_forbidden();
}

#[tokio::test]
#[serial]
async fn an_account_connects_and_a_member_picks_with_a_short_token_never_the_refresh_token() {
    let e = env(READY).await;
    e.turn_on().await;
    // The consent screen asks for the file scope only, under Drive's own redirect address.
    let start =
        e.s.get("/connections/drive/redirect")
            .add_header("cookie", e.owner.clone())
            .await;
    let to = start.header("location").to_str().unwrap().to_owned();
    assert!(to.contains("drive.file"), "{to}");
    assert!(!to.contains("youtube"), "{to}");
    assert!(to.contains("connect%2Fdrive%2Fcallback"), "{to}");
    assert!(to.contains("access_type=offline"), "{to}");

    let landed = e.connect(&e.owner, "good").await;
    assert!(
        landed.starts_with(&format!("{WEB}/app/team/drive?")) && landed.contains("connected=drive"),
        "{landed}"
    );
    let st = e.status(&e.owner).await;
    assert_eq!(st["connected"], true);
    assert_eq!(st["available"], true);
    assert_eq!(st["account_email"], "files@example.org");

    // The refresh token is in the table, sealed, and nowhere else.
    let leaks = text(
        &e.db,
        &format!(
            "SELECT position('rt-secret'::bytea in refresh_token) > 0 FROM team_media_drive \
             WHERE team_id = '{}'",
            e.team
        ),
    )
    .await;
    assert_eq!(leaks, "false");

    let member = e.person("member").await;
    let picker = e.get(&member, "/v1/team/media-drive/picker").await;
    picker.assert_status_ok();
    assert_eq!(picker.header("cache-control"), "no-store");
    let body: Value = picker.json();
    assert_eq!(body["api_key"], PICKER_KEY);
    assert_eq!(body["app_id"], APP_ID);
    assert!(body["access_token"].as_str().unwrap().starts_with("at-"));
    assert!(body["expires_in"].as_u64().unwrap() > 3000);
    assert!(!body.to_string().contains("rt-secret"), "{body}");
    // The token came from the stored refresh token.
    assert_eq!(e.m.lock().unwrap().refreshed_with, ["rt-secret-1"]);
}

#[tokio::test]
#[serial]
async fn a_picked_file_is_checked_and_named_by_brains_own_address() {
    let e = env(READY).await;
    e.turn_on().await;
    e.connect(&e.owner, "good").await;
    let member = e.person("member").await;
    let connection = e.connection().await;

    let ok = e
        .send(
            "POST",
            &member,
            "/v1/team/media-drive/files",
            json!({"file_id": "vid-1_A"}),
        )
        .await;
    ok.assert_status_ok();
    let body: Value = ok.json();
    assert_eq!(body["url"], remote_url(&connection, "vid-1_A"));
    assert_eq!(body["size"], 4096);
    assert_eq!(body["content_type"], "video/mp4");
    assert_eq!(body["duration_ms"], 42000);

    let gone = e
        .send(
            "POST",
            &member,
            "/v1/team/media-drive/files",
            json!({"file_id": "gone"}),
        )
        .await;
    gone.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = gone.json();
    assert_eq!(body["error"], "media_source_unreadable");
    assert!(body["detail"].as_str().unwrap().contains("Google Drive"));

    e.m.lock().unwrap().mime = "application/pdf";
    let pdf = e
        .send(
            "POST",
            &member,
            "/v1/team/media-drive/files",
            json!({"file_id": "doc"}),
        )
        .await;
    pdf.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert!(pdf.json::<Value>()["detail"]
        .as_str()
        .unwrap()
        .contains("MP4"));

    for bad in ["a/b", "", "x y", "../etc"] {
        let res = e
            .send(
                "POST",
                &member,
                "/v1/team/media-drive/files",
                json!({"file_id": bad}),
            )
            .await;
        res.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(res.json::<Value>()["error"], "invalid_file", "{bad}");
    }
}

#[tokio::test]
#[serial]
async fn a_consent_without_the_file_scope_or_a_refresh_token_connects_nothing() {
    let e = env(READY).await;
    e.turn_on().await;
    let landed = e.connect(&e.owner, "partial").await;
    assert!(landed.contains("connect_error=missing_scopes"), "{landed}");
    let landed = e.connect(&e.owner, "no-refresh").await;
    assert!(landed.contains("connect_error=drive_failed"), "{landed}");
    let st = e.status(&e.owner).await;
    assert_eq!(
        (st["connected"].clone(), st["available"].clone()),
        (json!(false), json!(false))
    );
    assert_eq!(e.connection().await, "");
}

#[tokio::test]
#[serial]
async fn the_same_account_keeps_its_connection_and_another_account_replaces_it() {
    let e = env(READY).await;
    e.turn_on().await;
    e.connect(&e.owner, "good").await;
    let first = e.connection().await;
    assert!(!first.is_empty());
    let post = e.post_with(&remote_url(&first, "vid1")).await;
    assert_eq!(e.warnings(&post).await, json!([]));

    // The same Google account connecting again: same connection, the post still works.
    e.connect(&e.owner, "good").await;
    assert_eq!(e.connection().await, first);
    assert_eq!(e.warnings(&post).await, json!([]));

    // Another account: a new connection, so the old account's files are no longer the team's.
    e.m.lock().unwrap().account = ("perm-2".into(), "other@example.org".into());
    e.connect(&e.owner, "good").await;
    assert_ne!(e.connection().await, first);
    assert_eq!(
        e.status(&e.owner).await["account_email"],
        "other@example.org"
    );
    let warned = e.warnings(&post).await;
    assert_eq!(warned[0]["code"], "source_disconnected");
    assert_eq!(warned[0]["provider"], "drive");
}

#[tokio::test]
#[serial]
async fn disconnecting_flags_the_posts_and_stops_every_read() {
    let e = env(READY).await;
    e.turn_on().await;
    e.connect(&e.owner, "good").await;
    let connection = e.connection().await;
    let member = e.person("member").await;
    let post = e.post_with(&remote_url(&connection, "vid1")).await;
    let plain = e.post_with("https://example.com/a.png").await;
    // A token is in memory now; removing the connection must still stop its use.
    e.get(&member, "/v1/team/media-drive/picker")
        .await
        .assert_status_ok();

    e.send(
        "DELETE",
        &member,
        "/v1/team/media-drive/connection",
        json!({}),
    )
    .await
    .assert_status_forbidden();
    e.send(
        "DELETE",
        &e.owner,
        "/v1/team/media-drive/connection",
        json!({}),
    )
    .await
    .assert_status(StatusCode::NO_CONTENT);
    e.send(
        "DELETE",
        &e.owner,
        "/v1/team/media-drive/connection",
        json!({}),
    )
    .await
    .assert_status_not_found();

    let st = e.status(&e.owner).await;
    assert_eq!(
        (st["connected"].clone(), st["available"].clone()),
        (json!(false), json!(false))
    );
    assert_eq!(st["account_email"], Value::Null);
    e.get(&member, "/v1/team/media-drive/picker")
        .await
        .assert_status_not_found();
    let warned = e.warnings(&post).await;
    assert_eq!(warned[0]["code"], "source_disconnected");
    assert!(warned[0]["detail"]
        .as_str()
        .unwrap()
        .contains("Google Drive"));
    assert_eq!(e.warnings(&plain).await, json!([]));
    // The token is gone from the table.
    let kept = text(
        &e.db,
        &format!(
            "SELECT refresh_token IS NULL AND google_sub IS NULL FROM team_media_drive \
             WHERE team_id = '{}'",
            e.team
        ),
    )
    .await;
    assert_eq!(kept, "true");
}

#[tokio::test]
#[serial]
async fn a_refresh_token_google_refuses_marks_the_connection_broken_until_it_is_connected_again() {
    let e = env(READY).await;
    e.turn_on().await;
    e.connect(&e.owner, "good").await;
    let connection = e.connection().await;
    let post = e.post_with(&remote_url(&connection, "vid1")).await;
    e.m.lock().unwrap().revoked.insert("rt-secret-1".into());

    let member = e.person("member").await;
    let picker = e.get(&member, "/v1/team/media-drive/picker").await;
    picker.assert_status_not_found();
    let st = e.status(&e.owner).await;
    assert_eq!(st["needs_reconnect"], true);
    assert_eq!(st["connected"], true);
    assert_eq!(st["available"], false);
    assert_eq!(e.warnings(&post).await[0]["code"], "source_broken");

    // Connecting the same account again mends it, with the same connection.
    e.connect(&e.owner, "good").await;
    assert_eq!(e.connection().await, connection);
    assert_eq!(e.status(&e.owner).await["needs_reconnect"], false);
    assert_eq!(e.warnings(&post).await, json!([]));
    e.get(&member, "/v1/team/media-drive/picker")
        .await
        .assert_status_ok();
}

#[tokio::test]
#[serial]
async fn switching_off_hides_drive_but_keeps_the_connection_and_the_posts_working() {
    let e = env(READY).await;
    e.turn_on().await;
    e.connect(&e.owner, "good").await;
    let connection = e.connection().await;
    let post = e.post_with(&remote_url(&connection, "vid1")).await;
    let off = e
        .send(
            "PUT",
            &e.owner,
            "/v1/team/media-drive",
            json!({"enabled": false}),
        )
        .await;
    off.assert_status_ok();
    let st: Value = off.json();
    assert_eq!(
        (
            st["enabled"].clone(),
            st["connected"].clone(),
            st["available"].clone()
        ),
        (json!(false), json!(true), json!(false))
    );
    e.get(&e.owner, "/v1/team/media-drive/picker")
        .await
        .assert_status_not_found();
    // Already-saved posts are not warned about: their files still read.
    assert_eq!(e.warnings(&post).await, json!([]));
}
