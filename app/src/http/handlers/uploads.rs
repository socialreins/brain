//! `POST /v1/uploads`: a file from the user's device for a post's media. The body is the raw
//! file, streamed into the media store (`Media::put_stream`), never held whole; its type comes
//! from its first bytes, not from any header. The answer's `url` goes in a post's `media` (or
//! a thread part's, or `cover`) like any link: saving a post checks that each upload link is the
//! team's, and publishing copies the file inside the store instead of downloading it. The link
//! also serves the file (`GET /media/{name}`) for the composer's preview. An upload lives a day,
//! then as long as a post of the team that may still publish names it: one not published yet,
//! or published with a failed target to retry (`media::sweep`). Uploads belong to the team, not
//! a set, so a set-scoped token is `403 team_token_required`.
//!
//! The web app sends a larger file in parts, since hosting platforms cut a request after some
//! minutes: `start` keeps the room and gives an id, `part` stores one part as a file of its own
//! (so it may come twice, in any order, to any instance on the same store, and outlives a
//! restart), `finish` reads the parts in order into `put_stream` like any body, and `cancel`
//! lets go. One that gets no part for `media::PARTS_IDLE` is taken for left.
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, TransactionTrait};
use axum::{
    body::Body,
    extract::Path,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures_util::{Stream, StreamExt, TryStreamExt};
use object_store::ObjectStoreExt;
use uuid::Uuid;

use crate::http::extract::State;
use crate::http::handlers::api_tokens::{refuses_set_token, Actor};
use crate::http::handlers::auth::internal;
use crate::http::handlers::library::lock;
use crate::http::handlers::waitlist::error;
use crate::http::resources::uploads::Upload;
use crate::http::resources::waitlist::Error;
use crate::services::media::{sniff, Fail, Media, Stored, MAX_STILL_BYTES, PARTS_IDLE};
use crate::state::AppState;

/// Most uploads a team keeps at once.
pub const MAX_UPLOADS: i64 = 200;
/// Most bytes of uploads a team may be given, `TEAM_STORAGE_BYTES` and a team's own budget alike:
/// 1 TiB. A budget of 0 is unlimited, and a bigger one would only hide a typo.
pub const MAX_STORAGE_BYTES: i64 = 1 << 40;
/// Most uploads of a team in progress at once.
pub const MAX_IN_PROGRESS: i64 = 3;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

/// The team's upload budget is spent: `413` with the numbers the composer shows.
fn storage_full(used: i64, budget: i64) -> Response {
    (
        StatusCode::PAYLOAD_TOO_LARGE,
        Json(serde_json::json!({"error": "storage_limit", "used": used, "budget": budget})),
    )
        .into_response()
}

fn sql(sql: &str, values: Vec<crate::database::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// The team's uploads: how many, their bytes (an upload in progress counts the room
/// kept for it), and how many are in progress.
async fn usage(db: &impl ConnectionTrait, team: Uuid) -> Result<(i64, i64, i64), DbErr> {
    let stmt = sql(
        "SELECT count(*) AS n, coalesce(sum(size), 0)::bigint AS bytes, \
         count(*) FILTER (WHERE pending) AS busy FROM media_uploads WHERE team_id = $1",
        vec![team.into()],
    );
    match db.query_one_raw(stmt).await? {
        Some(r) => Ok((
            r.try_get("", "n")?,
            r.try_get("", "bytes")?,
            r.try_get("", "busy")?,
        )),
        None => Ok((0, 0, 0)),
    }
}

/// The team's upload budget in bytes: its own `storage_budget_bytes` when an admin set one, else
/// `default` (`TEAM_STORAGE_BYTES`). 0 is unlimited. Read inside the upload's transaction, so an
/// admin's change is seen by the next upload and never half of one.
async fn team_budget(db: &impl ConnectionTrait, team: Uuid, default: i64) -> Result<i64, DbErr> {
    let stmt = sql(
        "SELECT coalesce(storage_budget_bytes, $2::bigint) AS budget FROM teams WHERE id = $1",
        vec![team.into(), default.into()],
    );
    match db.query_one_raw(stmt).await? {
        Some(r) => r.try_get("", "budget"),
        // The team went away under the request; the upload's insert fails on its foreign key.
        None => Ok(default),
    }
}

/// An upload's `pending` row, deleted with its file unless the upload finished: on an error,
/// or when the client goes away and the request is dropped.
struct Pending {
    app: AppState,
    id: Uuid,
    done: bool,
}

impl Pending {
    /// Deletes the row and the file now.
    async fn clear(mut self) {
        // Spawned, so it finishes even if the request is dropped while it runs.
        let (app, id) = (self.app.clone(), self.id);
        let cleared = crate::http::task::spawn(async move { release_pending(&app, id).await });
        self.done = true;
        let _ = cleared.await;
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.done {
            let (app, id) = (self.app.clone(), self.id);
            crate::http::task::spawn(async move { release_pending(&app, id).await });
        }
    }
}

/// Deletes upload `id` while it is still `pending`, then its file and its parts; one that finished
/// meanwhile (its last `UPDATE` committed) keeps both. A partial file is the multipart upload's to abort,
/// and the sweep's after `UPLOAD_TEMP_AGE`.
pub async fn release_pending(app: &AppState, id: Uuid) {
    let stmt = sql(
        "DELETE FROM media_uploads WHERE id = $1 AND pending RETURNING storage_key, \
         CASE WHEN parts_at IS NULL THEN 0 ELSE size END AS parts",
        vec![id.into()],
    );
    match app.db.query_one_raw(stmt).await {
        Ok(Some(row)) => {
            if let Ok(key) = row.try_get::<String>("", "storage_key") {
                let _ = app.media.store.delete(&key.as_str().into()).await;
                delete_parts(&app.media, &key, row.try_get("", "parts").unwrap_or(0)).await;
            }
        }
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %e, upload = %id, "pending upload not cleared"),
    }
}

/// Uploads a file (the raw request body) for a post's media: a JPEG, PNG, WebP or GIF image or
/// a PDF up to 100 MB, or an MP4 or MOV video up to `MEDIA_MAX_BYTES`, told by its bytes. Any
/// member, and any whole-team token that may write (`403 team_token_required` for a set token).
/// `422 media_type_not_supported` for another type (or an
/// empty body), `413 media_too_large` over the size, `409 too_many_uploads` when the team keeps
/// 200 uploads, `413 storage_limit` when the file would pass the team's upload budget
/// (`used` and `budget`, in bytes, counting an upload in progress by its `Content-Length`, or by
/// `MEDIA_MAX_BYTES` without one, until it is in), `400 upload_interrupted` for a body that breaks
/// off or is longer than its `Content-Length`, `429 uploads_in_progress` while 3 of the team's
/// uploads are running, `429 rate_limited` past 60 a minute. `402 plan_limit` with billing on and no live plan. Each
/// platform's own media rules apply when a post is saved. Not idempotent: an `Idempotency-Key`
/// on a body over 64 KiB is `413`.
#[utoipa::path(post, path = "/uploads", tag = "posts",
    security(("session" = []), ("api_token" = [])),
    request_body(content = Vec<u8>, content_type = "application/octet-stream"),
    responses((status = 201, body = Upload), (status = 401, body = Error),
        (status = 402, body = Error), (status = 403, body = Error), (status = 409, body = Error),
        (status = 413, body = Error), (status = 422, body = Error), (status = 429, body = Error),
        (status = 503, body = Error)))]
pub async fn create(
    State(app): State<AppState>,
    a: Actor,
    headers: HeaderMap,
    body: Body,
) -> Response {
    // It may need minutes this process no longer has. The routes of an upload in parts are short and
    // may be asked again, so they are served until the end.
    if let Some(res) = crate::http::reply::restarting() {
        return res;
    }
    // Held in the quota until the file is in, so parallel uploads cannot all stream to disk.
    // What the request says it carries, and never less than comes in (`stream` cuts it off there);
    // without a length, the most a file may take.
    let most = app.media.max_bytes.max(MAX_STILL_BYTES) as i64;
    let said = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<i64>().ok())
        .filter(|n| *n >= 0);
    let reserve = said.map_or(most, |n| n.min(most));
    let (mut pending, key) = match begin(&app, &a, reserve, false).await {
        Ok(begun) => begun,
        Err(res) => return res,
    };
    let mut left = said.unwrap_or(i64::MAX);
    // A body longer than it said breaks off there, since only that much room was kept for it.
    let body = body.into_data_stream().map(move |chunk| {
        let chunk = chunk.map_err(|_| ())?;
        left -= chunk.len() as i64;
        (left >= 0).then_some(chunk).ok_or(())
    });
    let res = stream(&app, pending.id, key, body).await;
    if res.status() == StatusCode::CREATED {
        pending.done = true;
    } else {
        pending.clear().await;
    }
    res
}

/// The checks before an upload, and `reserve` bytes of the team's room held for it: its `pending`
/// row and its key. `parts` marks one that comes in parts.
#[allow(clippy::result_large_err)] // the answer itself, used once
async fn begin(
    app: &AppState,
    a: &Actor,
    reserve: i64,
    parts: bool,
) -> Result<(Pending, String), Response> {
    if let Some(res) = refuses_set_token(a) {
        return Err(res);
    }
    if let Some(res) = crate::modules::billing::handlers::needs_plan(app, a.team.id).await {
        return Err(res);
    }
    if !app.limiters.upload.hit(&app.db, a.team.id).await {
        return Err(reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    let id = Uuid::now_v7();
    // Made here from ids only, so no part of the request reaches the path.
    let key = format!("uploads/{}/{id}", a.team.id);
    // Before the reservation commits, so a request dropped during the commit still clears it.
    let mut pending = Pending {
        app: app.clone(),
        id,
        done: false,
    };
    let reserved = async {
        let txn = app.db.begin().await?;
        // The team's advisory lock covers the check and the insert: two uploads at once cannot
        // both read the room left, so the budget holds against parallel uploads.
        lock(&txn, "uploads", a.team.id).await?;
        // Uploads in parts whose page went away; one that got a part meanwhile no longer matches.
        let stmt = format!(
            "DELETE FROM media_uploads WHERE team_id = $1 AND pending AND {PARTS_IDLE} \
             RETURNING storage_key, size"
        );
        let left = txn
            .query_all_raw(sql(&stmt, vec![a.team.id.into()]))
            .await?;
        let (n, bytes, busy) = usage(&txn, a.team.id).await?;
        if busy >= MAX_IN_PROGRESS {
            return Ok(Err(reply(
                StatusCode::TOO_MANY_REQUESTS,
                "uploads_in_progress",
            )));
        }
        if n >= MAX_UPLOADS {
            return Ok(Err(reply(StatusCode::CONFLICT, "too_many_uploads")));
        }
        let default = app.settings.team_storage_bytes(app.site.team_storage_bytes);
        let budget = team_budget(&txn, a.team.id, default).await?;
        if budget > 0 && bytes.saturating_add(reserve) > budget {
            return Ok(Err(storage_full(bytes, budget)));
        }
        txn.execute_raw(sql(
            "INSERT INTO media_uploads (id, team_id, storage_key, url, content_type, size, \
             pending, created_by, parts_at) VALUES ($1, $2, $3, '', '', $4, true, $5, \
             CASE WHEN $6 THEN now() END)",
            vec![
                id.into(),
                a.team.id.into(),
                key.clone().into(),
                reserve.into(),
                a.user_id.into(),
                parts.into(),
            ],
        ))
        .await?;
        txn.commit().await?;
        // Only now are their rows gone. The answer does not wait; what stays is the sweep's.
        if !left.is_empty() {
            let media = app.media.clone();
            crate::http::task::spawn(async move {
                for row in left {
                    let key = row.try_get::<String>("", "storage_key");
                    if let (Ok(key), Ok(size)) = (key, row.try_get("", "size")) {
                        delete_parts(&media, &key, size).await;
                    }
                }
            });
        }
        Ok::<_, DbErr>(Ok(()))
    };
    match reserved.await {
        Ok(Ok(())) => Ok((pending, key)),
        Ok(Err(res)) => {
            pending.done = true;
            Err(res)
        }
        Err(e) => {
            pending.clear().await;
            Err(internal(e, "upload reserve"))
        }
    }
}

/// Streams the file into the store and marks its row done: the `201`, or the error.
async fn stream<S, E>(app: &AppState, id: Uuid, key: String, body: S) -> Response
where
    S: Stream<Item = Result<bytes::Bytes, E>> + Unpin,
{
    let (content_type, size) = match app.media.put_stream(&key, body).await {
        Ok(stored) => stored,
        Err(Fail::Unsupported) => {
            return reply(StatusCode::UNPROCESSABLE_ENTITY, "media_type_not_supported")
        }
        Err(Fail::TooLarge | Fail::TooLargeStill) => {
            return reply(StatusCode::PAYLOAD_TOO_LARGE, "media_too_large")
        }
        Err(Fail::Stalled | Fail::Unreachable) => {
            return reply(StatusCode::BAD_REQUEST, "upload_interrupted")
        }
        Err(fail) => {
            tracing::warn!(?fail, "upload store failed");
            return reply(StatusCode::INTERNAL_SERVER_ERROR, "internal");
        }
    };
    let file = Stored {
        key,
        content_type: content_type.into(),
        size: size as i64,
        remote: None,
    };
    let Some(url) = app.media.upload_link(&file) else {
        return reply(StatusCode::INTERNAL_SERVER_ERROR, "internal");
    };
    let done = app
        .db
        .execute_raw(sql(
            "UPDATE media_uploads SET url = $2, content_type = $3, size = $4, pending = false \
             WHERE id = $1 AND pending",
            vec![
                id.into(),
                url.clone().into(),
                content_type.into(),
                file.size.into(),
            ],
        ))
        .await;
    match done {
        Ok(r) if r.rows_affected() == 1 => {
            let body = Upload {
                id,
                url,
                content_type: content_type.into(),
                size: file.size,
            };
            (StatusCode::CREATED, Json(body)).into_response()
        }
        // Swept as lost while it streamed.
        Ok(_) => reply(StatusCode::BAD_REQUEST, "upload_interrupted"),
        Err(e) => internal(e, "upload insert"),
    }
}

/// Bytes of a part; the last one has the rest. A minute at 1 Mbit/s.
const PART: i64 = 8 << 20;
/// Parts of a team held in memory at once, in this process.
const PARTS_AT_ONCE: usize = 6;
/// Teams sending parts now, and how many; and the uploads being finished, one place each.
static SENDING: Mutex<Vec<(Uuid, usize)>> = Mutex::new(Vec::new());

/// One of a team's places for a part, or an upload's only one for its `finish`. Free again when it
/// is dropped, with the request too.
struct Place(Uuid);

impl Place {
    fn take(id: Uuid, most: usize) -> Option<Self> {
        let mut sending = SENDING.lock().unwrap_or_else(|e| e.into_inner());
        match sending.iter_mut().find(|(t, _)| *t == id) {
            Some((_, n)) if *n >= most => return None,
            Some((_, n)) => *n += 1,
            None => sending.push((id, 1)),
        }
        Some(Self(id))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut sending = SENDING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, n)) = sending.iter_mut().find(|(t, _)| *t == self.0) {
            *n -= 1;
        }
        sending.retain(|(_, n)| *n > 0);
    }
}

/// How many parts a file of `size` bytes has.
fn parts_of(size: i64) -> i64 {
    (size + PART - 1) / PART
}

fn part_key(key: &str, n: i64) -> object_store::path::Path {
    format!("{key}.p{n}").into()
}

pub async fn delete_parts(media: &Media, key: &str, size: i64) {
    futures_util::stream::iter(0..parts_of(size))
        .for_each_concurrent(8, |n| async move {
            let _ = media.store.delete(&part_key(key, n)).await;
        })
        .await;
}

/// The key and size of the upload in parts `id`, noting that its page is still there; `None`
/// when it is not open, or not this person's in this team.
#[allow(clippy::result_large_err)] // the answer itself, used once
async fn open(app: &AppState, a: &Actor, id: Uuid) -> Result<Option<(String, i64)>, Response> {
    let stmt = sql(
        "UPDATE media_uploads SET parts_at = now() WHERE id = $1 AND team_id = $2 \
         AND created_by IS NOT DISTINCT FROM $3 AND pending AND parts_at IS NOT NULL \
         RETURNING storage_key, size",
        vec![id.into(), a.team.id.into(), a.user_id.into()],
    );
    let row = app.db.query_one_raw(stmt).await;
    row.and_then(|r| {
        r.map(|r| Ok((r.try_get("", "storage_key")?, r.try_get("", "size")?)))
            .transpose()
    })
    .map_err(|e| internal(e, "upload in parts"))
}

/// What the web app says of a file it sends in parts.
#[derive(serde::Deserialize)]
pub struct Start {
    size: i64,
}

/// `POST /v1/uploads/parts`: opens an upload in parts of a file of `size` bytes. The checks, the
/// room and the answers of `create`; `201 {"id","part_size"}`.
pub async fn start(
    State(app): State<AppState>,
    a: Actor,
    super::auth::Body(Start { size }): super::auth::Body<Start>,
) -> Response {
    if size < 1 {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "media_type_not_supported");
    }
    if size > app.media.max_bytes.max(MAX_STILL_BYTES) as i64 {
        return reply(StatusCode::PAYLOAD_TOO_LARGE, "media_too_large");
    }
    match begin(&app, &a, size, true).await {
        Ok((mut pending, _)) => {
            pending.done = true;
            let body = serde_json::json!({"id": pending.id, "part_size": PART});
            (StatusCode::CREATED, Json(body)).into_response()
        }
        Err(res) => res,
    }
}

/// `PUT /v1/uploads/{id}/parts/{n}`: part `n` (from 0), whole. Sent again it replaces itself. The
/// first one tells the type, so a file brain does not take is refused before the rest is sent.
pub async fn part(
    State(app): State<AppState>,
    a: Actor,
    Path((id, n)): Path<(Uuid, i64)>,
    body: Body,
) -> Response {
    let gone = || reply(StatusCode::NOT_FOUND, "not_found");
    let (key, size) = match open(&app, &a, id).await {
        Ok(Some(open)) => open,
        Ok(None) => return gone(),
        Err(res) => return res,
    };
    if !(0..parts_of(size)).contains(&n) {
        return gone();
    }
    let Some(_place) = Place::take(a.team.id, PARTS_AT_ONCE) else {
        return reply(StatusCode::TOO_MANY_REQUESTS, "uploads_in_progress");
    };
    let want = PART.min(size - n * PART) as usize;
    let Ok(bytes) = app.media.whole(body.into_data_stream(), want).await else {
        return reply(StatusCode::BAD_REQUEST, "upload_interrupted");
    };
    if n == 0 {
        let refused = match sniff(&bytes) {
            None => Some((StatusCode::UNPROCESSABLE_ENTITY, "media_type_not_supported")),
            Some(t) => {
                let video = t.starts_with("video/");
                let cap = if video {
                    app.media.max_bytes
                } else {
                    MAX_STILL_BYTES
                };
                (size > cap as i64).then_some((StatusCode::PAYLOAD_TOO_LARGE, "media_too_large"))
            }
        };
        if let Some((status, code)) = refused {
            release_pending(&app, id).await;
            return reply(status, code);
        }
    }
    let to = part_key(&key, n);
    if let Err(e) = app.media.store.put(&to, bytes.into()).await {
        tracing::warn!(error = %e, "upload part store failed");
        return reply(StatusCode::INTERNAL_SERVER_ERROR, "internal");
    }
    match open(&app, &a, id).await {
        Ok(Some(_)) => StatusCode::NO_CONTENT.into_response(),
        // Cancelled, or finished by another request, while the part came in.
        Ok(None) => {
            let _ = app.media.store.delete(&to).await;
            gone()
        }
        Err(res) => res,
    }
}

/// `POST /v1/uploads/{id}/finish`: makes the file of its parts and answers as `create` does.
/// Asked again it answers the same, and `429 uploads_in_progress` while it runs: each one reads and
/// writes the whole file. `400 upload_interrupted` when a part is missing (another instance's disk
/// has it, say): never a file with a hole. `500` when the store fails, so it can be asked again.
pub async fn finish(State(app): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> Response {
    let (key, size) = match open(&app, &a, id).await {
        Ok(Some(open)) => open,
        Ok(None) => return finished(&app, &a, id).await,
        Err(res) => return res,
    };
    let Some(_place) = Place::take(id, 1) else {
        return reply(StatusCode::TOO_MANY_REQUESTS, "uploads_in_progress");
    };
    let missing = AtomicBool::new(false);
    let body = futures_util::stream::iter(0..parts_of(size))
        .then(|n| {
            let (store, part, missing) = (&app.media.store, part_key(&key, n), &missing);
            async move {
                let got = store.get(&part).await.inspect_err(|e| {
                    tracing::warn!(error = %e, "upload part not read");
                    let gone = matches!(e, object_store::Error::NotFound { .. });
                    missing.store(gone, Ordering::Relaxed);
                });
                got.map(|got| got.into_stream())
            }
        })
        .try_flatten()
        .boxed();
    let res = stream(&app, id, key.clone(), body).await;
    match res.status() {
        StatusCode::CREATED => {
            // Spawned, so the parts go even if the client went away.
            let parts = async move { delete_parts(&app.media, &key, size).await };
            let _ = crate::http::task::spawn(parts).await;
        }
        StatusCode::UNPROCESSABLE_ENTITY | StatusCode::PAYLOAD_TOO_LARGE => {
            release_pending(&app, id).await
        }
        // The same request twice: the other one may have finished it.
        _ => {
            let other = finished(&app, &a, id).await;
            if other.status() == StatusCode::CREATED {
                return other;
            }
            if res.status() == StatusCode::BAD_REQUEST && !missing.load(Ordering::Relaxed) {
                return reply(StatusCode::INTERNAL_SERVER_ERROR, "internal");
            }
        }
    }
    res
}

/// The answer of an upload in parts that is already finished, else `404`.
async fn finished(app: &AppState, a: &Actor, id: Uuid) -> Response {
    let stmt = sql(
        "SELECT url, content_type, size FROM media_uploads WHERE id = $1 AND team_id = $2 \
         AND created_by IS NOT DISTINCT FROM $3 AND NOT pending AND parts_at IS NOT NULL",
        vec![id.into(), a.team.id.into(), a.user_id.into()],
    );
    let row = app.db.query_one_raw(stmt).await;
    let upload = row.and_then(|r| {
        r.map(|r| {
            Ok(Upload {
                id,
                url: r.try_get("", "url")?,
                content_type: r.try_get("", "content_type")?,
                size: r.try_get("", "size")?,
            })
        })
        .transpose()
    });
    match upload {
        Ok(Some(upload)) => (StatusCode::CREATED, Json(upload)).into_response(),
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "finished upload"),
    }
}

/// `DELETE /v1/uploads/{id}`: lets go of an upload in parts that is not finished.
pub async fn cancel(State(app): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> Response {
    match open(&app, &a, id).await {
        Ok(Some(_)) => {
            release_pending(&app, id).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(res) => res,
    }
}

/// The first upload link among `urls` that is not an upload of `team` as brain gave it: another
/// team's, gone, or another spelling of the team's own (a query, another host, an escape), so a
/// post only ever names an upload by its exact link, which the sweep matches. In a transaction the uploads found stay locked `FOR SHARE` until it ends, so the
/// sweep cannot delete one under a post being saved (`media::release_uploads`).
pub async fn foreign(
    app: &AppState,
    db: &impl ConnectionTrait,
    team: Uuid,
    urls: &[&str],
) -> Result<Option<String>, DbErr> {
    for url in urls {
        let Some(key) = app.media.upload_key(url) else {
            continue;
        };
        let stmt = sql(
            "SELECT 1 AS ok FROM media_uploads WHERE storage_key = $1 AND team_id = $2 \
             AND url = $3 AND NOT pending FOR SHARE",
            vec![key.into(), team.into(), (*url).into()],
        );
        if db.query_one_raw(stmt).await?.is_none() {
            return Ok(Some((*url).to_owned()));
        }
    }
    Ok(None)
}

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(create))]
pub struct Doc;
