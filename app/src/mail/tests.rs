//! Mail through the framework, against a local stand-in for Resend.
use std::future::Future;
use std::sync::{Arc, Mutex};

use axum::{http::HeaderMap, http::StatusCode, routing::post, Json, Router};
use laravel::Application;
use serde_json::{json, Value};

use super::{provider, send, send_list, send_reply_to, transient, List, Mailer, NOT_SET_UP};

/// Runs `work` inside an application whose only mail is `mailer`, as a handler's is.
async fn within<T>(mailer: Mailer, work: impl Future<Output = T>) -> T {
    let app = Application::configure()
        .with_env("DATABASE_URL", "postgres://unused@localhost/unused")
        .with_services(move |app| provider(app, &mailer))
        .try_create()
        .expect("an application");
    app.scope(async || work.await).await
}

type Seen = Arc<Mutex<Vec<(Option<String>, Value)>>>;

/// A local stand-in for Resend that records each request and answers `status`.
async fn mock(status: StatusCode) -> (String, Seen) {
    let seen = Seen::default();
    let log = seen.clone();
    let app = Router::new().route(
        "/emails",
        post(
            move |headers: HeaderMap, Json(body): Json<Value>| async move {
                let auth = headers
                    .get("authorization")
                    .map(|v| v.to_str().unwrap().into());
                log.lock().unwrap().push((auth, body));
                (status, Json(json!({"id": "x"})))
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/emails", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (url, seen)
}

/// A stand-in that answers 503 to the first `fails` requests, then 200.
async fn flaky(fails: usize) -> (String, Seen) {
    let seen = Seen::default();
    let log = seen.clone();
    let app = Router::new().route(
        "/emails",
        post(move |Json(body): Json<Value>| async move {
            let mut seen = log.lock().unwrap();
            seen.push((None, body));
            let status = if seen.len() <= fails {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::OK
            };
            (status, Json(json!({"id": "x"})))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/emails", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (url, seen)
}

#[tokio::test]
async fn resend_posts_json_with_the_bearer_key() {
    let (url, seen) = mock(StatusCode::OK).await;
    let mailer = Mailer::resend_at(&url, "re_test", "Brain <login@example.com>").unwrap();
    within(
        mailer,
        send("a@example.com", "Hi", "Body".into(), "https://web.test"),
    )
    .await
    .unwrap();
    let (auth, body) = seen.lock().unwrap().pop().unwrap();
    assert_eq!(auth.as_deref(), Some("Bearer re_test"));
    assert_eq!(body["from"], "Brain <login@example.com>");
    assert_eq!(body["to"], json!(["a@example.com"]));
    assert_eq!(body["subject"], "Hi");
    assert_eq!(body["text"], "Body");
    assert!(body["html"]
        .as_str()
        .unwrap()
        .contains("<p style=\"margin:0 0 16px\">Body</p>"));
    assert!(
        body.get("headers").is_none(),
        "a notice has no list headers"
    );
}

#[tokio::test]
async fn mail_we_write_is_tried_again_when_the_provider_is_down_for_a_moment() {
    let notice = |url: String| async move {
        let mailer = Mailer::resend_at(&url, "re_test", "login@example.com").unwrap();
        within(
            mailer,
            send("a@example.com", "Hi", "Body".into(), "https://web.test"),
        )
        .await
    };
    // Two 503s and then it works: three requests, one Ok.
    let (url, seen) = flaky(2).await;
    notice(url).await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 3);
    // Down for good: three tries and the last error.
    let (url, seen) = mock(StatusCode::BAD_GATEWAY).await;
    assert_eq!(notice(url).await.unwrap_err(), "resend status 502");
    assert_eq!(seen.lock().unwrap().len(), 3);
    // A refusal is not retried.
    let (url, seen) = mock(StatusCode::UNPROCESSABLE_ENTITY).await;
    assert_eq!(notice(url).await.unwrap_err(), "resend status 422");
    assert_eq!(seen.lock().unwrap().len(), 1);
    // A rate limit is.
    let (url, seen) = flaky(1).await;
    notice(url).await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_newsletter_or_contact_mail_is_never_sent_twice_by_a_retry() {
    let (url, seen) = mock(StatusCode::SERVICE_UNAVAILABLE).await;
    let mailer = Mailer::resend_at(&url, "re_test", "login@example.com").unwrap();
    let list = List {
        from_name: "Ann",
        unsubscribe: "https://brain.test/u",
    };
    within(mailer, async {
        let sent = send_list("a@example.com", list, "Hi", "T".into(), "<p>T</p>".into());
        assert!(sent.await.is_err());
        let sent = send_reply_to("a@example.com", None, "Hi", "T".into());
        assert!(sent.await.is_err());
    })
    .await;
    assert_eq!(seen.lock().unwrap().len(), 2, "one request each");
}

#[test]
fn only_a_provider_that_is_slow_or_down_is_transient() {
    for e in [
        "resend timeout",
        "resend connection",
        "resend status 429",
        "resend status 503",
        "smtp transient 451",
        "smtp timeout",
    ] {
        assert!(transient(e), "{e}");
    }
    for e in [
        "resend status 400",
        "resend status 422",
        "smtp permanent 550",
        "smtp tls",
        "recipient is not a mailbox",
    ] {
        assert!(!transient(e), "{e}");
    }
}

#[tokio::test]
async fn drain_waits_for_a_mail_in_flight_and_gives_up_at_the_limit() {
    use std::time::{Duration, Instant};
    let held = super::Sending::begin();
    let started = Instant::now();
    super::drain(Duration::from_millis(300)).await;
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "waited for it"
    );
    let started = Instant::now();
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(held);
    });
    super::drain(Duration::from_secs(5)).await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "left as soon as it ended"
    );
    release.await.unwrap();
}

#[tokio::test]
async fn a_newsletter_carries_its_name_and_the_one_click_headers() {
    let link = format!(
        "https://brain.test/v1/public/newsletter/unsubscribe?token={}",
        "a".repeat(64)
    );
    let list = List {
        from_name: "Ann, Inc.",
        unsubscribe: &link,
    };
    let (url, seen) = mock(StatusCode::OK).await;
    let mailer = Mailer::resend_at(&url, "re_test", "Brain <login@example.com>").unwrap();
    let sent = within(
        mailer,
        send_list("a@example.com", list, "Hi", "T".into(), "<p>T</p>".into()),
    );
    sent.await.unwrap();
    let (_, body) = seen.lock().unwrap().pop().unwrap();
    assert_eq!(body["from"], "\"Ann, Inc.\" <login@example.com>");
    assert_eq!(body["text"], "T");
    assert_eq!(body["html"], "<p>T</p>");
    assert_eq!(body["headers"]["List-Unsubscribe"], format!("<{link}>"));
    assert_eq!(
        body["headers"]["List-Unsubscribe-Post"],
        "List-Unsubscribe=One-Click"
    );
}

#[tokio::test]
async fn a_contact_message_stays_plain_text() {
    let (url, seen) = mock(StatusCode::OK).await;
    let mailer = Mailer::resend_at(&url, "re_test", "login@example.com").unwrap();
    let send = within(
        mailer,
        send_reply_to("a@example.com", None, "Hi", "B".into()),
    );
    send.await.unwrap();
    let (_, body) = seen.lock().unwrap().pop().unwrap();
    assert!(body.get("html").is_none());
    assert!(body.get("reply_to").is_none());
}

#[tokio::test]
async fn resend_sends_reply_to_when_given() {
    let (url, seen) = mock(StatusCode::OK).await;
    let mailer = Mailer::resend_at(&url, "re_test", "login@example.com").unwrap();
    let send = within(
        mailer,
        send_reply_to("a@example.com", Some("b@example.com"), "Hi", "B".into()),
    );
    send.await.unwrap();
    let (_, body) = seen.lock().unwrap().pop().unwrap();
    assert_eq!(body["reply_to"], "b@example.com");
}

#[tokio::test]
async fn resend_errors_carry_the_status_only() {
    let (url, _) = mock(StatusCode::UNPROCESSABLE_ENTITY).await;
    let mailer = Mailer::resend_at(&url, "re_secret", "login@example.com").unwrap();
    let err = within(
        mailer,
        send("a@example.com", "Hi", "Body".into(), "https://web.test"),
    )
    .await;
    assert_eq!(err.unwrap_err(), "resend status 422");
}

#[tokio::test]
async fn a_mail_to_something_that_is_not_an_address_is_refused_before_it_is_sent() {
    let (url, seen) = mock(StatusCode::OK).await;
    let mailer = Mailer::resend_at(&url, "re_test", "login@example.com").unwrap();
    let err = within(
        mailer,
        send("not an address", "Hi", "Body".into(), "https://web.test"),
    )
    .await;
    assert!(err.is_err());
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_log_mailer_sends_nothing_and_succeeds() {
    within(
        Mailer::Log,
        send("a@example.com", "Hi", "Body".into(), "https://web.test"),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn with_no_mail_set_up_every_send_fails_and_nothing_reaches_the_log() {
    let off = Mailer::Off;
    assert_eq!(off.kind(), "none");
    assert!(!off.sends());
    // Not transient: nothing is retried.
    assert!(!transient(NOT_SET_UP));
    let sent = within(
        off,
        send("a@example.com", "Hi", "Body".into(), "https://web.test"),
    )
    .await;
    assert_eq!(sent, Err(NOT_SET_UP.to_owned()));
    // The same through the shared cell every handler holds, until a provider is swapped in.
    let (url, seen) = mock(StatusCode::OK).await;
    let (shared, cell) = Mailer::shared(Mailer::Off);
    assert!(!shared.sends());
    within(shared.clone(), async {
        assert!(send_reply_to("a@example.com", None, "Hi", "Body".into())
            .await
            .is_err());
        cell.set(Arc::new(
            Mailer::resend_at(&url, "re_test", "login@example.com").unwrap(),
        ));
        assert!(shared.sends());
        send("a@example.com", "Hi", "Body".into(), "https://web.test")
            .await
            .unwrap();
    })
    .await;
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn only_a_provider_counts_as_sending() {
    assert!(!Mailer::Log.sends());
    let resend = Mailer::resend_at("http://x", "re_test", "login@example.com").unwrap();
    assert!(resend.sends());
}
