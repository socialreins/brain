//! The reply queue: a reply from the web app is saved as a `reply_jobs` row and answered at
//! once (`POST /inbox-items/{id}/reply-jobs`), then sent here, in the background, by the same
//! code the reply route runs (`reply_now`). The worker never sends a reply twice: a job is
//! claimed from `queued` to `sending` in one statement, and one that is cut off while sending
//! (a restart, a crash) becomes `unsure`, never `queued` again. A job nobody picked up (the
//! instance went away before its task started) is picked up by the sweep.
use std::{
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};

use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement};
use axum::body::to_bytes;
use uuid::Uuid;

use crate::{
    http::{handlers::inbox::reply_now, resources::inbox::ReplyInput},
    state::AppState,
};

/// A job `sending` for longer than this was cut off: its reply may be up.
const SENDING_MINUTES: i32 = 10;
/// A `queued` job older than this has no task behind it: the sweep runs it.
const QUEUED_SECONDS: i32 = 45;
/// Finished jobs are kept this long, then deleted.
const KEEP_DAYS: i32 = 7;
/// Jobs one sweep picks up.
const BATCH: i64 = 20;

/// Sends in progress in this process, and whether shutdown has started: a stopped process
/// claims no new job (it stays `queued` for the next instance's sweep), and `drain` waits for
/// the ones sending, so a deploy does not cut a reply off and leave it `unsure`.
static SENDING: AtomicUsize = AtomicUsize::new(0);
static STOPPED: AtomicBool = AtomicBool::new(false);

struct Sending;

impl Sending {
    fn begin() -> Self {
        SENDING.fetch_add(1, Ordering::SeqCst);
        Sending
    }
}

impl Drop for Sending {
    fn drop(&mut self) {
        SENDING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Stops claiming jobs. Called when shutdown starts.
pub fn stop() {
    STOPPED.store(true, Ordering::SeqCst);
}

/// Waits until no send is in progress here, at most `limit`.
pub async fn drain(limit: Duration) {
    let end = tokio::time::Instant::now() + limit;
    while SENDING.load(Ordering::SeqCst) > 0 && tokio::time::Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn stmt(sql: &str, values: impl IntoIterator<Item = crate::database::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// Runs the job in its own task.
pub fn start(app: &AppState, id: Uuid) {
    let app = app.clone();
    crate::http::task::spawn(async move {
        if let Err(e) = run(&app, id).await {
            tracing::error!(error = %e, job = %id, "reply job failed to run");
        }
    });
}

/// What a finished job says: its state and, when nothing is known to have gone out, why.
struct Outcome {
    state: &'static str,
    status: Option<i32>,
    error: Option<String>,
    message: Option<String>,
}

async fn run(app: &AppState, id: Uuid) -> Result<(), DbErr> {
    if STOPPED.load(Ordering::SeqCst) {
        return Ok(());
    }
    // Counted before the claim, so a drain that starts now waits for this one.
    let _sending = Sending::begin();
    let claim = stmt(
        "UPDATE reply_jobs SET state = 'sending', started_at = now() \
         WHERE id = $1 AND state = 'queued' \
         RETURNING team_id, inbox_item_id, user_id, CAST(input AS text) AS input",
        [id.into()],
    );
    let Some(row) = app.db.query_one_raw(claim).await? else {
        // Another instance has it, or it is done.
        return Ok(());
    };
    let team: Uuid = row.try_get("", "team_id")?;
    let item: Uuid = row.try_get("", "inbox_item_id")?;
    let user: Option<Uuid> = row.try_get("", "user_id")?;
    let input: String = row.try_get("", "input")?;
    let outcome = match (user, serde_json::from_str::<ReplyInput>(&input)) {
        (Some(user), Ok(input)) => {
            answer(reply_now(app, team, (user, true), item, input).await).await
        }
        _ => Outcome {
            state: "failed",
            status: Some(422),
            error: Some("not_repliable".into()),
            message: None,
        },
    };
    let done = stmt(
        "UPDATE reply_jobs SET state = $2, status = $3, error = $4, message = $5, \
         finished_at = now() WHERE id = $1",
        [
            id.into(),
            outcome.state.into(),
            outcome.status.into(),
            outcome.error.into(),
            outcome.message.into(),
        ],
    );
    app.db.execute_raw(done).await.map(|_| ())
}

/// The reply route's answer, as a job's outcome: `201` is sent, a `5xx` is unsure (the send may
/// have gone out before whatever broke), so is a refusal whose `error` is one that may have
/// posted (`bluesky::MAY_HAVE_SENT`, kept with its words), any other is a refusal and says what
/// the route said.
async fn answer(res: axum::response::Response) -> Outcome {
    let status = res.status();
    let body = to_bytes(res.into_body(), 64 * 1024)
        .await
        .unwrap_or_default();
    let said: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    let text = |k: &str| said[k].as_str().map(str::to_owned);
    if status.is_success() {
        return Outcome {
            state: "sent",
            status: None,
            error: None,
            message: None,
        };
    }
    let error = text("error");
    let may_have_sent = error
        .as_deref()
        .is_some_and(|e| crate::services::connectors::bluesky::MAY_HAVE_SENT.contains(&e));
    Outcome {
        state: if status.is_server_error() || may_have_sent {
            "unsure"
        } else {
            "failed"
        },
        status: Some(i32::from(status.as_u16())),
        error,
        message: text("message"),
    }
}

/// One pass: runs jobs nobody picked up, marks cut-off sends `unsure`, deletes old ones.
pub async fn sweep(app: &AppState) -> Result<(), DbErr> {
    let cut = stmt(
        "UPDATE reply_jobs SET state = 'unsure', finished_at = now(), \
         message = 'The send was cut off, so the reply may have gone out. Check the conversation before sending again.' \
         WHERE state = 'sending' AND started_at < now() - make_interval(mins => $1)",
        [SENDING_MINUTES.into()],
    );
    app.db.execute_raw(cut).await?;
    let waiting = stmt(
        "SELECT id FROM reply_jobs WHERE state = 'queued' \
         AND created_at < now() - make_interval(secs => $1) ORDER BY created_at LIMIT $2",
        [QUEUED_SECONDS.into(), BATCH.into()],
    );
    for row in app.db.query_all_raw(waiting).await? {
        start(app, row.try_get("", "id")?);
    }
    let old = stmt(
        "DELETE FROM reply_jobs WHERE finished_at < now() - make_interval(days => $1)",
        [KEEP_DAYS.into()],
    );
    app.db.execute_raw(old).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::StatusCode, response::IntoResponse, Json};
    use serde_json::json;

    async fn ended(status: StatusCode, error: &str) -> Outcome {
        let body = json!({"error": error, "message": "words"});
        answer((status, Json(body)).into_response()).await
    }

    #[tokio::test]
    async fn an_outcome_that_may_have_been_posted_is_unsure_and_every_refusal_is_failed() {
        // Threads gave no clear answer: the reply may be up, and the words are kept.
        let o = ended(StatusCode::UNPROCESSABLE_ENTITY, "threads_unsure").await;
        assert_eq!((o.state, o.status), ("unsure", Some(422)));
        assert_eq!(o.error.as_deref(), Some("threads_unsure"));
        assert_eq!(o.message.as_deref(), Some("words"));
        // So may one on any other network that answered with a server error, or not at all.
        let o = ended(StatusCode::UNPROCESSABLE_ENTITY, "send_unsure").await;
        assert_eq!((o.state, o.status), ("unsure", Some(422)));
        // A 5xx is unsure too, as before.
        let o = ended(StatusCode::INTERNAL_SERVER_ERROR, "internal").await;
        assert_eq!(o.state, "unsure");
        // Every other refusal stays failed.
        for error in [
            "bluesky_refused",
            "bluesky_unreachable",
            "meta_failed",
            "meta_denied",
            "threads_failed",
            "threads_reconnect_required",
            "x_failed",
            "invalid_text",
        ] {
            let o = ended(StatusCode::UNPROCESSABLE_ENTITY, error).await;
            assert_eq!(o.state, "failed", "{error}");
        }
        let o = ended(StatusCode::TOO_MANY_REQUESTS, "rate_limited").await;
        assert_eq!(o.state, "failed");
    }

    #[tokio::test]
    async fn drain_waits_for_a_send_in_progress_and_gives_up_after_its_limit() {
        let guard = Sending::begin();
        let start = tokio::time::Instant::now();
        drain(Duration::from_millis(300)).await;
        assert!(start.elapsed() >= Duration::from_millis(300));
        let waiting = crate::http::task::spawn(drain(Duration::from_secs(5)));
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(guard);
        let start = tokio::time::Instant::now();
        waiting.await.unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
