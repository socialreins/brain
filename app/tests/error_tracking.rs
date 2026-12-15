//! Error tracking starts only for a DSN, and sends nothing before that. One test, because Sentry's
//! client is the process's: every step below depends on the one before.
use std::sync::{Arc, Mutex};

use app::services::error_tracking;
use axum::{body::Bytes, routing::post, Router};

/// A fake Sentry ingest (project 7) and what it was sent, with the DSN that points at it.
async fn ingest() -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let app = Router::new().route(
        "/api/7/envelope/",
        post(move |body: Bytes| async move {
            log.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&body).into_owned());
            "{}"
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (format!("http://pubkey@{addr}/7"), seen)
}

/// Reports `text` as the running client would, and waits until it left the process.
async fn report(text: &'static str) {
    sentry::Hub::main().capture_message(text, sentry::Level::Error);
    tokio::task::spawn_blocking(|| {
        let client = sentry::Hub::main().client().expect("a client is bound");
        assert!(client.flush(Some(std::time::Duration::from_secs(10))));
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_runs_until_a_valid_dsn_is_given_and_a_new_one_replaces_the_old() {
    // Off by default: no client, nothing running.
    assert_eq!(error_tracking::running(), None);
    assert!(sentry::Hub::main().client().is_none());

    // Not a DSN: refused, still off.
    assert!(!error_tracking::start("not a dsn"));
    assert!(!error_tracking::start("http://key@example.com/1"));
    assert_eq!(error_tracking::running(), None);
    assert!(sentry::Hub::main().client().is_none());

    // A valid one starts it, and an error reaches that Sentry.
    let (first, first_seen) = ingest().await;
    assert!(error_tracking::start(&first));
    assert_eq!(error_tracking::running().as_deref(), Some(first.as_str()));
    assert!(
        first_seen.lock().unwrap().is_empty(),
        "starting sends nothing"
    );
    report("first reported").await;
    let got = first_seen.lock().unwrap().clone();
    assert_eq!(got.len(), 1);
    assert!(got[0].contains("first reported"));

    // The same DSN again keeps the running client.
    let client = sentry::Hub::main().client().unwrap();
    assert!(error_tracking::start(&first));
    assert!(Arc::ptr_eq(&client, &sentry::Hub::main().client().unwrap()));

    // Another DSN replaces it: the next error goes there and not to the first.
    let (second, second_seen) = ingest().await;
    assert!(error_tracking::start(&second));
    assert_eq!(error_tracking::running().as_deref(), Some(second.as_str()));
    report("second reported").await;
    assert_eq!(second_seen.lock().unwrap().len(), 1);
    assert_eq!(first_seen.lock().unwrap().len(), 1);
}
