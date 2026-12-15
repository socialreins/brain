//! Files that stay at their source (decision 0047): Google Drive read with `Range` at publish time
//! through `Blob::Remote`, facts read when a post is saved, and the short-lived address for the
//! networks that fetch media themselves. Everything talks to a mock Drive and a mock token
//! endpoint on loopback: no real Google. The ingest and address tests need `DATABASE_URL` like
//! the request tests; the client tests do not touch it.
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use app::{
    config::Config,
    connect,
    database::ConnectionTrait,
    services::{
        media::{Blob, Fail},
        media_source::{
            drive::{Connections, Drive},
            Facts, Provider, Ref, Source, SourceError, Sources,
        },
        provider_apps::Live,
    },
    state::AppState,
};
use async_trait::async_trait;
use axum::{
    body::Bytes,
    extract::{Form, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde_json::json;
use serial_test::serial;
use uuid::Uuid;

/// A video of `len` bytes: an MP4 header, then a pattern that shows where every byte came from.
fn video(len: usize) -> Vec<u8> {
    let mut v = vec![
        0, 0, 0, 0x18, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm', 0, 0, 2, 0, b'i', b's',
        b'o', b'm', b'm', b'p', b'4', b'1',
    ];
    v.extend((v.len()..len).map(|i| (i % 251) as u8));
    v
}

/// What the mock Drive and token endpoint hold and saw.
struct Mock {
    file: Vec<u8>,
    mime: &'static str,
    /// The `size` Drive reports; `None` leaves it out, as it does for a Google Docs file.
    size: Option<String>,
    trashed: bool,
    /// Every call answers `404`, as for a file the app was not given.
    missing: bool,
    /// A `Range` header is ignored: the whole file comes with `200`.
    ignore_range: bool,
    /// The media answers `403 downloadQuotaExceeded`.
    quota: bool,
    /// The bearer token Drive accepts is `t<valid>`; a lower one gets `401`.
    valid: u32,
    /// Tokens the token endpoint handed out.
    renewals: u32,
    /// The token endpoint refuses the refresh token.
    revoked: bool,
    /// The refresh tokens it was asked with.
    refreshed_with: Vec<String>,
    /// The `Range` header of every media call, in order.
    ranges: Vec<String>,
    metadata_calls: u32,
    /// What a `PUT /sink` received, to prove a streamed body arrived whole.
    sunk: Vec<Vec<u8>>,
}

type Shared = Arc<Mutex<Mock>>;

async fn token(
    State(m): State<Shared>,
    Form(form): Form<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let mut m = m.lock().unwrap();
    assert_eq!(form["grant_type"], "refresh_token");
    assert_eq!(form["client_id"], "id");
    assert_eq!(form["client_secret"], "secret");
    m.refreshed_with.push(form["refresh_token"].clone());
    if m.revoked {
        let refused = Json(json!({"error": "invalid_grant", "error_description": "Revoked."}));
        return (StatusCode::BAD_REQUEST, refused).into_response();
    }
    m.renewals += 1;
    let access = format!("t{}", m.renewals);
    Json(json!({"access_token": access, "expires_in": 3599})).into_response()
}

async fn files(
    State(m): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
) -> axum::response::Response {
    let mut m = m.lock().unwrap();
    let bearer = headers["authorization"].to_str().unwrap().to_owned();
    let number: u32 = bearer.trim_start_matches("Bearer t").parse().unwrap_or(0);
    if number < m.valid {
        let body = Json(json!({"error": {"code": 401, "message": "Invalid Credentials"}}));
        return (StatusCode::UNAUTHORIZED, body).into_response();
    }
    if m.missing {
        let body = Json(json!({"error": {"code": 404, "errors": [{"reason": "notFound"}]}}));
        return (StatusCode::NOT_FOUND, body).into_response();
    }
    assert_eq!(id, "1AbC-d_9");
    if q.get("alt").map(String::as_str) != Some("media") {
        m.metadata_calls += 1;
        let mut meta = json!({
            "id": id,
            "mimeType": m.mime,
            "trashed": m.trashed,
            "videoMediaMetadata": {"durationMillis": "61000"},
        });
        if let Some(size) = &m.size {
            meta["size"] = json!(size);
        }
        return Json(meta).into_response();
    }
    if m.quota {
        let body =
            Json(json!({"error": {"code": 403, "errors": [{"reason": "downloadQuotaExceeded"}]}}));
        return (StatusCode::FORBIDDEN, body).into_response();
    }
    let asked = headers
        .get("range")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    m.ranges.push(asked.clone());
    let total = m.file.len();
    if m.ignore_range || asked.is_empty() {
        return (StatusCode::OK, m.file.clone()).into_response();
    }
    let (from, to) = asked.trim_start_matches("bytes=").split_once('-').unwrap();
    let from: usize = from.parse().unwrap();
    let to: usize = to.parse::<usize>().unwrap().min(total - 1);
    let slice = m.file[from..=to].to_vec();
    (
        StatusCode::PARTIAL_CONTENT,
        [("content-range", format!("bytes {from}-{to}/{total}"))],
        slice,
    )
        .into_response()
}

async fn sink(State(m): State<Shared>, body: Bytes) -> StatusCode {
    m.lock().unwrap().sunk.push(body.to_vec());
    StatusCode::OK
}

/// A mock Drive and token endpoint holding `file`; its address.
async fn mock(file: Vec<u8>) -> (String, Shared) {
    let m = Arc::new(Mutex::new(Mock {
        size: Some(file.len().to_string()),
        file,
        mime: "video/mp4",
        trashed: false,
        missing: false,
        ignore_range: false,
        quota: false,
        valid: 1,
        renewals: 0,
        revoked: false,
        refreshed_with: Vec::new(),
        ranges: Vec::new(),
        metadata_calls: 0,
        sunk: Vec::new(),
    }));
    let router = Router::new()
        .route("/token", post(token))
        .route("/drive/v3/files/{id}", get(files))
        .route("/sink", post(sink))
        .with_state(m.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    (base, m)
}

/// The team's one connection, its refresh token, and the calls to `broken`.
struct Connection {
    team: Uuid,
    connection: Uuid,
    refresh: String,
    broken: Mutex<Vec<(Uuid, Uuid)>>,
}

#[async_trait]
impl Connections for Connection {
    async fn refresh_token(&self, team: Uuid, connection: Uuid) -> Option<String> {
        (team == self.team && connection == self.connection).then(|| self.refresh.clone())
    }

    async fn broken(&self, team: Uuid, connection: Uuid) {
        self.broken.lock().unwrap().push((team, connection));
    }
}

struct Env {
    drive: Arc<Drive>,
    conn: Arc<Connection>,
    file: Ref,
    base: String,
    m: Shared,
}

async fn env(len: usize) -> Env {
    let (base, m) = mock(video(len)).await;
    let conn = Arc::new(Connection {
        team: Uuid::now_v7(),
        connection: Uuid::now_v7(),
        refresh: "refresh-secret".into(),
        broken: Mutex::default(),
    });
    let mut drive = Drive::new(
        Live::new(Some(("id".into(), "secret".into()))),
        conn.clone(),
    );
    drive.api_url = base.clone();
    drive.token_url = format!("{base}/token");
    let file = Ref {
        provider: Provider::Drive,
        connection: conn.connection,
        file_id: "1AbC-d_9".into(),
    };
    Env {
        drive: Arc::new(drive),
        conn,
        file,
        base,
        m,
    }
}

fn facts(len: u64) -> Facts {
    Facts {
        size: len,
        content_type: "video/mp4",
        duration_ms: Some(61_000),
    }
}

#[tokio::test]
async fn the_facts_come_from_drive_with_a_range_check_and_a_renewed_token() {
    let e = env(5000).await;
    let got = e.drive.describe(e.conn.team, &e.file).await.unwrap();
    assert_eq!(got, facts(5000));
    let m = e.m.lock().unwrap();
    assert_eq!(m.metadata_calls, 1);
    // One token, asked for with the team's refresh token; one tiny ranged read proved the parts.
    assert_eq!(m.renewals, 1);
    assert_eq!(m.refreshed_with, ["refresh-secret"]);
    assert_eq!(m.ranges, ["bytes=0-511"]);
}

#[tokio::test]
async fn bytes_are_read_by_range_and_a_token_is_kept_until_it_ends() {
    let e = env(5000).await;
    let whole = video(5000);
    let a = e.drive.range(e.conn.team, &e.file, 100..300).await.unwrap();
    assert_eq!(&a[..], &whole[100..300]);
    let b = e.drive.range(e.conn.team, &e.file, 4990..6000).await;
    // Past the end: Drive cuts the answer, which is not the length asked, so it is refused rather
    // than sent short.
    assert_eq!(b, Err(SourceError::Failed));
    let empty = e.drive.range(e.conn.team, &e.file, 7..7).await.unwrap();
    assert!(empty.is_empty());
    let m = e.m.lock().unwrap();
    assert_eq!(m.ranges, ["bytes=100-299", "bytes=4990-5999"]);
    assert_eq!(m.renewals, 1, "one token served every call");
}

#[tokio::test]
async fn a_token_drive_stops_taking_is_renewed_once_and_the_call_goes_on() {
    let e = env(5000).await;
    e.drive.range(e.conn.team, &e.file, 0..10).await.unwrap();
    // The first token ends: Drive answers 401 to it.
    e.m.lock().unwrap().valid = 2;
    let got = e.drive.range(e.conn.team, &e.file, 10..20).await.unwrap();
    assert_eq!(&got[..], &video(5000)[10..20]);
    let m = e.m.lock().unwrap();
    assert_eq!(m.renewals, 2);
    assert_eq!(m.refreshed_with.len(), 2);
    assert!(e.conn.broken.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_token_drive_keeps_refusing_is_gone_after_one_renewal_not_a_loop() {
    let e = env(5000).await;
    // Every token is too old for Drive: one renewal, then the answer stands.
    e.m.lock().unwrap().valid = 99;
    let got = e.drive.range(e.conn.team, &e.file, 0..10).await;
    assert_eq!(got, Err(SourceError::Gone));
    assert_eq!(e.m.lock().unwrap().renewals, 2);
}

#[tokio::test]
async fn a_revoked_connection_is_gone_and_marked_broken() {
    let e = env(5000).await;
    e.m.lock().unwrap().revoked = true;
    let got = e.drive.describe(e.conn.team, &e.file).await;
    assert_eq!(got, Err(SourceError::Gone));
    assert_eq!(
        *e.conn.broken.lock().unwrap(),
        [(e.conn.team, e.conn.connection)]
    );
    assert_eq!(
        e.m.lock().unwrap().metadata_calls,
        0,
        "Drive was never asked"
    );
}

#[tokio::test]
async fn another_teams_connection_or_none_at_all_reads_as_gone_without_a_call() {
    let e = env(5000).await;
    let other = Uuid::now_v7();
    assert_eq!(
        e.drive.describe(other, &e.file).await,
        Err(SourceError::Gone)
    );
    let unknown = Ref {
        connection: Uuid::now_v7(),
        ..e.file.clone()
    };
    assert_eq!(
        e.drive.describe(e.conn.team, &unknown).await,
        Err(SourceError::Gone)
    );
    let m = e.m.lock().unwrap();
    assert_eq!((m.renewals, m.metadata_calls), (0, 0));
    assert!(e.conn.broken.lock().unwrap().is_empty());
}

/// What is wrong with the file, how the mock shows it, and what Drive's client says.
type Case = (&'static str, Box<dyn Fn(&mut Mock)>, SourceError);

#[tokio::test]
async fn a_source_that_cannot_be_read_in_parts_is_refused_with_its_reason() {
    let cases: Vec<Case> = vec![
        (
            "a Google Docs file has no size",
            Box::new(|m| m.size = None),
            SourceError::NoSize,
        ),
        (
            "a size of nothing",
            Box::new(|m| m.size = Some("0".into())),
            SourceError::NoSize,
        ),
        (
            "Range ignored",
            Box::new(|m| m.ignore_range = true),
            SourceError::NoRange,
        ),
        (
            "a size that is not the file's",
            Box::new(|m| m.size = Some("9999".into())),
            SourceError::NoRange,
        ),
        (
            "not a video",
            Box::new(|m| m.mime = "application/pdf"),
            SourceError::NotVideo,
        ),
        (
            "says mp4, is not",
            Box::new(|m| m.file[4] = b'x'),
            SourceError::NotVideo,
        ),
        (
            "in the trash",
            Box::new(|m| m.trashed = true),
            SourceError::NoFile,
        ),
        (
            "not given to the app",
            Box::new(|m| m.missing = true),
            SourceError::NoFile,
        ),
        (
            "downloaded too often",
            Box::new(|m| m.quota = true),
            SourceError::Quota,
        ),
    ];
    for (why, change, want) in cases {
        let e = env(5000).await;
        change(&mut e.m.lock().unwrap());
        let got = e.drive.describe(e.conn.team, &e.file).await;
        assert_eq!(got, Err(want), "{why}");
    }
    // A server that is not there is down, which is not the file's fault.
    let mut e = env(5000).await;
    let down = Drive::new(
        Live::new(Some(("id".into(), "secret".into()))),
        e.conn.clone(),
    );
    let mut down = down;
    down.api_url = "http://127.0.0.1:1".into();
    down.token_url = format!("{}/token", e.base);
    e.drive = Arc::new(down);
    let got = e.drive.describe(e.conn.team, &e.file).await;
    assert_eq!(got, Err(SourceError::Down));
}

#[tokio::test]
async fn a_streamed_body_is_the_whole_file_and_every_try_opens_it_again() {
    let e = env(70_000).await;
    let blob = Blob::Remote(Arc::new(app::services::media_source::RemoteFile {
        source: e.drive.clone(),
        team: e.conn.team,
        post: Uuid::now_v7(),
        file: e.file.clone(),
        size: 70_000,
        content_type: "video/mp4".into(),
    }));
    assert_eq!(blob.len(), 70_000);
    assert!(blob.held().is_err(), "never read whole into memory");
    let client = reqwest::Client::new();
    // A retry: the same blob streamed twice, each a new GET of the file.
    for _ in 0..2 {
        let body = blob.body().await.unwrap();
        let sent = client
            .post(format!("{}/sink", e.base))
            .body(body)
            .send()
            .await
            .unwrap();
        assert!(sent.status().is_success());
    }
    {
        let m = e.m.lock().unwrap();
        assert_eq!(m.ranges, ["bytes=0-69999", "bytes=0-69999"]);
        assert_eq!(m.sunk.len(), 2);
        assert!(m.sunk.iter().all(|s| s == &video(70_000)));
    }
    // A chunk by range, the way YouTube's upload asks.
    let chunk = blob.range(8192..16384).await.unwrap();
    assert_eq!(&chunk[..], &video(70_000)[8192..16384]);
    // Asked past the end: cut off at the file's end, as a stored file is.
    let tail = blob.range(69_990..80_000).await.unwrap();
    assert_eq!(&tail[..], &video(70_000)[69_990..]);
    assert!(blob.range(80_000..90_000).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_file_that_is_shorter_than_the_post_recorded_is_never_sent_short() {
    let e = env(5000).await;
    // The post recorded 6000 bytes; Drive now has 5000.
    let blob = Blob::Remote(Arc::new(app::services::media_source::RemoteFile {
        source: e.drive.clone(),
        team: e.conn.team,
        post: Uuid::now_v7(),
        file: e.file.clone(),
        size: 6000,
        content_type: "video/mp4".into(),
    }));
    assert!(
        blob.range(0..6000).await.is_err(),
        "a short answer is no chunk"
    );
    assert!(
        blob.body().await.is_err(),
        "nor a body that is not the size"
    );
}

#[tokio::test]
async fn a_failure_of_the_source_is_a_post_error_that_marks_only_what_may_pass_as_unsent() {
    let e = env(5000).await;
    let blob = Blob::Remote(Arc::new(app::services::media_source::RemoteFile {
        source: e.drive.clone(),
        team: Uuid::now_v7(),
        post: Uuid::now_v7(),
        file: e.file.clone(),
        size: 5000,
        content_type: "video/mp4".into(),
    }));
    // Another team's file: gone, and not worth retrying.
    let gone = blob.range(0..10).await.unwrap_err();
    match gone {
        app::services::connectors::bluesky::PostError::Failed(m) => {
            assert!(m.contains("Google Drive connection"), "{m}");
            assert!(!m.contains("Nothing was posted"), "{m}");
        }
        other => panic!("{other:?}"),
    }
    let e2 = env(5000).await;
    e2.m.lock().unwrap().quota = true;
    let blob = Blob::Remote(Arc::new(app::services::media_source::RemoteFile {
        source: e2.drive.clone(),
        team: e2.conn.team,
        post: Uuid::now_v7(),
        file: e2.file.clone(),
        size: 5000,
        content_type: "video/mp4".into(),
    }));
    match blob.range(0..10).await.unwrap_err() {
        app::services::connectors::bluesky::PostError::Failed(m) => {
            assert!(m.ends_with("Nothing was posted."), "{m}");
        }
        other => panic!("{other:?}"),
    }
}

/// An app state over the test database whose Drive is the mock, with a team, a set and a queued
/// YouTube post; and the mock.
struct Posted {
    state: AppState,
    env: Env,
    post: Uuid,
}

async fn posted(len: usize, status: &str) -> Posted {
    let env = env(len).await;
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.git_commit = "dev".into();
    let db = connect(&config).await.expect("database reachable");
    let (set, post) = (Uuid::now_v7(), Uuid::now_v7());
    let team = env.conn.team;
    let code: String = team
        .as_u128()
        .to_string()
        .bytes()
        .rev()
        .take(6)
        .map(|d| (b'p' + d % 10) as char)
        .collect();
    db.execute_unprepared(&format!(
        "INSERT INTO teams (id, name, code) VALUES ('{team}', 't', '{code}'); \
         INSERT INTO social_sets (id, team_id, name) VALUES ('{set}', '{team}', 's'); \
         INSERT INTO posts (id, team_id, social_set_id, platform, status, scheduled_at) \
         VALUES ('{post}', '{team}', '{set}', 'youtube', '{status}', now())"
    ))
    .await
    .unwrap();
    let mut state = AppState::new(db, &config);
    state.media.sources = Sources::default().with(Provider::Drive, env.drive.clone());
    Posted { state, env, post }
}

fn soon() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(30)
}

#[tokio::test]
#[serial]
async fn a_post_names_a_remote_file_by_brains_own_url_and_nothing_is_stored() {
    let p = posted(5000, "queued").await;
    let media = &p.state.media;
    let url = media.remote_url(&p.env.file).unwrap();
    assert!(url.contains("/media/remote/drive/"), "{url}");
    // The same reference whatever its host, and nothing else is one.
    assert_eq!(media.remote_ref(&url), Some(p.env.file.clone()));
    assert_eq!(media.remote_ref("https://a.example/video.mp4"), None);
    assert_eq!(media.remote_ref(&format!("{url}/more")), None);
    assert_eq!(media.remote_ref(&url.replace("/drive/", "/dropbox/")), None);
    // Ingest reads the facts and keeps no copy: no key, no row, nothing in the store.
    let stored = media
        .ingest(&p.state.db, (p.post, None), &url, 1 << 30, soon())
        .await
        .unwrap();
    assert!(stored.key.is_empty());
    assert_eq!(
        (stored.content_type.as_str(), stored.size),
        ("video/mp4", 5000)
    );
    let rows = p
        .state
        .db
        .query_one_raw(app::database::Statement::from_sql_and_values(
            app::database::DbBackend::Postgres,
            "SELECT count(*) AS n FROM post_media WHERE post_id = $1",
            [p.post.into()],
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rows.try_get::<i64>("", "n").unwrap(), 0);
    // The publisher gets a blob that reads from Drive, with the same range as a stored file.
    let blob = media.blob(&stored);
    assert!(matches!(blob, Blob::Remote(_)));
    assert_eq!(&blob.range(10..20).await.unwrap()[..], &video(5000)[10..20]);
}

#[tokio::test]
#[serial]
async fn a_remote_file_that_cannot_be_read_fails_with_its_reason_and_over_the_cap_is_too_large() {
    let mut p = posted(5000, "queued").await;
    let url = p.state.media.remote_url(&p.env.file).unwrap();
    let ingest = |media: app::services::media::Media, db, post| {
        let url = url.clone();
        async move { media.ingest(&db, (post, None), &url, 1 << 30, soon()).await }
    };
    // The cap a stored video has holds for a linked one.
    p.state.media.max_bytes = 4000;
    let got = ingest(p.state.media.clone(), p.state.db.clone(), p.post).await;
    assert_eq!(got.unwrap_err(), Fail::TooLarge);
    p.state.media.max_bytes = 1 << 30;
    // A revoked connection: Drive stops taking the token it had, the renewal is refused.
    {
        let mut m = p.env.m.lock().unwrap();
        m.revoked = true;
        m.valid = 99;
    }
    let got = ingest(p.state.media.clone(), p.state.db.clone(), p.post).await;
    assert_eq!(
        got.unwrap_err(),
        Fail::Source(Provider::Drive, SourceError::Gone)
    );
    assert_eq!(p.env.conn.broken.lock().unwrap().len(), 1);
    // No source for the provider at all (Google not set up): gone, never a download of the URL.
    p.state.media.sources = Sources::default();
    let got = ingest(p.state.media.clone(), p.state.db.clone(), p.post).await;
    assert_eq!(
        got.unwrap_err(),
        Fail::Source(Provider::Drive, SourceError::Gone)
    );
}

#[tokio::test]
#[serial]
async fn the_post_save_check_learns_the_facts_and_refuses_what_cannot_be_read() {
    let p = posted(5000, "draft").await;
    let media = &p.state.media;
    let url = media.remote_url(&p.env.file).unwrap();
    let other = "https://a.example/video.mp4".to_owned();
    let seen = media
        .probe_remote(p.env.conn.team, &[url.clone(), other, url.clone()])
        .await;
    assert_eq!(seen.found.len(), 1, "one file, once");
    let fact = &seen.found[&url];
    assert_eq!(
        (fact.content_type, fact.size, fact.animated),
        ("video/mp4", Some(5000), false)
    );
    assert!(seen.refused.is_empty());
    assert_eq!(p.env.m.lock().unwrap().metadata_calls, 1);
    // A file Drive cannot give in parts is refused with a sentence.
    p.env.m.lock().unwrap().ignore_range = true;
    let seen = media
        .probe_remote(p.env.conn.team, std::slice::from_ref(&url))
        .await;
    assert!(seen.found.is_empty());
    assert!(
        seen.refused[&url].contains("in parts"),
        "{:?}",
        seen.refused
    );
    // Another team's reference reads as a lost connection.
    let seen = media
        .probe_remote(Uuid::now_v7(), std::slice::from_ref(&url))
        .await;
    assert!(
        seen.refused[&url].contains("connection"),
        "{:?}",
        seen.refused
    );
    // Drive being down or over quota is not a refusal: publishing asks again.
    {
        let mut m = p.env.m.lock().unwrap();
        m.ignore_range = false;
        m.quota = true;
    }
    let seen = media
        .probe_remote(p.env.conn.team, std::slice::from_ref(&url))
        .await;
    assert!(seen.found.is_empty() && seen.refused.is_empty());
}

#[tokio::test]
#[serial]
async fn the_address_for_networks_that_fetch_media_streams_from_drive_while_the_post_publishes() {
    use axum_test::TestServer;
    let p = posted(5000, "queued").await;
    let url = p.state.media.remote_url(&p.env.file).unwrap();
    let stored = p
        .state
        .media
        .ingest(&p.state.db, (p.post, None), &url, 1 << 30, soon())
        .await
        .unwrap();
    let link = app::services::media::link(&p.state, &stored);
    assert!(link.contains("/media/src/"), "{link}");
    assert!(link.ends_with(".mp4"), "{link}");
    let path = format!("/media/src/{}", link.rsplit('/').next().unwrap());
    let mut config = Config::from_env().unwrap();
    config.git_commit = "dev".into();
    let server = TestServer::new(app::bootstrap::front_blocking(p.state.clone(), &config));
    let whole = video(5000);
    // Without a range: the whole file.
    let res = server.get(&path).await;
    res.assert_status_ok();
    assert_eq!(res.header("content-type"), "video/mp4");
    assert_eq!(res.header("accept-ranges"), "bytes");
    assert_eq!(res.header("cache-control"), "no-store");
    assert_eq!(res.as_bytes().as_ref(), whole.as_slice());
    // A range, as Instagram and Facebook ask.
    let res = server
        .get(&path)
        .add_header("range", "bytes=1000-1999")
        .await;
    assert_eq!(res.status_code(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(res.header("content-range"), "bytes 1000-1999/5000");
    assert_eq!(res.as_bytes().as_ref(), &whole[1000..2000]);
    let res = server.get(&path).add_header("range", "bytes=4000-").await;
    assert_eq!(res.header("content-range"), "bytes 4000-4999/5000");
    let res = server.get(&path).add_header("range", "bytes=9000-").await;
    assert_eq!(res.status_code(), StatusCode::RANGE_NOT_SATISFIABLE);
    // Not a name of brain's.
    server
        .get("/media/src/not-a-name.mp4")
        .await
        .assert_status_not_found();
    // The address stops once the post settles.
    p.state
        .db
        .execute_unprepared(&format!(
            "UPDATE posts SET status = 'published' WHERE id = '{}'",
            p.post
        ))
        .await
        .unwrap();
    server.get(&path).await.assert_status_not_found();
    // And a connection that is gone answers nothing of the file.
    p.state
        .db
        .execute_unprepared(&format!(
            "UPDATE posts SET status = 'queued' WHERE id = '{}'",
            p.post
        ))
        .await
        .unwrap();
    server.get(&path).await.assert_status_ok();
    p.env.m.lock().unwrap().revoked = true;
    p.env.m.lock().unwrap().valid = 99;
    // Drive refuses the token; the network is told only that it is not found.
    server.get(&path).await.assert_status_not_found();
}
