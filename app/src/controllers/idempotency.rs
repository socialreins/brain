//! `Idempotency-Key` on API token writes, so a client that lost a response can retry, even days
//! later, without posting twice. A `POST`, `PUT`, `PATCH` or `DELETE` made with an API token and
//! the header (1 to 255 printable ASCII characters, else `422 invalid_idempotency_key`) runs once
//! per key and team; tokens of one team share keys. A repeat with the same method, path, body and
//! token set (a set token's set, or none for a whole-team token) gets the stored status and body
//! with `Idempotent-Replayed: true`, or `409 idempotency_in_progress` while the first still runs;
//! with anything else, `422 idempotency_key_reused`. 5xx and 429 answers are not stored, so a retry runs again; every
//! other answer is. A first run left unfinished for 10 minutes (a crash) is run again. Keys live
//! 30 days. A route whose answer carries a secret (`POST /api-tokens`, `PUT /team/webhook`)
//! ignores the header and is never stored, so neither a replay nor `GET /idempotency/{key}` can
//! hand a secret out. Sessions ignore the header. A request this layer answers itself counts once against
//! the token's rate limit, as the route would have. `GET /idempotency/{key}` answers what a key
//! stored, for a caller that lost the response.
use axum::{
    body::{to_bytes, Body},
    extract::{Path, Request, State},
    http::{header, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, FixedOffset};
use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, Value};
use serde::Serialize;
use socialreins_core::token;
use tracing::Instrument;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{
    api_tokens::{bearer_secret, find_live, limited, read_only_token, validates_only, Actor},
    auth::internal,
    waitlist::{error, Error},
};
use crate::{models::api_tokens, state::AppState};

/// The `Idempotency-Key` header, as every `/v1` write documents it.
pub const IDEMPOTENCY: &str = "With an API token: 1 to 255 printable ASCII characters. Sent again for 30 days, the same key replays the first answer (`Idempotent-Replayed: true`) when the method, path and request body are byte for byte the same (the raw bytes, not the parsed JSON: another key order or whitespace is a different body), else `422 idempotency_key_reused`; `409 idempotency_in_progress` while the first request still runs. The token's team shares keys, a set token's keys are its own set's. 5xx and 429 answers are not stored, so a retry runs again. A route whose answer carries a secret (`POST /api-tokens`, `PUT /team/webhook`) ignores the header and is never stored. Lost the response? `GET /idempotency/{key}` says what the key made";

/// How long a key and its response are kept.
pub const KEEP_DAYS: i64 = 30;
/// A first run older than this is taken as lost to a crash.
const ABANDONED_MINUTES: i32 = 10;
/// The largest `/v1` body limit; bodies are buffered to fingerprint them.
const MAX_BODY: usize = super::MAX_GROUP_BODY_BYTES;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// 1 to 255 printable ASCII characters.
fn valid_key(v: &[u8]) -> Option<&str> {
    let ok = (1..=255).contains(&v.len()) && v.iter().all(|b| (0x20..=0x7e).contains(b));
    ok.then(|| std::str::from_utf8(v).ok()).flatten()
}

/// The answer this layer gives itself, counted once against the token's limit.
async fn answer(app: &AppState, token: Uuid, res: Response) -> Response {
    match limited(app, token).await {
        Some(limited) => limited,
        None => res,
    }
}

/// Whether an answer is kept for replay: a 5xx or 429 means the work did not (fully) happen.
fn kept(status: StatusCode) -> bool {
    !status.is_server_error() && status != StatusCode::TOO_MANY_REQUESTS
}

/// Whether a route's answer may be stored for replay. Every route stores, except the ones whose
/// answer carries a secret or another one-time value: `POST /api-tokens` (the bearer secret),
/// `POST /review-links` (the link's token) and `PUT /team/webhook` (the signing secret, once). Passkey challenges live under `/auth`, outside
/// this layer. Stored, a secret would sit in `response_body` for 30 days, readable by every token
/// of the team through `GET /idempotency/{key}`.
fn stores(method: &Method, path: &str) -> bool {
    let path = path.strip_prefix("/v1").unwrap_or(path);
    !((method == Method::POST && (path == "/api-tokens" || path == "/review-links"))
        || (method == Method::PUT && path == "/team/webhook"))
}

/// The `/v1` middleware.
pub async fn layer(State(app): State<AppState>, req: Request, next: Next) -> Response {
    run(&app, req, move |req| async move { next.run(req).await }).await
}

/// The middleware itself, for a caller that has no `Next`: the Laravel front calls it around a
/// moved handler (`table::Route::call`), the old router through `layer`.
pub async fn run<F, Fut>(app: &AppState, req: Request, next: F) -> Response
where
    F: FnOnce(Request) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Response> + Send + 'static,
{
    // A route whose answer carries a secret is never stored: the key is ignored, as for a
    // session, so neither a replay nor `GET /idempotency/{key}` can hand a secret out.
    if !stores(req.method(), req.uri().path()) {
        return next(req).await;
    }
    // A validate-only create writes nothing, so it takes no key: nothing stored, nothing replayed.
    let writes = matches!(
        *req.method(),
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) && !validates_only(req.method(), req.uri());
    let headers = req.headers();
    let key = headers
        .get("idempotency-key")
        .map(|v| v.as_bytes().to_vec());
    let secret = headers
        .get(header::AUTHORIZATION)
        .and_then(bearer_secret)
        .map(str::to_owned);
    let (true, Some(key), Some(secret)) = (writes, key, secret) else {
        return next(req).await;
    };
    let token = match find_live(app, &secret).await {
        Ok(Some(t)) => t,
        // The route answers `401`.
        Ok(None) => return next(req).await,
        Err(e) => return internal(e, "idempotency token lookup"),
    };
    // A request answered here skips the route, so it counts against the limit here, once.
    if token.read_only {
        return answer(app, token.id, read_only_token()).await;
    }
    let Some(key) = valid_key(&key).map(str::to_owned) else {
        return answer(
            app,
            token.id,
            reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_idempotency_key"),
        )
        .await;
    };
    let (parts, body) = req.into_parts();
    let Ok(body) = to_bytes(body, MAX_BODY).await else {
        return answer(
            app,
            token.id,
            reply(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large"),
        )
        .await;
    };
    let method = parts.method.as_str().to_owned();
    let path = parts.uri.path().to_owned();
    let fingerprint = token::digest(&[method.as_bytes(), path.as_bytes(), &body].join(&b'\n'));
    let team = token.team_id;
    let claimed = match claim(app, &token, &key, &method, &path, &fingerprint).await {
        Ok(c) => c,
        Err(e) => return internal(e, "idempotency claim"),
    };
    if let Some(res) = claimed {
        return answer(app, token.id, res).await;
    }
    let req = Request::from_parts(parts, Body::from(body));
    // Spawned, so a client hanging up mid-request cannot cancel the run between its effect and
    // the stored response.
    let run = {
        let (app, key) = (app.clone(), key.clone());
        tokio::spawn(
            async move {
                let res = next(req).await;
                finish(&app, team, &key, res).await
            }
            .in_current_span(),
        )
    };
    match run.await {
        Ok(res) => res,
        Err(e) => {
            forget(app, team, &key).await;
            internal(e, "idempotent request")
        }
    }
}

/// Takes the key for this request: `None` when it is ours to run, else the answer (a replay,
/// `409` or `422`).
async fn claim(
    app: &AppState,
    token: &api_tokens::Model,
    key: &str,
    method: &str,
    path: &str,
    fingerprint: &str,
) -> Result<Option<Response>, DbErr> {
    let (team, set) = (token.team_id, token.social_set_id);
    // Twice at most: once more after removing an abandoned run.
    for _ in 0..2 {
        let insert = sql(
            "INSERT INTO idempotency_keys \
             (team_id, key, method, path, fingerprint, token_id, social_set_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
            vec![
                team.into(),
                key.into(),
                method.into(),
                path.into(),
                fingerprint.into(),
                token.id.into(),
                set.into(),
            ],
        );
        if app.db.execute_raw(insert).await?.rows_affected() == 1 {
            return Ok(None);
        }
        let found = sql(
            "SELECT fingerprint, social_set_id, status, response_status, response_body, content_type, \
             created_at < now() - make_interval(mins => $3) AS abandoned \
             FROM idempotency_keys WHERE team_id = $1 AND key = $2",
            vec![team.into(), key.into(), ABANDONED_MINUTES.into()],
        );
        // Gone since the insert (a 5xx or a purge): try again.
        let Some(row) = app.db.query_one_raw(found).await? else {
            continue;
        };
        // A set token never sees an answer given to another set (or to a whole-team token).
        if row.try_get::<String>("", "fingerprint")? != fingerprint
            || row.try_get::<Option<Uuid>>("", "social_set_id")? != set
        {
            let code = "idempotency_key_reused";
            return Ok(Some(reply(StatusCode::UNPROCESSABLE_ENTITY, code)));
        }
        if row.try_get::<String>("", "status")? == "done" {
            return Ok(Some(replay(
                row.try_get("", "response_status")?,
                row.try_get("", "response_body")?,
                row.try_get("", "content_type")?,
            )));
        }
        if !row.try_get::<bool>("", "abandoned")? {
            break;
        }
        let stale = sql(
            "DELETE FROM idempotency_keys WHERE team_id = $1 AND key = $2 \
             AND status = 'in_progress' AND created_at < now() - make_interval(mins => $3)",
            vec![team.into(), key.into(), ABANDONED_MINUTES.into()],
        );
        app.db.execute_raw(stale).await?;
    }
    let code = "idempotency_in_progress";
    Ok(Some(reply(StatusCode::CONFLICT, code)))
}

fn replay(status: i16, body: Option<Vec<u8>>, content_type: Option<String>) -> Response {
    let mut res = Response::new(Body::from(body.unwrap_or_default()));
    *res.status_mut() =
        StatusCode::from_u16(status as u16).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let headers = res.headers_mut();
    if let Some(ct) = content_type.and_then(|c| HeaderValue::from_str(&c).ok()) {
        headers.insert(header::CONTENT_TYPE, ct);
    }
    headers.insert("idempotent-replayed", HeaderValue::from_static("true"));
    res
}

/// Stores the route's answer for replay, or drops the key when the answer is not kept.
async fn finish(app: &AppState, team: Uuid, key: &str, res: Response) -> Response {
    if !kept(res.status()) {
        forget(app, team, key).await;
        return res;
    }
    let (parts, body) = res.into_parts();
    // Our own JSON answers, all small.
    let body = match to_bytes(body, usize::MAX).await {
        Ok(b) => b,
        Err(e) => {
            forget(app, team, key).await;
            return internal(e, "idempotent response body");
        }
    };
    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let done = sql(
        "UPDATE idempotency_keys SET status = 'done', response_status = $3, \
         response_body = $4, content_type = $5 WHERE team_id = $1 AND key = $2",
        vec![
            team.into(),
            key.into(),
            (parts.status.as_u16() as i16).into(),
            body.to_vec().into(),
            content_type.into(),
        ],
    );
    // Not saved: the key stays in progress, so a retry gets `409` until it is abandoned.
    if let Err(e) = app.db.execute_raw(done).await {
        tracing::error!(error = %e, "idempotency response not saved");
    }
    Response::from_parts(parts, Body::from(body))
}

/// Drops the key, so a retry runs again. Logged, not answered: a key left behind is taken as
/// abandoned after 10 minutes.
async fn forget(app: &AppState, team: Uuid, key: &str) {
    let gone = sql(
        "DELETE FROM idempotency_keys WHERE team_id = $1 AND key = $2",
        vec![team.into(), key.into()],
    );
    if let Err(e) = app.db.execute_raw(gone).await {
        tracing::warn!(error = %e, "idempotency key not dropped");
    }
}

/// What an `Idempotency-Key` stored.
#[derive(Serialize, ToSchema)]
pub struct Record {
    pub key: String,
    pub method: String,
    /// Relative to the `/v1` server URL, e.g. `/posts`.
    pub path: String,
    /// `done` once the answer is stored; `in_progress` while the first request runs (or was lost
    /// to a crash, which a retry with the same key then runs again after 10 minutes).
    pub status: String,
    /// The stored HTTP status; `null` while `in_progress`.
    pub response_status: Option<u16>,
    /// The stored JSON body, e.g. the created post or post group with its ids; `null` while
    /// `in_progress`, or when the answer had no JSON body (a `204`).
    #[schema(value_type = Option<Object>)]
    pub response_body: Option<serde_json::Value>,
    pub created_at: DateTime<FixedOffset>,
    /// When the key is forgotten, 30 days after `created_at`.
    pub expires_at: DateTime<FixedOffset>,
}

/// What `Idempotency-Key` `key` made, for a caller that lost the response (even days later,
/// within the 30 days keys are kept): the stored status and body of the first request, which
/// holds the id of the post or post group it created. URL-encode the key. Keys are scoped as
/// when sending them: the token's team, and a set token only sees its own set's keys (a
/// whole-team token, only keys made without a set). `404` for an unknown, expired or other
/// scope's key, and for a key whose first request answered 5xx or 429 (those are not stored:
/// send the request again with the same key).
#[utoipa::path(get, path = "/idempotency/{key}", tag = "idempotency",
    security(("session" = []), ("api_token" = [])), params(("key" = String, Path)),
    responses((status = 200, body = Record), (status = 401, body = Error),
        (status = 404, body = Error)))]
async fn lookup(State(app): State<AppState>, a: Actor, Path(key): Path<String>) -> Response {
    let found = app
        .db
        .query_one_raw(sql(
            "SELECT key, method, path, status, response_status, response_body, created_at, \
             created_at + make_interval(days => $4) AS expires_at FROM idempotency_keys \
             WHERE team_id = $1 AND key = $2 AND social_set_id IS NOT DISTINCT FROM $3 \
             AND created_at > now() - make_interval(days => $4)",
            vec![
                a.team.id.into(),
                key.into(),
                a.set_id().into(),
                (KEEP_DAYS as i32).into(),
            ],
        ))
        .await;
    let row = match found {
        Ok(Some(r)) => r,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "idempotency lookup"),
    };
    let record = || -> Result<Record, DbErr> {
        let status: Option<i16> = row.try_get("", "response_status")?;
        let body: Option<Vec<u8>> = row.try_get("", "response_body")?;
        Ok(Record {
            key: row.try_get("", "key")?,
            method: row.try_get("", "method")?,
            path: row.try_get("", "path")?,
            status: row.try_get("", "status")?,
            response_status: status.and_then(|s| u16::try_from(s).ok()),
            response_body: body.and_then(|b| serde_json::from_slice(&b).ok()),
            created_at: row.try_get("", "created_at")?,
            expires_at: row.try_get("", "expires_at")?,
        })
    };
    match record() {
        Ok(r) => Json(r).into_response(),
        Err(e) => internal(e, "idempotency lookup"),
    }
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(lookup))
}

/// The purge of keys older than `KEEP_DAYS`, run hourly by `scheduler`.
pub fn purge_sql() -> String {
    format!("DELETE FROM idempotency_keys WHERE created_at < now() - interval '{KEEP_DAYS} days'")
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{Route, V1};
    vec![Route::get("/v1/idempotency/{key}", V1, lookup)]
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;

    #[test]
    fn keys_are_1_to_255_printable_ascii() {
        assert_eq!(super::valid_key(b"a"), Some("a"));
        assert!(super::valid_key(&[b'k'; 255]).is_some());
        assert!(super::valid_key(b"order 42/~").is_some());
        for bad in [&b""[..], &[b'k'; 256], b"tab\there", "caf\u{e9}".as_bytes()] {
            assert_eq!(super::valid_key(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn server_errors_and_rate_limits_are_not_kept() {
        for s in [200, 201, 204, 400, 404, 409, 422] {
            assert!(super::kept(StatusCode::from_u16(s).unwrap()), "{s}");
        }
        for s in [429, 500, 502, 503] {
            assert!(!super::kept(StatusCode::from_u16(s).unwrap()), "{s}");
        }
    }

    #[test]
    fn secret_answers_are_never_stored() {
        use axum::http::Method;
        let stores =
            |m: &str, p: &str| super::stores(&Method::from_bytes(m.as_bytes()).unwrap(), p);
        assert!(!stores("POST", "/v1/api-tokens"));
        assert!(!stores("PUT", "/v1/team/webhook"));
        // Only the creates: the rest of those controllers is stored as usual.
        assert!(stores("GET", "/v1/api-tokens"));
        assert!(stores("DELETE", "/v1/api-tokens/7"));
        assert!(stores("DELETE", "/v1/team/webhook"));
        assert!(stores("POST", "/v1/posts"));
        assert!(stores("PATCH", "/v1/media-library/7"));
        assert!(stores("POST", "/v1/snippets"));
    }
}
