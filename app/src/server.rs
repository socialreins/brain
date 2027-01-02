use std::{future::IntoFuture, process::ExitCode, time::Duration};

use axum::{
    serve::{Listener, ListenerExt},
    Router,
};

use crate::{config::Config, connect_when_ready, mail, state::AppState};

use crate::services::{error_tracking, in_flight, key_check};

use crate::services::publish;

use crate::jobs::reply_jobs;

use crate::console::kernel;
use tracing_subscriber::{
    filter::LevelFilter, layer::SubscriberExt, util::SubscriberInitExt, EnvFilter, Layer,
};

/// The whole life of the process, shared by every binary: error tracking, logging, the database,
/// the scheduler, `make`'s router, graceful shutdown and the drains. `make` is the Laravel router
/// of `brain-laravel`.
pub async fn main_with<F, Fut>(make: F) -> ExitCode
where
    F: FnOnce(AppState, Config) -> Fut,
    Fut: std::future::Future<Output = Result<Router, String>>,
{
    // Started from the legacy SENTRY_DSN fallback as early as possible; kept to the end of the process, where dropping it flushes
    // what Sentry has not sent yet. `run` starts it again if the saved settings name another DSN.
    let _error_tracking = error_tracking::init();
    // Every SQL statement is an info line from sqlx unless it is turned down, which buried the lines
    // that matter (789 of 1,102 in a minute). Slow statements still warn. RUST_LOG overrides this.
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,sqlx::query=warn"));
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(filter))
        // Only the error lines that need a person become Sentry issues; nothing else is sent. The layer is always
        // there (the DSN may come from the saved settings, read after this runs) and does nothing while Sentry is off.
        .with(sentry::integrations::tracing::ErrorLayer::new().with_filter(LevelFilter::ERROR))
        .init();
    match run(make).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %e, "brain stopped");
            ExitCode::FAILURE
        }
    }
}

/// Listens on every address, IPv6 included. Railway's private network can be IPv6 only, and `::` takes IPv4 too on Linux;
/// a host with IPv6 switched off (some container setups) cannot bind it, so those get plain IPv4.
async fn listen(port: u16) -> std::io::Result<tokio::net::TcpListener> {
    match tokio::net::TcpListener::bind(("::", port)).await {
        Ok(listener) => Ok(listener),
        Err(err) => {
            tracing::info!(%err, "no IPv6 here, listening on IPv4 only");
            tokio::net::TcpListener::bind(("0.0.0.0", port)).await
        }
    }
}

async fn run<F, Fut>(make: F) -> Result<(), Box<dyn std::error::Error>>
where
    F: FnOnce(AppState, Config) -> Fut,
    Fut: std::future::Future<Output = Result<Router, String>>,
{
    let config = Config::from_env()?;
    // Wait for Postgres instead of dying: a restart loop on a down database only fills the logs.
    let db = connect_when_ready(&config, Duration::from_secs(300), Duration::from_secs(5)).await?;
    // Before anything is read with the key or written with it: a key that is not the one that sealed
    // this database stops brain here, with nothing changed.
    match key_check::verify(&db, &config.cipher, config.accept_new_encryption_key).await? {
        key_check::Outcome::Replaced => tracing::warn!(
            "ACCEPT_NEW_ENCRYPTION_KEY: this ENCRYPTION_KEY is not the one that sealed the saved logins and \
             settings, which stay unreadable: connect each account again and save the settings again. \
             Remove the variable now"
        ),
        _ if config.accept_new_encryption_key => tracing::warn!(
            "ACCEPT_NEW_ENCRYPTION_KEY is set but the key matches: remove the variable, so a wrong key is \
             refused again"
        ),
        _ => {}
    }
    if config.review_login_password.is_none() {
        crate::http::handlers::review_login::revoke_apps(&db).await?;
    }
    if config.review_login_token.is_none() && config.review_login_password.is_none() {
        crate::http::handlers::review_login::close(&db).await?;
    }
    let on_railway = std::env::var_os("RAILWAY_ENVIRONMENT").is_some();
    for warning in config.warnings(on_railway) {
        tracing::warn!("{warning}");
    }
    publish::set_drain(config.publish_drain);
    let mut state = AppState::new(db, &config);
    // The apps saved in the admin console replace the environment's, so a connect works from the
    // first request. A failed read leaves the environment's in force; the scheduler tries again.
    if let Err(e) = state.connectors.provider_apps.load(&state.db).await {
        tracing::warn!(error = %e, "saved social apps not read at start");
    }
    if let Err(e) = state.settings.load(&state.db).await {
        tracing::warn!(error = %e, "saved settings not read at start");
    }
    // Mail is settled only now: the environment's, or what the admin console saved over it.
    if state.settings.mail_provider() == "none" {
        tracing::warn!(
            "no mail is set up, so sign-in links cannot be sent. Set MAIL_LOG=true to write them to this log \
             until you save a provider in Admin > Settings > Email, or set RESEND_API_KEY or SMTP_URL"
        );
    }
    // The DSN saved in the admin console, else the environment's (already running from `init`).
    if let Some((dsn, _)) = state.settings.error_tracking() {
        error_tracking::start(&dsn);
    }
    // A saved bucket replaces the environment's store. When it cannot be built the environment's
    // stays, and the log says so.
    if let Err(e) = state.use_saved_settings() {
        tracing::warn!(error = %e, "saved storage and site settings not used");
    }
    if let Err(e) = state.admins.load(&state.db).await {
        tracing::warn!(error = %e, "saved admins not read at start");
    }
    // The application first: it is what the rounds run in (`AppState::built`).
    let app = make(state.clone(), config.clone()).await?;
    kernel::run(state);
    let listener = listen(config.port).await?;
    let ip_source = if config.trust_proxy {
        "x-forwarded-for, then socket"
    } else {
        "socket"
    };
    tracing::info!(
        port = config.port,
        client_ip_source = ip_source,
        "listening"
    );
    serve(listener, app, shutdown(), config.publish_drain).await?;
    Ok(())
}

/// How long the last requests get once the listener is closed: nobody is answered meanwhile, and what
/// takes longer (an upload, a retry) is not begun while stopping (`http::reply::restarting`).
const LAST_REQUESTS: Duration = Duration::from_secs(20);

/// How long a connection made just before the stop has to send its request. Closed at once it would
/// get no answer.
const FIRST_REQUEST: Duration = Duration::from_millis(500);

/// Waits until `stopped` says so.
async fn told(stopped: &mut tokio::sync::watch::Receiver<bool>) {
    let _ = stopped.wait_for(|stopped| *stopped).await;
}

/// The listener until the stop: then it takes no more connections, and leaves them to its twin.
struct BeforeStop {
    listener: tokio::net::TcpListener,
    stopped: tokio::sync::watch::Receiver<bool>,
}

impl Listener for BeforeStop {
    type Io = tokio::net::TcpStream;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        tokio::select! {
            biased;
            () = told(&mut self.stopped) => std::future::pending().await,
            connection = Listener::accept(&mut self.listener) => connection,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

/// Answers on `listener` until `stopping` ends, then waits for what is in progress: posts and
/// requests, for `limit` at most, and the other sends. With one container brain's successor starts only
/// after this process is gone, so new connections are answered during that wait. Connections made
/// before it are closed after their request, as ever, so where the successor runs already the
/// platform's proxy has none left here to send new requests to.
/// What such a request may start is in AGENTS.md ("Shutdown").
pub async fn serve(
    listener: tokio::net::TcpListener,
    app: Router,
    stopping: impl std::future::Future<Output = ()>,
    limit: Duration,
) -> std::io::Result<()> {
    let app = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    // The same socket twice: closing the first leaves the port open, and nobody is refused between.
    let first = listener.into_std()?;
    let second = tokio::net::TcpListener::from_std(first.try_clone()?)?;
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let first = BeforeStop {
        listener: tokio::net::TcpListener::from_std(first)?,
        stopped: stopped.clone(),
    };

    // `tap_io` only because axum knows the peer's address of its own listeners alone.
    let before = axum::serve(first.tap_io(|_| {}), app.clone())
        .with_graceful_shutdown(async move {
            let mut stopped = stopped;
            told(&mut stopped).await;
            tokio::time::sleep(FIRST_REQUEST).await;
        })
        .into_future();
    let mut before = std::pin::pin!(before);
    tokio::select! {
        ended = &mut before => return ended,
        () = stopping => {}
    }
    let _ = stop.send(true);

    let (close, closed) = tokio::sync::oneshot::channel::<()>();
    let meanwhile = axum::serve(second, app)
        .with_graceful_shutdown(async {
            let _ = closed.await;
        })
        .into_future();
    let mut meanwhile = std::pin::pin!(meanwhile);
    let in_progress = async {
        let (requests, ..) = tokio::join!(
            tokio::time::timeout(limit, before),
            publish::drain(),
            // These need seconds, a video may need minutes.
            in_flight::drain(Duration::from_secs(60)),
            // Sign-in links are sent after their 202, and replies from the queue after theirs.
            mail::drain(Duration::from_secs(20)),
            reply_jobs::drain(Duration::from_secs(20)),
        );
        if requests.is_err() {
            tracing::warn!("stopped with requests still open");
        }
    };
    tokio::select! {
        ended = &mut meanwhile => return ended,
        () = in_progress => {}
    }
    drop(close);
    if tokio::time::timeout(LAST_REQUESTS, meanwhile)
        .await
        .is_err()
    {
        tracing::warn!("stopped with requests still open");
    }
    // What the requests answered meanwhile left: posts to hand back and mail.
    tokio::join!(
        publish::drain(),
        mail::drain(Duration::from_secs(20)),
        reply_jobs::drain(Duration::from_secs(20))
    );
    Ok(())
}

/// Ctrl-C locally, SIGTERM on Railway: from then on nothing new is claimed (`stop`), and `serve` waits
/// for what is in progress.
async fn shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut s) = signal(SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { () = ctrl_c => {}, () = term => {} }
    stop();
}

/// Claims no more posts, replies, runs or rounds in this process.
pub fn stop() {
    publish::stop();
    reply_jobs::stop();
    in_flight::stop();
}

/// What `brain-laravel --health` asks: this server's own `/health`, on the `PORT` it listens on
/// (8080 when unset). The image has neither curl nor wget, so a container's healthcheck runs this.
pub fn health_url() -> String {
    health_url_for(std::env::var("PORT").ok().as_deref())
}

fn health_url_for(port: Option<&str>) -> String {
    let port = port
        .and_then(|p| p.trim().parse::<u16>().ok())
        .unwrap_or(8080);
    format!("http://127.0.0.1:{port}/health")
}

/// Whether `url` answers with a success status within a few seconds. Never panics: a server that is
/// down, slow or not there at all is just `false`.
pub async fn healthy(url: &str) -> bool {
    let Ok(http) = reqwest::Client::builder()
        .timeout(Duration::from_secs(4))
        .build()
    else {
        return false;
    };
    matches!(http.get(url).send().await, Ok(res) if res.status().is_success())
}

/// `brain-laravel --health`: exit 0 when this server's `/health` is up, else 1. It reads no
/// configuration and opens no database, so it is safe to run every few seconds.
pub async fn health_check() -> ExitCode {
    if healthy(&health_url()).await {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A one-answer server on a free port: the status line it sends back for every request.
    async fn answering(status: &'static str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        crate::http::task::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let body = r#"{"status":"ok"}"#;
                let reply = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            }
        });
        format!("http://{addr}/health")
    }

    #[tokio::test]
    async fn a_server_that_says_ok_is_healthy() {
        assert!(healthy(&answering("200 OK").await).await);
    }

    #[tokio::test]
    async fn a_server_that_says_it_is_down_is_not() {
        assert!(!healthy(&answering("503 Service Unavailable").await).await);
        assert!(!healthy(&answering("404 Not Found").await).await);
    }

    #[tokio::test]
    async fn nothing_listening_is_not_healthy_and_does_not_panic() {
        let free = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        assert!(!healthy(&format!("http://127.0.0.1:{port}/health")).await);
    }

    #[test]
    fn the_address_asked_follows_port() {
        assert_eq!(health_url_for(Some("9191")), "http://127.0.0.1:9191/health");
        assert_eq!(
            health_url_for(Some(" 9191 ")),
            "http://127.0.0.1:9191/health"
        );
        assert_eq!(
            health_url_for(Some("not a port")),
            "http://127.0.0.1:8080/health"
        );
        assert_eq!(health_url_for(None), "http://127.0.0.1:8080/health");
    }
}
