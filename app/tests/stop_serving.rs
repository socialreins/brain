//! A process told to stop answers until its posts and requests are done, starts nothing that could
//! be cut off, and leaves the rest to the next process. The process that stops is this test
//! binary started again (`brain_process`), so what it holds in memory is really apart; the next
//! one is the test itself. Needs `DATABASE_URL`, and a user that can create databases.
use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app::database::{
    connect as open, ConnectionTrait, DatabaseConnection, DbBackend, Settings, Statement,
};
use app::services::connectors::{meta::Meta, threads::Threads};
use app::services::{automations, publish};
use app::{config::Config, connect, server, state::AppState};
use axum::{
    body::Bytes,
    extract::State,
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use serde_json::{json, Value};
use serial_test::serial;
use uuid::Uuid;

/// The wait before a Threads post is published, in milliseconds.
const WAIT: u64 = 5_000;
/// `PUBLISH_DRAIN_SECONDS` of the process that stops: longer than `WAIT`.
const LIMIT: Duration = Duration::from_secs(8);
const GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";

#[derive(Default)]
struct Mock {
    /// Texts of the Threads containers made, in order.
    made: Mutex<Vec<String>>,
    /// Texts published on Threads, in order.
    live: Mutex<Vec<String>>,
    /// Bodies of the messages a Page sent.
    messages: Mutex<Vec<String>>,
}

impl Mock {
    /// How often each text went live.
    fn live(&self) -> HashMap<String, usize> {
        let mut times = HashMap::new();
        for text in self.live.lock().unwrap().iter() {
            *times.entry(text.clone()).or_default() += 1;
        }
        times
    }
}

async fn network(State(m): State<Arc<Mock>>, method: Method, uri: Uri, body: Bytes) -> Response {
    let text = String::from_utf8_lossy(&body).into_owned();
    let form = reqwest::Url::parse(&format!("http://form/?{text}")).unwrap();
    let form: HashMap<String, String> = form.query_pairs().into_owned().collect();
    let path = uri.path();
    if method == Method::POST && path.ends_with("/messages") {
        m.messages.lock().unwrap().push(text);
        return Json(json!({"message_id": "mid.1", "recipient_id": "777"})).into_response();
    }
    if path.ends_with("/threads") {
        let mut made = m.made.lock().unwrap();
        made.push(form["text"].clone());
        return Json(json!({"id": (made.len() - 1).to_string()})).into_response();
    }
    if path.ends_with("/threads_publish") {
        let at: usize = form["creation_id"].parse().unwrap();
        let text = m.made.lock().unwrap()[at].clone();
        m.live.lock().unwrap().push(text);
        return Json(json!({"id": format!("9{at}")})).into_response();
    }
    if method == Method::GET {
        let answer =
            json!({"status": "FINISHED", "permalink": "https://www.threads.com/@a/post/1"});
        return Json(answer).into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

/// A brain on `database` whose networks are `base`, and its router.
async fn brain(database: &str, base: &str) -> (AppState, Router) {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.database_url = database.into();
    let mut threads = Threads::new(Some(("app".into(), "secret".into()))).unwrap();
    threads.graph_url = base.into();
    threads.publish_wait = Duration::from_millis(WAIT);
    config.threads = threads;
    let mut meta = Meta::new(Some(("mapp".into(), "msecret".into())), "v26.0").unwrap();
    meta.graph_url = base.into();
    config.meta = meta;
    config.media.dir = Some(std::env::temp_dir().join("brain-stop-serving"));
    let db = connect(&config).await.expect("migrates");
    let state = AppState::new(db, &config);
    let router = app::bootstrap::front_blocking(state.clone(), &config);
    (state, router)
}

/// Not a test of its own: a brain on a port when another test starts it, else nothing. It publishes
/// what is due and answers until it is told to stop on its input, and then stops as `server::run` does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn brain_process() {
    let vars = ["STOP_DB", "STOP_NETWORK", "STOP_PORT", "STOP_LIMIT"].map(std::env::var);
    let [Ok(database), Ok(base), Ok(port), Ok(limit)] = vars else {
        return;
    };
    let limit = Duration::from_secs(limit.parse().unwrap());
    publish::set_drain(limit);
    let (state, router) = brain(&database, &base).await;
    let listener = tokio::net::TcpListener::bind(format!("127.0.0.1:{port}"))
        .await
        .unwrap();
    let (tell, told) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        let _ = tell.send(());
    });
    tokio::spawn(async move {
        loop {
            publish::begin(&state).await.unwrap();
            publish::renew_leases(&state).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let stopping = async {
        let _ = told.await;
        server::stop();
    };
    server::serve(listener, router, stopping, limit)
        .await
        .unwrap();
}

struct Env {
    mock: Arc<Mock>,
    base: String,
    url: String,
    server: DatabaseConnection,
    name: String,
    state: AppState,
    db: DatabaseConnection,
    team: Uuid,
    set: Uuid,
    token: String,
}

/// A database of its own: one team with a Threads account, a Page that answers every DM, and a token.
async fn env() -> Env {
    let mock = Arc::new(Mock::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(network).with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let server = open(Settings {
        url: &config.database_url,
        max_connections: 1,
        statement_timeout: 0,
        idle_in_transaction_timeout: 0,
    })
    .await
    .unwrap();
    let (host, _) = config.database_url.rsplit_once('/').unwrap();
    let name = format!("stop_serving_{}", Uuid::now_v7().simple());
    let url = format!("{host}/{name}");
    server
        .execute_unprepared(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    let (state, _router) = brain(&url, &base).await;
    let db = state.db.clone();
    let (team, set, user) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let token = format!("sr_team_live_{}", Uuid::now_v7().simple());
    db.execute_unprepared(&format!(
        "INSERT INTO teams (id, name, code) VALUES ('{team}', 't', 'pqrstu'); \
         INSERT INTO users (id, email, name) VALUES ('{user}', 'a@example.com', 'A'); \
         INSERT INTO team_user (team_id, user_id, role) VALUES ('{team}', '{user}', 'owner'); \
         INSERT INTO social_sets (id, team_id, name) VALUES ('{set}', '{team}', 's'); \
         INSERT INTO api_tokens (id, team_id, name, token_hash, prefix_hint, created_by) \
         VALUES (gen_random_uuid(), '{team}', 'ci', '{}', 'sr_team_live_x', '{user}'); \
         INSERT INTO automations (id, team_id, name, trigger, conditions, actions, activated_at) \
         VALUES (gen_random_uuid(), '{team}', 'Hi', 'dm_received', '{{}}', \
         '[{{\"type\": \"send_dm\", \"text\": \"Hi there\"}}]', now() - interval '1 day')",
        socialreins_core::token::hash(&token)
    ))
    .await
    .unwrap();
    for (provider, external) in [("threads", "1"), ("facebook", "101")] {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "WITH a AS (INSERT INTO social_accounts (id, team_id, provider, external_id, handle, \
             access_token, token_expires_at, meta, created_at) VALUES (gen_random_uuid(), $1, $2, \
             $3, 'us', $4, now() + interval '40 days', $5, now() - interval '1 hour') RETURNING id) \
             INSERT INTO social_account_social_set (social_account_id, social_set_id) \
             SELECT id, $6 FROM a",
            vec![
                team.into(),
                provider.to_owned().into(),
                external.to_owned().into(),
                state.cipher.encrypt(b"pt").into(),
                json!({"page_id": external}).into(),
                set.into(),
            ],
        ))
        .await
        .unwrap();
    }
    Env {
        mock,
        base,
        url,
        server,
        name,
        state,
        db,
        team,
        set,
        token,
    }
}

impl Env {
    async fn sql(&self, sql: &str) {
        self.db.execute_unprepared(sql).await.unwrap();
    }

    /// A Threads post of `text`: `draft`, or `scheduled` and due.
    async fn post(&self, text: &str, status: &str) -> Uuid {
        let id = Uuid::now_v7();
        self.sql(&format!(
            "INSERT INTO posts (id, team_id, social_set_id, platform, body, status, scheduled_at) \
             VALUES ('{id}', '{}', '{}', 'threads', '{text}', '{status}', \
             CASE WHEN '{status}' = 'draft' THEN NULL ELSE now() - interval '1 second' END)",
            self.team, self.set
        ))
        .await;
        id
    }

    /// The one text of `sql`'s column `v`.
    async fn text(&self, sql: &str) -> String {
        self.db
            .query_one_raw(Statement::from_string(DbBackend::Postgres, sql.to_owned()))
            .await
            .unwrap()
            .expect("a row")
            .try_get("", "v")
            .unwrap()
    }

    async fn status(&self, post: Uuid) -> String {
        self.text(&format!(
            "SELECT status AS v FROM posts WHERE id = '{post}'"
        ))
        .await
    }

    async fn end(self) {
        let Env {
            server,
            name,
            state,
            db,
            ..
        } = self;
        drop((state, db));
        server
            .execute_unprepared(&format!("DROP DATABASE {name} WITH (FORCE)"))
            .await
            .unwrap();
    }
}

/// A brain process, killed at the latest when the test ends.
struct Brain {
    child: Child,
    port: u16,
    token: String,
}

impl Brain {
    async fn start(e: &Env, limit: Duration) -> Self {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "brain_process"])
            .env("STOP_DB", &e.url)
            .env("STOP_NETWORK", &e.base)
            .env("STOP_PORT", port.to_string())
            .env("STOP_LIMIT", limit.as_secs().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let brain = Brain {
            child,
            port,
            token: e.token.clone(),
        };
        until("up", || async { brain.answers().await }).await;
        brain
    }

    /// What SIGTERM does to a server.
    fn stop(&mut self) {
        let mut input = self.child.stdin.take().unwrap();
        input.write_all(b"stop\n").unwrap();
    }

    fn kill(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    async fn ended(&mut self) {
        let limit = Instant::now() + Duration::from_secs(40);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return assert!(status.success(), "{status}");
            }
            assert!(Instant::now() < limit, "the process did not end");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A request on a connection of its own.
    fn ask(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        client
            .request(method, format!("http://127.0.0.1:{}{path}", self.port))
            .bearer_auth(&self.token)
    }

    async fn answers(&self) -> bool {
        let res = self.ask(Method::GET, "/health").send().await;
        res.is_ok_and(|r| r.status() == StatusCode::OK)
    }

    /// The first half of an upload; the rest is the caller's.
    fn half_an_upload(&self) -> TcpStream {
        let mut half = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let head = format!(
            "POST /v1/uploads HTTP/1.1\r\nhost: x\r\nauthorization: Bearer {}\r\n\
             content-type: application/octet-stream\r\ncontent-length: {}\r\n\r\n",
            self.token,
            GIF.len()
        );
        half.write_all(head.as_bytes()).unwrap();
        half.write_all(&GIF[..20]).unwrap();
        half
    }
}

impl Drop for Brain {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn until<F: std::future::Future<Output = bool>>(what: &str, done: impl Fn() -> F) {
    let limit = Instant::now() + Duration::from_secs(40);
    while !done().await {
        assert!(Instant::now() < limit, "never {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn once(texts: &[&str]) -> HashMap<String, usize> {
    texts.iter().map(|t| ((*t).to_owned(), 1)).collect()
}

/// A restart with a refused answer: `503 restarting` and when to try again.
async fn told_to_wait(res: reqwest::Response) {
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(res.headers()["retry-after"], "10");
    assert_eq!(res.json::<Value>().await.unwrap()["error"], "restarting");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn a_stopping_process_answers_and_leaves_new_work_to_the_next() {
    let e = env().await;
    let waiting = e.post("waiting", "scheduled").await;
    let now = e.post("now", "draft").await;
    let failed = e.post("again", "draft").await;
    e.sql(&format!(
        "UPDATE posts SET status = 'failed', scheduled_at = now(), quota_reserved = true, \
         fanned_out = true WHERE id = '{failed}'; \
         INSERT INTO post_targets (id, post_id, social_account_id, status, error) \
         SELECT gen_random_uuid(), '{failed}', id, 'failed', 'Threads said no' \
         FROM social_accounts WHERE provider = 'threads'"
    ))
    .await;
    let mut first = Brain::start(&e, LIMIT).await;
    until("handed over", || async {
        !e.mock.made.lock().unwrap().is_empty()
    })
    .await;
    let mut upload = first.half_an_upload();
    until("streaming", || async {
        e.text("SELECT count(*)::text AS v FROM media_uploads WHERE pending")
            .await
            == "1"
    })
    .await;
    first.stop();
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert!(first.answers().await, "a new connection is answered");
    // Publish now is taken, and handed on before anything went out.
    let path = format!("/v1/posts/{now}/publish");
    let res = first.ask(Method::POST, &path).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    until("handed on", || async { e.status(now).await == "scheduled" }).await;
    // A retry and an upload are told to come back, and change nothing.
    let path = format!("/v1/posts/{failed}/retry");
    told_to_wait(first.ask(Method::POST, &path).send().await.unwrap()).await;
    assert_eq!(e.status(failed).await, "failed");
    let new = first.ask(Method::POST, "/v1/uploads").body(GIF);
    told_to_wait(new.send().await.unwrap()).await;
    // A webhook is stored and answered; its automation is the next process's.
    let at = chrono::Utc::now().timestamp_millis();
    let dm = json!({"object": "page", "entry": [{"id": "101", "time": at, "messaging": [{
        "sender": {"id": "777"}, "recipient": {"id": "101"}, "timestamp": at,
        "message": {"mid": "m_1", "text": "hello"}}]}]});
    let dm = serde_json::to_vec(&dm).unwrap();
    let sign = socialreins_core::webhook::sign_sha256("msecret", &dm);
    let hook = first.ask(Method::POST, "/webhooks/meta");
    let hook = hook.header("x-hub-signature-256", sign).body(dm);
    assert_eq!(hook.send().await.unwrap().status(), StatusCode::OK);
    // The upload begun before the stop ends as if nothing happened.
    upload.write_all(&GIF[20..]).unwrap();
    let mut answer = String::new();
    let _ = upload.read_to_string(&mut answer);
    assert!(answer.starts_with("HTTP/1.1 201"), "{answer}");
    assert_eq!(e.mock.live(), HashMap::new(), "all of it during the wait");

    first.ended().await;
    assert!(!first.answers().await);
    assert_eq!(e.mock.live(), once(&["waiting"]));
    assert_eq!(e.status(waiting).await, "published");
    assert_eq!(e.mock.messages.lock().unwrap().len(), 0);

    // The next process: its rounds, twice, send each thing once.
    e.sql("UPDATE inbox_items SET created_at = now() - interval '5 minutes'")
        .await;
    for _ in 0..2 {
        publish::tick(&e.state).await.unwrap();
        automations::sweep(&e.state).await.unwrap();
    }
    assert_eq!(e.mock.live(), once(&["waiting", "now"]));
    assert_eq!(e.status(now).await, "published");
    assert_eq!(e.mock.messages.lock().unwrap().len(), 1);
    e.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn a_stuck_request_shuts_nobody_out_and_ends_at_the_limit() {
    let e = env().await;
    let limit = Duration::from_secs(3);
    let mut first = Brain::start(&e, limit).await;
    let stuck = first.half_an_upload();
    until("streaming", || async {
        e.text("SELECT count(*)::text AS v FROM media_uploads WHERE pending")
            .await
            == "1"
    })
    .await;
    // Connected before the stop, and its request comes just after.
    let mut late = TcpStream::connect(("127.0.0.1", first.port)).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    first.stop();
    let stopped = Instant::now();
    tokio::time::sleep(Duration::from_millis(50)).await;
    late.write_all(b"GET /health HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n")
        .unwrap();
    let mut answer = String::new();
    let _ = late.read_to_string(&mut answer);
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    while stopped.elapsed() < limit - Duration::from_secs(1) {
        assert!(first.answers().await, "after {:?}", stopped.elapsed());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    first.ended().await;
    let took = stopped.elapsed();
    assert!(took >= limit - Duration::from_millis(500), "{took:?}");
    assert!(took < limit + Duration::from_secs(5), "{took:?}");
    drop(stuck);
    e.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn a_kill_during_the_wait_sends_nothing_twice() {
    let e = env().await;
    let waiting = e.post("waiting", "scheduled").await;
    let now = e.post("now", "draft").await;
    let mut first = Brain::start(&e, LIMIT).await;
    until("handed over", || async {
        !e.mock.made.lock().unwrap().is_empty()
    })
    .await;
    first.stop();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let path = format!("/v1/posts/{now}/publish");
    let res = first.ask(Method::POST, &path).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    until("handed on", || async { e.status(now).await == "scheduled" }).await;
    first.kill();
    assert_eq!(e.mock.live(), HashMap::new());

    // Long after: the lease has run out and the target counts as cut off.
    let long_ago = format!("now() - interval '{} minutes'", publish::STUCK_MINUTES + 1);
    e.sql(&format!(
        "UPDATE posts SET lease_until = NULL, updated_at = {long_ago} WHERE status = 'queued'; \
         UPDATE post_targets SET updated_at = {long_ago} WHERE status = 'publishing'"
    ))
    .await;
    for _ in 0..3 {
        publish::tick(&e.state).await.unwrap();
    }
    assert_eq!(e.mock.live(), once(&["now"]));
    assert_eq!(e.status(now).await, "published");
    // It may have gone out, so nobody sends it again, and it is not left in progress.
    assert_eq!(e.status(waiting).await, "failed");
    e.end().await;
}
