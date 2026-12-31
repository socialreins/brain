//! Posts that wait for their network give their team's place to the next, and still go out once
//! when a process is killed or stopped during the wait, or two run on one database. The other
//! process is this test binary started again (`brain_process`), so what a process holds in
//! memory (its places, the posts in flight) is really apart. Needs `DATABASE_URL`, and a user
//! that can create databases.
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app::database::{
    connect as open, ConnectionTrait, DatabaseConnection, DbBackend, Settings, Statement,
};
use app::services::connectors::{threads::Threads, x, PostHold, Slots, SLOTS};
use app::services::media::Blob;
use app::services::publish;
use app::{config::Config, connect, state::AppState};
use axum::{
    body::Bytes,
    extract::State,
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use serde_json::json;
use serial_test::serial;
use tokio::sync::Semaphore;
use uuid::Uuid;

/// The wait before a Threads post is published, in milliseconds.
const WAIT: u64 = 3_000;

#[derive(Default)]
struct Mock {
    /// Texts of the containers made, in order: their posts wait from then on.
    made: Mutex<Vec<String>>,
    /// Texts published, in order.
    live: Mutex<Vec<String>>,
    /// Texts made when the first post was published.
    before_first: Mutex<Option<usize>>,
}

impl Mock {
    fn made(&self) -> usize {
        self.made.lock().unwrap().len()
    }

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
    let form = format!("http://form/?{}", String::from_utf8_lossy(&body));
    let form = reqwest::Url::parse(&form).unwrap();
    let form: HashMap<String, String> = form.query_pairs().into_owned().collect();
    let path = uri.path();
    if path.ends_with("/threads") {
        let mut made = m.made.lock().unwrap();
        made.push(form["text"].clone());
        return Json(json!({"id": (made.len() - 1).to_string()})).into_response();
    }
    if path.ends_with("/threads_publish") {
        let at: usize = form["creation_id"].parse().unwrap();
        let made = m.made.lock().unwrap();
        m.before_first.lock().unwrap().get_or_insert(made.len());
        m.live.lock().unwrap().push(made[at].clone());
        return Json(json!({"id": format!("9{at}")})).into_response();
    }
    if method == Method::GET {
        let answer =
            json!({"status": "FINISHED", "permalink": "https://www.threads.com/@a/post/1"});
        return Json(answer).into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

/// A brain on `database` whose Threads is `base`.
async fn brain(database: &str, base: &str) -> AppState {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.database_url = database.into();
    let mut threads = Threads::new(Some(("app".into(), "secret".into()))).unwrap();
    threads.graph_url = base.into();
    threads.publish_wait = Duration::from_millis(WAIT);
    config.threads = threads;
    let db = connect(&config).await.expect("migrates");
    let state = AppState::new(db, &config);
    // The application the models run in; the router itself is not used.
    let _router = app::bootstrap::front_blocking(state.clone(), &config);
    state
}

/// Not a test of its own: a second brain when another test starts it, else nothing. It publishes
/// what is due until it is told to stop on its input, and then stops as `server::run` does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn brain_process() {
    let (Ok(database), Ok(base)) = (std::env::var("WAITS_DB"), std::env::var("WAITS_NETWORK"))
    else {
        return;
    };
    let state = brain(&database, &base).await;
    let stopped = Arc::new(AtomicBool::new(false));
    let told = stopped.clone();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        publish::stop();
        told.store(true, Ordering::SeqCst);
    });
    while !stopped.load(Ordering::SeqCst) {
        publish::begin(&state).await.unwrap();
        publish::renew_leases(&state).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    publish::drain().await;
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
}

/// A database of its own with one team and its Threads account, and the network.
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
    let name = format!("publish_waits_{}", Uuid::now_v7().simple());
    let url = format!("{host}/{name}");
    server
        .execute_unprepared(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    let state = brain(&url, &base).await;
    let db = state.db.clone();
    let (team, set, account) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    db.execute_unprepared(&format!(
        "INSERT INTO teams (id, name, code) VALUES ('{team}', 't', 'pqrstu'); \
         INSERT INTO social_sets (id, team_id, name) VALUES ('{set}', '{team}', 's')"
    ))
    .await
    .unwrap();
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO social_accounts (id, team_id, provider, external_id, handle, access_token, \
         token_expires_at) VALUES ($1, $2, 'threads', '1', 'us', $3, now() + interval '40 days')",
        vec![
            account.into(),
            team.into(),
            state.cipher.encrypt(b"token").into(),
        ],
    ))
    .await
    .unwrap();
    db.execute_unprepared(&format!(
        "INSERT INTO social_account_social_set (social_account_id, social_set_id) \
         VALUES ('{account}', '{set}')"
    ))
    .await
    .unwrap();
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
    }
}

impl Env {
    async fn sql(&self, sql: &str) {
        self.db.execute_unprepared(sql).await.unwrap();
    }

    /// Posts due now, one per text; with `group`, one group, which a round claims whole.
    async fn due(&self, texts: &[String], group: bool) {
        let group = group.then(Uuid::now_v7);
        let group = group.map_or("NULL".to_owned(), |g| format!("'{g}'"));
        for text in texts {
            self.sql(&format!(
                "INSERT INTO posts (id, team_id, social_set_id, platform, body, status, \
                 scheduled_at, group_id) VALUES ('{}', '{}', '{}', 'threads', '{text}', \
                 'scheduled', now() - interval '1 second', {group})",
                Uuid::now_v7(),
                self.team,
                self.set
            ))
            .await;
        }
    }

    /// The posts' texts by status.
    async fn posts(&self, status: &str) -> HashSet<String> {
        let sql = format!("SELECT body FROM posts WHERE status = '{status}'");
        let rows = self
            .db
            .query_all_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap();
        rows.iter()
            .map(|r| r.try_get("", "body").unwrap())
            .collect()
    }

    /// Another brain on the same database, publishing what is due.
    fn process(&self) -> Brain {
        let run = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "brain_process"])
            .env("WAITS_DB", &self.url)
            .env("WAITS_NETWORK", &self.base)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn();
        Brain(run.unwrap())
    }

    /// Waits until `made` posts were handed to the network.
    async fn handed_over(&self, made: usize) {
        until("handed over", || async { self.mock.made() >= made }).await;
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
struct Brain(Child);

impl Brain {
    fn kill(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }

    /// What SIGTERM does to a server.
    fn stop(&mut self) {
        self.0.stdin.as_mut().unwrap().write_all(b"stop\n").unwrap();
    }

    async fn ended(&mut self) {
        let limit = Instant::now() + Duration::from_secs(40);
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return assert!(status.success(), "{status}");
            }
            assert!(Instant::now() < limit, "the process did not end");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

impl Drop for Brain {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn until<F: std::future::Future<Output = bool>>(what: &str, done: impl Fn() -> F) {
    let limit = Instant::now() + Duration::from_secs(40);
    while !done().await {
        assert!(Instant::now() < limit, "never {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn texts(what: &str, n: usize) -> Vec<String> {
    (0..n).map(|i| format!("{what} {i}")).collect()
}

fn once(texts: &[String]) -> HashMap<String, usize> {
    texts.iter().map(|t| (t.clone(), 1)).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn a_team_hands_over_all_its_claimed_posts_while_the_first_ones_wait() {
    let e = env().await;
    let all = texts("wait", 2 * publish::TEAM_AT_ONCE + 1);
    e.due(&all, true).await;
    publish::tick(&e.state).await.unwrap();
    assert_eq!(e.mock.live(), once(&all));
    let before = e.mock.before_first.lock().unwrap().unwrap();
    assert_eq!(before, all.len(), "handed over before the first went live");
    e.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn a_process_killed_during_the_wait_posts_nothing_twice() {
    let e = env().await;
    let waiting = texts("waiting", 5);
    e.due(&waiting, true).await;
    let mut first = e.process();
    e.handed_over(waiting.len()).await;
    first.kill();
    let later = texts("later", 2);
    e.due(&later, false).await;
    // Long after: every lease has run out and the cut off targets count as stuck.
    let long_ago = format!("now() - interval '{} minutes'", publish::STUCK_MINUTES + 1);
    e.sql(&format!(
        "UPDATE posts SET lease_until = now() - interval '1 second', updated_at = {long_ago} \
         WHERE status = 'queued'; \
         UPDATE post_targets SET updated_at = {long_ago} WHERE status = 'publishing'"
    ))
    .await;
    for _ in 0..3 {
        publish::tick(&e.state).await.unwrap();
    }
    // The killed process may have posted them, so nobody sends them again.
    assert_eq!(e.mock.live(), once(&later));
    assert_eq!(e.posts("failed").await, waiting.into_iter().collect());
    assert_eq!(e.posts("published").await, later.into_iter().collect());
    e.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn a_process_stopped_during_the_wait_finishes_what_waits_and_starts_nothing() {
    let e = env().await;
    let waiting = texts("waiting", 5);
    e.due(&waiting, true).await;
    let mut first = e.process();
    e.handed_over(waiting.len()).await;
    let later = texts("later", 2);
    first.stop();
    tokio::time::sleep(Duration::from_millis(300)).await;
    e.due(&later, false).await;
    assert_eq!(e.mock.live(), HashMap::new(), "stopped during the wait");
    first.ended().await;
    assert_eq!(e.mock.live(), once(&waiting));
    assert_eq!(e.posts("scheduled").await, later.iter().cloned().collect());
    publish::tick(&e.state).await.unwrap();
    assert_eq!(e.mock.live(), once(&[waiting, later].concat()));
    e.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn two_processes_on_one_database_post_each_post_once() {
    let e = env().await;
    let group = texts("group", 5);
    e.due(&group, true).await;
    let mut brains = [e.process(), e.process()];
    e.handed_over(group.len()).await;
    // As if the one that runs them had missed its renewals: the other picks them up meanwhile.
    e.sql(
        "UPDATE posts SET lease_until = NULL, updated_at = now() - interval '1 day' \
         WHERE status = 'queued'",
    )
    .await;
    let single = texts("single", 7);
    e.due(&single, false).await;
    let all = [group, single].concat();
    until("all published", || async {
        e.posts("published").await.len() == all.len()
    })
    .await;
    for brain in &mut brains {
        brain.stop();
        brain.ended().await;
    }
    assert_eq!(e.mock.live(), once(&all));
    assert_eq!(e.mock.made(), all.len(), "and each was handed over once");
    e.end().await;
}

/// Free places seen by X's mock each time it is asked whether the media is ready.
type Seen = Arc<Mutex<Vec<(usize, usize)>>>;

/// Uploads one file to a mock X that processes it for one check, holding a target's place and a
/// post's place, and tells how many of each were free during the check.
async fn free_while_x_processes(content_type: &'static str) -> (usize, usize) {
    let (target, post) = (Arc::new(Semaphore::new(1)), Arc::new(Semaphore::new(1)));
    let seen = Seen::default();
    let places = (target.clone(), post.clone(), seen.clone());
    let router = Router::new().fallback(move |method: Method, uri: Uri| {
        let (target, post, seen) = places.clone();
        async move {
            let info = json!({"state": "in_progress", "check_after_secs": 0});
            Json(if method == Method::GET {
                let free = (target.available_permits(), post.available_permits());
                seen.lock().unwrap().push(free);
                json!({"data": {"id": "7", "processing_info": {"state": "succeeded"}}})
            } else if uri.path().ends_with("/finalize") {
                json!({"data": {"id": "7", "processing_info": info}})
            } else {
                json!({"data": {"id": "7"}})
            })
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = x::X::new(None).unwrap();
    client.api_url = format!("http://{}", listener.local_addr().unwrap());
    client.poll_every = Duration::from_millis(1);
    tokio::spawn(async move { axum::serve(listener, router).await });
    let bytes = Blob::Held(Bytes::from_static(b"media"));
    let file = [x::File {
        bytes: &bytes,
        content_type,
        alt: "",
    }];
    let hold = PostHold::new(post.acquire_owned().await.unwrap(), 1);
    let place = target.acquire_owned().await.unwrap();
    let slots = Arc::new(Slots::new(vec![place], Arc::new(hold)));
    let sent = client.publish_post("token", "hi", &file, None);
    assert_eq!(SLOTS.scope(slots, sent).await.unwrap(), "7");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    seen[0]
}

#[tokio::test]
async fn x_gives_its_places_back_while_it_processes_a_video_and_never_for_a_gif_or_an_image() {
    assert_eq!(free_while_x_processes("video/mp4").await, (1, 1));
    // Its bytes stay in memory for the whole wait, once for each target.
    assert_eq!(free_while_x_processes("image/gif").await, (0, 0));
    // So do an image's, and the next image's upload may follow.
    assert_eq!(free_while_x_processes("image/png").await, (0, 0));
}
